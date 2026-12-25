//! Loopback inference router and strict, single-model OpenRouter gateway.
mod admission;
mod ask;
mod checker;
mod demo;
mod lease;
mod ledger;
mod mcp;
mod policy;
mod pool;
mod route_diagnostic;
mod routes;
mod wire;

#[cfg(test)]
mod tests;

use admission::{Ticket, TICKET};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use checker::{Checker, Decision};
use ledger::Ledger;
use reqwest::{redirect, Client};
use serde_json::json;
use std::{
    collections::VecDeque,
    env,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    sync::{Mutex, Semaphore},
    time::timeout,
};

const OPENROUTER: &str = "https://openrouter.ai/api/v1";
const DEFAULT_PORT: u16 = 20138;
const RPM: usize = 30;
const BODY_LIMIT: usize = 128 * 1024;
const CATALOG_LIMIT: usize = 12 * 1024 * 1024;
const ANSWER_LIMIT: usize = 4 * 1024 * 1024;
const HELP: &str = "RattleRoute  |  Local inference routing and checked OpenRouter requests

Usage: rr <command>

  routes --help      Configure, inspect and serve multi-provider routes
  demo               Simulate a missing receipt offline, with a temporary ledger
  ask [options]      Send stdin with optional --system-file PATH and --json output
  mcp [--route ID]   Offer rr_ask over stdio using the same client settings as ask
  init               Create a private ledger once
  status [--json]    Inspect the ledger while the server is stopped
  serve              Listen on 127.0.0.1 (RR_PORT defaults to 20138)
  serve-pool FILE    Serve independently budgeted lanes from a private manifest
  pool-status FILE   Inspect a stopped pool as JSON
  -h, --help         Show this help
  -V, --version      Show the version

Single lane: set RR_MODEL to provider/model:free, RR_LEDGER to an absolute
path in a private 0700 directory and RR_MAX_REQUESTS to 1..=256 (default 16).
Serving also needs distinct RR_CLIENT_KEY and RR_OPENROUTER_KEY values.
Clients use RR_MODEL, RR_CLIENT_KEY and optionally RR_PORT. See rr ask --help.
Optional: RR_LEASE, or both RR_RATTLE and RR_RATTLE_SHA256.
A restart never clears a pending debit or replenishes a ledger.";

struct Config {
    model: String,
    client: String,
    provider: String,
    port: u16,
    requests: u32,
}

fn number<T: std::str::FromStr>(name: &'static str, default: T) -> Result<T, &'static str> {
    match env::var(name) {
        Ok(v) => v.parse().map_err(|_| name),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(_) => Err(name),
    }
}

fn validate_model(model: &str) -> Result<(), &'static str> {
    let slug = |s: &str| {
        s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let valid = model
        .strip_suffix(":free")
        .and_then(|s| s.split_once('/'))
        .is_some_and(|(vendor, name)| {
            slug(vendor) && slug(name) && !vendor.eq_ignore_ascii_case("openrouter")
        });
    if !valid || model.len() > 160 {
        return Err("RR_MODEL must be one provider/model:free ID");
    }
    Ok(())
}

fn validate_budget(model: &str, requests: u32) -> Result<(), &'static str> {
    validate_model(model)?;
    if !(1..=256).contains(&requests) {
        return Err("invalid request budget");
    }
    Ok(())
}

fn validate_key(key: &str) -> Result<(), &'static str> {
    if !(32..=512).contains(&key.len())
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
    {
        return Err("keys must be 32 to 512 ASCII bearer-token characters");
    }
    Ok(())
}

impl Config {
    fn load(model: String, requests: u32) -> Result<Self, &'static str> {
        Ok(Self {
            model,
            client: env::var("RR_CLIENT_KEY").map_err(|_| "RR_CLIENT_KEY")?,
            provider: env::var("RR_OPENROUTER_KEY").map_err(|_| "RR_OPENROUTER_KEY")?,
            port: number("RR_PORT", DEFAULT_PORT)?,
            requests,
        })
    }

    fn validate(&self) -> Result<(), &'static str> {
        validate_budget(&self.model, self.requests)?;
        validate_key(&self.client)?;
        validate_key(&self.provider)?;
        if self.client == self.provider {
            return Err("keys must differ");
        }
        if self.port == 0 {
            return Err("invalid port");
        }
        Ok(())
    }
}

