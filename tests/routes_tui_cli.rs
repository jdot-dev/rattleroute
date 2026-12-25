//! Read-only dashboard public CLI using only disposable files and loopback mocks.
#![cfg(unix)]
use axum::{body::Body, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use futures_util::stream::{self, StreamExt};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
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
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::Command,
    time::timeout,
};

const KEY: &str = "fixture-client-dddddddddddddddddddddddddddddddd";
const WAIT: Duration = Duration::from_secs(8);

fn rr() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rr"));
    c.env_clear().kill_on_drop(true).stdin(Stdio::null());
    c
}

fn write(path: &Path, v: Value) {
    fs::write(path, v.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
async fn dashboard(path: &Path, args: &[&str], success: bool) -> String {
    let o = timeout(
        WAIT,
        rr().args(["routes", "tui"])
            .arg(path)
            .args(args)
            .env("RR_CLIENT_KEY", KEY)
            .env("RR_KEY_CLOUD", "fixture-secret-should-never-print")
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(o.status.success(), success, "{o:?}");
    for data in [&o.stdout, &o.stderr] {
        let text = String::from_utf8_lossy(data);
        assert!(!text.contains(KEY));
        assert!(!text.contains("fixture-secret"));
        assert!(!text.contains('\x1b'));
    }
    if !success {
        assert!(o.stdout.is_empty());
    }
    String::from_utf8(o.stdout).unwrap()
}

#[tokio::test]
async fn dashboard_reads_only_and_distinguishes_active_or_review_from_disk_unknown() {
    let count = Arc::new(AtomicUsize::new(0));
    let mock_count = count.clone();
    let mock = Router::new().route("/v1/chat/completions",post(move |Json(body):Json<Value>| {
        mock_count.fetch_add(1,Ordering::SeqCst);
        async move {
            match body["model"].as_str().unwrap() {
                "cool" => (StatusCode::TOO_MANY_REQUESTS,[("retry-after","90")]).into_response(),
                "hold" => {
                    let first = "data: {\"model\":\"hold\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n";
                    let chunks = stream::iter([first]).chain(stream::pending::<&str>());
                    ([("content-type","text/event-stream")],Body::from_stream(chunks.map(Ok::<_,Infallible>))).into_response()
                }
                _ => Json(json!({"model":"ok","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                   "usage":{"prompt_tokens":5,"completion_tokens":1}})).into_response(),
            }
        }
    }));
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = server.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(server, mock).await.unwrap() });
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let path = dir.path().join("routes.json");
    let state = dir.path().join("state");
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let accounts = ["local","hold","cool"].map(|id| json!({"id":id,"api":"local","base_url":format!("http://{upstream}/v1"),"daily":4,"rpm":4})).to_vec();
    let mut accounts = accounts;
    accounts.push(json!({"id":"cloud","api":"openai","base_url":"https://provider.invalid/v1","key_env":"RR_KEY_CLOUD","daily":4,"rpm":4}));
    let route = |id: &str, account: &str, model: &str, access: &str| {
        json!({"id":id,"access":access,
        "targets":[{"account":account,"model":model,"expected_model":model,"max_tokens":512,"stream":true,"tools":true}]})
    };
    write(
        &path,
        json!({"port":port,"state":state,"accounts":accounts,"routes":[
            route("one","local","ok","local"),route("duplicate","local","ok","local"),route("held","hold","hold","local"),route("cooling","cool","cool","local"),route("metered","cloud","cloud-model","unpriced")
        ]}),
    );
    let init = rr()
        .args(["routes", "init"])
        .arg(&path)
        .output()
        .await
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let bytes = fs::read(&state).unwrap();
    let manifest = fs::read(&path).unwrap();
    let before = dashboard(&path, &[], true).await;
    assert!(before.contains("DISK snapshot"));
    assert!(before.contains("Referenced accounts: 4 (deduplicated)"));
    assert!(before.contains("Aliases eligible now: 4/5"));
    assert!(before.contains("unpriced_disabled"));
    assert!(before.contains("stream=true tools=true"));
    assert!(before.contains("No dollar estimate"));
    assert_eq!(
        dashboard(&path, &["--once"], true)
            .await
            .lines()
            .filter(|l| l.starts_with("== "))
            .count(),
        6
    );
    assert!(dashboard(&path, &["--once", "--allow-unpriced"], true)
        .await
        .contains("Aliases eligible now: 5/5"));
    dashboard(&path, &["--live", "--allow-unpriced"], false).await;
    dashboard(&path, &["--live"], false).await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(fs::read(&state).unwrap(), bytes);
    let mut router = rr()
        .args(["routes", "serve"])
        .arg(&path)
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
    assert!(ready.contains(&format!("127.0.0.1:{port}/v1")));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = |model: &str, is_stream: bool| {
        http.post(format!("http://127.0.0.1:{port}/v1/chat/completions")).bearer_auth(KEY).json(&json!({"model":model,"stream":is_stream,"messages":[{"role":"user","content":"fixture"}]})).send()
    };
    assert_eq!(request("one", false).await.unwrap().status(), 200);
    assert_eq!(request("cooling", false).await.unwrap().status(), 503);
    let mut held = timeout(WAIT, request("held", true)).await.unwrap().unwrap();
    assert_eq!(held.status(), 200);
    assert!(held.chunk().await.unwrap().is_some());
    let during_bytes = fs::read(&state).unwrap();
    let live = dashboard(&path, &["--live"], true).await;
    assert!(live.contains("LIVE listener"));
    assert!(live.contains(
        "hold | api=local provider=- | daily_left=3 minute_left=3 cooldown=0s | pending=3 (busy)"
    ));
    assert!(live.contains("cooling / cool (cool) blocked: cooldown"));
    assert!(live.contains("Total referenced-account ledger: completed=1 usage_reports=1 prompt_tokens=5 completion_tokens=1"));
    assert!(live.contains("Unpriced dispatch: disabled"));
    let disk = dashboard(&path, &["--once"], true).await;
    assert!(disk.contains("pending=3 (pending_unknown)"));
    assert_eq!(count.load(Ordering::SeqCst), 3);
    assert_eq!(fs::read(&state).unwrap(), during_bytes);
    drop(held);
    let review = timeout(WAIT, async {
        loop {
            let output = dashboard(&path, &["--live"], true).await;
            if output.contains("pending=3 (review)") {
                break output;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(review.contains("hold | api=local provider=- | daily_left=3"));
    assert!(review.contains("held / hold (hold) blocked: review"));
    assert_eq!(count.load(Ordering::SeqCst), 3);
    assert_eq!(fs::read(&state).unwrap(), during_bytes);
    assert_eq!(fs::read(&path).unwrap(), manifest);
    router.kill().await.unwrap();
    dashboard(&path, &["--live"], false).await;
    assert!(dashboard(&path, &[], true)
        .await
        .contains("pending=3 (pending_unknown)"));
    task.abort();
}
