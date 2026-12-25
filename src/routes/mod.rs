//! Named routes have their own auth, budgets and wire protocol. They cannot
//! mint HK tickets or settle a checked OpenRouter ledger.
mod app_ui;
mod chat;
mod config;
mod dashboard;
mod dispatch;
mod draft_ui;
mod plan;
mod providers;
mod route_edit;
mod state;
mod stream;
#[cfg(test)]
mod tests;
mod tui;

use crate::{validate_key, Checker};
use chat::Needs;
pub(super) use config::valid_id;
use config::Manifest;
use plan::Plan;
use state::{now, Outcome, Snapshot, Store};
use std::{env, ffi::OsString, net::Ipv4Addr, path::Path, time::Duration};
use tokio::net::TcpListener;

const HELP: &str = "Usage: rr routes <command> [FILE] [options]

  providers                     List built-in endpoints and documentation

  example STATE [--claude]      Print a starter manifest using this absolute state path
                                --claude selects pinned Sonnet and Haiku routes
  config FILE                   Show editable route metadata and source revision
  stage FILE PATCH NEW_FILE     Create a new private validated manifest (no activation)
  init FILE                     Create route state once from a private manifest
  status FILE                   Inspect a disk snapshot; pending activity is unknown
  status FILE --live            Inspect a trusted running listener (RR_CLIENT_KEY)
  tui FILE [--live] [--once]    Read-only terminal dashboard; --once prints all views
  draft FILE PATCH --live [--json] Preview a private route draft; no writes or reload
  explain FILE ID               Preview selection from disk without sending a prompt
                                [--tokens N] [--bytes N] [--tools] [--stream]
  models FILE ACCOUNT           Query one upstream model list (GET only)
  serve FILE                    Serve named routes on the configured loopback port
  ack FILE ACCOUNT ATTEMPT      Acknowledge a reviewed pending debit while stopped

Use --allow-unpriced with serve, disk status/tui, explain or models for unpriced paths.
They can incur charges. Checked routes can send prompts to OpenRouter.
Supply RR_CLIENT_KEY to serve. Set only RR_KEY_* variables named in the file.
Clients use rr ask --route ID or rr mcp --route ID with RR_CLIENT_KEY and RR_PORT.
See docs/routing.md for an example and recovery steps.";

fn requirements(args: &[String]) -> Result<Needs, &'static str> {
    let mut n = Needs::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stream" if !n.stream => n.stream = true,
            "--tools" if !n.tools => n.tools = true,
            "--tokens" if n.tokens == 0 => {
                n.tokens = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|v| (1..=65536).contains(v))
                    .ok_or(HELP)?;
            }
            "--bytes" if n.bytes == 0 => {
                n.bytes = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|v| (1..=crate::BODY_LIMIT).contains(v))
                    .ok_or(HELP)?;
            }
            _ => return Err(HELP),
        }
    }
    if n.tokens == 0 {
        n.tokens = chat::default_tokens();
    }
    Ok(n)
}

// Live inspection is explicit so an offline command never sends the client key.
// The running listener supplies its actual access policy and permit state.
async fn live_status(config: &Manifest, key: &str) -> Result<serde_json::Value, &'static str> {
    const ERR: &str = "live status unavailable; verify the listener or inspect a disk snapshot";
    validate_key(key)?;
    let response = crate::client(false)?
        .get(format!("http://127.0.0.1:{}/v1/routes", config.port))
        .bearer_auth(key)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| ERR)?;
    let bytes = crate::read_limited(response, crate::CATALOG_LIMIT)
        .await
        .ok_or(ERR)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ERR)?;
    if value["source"] != "live"
        || value["state_id"] != state::state_id(&config.state)
        || value["observed_at"].as_u64().is_none()
        || value["state_updated_at"].as_u64().is_none()
        || value["sequence"].as_u64().is_none()
        || value["allow_unpriced"].as_bool().is_none()
        || !value["routes"].is_array()
    {
        return Err(ERR);
    }
    Ok(value)
}

