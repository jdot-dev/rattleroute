use super::*;
use crate::{lease::Lease, pool::Pool};
use std::{fs, os::unix::fs::PermissionsExt};
use tokio::process::Command;

fn policy() -> Arc<Checker> {
    let path = PathBuf::from(env::var_os("HK_TEST_POLICY").expect("set HK_TEST_POLICY"));
    let hash = env::var("HK_TEST_SHA256").expect("set HK_TEST_SHA256");
    Arc::new(Checker::open(&path, &hash).unwrap())
}

async fn checked(requests: u32) -> Fixture {
    let journal = TestLedger::new();
    Ledger::init(&journal.path, MODEL, requests).unwrap();
    let mut gateway = Gateway::new(
        Config {
            requests,
            ..config()
        },
        &journal.path,
    )
    .unwrap();
    gateway.checker = Some(policy());
    Fixture::attach(gateway, journal).await
}

fn private(path: &Path, data: Value) {
    fs::write(path, data.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn lease_at(path: &Path) -> Value {
    let grant = json!({"revision":"local-1","expires_at":4102444800u64});
    private(path, grant.clone());
    grant
}

#[tokio::test]
async fn ticket_is_authenticated_single_use_and_scoped_to_this_server() {
    let f = Fixture::new().await;
    let plan = check(f.list(), 200).await;
    let h = &plan["hk"];
    assert_eq!(h["version"], 1);
    assert_eq!(h["remaining"], 4);
    assert_eq!(h["window"], 4);
    assert_eq!(h["rate_remaining"], 29);
    assert_eq!(h["rattle"], false);
    let epoch = h["epoch"].as_str().unwrap();
    let ticket = format!("{epoch}-1");
    let post = |t: &str| f.post().header(TICKET, t).json(&body());
    for bad in [
        "bad".into(),
        format!("{epoch}-01"),
        format!("{epoch}-257"),
        format!("{epoch}-0"),
    ] {
        let r = post(&bad).send().await.unwrap();
        assert_eq!(r.status(), 400);
        assert!(!r.headers().contains_key(TICKET));
    }
    check(post(&ticket).header(TICKET, &ticket), 400).await;
    let other = f
        .http
        .post(format!("{}/v1/chat/completions", f.root))
        .header(TICKET, &ticket)
        .json(&body())
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 401);
    assert!(!other.headers().contains_key(TICKET));
    for stale in [
        format!("{epoch}-2"),
        format!("{:032x}-1", u128::from_str_radix(epoch, 16).unwrap() ^ 1),
    ] {
        let error = check(post(&stale), 409).await;
        assert_eq!(error["error"]["stage"], "refused");
        assert_eq!(error["error"]["code"], "stale");
    }
    let ok = post(&ticket).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    assert_eq!(ok.headers()[TICKET], ticket);
    assert_eq!(ok.headers()["x-hk-stage"], "settled");
    let stale = post(&ticket).send().await.unwrap();
    assert_eq!(stale.status(), 409);
    assert_eq!(stale.headers()[TICKET], ticket);
    assert_eq!(stale.headers()["x-hk-stage"], "refused");
    assert_eq!((f.catalogs(), f.posts().await), (2, 1));
    let h = &check(f.list(), 200).await["hk"];
    assert_eq!(h["next"], 2);
    assert_eq!(h["window"], 3);
    assert_eq!(h["remaining"], 3);
    let j = TestLedger::new();
    Ledger::init(&j.path, MODEL, 4).unwrap();
    let first = Gateway::new(config(), &j.path).unwrap();
    let old = format!("{}-1", first.epoch);
    drop(first);
    let restarted = Fixture::resume(config(), j).await;
    check(restarted.post().header(TICKET, old).json(&body()), 409).await;
    assert_eq!(restarted.catalogs(), 0);
}

#[tokio::test]
async fn closed_grant_stops_even_a_previously_announced_window() {
    let j = TestLedger::new();
    Ledger::init(&j.path, MODEL, 4).unwrap();
    let path = j.path.with_extension("lease");
    for bad in [
        json!({"revision":"test","expires_at":0}),
        json!({"revision":"","expires_at":4102444800u64}),
        json!({"revision":"new","expires_at":u64::MAX}),
        json!({"revision":"new","expires_at":4102444800u64,"key":"not permitted"}),
    ] {
        private(&path, bad);
        assert!(Lease::open(&path).is_err());
    }
    let original = lease_at(&path);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(Lease::open(&path).is_err());
    private(&path, original.clone());
    let mut gateway = Gateway::new(config(), &j.path).unwrap();
    gateway.lease = Some(Lease::open(&path).unwrap());
    let f = Fixture::attach(gateway, j).await;
    let h = &check(f.list(), 200).await["hk"];
    assert_eq!(h["lease_expires_at"], original["expires_at"]);
    let ticket = format!("{}-1", h["epoch"].as_str().unwrap());
    private(
        &path,
        json!({"revision":"changed","expires_at":4102444800u64}),
    );
    let err = check(f.post().header(TICKET, ticket).json(&body()), 503).await;
    assert_eq!(err["error"]["code"], "lease");
    private(&path, original);
    check(f.list(), 503).await;
    assert_eq!((f.catalogs(), f.posts().await), (1, 0));
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 4);
    let live = Lease::open(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(!live.active());
}

const OTHER: &str = "test-other-ccccccccccccccccccccccccccccccccc";

struct Pair {
    a: TestLedger,
    b: TestLedger,
    manifest: Value,
}

fn pair() -> Pair {
    let a = TestLedger::new();
    let b = TestLedger::new();
    let lanes = [(&a, "A", 20138), (&b, "B", 20139)].map(|(j, name, port)| {
        Ledger::init(&j.path, MODEL, 2).unwrap();
        let path = j.path.with_extension("lease");
        lease_at(&path);
        json!({"model":MODEL,"port":port,"ledger":j.path,"lease":path,"requests":2,
            "client_env":format!("RR_{name}_CLIENT"),"provider_env":"RR_REMOTE"})
    });
    Pair {
        a,
        b,
        manifest: json!({"limit":5,"lanes":lanes}),
    }
}

fn keys(name: &str) -> Option<String> {
    match name {
        "RR_A_CLIENT" => Some(CLIENT.into()),
        "RR_B_CLIENT" => Some(OTHER.into()),
        "RR_REMOTE" => Some(PROVIDER.into()),
        _ => None,
    }
}

#[tokio::test]
async fn pool_conserves_partitions_validates_secrets_and_reports_unresolved_dispatch() {
    let pair = pair();
    for (pointer, value) in [
        ("/limit", json!(3)),
        ("/limit", json!(257)),
        ("/lanes/1/requests", json!(0)),
        ("/lanes/1/port", json!(20138)),
        ("/lanes/1/port", json!(0)),
        ("/lanes/1/client_env", json!("PATH")),
        ("/lanes/1/client_env", json!("RR_RATTLE_SHA256")),
        ("/lanes/1/provider_env", json!("RR_LEDGER")),
        ("/lanes/1/client_env", json!("RR_A_CLIENT")),
        ("/lanes/1/provider_env", json!("RR_A_CLIENT")),
        ("/lanes/1/ledger", json!(pair.a.path)),
        ("/lanes/1/lease", json!(pair.b.path)),
        ("/lanes/1/ledger", json!("relative")),
        ("/lanes/1/model", json!("vendor/paid")),
    ] {
        let mut bad = pair.manifest.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            serde_json::from_value::<Pool>(bad)
                .unwrap()
                .validate()
                .is_err(),
            "{pointer}"
        );
    }
    let pool: Pool = serde_json::from_value(pair.manifest).unwrap();
    let (spare, _) = pool.validate().unwrap();
    assert_eq!(spare, 1);
    for key in [
        None,
        Some(CLIENT.to_owned()),
        Some(PROVIDER.to_owned()),
        Some("short".into()),
    ] {
        assert!(pool
            .gateways(None, |n| if n == "RR_B_CLIENT" {
                key.clone()
            } else {
                keys(n)
            })
            .is_err());
    }
    let live = pool.gateways(None, keys).unwrap();
    assert!(pool.status(spare, None).await.is_err());
    assert!(Arc::ptr_eq(&live[0].attempts, &live[1].attempts));
    for i in 0..RPM {
        assert!(live[i % 2].admit_request().await.is_ok());
    }
    assert!(matches!(
        live[1].admit_request().await,
        Err(Failure::Rate(1..=60_000))
    ));
    assert!(live[0].ledger.lock().await.begin(1, true, true).is_ok());
    assert_eq!(live[1].ledger.lock().await.remaining(), 2);
    drop(live);
    let status = pool.status(spare, None).await.unwrap();
    assert_eq!(status["pending"], 1);
    assert_eq!(status["settled"], 0);
    assert_eq!(status["debited"], 1);
    assert_eq!(status["unassigned"], 1);
    assert_eq!(status["remaining"], 3);
    assert_eq!(status["lanes"][0]["lease_valid"], true);
    assert_eq!(status["lanes"][0]["state"], "review");
    assert_eq!(status["lanes"][0]["pending_ordinal"], 1);
    assert_eq!(status["lanes"][1]["state"], "ready");
    assert!(status["lanes"][1]["pending_ordinal"].is_null());
    for private in [
        CLIENT,
        PROVIDER,
        OTHER,
        "RR_",
        pair.a.path.to_str().unwrap(),
    ] {
        assert!(!status.to_string().contains(private));
    }
}

