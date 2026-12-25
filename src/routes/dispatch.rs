use super::{
    chat::{model_matches, Chat, Needs},
    config::{Account, Api, Manifest, Route, Strategy, Target},
    plan::{Explain, Plan},
    state::{now, Outcome, Permit, Store},
    stream,
};
use crate::route_diagnostic::{Diagnostic, Reason};
use crate::{client, read_limited, Checker, ANSWER_LIMIT, BODY_LIMIT, CATALOG_LIMIT};
use axum::{
    body::to_bytes,
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Extension, Json, Router,
};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

pub(super) struct Engine {
    manifest: Manifest,
    allow_unpriced: bool,
    client_key: String,
    store: Mutex<Store>,
    checker: Option<Checker>,
    http: Client,
    slots: Arc<Semaphore>,
}

pub(super) type Shared = Arc<Engine>;

// The middleware keeps one reference until the handler returns. An SSE reader
// retains another until its body ends, errors, or is dropped by the client.
pub(super) struct Admission {
    pub engine: Shared,
    _slot: OwnedSemaphorePermit,
}

#[derive(Debug)]
pub(super) enum Failure {
    Denied,
    Invalid,
    TooLarge,
    Unknown,
    Busy,
    Unavailable(Reason),
    Refused,
    Rejected,
    ModelMismatch,
    Pending,
    Storage,
    Detailed(Box<Failure>, Diagnostic),
}

impl Failure {
    fn detailed(self, diagnostic: Diagnostic) -> Self {
        Self::Detailed(Box::new(self), diagnostic)
    }

