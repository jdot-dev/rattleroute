//! Authenticated v1 planning and dispatch outcomes. An ordinal is only a
//! compare-and-set guard. It cannot waive pricing, storage or auth checks.
use crate::{policy, Decision, Failure, Gateway, RPM};
use axum::http::{HeaderMap, HeaderValue};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(super) const TICKET: &str = "x-hk-ticket";

pub(super) struct Ticket {
    epoch: String,
    ordinal: u32,
    pub(super) value: HeaderValue,
}

impl Ticket {
    pub(super) fn parse(headers: &HeaderMap) -> Result<Option<Self>, Failure> {
        let mut values = headers.get_all(TICKET).iter();
        let Some(value) = values.next() else {
            return Ok(None);
        };
        let (epoch, number) = value
            .to_str()
            .ok()
            .and_then(|s| s.split_once('-'))
            .ok_or(Failure::Invalid)?;
        let ordinal = number.parse::<u32>().map_err(|_| Failure::Invalid)?;
        if values.next().is_some()
            || epoch.len() != 32
            || !epoch
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            || !(1..=256).contains(&ordinal)
            || ordinal.to_string() != number
        {
            return Err(Failure::Invalid);
        }
        Ok(Some(Self {
            epoch: epoch.to_owned(),
            ordinal,
            value: value.clone(),
        }))
    }

    pub(super) fn current(&self, gateway: &Gateway, remaining: u32) -> Result<Decision, Failure> {
        let expected = gateway.config.requests - remaining + 1;
        let same = self.epoch == gateway.epoch;
        if !policy::current(expected, self.ordinal, same) {
            return Err(Failure::Stale);
        }
        Ok(Decision::ordinal(expected, self.ordinal, same, true))
    }
}

fn rate(attempts: &mut VecDeque<Instant>, now: Instant) -> (u32, u64) {
    let minute = Duration::from_secs(60);
    while attempts
        .front()
        .is_some_and(|start| now.duration_since(*start) >= minute)
    {
        attempts.pop_front();
    }
    let delay = attempts.front().map_or(0, |start| {
        (minute - now.duration_since(*start))
            .as_micros()
            .div_ceil(1000)
            .max(1) as u64
    });
    (RPM.saturating_sub(attempts.len()) as u32, delay)
}

impl Gateway {
    pub(super) async fn admit_request(&self) -> Result<(), Failure> {
        let mut requests = self.attempts.lock().await;
        let now = Instant::now();
        let (left, delay) = rate(&mut requests, now);
        if left == 0 {
            return Err(Failure::Rate(delay));
        }
        requests.push_back(now);
        Ok(())
    }

    pub(super) fn check_lease(&self) -> Result<(), Failure> {
        if self.lease.as_ref().is_some_and(|lease| !lease.active()) {
            Err(Failure::Lease)
        } else {
            Ok(())
        }
    }

    pub(super) async fn planning(&self, remaining: u32) -> Result<Value, Failure> {
        let (left, delay) = {
            let mut requests = self.attempts.lock().await;
            rate(&mut requests, Instant::now())
        };
        let window = policy::horizon(remaining, left);
        if let Some(checker) = &self.checker {
            checker
                .verify(&[Decision::window(remaining, left, window)])
                .await
                .map_err(|_| Failure::Checker)?;
        }
        self.check_lease()?;
        Ok(json!({
            "version": 1, "epoch": self.epoch, "next": self.config.requests - remaining + 1,
            "remaining": remaining, "concurrency": 1, "window": window,
            "rate_remaining": left, "rate_next_ms": delay, "rate_limit": RPM,
            "lease_expires_at": self.lease.as_ref().map(|s| s.expires_at()),
            "rattle": self.checker.is_some()
        }))
    }
}

impl Failure {
    pub(super) fn details(&self) -> (&'static str, &'static str, Option<u64>) {
        let (code, retry) = match self {
            Self::Denied => ("unauthorized", None),
            Self::Invalid => ("invalid", None),
            Self::TooLarge => ("too_large", None),
            Self::Rate(ms) => ("rate", Some(*ms)),
            Self::Busy => ("busy", Some(500)),
            Self::Exhausted => ("exhausted", None),
            Self::Catalog => ("catalog", None),
            Self::Price => ("price", None),
            Self::Stale => ("stale", None),
            Self::Lease => ("lease", None),
            Self::Checker => ("checker", None),
            Self::Halted => ("review", None),
            // Even a failed sync might have put a byte on disk.
            Self::Journal => return ("journal", "unknown", None),
            Self::Unverified => return ("unverified", "pending", None),
        };
        (code, "refused", retry)
    }
}