#[tokio::test]
#[ignore = "set HK_TEST_POLICY and HK_TEST_SHA256 to the trusted Rattle binary and digest"]
async fn native_checker_vetoes_before_and_after_a_debit() {
    let checker = policy();
    let (_, allow) = Decision::dispatch(2, 80, [true, true, false, true, true]);
    let (_, reject) = Decision::dispatch(2, 80, [true, false, false, true, true]);
    checker.verify(&[allow, reject]).await.unwrap();
    // The frame contains a nonzero decimal but claims it can be released.
    let wrong = Decision::release(b"0.01", [true, false, true, true]).unwrap();
    assert!(checker.verify(&[wrong]).await.is_err());
    let j = TestLedger::new();
    let local = j.path.with_extension("policy");
    let source = PathBuf::from(env::var_os("HK_TEST_POLICY").unwrap());
    fs::copy(&source, &local).unwrap();
    let hash = env::var("HK_TEST_SHA256").unwrap();
    assert!(Checker::open(&local, &"0".repeat(64)).is_err());
    fs::set_permissions(&local, fs::Permissions::from_mode(0o770)).unwrap();
    assert!(Checker::open(&local, &hash).is_err());
    fs::set_permissions(&local, fs::Permissions::from_mode(0o700)).unwrap();
    Ledger::init(&j.path, MODEL, 4).unwrap();
    let mut gateway = Gateway::new(config(), &j.path).unwrap();
    gateway.checker = Some(Arc::new(Checker::open(&local, &hash).unwrap()));
    let f = Fixture::attach(gateway, j).await;
    assert_eq!(check(f.list(), 200).await["hk"]["rattle"], true);
    fs::write(&local, b"changed").unwrap();
    let denied = check(f.post().json(&body()), 503).await;
    assert_eq!(denied["error"]["code"], "checker");
    assert_eq!(denied["error"]["stage"], "refused");
    assert_eq!(f.posts().await, 0);
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 4);
    fs::copy(&source, &local).unwrap();
    f.mock.0.pause.store(true, Ordering::SeqCst);
    let dispatch = tokio::spawn(check(f.post().json(&body()), 502));
    timeout(Duration::from_secs(4), f.mock.0.started.notified())
        .await
        .unwrap();
    fs::write(&local, b"changed").unwrap();
    f.mock.0.release.notify_one();
    let denied = dispatch.await.unwrap();
    assert_eq!(denied["error"]["stage"], "pending");
    assert!(denied.get("choices").is_none());
    assert_eq!(f.journal.read(), format!("HK1 4 {MODEL}\nD......."));
    assert_eq!(f.posts().await, 1);
    assert!(f.gateway.ledger.lock().await.halted());
    let f = checked(2).await;
    let cost = format!("0.{}", "0".repeat(59));
    f.mock.0.reply.lock().await.1["usage"]["cost"] = json!(cost);
    check(f.post().json(&body()), 502).await;
    assert_eq!(f.journal.read(), format!("HK1 2 {MODEL}\nD..."));
}

