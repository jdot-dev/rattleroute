//! Run the installed client contract against a loopback listener with no provider keys.
use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue},
    response::{IntoResponse, Redirect, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    process::{Output, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command, time::timeout};

const KEY: &str = "test-client-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn client(port: u16) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rr"));
    cmd.env_clear()
        .env("RR_MODEL", "vendor/sample:free")
        .env("RR_PORT", port.to_string())
        .env("RR_CLIENT_KEY", KEY)
        .env("RR_MAX_TOKENS", "12")
        .arg("ask")
        .kill_on_drop(true);
    cmd
}

async fn run(cmd: &mut Command, input: &[u8]) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).await.unwrap();
    let out = timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains(KEY));
    out
}

#[tokio::test]
async fn ask_rejects_bad_inputs_before_connecting() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    for input in [&b" \n"[..], &[0xff], &vec![b'x'; 128 * 1024]] {
        let out = run(&mut client(port), input).await;
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("ledger"));
    }
    for (key, value) in [
        ("RR_MODEL", "vendor/paid"),
        ("RR_CLIENT_KEY", ""),
        ("RR_PORT", "0"),
        ("RR_MAX_TOKENS", "4097"),
    ] {
        let out = client(port).env(key, value).output().await.unwrap();
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("stdin"));
    }
    assert!(Command::new(env!("CARGO_BIN_EXE_rr"))
        .env_clear()
        .args(["ask", "--help"])
        .output()
        .await
        .unwrap()
        .status
        .success());
}

async fn respond(
    State(calls): State<Arc<AtomicUsize>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    calls.fetch_add(1, Ordering::SeqCst);
    assert_eq!(headers["authorization"], format!("Bearer {KEY}"));
    assert!(!headers.contains_key("x-hk-ticket"));
    assert_eq!(body["model"], "openrouter/vendor/sample:free");
    assert_eq!(body["max_tokens"], 12);
    let prompt = body["messages"][0]["content"].as_str().unwrap();
    let mut reply = json!({
        "model": body["model"], "choices":[{"finish_reason":"stop",
            "message":{"role":"assistant","content":"ok\u{1b}[31m\nline"}}],
        "usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6,"cost":0,"is_byok":false}
    });
    let mut headers = HeaderMap::new();
    if prompt != "missing" {
        headers.append("x-hk-stage", HeaderValue::from_static("settled"));
    }
    match prompt {
        "wrong" => reply["model"] = json!("openrouter/other/model:free"),
        "paid" => reply["usage"]["cost"] = json!(0.01),
        "duplicate" => {
            headers.append("x-hk-stage", HeaderValue::from_static("pending"));
        }
        "redirect" => return Redirect::temporary("/v1/chat/completions").into_response(),
        _ => {}
    }
    (headers, Json(reply)).into_response()
}

#[tokio::test]
async fn ask_emits_only_settled_answers_and_never_retries() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/v1/chat/completions", post(respond))
        .with_state(calls.clone());
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let plain = run(&mut client(port), b"text").await;
    assert!(plain.status.success() && plain.stderr.is_empty());
    assert_eq!(plain.stdout, "ok\u{fffd}[31m\nline\n".as_bytes());
    let json = run(client(port).arg("--json"), b"json").await;
    assert!(json.status.success());
    let reply: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(reply["usage"]["total_tokens"], 6);
    assert_eq!(
        reply["choices"][0]["message"]["content"],
        "ok\u{1b}[31m\nline"
    );
    for prompt in ["missing", "duplicate", "wrong", "paid", "redirect"] {
        let out = run(&mut client(port), prompt.as_bytes()).await;
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("ledger"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 7);
}