struct Gateway {
    config: Config,
    endpoint: String,
    http: Client,
    attempts: Arc<Mutex<VecDeque<Instant>>>,
    epoch: String,
    lease: Option<lease::Lease>,
    checker: Option<Arc<Checker>>,
    slots: Semaphore,
    ledger: Mutex<Ledger>,
}

type Shared = Arc<Gateway>;

impl Gateway {
    fn new(config: Config, path: &Path) -> Result<Self, &'static str> {
        config.validate()?;
        Ok(Self {
            ledger: Mutex::new(Ledger::open(path, &config.model, config.requests)?),
            slots: Semaphore::new(4),
            attempts: Arc::new(Mutex::new(VecDeque::new())),
            epoch: format!("{:032x}", rand::random::<u128>()),
            lease: None,
            checker: None,
            http: client(true)?,
            config,
            endpoint: OPENROUTER.into(),
        })
    }

    async fn catalog(&self) -> Result<Option<wire::Quote>, Failure> {
        let response = self
            .http
            .get(format!("{}/models", self.endpoint))
            .timeout(Duration::from_secs(4))
            .header(header::CACHE_CONTROL, "no-cache")
            .send()
            .await
            .map_err(|_| Failure::Catalog)?;
        let bytes = read_limited(response, CATALOG_LIMIT)
            .await
            .ok_or(Failure::Catalog)?;
        Ok(wire::quote(&bytes, &self.config.model))
    }
}

fn client(https_only: bool) -> Result<Client, &'static str> {
    Client::builder()
        .https_only(https_only)
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|_| "cannot initialize HTTP client")
}

async fn read_limited(mut response: reqwest::Response, limit: usize) -> Option<Vec<u8>> {
    if response.status() != StatusCode::OK
        || response.content_length().is_some_and(|n| n > limit as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

enum Failure {
    Denied,
    Invalid,
    TooLarge,
    Busy,
    Rate(u64),
    Stale,
    Lease,
    Checker,
    Exhausted,
    Catalog,
    Price,
    Unverified,
    Journal,
    Halted,
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (code, stage, retry) = self.details();
        let (status, message) = match self {
            Self::Denied => (StatusCode::UNAUTHORIZED, "invalid client key"),
            Self::Invalid => (
                StatusCode::BAD_REQUEST,
                "expected a bounded zero-price request",
            ),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "request too large"),
            Self::Busy => (StatusCode::TOO_MANY_REQUESTS, "gateway busy"),
            Self::Rate(_) => (StatusCode::TOO_MANY_REQUESTS, "local minute limit"),
            Self::Stale => (StatusCode::CONFLICT, "refresh gateway planning data"),
            Self::Lease => (StatusCode::SERVICE_UNAVAILABLE, "credential lease closed"),
            Self::Checker => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Rattle check unavailable or disagreed",
            ),
            Self::Exhausted => (
                StatusCode::TOO_MANY_REQUESTS,
                "ledger request budget exhausted",
            ),
            Self::Catalog => (StatusCode::SERVICE_UNAVAILABLE, "model catalog unavailable"),
            Self::Price => (
                StatusCode::SERVICE_UNAVAILABLE,
                "exact zero-price model unavailable",
            ),
            Self::Unverified => (
                StatusCode::BAD_GATEWAY,
                "unverified provider result, dispatch halted",
            ),
            Self::Journal => (
                StatusCode::SERVICE_UNAVAILABLE,
                "ledger unavailable, dispatch halted",
            ),
            Self::Halted => (
                StatusCode::SERVICE_UNAVAILABLE,
                "dispatch halted, review provider usage",
            ),
        };
        let mut response = (status, [
            ("x-hk-code", code),
            ("x-hk-stage", stage)
        ], Json(json!({"error":{"message":message, "code":code, "stage":stage, "retry_after_ms":retry}}))).into_response();
        if let Some(delay) = retry {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(delay.div_ceil(1000)));
            response
                .headers_mut()
                .insert("x-hk-retry-ms", HeaderValue::from(delay));
        }
        response
    }
}

