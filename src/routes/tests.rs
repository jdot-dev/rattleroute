use super::{
    chat::Chat,
    config::{Api, Strategy},
    *,
};
use serde_json::{json, Value};
use std::fs;

fn account(id: &str, api: &str) -> Value {
    let url = match api {
        "openai" | "anthropic" => "https://provider.invalid/v1",
        _ => "http://127.0.0.1:9876/v1",
    };
    json!({"id":id,"api":api,"base_url":url,"daily":3,"rpm":2,
        "key_env":format!("RR_KEY_{}",id.to_uppercase())})
}

fn target(id: &str) -> Value {
    json!({"account":id,"model":"vendor/model:free","max_tokens":4096})
}

fn manifest() -> Value {
    json!({"state":"/state/accounts","port":20139,
        "accounts":[account("a","local"),account("b","openai"),account("c","checked")],
        "routes":[{"id":"chat","access":"unpriced","targets":[target("a"),target("b"),target("c")]}]})
}

fn config() -> Manifest {
    let mut m: Manifest = serde_json::from_value(manifest()).unwrap();
    m.validate().unwrap();
    m.load_keys(Some("client-fixture"), |k| Some(format!("mock-{k}")))
        .unwrap();
    m
}

fn invalid(v: Value) -> bool {
    serde_json::from_value::<Manifest>(v).map_or(true, |m| m.validate().is_err())
}