pub(super) async fn run(args: impl Iterator<Item = OsString>) -> Result<(), &'static str> {
    let mut parts = args
        .map(|s| s.into_string().map_err(|_| HELP))
        .collect::<Result<Vec<_>, _>>()?;
    if parts.is_empty() || (parts.len() == 1 && matches!(parts[0].as_str(), "-h" | "--help")) {
        println!("{HELP}");
        return Ok(());
    }
    if parts == ["providers"] {
        println!("{}", serde_json::json!(providers::PRESETS));
        return Ok(());
    }
    let allow_unpriced = parts.last().is_some_and(|s| s == "--allow-unpriced");
    if allow_unpriced {
        parts.pop();
    }
    let [command, path, args @ ..] = parts.as_slice() else {
        return Err(HELP);
    };
    if command == "example" && !allow_unpriced {
        if !Path::new(path).is_absolute() {
            return Err("use an absolute path for the route state");
        }
        let sample = match args {
            [] => include_str!("../../examples/routes.json"),
            [flag] if flag == "--claude" => include_str!("../../examples/claude.json"),
            _ => return Err(HELP),
        };
        let mut example: serde_json::Value = serde_json::from_str(sample).map_err(|_| HELP)?;
        example["state"] = serde_json::json!(path);
        println!(
            "{}",
            serde_json::to_string_pretty(&example).map_err(|_| HELP)?
        );
        return Ok(());
    }
    if command == "draft" {
        if allow_unpriced {
            return Err(HELP);
        }
        let (patch, json) = match args {
            [patch, live] if live == "--live" => (patch, false),
            [patch, live, json] if live == "--live" && json == "--json" => (patch, true),
            _ => return Err(HELP),
        };
        return draft_ui::run(Path::new(path), Path::new(patch), json).await;
    }
    if command == "tui" {
        let live = args.iter().any(|arg| arg == "--live");
        let once = args.iter().any(|arg| arg == "--once");
        if args.len() != usize::from(live) + usize::from(once) || (live && allow_unpriced) {
            return Err(HELP);
        }
        return tui::run(Path::new(path), live, once, allow_unpriced).await;
    }
    // Configuration previews are credential-free; staging never reads route
    // state, loads keys or changes the running listener.
    if matches!(command.as_str(), "config" | "stage") {
        if allow_unpriced {
            return Err(HELP);
        }
        match (command.as_str(), args) {
            ("config", []) => {
                let manifest = Manifest::read(Path::new(path))?;
                println!(
                    "{}",
                    route_edit::projection(&manifest).map_err(route_edit::EditError::code)?
                );
                return Ok(());
            }
            ("stage", [patch, output]) => {
                println!(
                    "{}",
                    route_edit::stage(Path::new(path), Path::new(patch), Path::new(output))?
                );
                return Ok(());
            }
            _ => return Err(HELP),
        }
    }
    let mut config = Manifest::read(Path::new(path))?;
    match (command.as_str(), args) {
        ("init", []) if !allow_unpriced => {
            Store::init(&config.state)?;
            println!(
                "Created private state for {} accounts and {} routes",
                config.accounts.len(),
                config.routes.len()
            );
            return Ok(());
        }
        ("ack", [account, id]) if !allow_unpriced => {
            let mut store = Store::open(&config.state)?;
            store.finish(account, id.parse().map_err(|_| HELP)?, Outcome::Reviewed)?;
            println!("Review recorded. The attempt remains charged to the account.");
            return Ok(());
        }
        _ => (),
    }
    let key = env::var("RR_CLIENT_KEY").ok();
    if command == "status" && args == ["--live"] {
        if allow_unpriced {
            return Err("live status reports the running listener's access policy");
        }
        println!(
            "{}",
            live_status(&config, key.as_deref().ok_or("RR_CLIENT_KEY")?).await?
        );
        return Ok(());
    }
    config.load_keys(key.as_deref(), |var| env::var(var).ok())?;
    match (command.as_str(), args) {
        ("serve", []) => {
            let key = key.ok_or("RR_CLIENT_KEY")?;
            validate_key(&key)?;
            let checker = Checker::configured().await?;
            let store = Store::open(&config.state)?;
            let port = config.port;
            let app = dispatch::app(config, store, key, allow_unpriced, checker)?;
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                .await
                .map_err(|_| "cannot bind router port")?;
            eprintln!(
                "RattleRoute listening on http://127.0.0.1:{port}/v1 (unpriced={allow_unpriced})"
            );
            axum::serve(listener, app)
                .await
                .map_err(|_| "router listener failed")
        }
        ("models", [id]) => {
            let account = config.account(id).ok_or("unknown account")?;
            if account.api.metered() && !allow_unpriced {
                return Err("use --allow-unpriced to query this account");
            }
            println!("{}", dispatch::catalog(account).await?);
            Ok(())
        }
        ("status", []) | ("explain", [_, ..]) => {
            let data = Snapshot::read(&config.state)?;
            let plan = Plan {
                manifest: &config,
                data: &data,
                at: now()?,
                allow_unpriced,
            };
            let output = if let [id, flags @ ..] = args {
                let route = config
                    .routes
                    .iter()
                    .find(|r| r.id == *id)
                    .ok_or("unknown route")?;
                plan.inspect(route, requirements(flags)?)
            } else {
                plan.status()
            };
            println!("{output}");
            Ok(())
        }
        _ => Err(HELP),
    }
}
