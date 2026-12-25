//! Inspection and dispatch use the same filters and ordering. No probing or
//! prompt classification is needed to choose a model.
use super::{
    chat::Needs,
    config::{Access, Account, Manifest, Route, Strategy, Target},
    state::{state_id, Snapshot},
};
use serde::Deserialize;
use serde_json::{json, Value};

// This is a request shape only. It cannot contain prompts, credentials,
// provider overrides or an alternative access policy.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Explain {
    pub model: String,
    #[serde(default = "super::chat::default_tokens")]
    max_tokens: u32,
    input_bytes: Option<usize>,
    #[serde(default)]
    stream: bool,
    #[serde(default)]
    tools: bool,
    temperature: Option<f64>,
}

impl Explain {
    pub fn needs(&self) -> Option<Needs> {
        if !super::config::valid_id(&self.model)
            || !(1..=65536).contains(&self.max_tokens)
            || self
                .input_bytes
                .is_some_and(|n| !(1..=crate::BODY_LIMIT).contains(&n))
            || self.temperature.is_some_and(|t| !(0.0..=2.0).contains(&t))
        {
            return None;
        }
        Some(Needs {
            tokens: self.max_tokens,
            bytes: self.input_bytes.unwrap_or(0),
            stream: self.stream,
            tools: self.tools,
            high_temperature: self.temperature.is_some_and(|t| t > 1.0),
        })
    }

    fn requirements(&self) -> Value {
        json!({"max_tokens":self.max_tokens,"input_bytes":self.input_bytes,
            "stream":self.stream,"tools":self.tools,"temperature":self.temperature})
    }
}

pub(super) struct Candidate<'a> {
    pub account: &'a Account,
    pub target: &'a Target,
    pub blocked: Option<&'static str>,
    index: usize,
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
            .enumerate()
            .map(|(index, t)| {
                let a = self
                    .manifest
                    .account(&t.account)
                    .expect("validated account");
                let blocked = if route.access == Access::Unpriced && !self.allow_unpriced {
                    Some("unpriced_disabled")
                } else {
                    need.mismatch(t, a.api)
                        .or_else(|| self.data.blocked(a, self.at))
                };
                Candidate {
                    account: a,
                    target: t,
                    blocked,
                    index,
                }
            })
            .collect();
        let len = route.targets.len();
        let mut starts = std::collections::BTreeMap::new();
        if route.strategy == Strategy::RoundRobin {
            if let Some(tiers) = self.data.rotation(&route.id) {
                for (i, t) in route.targets.iter().enumerate() {
                    if tiers.get(&t.priority).is_some_and(|cursor| {
                        t.account == cursor.account && t.model == cursor.model
                    }) {
                        starts.insert(t.priority, (i + 1) % len);
                    }
                }
            }
        }
        rows.sort_by_key(|c| {
            let u = self.data.usage(&c.account.id);
            let (speed, last) = match route.strategy {
                Strategy::Priority => (0, 0),
                Strategy::Balanced => (0, u.last),
                Strategy::Latency => (u.latency_ms, u.last),
                Strategy::RoundRobin => {
                    // A removed, renamed or moved member starts its former tier
                    // at the first remaining target, without changing any debit.
                    let start = starts.get(&c.target.priority).copied().unwrap_or(0);
                    (((c.index + len - start) % len) as u64, 0)
                }
            };
            // Stable sorting preserves manifest order for equal-priority
            // targets in priority mode, independent of past dispatches.
            (c.blocked.is_some(), c.target.priority, speed, last)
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
                "pending_state":self.data.pending_state(&a.id),
                "last_outcome":u.last_outcome,"latency_ms":u.latency_ms,"completed":u.completed,
                "usage_reports":u.usage_reports,"prompt_tokens":u.prompt_tokens,"completion_tokens":u.completion_tokens,
                "stream":c.target.stream,"tools":c.target.tools,"max_tokens":c.target.max_tokens,
                "max_input_bytes":c.target.max_input_bytes.unwrap_or(crate::BODY_LIMIT)});
            if let Some(model) = &c.target.expected_model {
                candidate["expected_model"] = json!(model);
            }
            candidates.push(candidate);
        }
        let mut view = json!({"id":route.id,"access":route.access,"strategy":route.strategy,
            "source":self.data.source(),"observed_at":self.at,"state_updated_at":self.data.updated,
            "max_attempts":route.max_attempts.unwrap_or(1),
            "selected":rows.first().filter(|c|c.blocked.is_none()).map(|c|json!({"account":c.account.id,"model":c.target.model})),
            "candidates":candidates});
        if route.strategy == Strategy::RoundRobin {
            view["round_robin"] = self
                .data
                .rotation(&route.id)
                .map_or_else(|| json!({}), |tiers| json!(tiers));
        }
        view
    }

    pub fn explain(&self, route: &Route, request: &Explain, needs: Needs) -> Value {
        let mut view = self.inspect(route, needs);
        view["requirements"] = request.requirements();
        view["sequence"] = json!(self.data.sequence);
        view["allow_unpriced"] = json!(self.allow_unpriced);
        view["state_id"] = json!(state_id(&self.manifest.state));
        view["reservation"] = json!(false);
        view
    }

    pub fn model(&self, route: &Route) -> Option<Value> {
        self.candidates(route, Needs::default())
            .iter()
            .any(|c| c.blocked.is_none())
            .then(|| {
                json!({"id":route.id,"object":"model","created":0,
                "owned_by":"rattleroute","access":route.access})
            })
    }

    // Client-key-safe flat combo projection. Deliberately exclude account IDs,
    // endpoints, credentials, quotas and internal priority labels. Do not
    // advertise image/reasoning/cache support that this gateway cannot prove.
    pub fn public_combos(&self) -> Value {
        let data: Vec<_> = self
            .manifest
            .routes
            .iter()
            .map(|r| {
                let mut targets: Vec<_> = r.targets.iter().collect();
                // Report the configured priority ordering, not a prediction
                // about health, cooldown or which account will be selected.
                targets.sort_by_key(|t| t.priority);
                let models: Vec<_> = targets
                    .into_iter()
                    .map(|t| {
                        let a = self
                            .manifest
                            .account(&t.account)
                            .expect("validated account");
                        let mut model = json!({"kind":"model","model":t.model,
                    "accountPinned":true,"supportsVision":false});
                        if let Some(provider) = &a.provider {
                            model["providerId"] = json!(provider);
                        }
                        model
                    })
                    .collect();
                json!({"name":r.id,"strategy":r.strategy,"models":models,
                "capabilities":{"multimodal":false,"reasoning":false,"caching":false},
                "rr":{"available":self.model(r).is_some(),"access":r.access,
                    "max_attempts":r.max_attempts.unwrap_or(1),
                    "stream":r.targets.iter().all(|t| t.stream),
                    "tools":r.targets.iter().all(|t| t.tools)}})
            })
            .collect();
        json!({"object":"list","data":data,"source":self.data.source(),
            "observed_at":self.at,"state_updated_at":self.data.updated})
    }

    pub fn status(&self) -> Value {
        let routes: Vec<_> = self
            .manifest
            .routes
            .iter()
            .map(|r| self.inspect(r, Needs::default()))
            .collect();
        json!({"sequence":self.data.sequence,"allow_unpriced":self.allow_unpriced,"routes":routes,
            "source":self.data.source(),"observed_at":self.at,"state_updated_at":self.data.updated,
            "state_id":state_id(&self.manifest.state)})
    }
}
