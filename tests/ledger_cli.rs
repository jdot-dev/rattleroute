//! Exercise the shipping command parser and offline maintenance paths without keys.
#![cfg(unix)]

use std::{env, fs, os::unix::fs::DirBuilderExt, process::Command};

#[test]
fn offline_status_requires_an_explicit_existing_ledger_and_reports_its_state() {
    let dir = env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("rr offline {}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let path = dir.join("budget");
    let run = |args: &[&str], expected: bool| {
        let output = Command::new(env!("CARGO_BIN_EXE_rr"))
            .env_clear()
            .env("RR_MODEL", "vendor/sample:free")
            .env("RR_LEDGER", &path)
            .env("RR_MAX_REQUESTS", "2")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), expected, "{args:?} {output:?}");
        assert_eq!(output.stderr.is_empty(), expected);
        String::from_utf8(output.stdout).unwrap()
    };

    assert!(run(&["--help"], true).contains("status"));
    run(&["init", "status"], false);
    run(&["--reset"], false);
    run(&["init", "--json"], false);
    run(&["status", "--json", "--reset"], false);
    run(&["status"], false);
    assert!(!path.exists());
    run(&["init"], true);
    run(&["init"], false);
    run(&["serve"], false);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "HK1 2 vendor/sample:free\n...."
    );
    for (events, status) in [
        ("....", "remaining=2 state=ready"),
        ("D...", "remaining=1 state=review"),
        ("DZ..", "remaining=1 state=ready"),
        ("DZD.", "remaining=0 state=review"),
        ("DZDZ", "remaining=0 state=exhausted"),
    ] {
        let image = format!("HK1 2 vendor/sample:free\n{events}");
        fs::write(&path, &image).unwrap();
        assert_eq!(
            run(&["status"], true),
            format!("model=vendor/sample:free limit=2 {status}\n")
        );
        let summary: serde_json::Value =
            serde_json::from_str(&run(&["status", "--json"], true)).unwrap();
        let debited = events.matches('D').count();
        let settled = events.matches('Z').count();
        assert_eq!(summary["debited"], debited);
        assert_eq!(summary["settled"], settled);
        assert_eq!(summary["remaining"], 2 - debited);
        assert_eq!(summary["pending"], debited != settled);
        assert_eq!(
            summary["pending_ordinal"],
            serde_json::json!((debited != settled).then_some(debited))
        );
        assert_eq!(summary["rattle_verified"], false);
        assert_eq!(fs::read_to_string(&path).unwrap(), image);
    }
    fs::write(&path, "HK1 2 vendor/sample:free\nDD..").unwrap();
    run(&["status"], false);
    fs::remove_file(&path).unwrap();
    fs::remove_dir(&dir).unwrap();
}