fn hk_plan(root: &Path, endpoints: &[&Fixture], count: usize, kind: &str) {
    let plan = root.join("plan");
    fs::create_dir_all(&plan).unwrap();
    let providers: Vec<_> = endpoints
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            json!({"name":format!("lane-{idx}"),"kind":kind,"base_url":format!("{}/v1", f.root),
            "api_key_env":format!("RR_{idx}_KEY"),
            "require_rattle":kind == "gateway" && f.gateway.checker.is_some(),
            "models":[{"id":format!("openrouter/{MODEL}"),"capabilities":["review"]}],
            "slots":1, "quota":{"requests":64,"tokens":640_000,"window_secs":86400}})
        })
        .collect();
    let pool = json!({"concurrency":endpoints.len(),"providers":providers});
    fs::write(plan.join("pool.json"), pool.to_string()).unwrap();
    let mut tasks = String::new();
    for i in 0..count {
        let mut task: Value =
            serde_json::from_str(include_str!("../../../examples/plan/task.json")).unwrap();
        let work = root.join(format!("work-{i}"));
        fs::create_dir_all(&work).unwrap();
        task["id"] = json!(format!("test-{i}"));
        task["workdir"] = json!(work);
        task["limits"]["token_budget"] = json!(10_000);
        task["accept"][0]["pattern"] = json!("^MOCK_OK$");
        tasks.push_str(&format!("{task}\n"));
    }
    fs::write(plan.join("tasks.jsonl"), tasks).unwrap();
}

