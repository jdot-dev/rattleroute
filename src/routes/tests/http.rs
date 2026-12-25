//! Real HTTP on ephemeral loopback ports. Only the fixture supplies a cleartext
//! transport to the two HTTPS adapters, after production validation.
use super::*;
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use std::sync::{Arc, Mutex};
use tokio::{sync::Notify, task::JoinHandle};

const CLIENT: &str = "fixture-client-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEEPALIVE: &str = r#"{"id":"chatcmpl-keepalive","object":"chat.completion.chunk","created":0,"model":"keepalive","choices":[]}"#;

#[derive(Clone, Default)]
struct Mock {
    posts: Arc<Mutex<Vec<(String, String, Value)>>>,
    pause: Arc<Notify>,
    started: Arc<Notify>,
}

impl Mock {
    fn count(&self) -> usize {
        self.posts.lock().unwrap().len()
    }
}

async fn provider(
    State(mock): State<Mock>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    assert!(!headers.contains_key("x-injected"));
    let key = headers
        .get(header::AUTHORIZATION)
        .or_else(|| headers.get("x-api-key"))
        .unwrap()
        .to_str()
        .unwrap();
    mock.posts
        .lock()
        .unwrap()
        .push((uri.path().into(), key.into(), body.clone()));
    let prompt = body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap_or_default();
    let model = match (body["model"].as_str(), prompt) {
        (_, "wrong-model") => json!("other-model"),
        (Some("anthropic/claude-test"), _) => json!("claude-test"),
        _ => body["model"].clone(),
    };
    if key.ends_with("_A") {
        match prompt {
            "limit" => {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(header::RETRY_AFTER, "90")],
                    "private diagnostic",
                )
                    .into_response()
            }
            "invalid" => return (StatusCode::BAD_REQUEST, "private diagnostic").into_response(),
            "unavailable" => {
                return (StatusCode::SERVICE_UNAVAILABLE, "private diagnostic").into_response()
            }
            "auth" => return (StatusCode::UNAUTHORIZED, "private diagnostic").into_response(),
            "error" => return (StatusCode::BAD_GATEWAY, "private diagnostic").into_response(),
            "redirect" => {
                return (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(header::LOCATION, "/messages")],
                )
                    .into_response()
            }
            "bad" => {
                return Json(json!({"model":"bad","error":{"message":"private diagnostic"}}))
                    .into_response()
            }
            "slow" => {
                mock.started.notify_one();
                mock.pause.notified().await;
            }
            "refused" => {
                return (StatusCode::SERVICE_UNAVAILABLE, [("x-hk-stage", "refused")])
                    .into_response()
            }
            _ => (),
        }
    }
    if uri.path().ends_with("/messages") {
        assert_eq!(headers["anthropic-version"], "2023-06-01");
        return Json(json!({"type":"message","role":"assistant","model":model,"content":[{"type":"text","text":"welcome"}],
            "usage":{"input_tokens":9,"output_tokens":4},"stop_reason":"end_turn"})).into_response();
    }
    if body["stream"] == true {
        if prompt.starts_with("tool-") {
            let first = json!({"tool_calls":[{"index":0,"id":"call-one","type":"function","function":{"name":"look","arguments":"{"}}]});
            let second = json!({"tool_calls":[{"index":0,"function":{"name": if prompt=="tool-invalid" {"out"}else{"up"},"arguments":"}"}}]});
            let mut data = String::new();
            for (delta, reason) in [
                (first, Value::Null),
                (second, Value::Null),
                (json!({}), json!("tool_calls")),
            ] {
                let event = json!({"model":model,"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
                data.push_str(&format!("data: {event}\n\n"));
            }
            data.push_str("data: [DONE]\n\n");
            return ([(header::CONTENT_TYPE, "text/event-stream")], data).into_response();
        }
        let token = json!({"model":model,"choices":[{"index":0,"delta":{"role":"assistant","content":"ok","private":"secret"},"finish_reason":null}]});
        let mut finish =
            json!({"model":model,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
        if prompt == "switch-model" {
            finish["model"] = json!("other-model");
        }
        let tokens = json!({"model":model,"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}});
        let tail = if prompt == "cut" {
            ""
        } else {
            "data: [DONE]\r\n\r\n"
        };
        let prelude = if body["model"] == "anthropic/claude-test" {
            format!("data: {KEEPALIVE}\n\n")
        } else {
            String::new()
        };
        return (
            [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
            format!("{prelude}: hello\n\ndata: {token}\r\n\r\ndata: {finish}\n\ndata: {tokens}\n\n{tail}"),
        )
            .into_response();
    }
    let mut reply = json!({"model":model, "private":"secret",
        "choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}});
    if !body["tools"].is_null() {
        reply["choices"] = json!([{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{}"}}]},"finish_reason":"tool_calls"}]);
    }
    if !body["provider"].is_null() {
        reply["usage"]["is_byok"] = json!(false);
        reply["usage"]["cost"] = if prompt == "paid" {
            json!(0.2)
        } else {
            json!(0)
        };
        return ([("x-hk-stage", "settled")], Json(reply)).into_response();
    }
    Json(reply).into_response()
}

async fn launch(app: Router) -> (String, JoinHandle<()>) {
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
    (format!("http://{addr}/v1"), task)
}

struct Fixture {
    _dir: tempfile::TempDir,
    mock: Mock,
    tasks: [JoinHandle<()>; 2],
    path: std::path::PathBuf,
    root: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Fixture {
    async fn start(first: &str, second: &str, unpriced: bool) -> Self {
        Self::configured(first, second, unpriced, false).await
    }

    async fn configured(first: &str, second: &str, unpriced: bool, pinned: bool) -> Self {
        Self::with_attempts(first, second, unpriced, pinned, 2).await
    }

    async fn with_attempts(
        first: &str,
        second: &str,
        unpriced: bool,
        pinned: bool,
        attempts: usize,
    ) -> Self {
        let dir = folder();
        let path = dir.path().join("state");
        let mock = Mock::default();
        let (url, task) = launch(
            Router::new()
                .route(
                    "/v1/models",
                    get(|| async {
                        Json(json!({"data":[{"id":"z"},{"id":"z"},{"id":"a"},{"id":"bad model"}]}))
                    }),
                )
                .route("/v1/chat/completions", post(provider))
                .route("/v1/messages", post(provider))
                .with_state(mock.clone()),
        )
        .await;
        let mut m: Manifest = serde_json::from_value(json!({"port":20139,"state":path,
            "accounts":[account("a",first),account("b",second)],
            "routes":[{"id":"chat","access":"unpriced","max_attempts":attempts,
                "targets":[target("a"),target("b")]}]}))
        .unwrap();
        for (a, t) in m.accounts.iter().zip(m.routes[0].targets.iter_mut()) {
            if matches!(a.api, Api::Openai | Api::Local | Api::Relay) {
                t.stream = true;
                t.tools = true;
            }
        }
        if pinned {
            let primary = &mut m.routes[0].targets[0];
            primary.model = if first == "relay" {
                "anthropic/claude-test"
            } else {
                "claude-test"
            }
            .into();
            primary.expected_model = Some("claude-test".into());
        }
        m.routes[0].targets[1].priority = 1;
        m.validate().unwrap();
        for a in &mut m.accounts {
            a.base_url = url.clone();
        }
        m.load_keys(Some(CLIENT), |k| Some(format!("fake-{k}")))
            .unwrap();
        assert_eq!(
            dispatch::catalog(&m.accounts[0]).await.unwrap()["models"],
            json!(["a", "z"])
        );
        Store::init(&path).unwrap();
        let router = dispatch::app(
            m,
            Store::open(&path).unwrap(),
            CLIENT.into(),
            unpriced,
            None,
        )
        .unwrap();
        let (root, router) = launch(router).await;
        Self {
            _dir: dir,
            mock,
            tasks: [router, task],
            path,
            root,
        }
    }

    fn post(&self, prompt: &str) -> reqwest::RequestBuilder {
        self.request(
            json!({"model":"chat","messages":[{"role":"user","content":prompt}],"max_tokens":16}),
        )
    }

    fn request(&self, chat: Value) -> reqwest::RequestBuilder {
        crate::client(false)
            .unwrap()
            .post(format!("{}/chat/completions", self.root))
            .bearer_auth(CLIENT)
            .header("x-injected", "never-forward")
            .json(&chat)
    }

    async fn get(&self, path: &str) -> Value {
        crate::client(false)
            .unwrap()
            .get(format!("{}/{}", self.root, path))
            .bearer_auth(CLIENT)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn bounded_fallback_changes_authorization_and_protocol() {
    let f = Fixture::start("openai", "anthropic", true).await;
    assert_eq!(
        f.get("routes").await["routes"][0]["selected"]["account"],
        "a"
    );
    let res=f.request(json!({"model":"chat","messages":[{"role":"system","content":"brief"},{"role":"user","content":"limit"}],"max_tokens":16})).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-rr-account"], "b");
    let v: Value = res.json().await.unwrap();
    assert_eq!(v["rr"]["attempts"], 2);
    assert_eq!(v["rr"]["verified_zero"], false);
    assert_eq!(v["usage"]["total_tokens"], 13);
    assert!(!v.to_string().contains("private diagnostic"));
    assert_eq!(
        f.get("routes").await["routes"][0]["selected"]["account"],
        "b"
    );
    assert_eq!(f.post("next").send().await.unwrap().status(), 200);
    let data = Snapshot::read(&f.path).unwrap();
    assert!(data.usage("a").cooldown_until >= data.updated + 85);
    assert_eq!(data.usage("a").used, 1);
    assert_eq!(data.usage("b").completed, 2);
    assert_eq!(data.usage("b").completion_tokens, 8);
    let posts = f.mock.posts.lock().unwrap();
    assert_eq!(posts.len(), 3);
    assert_eq!(posts[0].0, "/v1/chat/completions");
    assert_eq!(posts[0].1, "Bearer fake-RR_KEY_A");
    assert_eq!(posts[1].0, "/v1/messages");
    assert_eq!(posts[1].1, "fake-RR_KEY_B");
    assert_eq!(posts[1].2["system"], "brief");
    assert_eq!(posts[2].1, posts[1].1);
    let file = fs::read_to_string(&f.path).unwrap();
    for secret in [
        "brief",
        "private diagnostic",
        "fake-RR_KEY",
        CLIENT,
        "welcome",
    ] {
        assert!(!file.contains(secret));
    }
}

#[tokio::test]
async fn pinned_replies_check_the_returned_id_before_settling_or_releasing_text() {
    for api in ["relay", "anthropic"] {
        let f = Fixture::configured(api, "local", true, true).await;
        let view = f.get("routes").await;
        assert_eq!(
            view["routes"][0]["candidates"][0]["expected_model"],
            "claude-test"
        );
        let success: Value = f.post("ok").send().await.unwrap().json().await.unwrap();
        let requested = if api == "relay" {
            "anthropic/claude-test"
        } else {
            "claude-test"
        };
        assert_eq!(f.mock.posts.lock().unwrap()[0].2["model"], requested);
        assert_eq!(success["model"], "claude-test");
        assert_eq!(success["rr"]["requested_model"], requested);
        assert_eq!(success["rr"]["expected_model"], success["model"]);
        assert_eq!(success["rr"]["verified_zero"], false);
        let t = &success["rr"]["timing_ms"];
        let sum: u64 = ["before_send", "upstream", "after_read"]
            .iter()
            .map(|k| t[*k].as_u64().unwrap())
            .sum();
        assert_eq!(t["total"], sum);

        let r = f.post("wrong-model").send().await.unwrap();
        assert_eq!(r.status(), 502);
        assert_eq!(r.headers()["x-rr-stage"], "pending");
        assert_eq!(r.headers()["x-rr-error"], "unverified_upstream_model");
        let error: Value = r.json().await.unwrap();
        assert_eq!(error["error"]["code"], "unverified_upstream_model");
        assert!(error.get("choices").is_none());
        assert!(!error.to_string().contains("other-model"));
        assert_eq!(f.mock.count(), 2);
        let state = Snapshot::read(&f.path).unwrap();
        assert_eq!(state.usage("a").pending, Some(2));
        assert_eq!(state.usage("a").completed, 1);
        assert_eq!(state.usage("b").used, 0);
    }
}

#[tokio::test]
async fn pinned_stream_checks_the_first_and_subsequent_events() {
    for prompt in ["ok", "wrong-model", "switch-model"] {
        let f = Fixture::configured("relay", "local", true, true).await;
        let result = f
            .request(json!({"model":"chat","stream":true,
            "messages":[{"role":"user","content":prompt}]}))
            .send()
            .await;
        if prompt == "ok" {
            let text = result.unwrap().text().await.unwrap();
            assert!(text.contains("claude-test") && text.ends_with("data: [DONE]\n\n"));
            assert!(!text.contains("keepalive"));
        } else if let Ok(mut response) = result {
            while let Ok(part) = response.chunk().await {
                let part = part.expect("a mismatched stream must not finish normally");
                let text = String::from_utf8_lossy(&part);
                assert!(!text.contains("other-model") && !text.contains("[DONE]"));
                assert_ne!(prompt, "wrong-model", "leaked a mismatched first frame");
            }
        }
        assert_eq!(f.mock.count(), 1);
        let state = Snapshot::read(&f.path).unwrap();
        assert_eq!(state.usage("a").pending.is_none(), prompt == "ok");
    }
}

#[test]
fn only_an_empty_relay_heartbeat_can_skip_the_model_check() {
    assert!(stream::relay_keepalive(KEEPALIVE));
    for invalid in [
        KEEPALIVE.replace("[]", "[{}]"),
        KEEPALIVE.replace("chatcmpl-keepalive", "chatcmpl-other"),
        KEEPALIVE.replace("chat.completion.chunk", "error"),
        KEEPALIVE.replace(r#""model":"keepalive""#, r#""model":"wrong""#),
        KEEPALIVE.replace(r#""choices""#, r#""choices":[{}],"choices""#),
        KEEPALIVE.replace(r#""choices""#, r#""error":{},"choices""#),
        KEEPALIVE.replace(r#""choices""#, r#""usage":{},"choices""#),
    ] {
        assert!(!stream::relay_keepalive(&invalid), "{invalid}");
    }
}

#[tokio::test]
async fn no_dispatch_without_opt_in_or_with_unsafe_input() {
    let off = Fixture::start("openai", "local", false).await;
    assert_eq!(off.post("hello").send().await.unwrap().status(), 503);
    assert_eq!(off.get("models").await["data"], json!([]));
    assert_eq!(off.mock.count(), 0);
    let f = Fixture::start("openai", "local", true).await;
    assert_eq!(f.get("models").await["data"][0]["id"], "chat");
    for (name, value, status) in [
        ("origin", "http://localhost", 400),
        ("x-hk-ticket", "1", 400),
        ("authorization", "Bearer another", 401),
    ] {
        assert_eq!(
            f.post("test")
                .header(name, value)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let unauthorized = crate::client(false)
        .unwrap()
        .get(format!("{}/routes", f.root))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);
    let message = json!([{"role":"user","content":"test"}]);
    for extra in [
        json!({"provider":"other"}),
        json!({"expected_model":"other"}),
        json!({"base_url":"https://provider.invalid"}),
        json!({"tools":[{"type":"web_search"}]}),
        json!({"tool_choice":"required"}),
        json!({"max_tokens":0}),
        json!({"stream_options":{"include_usage":true}}),
        json!({"n":2}),
        json!({"messages":[{"role":"user","content":[{"type":"image_url"}]}]}),
    ] {
        let mut v = json!({"model":"chat","messages":message});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(f.request(v).send().await.unwrap().status(), 400);
    }
    assert_eq!(
        f.request(json!({"model":"vendor/model:free","messages":message}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        f.request(json!({"model":"other","messages":message}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        f.post(&"x".repeat(crate::BODY_LIMIT))
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(f.mock.count(), 0);
    assert_eq!(Snapshot::read(&f.path).unwrap().sequence, 0);
}

#[tokio::test]
async fn no_replay_after_an_ambiguous_attempt() {
    for (api, prompt) in [
        ("openai", "error"),
        ("local", "bad"),
        ("relay", "limit"),
        ("checked", "paid"),
        ("local", "redirect"),
    ] {
        let f = Fixture::start(api, "local", true).await;
        let r = f.post(prompt).send().await.unwrap();
        assert_eq!(r.status(), 502);
        assert_eq!(r.headers()["x-rr-stage"], "pending");
        assert!(!r.text().await.unwrap().contains("private diagnostic"));
        assert_eq!(f.mock.count(), 1);
        assert_eq!(Snapshot::read(&f.path).unwrap().usage("a").pending, Some(1));
        let s = f.get("routes").await;
        assert_eq!(s["routes"][0]["selected"]["account"], "b");
        assert_eq!(s["routes"][0]["candidates"][1]["blocked"], "review");
        assert_eq!(
            f.post("new work").send().await.unwrap().headers()["x-rr-account"],
            "b"
        );
        assert_eq!(f.mock.count(), 2);
    }
}

#[tokio::test]
async fn checked_requests_only_fail_over_on_explicit_pre_dispatch_refusal() {
    let f = Fixture::start("checked", "local", true).await;
    let r: Value = f.post("ok").send().await.unwrap().json().await.unwrap();
    assert_eq!(r["rr"]["verified_zero"], true);
    assert_eq!(r["usage"]["cost"], 0);
    assert_eq!(
        f.post("refused").send().await.unwrap().headers()["x-rr-account"],
        "b"
    );
    assert_eq!(f.mock.count(), 3);
    let f = Fixture::start("checked", "local", true).await;
    assert_eq!(f.post("auth").send().await.unwrap().status(), 502);
    assert_eq!(f.mock.count(), 1);
}

#[tokio::test]
async fn concurrent_request_uses_other_account_and_never_overbooks() {
    let f = Fixture::start("local", "local", true).await;
    let slow = f.post("slow");
    let first = tokio::spawn(async move { slow.send().await.unwrap() });
    tokio::time::timeout(std::time::Duration::from_secs(5), f.mock.started.notified())
        .await
        .unwrap();
    let view = f.get("routes").await;
    assert_eq!(view["routes"][0]["candidates"][1]["blocked"], "busy");
    let r = f.post("other").send().await.unwrap();
    assert_eq!(r.headers()["x-rr-account"], "b");
    f.mock.pause.notify_one();
    assert_eq!(first.await.unwrap().headers()["x-rr-account"], "a");
    assert_eq!(f.post("ok").send().await.unwrap().status(), 200);
    assert_eq!(f.post("ok").send().await.unwrap().status(), 200);
    assert_eq!(f.post("over").send().await.unwrap().status(), 503);
    assert_eq!(f.mock.count(), 4);
}

#[tokio::test]
async fn tools_skip_incompatible_accounts_and_preserve_arguments() {
    let f = Fixture::start("anthropic", "openai", true).await;
    let body = json!({"model":"chat","messages":[{"role":"user","content":"question"}],
        "tools":[{"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}}],
        "tool_choice":{"type":"function","function":{"name":"lookup"}}});
    let r = f.request(body.clone()).send().await.unwrap();
    assert_eq!(r.headers()["x-rr-account"], "b");
    let v: Value = r.json().await.unwrap();
    assert_eq!(
        v["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        "{}"
    );
    assert_eq!(f.mock.count(), 1);
    assert_eq!(f.mock.posts.lock().unwrap()[0].2["tools"], body["tools"]);
}

#[tokio::test]
async fn stream_completes_once_or_leaves_a_pending_debit() {
    for prompt in ["ok", "cut"] {
        let f = Fixture::start("local", "local", true).await;
        let result = f
            .request(
                json!({"model":"chat","messages":[{"role":"user","content":prompt}],
            "stream":true,"stream_options":{"include_usage":true}}),
            )
            .send()
            .await;
        if prompt == "ok" {
            let res = result.unwrap();
            assert_eq!(res.headers()["x-rr-stage"], "streaming");
            let events = res.text().await.unwrap();
            assert!(events.contains(r#""content":"ok""#));
            assert!(!events.contains("secret"));
            assert!(events.ends_with("data: [DONE]\n\n"));
        } else if let Ok(response) = result {
            assert!(response.bytes().await.is_err());
        }
        assert_eq!(f.mock.count(), 1);
        let d = Snapshot::read(&f.path).unwrap();
        assert_eq!(d.usage("a").pending.is_some(), prompt == "cut");
        assert_eq!(
            d.usage("a").prompt_tokens,
            if prompt == "cut" { 0 } else { 3 }
        );
    }
}

#[tokio::test]
async fn every_preset_rotates_under_one_alias_with_its_own_authorization() {
    let dir = folder();
    let path = dir.path().join("state");
    let mock = Mock::default();
    let (stub, task) = launch(
        Router::new()
            .fallback(post(provider))
            .with_state(mock.clone()),
    )
    .await;
    let mut accounts = Vec::new();
    let mut targets = Vec::new();
    let mut expected = Vec::new();
    for (i, p) in providers::PRESETS.iter().enumerate() {
        assert!(p.docs.starts_with("https://"));
        let key = format!("RR_KEY_TEST_{i}");
        accounts.push(json!({"id":p.id, "provider":p.id, "daily":1, "rpm":1,"key_env": key}));
        targets.push(target(p.id));
        let (path, auth) = match p.api {
            Api::Anthropic => ("messages", format!("fake-{key}")),
            Api::Openai => ("chat/completions", format!("Bearer fake-{key}")),
            _ => panic!("invalid preset API"),
        };
        let prefix = reqwest::Url::parse(p.base_url).unwrap();
        expected.push((
            format!("{}/{path}", prefix.path().trim_end_matches('/')),
            auth,
        ));
    }
    let mut data = json!({"port":20139,"state":path,"accounts":accounts,
        "routes":[{"id":"chat","access":"unpriced","targets":targets}]});
    for (key, value) in [
        ("provider", "unknown"),
        ("api", "openai"),
        ("base_url", "https://other.invalid"),
    ] {
        let mut invalid_config = data.clone();
        invalid_config["accounts"][0][key] = json!(value);
        assert!(invalid(invalid_config));
    }
    let mut m: Manifest = serde_json::from_value(data.take()).unwrap();
    m.validate().unwrap();
    m.load_keys(Some(CLIENT), |k| Some(format!("fake-{k}")))
        .unwrap();
    for (a, p) in m.accounts.iter_mut().zip(providers::PRESETS) {
        assert_eq!(a.base_url, p.base_url);
        let upstream = reqwest::Url::parse(&a.base_url).unwrap();
        assert_eq!(upstream.scheme(), "https");
        a.base_url = format!(
            "{}{}",
            stub.strip_suffix("/v1").unwrap(),
            upstream.path().trim_end_matches('/')
        );
    }
    Store::init(&path).unwrap();
    let (root, router) =
        launch(dispatch::app(m, Store::open(&path).unwrap(), CLIENT.into(), true, None).unwrap())
            .await;
    let f = Fixture {
        _dir: dir,
        mock,
        tasks: [router, task],
        path,
        root,
    };
    for p in providers::PRESETS {
        let r = f.post("test").send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{}", p.id);
        assert_eq!(r.headers()["x-rr-account"], p.id);
        assert_eq!(r.json::<Value>().await.unwrap()["rr"]["provider"], p.id);
    }
    assert_eq!(
        f.post("test").send().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let seen = f
        .mock
        .posts
        .lock()
        .unwrap()
        .iter()
        .map(|(path, key, _)| (path.clone(), key.clone()))
        .collect::<Vec<_>>();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn invalid_payload_is_not_replayed_and_does_not_disable_the_account() {
    let f = Fixture::start("openai", "openai", true).await;
    let r = f.post("invalid").send().await.unwrap();
    assert_eq!(r.status(), 400);
    assert!(!r.text().await.unwrap().contains("private diagnostic"));
    assert_eq!(f.mock.count(), 1);
    assert_eq!(
        f.post("ok").send().await.unwrap().headers()["x-rr-account"],
        "a"
    );
    let d = Snapshot::read(&f.path).unwrap();
    assert_eq!(d.usage("a").used, 2);
    assert_eq!(d.usage("a").usage_reports, 1);
}

#[tokio::test]
async fn streamed_tool_name_must_resolve_to_a_declared_function() {
    for valid in [true, false] {
        let f = Fixture::start("openai", "openai", true).await;
        let prompt = if valid { "tool-good" } else { "tool-invalid" };
        let result = f
            .request(
                json!({"model":"chat","stream":true,"messages":[{"role":"user","content":prompt}],
            "tools":[{"type":"function","function":{"name":"lookup"}}]}),
            )
            .send()
            .await;
        if valid {
            let s = result.unwrap().text().await.unwrap();
            assert!(s.contains("call-one") && s.ends_with("data: [DONE]\n\n"));
        } else if let Ok(response) = result {
            assert!(response.bytes().await.is_err());
        }
        assert_eq!(f.mock.count(), 1);
        let d = Snapshot::read(&f.path).unwrap();
        assert_eq!(d.usage("a").pending.is_none(), valid);
        assert_eq!(d.usage("a").usage_reports, 0);
    }
}

#[tokio::test]
async fn refusal_diagnostics_distinguish_prereservation_and_upstream_attempts() {
    let f = Fixture::with_attempts("openai", "local", true, false, 1).await;
    let r = f.request(json!({"model":"chat","messages":[{"role":"user","content":"oversized output"}],"max_tokens":4097})).send().await.unwrap();
    assert_eq!(r.status(), 503);
    assert_eq!(r.headers()["x-rr-stage"], "refused");
    assert_eq!(r.headers()["x-rr-error"], "no_eligible_target");
    assert!(r.headers().get(header::RETRY_AFTER).is_none());
    let body: Value = r.json().await.unwrap();
    assert_eq!(
        body["error"]["diagnostic"],
        json!({
            "reason":"output_limit","dispatch":"not_dispatched","local_debits":0,"retry_after_seconds":null
        })
    );
    assert_eq!(f.mock.count(), 0);
    assert_eq!(Snapshot::read(&f.path).unwrap().sequence, 0);

    let r = f.post("limit").send().await.unwrap();
    assert_eq!(r.status(), 503);
    assert_eq!(r.headers()["x-rr-error"], "upstream_refused");
    assert_eq!(r.headers()[header::RETRY_AFTER], "90");
    let body: Value = r.json().await.unwrap();
    assert_eq!(
        body["error"]["diagnostic"],
        json!({
            "reason":"rate_limited","dispatch":"upstream_response","local_debits":1,"retry_after_seconds":90
        })
    );
    assert!(!body.to_string().contains("private diagnostic"));
    assert_eq!(f.mock.count(), 1);
    let ledger = Snapshot::read(&f.path).unwrap();
    assert_eq!(ledger.sequence, 1);
    assert_eq!(ledger.usage("a").used, 1);
    assert_eq!(ledger.usage("a").pending, None);

    let f = Fixture::start("openai", "local", true).await;
    let r = f.post("invalid").send().await.unwrap();
    assert_eq!(r.status(), 400);
    assert_eq!(r.headers()["x-rr-error"], "upstream_rejected_request");
    assert!(r.headers().get(header::RETRY_AFTER).is_none());
    let body: Value = r.json().await.unwrap();
    assert_eq!(
        body["error"]["diagnostic"],
        json!({
            "reason":"invalid_upstream_request","dispatch":"upstream_response","local_debits":1,"retry_after_seconds":null
        })
    );
    assert!(!body.to_string().contains("private diagnostic"));
    assert_eq!(f.mock.count(), 1);
    let ledger = Snapshot::read(&f.path).unwrap();
    assert_eq!(ledger.sequence, 1);
    assert_eq!(ledger.usage("a").used, 1);
    assert_eq!(ledger.usage("a").pending, None);

    let f = Fixture::start("openai", "local", true).await;
    let r = f.post("unavailable").send().await.unwrap();
    assert_eq!(r.status(), 502);
    assert_eq!(r.headers()["x-rr-stage"], "pending");
    assert!(r.headers().get(header::RETRY_AFTER).is_none());
    let body: Value = r.json().await.unwrap();
    assert_eq!(
        body["error"]["diagnostic"],
        json!({
            "reason":"review_pending_attempt","dispatch":"uncertain","local_debits":1,"retry_after_seconds":null
        })
    );
    assert!(!body.to_string().contains("private diagnostic"));
    assert_eq!(f.mock.count(), 1);
    let ledger = Snapshot::read(&f.path).unwrap();
    assert_eq!(ledger.sequence, 1);
    assert_eq!(ledger.usage("a").used, 1);
    assert_eq!(ledger.usage("a").pending, Some(1));
}

#[tokio::test]
async fn dashboard_assets_are_local_and_never_weaken_api_auth() {
    let fixture = Fixture::start("openai", "local", true).await;
    let base = fixture.root.strip_suffix("/v1").unwrap();
    let http = crate::client(false).unwrap();
    for (path, mime) in [
        ("/dashboard", "text/html"),
        ("/dashboard/assets/dashboard.css", "text/css"),
        ("/dashboard/assets/dashboard.js", "text/javascript"),
    ] {
        let reply = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(reply.status(), 200);
        assert!(reply.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with(mime));
        assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
        let csp = reply.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(
            csp.contains("connect-src 'self'")
                && csp.contains("frame-ancestors 'none'")
                && csp.contains("form-action 'none'")
        );
        let body = reply.text().await.unwrap();
        assert!(!body.contains(CLIENT) && !body.contains("fake-RR_KEY"));
    }
    assert_eq!(
        http.get(format!("{base}/v1/routes"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        http.get(format!("{base}/v1/models"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        http.post(format!("{base}/dashboard"))
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    let routes = fixture.get("routes").await;
    assert_eq!(routes["source"], "live");
    assert_eq!(routes["sequence"], 0);
    assert_eq!(fixture.get("models").await["data"][0]["id"], "chat");
    assert_eq!(fixture.mock.count(), 0);
    assert_eq!(Snapshot::read(&fixture.path).unwrap().sequence, 0);
}
