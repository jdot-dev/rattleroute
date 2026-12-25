use super::*;
use crate::routes::{dispatch, state::Store};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

const KEY: &str = "test-client-key-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Fixture {
    _dir: tempfile::TempDir,
    source: PathBuf,
    state: PathBuf,
    lease: PathBuf,
    patch: PathBuf,
    output: PathBuf,
}
fn private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
impl Fixture {
    fn new(port: u16) -> Self {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let p = dir.path();
        let state = p.join("attempts");
        let source = p.join("routes.json");
        let lease = p.join("fixture-lease");
        let document = json!({
            "port":port,"state":state,
            "accounts":[
                {"id":"a","api":"local","base_url":"http://127.0.0.1:1/v1","daily":9,"rpm":3},
                {"id":"b","api":"local","base_url":"http://127.0.0.1:2/v1","daily":9,"rpm":3},
                {"id":"relay","api":"relay","base_url":"http://127.0.0.1:3/v1","daily":5,"rpm":1,
                 "key_env":"RR_KEY_FIXTURE", "lease":lease}],
            "routes":[
                {"id":"local","access":"local","strategy":"balanced","max_attempts":2,
                 "targets":[
                    {"account":"a","model":"only-a","max_tokens":500,"stream":true},
                    {"account":"b","model":"only-b","max_tokens":600,"priority":1,"max_input_bytes":1024,"tools":true}]},
                {"id":"cloud","access":"unpriced","targets":[
                    {"account":"relay","model":"fixture","max_tokens":256}]}]});
        private(&source, &serde_json::to_vec(&document).unwrap());
        Store::init(&state).unwrap();
        let patch = p.join("draft.json");
        let output = p.join("candidate.json");
        Self {
            _dir: dir,
            source,
            state,
            lease,
            patch,
            output,
        }
    }
    fn manifest(&self) -> Manifest {
        Manifest::read(&self.source).unwrap()
    }
    fn draft(&self) -> Value {
        json!({"revision":self.manifest().revision,
        "route":{"id":"local","strategy":"priority",
            "targets":[
                {"account":"b","model":"only-b","priority":0},
                {"account":"a","model":"only-a","priority":4}
            ]}})
    }
    fn write_patch(&self, value: &Value) {
        private(&self.patch, &serde_json::to_vec(value).unwrap())
    }
}

#[test]
fn draft_is_a_permutation_of_existing_targets() {
    let f = Fixture::new(21091);
    let manifest = f.manifest();
    let d = f.draft();
    let parsed = |value: Value| parse_patch(&serde_json::to_vec(&value).unwrap());
    assert!(projection(&manifest).unwrap()["strategies"]
        .as_array()
        .unwrap()
        .contains(&json!("round-robin")));
    let mut rotation = d.clone();
    rotation["route"]["strategy"] = json!("round-robin");
    let rotation = draft(&manifest, parsed(rotation).unwrap()).unwrap();
    assert!(rotation.route.strategy == Strategy::RoundRobin);
    assert_eq!(rotation.after["strategy"], "round-robin");
    let proposal = draft(&manifest, parsed(d.clone()).unwrap()).unwrap();
    assert_eq!(proposal.before["targets"][0]["account"], "a");
    assert_eq!(proposal.after["targets"][0]["account"], "b");
    assert_eq!(proposal.route.targets[0].max_tokens, 600);
    assert_eq!(proposal.route.targets[0].max_input_bytes, Some(1024));
    assert!(proposal.route.targets[0].tools);
    assert_eq!(proposal.route.max_attempts, Some(2));
    assert_eq!(proposal.response(json!(null))["changed"], true);
    let mut bad = d.clone();
    bad["route"]["access"] = json!("unpriced");
    assert!(matches!(parsed(bad), Err(EditError::Invalid)));
    let mut bad = d.clone();
    bad["route"]["targets"][0]["max_tokens"] = json!(999);
    assert!(matches!(parsed(bad), Err(EditError::Invalid)));
    for bad in [
        json!([{"account":"a","model":"only-a","priority":0},{"account":"a","model":"only-a","priority":1}]),
        json!([{"account":"a","model":"only-a","priority":0},{"account":"b","model":"replacement","priority":1}]),
        json!([{"account":"a","model":"only-a","priority":0},{"account":"relay","model":"fixture","priority":1}]),
        json!([{"account":"a","model":"only-a","priority":0}]),
    ] {
        let mut v = d.clone();
        v["route"]["targets"] = bad;
        assert!(matches!(
            draft(&manifest, parsed(v).unwrap()),
            Err(EditError::Invalid)
        ));
    }
    let mut bad = d.clone();
    bad["route"]["targets"][0]["priority"] = json!(65536);
    assert!(matches!(parsed(bad), Err(EditError::Invalid)));
    let mut bad = d.clone();
    bad["route"]["strategy"] = json!("random-unsupported");
    assert!(matches!(parsed(bad), Err(EditError::Invalid)));
    let mut bad = d.clone();
    bad["revision"] = json!("0".repeat(64));
    assert!(matches!(
        draft(&manifest, parsed(bad).unwrap()),
        Err(EditError::Stale)
    ));
    let mut bad = d;
    bad["route"]["id"] = json!("unknown");
    assert!(matches!(
        draft(&manifest, parsed(bad).unwrap()),
        Err(EditError::Unknown)
    ));
}