#[test]
fn expected_model_is_an_exact_operator_setting() {
    for bad in [
        json!(""),
        json!("a b"),
        json!("claude-*"),
        json!(42),
        Value::Null,
    ] {
        let mut m = manifest();
        m["routes"][0]["targets"][0]["expected_model"] = bad;
        assert!(invalid(m));
    }
    let mut m = manifest();
    m["routes"][0]["targets"][2]["expected_model"] = json!("different");
    assert!(invalid(m), "checked routes already enforce their own model");

    let pinned = Some("claude-test");
    assert!(chat::model_matches(br#"{"model":"claude-test"}"#, pinned));
    assert!(chat::model_matches(br#" {"model":"claude-test"}"#, pinned));
    for body in [
        r#"{}"#,
        r#"["claude-test"]"#,
        r#"{"model":null}"#,
        r#"{"model":"Claude-test"}"#,
        r#"{"model":"claude-test-latest"}"#,
        r#"{"model":"other","model":"claude-test"}"#,
        r#"{"model":"claude-test","mo\u0064el":"claude-test"}"#,
        r#"{"other":{"model":"claude-test"}}"#,
    ] {
        assert!(!chat::model_matches(body.as_bytes(), pinned), "{body}");
    }
}

#[test]
fn endpoints_and_capabilities_are_operator_owned() {
    for (pointer, value) in [
        ("/accounts/0/base_url", json!("https://provider.invalid/v1")),
        ("/accounts/0/base_url", json!("http://127.0.0.1:20139/v1")),
        ("/accounts/0/base_url", json!("http://localhost:8000/v1")),
        ("/accounts/0/base_url", json!("http://127.1:8000/v1")),
        ("/accounts/1/base_url", json!("http://provider.invalid/v1")),
        (
            "/accounts/1/base_url",
            json!("https://user:pw@provider.invalid/v1"),
        ),
        (
            "/accounts/1/base_url",
            json!("https://provider.invalid/v1?foo=1"),
        ),
        (
            "/accounts/1/base_url",
            json!("https://provider.invalid/v1/../other"),
        ),
        (
            "/accounts/1/base_url",
            json!("https://provider.invalid/v1#fragment"),
        ),
        (
            "/accounts/1/base_url",
            json!("https://provider.invalid\\@other.invalid"),
        ),
        ("/accounts/1/key_env", json!("RR_CLIENT_KEY")),
        ("/accounts/1/key_env", json!("RR_KEY_A")),
        ("/accounts/2/key_env", Value::Null),
        ("/accounts/0/daily", json!(0)),
        ("/accounts/2/rpm", json!(601)),
        ("/routes/0/access", json!("local")),
        ("/routes/0/access", json!("checked")),
        ("/routes/0/targets/1/account", json!("other")),
        ("/routes/0/targets/2/model", json!("vendor/paid")),
        ("/routes/0/targets/2/max_tokens", json!(4097)),
        ("/routes/0/id", json!("bad/name")),
    ] {
        let mut data = manifest();
        *data.pointer_mut(pointer).unwrap() = value;
        assert!(invalid(data), "{pointer}");
    }
    let mut data = manifest();
    data["accounts"][0]["token"] = json!("never_inline");
    assert!(invalid(data));
    let mut data = manifest();
    data["routes"][0]["targets"][2]["stream"] = json!(true);
    assert!(invalid(data));
    let mut m = config();
    assert!(m
        .load_keys(Some("duplicate"), |_| Some("duplicate".into()))
        .is_err());
    assert!(m.load_keys(None, |_| Some("duplicate".into())).is_err());
}

#[test]
fn preview_enforces_access_and_selection_across_many_accounts() {
    let mut m = manifest();
    let ids: Vec<_> = (0..64).map(|n| format!("acct{n}")).collect();
    m["accounts"] = json!(ids
        .iter()
        .map(|id| account(id, "openai"))
        .collect::<Vec<_>>());
    m["routes"][0]["targets"] = json!(ids.iter().map(|id| target(id)).collect::<Vec<_>>());
    m["routes"][0]["targets"][22]["tools"] = json!(true);
    m["routes"][0]["targets"][22]["stream"] = json!(true);
    m["routes"][0]["targets"][22]["max_input_bytes"] = json!(8192);
    let mut config: Manifest = serde_json::from_value(m).unwrap();
    config.validate().unwrap();
    config
        .load_keys(None, |k| (k != "RR_KEY_ACCT0").then(|| k.to_owned()))
        .unwrap();
    let mut data = Snapshot::default();
    data.accounts
        .entry("acct1".into())
        .or_default()
        .cooldown_until = 100;
    let mut p = Plan {
        manifest: &config,
        data: &data,
        at: 10,
        allow_unpriced: false,
    };
    let r = &config.routes[0];
    assert!(p.inspect(r, Needs::default())["selected"].is_null());
    p.allow_unpriced = true;
    let view = p.inspect(r, Needs::default());
    assert_eq!(view["candidates"].as_array().unwrap().len(), 64);
    assert_eq!(view["selected"]["account"], "acct2");
    let mut needs = Needs {
        tools: true,
        stream: true,
        bytes: 8192,
        tokens: 4096,
        ..Needs::default()
    };
    assert_eq!(p.inspect(r, needs)["selected"]["account"], "acct22");
    needs.bytes += 1;
    assert!(p.inspect(r, needs)["selected"].is_null());
    needs.bytes = 1;
    needs.tokens += 1;
    assert!(p.inspect(r, needs)["selected"].is_null());
    assert!(!view.to_string().contains("RR_KEY"));
}

#[test]
fn priority_then_fairness_or_latency_and_quota_windows() {
    let mut m = config();
    let mut d = Snapshot::default();
    for (id, last, ms) in [("a", 1, 400), ("b", 2, 180), ("c", 3, 45)] {
        let u = d.accounts.entry(id.into()).or_default();
        u.last = last;
        u.latency_ms = ms;
    }
    let pick = |m: &Manifest, d: &Snapshot, at| {
        let plan = Plan {
            manifest: m,
            data: d,
            at,
            allow_unpriced: true,
        };
        plan.inspect(&m.routes[0], Needs::default())["selected"]["account"].clone()
    };
    assert_eq!(pick(&m, &d, 100), "a");
    m.routes[0].strategy = Strategy::Latency;
    assert_eq!(pick(&m, &d, 100), "c");
    m.routes[0].targets[2].priority = 1;
    assert_eq!(pick(&m, &d, 100), "b");
    d.accounts.get_mut("b").unwrap().recent = vec![40, 60];
    assert_eq!(pick(&m, &d, 99), "a");
    assert_eq!(pick(&m, &d, 100), "b");
    d.accounts.get_mut("b").unwrap().used = 3;
    assert_eq!(pick(&m, &d, 86399), "a");
    assert_eq!(pick(&m, &d, 86400), "b");
}

#[test]
fn translate_system_usage_and_stop_reason_without_exposing_thinking() {
    let m = config();
    let t = &m.routes[0].targets[0];
    let c:Chat=serde_json::from_value(json!({"model":"chat","messages":[
        {"role":"system","content":"be brief"},{"role":"user","content":"question"}],"max_completion_tokens":42})).unwrap();
    assert_eq!(c.needs(151).unwrap().tokens, 42);
    let req = c.request(t, Api::Anthropic);
    assert_eq!(req["system"], "be brief");
    assert_eq!(req["messages"].as_array().unwrap().len(), 1);
    assert!(req.get("provider").is_none());
    let reply = json!({"type":"message","role":"assistant","model":"actual","content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"ok"}],
        "usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":3,"cache_creation_input_tokens":1},"stop_reason":"end_turn"});
    let v = c
        .reply(&serde_json::to_vec(&reply).unwrap(), t, Api::Anthropic)
        .unwrap();
    assert_eq!(v["usage"]["total_tokens"], 16);
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    assert!(!v.to_string().contains("private"));
    let body = c.request(t, Api::Checked);
    assert_eq!(body["provider"]["max_price"]["prompt"], 0);
    assert_eq!(body["provider"]["allow_fallbacks"], false);
    assert_eq!(body["model"], "openrouter/vendor/model:free");
    let mut receipt = json!({"model":body["model"],"usage":{"is_byok":false,"prompt_tokens":3,"completion_tokens":1,"total_tokens":4,"cost":0},
        "choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]});
    let checked = |r: &Value| c.reply(&serde_json::to_vec(r).unwrap(), t, Api::Checked);
    assert!(checked(&receipt).is_some());
    receipt["usage"]["cost"] = json!(0.01);
    assert!(checked(&receipt).is_none());
}

#[cfg(unix)]
fn folder() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn pending_attempt_survives_reopen_and_review_never_refunds() {
    let m = config();
    let a = &m.accounts[0];
    let dir = folder();
    let path = dir.path().join("counts");
    Store::init(&path).unwrap();
    assert!(Store::init(&path).is_err());
    let mut s = Store::open(&path).unwrap();
    assert!(Store::open(&path).is_err());
    let at = now().unwrap();
    let p = s.reserve(a, at, None, None).await.unwrap();
    assert_eq!(s.data.usage("a").blocked(a, at), Some("busy"));
    assert!(s.reserve(a, at, None, None).await.is_err());
    let id = p.id;
    drop(p);
    assert_eq!(s.data.usage("a").blocked(a, at), Some("review"));
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let u = s.data.usage("a");
    assert_eq!(u.blocked(a, at + 86400), Some("review"));
    assert_eq!(u.remaining(a, at), (2, 1));
    assert!(s.finish("a", id + 1, Outcome::Reviewed).is_err());
    s.finish("a", id, Outcome::Reviewed).unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.data.usage("a").remaining(a, at), (2, 1));
    assert!(s.finish("a", id, Outcome::Reviewed).is_err());
    assert!(!fs::read_to_string(&path).unwrap().contains("mock-"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_damaged_or_replaced_state_cannot_authorize_another_post() {
    let m = config();
    let dir = folder();
    let path = dir.path().join("counts");
    Store::init(&path).unwrap();
    let mut s = Store::open(&path).unwrap();
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    Store::init(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(s
        .reserve(&m.accounts[0], now().unwrap(), None, None)
        .await
        .is_err());
    assert!(s
        .reserve(&m.accounts[1], now().unwrap(), None, None)
        .await
        .is_err());
    assert!(s.current().is_err());
    fs::write(&path, &original[..original.len() - 1]).unwrap();
    assert!(Snapshot::read(&path).is_err());
    assert!(Store::open(&path).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn grant_replacement_disables_only_that_account() {
    use std::os::unix::fs::PermissionsExt;
    let mut m = config();
    let dir = folder();
    let path = dir.path().join("lease");
    let grant = |revision: &str| {
        fs::write(
            &path,
            json!({"revision":revision,"expires_at":now().unwrap()+300}).to_string(),
        )
        .unwrap()
    };
    grant("1");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    m.accounts[0].lease = Some(path.clone());
    m.load_keys(None, |s| Some(s.to_owned())).unwrap();
    let a = &m.accounts[0];
    let data = Snapshot::default();
    assert!(data.usage("a").blocked(a, now().unwrap()).is_none());
    grant("2");
    assert_eq!(
        data.usage("a").blocked(a, now().unwrap()),
        Some("lease_closed")
    );
    assert!(data
        .usage("b")
        .blocked(&m.accounts[1], now().unwrap())
        .is_none());
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "set HK_TEST_POLICY and HK_TEST_SHA256 to a trusted verified program"]
async fn rattle_verifies_route_debit() {
    let m = config();
    let dir = folder();
    let path = dir.path().join("counts");
    Store::init(&path).unwrap();
    let mut s = Store::open(&path).unwrap();
    let mut a = m.accounts.into_iter().next().unwrap();
    a.daily = 5000;
    a.rpm = 90;
    let checker = Checker::open(
        Path::new(&env::var("HK_TEST_POLICY").unwrap()),
        &env::var("HK_TEST_SHA256").unwrap(),
    )
    .unwrap();
    let p = s
        .reserve(&a, now().unwrap(), Some(&checker), None)
        .await
        .unwrap();
    assert_eq!(s.data.usage("a").pending, Some(p.id));
}

#[cfg(unix)]
#[tokio::test]
async fn round_robin_keeps_priority_tier_cursors_and_handles_manifest_edits() {
    let mut raw = manifest();
    for (index, id) in ["a", "b", "c"].into_iter().enumerate() {
        raw["accounts"][index] = account(id, "local");
    }
    raw["accounts"]
        .as_array_mut()
        .unwrap()
        .push(account("d", "local"));
    let r = &mut raw["routes"][0];
    r["strategy"] = json!("round-robin");
    r["targets"].as_array_mut().unwrap().push(target("d"));
    for index in 0..4 {
        r["targets"][index]["priority"] = json!(if index >= 2 { 1 } else { 0 });
        r["targets"][index]["max_tokens"] = json!(if index < 2 { 1024 } else { 4096 });
    }
    let mut m: Manifest = serde_json::from_value(raw).unwrap();
    m.validate().unwrap();
    m.load_keys(None, |k| Some(format!("test-{k}"))).unwrap();
    let dir = folder();
    let path = dir.path().join("counts");
    Store::init(&path).unwrap();
    let mut store = Store::open(&path).unwrap();
    let pick = |m: &Manifest, store: &Store, tokens| {
        let plan = Plan {
            manifest: m,
            data: store.current().unwrap(),
            at: now().unwrap(),
            allow_unpriced: true,
        };
        plan.inspect(
            &m.routes[0],
            Needs {
                tokens,
                ..Needs::default()
            },
        )["selected"]["account"]
            .clone()
    };
    assert_eq!(pick(&m, &store, 512), "a");
    assert_eq!(pick(&m, &store, 2048), "c");
    for (index, priority) in [(0, 0), (2, 1)] {
        let a = &m.accounts[index];
        let t = &m.routes[0].targets[index];
        let p = store
            .reserve(a, now().unwrap(), None, Some(("chat", priority, &t.model)))
            .await
            .unwrap();
        store
            .finish(
                &a.id,
                p.id,
                Outcome::Done {
                    ms: 1,
                    tokens: None,
                },
            )
            .unwrap();
        drop(p);
    }
    assert_eq!(pick(&m, &store, 512), "b");
    assert_eq!(pick(&m, &store, 2048), "d");
    // Restart and a target rename in one priority tier must not reset
    // its account debit or the other tier's position.
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(pick(&m, &store, 512), "b");
    assert_eq!(pick(&m, &store, 2048), "d");
    m.routes[0].targets[2].model = "new/model:free".into();
    assert_eq!(pick(&m, &store, 2048), "c");
    assert_eq!(pick(&m, &store, 512), "b");
    assert_eq!(store.current().unwrap().sequence, 2);
    assert_eq!(store.current().unwrap().usage("c").used, 1);
}

#[cfg(unix)]
mod http;

#[test]
fn tool_history_must_match_outstanding_calls() {
    let needs = |messages: Value| {
        let request: Chat =
            serde_json::from_value(json!({"model":"chat","messages":messages})).unwrap();
        request.needs(200)
    };
    let question = json!({"role":"user","content":"question"});
    let call = json!({"role":"assistant","tool_calls":[{"id":"id0","type":"function",
        "function":{"name":"find","arguments":"{}"}}]});
    let result = json!({"role":"tool","tool_call_id":"id0","content":"found"});
    assert!(needs(json!([question, call, result])).unwrap().tools);
    assert!(needs(json!([question, result])).is_none());
    assert!(needs(json!([question, call, question])).is_none());
    assert!(needs(json!([question, call, result, result])).is_none());
    let wrong = json!({"role":"tool","tool_call_id":"other","content":"wrong"});
    assert!(needs(json!([question, call, wrong])).is_none());
}
