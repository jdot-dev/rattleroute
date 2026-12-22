mod tracks;
use super::journal::TestLedger;
use super::*;
use axum::http::HeaderMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Notify;

#[derive(Clone)]
struct Mock(Arc<Upstream>);
struct Upstream {
    catalogs: AtomicUsize,
    price_change: AtomicUsize,
    catalog_ms: AtomicUsize,
    answer_ms: AtomicUsize,
    catalog: Mutex<Value>,
    posts: Mutex<Vec<Value>>,
    reply: Mutex<(StatusCode, Value)>,
    pause: AtomicBool,
    started: Notify,
    release: Notify,
}

impl Mock {
    fn new() -> Self {
        Self(Arc::new(Upstream {
            catalogs: AtomicUsize::new(0),
            price_change: AtomicUsize::new(usize::MAX),
            catalog_ms: AtomicUsize::new(0),
            answer_ms: AtomicUsize::new(0),
            catalog: Mutex::new(json!({"data":[{"id":"some/paid","pricing":{"prompt":10}},row()]})),
            posts: Mutex::new(Vec::new()),
            reply: Mutex::new((StatusCode::OK, answer())),
            pause: AtomicBool::new(false),
            started: Notify::new(),
            release: Notify::new(),
        }))
    }

    async fn catalog(State(mock): State<Self>, headers: HeaderMap) -> Json<Value> {
        assert!(!headers.contains_key(header::AUTHORIZATION));
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
        assert!(!headers.contains_key(TICKET));
        let read = mock.0.catalogs.fetch_add(1, Ordering::SeqCst);
        if let ms @ 1.. = mock.0.catalog_ms.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(ms as u64)).await;
        }
        if read >= mock.0.price_change.load(Ordering::SeqCst) {
            let mut changed = row();
            changed["pricing"]["request"] = json!("0.01");
            return Json(json!({"data":[changed]}));
        }
        Json(mock.0.catalog.lock().await.clone())
    }

    async fn respond(
        State(mock): State<Self>,
        headers: HeaderMap,
        Json(request): Json<Value>,
    ) -> Response {
        assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {PROVIDER}"));
        assert!(!headers.contains_key(TICKET));
        assert!(!headers.contains_key("x-extra"));
        assert!(!headers.contains_key(header::COOKIE));
        assert_eq!(request["model"], MODEL);
        assert_eq!(request["provider"], body()["provider"]);
        assert_eq!(request["usage"], body()["usage"]);
        assert_eq!(request["reasoning"]["enabled"], false);
        assert_eq!(request["stream"], false);
        assert!(request.get("tools").is_none());
        mock.0.posts.lock().await.push(request);
        mock.0.started.notify_one();
        if mock.0.pause.load(Ordering::SeqCst) {
            mock.0.release.notified().await;
        }
        if let ms @ 1.. = mock.0.answer_ms.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(ms as u64)).await;
        }
        let (code, value) = mock.0.reply.lock().await.clone();
        (code, [(header::LOCATION, "/chat/completions")], Json(value)).into_response()
    }
}

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

struct Fixture {
    mock: Mock,
    gateway: Shared,
    root: String,
    http: Client,
    journal: TestLedger,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_config(config()).await
    }

    async fn with_config(cfg: Config) -> Self {
        let journal = TestLedger::new();
        Ledger::init(&journal.path, &cfg.model, cfg.requests).unwrap();
        Self::resume(cfg, journal).await
    }

    async fn resume(cfg: Config, journal: TestLedger) -> Self {
        let gateway = Gateway::new(cfg, &journal.path).unwrap();
        Self::attach(gateway, journal).await
    }

    async fn attach(mut gateway: Gateway, journal: TestLedger) -> Self {
        let mock = Mock::new();
        let upstream = Router::new()
            .route("/models", get(Mock::catalog))
            .route("/chat/completions", post(Mock::respond))
            .with_state(mock.clone());
        gateway.endpoint = serve(upstream).await;
        gateway.http = client(false).unwrap();
        let gateway = Arc::new(gateway);
        let root = serve(router(gateway.clone())).await;
        Self {
            mock,
            gateway,
            root,
            http: client(false).unwrap(),
            journal,
        }
    }

    fn list(&self) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/v1/models", self.root))
            .bearer_auth(CLIENT)
    }

    fn post(&self) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/v1/chat/completions", self.root))
            .bearer_auth(CLIENT)
    }

    fn catalogs(&self) -> usize {
        self.mock.0.catalogs.load(Ordering::SeqCst)
    }

    async fn posts(&self) -> usize {
        self.mock.0.posts.lock().await.len()
    }
}