#[test]
fn staging_is_private_create_only_and_checks_source_revision() {
    let f = Fixture::new(21091);
    let source = fs::read(&f.source).unwrap();
    let state = fs::read(&f.state).unwrap();
    f.write_patch(&f.draft());
    for output in [&f.source, &f.patch, &f.state, &f.lease] {
        assert!(stage(&f.source, &f.patch, output).is_err());
    }
    assert!(!f.lease.exists());
    let result = stage(&f.source, &f.patch, &f.output).unwrap();
    assert_eq!(result["staged"], true);
    assert_eq!(result["applied"], false);
    assert_eq!(result["source_revision"], f.manifest().revision);
    let output = fs::read(&f.output).unwrap();
    let staged = Manifest::read(&f.output).unwrap();
    assert_eq!(result["staged_revision"], staged.revision);
    assert_eq!(
        fs::metadata(&f.output).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    let before: Value = serde_json::from_slice(&source).unwrap();
    let after: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(before["accounts"], after["accounts"]);
    assert_eq!(before["state"], after["state"]);
    assert_eq!(before["port"], after["port"]);
    assert_eq!(before["routes"][1], after["routes"][1]);
    let mut expected = before["routes"][0]["targets"][1].clone();
    expected["priority"] = json!(0);
    assert_eq!(expected, after["routes"][0]["targets"][0]);
    assert_eq!(fs::read(&f.source).unwrap(), source);
    assert_eq!(fs::read(&f.state).unwrap(), state);
    assert!(stage(&f.source, &f.patch, &f.output).is_err());
    assert_eq!(fs::read(&f.output).unwrap(), output);
    let link = f.output.with_file_name("link.json");
    std::os::unix::fs::symlink(&f.state, &link).unwrap();
    assert!(stage(&f.source, &f.patch, &link).is_err());
    assert_eq!(fs::read(&f.state).unwrap(), state);

    // Even a whitespace-only change invalidates an already-issued revision.
    let mut changed = source;
    changed.push(b'\n');
    private(&f.source, &changed);
    let rejected = f.output.with_file_name("stale.json");
    assert_eq!(
        stage(&f.source, &f.patch, &rejected).unwrap_err(),
        "stale_revision"
    );
    assert!(!rejected.exists());
    assert_eq!(fs::read(&f.state).unwrap(), state);
    assert_eq!(fs::read(&f.source).unwrap(), changed);
}

#[tokio::test]
async fn http_config_preview_uses_existing_guard_and_never_mutates() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let f = Fixture::new(addr.port());
    let mut manifest = f.manifest();
    manifest
        .load_keys(Some(KEY), |_| {
            Some("fixture-provider-credential-only".to_owned())
        })
        .unwrap();
    let source = fs::read(&f.source).unwrap();
    let state = fs::read(&f.state).unwrap();
    let app = dispatch::app(
        manifest,
        Store::open(&f.state).unwrap(),
        KEY.into(),
        false,
        None,
    )
    .unwrap();
    let serve = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");
    let path = format!("{base}/v1/routes/config");
    let preview = format!("{path}/preview");
    let client = crate::client(false).unwrap();
    assert_eq!(client.get(&path).send().await.unwrap().status(), 401);
    let config = client.get(&path).bearer_auth(KEY).send().await.unwrap();
    assert_eq!(config.headers()["cache-control"], "no-store");
    let body: Value = config.json().await.unwrap();
    assert_eq!(body["revision"], f.manifest().revision);
    assert_eq!(body["state_id"], state_id(&f.state));
    assert_eq!(body["routes"][0]["max_attempts"], 2);
    let serialized = body.to_string();
    for private in [
        "fixture-provider-credential-only",
        "RR_KEY_FIXTURE",
        "127.0.0.1",
        f.state.to_str().unwrap(),
        f.lease.to_str().unwrap(),
        KEY,
    ] {
        assert!(
            !serialized.contains(private),
            "projection included private internals"
        );
    }

    let patch = f.draft();
    assert_eq!(
        client
            .patch(&preview)
            .json(&patch)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for origin in ["https://foreign.invalid", "null"] {
        assert_eq!(
            client
                .patch(&preview)
                .bearer_auth(KEY)
                .header("origin", origin)
                .json(&patch)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        client
            .patch(&preview)
            .bearer_auth(KEY)
            .header("origin", base.as_str())
            .header("host", "rebinding.invalid")
            .json(&patch)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .patch(&path)
            .bearer_auth(KEY)
            .json(&patch)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );

    let mut stale = patch.clone();
    stale["revision"] = json!("0".repeat(64));
    let response = client
        .patch(&preview)
        .bearer_auth(KEY)
        .json(&stale)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "stale_revision"
    );
    let mut duplicate = patch.clone();
    duplicate["route"]["targets"][1] = duplicate["route"]["targets"][0].clone();
    assert_eq!(
        client
            .patch(&preview)
            .bearer_auth(KEY)
            .json(&duplicate)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // CLI and trusted browser previews never alter the source or route state.
    for browser in [false, true] {
        let request = client.patch(&preview).bearer_auth(KEY).json(&patch);
        let request = if browser {
            request.header("origin", base.as_str())
        } else {
            request
        };
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200);
        let reply: Value = response.json().await.unwrap();
        assert_eq!(reply["valid"], true);
        assert_eq!(reply["applied"], false);
        assert_eq!(reply["before"]["targets"][0]["account"], "a");
        assert_eq!(reply["after"]["targets"][0]["account"], "b");
        assert_eq!(reply["selection"]["source"], "live");
        assert_eq!(reply["selection"]["selected"]["account"], "b");
    }
    let after: Value = client
        .get(&path)
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after, body);
    assert_eq!(fs::read(&f.source).unwrap(), source);
    assert_eq!(fs::read(&f.state).unwrap(), state);
    assert!(!f.output.exists());
    serve.abort();
}

