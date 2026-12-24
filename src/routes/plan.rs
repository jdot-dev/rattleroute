//! Inspection and dispatch use the same filters and ordering. No probing or
//! prompt classification is needed to choose a model.
use super::{
    chat::Needs,
    config::{Access, Account, Manifest, Route, Strategy, Target},
    state::Snapshot,
};
use serde_json::{json, Value};

pub(super) struct Candidate<'a> {
    pub account: &'a Account,
    pub target: &'a Target,
    pub blocked: Option<&'static str>,
}

pub(super) struct Plan<'a, 'state> {
    pub manifest: &'a Manifest,
    pub data: &'state Snapshot,
    pub at: u64,
    pub allow_unpriced: bool,
}

impl<'a> Plan<'a, '_> {
    pub fn candidates(&self, route: &'a Route, need: Needs) -> Vec<Candidate<'a>> {
        let mut rows: Vec<_> = route
            .targets
            .iter()
            .map(|t| {
                let a = self
                    .manifest
                    .account(&t.account)
                    .expect("validated account");
                let blocked = if route.access == Access::Unpriced && !self.allow_unpriced {
                    Some("unpriced_disabled")
                } else {
                    need.mismatch(t, a.api)
                        .or_else(|| self.data.usage(&a.id).blocked(a, self.at))
                };
                Candidate {
                    account: a,
                    target: t,
                    blocked,
                }
            })
            .collect();
        rows.sort_by_key(|c| {
            let u = self.data.usage(&c.account.id);
            let speed = match route.strategy {
                Strategy::Balanced => 0,
                Strategy::Latency => u.latency_ms,
            };
            (c.blocked.is_some(), c.target.priority, speed, u.last)
        });
        rows
    }

    pub fn inspect(&self, route: &Route, need: Needs) -> Value {
        let rows = self.candidates(route, need);
        let mut candidates = Vec::new();
        for c in &rows {
            let a = c.account;
            let u = self.data.usage(&a.id);
            let (daily, minute) = u.remaining(a, self.at);
            let mut candidate = json!({"account":a.id,"api":a.api,"provider":a.provider,"model":c.target.model,
                "priority":c.target.priority,"blocked":c.blocked,"daily_left":daily,"minute_left":minute,
                "cooldown_seconds":u.cooldown_until.saturating_sub(self.at),"pending":u.pending,
                "last_outcome":u.last_outcome,"latency_ms":u.latency_ms,"completed":u.completed,
                "usage_reports":u.usage_reports,"prompt_tokens":u.prompt_tokens,"completion_tokens":u.completion_tokens,
                "stream":c.target.stream,"tools":c.target.tools,"max_tokens":c.target.max_tokens,
                "max_input_bytes":c.target.max_input_bytes.unwrap_or(crate::BODY_LIMIT)});
            if let Some(model) = &c.target.expected_model {
                candidate["expected_model"] = json!(model);
            }
            candidates.push(candidate);
        }
        json!({"id":route.id,"access":route.access,"strategy":route.strategy,
            "max_attempts":route.max_attempts.unwrap_or(1),
            "selected":rows.first().filter(|c|c.blocked.is_none()).map(|c|json!({"account":c.account.id,"model":c.target.model})),
            "candidates":candidates})
    }

    pub fn status(&self) -> Value {
        let routes: Vec<_> = self
            .manifest
            .routes
            .iter()
            .map(|r| self.inspect(r, Needs::default()))
            .collect();
        json!({"sequence":self.data.sequence,"allow_unpriced":self.allow_unpriced,"routes":routes})
    }
}
