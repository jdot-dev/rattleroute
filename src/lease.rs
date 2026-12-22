//! A local operator can stop use of a credential without touching the ledger.
//! No key material or refresh tokens belong in the lease.
use crate::{ledger::read_private, policy, Decision};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const INVALID: &str = "credential lease missing, expired or invalid";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    revision: String,
    expires_at: u64,
}

pub(super) struct Lease {
    path: PathBuf,
    original: Vec<u8>,
    expires_at: u64,
    deadline: Instant,
    closed: AtomicBool,
}

fn epoch() -> Option<Duration> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok()
}

impl Lease {
    pub(super) fn open(path: &Path) -> Result<Self, &'static str> {
        let original = read_private(path, 512).map_err(|_| INVALID)?;
        let Grant {
            revision,
            expires_at,
        } = serde_json::from_slice(&original).map_err(|_| INVALID)?;
        if !(1..=64).contains(&revision.len())
            || !revision
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(INVALID);
        }
        let started = Instant::now();
        let now = epoch().ok_or(INVALID)?;
        if !policy::active(now.as_secs(), expires_at, true) {
            return Err(INVALID);
        }
        let deadline = started
            .checked_add(Duration::from_secs(expires_at) - now)
            .ok_or(INVALID)?;
        Ok(Self {
            path: path.into(),
            original,
            expires_at,
            deadline,
            closed: AtomicBool::new(false),
        })
    }

    pub(super) fn expires_at(&self) -> u64 {
        self.expires_at
    }

    pub(super) fn active(&self) -> bool {
        self.evidence().is_some()
    }

    pub(super) fn evidence(&self) -> Option<Decision> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let same = read_private(&self.path, 512).is_ok_and(|current| current == self.original);
        if let Some(now) = epoch().map(|t| t.as_secs()) {
            if Instant::now() < self.deadline
                && policy::active(now, self.expires_at, same)
                && !self.closed.load(Ordering::Acquire)
            {
                return Some(Decision::grant(now, self.expires_at, same, true));
            }
        }
        self.closed.store(true, Ordering::Release);
        None
    }
}