async fn hk(root: &Path, args: &[&str], exit: i32) -> Value {
    let binary = PathBuf::from(env::var_os("HK_TEST_BINARY").expect("set HK_TEST_BINARY"));
    assert!(binary.is_absolute());
    let out = timeout(
        Duration::from_secs(30),
        Command::new(binary)
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("HOME", root)
            .env("RR_0_KEY", CLIENT)
            .env("RR_1_KEY", OTHER)
            .kill_on_drop(true)
            .current_dir(root)
            .arg("swarm")
            .args(args)
            .arg("--json")
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        out.status.code(),
        Some(exit),
        "{args:?}: {} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    for private in [CLIENT, OTHER, PROVIDER, "MOCK_OK", "A job may retry"] {
        assert!(!report.to_string().contains(private));
    }
    report
}

const RUN: &[&str] = &["run", "plan", "--allow-cloud", "--out", "out"];
const PREVIEW: &[&str] = &["run", "plan", "--allow-cloud", "--check", "--probe"];

#[tokio::test]
#[ignore = "set HK_TEST_BINARY to a trusted gateway-aware HK"]
async fn hk_can_require_the_native_checker_before_sending_any_prompt() {
    let f = Fixture::new().await;
    let root = f.journal.path.parent().unwrap();
    hk_plan(root, &[&f], 1, "gateway");
    let path = root.join("plan/pool.json");
    let mut pool: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    pool["providers"][0]["require_rattle"] = json!(true);
    fs::write(path, pool.to_string()).unwrap();
    let r = hk(root, RUN, 2).await;
    let b = &r["providers"][0];
    assert_eq!(b["note"], "gateway Rattle checks required");
    assert_eq!(b["cloud_attempts"], 0);
    assert_eq!(r["counts"]["queued"], 1);
    assert_eq!((f.catalogs(), f.posts().await), (1, 0));
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 4);
}

#[tokio::test]
#[ignore = "set HK_TEST_BINARY, HK_TEST_POLICY and HK_TEST_SHA256 to trusted artifacts"]
async fn hk_wait_replans_after_a_local_rate_refusal_inside_the_window() {
    let f = checked(4).await;
    let root = f.journal.path.parent().unwrap();
    hk_plan(root, &[&f], 2, "gateway");
    f.mock.0.pause.store(true, Ordering::SeqCst);
    let run = hk(
        root,
        &["run", "plan", "--allow-cloud", "--out", "out", "--wait"],
        0,
    );
    let compete = async {
        timeout(Duration::from_secs(8), f.mock.0.started.notified())
            .await
            .unwrap();
        // Another client used the entire minute while HK's first POST was in flight.
        let mut attempts = f.gateway.attempts.lock().await;
        let old = Instant::now() - Duration::from_millis(58_500);
        *attempts = VecDeque::from(vec![old; RPM]);
        drop(attempts);
        f.mock.0.pause.store(false, Ordering::SeqCst);
        f.mock.0.release.notify_one();
    };
    let (r, ()) = tokio::join!(run, compete);
    let b = &r["providers"][0];
    assert_eq!(b["local_refusals"], 1);
    assert_eq!(b["cloud_attempts"], 2);
    assert_eq!(b["verified_zero"], 2);
    assert_eq!(b["remaining"], 62);
    assert_eq!(b["tokens_remaining"], 639_980);
    assert_eq!(r["counts"]["done"], 2);
    assert_eq!(r["tasks"][1]["attempt"], 2);
    assert_eq!((f.catalogs(), f.posts().await), (4, 2));
    assert_eq!(f.gateway.ledger.lock().await.remaining(), 2);
}

