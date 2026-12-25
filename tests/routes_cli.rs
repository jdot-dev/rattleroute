//! Exercise the public binary with a disposable manifest, state and local model.
#![cfg(unix)]
use axum::{routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    sync::Notify,
    time::timeout,
};

const KEY: &str = "fixture-client-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const WAIT: Duration = Duration::from_secs(8);

fn rr() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rr"));
    cmd.env_clear().kill_on_drop(true).stdin(Stdio::null());
    cmd
}

async fn routes(command: &str, file: &Path, args: &[&str], success: bool) -> String {
    let output = timeout(
        WAIT,
        rr().args(["routes", command]).arg(file).args(args).output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(output.status.success(), success, "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

async fn live_status(file: &Path, key: &str, success: bool) -> Value {
    let output = timeout(
        WAIT,
        rr().args(["routes", "status"])
            .arg(file)
            .arg("--live")
            .env("RR_CLIENT_KEY", key)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(output.status.success(), success, "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains(key));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(key));
    if success {
        serde_json::from_slice(&output.stdout).unwrap()
    } else {
        assert!(output.stdout.is_empty(), "never fall back silently to disk");
        Value::Null
    }
}

async fn start_router(file: &Path, port: u16) -> tokio::process::Child {
    let mut router = rr()
        .args(["routes", "serve"])
        .arg(file)
        .env("RR_CLIENT_KEY", KEY)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(router.stderr.take().unwrap()).lines();
    let ready = timeout(WAIT, log.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(ready.contains(&format!("127.0.0.1:{port}/v1")), "{ready}");
    router
}

async fn inspect(file: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&routes("explain", file, args, true).await).unwrap()
}

fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn save(file: &Path, contents: &str) {
    fs::write(file, contents).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
}

#[tokio::test]
async fn claude_example_pins_two_models_on_one_opt_in_account() {
    let dir = folder();
    let state = dir.path().join("state");
    let file = dir.path().join("routes.json");
    let sample = routes("example", &state, &["--claude"], true).await;
    save(&file, &sample);
    routes("init", &file, &[], true).await;
    for (route, model) in [
        ("claude", "claude-sonnet-5-5"),
        ("claude-haiku", "claude-haiku-5-5"),
    ] {
        let locked = inspect(&file, &[route]).await;
        assert_eq!(locked["candidates"][0]["blocked"], "unpriced_disabled");
        let view = inspect(&file, &[route, "--allow-unpriced"]).await;
        assert_eq!(view["max_attempts"], 1);
        let target = &view["candidates"][0];
        assert_eq!(target["account"], "anthropic");
        assert_eq!(target["api"], "anthropic");
        assert_eq!(target["model"], model);
        assert_eq!(target["expected_model"], model);
        assert_eq!(target["blocked"], "missing_key");
    }
    routes("example", &state, &["--claude", "--claude"], false).await;
    routes("example", &state, &["--unknown"], false).await;
}

#[tokio::test]
async fn starter_config_and_commands_need_no_network() {
    let out = rr().args(["routes", "providers"]).output().await.unwrap();
    assert!(out.status.success());
    let providers: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(providers.len() >= 20);
    assert!(providers
        .iter()
        .any(|p| p["id"] == "groq" && p["base_url"] == "https://api.groq.com/openai/v1"));
    let dir = folder();
    let state = dir.path().join("state");
    let file = dir.path().join("routes.json");
    let example = routes("example", &state, &[], true).await;
    assert!(!state.exists());
    save(&file, &example);
    routes("init", &file, &[], true).await;
    routes("init", &file, &[], false).await;
    let locked = inspect(&file, &["cloud"]).await;
    assert!(locked["selected"].is_null());
    assert_eq!(locked["candidates"][0]["blocked"], "unpriced_disabled");
    let missing = inspect(&file, &["cloud", "--tools", "--allow-unpriced"]).await;
    assert_eq!(missing["candidates"][0]["blocked"], "missing_key");
    assert_eq!(missing["candidates"][1]["blocked"], "tools_unsupported");
    assert_eq!(
        inspect(&file, &["private", "--tokens", "4097"]).await["candidates"][0]["blocked"],
        "output_limit"
    );
    assert_eq!(
        inspect(&file, &["private", "--stream"]).await["selected"]["account"],
        "workstation"
    );
    routes("models", &file, &["primary"], false).await;
    routes("serve", &file, &[], false).await;
    routes("ack", &file, &["workstation", "1"], false).await;
    routes("explain", &file, &["cloud", "--tokens", "0"], false).await;
    routes("explain", &file, &["cloud", "--tools", "--tools"], false).await;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    routes("status", &file, &[], false).await;
}

fn client(port: u16, command: &str) -> Command {
    let mut cmd = rr();
    cmd.env("RR_CLIENT_KEY", KEY)
        .env("RR_PORT", port.to_string())
        .args([command, "--route", "work"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

async fn mcp_call(port: u16) -> Value {
    let mut child = client(port, "mcp").spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut rpc = async |request: Value| {
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        if request.get("id").is_none() {
            return Value::Null;
        }
        let line = timeout(WAIT, lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!line.contains(KEY));
        serde_json::from_str(&line).unwrap()
    };
    rpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","clientInfo":{"name":"test","version":"1"},"capabilities":{}
    }})).await;
    rpc(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await;
    let reply = rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"rr_ask","arguments":{"prompt":"hello"}}}))
    .await;
    drop(input);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    reply["result"]["structuredContent"].clone()
}

#[tokio::test]
async fn ask_mcp_and_a_crash_share_one_account_history() {
    let accepted = Arc::new(Notify::new());
    let notify = accepted.clone();
    let posts = Arc::new(AtomicUsize::new(0));
    let requests = posts.clone();
    let app = Router::new().route("/v1/chat/completions",post(move |Json(body):Json<Value>| async move {
        requests.fetch_add(1, Ordering::SeqCst);
        assert_eq!(body["model"],"local-model");
        if body["messages"][0]["content"]=="pending" {
            notify.notify_one();
            std::future::pending::<()>().await;
        }
        Json(json!({"model":"local-model","choices":[{"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":5,"completion_tokens":1}}))
    }));
    let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = local.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(local, app).await.unwrap() });
    let dir = folder();
    let file = dir.path().join("manifest");
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    save(&file,&json!({"port":port,"state":dir.path().join("state"),
        "accounts":[{"id":"box","api":"local","base_url":format!("http://{upstream}/v1"),"daily":4,"rpm":4}],
        "routes":[{"id":"work","access":"local","targets":[{"account":"box","model":"local-model","expected_model":"local-model","max_tokens":1024}]}]
    }).to_string());
    routes("init", &file, &[], true).await;
    let mut router = start_router(&file, port).await;
    let mut ask = client(port, "ask").arg("--json").spawn().unwrap();
    ask.stdin.take().unwrap().write_all(b"hello").await.unwrap();
    let out = timeout(WAIT, ask.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["rr"]["account"], "box");
    assert_eq!(result["rr"]["expected_model"], "local-model");
    assert_eq!(result["rr"]["verified_zero"], false);
    assert_eq!(mcp_call(port).await["rr"]["route"], "work");
    let mut ask = client(port, "ask").spawn().unwrap();
    ask.stdin
        .take()
        .unwrap()
        .write_all(b"pending")
        .await
        .unwrap();
    timeout(WAIT, accepted.notified()).await.unwrap();
    let disk: Value = serde_json::from_str(&routes("status", &file, &[], true).await).unwrap();
    assert_eq!(disk["source"], "disk");
    let d = &disk["routes"][0]["candidates"][0];
    assert_eq!(d["blocked"], "pending_unknown");
    assert_eq!(d["pending_state"], "pending_unknown");
    assert_eq!(d["pending"], 3);
    assert_eq!(d["daily_left"], 1);
    assert!(disk["routes"][0]["selected"].is_null());
    let preview = inspect(&file, &["work", "--tokens", "4097"]).await;
    assert_eq!(preview["source"], "disk");
    assert_eq!(preview["candidates"][0]["blocked"], "output_limit");
    assert_eq!(preview["candidates"][0]["pending_state"], "pending_unknown");

    let live = live_status(&file, KEY, true).await;
    assert_eq!(live["source"], "live");
    assert_eq!(live["state_id"], disk["state_id"]);
    assert_eq!(live["sequence"], disk["sequence"]);
    assert_eq!(live["routes"][0]["candidates"][0]["blocked"], "busy");
    assert_eq!(live["routes"][0]["candidates"][0]["pending_state"], "busy");
    assert_eq!(live["routes"][0]["candidates"][0]["pending"], 3);
    assert!(live["routes"][0]["selected"].is_null());
    assert!(live["observed_at"].as_u64().unwrap() >= live["state_updated_at"].as_u64().unwrap());
    live_status(&file, "wrong-key-aaaaaaaaaaaaaaaaaaaaaaaaaaa", false).await;
    routes("status", &file, &["--live"], false).await;
    // The port and key alone must not make a different state file authoritative.
    let another = dir.path().join("another-manifest");
    let mut manifest: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    manifest["state"] = json!(dir.path().join("another-state"));
    save(&another, &manifest.to_string());
    live_status(&another, KEY, false).await;
    assert_eq!(posts.load(Ordering::SeqCst), 3);
    routes("ack", &file, &["box", "3"], false).await;
    router.kill().await.unwrap();
    assert!(!timeout(WAIT, ask.wait()).await.unwrap().unwrap().success());
    live_status(&file, KEY, false).await;
    let after = inspect(&file, &["work"]).await;
    assert_eq!(after["source"], "disk");
    assert_eq!(after["candidates"][0]["blocked"], "pending_unknown");
    assert_eq!(after["candidates"][0]["prompt_tokens"], 10);
    assert_eq!(after["candidates"][0]["pending"], 3);

    // Only the new process that owns the state can identify an orphaned attempt.
    let mut restarted = start_router(&file, port).await;
    let revived = live_status(&file, KEY, true).await;
    assert_eq!(revived["routes"][0]["candidates"][0]["blocked"], "review");
    assert_eq!(
        revived["routes"][0]["candidates"][0]["pending_state"],
        "review"
    );
    assert_eq!(revived["routes"][0]["candidates"][0]["pending"], 3);
    assert_eq!(revived["routes"][0]["candidates"][0]["daily_left"], 1);
    assert_eq!(posts.load(Ordering::SeqCst), 3);
    restarted.kill().await.unwrap();
    routes("ack", &file, &["box", "2"], false).await;
    routes("ack", &file, &["box", "3"], true).await;
    let reviewed = inspect(&file, &["work"]).await;
    assert_eq!(reviewed["selected"]["account"], "box");
    assert_eq!(reviewed["candidates"][0]["daily_left"], 1);
    task.abort();
}

#[path = "routes_cli/stream_slots.rs"]
mod stream_slots;

#[path = "routes_cli/route_explain.rs"]
mod route_explain;

#[path = "routes_cli/round_robin.rs"]
mod round_robin;