async fn check(request: reqwest::RequestBuilder, status: u16) -> Value {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(!response
        .headers()
        .contains_key("access-control-allow-origin"));
    let bytes = response.bytes().await.unwrap();
    for secret in [CLIENT, PROVIDER, "provider-private-error"] {
        assert!(!String::from_utf8_lossy(&bytes).contains(secret));
    }
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn ask_obeys_the_same_ledger_without_a_planning_ticket() {
    let f = Fixture::new().await;
    let port = f.root.rsplit_once(':').unwrap().1.parse().unwrap();
    let ask = |key| ask::send(port, key, MODEL, 32, None, "hello");
    assert!(ask(PROVIDER).await.is_err());
    assert_eq!(f.catalogs(), 0);
    assert_eq!(f.posts().await, 0);

    let reply = ask(CLIENT).await.unwrap();
    assert_eq!(reply["choices"][0]["message"]["content"], "MOCK_OK");
    assert_eq!(reply["model"], format!("openrouter/{MODEL}"));
    assert_eq!(reply["usage"]["cost"], 0);
    assert_eq!(f.catalogs(), 1);
    assert_eq!(f.posts().await, 1);
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 3);

    f.mock.0.reply.lock().await.1["usage"]["cost"] = json!("0.01");
    assert!(ask(CLIENT).await.unwrap_err().contains("ledger"));
    assert!(f.gateway.ledger.lock().await.halted());
    assert!(ask(CLIENT).await.unwrap_err().contains("refused"));
    assert_eq!(f.posts().await, 2);
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 2);
}

#[tokio::test]
#[ignore = "requires Python 3 for the standalone client example"]
async fn standalone_client_sends_one_chat_and_never_retries_an_uncertain_post() {
    let fixture = Fixture::new().await;
    let port = fixture.root.rsplit_once(':').unwrap().1;
    let ask = || {
        let mut cmd = tokio::process::Command::new("python3");
        cmd.env_clear()
            .args(["-IB", "examples/ask.py"])
            .env("RR_PORT", port)
            .env("RR_MODEL", MODEL)
            .env("RR_CLIENT_KEY", CLIENT)
            .kill_on_drop(true);
        cmd
    };

    let ok = timeout(Duration::from_secs(5), ask().output())
        .await
        .unwrap()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&ok.stdout).unwrap(),
        "MOCK_OK"
    );
    assert!(ok.stderr.is_empty());
    assert_eq!(fixture.posts().await, 1);

    fixture.mock.0.reply.lock().await.1["usage"]["cost"] = json!("0.01");
    let failed = timeout(Duration::from_secs(5), ask().output())
        .await
        .unwrap()
        .unwrap();
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    assert_eq!(
        String::from_utf8(failed.stderr).unwrap().trim(),
        "HTTP 502. Check the ledger before retrying."
    );
    assert_eq!(fixture.posts().await, 2);
    assert!(fixture.gateway.ledger.lock().await.halted());
}