#[tokio::test]
#[ignore = "set HK_TEST_BINARY, HK_TEST_POLICY and HK_TEST_SHA256 to trusted artifacts"]
async fn hk_burst_planning_measured_against_legacy_and_native_checker() {
    for kind in ["omniroute", "gateway"] {
        for preview in [false, true] {
            let f = checked(32).await;
            let root = f.journal.path.parent().unwrap();
            hk_plan(root, &[&f], 16, kind);
            if preview {
                let probe = hk(root, PREVIEW, 0).await;
                assert_eq!(probe["blocked"], 0);
                if kind == "gateway" {
                    assert_eq!(probe["checks"][0]["gateway"]["rattle"], true);
                }
            }
            let enhanced = kind == "gateway";
            let report = hk(root, RUN, if enhanced { 0 } else { 2 }).await;
            let expected = if enhanced {
                16
            } else {
                15 - usize::from(preview)
            };
            let catalogs = if enhanced {
                20 + usize::from(preview)
            } else {
                30
            };
            let b = &report["providers"][0];
            assert_eq!(report["counts"]["done"], expected);
            assert_eq!(f.posts().await, expected);
            assert_eq!(f.catalogs(), catalogs);
            assert_eq!(report["evaluation"][0]["passed"], expected);
            assert_eq!(b["verified_zero"], expected);
            assert_eq!(b["cloud_attempts"], if enhanced { 16 } else { 15 });
            if enhanced {
                assert_eq!(b["remaining"], 48);
                assert_eq!(b["gateway"]["remaining"], 16);
                assert_eq!(b["local_refusals"], 0);
                assert_eq!(report["reported_cloud_cost_usd"], 0);
                assert_eq!(report["evaluation"][0]["tokens_per_pass"], 10);
                assert_eq!(
                    hk(root, &["status", "out"], 0).await["providers"][0]["verified_zero"],
                    16
                );
            }
            println!(
                "BURST {}",
                json!({"kind":kind,"preview":preview,"done":expected,
                "provider_catalogs":f.catalogs(),"calls":b["cloud_attempts"],"posts":f.posts().await,
                "ledger_left":f.gateway.ledger.lock().await.remaining(),"rattle":true})
            );
        }
    }
}