    fn pending_count(self, debits: usize) -> Self {
        let (reason, count) = match self {
            Self::ModelMismatch => (Reason::UnverifiedUpstreamModel, Some(debits)),
            Self::Storage => (Reason::CheckRouteStateAndPolicy, None),
            _ => (Reason::ReviewPendingAttempt, Some(debits)),
        };
        self.detailed(Diagnostic::unknown(reason, count))
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (failure, explicit) = match self {
            Self::Detailed(failure, diagnostic) => (*failure, Some(diagnostic)),
            other => (other, None),
        };
        let (code, reason, stage, default) = match failure {
            Self::Denied => (
                401,
                "unauthorized",
                "refused",
                Diagnostic::local(Reason::Unauthorized),
            ),
            Self::Invalid => (
                400,
                "invalid_chat_request",
                "refused",
                Diagnostic::local(Reason::InvalidChatRequest),
            ),
            Self::TooLarge => (
                413,
                "request_too_large",
                "refused",
                Diagnostic::local(Reason::RequestTooLarge),
            ),
            Self::Unknown => (
                404,
                "unknown_route",
                "refused",
                Diagnostic::local(Reason::UnknownRoute),
            ),
            Self::Busy => (
                429,
                "router_busy",
                "refused",
                Diagnostic::local(Reason::RouterBusy),
            ),
            Self::Unavailable(reason) => (
                503,
                "no_eligible_target",
                "refused",
                Diagnostic::local(reason),
            ),
            Self::Refused => (
                503,
                "upstream_refused",
                "refused",
                Diagnostic::unknown(Reason::UpstreamRefused, None),
            ),
            Self::Rejected => (
                400,
                "upstream_rejected_request",
                "refused",
                Diagnostic::unknown(Reason::UpstreamRejectedRequest, None),
            ),
            Self::ModelMismatch => (
                502,
                "unverified_upstream_model",
                "pending",
                Diagnostic::unknown(Reason::UnverifiedUpstreamModel, None),
            ),
            Self::Pending => (
                502,
                "review_pending_attempt",
                "pending",
                Diagnostic::unknown(Reason::ReviewPendingAttempt, None),
            ),
            Self::Storage => (
                503,
                "check_route_state_and_policy",
                "unknown",
                Diagnostic::unknown(Reason::CheckRouteStateAndPolicy, None),
            ),
            Self::Detailed(_, _) => unreachable!("only one diagnostic is attached"),
        };
        let diagnostic = explicit.unwrap_or(default);
        let mut response = (
            StatusCode::from_u16(code).unwrap(),
            [("x-rr-stage", stage), ("x-rr-error", reason)],
            Json(json!({"error":{"message":reason,"code":reason,"stage":stage,"diagnostic":diagnostic}})),
        ).into_response();
        if let Some(seconds) = diagnostic.retry_after_seconds {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

pub(super) fn app(
    manifest: Manifest,
    store: Store,
    client_key: String,
    allow_unpriced: bool,
    checker: Option<Checker>,
) -> Result<Router, &'static str> {
    let engine = Arc::new(Engine {
        manifest,
        allow_unpriced,
        client_key,
        store: Mutex::new(store),
        checker,
        http: client(false)?,
        slots: Arc::new(Semaphore::new(32)),
    });
    Ok(Router::new()
        .route("/v1/models", get(models))
        .route("/v1/models/{model}", get(model))
        .route("/v1/combos", get(combos))
        .route("/v1/routes", get(status))
        .route("/v1/routes/explain", post(explain))
        .route("/v1/routes/config", get(edit_config))
        .route("/v1/routes/config/preview", patch(edit_preview))
        .route("/v1/chat/completions", post(chat))
        .route_layer(middleware::from_fn_with_state(engine.clone(), guard))
        .with_state(engine)
        .merge(super::dashboard::routes())
        .merge(super::app_ui::routes()))
}

// Browser clients may inspect a route shape on the same trusted loopback
// origin. This narrow exception cannot authorize inference, state edits,
// cross-origin requests, or requests with query strings / HK tickets.
fn origin_allowed(engine: &Engine, req: &Request) -> bool {
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    let metadata_preview = (req.method() == Method::POST
        && req.uri().path() == "/v1/routes/explain")
        || (req.method() == Method::PATCH && req.uri().path() == "/v1/routes/config/preview");
    if origins.next().is_some() || !metadata_preview {
        return false;
    }
    let host = format!("127.0.0.1:{}", engine.manifest.port);
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let expected = format!("http://{host}");
    hosts
        .next()
        .is_some_and(|v| v.as_bytes() == host.as_bytes())
        && hosts.next().is_none()
        && origin.as_bytes() == expected.as_bytes()
}

async fn guard(State(engine): State<Shared>, mut request: Request, next: Next) -> Response {
    let headers = request.headers();
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let token = auth
        .next()
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "));
    let mut reply = if auth.next().is_some()
        || !token.is_some_and(|k| bool::from(k.ct_eq(engine.client_key.as_bytes())))
    {
        Failure::Denied.into_response()
    } else if request.uri().query().is_some()
        || !origin_allowed(&engine, &request)
        || headers.contains_key(crate::admission::TICKET)
    {
        Failure::Invalid.into_response()
    } else if let Ok(slot) = engine.slots.clone().try_acquire_owned() {
        let admission = Arc::new(Admission {
            engine,
            _slot: slot,
        });
        request.extensions_mut().insert(admission.clone());
        next.run(request).await
    } else {
        Failure::Busy.into_response()
    };
    reply
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    reply
}

async fn status(State(engine): State<Shared>) -> Result<Json<Value>, Failure> {
    let store = engine.store.lock().await;
    let plan = Plan {
        manifest: &engine.manifest,
        data: store.current().map_err(|_| Failure::Storage)?,
        at: now().map_err(|_| Failure::Storage)?,
        allow_unpriced: engine.allow_unpriced,
    };
    Ok(Json(plan.status()))
}

async fn models(State(engine): State<Shared>) -> Result<Json<Value>, Failure> {
    let store = engine.store.lock().await;
    let plan = Plan {
        manifest: &engine.manifest,
        data: store.current().map_err(|_| Failure::Storage)?,
        at: now().map_err(|_| Failure::Storage)?,
        allow_unpriced: engine.allow_unpriced,
    };
    let data: Vec<_> = engine
        .manifest
        .routes
        .iter()
        .filter_map(|r| plan.model(r))
        .collect();
    Ok(Json(json!({"object":"list","data":data})))
}

async fn model(
    State(engine): State<Shared>,
    Path(id): Path<String>,
) -> Result<Json<Value>, Failure> {
    let store = engine.store.lock().await;
    let plan = Plan {
        manifest: &engine.manifest,
        data: store.current().map_err(|_| Failure::Storage)?,
        at: now().map_err(|_| Failure::Storage)?,
        allow_unpriced: engine.allow_unpriced,
    };
    let route = engine
        .manifest
        .routes
        .iter()
        .find(|r| r.id == id)
        .ok_or(Failure::Unknown)?;
    Ok(Json(plan.model(route).ok_or(Failure::Unknown)?))
}

async fn combos(State(engine): State<Shared>) -> Result<Json<Value>, Failure> {
    let store = engine.store.lock().await;
    let plan = Plan {
        manifest: &engine.manifest,
        data: store.current().map_err(|_| Failure::Storage)?,
        at: now().map_err(|_| Failure::Storage)?,
        allow_unpriced: engine.allow_unpriced,
    };
    Ok(Json(plan.public_combos()))
}

async fn edit_config(State(engine): State<Shared>) -> Result<Json<Value>, Response> {
    super::route_edit::projection(&engine.manifest)
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn edit_preview(State(engine): State<Shared>, req: Request) -> Result<Json<Value>, Response> {
    use super::route_edit::{self, EditError};
    let mime = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next());
    if !mime.is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json")) {
        return Err(EditError::Invalid.into_response());
    }
    let bytes = timeout(
        Duration::from_secs(2),
        to_bytes(req.into_body(), route_edit::PATCH_LIMIT),
    )
    .await
    .map_err(|_| EditError::Invalid.into_response())?
    .map_err(|_| Failure::TooLarge.into_response())?;
    let patch = route_edit::parse_patch(&bytes).map_err(IntoResponse::into_response)?;
    let draft = route_edit::draft(&engine.manifest, patch).map_err(IntoResponse::into_response)?;
    let store = engine.store.lock().await;
    let plan = Plan {
        manifest: &engine.manifest,
        data: store
            .current()
            .map_err(|_| Failure::Storage.into_response())?,
        at: now().map_err(|_| Failure::Storage.into_response())?,
        allow_unpriced: engine.allow_unpriced,
    };
    // Draft previews describe the default chat request's output requirement,
    // not the zero-token generic route catalog. Unknown input size is not
    // predicted, and streaming/tools are off for this default shape.
    let needs = Needs {
        tokens: super::chat::default_tokens(),
        ..Needs::default()
    };
    Ok(Json(draft.response(plan.inspect(&draft.route, needs))))
}

async fn explain(State(engine): State<Shared>, req: Request) -> Result<Json<Value>, Failure> {
    let mime = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next());
    if !mime.is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json")) {
        return Err(Failure::Invalid);
    }
    let bytes = timeout(Duration::from_secs(2), to_bytes(req.into_body(), 4096))
        .await
        .map_err(|_| Failure::Invalid)?
        .map_err(|_| Failure::TooLarge)?;
    let preview: Explain = serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid)?;
    let needs = preview.needs().ok_or(Failure::Invalid)?;
    let route = engine
        .manifest
        .routes
        .iter()
        .find(|r| r.id == preview.model)
        .ok_or(Failure::Unknown)?;
    let store = engine.store.lock().await;
    let plan = Plan {
        manifest: &engine.manifest,
        data: store.current().map_err(|_| Failure::Storage)?,
        at: now().map_err(|_| Failure::Storage)?,
        allow_unpriced: engine.allow_unpriced,
    };
    Ok(Json(plan.explain(route, &preview, needs)))
}