#[tokio::test]
async fn keys_are_independent_and_no_operator_routes_exist() {
    let f = Fixture::new().await;
    check(f.http.get(format!("{}/v1/models", f.root)), 401).await;
    check(
        f.http
            .post(format!("{}/v1/chat/completions", f.root))
            .body("invalid"),
        401,
    )
    .await;
    check(
        f.http
            .get(format!("{}/v1/models", f.root))
            .bearer_auth(PROVIDER),
        401,
    )
    .await;
    check(f.list().header(header::AUTHORIZATION, "Bearer other"), 401).await;
    check(f.list().header(header::ORIGIN, "http://localhost"), 400).await;
    check(f.post().query(&[("model", MODEL)]).json(&body()), 400).await;
    for path in [
        "/",
        "/dashboard",
        "/api/keys",
        "/api/providers",
        "/v1/responses",
    ] {
        assert_eq!(
            f.http
                .get(format!("{}{path}", f.root))
                .bearer_auth(CLIENT)
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert_eq!((f.catalogs(), f.posts().await), (0, 0));
}

#[tokio::test]
async fn malformed_or_unbounded_requests_stay_local() {
    let f = Fixture::new().await;
    for (path, bad) in [
        ("/model", json!(MODEL)),
        ("/model", json!("openrouter/other/alias:free")),
        ("/provider/allow_fallbacks", json!(true)),
        ("/provider/max_price/prompt", json!(1)),
        ("/provider/max_price/request", Value::Null),
        ("/usage/include", json!(false)),
        ("/max_tokens", json!(0)),
        ("/max_tokens", json!(4097)),
        ("/stream", json!(true)),
        ("/messages/0/content", json!([])),
        ("/messages/0/role", json!("tool")),
        ("/messages", json!([])),
    ] {
        let mut value = body();
        *value.pointer_mut(path).unwrap() = bad;
        check(f.post().json(&value), 400).await;
    }
    for key in [
        "tools",
        "models",
        "routing",
        "plugins",
        "fallback",
        "extra_body",
        "stream_options",
        "metadata",
    ] {
        let mut value = body();
        value[key] = json!([]);
        check(f.post().json(&value), 400).await;
    }
    let mut value = body();
    value["provider"]["max_price"]
        .as_object_mut()
        .unwrap()
        .remove("request");
    check(f.post().json(&value), 400).await;
    check(f.post().body(body().to_string()), 400).await;
    check(
        f.post()
            .header(header::CONTENT_TYPE, "application/json")
            .body("a".repeat(BODY_LIMIT + 1)),
        413,
    )
    .await;
    assert_eq!((f.catalogs(), f.posts().await), (0, 0));
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 4);
}

#[tokio::test]
async fn a_preflight_cannot_lock_in_a_stale_price() {
    let f = Fixture::new().await;
    let list = check(f.list(), 200).await;
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["id"], body()["model"]);
    assert_eq!(list["data"][0]["pricing"], row()["pricing"]);
    f.mock.0.catalog.lock().await["data"][1]["pricing"]["new_unit"] = json!("0.00001");
    check(f.post().json(&body()), 503).await;
    assert_eq!((f.catalogs(), f.posts().await), (2, 0));
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 4);
    f.mock.0.catalog.lock().await["data"][1] = row();
    let response = check(
        f.post()
            .header("x-extra", "ignore")
            .header(header::COOKIE, "ignore")
            .json(&body()),
        200,
    )
    .await;
    assert_eq!(response["usage"], answer()["usage"]);
    assert_eq!(response["model"], body()["model"]);
    assert_eq!((f.catalogs(), f.posts().await), (3, 1));
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 3);
}

#[tokio::test]
async fn one_in_flight_and_no_refund_or_oversubscription() {
    let f = Fixture::with_config(Config {
        requests: 1,
        ..config()
    })
    .await;
    f.mock.0.pause.store(true, Ordering::SeqCst);
    let post = tokio::spawn(check(f.post().json(&body()), 200));
    timeout(Duration::from_secs(3), f.mock.0.started.notified())
        .await
        .unwrap();
    check(f.post().json(&body()), 429).await;
    f.mock.0.release.notify_one();
    post.await.unwrap();
    check(f.post().json(&body()), 429).await;
    check(f.list(), 429).await;
    assert_eq!((f.catalogs(), f.posts().await), (1, 1));
}