async fn guard(
    State(gateway): State<Shared>,
    req: Request,
    next: Next,
) -> Result<Response, Failure> {
    let mut auth = req.headers().get_all(header::AUTHORIZATION).iter();
    let token = auth
        .next()
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "))
        .ok_or(Failure::Denied)?;
    if auth.next().is_some() || !bool::from(token.ct_eq(gateway.config.client.as_bytes())) {
        return Err(Failure::Denied);
    }
    if req.uri().query().is_some()
        || req.headers().contains_key(header::ORIGIN)
        || !matches!(*req.method(), Method::GET | Method::POST)
    {
        return Err(Failure::Invalid);
    }
    let ticket = Ticket::parse(req.headers())?;
    let mut response = match gateway.admit_request().await {
        Err(error) => error.into_response(),
        Ok(()) => match gateway.slots.try_acquire() {
            Ok(_slot) => next.run(req).await,
            Err(_) => Failure::Busy.into_response(),
        },
    };
    // Bind only authenticated, syntactically valid tickets. Never echo arbitrary headers.
    if let Some(ticket) = ticket {
        response.headers_mut().insert(TICKET, ticket.value);
    }
    Ok(response)
}

async fn models(State(gateway): State<Shared>) -> Result<Response, Failure> {
    gateway.check_lease()?;
    gateway
        .ledger
        .try_lock()
        .map_err(|_| Failure::Busy)?
        .preflight()?;
    let quote = gateway.catalog().await?.ok_or(Failure::Price)?;
    gateway.check_lease()?;
    let remaining = {
        let mut ledger = gateway.ledger.try_lock().map_err(|_| Failure::Busy)?;
        ledger.preflight()?;
        ledger.remaining()
    };
    let hk = gateway.planning(remaining).await?;
    Ok(Json(json!({"object":"list", "data":[quote], "hk":hk})).into_response())
}

async fn chat(State(gateway): State<Shared>, req: Request) -> Result<Response, Failure> {
    let ticket = Ticket::parse(req.headers())?;
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|v| v.eq_ignore_ascii_case("application/json")) {
        return Err(Failure::Invalid);
    }
    let bytes = timeout(
        Duration::from_secs(5),
        to_bytes(req.into_body(), BODY_LIMIT),
    )
    .await
    .map_err(|_| Failure::Invalid)?
    .map_err(|_| Failure::TooLarge)?;
    let chat: wire::Chat = serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid)?;
    let model = &gateway.config.model;
    let exact = chat.eligible(model);
    let tokens = chat.max_tokens;
    let mut ledger = gateway.ledger.try_lock().map_err(|_| Failure::Busy)?;
    ledger.preflight()?;
    if !exact || !(1..=4096).contains(&tokens) {
        return Err(Failure::Invalid);
    }
    let remaining = ledger.remaining();
    let ordinal = ticket
        .as_ref()
        .map(|t| t.current(&gateway, remaining))
        .transpose()?;
    gateway.check_lease()?;
    let priced = gateway.catalog().await?.is_some();
    let lease = gateway
        .lease
        .as_ref()
        .map(|l| l.evidence().ok_or(Failure::Lease))
        .transpose()?;
    let (allowed, dispatch) = Decision::dispatch(
        remaining,
        tokens,
        [
            exact,
            priced,
            ledger.halted(),
            ticket.is_none() || ordinal.is_some(),
            gateway.lease.is_none() || lease.is_some(),
        ],
    );
    if let Some(checker) = &gateway.checker {
        let mut decisions = Vec::with_capacity(4);
        decisions.extend(ordinal);
        decisions.extend(lease);
        decisions.push(dispatch);
        if allowed {
            decisions.push(Decision::journal(remaining, false, b'D'));
        }
        checker
            .verify(&decisions)
            .await
            .map_err(|_| Failure::Checker)?;
    }
    // No await between the final lease check and the durable debit.
    gateway.check_lease()?;
    if !allowed {
        return Err(Failure::Price);
    }
    let pending = ledger.begin(tokens, exact, priced)?;
    let response = gateway
        .http
        .post(format!("{}/chat/completions", gateway.endpoint))
        .bearer_auth(&gateway.config.provider)
        .header(header::CACHE_CONTROL, "no-store")
        .json(&chat.outbound(model))
        .send()
        .await
        .map_err(|_| Failure::Unverified)?;
    let bytes = read_limited(response, ANSWER_LIMIT)
        .await
        .ok_or(Failure::Unverified)?;
    let mut answer = wire::verified_answer(&bytes, model, tokens).ok_or(Failure::Unverified)?;
    if let Some(checker) = &gateway.checker {
        let [usage, release] = answer.evidence().ok_or(Failure::Unverified)?;
        checker
            .verify(&[usage, release, Decision::journal(remaining - 1, true, b'Z')])
            .await
            .map_err(|_| Failure::Unverified)?;
    }
    let answer = pending.settle(answer)?;
    Ok((
        [
            ("x-hk-stage", "settled"),
            ("x-omniroute-provider", "openrouter"),
            ("x-omniroute-model", model.as_str()),
            ("x-omniroute-response-cost", "0"),
            ("x-omniroute-cache-hit", "false"),
            ("x-omniroute-cache", "miss"),
        ],
        Json(answer),
    )
        .into_response())
}