fn authorize(a: &Account, request: RequestBuilder) -> RequestBuilder {
    if a.api == Api::Anthropic {
        request
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", a.key.as_deref().unwrap_or_default())
    } else if let Some(key) = &a.key {
        request.bearer_auth(key)
    } else {
        request
    }
}

pub(super) async fn catalog(a: &Account) -> Result<Value, &'static str> {
    const ERR: &str = "model catalog unavailable";
    if (a.key_env.is_some() && a.key.is_none())
        || (a.lease.is_some() && !a.grant.as_ref().is_some_and(|g| g.active()))
    {
        return Err("account key or lease unavailable");
    }
    let req = client(false)?
        .get(format!("{}/models", a.base_url))
        .timeout(Duration::from_secs(12));
    let response = authorize(a, req).send().await.map_err(|_| ERR)?;
    let bytes = read_limited(response, CATALOG_LIMIT).await.ok_or(ERR)?;
    let catalog: Value = serde_json::from_slice(&bytes).map_err(|_| ERR)?;
    let mut ids: Vec<_> = catalog["data"]
        .as_array()
        .ok_or(ERR)?
        .iter()
        .filter_map(|r| r["id"].as_str())
        .filter(|s| super::config::valid_model(s))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(json!({"account":a.id,"models":ids,"has_more":catalog["has_more"].as_bool()}))
}

fn delay(headers: &HeaderMap, default: u64) -> u64 {
    let Some(raw) = headers
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
    else {
        return default;
    };
    raw.parse::<u64>()
        .ok()
        .or_else(|| {
            let date = httpdate::parse_http_date(raw).ok()?;
            Some(
                date.duration_since(SystemTime::now())
                    .ok()?
                    .as_secs()
                    .saturating_add(1),
            )
        })
        .unwrap_or(default)
        .max(1)
}