#[tokio::test]
async fn no_redirect_retry_or_error_forwarding_and_halt_on_uncertainty() {
    for (code, reply) in [
        (StatusCode::TEMPORARY_REDIRECT, answer()),
        (
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error":"provider-private-error"}),
        ),
        (StatusCode::OK, json!({"error":"provider-private-error"})),
        (StatusCode::OK, {
            let mut r = answer();
            r["usage"]["cost"] = json!("0.012");
            r
        }),
        (StatusCode::OK, {
            let mut r = answer();
            r["model"] = json!("other/model:free");
            r
        }),
        (StatusCode::OK, {
            let mut r = answer();
            r["extra"] = json!("q".repeat(ANSWER_LIMIT));
            r
        }),
    ] {
        let f = Fixture::new().await;
        *f.mock.0.reply.lock().await = (code, reply);
        check(f.post().json(&body()), 502).await;
        check(f.post().json(&body()), 503).await;
        check(f.list(), 503).await;
        assert_eq!((f.catalogs(), f.posts().await), (1, 1));
        let ledger = f.gateway.ledger.lock().await;
        assert!(ledger.halted());
        assert_eq!(ledger.remaining(), 3);
        assert_eq!(f.journal.read(), format!("HK1 4 {MODEL}\nD......."));
    }
}

#[tokio::test]
async fn cancellation_after_dispatch_keeps_the_gate_closed() {
    let f = Fixture::new().await;
    f.mock.0.pause.store(true, Ordering::SeqCst);
    let req = Request::post("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body().to_string()))
        .unwrap();
    let post = tokio::spawn(chat(State(f.gateway.clone()), req));
    timeout(Duration::from_secs(3), f.mock.0.started.notified())
        .await
        .unwrap();
    post.abort();
    assert!(post.await.is_err());
    assert_eq!(f.journal.read(), format!("HK1 4 {MODEL}\nD......."));
    f.mock.0.release.notify_one();
    check(f.post().json(&body()), 503).await;
    assert_eq!((f.catalogs(), f.posts().await), (1, 1));
}

#[tokio::test]
async fn positive_rate_limit_is_separate_from_dispatch_budget() {
    let f = Fixture::new().await;
    for _ in 0..RPM {
        check(f.list(), 200).await;
    }
    check(f.post().json(&body()), 429).await;
    assert_eq!((f.catalogs(), f.posts().await), (RPM, 0));
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 4);
}

#[tokio::test]
#[ignore = "set HK_TEST_BINARY to a trusted HK build with evidence checks and --repair-once"]
async fn hk_generated_plan_and_ask_share_the_listener_budget() {
    let hk = env::var_os("HK_TEST_BINARY").expect("HK_TEST_BINARY missing");
    assert!(Path::new(&hk).is_absolute());
    let work = tempfile::tempdir().unwrap();
    let f = Fixture::with_config(Config {
        requests: 2,
        ..config()
    })
    .await;
    let port = f.root.rsplit_once(':').unwrap().1;
    let ask = || {
        ask::send(
            port.parse().unwrap(),
            CLIENT,
            MODEL,
            32,
            Some("One line."),
            "hello",
        )
    };
    ask().await.unwrap();
    assert_eq!(
        f.mock.0.posts.lock().await[0]["messages"],
        json!([{"role":"system","content":"One line."},{"role":"user","content":"hello"}])
    );
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 1);

    let command = || {
        let mut cmd = tokio::process::Command::new(&hk);
        cmd.kill_on_drop(true)
            .env_clear()
            .env("HOME", work.path())
            .current_dir(work.path())
            .arg("swarm");
        cmd
    };
    let init = command()
        .args([
            "init",
            "plan",
            "--gateway-model",
            MODEL,
            "--gateway-port",
            port,
            "--requests",
            "4",
        ])
        .output()
        .await
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    // A supported finding passes the evidence check and needs no correction.
    let review = json!({
        "verdict": "FAIL",
        "summary": "Immediate retries can overload the queue.",
        "actual": "Failures trigger unlimited retries.",
        "expected": "Bound the attempts during an outage.",
        "verify": "Simulate a permanent outage and count attempts per job.",
        "evidence": [{"path":"retry.txt", "line":1, "quote":"immediately, forever"}]
    });
    f.mock.0.reply.lock().await.1["choices"][0]["message"]["content"] = review.to_string().into();
    let result = timeout(
        Duration::from_secs(20),
        command()
            .env("RR_CLIENT_KEY", CLIENT)
            .args([
                "run",
                "plan",
                "--allow-cloud",
                "--repair-once",
                "--out",
                "run",
                "--json",
            ])
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(result.status.success(), "{result:?}");
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["counts"]["done"], 1);
    assert_eq!(report["counts"]["findings"], 1);
    assert_eq!(report["counts"]["corrections"], 0);
    assert_eq!(report["tasks"][0]["check_scope"], "evidence");
    assert_eq!(report["tasks"][0]["verdict"], "FAIL");
    assert_eq!(report["tasks"][0]["accepted"], true);
    assert_eq!(report["providers"][0]["verified_zero"], 1);
    assert_eq!(report["providers"][0]["remaining"], 3);
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 0);
    assert!(ask().await.unwrap_err().contains("refused"));
    assert_eq!(f.posts().await, 2);
}

