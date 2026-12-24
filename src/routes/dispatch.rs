use super::{
    chat::{model_matches, Chat, Needs},
    config::{Account, Api, Manifest, Route, Target},
    plan::Plan,
    state::{now, Outcome, Permit, Store},
    stream,
};
use crate::{client, read_limited, Checker, ANSWER_LIMIT, BODY_LIMIT, CATALOG_LIMIT};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Mutex, Semaphore},
    time::timeout,
};

pub(super) struct Engine {
    manifest: Manifest,
    allow_unpriced: bool,
    client_key: String,
    store: Mutex<Store>,
    checker: Option<Checker>,
    http: Client,
    slots: Semaphore,
}

pub(super) type Shared = Arc<Engine>;

#[derive(Debug)]
pub(super) enum Failure {
    Denied,
    Invalid,
    TooLarge,
    Unknown,
    Busy,
    Unavailable,
    Refused,
    Rejected,
    ModelMismatch,
    Pending,
    Storage,
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (code, reason, stage) = match self {
            Self::Denied => (401, "unauthorized", "refused"),
            Self::Invalid => (400, "invalid_chat_request", "refused"),
            Self::TooLarge => (413, "request_too_large", "refused"),
            Self::Unknown => (404, "unknown_route", "refused"),
            Self::Busy => (429, "router_busy", "refused"),
            Self::Unavailable => (503, "no_eligible_target", "refused"),
            Self::Refused => (503, "upstream_refused", "refused"),
            Self::Rejected => (400, "upstream_rejected_request", "refused"),
            Self::ModelMismatch => (502, "unverified_upstream_model", "pending"),
            Self::Pending => (502, "review_pending_attempt", "pending"),
            Self::Storage => (503, "check_route_state_and_policy", "unknown"),
        };
        (
            StatusCode::from_u16(code).unwrap(),
            [("x-rr-stage", stage), ("x-rr-error", reason)],
            Json(json!({"error":{"message":reason,"code":reason,"stage":stage}})),
        )
            .into_response()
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
        slots: Semaphore::new(32),
    });
    Ok(Router::new()
        .route("/v1/models", get(models))
        .route("/v1/routes", get(status))
        .route("/v1/chat/completions", post(chat))
        .route_layer(middleware::from_fn_with_state(engine.clone(), guard))
        .with_state(engine))
}

async fn guard(State(engine): State<Shared>, request: Request, next: Next) -> Response {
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
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key(crate::admission::TICKET)
    {
        Failure::Invalid.into_response()
    } else if let Ok(_slot) = engine.slots.try_acquire() {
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
    let data: Vec<_> = engine.manifest.routes.iter().filter(|r| {
        plan.candidates(r, Needs::default()).iter().any(|c| c.blocked.is_none())
    }).map(|r| json!({"id":r.id,"object":"model","created":0,"owned_by":"rattleroute","access":r.access})).collect();
    Ok(Json(json!({"object":"list","data":data})))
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
        let pick = plan
            .candidates(route, needs)
            .into_iter()
            .find(|c| c.blocked.is_none() && !tried.contains(&c.account.id.as_str()))
            .ok_or(if tried.is_empty() {
                Failure::Unavailable
            } else {
                Failure::Refused
            })?;
        let (account, target) = (pick.account, pick.target);
        let permit = store
            .reserve(account, at, self.checker.as_ref())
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

async fn chat(State(engine): State<Shared>, req: Request) -> Result<Response, Failure> {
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
    for _ in 0..route.max_attempts.unwrap_or(1) {
        let (account, target, permit) = engine.choose(route, needs, &tried).await?;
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
                continue;
            }
            Err(_) => return Err(Failure::Pending),
            Ok(r) => r,
        };
        if let Some((reason, delay)) = refusal(api, &response) {
            engine
                .finish(&permit, Outcome::Refused { reason, delay })
                .await?;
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
            return Err(Failure::Rejected);
        }
        if response.status() != StatusCode::OK {
            return Err(Failure::Pending);
        }
        if api == Api::Checked {
            let mut stage = response.headers().get_all("x-hk-stage").iter();
            if stage.next().is_none_or(|v| v != "settled") || stage.next().is_some() {
                return Err(Failure::Pending);
            }
        }
        let id = permit.id;
        let mut reply = if chat.stream {
            stream::response(
                engine.clone(),
                permit,
                response,
                start,
                &chat,
                api,
                target.expected_model.clone(),
            )?
        } else {
            let bytes = read_limited(response, ANSWER_LIMIT)
                .await
                .ok_or(Failure::Pending)?;
            let read = received.elapsed().as_millis();
            if !model_matches(&bytes, target.expected_model.as_deref()) {
                return Err(Failure::ModelMismatch);
            }
            let mut answer = chat.reply(&bytes, target, api).ok_or(Failure::Pending)?;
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
    Err(Failure::Refused)
}