#[tokio::test]
async fn draft_preview_uses_default_chat_output_requirement_not_generic_catalog() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let f = Fixture::new(addr.port());
    let mut doc: Value = serde_json::from_slice(&fs::read(&f.source).unwrap()).unwrap();
    let required = crate::routes::chat::default_tokens();
    doc["routes"][0]["targets"][0]["max_tokens"] = json!(required - 1);
    doc["routes"][0]["targets"][1]["max_tokens"] = json!(required);
    private(&f.source, &serde_json::to_vec(&doc).unwrap());
    let source = fs::read(&f.source).unwrap();
    let state = fs::read(&f.state).unwrap();
    let app = dispatch::app(
        f.manifest(),
        Store::open(&f.state).unwrap(),
        KEY.into(),
        false,
        None,
    )
    .unwrap();
    let serve = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");
    let client = crate::client(false).unwrap();
    let generic: Value = client
        .get(format!("{base}/v1/routes"))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(generic["routes"][0]["selected"]["account"], "a");
    let patch = json!({"revision":f.manifest().revision,
    "route":{"id":"local","strategy":"priority","targets":[
        {"account":"a","model":"only-a","priority":0},{"account":"b","model":"only-b","priority":1}
    ]}});
    let response = client
        .patch(format!("{base}/v1/routes/config/preview"))
        .bearer_auth(KEY)
        .json(&patch)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["valid"], true);
    assert_eq!(body["selection"]["selected"]["account"], "b");
    let rows = body["selection"]["candidates"].as_array().unwrap();
    assert_eq!(
        rows.iter().find(|r| r["account"] == "a").unwrap()["blocked"],
        "output_limit"
    );
    assert_eq!(
        rows.iter().find(|r| r["account"] == "b").unwrap()["blocked"],
        Value::Null
    );
    assert_eq!(fs::read(&f.source).unwrap(), source);
    assert_eq!(fs::read(&f.state).unwrap(), state);
    serve.abort();
}