#[tokio::test]
#[ignore = "set HK_TEST_BINARY to the absolute path of a trusted HK binary"]
async fn hk_swarm_end_to_end() {
    use std::{fs, path::Path};
    use tokio::process::Command;
    let hk = env::var_os("HK_TEST_BINARY").expect("HK_TEST_BINARY missing");
    assert!(Path::new(&hk).is_absolute());
    let root = env::temp_dir().join(format!("rr-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("plan")).unwrap();
    // Keep one reservation in hand so a halt cannot be confused with budget exhaustion.
    let f = Fixture::with_config(Config {
        requests: 5,
        ..config()
    })
    .await;
    let mut pool: Value =
        serde_json::from_str(include_str!("../../examples/plan/pool.json")).unwrap();
    let mut example: Value =
        serde_json::from_str(include_str!("../../examples/plan/task.json")).unwrap();
    example["workdir"] = json!(root);
    assert_eq!(
        pool["providers"][0]["base_url"],
        "http://127.0.0.1:20138/v1"
    );
    assert_eq!(
        pool["providers"][0]["models"][0]["id"],
        "openrouter/example/model-a:free"
    );
    assert_eq!(example["metadata"]["hk.privacy"], "shareable");
    pool["providers"][0]["base_url"] = json!(format!("{}/v1", f.root));
    pool["providers"][0]["models"][0]["id"] = json!(format!("openrouter/{MODEL}"));
    f.mock.0.reply.lock().await.1["choices"][0]["message"]["content"] =
        json!("return used < limit");
    fs::write(root.join("plan/pool.json"), pool.to_string()).unwrap();

    let mut calls = Vec::new();
    for (privacy, cloud, preview, dir, expected) in [
        ("private", true, false, "private", 2),
        ("private", true, false, "unmarked", 2),
        ("shareable", true, false, "file-reader", 2),
        ("shareable", true, false, "private-chain", 2),
        ("shareable", false, false, "opt-out", 2),
        ("shareable", true, true, "preview", 0),
        ("shareable", true, false, "allowed", 0),
        ("shareable", true, false, "batch", 0),
        ("shareable", true, false, "nonzero", 1),
        ("shareable", true, false, "halted", 2),
    ] {
        let mut task = example.clone();
        task["metadata"]["hk.privacy"] = json!(privacy);
        if dir != "allowed" {
            task["prompt"] = json!(format!("Review the queue for job {dir}."));
        }
        if dir == "nonzero" {
            f.mock.0.reply.lock().await.1["usage"]["cost"] = json!("0.01");
        }
        if dir == "unmarked" {
            task["metadata"] = json!({});
        }
        if dir == "file-reader" {
            task["tools"] = json!(["read_file"]);
            task["result_file"] = Value::Null;
            task["accept"] = json!([]);
        }
        let count = match dir {
            "batch" => 2,
            "private-chain" => 3,
            _ => 1,
        };
        let mut tasks = String::new();
        for i in 0..count {
            let mut task = task.clone();
            if dir == "private-chain" {
                // A reverse-ordered path with a private root and an order-only edge.
                task["id"] = json!(format!("chain-{i}"));
                if i == 2 {
                    task["metadata"]["hk.privacy"] = json!("private");
                } else {
                    task["depends_on"] = json!([format!("chain-{}", i + 1)]);
                    task["context_from_deps"] = json!(i == 0);
                }
            }
            if dir == "batch" {
                task["id"] = json!(format!("job-{i}"));
                task["prompt"] =
                    json!(format!("Case {i}. {}", example["prompt"].as_str().unwrap()));
                let workdir = root.join(format!("work-{i}"));
                fs::create_dir(&workdir).unwrap();
                task["workdir"] = json!(workdir);
            }
            tasks.push_str(&format!("{task}\n"));
        }
        fs::write(root.join("plan/tasks.jsonl"), tasks).unwrap();
        let mut cmd = Command::new(&hk);
        cmd.kill_on_drop(true)
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("HOME", &root)
            .env("RR_CLIENT_KEY", CLIENT)
            .current_dir(&root)
            .args(["swarm", "run", "plan", "--json"]);
        if cloud {
            cmd.arg("--allow-cloud");
        }
        if preview {
            cmd.args(["--check", "--probe"]);
        } else {
            cmd.args(["--out", dir]);
        }
        let output = timeout(Duration::from_secs(20), cmd.output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "HK {dir} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        if dir == "nonzero" {
            assert_eq!(report["counts"]["failed"], 1);
            assert_eq!(report["counts"]["done"], 0);
            assert_eq!(report["providers"][0]["verified_zero"], 0);
            assert!(f.gateway.ledger.lock().await.halted());
            assert!(!report.to_string().contains("return used < limit"));
        } else if dir == "halted" {
            assert_eq!(report["counts"]["done"], 0);
            assert_eq!(report["counts"]["queued"], 1);
            assert_eq!(report["providers"][0]["verified_zero"], 0);
            assert!(f.gateway.ledger.lock().await.halted());
        } else if expected == 2 {
            assert_eq!(report["counts"]["blocked"], count);
            assert!(f.gateway.attempts.lock().await.is_empty());
            let tasks = report["tasks"].as_array().unwrap();
            assert_eq!(tasks.len(), count);
            for task in tasks {
                assert_eq!(task["eligible"], json!([]));
                assert_eq!(task["private"], dir != "opt-out");
            }
        } else if preview {
            assert_eq!(report["blocked"], 0);
            assert_eq!(report["checks"][0]["state"], "ready");
            assert_eq!(report["spend_limit_usd"], 0);
        } else {
            assert_eq!(report["counts"]["done"], count);
            assert_eq!(report["providers"][0]["verified_zero"], count);
            assert_eq!(report["reported_cloud_cost_usd"], 0);
        }
        let posts = f.posts().await;
        assert_eq!(
            posts,
            match dir {
                "allowed" => 1,
                "batch" => 3,
                "nonzero" | "halted" => 4,
                _ => 0,
            }
        );
        assert_eq!(
            f.catalogs(),
            match dir {
                "preview" => 1,
                "allowed" => 3,
                // A gateway ticket window lets the batch reuse one planning lookup.
                "batch" => 6,
                "nonzero" | "halted" => 8,
                _ => 0,
            }
        );
        calls.push(json!({"job":dir,"hk_exit":expected,"counts":report["counts"],"provider_posts_cumulative":posts,
            "provider_catalogs_cumulative":f.catalogs(),"verified_zero":report["providers"][0]["verified_zero"]}));
    }
    let wire = json!(*f.mock.0.posts.lock().await).to_string();
    assert!(wire.contains(example["prompt"].as_str().unwrap()));
    assert!(!wire.contains("job private"));
    assert!(!wire.contains("job unmarked"));
    assert!(!wire.contains("job file-reader"));
    assert!(!wire.contains("job opt-out"));
    assert!(!wire.contains("job preview"));
    assert!(!wire.contains("job halted"));
    assert_eq!(wire.matches("Case 0.").count(), 1);
    assert_eq!(wire.matches("Case 1.").count(), 1);
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 1);
    assert_eq!(f.journal.read(), format!("HK1 5 {MODEL}\nDZDZDZD..."));
    println!("HK_E2E {}", json!(calls));
    fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn damaged_storage_blocks_a_post_and_suppresses_uncommitted_text() {
    use std::fs;
    let f = Fixture::new().await;
    fs::write(&f.journal.path, format!("HK1 4 {MODEL}\nDZ......")).unwrap();
    check(f.post().json(&body()), 503).await;
    assert_eq!((f.catalogs(), f.posts().await), (0, 0));
    check(f.list(), 503).await;
    assert!(f.gateway.ledger.lock().await.halted());

    let f = Fixture::new().await;
    fs::remove_file(&f.journal.path).unwrap();
    check(f.list(), 503).await;
    check(f.post().json(&body()), 503).await;
    assert_eq!((f.catalogs(), f.posts().await), (0, 0));

    let f = Fixture::new().await;
    f.mock.0.pause.store(true, Ordering::SeqCst);
    let post = tokio::spawn(check(f.post().json(&body()), 503));
    timeout(Duration::from_secs(3), f.mock.0.started.notified())
        .await
        .unwrap();
    let original = f.journal.path.with_extension("old");
    fs::rename(&f.journal.path, &original).unwrap();
    // Same contents, different file. The old lock no longer guards this name.
    fs::copy(&original, &f.journal.path).unwrap();
    f.mock.0.release.notify_one();
    let failure = post.await.unwrap();
    assert_eq!(
        failure["error"]["message"],
        "ledger unavailable, dispatch halted"
    );
    assert!(failure.get("choices").is_none());
    assert_eq!(f.journal.read(), format!("HK1 4 {MODEL}\nD......."));
    assert_eq!(fs::read_to_string(&original).unwrap(), f.journal.read());
    check(f.post().json(&body()), 503).await;
    assert_eq!(f.posts().await, 1);
}

#[tokio::test]
async fn kill_after_upstream_acceptance_cannot_repeat_a_dispatch() {
    use std::io::Write;
    use std::process::Stdio;
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        process::Command,
    };

    const PATH_VAR: &str = "HK_TEST_CHILD_JOURNAL";
    const SIGNAL: &str = "fixture-accepted-first-post";
    if let Some(path) = env::var_os(PATH_VAR) {
        let f = Fixture::resume(config(), TestLedger::borrowed(path.into())).await;
        f.mock.0.pause.store(true, Ordering::SeqCst);
        let _post = tokio::spawn(f.post().json(&body()).send());
        timeout(Duration::from_secs(3), f.mock.0.started.notified())
            .await
            .unwrap();
        assert_eq!(f.posts().await, 1);
        println!("{SIGNAL}");
        std::io::stdout().flush().unwrap();
        // Give the parent time to observe the durable debit and kill this process.
        tokio::time::sleep(Duration::from_secs(15)).await;
        panic!("parent did not terminate the child");
    }

    let j = TestLedger::new();
    Ledger::init(&j.path, MODEL, 4).unwrap();
    let mut child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::http::kill_after_upstream_acceptance_cannot_repeat_a_dispatch",
            "--nocapture",
        ])
        .env_clear()
        .env(PATH_VAR, &j.path)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(8), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.contains(SIGNAL) {
                return;
            }
        }
        panic!("child exited without sending a request");
    })
    .await
    .unwrap();
    assert_eq!(j.read(), format!("HK1 4 {MODEL}\nD......."));
    assert!(Ledger::open(&j.path, MODEL, 4).is_err());
    child.kill().await.unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(child.wait().await.unwrap().signal(), Some(9));

    let f = Fixture::resume(config(), j).await;
    let ledger = f.gateway.ledger.lock().await;
    assert!(ledger.halted());
    assert_eq!(ledger.remaining(), 3);
    drop(ledger);
    check(f.list(), 503).await;
    check(f.post().json(&body()), 503).await;
    assert_eq!((f.catalogs(), f.posts().await), (0, 0));
    assert_eq!(f.journal.read(), format!("HK1 4 {MODEL}\nD......."));
}