async fn offline_pool(checked: bool) {
    use serde_json::{json, Value};
    use std::{net::TcpListener, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        process::Command,
        time::timeout,
    };
    let dir = env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("hk-pool-{}-{checked}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let file = dir.join("pool.json");
    let held = [0, 1].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let ports = held.each_ref().map(|s| s.local_addr().unwrap().port());
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rr"));
        cmd.env_clear().kill_on_drop(true).stdin(Stdio::null());
        if checked {
            cmd.env("RR_RATTLE", env::var_os("HK_TEST_POLICY").unwrap())
                .env("RR_RATTLE_SHA256", env::var_os("HK_TEST_SHA256").unwrap());
        }
        cmd
    };
    let mut manifest: Value = serde_json::from_str(include_str!("../examples/lanes.json")).unwrap();
    assert_eq!(manifest["lanes"].as_array().unwrap().len(), ports.len());
    for (i, port) in ports.iter().enumerate() {
        let lane = &mut manifest["lanes"][i];
        let ledger = dir.join(format!("ledger-{i}"));
        let lease = dir.join(format!("lease-{i}"));
        let single = || {
            let mut cmd = command();
            cmd.env("RR_MODEL", lane["model"].as_str().unwrap())
                .env("RR_LEDGER", &ledger)
                .env("RR_MAX_REQUESTS", "2");
            cmd
        };
        assert!(single()
            .arg("init")
            .output()
            .await
            .unwrap()
            .status
            .success());
        let status = single().arg("status").output().await.unwrap();
        assert!(status.status.success());
        assert_eq!(
            String::from_utf8(status.stdout)
                .unwrap()
                .contains("rattle=verified"),
            checked
        );
        let summary = single().args(["status", "--json"]).output().await.unwrap();
        assert!(summary.status.success());
        let value: Value = serde_json::from_slice(&summary.stdout).unwrap();
        assert_eq!(value["rattle_verified"], checked);
        assert_eq!(value["state"], "ready");
        // An incomplete pin must not silently disable verification.
        assert!(!single()
            .env_remove("RR_RATTLE")
            .env("RR_RATTLE_SHA256", "0".repeat(64))
            .arg("status")
            .output()
            .await
            .unwrap()
            .status
            .success());
        fs::write(&lease, r#"{"revision":"one","expires_at":4102444800}"#).unwrap();
        fs::set_permissions(&lease, fs::Permissions::from_mode(0o600)).unwrap();
        lane["port"] = json!(port);
        lane["ledger"] = json!(ledger);
        lane["lease"] = json!(lease);
    }
    fs::write(&file, manifest.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let status = || {
        let mut cmd = command();
        cmd.arg("pool-status").arg(&file);
        cmd
    };
    let first = status().output().await.unwrap();
    assert!(first.status.success());
    let state: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(state["remaining"], 4);
    assert_eq!(state["unassigned"], 0);
    assert_eq!(state["rattle_verified"], checked);
    assert_eq!(state["limit"], 4);
    assert_eq!(state["debited"], 0);
    assert_eq!(state["settled"], 0);
    assert_eq!(state["pending"], 0);
    // Add headroom without granting any extra attempts to the two lanes.
    manifest["limit"] = json!(5);
    fs::write(&file, manifest.to_string()).unwrap();
    let extra = status().output().await.unwrap();
    assert!(extra.status.success());
    let extra: Value = serde_json::from_slice(&extra.stdout).unwrap();
    assert_eq!(extra["unassigned"], 1);
    assert_eq!(extra["remaining"], 4);
    let clients = ["a".repeat(32), "b".repeat(32)];
    let start = || {
        let mut cmd = command();
        cmd.arg("serve-pool")
            .arg(&file)
            .env("RR_A_CLIENT", &clients[0])
            .env("RR_B_CLIENT", &clients[1])
            .env("RR_OPENROUTER_KEY", "c".repeat(32))
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        cmd
    };
    let [first, second] = held;
    drop(first);
    let failed = timeout(Duration::from_secs(5), start().output())
        .await
        .unwrap()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8(failed.stderr)
        .unwrap()
        .contains("cannot bind all"));
    assert!(status().output().await.unwrap().status.success());
    drop(second);
    let mut live = start().spawn().unwrap();
    let mut output = BufReader::new(live.stderr.take().unwrap()).lines();
    let line = timeout(Duration::from_secs(5), output.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(line.contains("serving 2 independent loopback lanes"));
    assert!(!status().output().await.unwrap().status.success());
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    for (i, port) in ports.iter().enumerate() {
        // Close before sending anything. Even the authorized request cannot read an external catalog.
        fs::remove_file(dir.join(format!("lease-{i}"))).unwrap();
        let url = format!("http://127.0.0.1:{port}/v1/models");
        for key in [&clients[1 - i], &clients[i]] {
            let r = http.get(&url).bearer_auth(key).send().await.unwrap();
            assert_eq!(r.status(), if key == &clients[i] { 503 } else { 401 });
        }
    }
    live.kill().await.unwrap();
    let after = status().output().await.unwrap();
    assert!(after.status.success());
    let state: Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(state["remaining"], 4);
    assert_eq!(state["debited"], 0);
    assert!(state["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|l| l["lease_valid"] == false));
    fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn pool_ownership_and_revocation_are_per_lane() {
    offline_pool(false).await;
}

#[tokio::test]
#[ignore = "set HK_TEST_POLICY and HK_TEST_SHA256 to a trusted verified program"]
async fn checked_gateway_replays_ledgers_on_status_and_startup() {
    offline_pool(true).await;
}

#[test]
fn demo_and_help_leave_operator_settings_alone() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("ledger");
    fs::write(&live, "operator data").unwrap();
    let invoke = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_rr"))
            .env_clear()
            .env("TMPDIR", dir.path())
            .env("RR_LEDGER", &live)
            .env("RR_RATTLE", "/this/must/not/run")
            .env("RR_OPENROUTER_KEY", "synthetic-provider-value")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        let out = String::from_utf8(output.stdout).unwrap();
        assert!(!out.contains("synthetic-provider-value"));
        out
    };

    assert_eq!(invoke(&[]), invoke(&["--help"]));
    assert_eq!(
        invoke(&["--version"]),
        format!("rr {}\n", env!("CARGO_PKG_VERSION"))
    );
    let demo = invoke(&["demo"]);
    assert!(demo.contains("remaining=4 state=ready"));
    assert!(demo.contains("remaining=3 state=review"));
    assert!(demo.contains("Retry blocked"));
    assert_eq!(fs::read_to_string(&live).unwrap(), "operator data");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
