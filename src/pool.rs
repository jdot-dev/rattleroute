//! Explicit, fixed partitions. One ledger and one in-flight request per lane.
//! The aggregate HTTP minute window is shared by all listeners in a pool.
use super::{
    lease::Lease, ledger::read_private, policy, router, validate_budget, Checker, Config, Decision,
    Gateway, Ledger,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    env,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{net::TcpListener, task::JoinSet};

const INVALID: &str = "invalid pool, check private files, lanes and aggregate budget";
const KEYS: &str = "pool requires distinct client keys and separate provider credentials";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lane {
    model: String,
    requests: u32,
    port: u16,
    ledger: PathBuf,
    lease: PathBuf,
    client_env: String,
    provider_env: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pool {
    limit: u32,
    lanes: Vec<Lane>,
}

impl Pool {
    pub(super) fn validate(&self) -> Result<(u32, Vec<Decision>), &'static str> {
        let variable = |s: &str| {
            s.starts_with("RR_")
                && !matches!(
                    s,
                    "RR_RATTLE"
                        | "RR_RATTLE_SHA256"
                        | "RR_MODEL"
                        | "RR_LEDGER"
                        | "RR_PORT"
                        | "RR_MAX_REQUESTS"
                        | "RR_LEASE"
                )
                && (4..=96).contains(&s.len())
                && s.bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        };
        if !(1..=256).contains(&self.limit) || !(1..=16).contains(&self.lanes.len()) {
            return Err(INVALID);
        }
        let mut ports = BTreeSet::new();
        let mut paths = BTreeSet::new();
        let mut clients = BTreeSet::new();
        let mut left = self.limit;
        let mut decisions = Vec::with_capacity(self.lanes.len());
        for lane in &self.lanes {
            validate_budget(&lane.model, lane.requests)?;
            let (ok, next) = policy::allocate(left, lane.requests);
            if !ok
                || lane.port == 0
                || !ports.insert(lane.port)
                || !lane.ledger.is_absolute()
                || !lane.lease.is_absolute()
                || !paths.insert(&lane.ledger)
                || !paths.insert(&lane.lease)
                || !variable(&lane.client_env)
                || !variable(&lane.provider_env)
                || !clients.insert(&lane.client_env)
            {
                return Err(INVALID);
            }
            decisions.push(Decision::allocation(left, lane.requests, (ok, next)));
            left = next;
        }
        if self.lanes.iter().any(|l| clients.contains(&l.provider_env)) {
            return Err(KEYS);
        }
        Ok((left, decisions))
    }

    pub(super) async fn status(
        &self,
        unassigned: u32,
        checker: Option<&Checker>,
    ) -> Result<serde_json::Value, &'static str> {
        // Keep all locks until the snapshot is complete. This command needs no secrets.
        let ledgers = self
            .lanes
            .iter()
            .map(|l| Ledger::open(&l.ledger, &l.model, l.requests))
            .collect::<Result<Vec<_>, _>>()?;
        let mut rows = Vec::new();
        let mut remaining = 0;
        let mut pending = 0;
        for (l, ledger) in self.lanes.iter().zip(&ledgers) {
            if let Some(c) = checker {
                ledger.audit(c).await?;
            }
            remaining += ledger.remaining();
            pending += u32::from(ledger.halted());
            let mut lane = ledger.status(&l.model, l.requests);
            lane["port"] = json!(l.port);
            lane["lease_valid"] = json!(Lease::open(&l.lease).is_ok());
            rows.push(lane);
        }
        let used = self.limit - remaining - unassigned;
        Ok(
            json!({"limit":self.limit, "unassigned":unassigned, "remaining":remaining,
            "debited":used, "settled":used-pending, "pending":pending, "lanes":rows, "rattle_verified":checker.is_some()}),
        )
    }

    pub(super) fn gateways(
        &self,
        checker: Option<Arc<Checker>>,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Vec<Gateway>, &'static str> {
        let mut gateways: Vec<Gateway> = Vec::new();
        for l in &self.lanes {
            let config = Config {
                model: l.model.clone(),
                requests: l.requests,
                port: l.port,
                client: get(&l.client_env).ok_or(KEYS)?,
                provider: get(&l.provider_env).ok_or(KEYS)?,
            };
            if gateways.iter().any(|other| {
                other.config.client == config.client
                    || other.config.provider == config.client
                    || other.config.client == config.provider
            }) {
                return Err(KEYS);
            }
            let mut gateway = Gateway::new(config, &l.ledger)?;
            gateway.checker = checker.clone();
            gateway.lease = Some(Lease::open(&l.lease)?);
            if let Some(first) = gateways.first() {
                gateway.attempts = first.attempts.clone();
            }
            gateways.push(gateway);
        }
        Ok(gateways)
    }
}

pub(super) async fn run(path: &Path, status: bool) -> Result<(), &'static str> {
    let bytes = read_private(path, 65_536).map_err(|_| INVALID)?;
    let pool: Pool = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let (left, decisions) = pool.validate()?;
    let checker = Checker::configured().await?.map(Arc::new);
    if let Some(c) = &checker {
        c.verify(&decisions)
            .await
            .map_err(|_| "Rattle pool validation failed")?;
    }
    if status {
        println!("{}", pool.status(left, checker.as_deref()).await?);
        return Ok(());
    }
    if env::var_os("RR_LEASE").is_some() {
        return Err("pool leases belong in the manifest, unset RR_LEASE");
    }
    let gateways = pool.gateways(checker, |name| env::var(name).ok())?;
    // Validate every key, ledger, lease and bind before accepting requests anywhere.
    let mut listeners = Vec::new();
    for mut gateway in gateways {
        if let Some(c) = &gateway.checker {
            gateway.ledger.get_mut().audit(c).await?;
        }
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, gateway.config.port))
            .await
            .map_err(|_| "cannot bind all loopback pool ports")?;
        listeners.push((socket, Arc::new(gateway)));
    }
    eprintln!(
        "RattleRoute serving {} independent loopback lanes",
        listeners.len()
    );
    let mut servers = JoinSet::new();
    for (listener, gateway) in listeners {
        servers.spawn(async move { axum::serve(listener, router(gateway)).await });
    }
    servers.join_next().await;
    Err("pool listener stopped")
}
