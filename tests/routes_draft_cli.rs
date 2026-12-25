//! Actual CLI entrypoint against a strict, inert loopback configuration API.
//! The combined real listener/PTY workflow is exercised by route_draft_pty.py.
#![cfg(unix)]
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{net::TcpListener, process::Command, time::timeout};

const KEY: &str = "fixture-draft-client-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WAIT: Duration = Duration::from_secs(8);

fn rr() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rr"));
    cmd.env_clear().kill_on_drop(true).stdin(Stdio::null());
    cmd
}
fn save(path: &Path, value: &Value) {
    fs::write(path, value.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
struct Mock {
    catalog: Value,
    preview: Value,
    gets: AtomicUsize,
    patches: AtomicUsize,
    mode: AtomicUsize,
}
#[derive(Clone)]
struct Shared(Arc<Mock>);
fn auth(h: &HeaderMap) -> bool {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == format!("Bearer {KEY}"))
}
async fn catalog(State(mock): State<Shared>, headers: HeaderMap) -> Response {
    if !auth(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    mock.0.gets.fetch_add(1, Ordering::SeqCst);
    let mut result = mock.0.catalog.clone();
    if mock.0.mode.load(Ordering::SeqCst) == 3 {
        result["state_id"] = json!("different-ledger")
    }
    Json(result).into_response()
}
async fn preview(
    State(mock): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !auth(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    mock.0.patches.fetch_add(1, Ordering::SeqCst);
    let expected = json!({"revision":mock.0.catalog["revision"],"route":{"id":"alias","strategy":"priority",
        "targets":mock.0.preview["after"]["targets"]}});
    assert_eq!(body, expected);
    match mock.0.mode.load(Ordering::SeqCst) {
        1 => StatusCode::CONFLICT.into_response(),
        2 => {
            let mut v = mock.0.preview.clone();
            v["applied"] = json!(true);
            Json(v).into_response()
        }
        4 | 5 => {
            let mut v = mock.0.preview.clone();
            v["selection"]["selected"] = if mock.0.mode.load(Ordering::SeqCst) == 4 {
                Value::Null
            } else {
                json!({"account":"a","model":"m1"})
            };
            Json(v).into_response()
        }
        _ => Json(mock.0.preview.clone()).into_response(),
    }
}
async fn run(file: &Path, patch: &Path, key: &str, success: bool, json: bool) -> (String, String) {
    let mut cmd = rr();
    cmd.args(["routes", "draft"])
        .arg(file)
        .arg(patch)
        .arg("--live")
        .env("RR_CLIENT_KEY", key);
    if json {
        cmd.arg("--json");
    }
    let output = timeout(WAIT, cmd.output()).await.unwrap().unwrap();
    assert_eq!(output.status.success(), success, "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    for s in [&stdout, &stderr] {
        assert!(!s.contains(KEY));
        assert!(!s.contains("private-fixture-secret"));
        assert!(!s.contains('\x1b'));
    }
    if !success {
        assert!(stdout.is_empty(), "failed draft must not claim preview");
    }
    (stdout, stderr)
}
fn patchfile(dir: &Path, name: &str, value: Value) -> PathBuf {
    let p = dir.join(name);
    save(&p, &value);
    p
}

#[tokio::test]
async fn draft_cli_validates_exact_patch_and_refuses_drift_auth_and_claimed_apply() {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let file = dir.path().join("manifest");
    let state = dir.path().join("state");
    let listen = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listen.local_addr().unwrap().port();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    save(
        &file,
        &json!({"port":port,"state":state,"accounts":[{"id":"a","api":"local","base_url":format!("http://{address}/v1"),"daily":3,"rpm":3},
       {"id":"b","api":"local","base_url":format!("http://{address}/v1"),"daily":3,"rpm":3}],
       "routes":[{"id":"alias","access":"local","targets":[{"account":"a","model":"m1","max_tokens":64},{"account":"b","model":"m2","max_tokens":64}]}]}),
    );
    assert!(rr()
        .args(["routes", "init"])
        .arg(&file)
        .output()
        .await
        .unwrap()
        .status
        .success());
    let manifest_bytes = fs::read(&file).unwrap();
    let state_bytes = fs::read(&state).unwrap();
    let revision = format!("{:x}", Sha256::digest(&manifest_bytes));
    let state_id = format!("{:x}", Sha256::digest(state.as_os_str().as_encoded_bytes()));
    let before = json!({"id":"alias","access":"local","strategy":"balanced","max_attempts":1,"targets":[
        {"account":"a","model":"m1","priority":0},{"account":"b","model":"m2","priority":0}]});
    let after = json!({"id":"alias","access":"local","strategy":"priority","max_attempts":1,"targets":[
        {"account":"b","model":"m2","priority":0},{"account":"a","model":"m1","priority":9}]});
    let valid = json!({"revision":revision,"route":{"id":"alias","strategy":"priority","targets":after["targets"]}});
    let patch_path = patchfile(dir.path(), "patch", valid.clone());
    let mock = Shared(Arc::new(Mock {
        catalog: json!({"revision":revision,"state_id":state_id,"strategies":["balanced","latency","priority"],"routes":[before]}),
        preview: json!({"revision":revision,"valid":true,"applied":false,"changed":true,"before":before,"after":after,
            "selection":{"id":"alias","source":"live","selected":{"account":"b","model":"m2"},
                "candidates":[{"account":"b","model":"m2","priority":0,"blocked":null},{"account":"a","model":"m1","priority":9,"blocked":null}]}}),
        gets: AtomicUsize::new(0),
        patches: AtomicUsize::new(0),
        mode: AtomicUsize::new(0),
    }));
    let app = Router::new()
        .route("/v1/routes/config", get(catalog))
        .route("/v1/routes/config/preview", patch(preview))
        .with_state(mock.clone());
    let task = tokio::spawn(async move { axum::serve(listen, app).await.unwrap() });
    let (stdout, _) = run(&file, &patch_path, KEY, true, false).await;
    assert!(stdout.contains("applied=false | changed=true"));
    assert!(stdout.contains("BEFORE (balanced)"));
    assert!(stdout.contains("AFTER (priority)"));
    assert!(stdout.contains("selected: b -> m2"));
    let (stdout, _) = run(&file, &patch_path, KEY, true, true).await;
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["after"], after);
    assert_eq!(result["selection"]["selected"]["account"], "b");
    assert_eq!(mock.0.patches.load(Ordering::SeqCst), 2);
    let (_, err) = run(
        &file,
        &patch_path,
        "fixture-wrong-key-xxxxxxxxxxxxxxxxxxxxxxxxxxx",
        false,
        false,
    )
    .await;
    assert!(err.contains("authorization refused"));
    let mut bad = valid.clone();
    bad["route"]["credential"] = json!("private-fixture-secret");
    let badfile = patchfile(dir.path(), "bad", bad);
    let gets = mock.0.gets.load(Ordering::SeqCst);
    run(&file, &badfile, KEY, false, false).await;
    assert_eq!(mock.0.gets.load(Ordering::SeqCst), gets);
    let mut stale = valid.clone();
    stale["revision"] = json!("b".repeat(64));
    let stalefile = patchfile(dir.path(), "stale", stale);
    assert!(run(&file, &stalefile, KEY, false, false)
        .await
        .1
        .contains("stale_revision"));
    let mut added = valid.clone();
    added["route"]["targets"][1]["account"] = json!("outside");
    run(
        &file,
        &patchfile(dir.path(), "outside", added),
        KEY,
        false,
        false,
    )
    .await;
    fs::set_permissions(&patch_path, fs::Permissions::from_mode(0o644)).unwrap();
    run(&file, &patch_path, KEY, false, false).await;
    fs::set_permissions(&patch_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(mock.0.patches.load(Ordering::SeqCst), 2);
    mock.0.mode.store(1, Ordering::SeqCst);
    assert!(run(&file, &patch_path, KEY, false, false)
        .await
        .1
        .contains("stale_revision"));
    mock.0.mode.store(2, Ordering::SeqCst);
    run(&file, &patch_path, KEY, false, true).await;
    mock.0.mode.store(3, Ordering::SeqCst);
    run(&file, &patch_path, KEY, false, false).await;
    for mode in [4, 5] {
        mock.0.mode.store(mode, Ordering::SeqCst);
        run(&file, &patch_path, KEY, false, true).await;
    }
    assert_eq!(mock.0.patches.load(Ordering::SeqCst), 6);
    assert_eq!(fs::read(&file).unwrap(), manifest_bytes);
    assert_eq!(fs::read(&state).unwrap(), state_bytes);
    assert!(timeout(Duration::from_millis(50), upstream.accept())
        .await
        .is_err());
    task.abort();
}