// For an intermediary, an HTTP status alone cannot establish whether it
// forwarded a request. Only the checked gateway has a pre-dispatch signal.
fn refusal(api: Api, response: &reqwest::Response) -> Option<(&'static str, u64)> {
    let headers = response.headers();
    match api {
        Api::Relay => None,
        Api::Checked => {
            let mut stage = headers.get_all("x-hk-stage").iter();
            (response.status().as_u16() >= 400
                && stage.next().is_some_and(|v| v == "refused")
                && stage.next().is_none())
            .then(|| ("gateway_refused", delay(headers, 5)))
        }
        _ => match response.status().as_u16() {
            429 => Some(("rate_limited", delay(headers, 60))),
            401 | 403 => Some(("auth_refused", delay(headers, 300))),
            _ => None,
        },
    }
}

impl Engine {
    async fn choose<'a>(
        &'a self,
        route: &'a Route,
        needs: Needs,
        tried: &[&str],
    ) -> Result<(&'a Account, &'a Target, Permit), Failure> {
        let mut store = self.store.lock().await;
        let at = now().map_err(|_| Failure::Storage)?;
        let plan = Plan {
            manifest: &self.manifest,
            data: store.current().map_err(|_| Failure::Storage)?,
            at,
            allow_unpriced: self.allow_unpriced,
        };
        let candidates = plan.candidates(route, needs);
        let pick = candidates
            .iter()
            .find(|c| c.blocked.is_none() && !tried.contains(&c.account.id.as_str()))
            .ok_or_else(|| {
                if !tried.is_empty() {
                    return Failure::Refused;
                }
                // Report an exact local reason only if all targets agree.
                let blocked = candidates.first().and_then(|c| c.blocked);
                let reason = blocked
                    .filter(|r| candidates.iter().all(|c| c.blocked == Some(*r)))
                    .map(Reason::blocked)
                    .unwrap_or(Reason::NoEligibleTarget);
                Failure::Unavailable(reason)
            })?;
        let (account, target) = (pick.account, pick.target);
        let rotation = (route.strategy == Strategy::RoundRobin).then_some((
            route.id.as_str(),
            target.priority,
            target.model.as_str(),
        ));
        let permit = store
            .reserve(account, at, self.checker.as_ref(), rotation)
            .await
            .map_err(|_| Failure::Storage)?;
        Ok((account, target, permit))
    }

    pub async fn finish(&self, permit: &Permit, outcome: Outcome) -> Result<(), Failure> {
        self.store
            .lock()
            .await
            .finish(&permit.account, permit.id, outcome)
            .map_err(|_| Failure::Storage)
    }
}

pub(super) fn completed(start: Instant, usage: &Value) -> Outcome {
    Outcome::Done {
        ms: start.elapsed().as_millis() as u64,
        tokens: usage["prompt_tokens"]
            .as_u64()
            .zip(usage["completion_tokens"].as_u64()),
    }
}