#[tokio::test]
#[ignore = "set HK_TEST_BINARY, HK_TEST_POLICY and HK_TEST_SHA256 to trusted artifacts"]
async fn hk_releases_only_pre_dispatch_refusals_and_halts_post_dispatch_errors() {
    for case in ["changed", "upstream", "exhausted", "wrong_answer", "rate"] {
        let f = checked(if case == "exhausted" { 2 } else { 8 }).await;
        let root = f.journal.path.parent().unwrap();
        hk_plan(root, &[&f], 3, "gateway");
        match case {
            "changed" => f.mock.0.price_change.store(2, Ordering::SeqCst),
            "upstream" => f.mock.0.reply.lock().await.0 = StatusCode::TOO_MANY_REQUESTS,
            "wrong_answer" => {
                f.mock.0.reply.lock().await.1["choices"][0]["message"]["content"] = json!("WRONG")
            }
            "rate" => {
                for _ in 0..RPM {
                    assert!(f.gateway.admit_request().await.is_ok());
                }
            }
            _ => (),
        }
        let exit = if matches!(case, "upstream" | "wrong_answer") {
            1
        } else {
            2
        };
        let r = hk(root, RUN, exit).await;
        let b = &r["providers"][0];
        let n = f.posts().await;
        assert_eq!(b["cloud_attempts"], n);
        assert_eq!(b["remaining"], 64 - n);
        match case {
            "changed" => {
                assert_eq!(n, 1);
                assert_eq!(b["verified_zero"], 1);
                assert_eq!(b["local_refusals"], 1);
                assert_eq!(b["tokens_remaining"], 639_990);
                assert_eq!(r["reported_cloud_cost_usd"], 0);
                assert_eq!(r["counts"]["queued"], 2);
                assert_eq!(f.catalogs(), 3);
                f.mock.0.price_change.store(usize::MAX, Ordering::SeqCst);
                let done = hk(root, &["resume", "out"], 0).await;
                assert_eq!(done["providers"][0]["verified_zero"], 3);
                assert_eq!(done["providers"][0]["local_refusals"], 1);
                assert_eq!(f.posts().await, 3);
            }
            "upstream" => {
                assert_eq!(n, 1);
                assert_eq!(b["unverified"], 1);
                assert_eq!(b["local_refusals"], 0);
                assert_eq!(b["tokens_remaining"], 630_000);
                assert_eq!(b["state"], "suspended");
                assert_eq!(r["counts"]["queued"], 2);
                assert!(r["reported_cloud_cost_usd"].is_null());
                assert!(f.gateway.ledger.lock().await.halted());
                hk(root, &["resume", "out", "--retry-interrupted"], 1).await;
                assert_eq!(f.posts().await, 1);
            }
            "exhausted" => {
                assert_eq!(n, 2);
                assert_eq!(b["state"], "gateway exhausted");
                assert_eq!(f.catalogs(), 3);
                assert_eq!(r["counts"]["queued"], 1);
            }
            "wrong_answer" => {
                assert_eq!(n, 3);
                assert_eq!(r["evaluation"][0]["rejected"], 3);
                assert_eq!(b["verified_zero"], 3);
                assert!(r["evaluation"][0]["tokens_per_pass"].is_null());
            }
            "rate" => {
                assert_eq!(n, 0);
                assert_eq!(b["state"], "rate limited");
                assert_eq!(r["counts"]["queued"], 3);
                assert!(b["retry_at_ms"].as_u64().unwrap() > 0);
            }
            _ => unreachable!(),
        }
        println!(
            "OUTCOME {}",
            json!({"case":case,"counts":r["counts"],"route":b,"posts":n})
        );
    }
}

#[tokio::test]
#[ignore = "set HK_TEST_BINARY, HK_TEST_POLICY and HK_TEST_SHA256 to trusted artifacts"]
async fn two_concurrent_routes_share_a_limit_and_isolate_a_pending_post() {
    let pair = pair();
    let pool: Pool = serde_json::from_value(pair.manifest).unwrap();
    let (spare, checks) = pool.validate().unwrap();
    assert_eq!(spare, 1);
    policy().verify(&checks).await.unwrap();
    let mut routes = pool.gateways(Some(policy()), keys).unwrap().into_iter();
    let a = Fixture::attach(routes.next().unwrap(), pair.a).await;
    let b = Fixture::attach(routes.next().unwrap(), pair.b).await;
    let root = a.journal.path.parent().unwrap();
    hk_plan(root, &[&a, &b], 3, "gateway");
    for f in [&a, &b] {
        f.mock.0.pause.store(true, Ordering::SeqCst);
    }
    a.mock.0.reply.lock().await.0 = StatusCode::BAD_GATEWAY;
    // No second lane can release the barrier unless both upstream calls are in flight.
    let barrier = async {
        timeout(Duration::from_secs(5), async {
            tokio::join!(a.mock.0.started.notified(), b.mock.0.started.notified());
        })
        .await
        .expect("both providers should have an outstanding debit");
        for f in [&a, &b] {
            assert_eq!(f.journal.read(), format!("HK1 2 {MODEL}\nD..."));
            assert_eq!(f.posts().await, 1);
            f.mock.0.pause.store(false, Ordering::SeqCst);
            f.mock.0.release.notify_one();
        }
    };
    let (r, ()) = tokio::join!(hk(root, RUN, 1), barrier);
    assert_eq!(r["counts"]["done"], 2);
    assert_eq!(r["counts"]["failed"], 1);
    assert_eq!(r["providers"][0]["unverified"], 1);
    assert_eq!(r["providers"][1]["verified_zero"], 2);
    assert_eq!(a.journal.read(), format!("HK1 2 {MODEL}\nD..."));
    assert_eq!(b.journal.read(), format!("HK1 2 {MODEL}\nDZDZ"));
    assert_eq!((a.posts().await, b.posts().await), (1, 2));
    assert_eq!(a.gateway.attempts.lock().await.len(), 5);
    assert!(r["reported_cloud_cost_usd"].is_null());
    println!(
        "CONCURRENT {}",
        json!({"held":r["providers"][0],"healthy":r["providers"][1],"counts":r["counts"]})
    );
}

