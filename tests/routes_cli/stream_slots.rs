//! Production rr routes serve, independent account ledgers, and a gated loopback SSE upstream.
use super::*;
use axum::body::Body;
use futures_util::stream::{self, StreamExt};
use std::convert::Infallible;
use tokio::sync::{mpsc, oneshot};

const FIRST: &str = "data: {\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n";
const DONE: &str = "data: {\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

#[tokio::test]
async fn open_streams_hold_router_capacity_until_done_error_or_cancel() {
    const SLOTS: usize = 32;
    let (sent, mut controls) = mpsc::unbounded_channel();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = upstream.local_addr().unwrap();
    let mock = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let (finish, wait) = oneshot::channel::<&'static str>();
            sent.send(finish).unwrap();
            async move {
                let chunks =
                    stream::iter([FIRST]).chain(stream::once(async { wait.await.unwrap_or("") }));
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(chunks.map(Ok::<_, Infallible>)),
                )
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(upstream, mock).await.unwrap() });
    let dir = folder();
    let file = dir.path().join("manifest");
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // More eligible accounts than global slots: a refusal cannot be an account-level limit.
    let accounts: Vec<_> = (0..SLOTS+3).map(|i| json!({
        "id":format!("box{i}"),"api":"local","base_url":format!("http://{addr}/v1"),"daily":100,"rpm":100
    })).collect();
    let targets: Vec<_> = accounts
        .iter()
        .map(|a| {
            json!({
                "account":a["id"],"model":"m","max_tokens":1024,"stream":true
            })
        })
        .collect();
    save(
        &file,
        &json!({"port":port,"state":dir.path().join("state"),
        "accounts":accounts,"routes":[{"id":"work","access":"local","targets":targets}]})
        .to_string(),
    );
    routes("init", &file, &[], true).await;
    let mut router = rr()
        .args(["routes", "serve"])
        .arg(&file)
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
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}/v1");
    let chat = json!({"model":"work","stream":true,"messages":[{"role":"user","content":"test"}],"max_tokens":16});
    let open = || {
        http.post(format!("{base}/chat/completions"))
            .bearer_auth(KEY)
            .json(&chat)
            .send()
    };
    let hold = async |controls: &mut mpsc::UnboundedReceiver<oneshot::Sender<&'static str>>| {
        timeout(WAIT, async {
            let mut response = open().await.unwrap();
            assert_eq!(response.status(), 200);
            assert!(response.chunk().await.unwrap().is_some());
            (response, controls.recv().await.unwrap())
        })
        .await
        .expect("headers and first event from the loopback upstream")
    };
    let mut held = Vec::new();
    for _ in 0..SLOTS {
        held.push(hold(&mut controls).await);
    }
    for (index, end) in ["done", "error", "cancel"].into_iter().enumerate() {
        let refused = timeout(WAIT, open()).await.unwrap().unwrap();
        assert_eq!(refused.status(), 429);
        assert_eq!(refused.headers()["x-rr-error"], "router_busy");
        assert!(matches!(
            controls.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let (response, finish) = held.remove(0);
        let account = response.headers()["x-rr-account"]
            .to_str()
            .unwrap()
            .to_owned();
        let id: u64 = response.headers()["x-rr-attempt"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let still_stalled = match end {
            "done" => {
                finish.send(DONE).unwrap();
                assert!(timeout(WAIT, response.text())
                    .await
                    .unwrap()
                    .unwrap()
                    .ends_with("data: [DONE]\n\n"));
                None
            }
            "error" => {
                finish.send("data: malformed\n\n").unwrap();
                assert!(timeout(WAIT, response.bytes()).await.unwrap().is_err());
                None
            }
            _ => {
                drop(response);
                // Keep the upstream stalled. Merely dropping its sender could let an upstream EOF
                // release the slot and mask a broken downstream-cancellation path.
                Some(finish)
            }
        };
        let status = wait_for_free_slot(&http, &base).await;
        drop(still_stalled);
        let candidate = status["routes"][0]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == account)
            .unwrap();
        assert_eq!(status["sequence"], (SLOTS + index) as u64);
        if end == "done" {
            assert!(candidate["pending"].is_null());
            assert_eq!(candidate["completed"], 1);
        } else {
            assert_eq!(candidate["blocked"], "review");
            assert_eq!(candidate["pending"], id);
            assert_eq!(candidate["daily_left"], 99);
        }
        held.push(hold(&mut controls).await);
    }
    drop(held);
    router.kill().await.unwrap();
    task.abort();
}

async fn wait_for_free_slot(http: &reqwest::Client, base: &str) -> Value {
    timeout(WAIT, async {
        loop {
            let response = http
                .get(format!("{base}/routes"))
                .bearer_auth(KEY)
                .send()
                .await
                .unwrap();
            if response.status().is_success() {
                return response.json().await.unwrap();
            }
            assert_eq!(response.status(), 429);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("response end/error or downstream cancellation must free admission")
}