async fn chat(
    Extension(admission): Extension<Arc<Admission>>,
    req: Request,
) -> Result<Response, Failure> {
    let engine = &admission.engine;
    let received = Instant::now();
    let mime = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next());
    if !mime.is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json")) {
        return Err(Failure::Invalid);
    }
    let bytes = timeout(
        Duration::from_secs(5),
        to_bytes(req.into_body(), BODY_LIMIT),
    )
    .await
    .map_err(|_| Failure::Invalid)?
    .map_err(|_| Failure::TooLarge)?;
    let chat: Chat = serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid)?;
    let needs = chat.needs(bytes.len()).ok_or(Failure::Invalid)?;
    let route = engine
        .manifest
        .routes
        .iter()
        .find(|r| r.id == chat.model)
        .ok_or(Failure::Unknown)?;
    let mut tried = Vec::new();
    let mut responded = false;
    let mut last = Diagnostic::local(Reason::NoEligibleTarget);
    for _ in 0..route.max_attempts.unwrap_or(1) {
        let (account, target, permit) = match engine.choose(route, needs, &tried).await {
            Err(Failure::Refused) => return Err(Failure::Refused.detailed(last)),
            other => other?,
        };
        tried.push(account.id.as_str());
        let api = account.api;
        let path = if api == Api::Anthropic {
            "messages"
        } else {
            "chat/completions"
        };
        let request = engine
            .http
            .post(format!("{}/{path}", account.base_url))
            .timeout(Duration::from_secs(120))
            .json(&chat.request(target, api));
        if account.grant.as_ref().is_some_and(|g| !g.active()) {
            engine
                .finish(
                    &permit,
                    Outcome::Refused {
                        reason: "lease_closed",
                        delay: 0,
                    },
                )
                .await?;
            last = Diagnostic::refused(Reason::LeaseClosed, responded, tried.len(), 0);
            continue;
        }
        let request = authorize(account, request);
        let start = Instant::now();
        let result = request.send().await;
        let response = match result {
            Err(err) if err.is_connect() => {
                engine
                    .finish(
                        &permit,
                        Outcome::Refused {
                            reason: "connect_failed",
                            delay: 10,
                        },
                    )
                    .await?;
                last = Diagnostic::refused(Reason::ConnectFailed, responded, tried.len(), 10);
                continue;
            }
            Err(_) => return Err(Failure::Pending.pending_count(tried.len())),
            Ok(r) => {
                responded = true;
                r
            }
        };
        if let Some((reason, delay)) = refusal(api, &response) {
            engine
                .finish(&permit, Outcome::Refused { reason, delay })
                .await?;
            last = Diagnostic::refused(Reason::refused(reason), responded, tried.len(), delay);
            continue;
        }
        // An explicit validation rejection consumes the attempt. Switching
        // accounts won't fix the payload. Leave the account available for
        // other work without replaying this request.
        if matches!(api, Api::Openai | Api::Local | Api::Anthropic)
            && matches!(
                response.status().as_u16(),
                400 | 404 | 405 | 413 | 415 | 422
            )
        {
            engine
                .finish(
                    &permit,
                    Outcome::Refused {
                        reason: "invalid_upstream_request",
                        delay: 0,
                    },
                )
                .await?;
            return Err(Failure::Rejected.detailed(Diagnostic::refused(
                Reason::InvalidUpstreamRequest,
                true,
                tried.len(),
                0,
            )));
        }
        if response.status() != StatusCode::OK {
            return Err(Failure::Pending.pending_count(tried.len()));
        }
        if api == Api::Checked {
            let mut stage = response.headers().get_all("x-hk-stage").iter();
            if stage.next().is_none_or(|v| v != "settled") || stage.next().is_some() {
                return Err(Failure::Pending.pending_count(tried.len()));
            }
        }
        let id = permit.id;
        let mut reply = if chat.stream {
            stream::response(
                admission.clone(),
                permit,
                response,
                start,
                &chat,
                api,
                target.expected_model.clone(),
            )
            .map_err(|failure| failure.pending_count(tried.len()))?
        } else {
            let bytes = read_limited(response, ANSWER_LIMIT)
                .await
                .ok_or_else(|| Failure::Pending.pending_count(tried.len()))?;
            let read = received.elapsed().as_millis();
            if !model_matches(&bytes, target.expected_model.as_deref()) {
                return Err(Failure::ModelMismatch.pending_count(tried.len()));
            }
            let mut answer = chat
                .reply(&bytes, target, api)
                .ok_or_else(|| Failure::Pending.pending_count(tried.len()))?;
            engine
                .finish(&permit, completed(start, &answer["usage"]))
                .await?;
            let total = received.elapsed().as_millis();
            let before = start.duration_since(received).as_millis();
            answer["id"] = json!(format!("chatcmpl-rr-{id}"));
            answer["created"] = json!(now().map_err(|_| Failure::Storage)?);
            answer["rr"] = json!({
                "route": route.id,
                "account": account.id,
                "attempts": tried.len(),
                "timing_ms": {
                    "before_send": before,
                    "upstream": read - before,
                    "after_read": total - read,
                    "total": total
                },
                "requested_model": target.model,
                "api": api,
                "provider": account.provider,
                "verified_zero": api == Api::Checked
            });
            if let Some(model) = &target.expected_model {
                answer["rr"]["expected_model"] = json!(model);
            }
            Json(answer).into_response()
        };
        let headers = reply.headers_mut();
        headers.insert(
            "x-rr-stage",
            HeaderValue::from_static(if chat.stream {
                "streaming"
            } else {
                "completed"
            }),
        );
        headers.insert("x-rr-account", HeaderValue::from_str(&account.id).unwrap());
        headers.insert("x-rr-attempt", HeaderValue::from(id));
        return Ok(reply);
    }
    Err(Failure::Refused.detailed(last))
}