#[tokio::test]
#[ignore = "controlled timing fixture, requires HK_TEST_BINARY, HK_TEST_POLICY and HK_TEST_SHA256"]
async fn measure_checked_and_unchecked_planning_costs() {
    // Run separately with --test-threads=1. Never use elapsed time as a correctness assertion.
    for delay in [20, 250] {
        for round in 0..3 {
            let configs = [("omniroute", false), ("gateway", false), ("gateway", true)];
            for i in 0..3 {
                let (kind, check) = configs[(i + round) % 3];
                let f = if check {
                    checked(16).await
                } else {
                    Fixture::with_config(Config {
                        requests: 16,
                        ..config()
                    })
                    .await
                };
                f.mock.0.catalog_ms.store(10, Ordering::SeqCst);
                f.mock.0.answer_ms.store(delay, Ordering::SeqCst);
                let root = f.journal.path.parent().unwrap();
                hk_plan(root, &[&f], 12, kind);
                let start = Instant::now();
                let r = hk(root, RUN, 0).await;
                let ms = start.elapsed().as_millis();
                assert_eq!(r["counts"]["done"], 12);
                assert_eq!(f.posts().await, 12);
                assert_eq!(f.catalogs(), if kind == "gateway" { 15 } else { 24 });
                println!(
                    "TIMING {}",
                    json!({"kind":kind,"rattle":check,"chat_ms":delay,"catalog_ms":10,
                    "round":round+1,"elapsed_ms":ms,"catalogs":f.catalogs(),"checked_passes":r["evaluation"][0]["passed"]})
                );
            }
        }
    }
}

#[tokio::test]
#[ignore = "set HK_TEST_POLICY and HK_TEST_SHA256 to the trusted Rattle binary and digest"]
async fn checked_restart_reads_every_position_even_across_frame_boundaries() {
    let checker = policy();
    let j = TestLedger::new();
    Ledger::init(&j.path, MODEL, 256).unwrap();
    let mut image = fs::read(&j.path).unwrap();
    let start = image.len() - 512;
    for n in 0..=512 {
        if n > 0 {
            image[start + n - 1] = b"DZ"[(n - 1) % 2];
            fs::write(&j.path, &image).unwrap();
        }
        let ledger = Ledger::open(&j.path, MODEL, 256).unwrap();
        ledger.audit(&checker).await.unwrap();
        assert_eq!(ledger.halted(), n % 2 == 1);
        assert_eq!(ledger.remaining(), 256 - (n as u32).div_ceil(2));
    }
    // Both of these isolated chunks are valid starting from idle. The shared
    // prefix says the first must be full, so an earlier gap cannot go unnoticed.
    let gap = [b'.'; 60];
    let follow = *b"DZ";
    checker
        .verify(&[Decision::fragment(&gap, 0), Decision::fragment(&follow, 2)])
        .await
        .unwrap();
    assert!(checker
        .verify(&[Decision::fragment(&gap, 2), Decision::fragment(&follow, 0)])
        .await
        .is_err());
    assert!(checker
        .verify(&[Decision::fragment(b"D.", 2)])
        .await
        .is_err());
}

