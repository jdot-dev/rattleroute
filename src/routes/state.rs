//! One durable account record across all model aliases. A pending attempt
//! survives cancellation, midnight, process death and changes to the manifest.
use super::config::Account;
use crate::{
    ledger::{check_file, private_dir, read_private},
    policy, Checker, Decision,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

const LIMIT: u64 = 4 * 1024 * 1024;
pub(super) const INVALID: &str =
    "route state unavailable or changed, check permissions, lock and pending attempts";

pub(super) fn now() -> Result<u64, &'static str> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| INVALID)?
        .as_secs())
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Usage {
    pub day: u64,
    pub used: u32,
    pub recent: Vec<u64>,
    pub last: u64,
    pub pending: Option<u64>,
    pub cooldown_until: u64,
    pub last_outcome: String,
    pub latency_ms: u64,
    pub completed: u64,
    pub usage_reports: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(skip)]
    live: Weak<()>,
}

impl Usage {
    pub fn remaining(&self, a: &Account, at: u64) -> (u32, u32) {
        let used = if self.day == at / 86400 { self.used } else { 0 };
        let recent = self
            .recent
            .iter()
            .filter(|t| at.saturating_sub(**t) < 60)
            .count();
        (
            a.daily.saturating_sub(used),
            a.rpm.saturating_sub(recent as u32),
        )
    }

    pub fn blocked(&self, a: &Account, at: u64) -> Option<&'static str> {
        let (daily, minute) = self.remaining(a, at);
        if self.pending.is_some() {
            Some(if self.live.upgrade().is_some() {
                "busy"
            } else {
                "review"
            })
        } else if a.key_env.is_some() && a.key.is_none() {
            Some("missing_key")
        } else if a.lease.is_some() && !a.grant.as_ref().is_some_and(|g| g.active()) {
            Some("lease_closed")
        } else if self.cooldown_until > at {
            Some("cooldown")
        } else if daily == 0 {
            Some("daily_limit")
        } else if minute == 0 {
            Some("minute_limit")
        } else {
            None
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub sequence: u64,
    pub updated: u64,
    pub accounts: BTreeMap<String, Usage>,
}

impl Snapshot {
    fn encode(&self) -> io::Result<Vec<u8>> {
        let body = serde_json::to_vec(self)?;
        let mut bytes = format!("RR1 {:x}\n", Sha256::digest(&body)).into_bytes();
        bytes.extend(body);
        if bytes.len() > LIMIT as usize {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    pub fn read(path: &Path) -> Result<Self, &'static str> {
        let bytes = read_private(path, LIMIT).map_err(|_| INVALID)?;
        let (_, body) = bytes.split_at_checked(69).ok_or(INVALID)?;
        let data: Self = serde_json::from_slice(body).map_err(|_| INVALID)?;
        if data.encode().map_err(|_| INVALID)? != bytes || data.updated > now()? {
            return Err(INVALID);
        }
        Ok(data)
    }

    pub fn usage(&self, id: &str) -> &Usage {
        static EMPTY: std::sync::LazyLock<Usage> = std::sync::LazyLock::new(Usage::default);
        self.accounts.get(id).unwrap_or(&EMPTY)
    }
}

pub(super) struct Store {
    path: PathBuf,
    lock: File,
    image: Vec<u8>,
    pub data: Snapshot,
    failed: bool,
}

// Keep the old lock until the replacement is locked, synced and visible.
fn write(path: &Path, bytes: &[u8], create: bool) -> io::Result<File> {
    let dir = private_dir(path)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.as_file().try_lock().map_err(io::Error::from)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    let lock = if create {
        temp.persist_noclobber(path)?
    } else {
        temp.persist(path)?
    };
    check_file(path, Some(&lock))?;
    File::open(dir)?.sync_all()?;
    Ok(lock)
}

pub(super) struct Permit {
    pub account: String,
    pub id: u64,
    _live: Arc<()>,
}

pub(super) enum Outcome {
    Done { ms: u64, tokens: Option<(u64, u64)> },
    Refused { reason: &'static str, delay: u64 },
    Reviewed,
}

impl Store {
    pub fn init(path: &Path) -> Result<(), &'static str> {
        let bytes = Snapshot::default().encode().map_err(|_| INVALID)?;
        write(path, &bytes, true)
            .map_err(|_| "cannot create private route state, existing files are never reset")?;
        Ok(())
    }

