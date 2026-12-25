//! The four operator surfaces must share the same authenticated named-route
//! planner without spending a debit or contacting even a loopback provider.
#![cfg(unix)]
use serde_json::{json, Value};
use std::{fs, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::Command,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(8);
const KEY: &str = "fixture-integrated-client-eeeeeeeeeeeeeeeeeeeeeeee";
fn rr() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rr"));
    c.env_clear().stdin(Stdio::null()).kill_on_drop(true);
    c
}

#[tokio::test]
async fn all_operator_surfaces_share_read_only_live_state_and_guard() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let state = dir.path().join("state");
    let file = dir.path().join("routes.json");
    let manifest = json!({"port":port,"state":state,
        "accounts":[{"id":"fixture","api":"local","base_url":format!("http://{}/v1",upstream.local_addr().unwrap()),"daily":6,"rpm":3}],
        "routes":[{"id":"operator-alias","access":"local","strategy":"priority","targets":[{"account":"fixture","model":"fixture-model","max_tokens":512,"stream":true}]}]});
    fs::write(&file, manifest.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(rr()
        .args(["routes", "init"])
        .arg(&file)
        .output()
        .await
        .unwrap()
        .status
        .success());
    let bytes = fs::read(&state).unwrap();
    let file_bytes = fs::read(&file).unwrap();
    let mut listener = rr()
        .args(["routes", "serve"])
        .arg(&file)
        .env("RR_CLIENT_KEY", KEY)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(listener.stderr.take().unwrap()).lines();
    let ready = timeout(WAIT, log.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(ready.contains(&format!("127.0.0.1:{port}/v1")));
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // HTML is public bootstrap only. The credentials/state-bearing endpoints
    // remain behind the exact shared API guard.
    for ui in ["/dashboard/", "/app/"] {
        let reply = http.get(format!("{base}{ui}")).send().await.unwrap();
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.headers()["cache-control"], "no-store");
        let html = reply.text().await.unwrap();
        assert!(html.contains("RattleRoute"));
        assert!(!html.contains(KEY));
        assert!(!html.contains("operator-alias"));
    }
    for endpoint in [
        "/v1/routes",
        "/v1/combos",
        "/v1/models",
        "/v1/models/operator-alias",
    ] {
        assert_eq!(
            http.get(format!("{base}{endpoint}"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        let reply = http
            .get(format!("{base}{endpoint}"))
            .bearer_auth(KEY)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 200, "{endpoint}");
        assert_eq!(reply.headers()["cache-control"], "no-store");
        assert!(!reply.text().await.unwrap().contains(KEY));
    }
    let snapshot: Value = http
        .get(format!("{base}/v1/routes"))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["source"], "live");
    assert_eq!(snapshot["sequence"], 0);
    assert_eq!(snapshot["routes"][0]["id"], "operator-alias");
    assert_eq!(snapshot["routes"][0]["selected"]["account"], "fixture");

    let preview = || {
        http.post(format!("{base}/v1/routes/explain"))
            .json(&json!({"model":"operator-alias","max_tokens":128,"stream":true}))
    };
    assert_eq!(
        preview()
            .header("origin", &base)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        preview()
            .bearer_auth(KEY)
            .header("origin", "http://other.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let result: Value = preview()
        .bearer_auth(KEY)
        .header("origin", &base)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["selected"], snapshot["routes"][0]["selected"]);
    assert_eq!(result["source"], "live");
    // Same-origin exception never extends to inference.
    assert_eq!(http.post(format!("{base}/v1/chat/completions")).bearer_auth(KEY).header("origin",&base)
        .json(&json!({"model":"operator-alias","messages":[{"role":"user","content":"synthetic"}]})).send().await.unwrap().status(),400);

    let text = rr()
        .args(["routes", "tui"])
        .arg(&file)
        .args(["--once", "--live"])
        .env("RR_CLIENT_KEY", KEY)
        .output()
        .await
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("LIVE listener"));
    assert!(text.contains("operator-alias"));
    assert!(text.contains("fixture -> fixture-model"));
    assert!(text.contains("daily_left=6 minute_left=3"));
    assert!(!text.contains(KEY));
    assert_eq!(fs::read(&state).unwrap(), bytes);
    assert_eq!(fs::read(&file).unwrap(), file_bytes);
    assert!(
        timeout(Duration::from_millis(100), upstream.accept())
            .await
            .is_err(),
        "operator inspection contacted a provider"
    );
    listener.kill().await.unwrap();
}