#[tokio::test]
#[ignore = "set HK_TEST_BINARY, HK_TEST_POLICY and HK_TEST_SHA256 to trusted artifacts"]
async fn hybrid_example_spills_only_shareable_fixes_and_lookups_while_local_is_busy() {
    const LOCAL: &str = "fixture-basalt";
    async fn local_chat(
        State(mock): State<Mock>,
        headers: HeaderMap,
        Json(req): Json<Value>,
    ) -> Json<Value> {
        assert!(!headers.contains_key(header::AUTHORIZATION));
        assert!(!headers.contains_key(TICKET));
        assert_eq!(req["model"], LOCAL);
        mock.0.posts.lock().await.push(req);
        if mock.0.pause.swap(false, Ordering::SeqCst) {
            mock.0.started.notify_one();
            mock.0.release.notified().await;
        }
        let mut reply = answer();
        reply["model"] = json!(LOCAL);
        Json(reply)
    }
    let local = Mock::new();
    let base = serve(
        Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({"data":[{"id":LOCAL,
            "owned_by":"basalt","status":{"value":"loaded"}}]}))
                }),
            )
            .route(
                "/v1/status",
                get(|| async {
                    Json(json!({"service":"basalt","model":LOCAL,
            "loaded":true,"paused":false,"concurrency":{"serving":1,"queued":0,"running":0}}))
                }),
            )
            .route("/v1/chat/completions", post(local_chat))
            .with_state(local.clone()),
    )
    .await;
    let cloud = checked(4).await;
    let root = cloud.journal.path.parent().unwrap();
    let caps = [
        "fix",
        "extract",
        "review",
        "long-context",
        "fix",
        "long-context",
    ];
    hk_plan(root, &[&cloud], caps.len(), "gateway");
    let mut pool: Value =
        serde_json::from_str(include_str!("../../../examples/hybrid.json")).unwrap();
    pool["providers"][0]["base_url"] = json!(format!("{base}/v1"));
    let lane = &mut pool["providers"][1];
    lane["base_url"] = json!(format!("{}/v1", cloud.root));
    lane["models"][0]["id"] = json!(format!("openrouter/{MODEL}"));
    lane["api_key_env"] = json!("RR_0_KEY");
    private(&root.join("plan/pool.json"), pool);
    let file = root.join("plan/tasks.jsonl");
    let mut tasks = String::new();
    for (i, line) in fs::read_to_string(&file).unwrap().lines().enumerate() {
        let mut t: Value = serde_json::from_str(line).unwrap();
        t["metadata"]["hk.capability"] = json!(caps[i]);
        t["prompt"] = json!(format!("case-{i}"));
        if i == 0 {
            t["metadata"].as_object_mut().unwrap().remove("hk.privacy");
        } else if i == 3 {
            t["depends_on"] = json!(["test-0"]);
            t["context_from_deps"] = json!(false);
        }
        tasks.push_str(&format!("{t}\n"));
    }
    fs::write(file, tasks).unwrap();
    // Keep the first private job running until both shareable jobs have reached
    // the provider. There is spare budget for any accidental third disclosure.
    local.0.pause.store(true, Ordering::SeqCst);
    cloud.mock.0.pause.store(true, Ordering::SeqCst);
    let barrier = async {
        timeout(Duration::from_secs(5), async {
            local.0.started.notified().await;
            for _ in 0..2 {
                cloud.mock.0.started.notified().await;
                cloud.mock.0.release.notify_one();
            }
            cloud.mock.0.pause.store(false, Ordering::SeqCst);
            local.0.release.notify_one();
        })
        .await
        .expect("both cloud jobs should overlap the private worker");
    };
    let (report, ()) = tokio::join!(hk(root, RUN, 0), barrier);
    assert_eq!(report["counts"]["done"], 6);
    assert_eq!(report["quality_routing"], true);
    assert_eq!(report["providers"][1]["verified_zero"], 2);
    assert_eq!(report["providers"][1]["gateway"]["rattle"], true);
    assert_eq!(cloud.journal.read(), format!("HK1 4 {MODEL}\nDZDZ...."));
    let prompts = |posts: &[Value]| {
        let mut ids: Vec<_> = posts
            .iter()
            .map(|p| {
                p["messages"].as_array().unwrap().last().unwrap()["content"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(
        prompts(&local.0.posts.lock().await),
        ["case-0", "case-1", "case-2", "case-3"]
    );
    assert_eq!(
        prompts(&cloud.mock.0.posts.lock().await),
        ["case-4", "case-5"]
    );
    println!(
        "HYBRID {}",
        json!({"counts":report["counts"],"providers":report["providers"]})
    );
}