fn router(gateway: Shared) -> Router {
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .route_layer(middleware::from_fn_with_state(gateway.clone(), guard))
        .layer(middleware::from_fn(|req: Request, next: Next| async move {
            let mut response = next.run(req).await;
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }))
        .with_state(gateway)
}

async fn run() -> Result<(), &'static str> {
    let mut args = env::args_os().skip(1);
    enum Action {
        Serve,
        Init,
        Status { json: bool },
    }
    let action = match (args.next(), args.next()) {
        (None, None) => {
            println!("{HELP}");
            return Ok(());
        }
        (Some(arg), None) if arg == "--version" || arg == "-V" => {
            println!("rr {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        (Some(arg), flag) if arg == "routes" => {
            return routes::run(flag.into_iter().chain(args)).await;
        }
        (Some(arg), None) if arg == "demo" => return demo::run(),
        (Some(arg), flag) if arg == "ask" => {
            return ask::run(flag.into_iter().chain(args)).await;
        }
        (Some(arg), None) if arg == "mcp" => return mcp::run(None).await,
        (Some(arg), Some(flag)) if arg == "mcp" && flag == "--route" => {
            let id = args
                .next()
                .and_then(|s| s.into_string().ok())
                .ok_or(mcp::HELP)?;
            if args.next().is_some() {
                return Err(mcp::HELP);
            }
            return mcp::run(Some(id)).await;
        }
        (Some(arg), Some(flag))
            if arg == "mcp" && (flag == "--help" || flag == "-h") && args.next().is_none() =>
        {
            println!("{}", mcp::HELP);
            return Ok(());
        }
        (Some(arg), None) if arg == "serve" => Action::Serve,
        (Some(arg), None) if arg == "init" => Action::Init,
        (Some(arg), None) if arg == "status" => Action::Status { json: false },
        (Some(arg), Some(flag)) if arg == "status" && flag == "--json" && args.next().is_none() => {
            Action::Status { json: true }
        }
        (Some(arg), Some(file)) if arg == "serve-pool" || arg == "pool-status" => {
            if args.next().is_some() {
                return Err(HELP);
            }
            return pool::run(Path::new(&file), arg == "pool-status").await;
        }
        (Some(arg), None) if arg == "--help" || arg == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        _ => return Err(HELP),
    };
    let model = env::var("RR_MODEL").map_err(|_| "RR_MODEL")?;
    let requests = number("RR_MAX_REQUESTS", 16)?;
    let path = PathBuf::from(env::var_os("RR_LEDGER").ok_or("RR_LEDGER")?);
    let checker = Checker::configured().await?.map(Arc::new);
    if matches!(action, Action::Init) {
        Ledger::init(&path, &model, requests)?;
        println!("Created ledger for {model} with {requests} requests");
        return Ok(());
    }
    if let Action::Status { json } = action {
        let ledger = Ledger::open(&path, &model, requests)?;
        let checked = if let Some(c) = &checker {
            ledger.audit(c).await?;
            " rattle=verified"
        } else {
            ""
        };
        if json {
            let mut summary = ledger.status(&model, requests);
            summary["rattle_verified"] = json!(checker.is_some());
            println!("{summary}");
        } else {
            println!(
                "model={model} limit={requests} remaining={} state={}{checked}",
                ledger.remaining(),
                ledger.state()
            );
        }
        return Ok(());
    }
    let config = Config::load(model, requests)?;
    let port = config.port;
    let mut gateway = Gateway::new(config, &path)?;
    if let Some(c) = &checker {
        gateway.ledger.get_mut().audit(c).await?;
    }
    gateway.checker = checker;
    gateway.lease = env::var_os("RR_LEASE")
        .map(|path| lease::Lease::open(Path::new(&path)))
        .transpose()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| "cannot bind loopback port")?;
    eprintln!("RattleRoute listening on http://127.0.0.1:{port}/v1");
    axum::serve(listener, router(Arc::new(gateway)))
        .await
        .map_err(|_| "listener failed")
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("RattleRoute: {message}");
            ExitCode::FAILURE
        }
    }
}