    pub fn open(path: &Path) -> Result<Self, &'static str> {
        check_file(path, None).map_err(|_| INVALID)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|_| INVALID)?;
        lock.try_lock().map_err(|_| INVALID)?;
        let data = Snapshot::read(path)?;
        check_file(path, Some(&lock)).map_err(|_| INVALID)?;
        let image = data.encode().map_err(|_| INVALID)?;
        Ok(Self {
            path: path.into(),
            lock,
            data,
            image,
            failed: false,
        })
    }

    pub fn current(&self) -> Result<&Snapshot, &'static str> {
        if self.failed {
            return Err(INVALID);
        }
        Ok(&self.data)
    }

    fn save(&mut self, at: u64) -> Result<(), &'static str> {
        if self.failed || at < self.data.updated {
            return Err(INVALID);
        }
        self.failed = true;
        check_file(&self.path, Some(&self.lock)).map_err(|_| INVALID)?;
        if read_private(&self.path, LIMIT).map_err(|_| INVALID)? != self.image {
            return Err(INVALID);
        }
        self.data.updated = at;
        self.image = self.data.encode().map_err(|_| INVALID)?;
        self.lock = write(&self.path, &self.image, false).map_err(|_| INVALID)?;
        self.failed = false;
        Ok(())
    }

    pub async fn reserve(
        &mut self,
        a: &Account,
        at: u64,
        checker: Option<&Checker>,
    ) -> Result<Permit, &'static str> {
        let u = self.data.usage(&a.id);
        if u.blocked(a, at).is_some() || self.failed || at < self.data.updated {
            return Err(INVALID);
        }
        let (daily, minute) = u.remaining(a, at);
        let allocation = policy::allocate(daily, 1);
        let window = policy::horizon(daily, minute);
        if !allocation.0 || window == 0 {
            return Err(INVALID);
        }
        if let Some(c) = checker {
            let mut checks = vec![
                Decision::allocation(daily, 1, allocation),
                Decision::window(daily, minute, window),
            ];
            if let Some(grant) = &a.grant {
                checks.push(grant.evidence().ok_or(INVALID)?);
            }
            c.verify(&checks)
                .await
                .map_err(|_| "Rattle vetoed the account allocation")?;
        }
        if a.grant.as_ref().is_some_and(|g| !g.active()) {
            return Err(INVALID);
        }
        let id = self.data.sequence.checked_add(1).ok_or(INVALID)?;
        self.data.sequence = id;
        let live = Arc::new(());
        let u = self.data.accounts.entry(a.id.clone()).or_default();
        u.day = at / 86400;
        u.used = a.daily - allocation.1;
        u.recent.retain(|t| at.saturating_sub(*t) < 60);
        u.recent.push(at);
        u.last = id;
        u.pending = Some(id);
        u.live = Arc::downgrade(&live);
        self.save(at)?;
        Ok(Permit {
            account: a.id.clone(),
            id,
            _live: live,
        })
    }

    pub fn finish(&mut self, account: &str, id: u64, outcome: Outcome) -> Result<(), &'static str> {
        let at = now()?;
        let u = self.data.accounts.get_mut(account).ok_or(INVALID)?;
        if u.pending != Some(id) || at < self.data.updated {
            return Err(INVALID);
        }
        u.last_outcome = match outcome {
            Outcome::Done { ms, tokens } => {
                u.latency_ms = if u.latency_ms == 0 {
                    ms.max(1)
                } else {
                    u.latency_ms.saturating_mul(3).saturating_add(ms.max(1)) / 4
                };
                u.completed = u.completed.saturating_add(1);
                if let Some((input, output)) = tokens {
                    u.usage_reports = u.usage_reports.saturating_add(1);
                    u.prompt_tokens = u.prompt_tokens.saturating_add(input);
                    u.completion_tokens = u.completion_tokens.saturating_add(output);
                }
                "completed"
            }
            Outcome::Refused { reason, delay } => {
                u.cooldown_until = at.saturating_add(delay);
                reason
            }
            Outcome::Reviewed => "reviewed",
        }
        .into();
        u.pending = None;
        self.save(at)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}
