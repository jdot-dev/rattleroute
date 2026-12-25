//! Only the private operator manifest names upstream URLs, credentials and models.
use crate::{lease::Lease, ledger::read_private, validate_model, BODY_LIMIT};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Api {
    Local,
    Checked,
    Openai,
    Anthropic,
    Relay,
}

impl Api {
    pub fn metered(self) -> bool {
        matches!(self, Self::Openai | Self::Anthropic | Self::Relay)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Access {
    Local,
    Checked,
    Unpriced,
}

#[derive(Default, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Strategy {
    #[default]
    Balanced,
    Latency,
    Priority,
    #[serde(rename = "round-robin")]
    RoundRobin,
}

impl Strategy {
    pub(super) const ALL: &'static [Self] = &[
        Self::Priority,
        Self::Balanced,
        Self::Latency,
        Self::RoundRobin,
    ];
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    id: String,
    provider: Option<String>,
    api: Option<Api>,
    base_url: Option<String>,
    key_env: Option<String>,
    lease: Option<PathBuf>,
    daily: u32,
    rpm: u32,
}

#[derive(Deserialize)]
#[serde(try_from = "Registration")]
pub(super) struct Account {
    pub id: String,
    pub provider: Option<String>,
    pub api: Api,
    pub base_url: String,
    pub key_env: Option<String>,
    pub lease: Option<PathBuf>,
    pub daily: u32,
    pub rpm: u32,
    pub key: Option<String>,
    pub grant: Option<Lease>,
}

impl TryFrom<Registration> for Account {
    type Error = &'static str;

    fn try_from(r: Registration) -> Result<Self, Self::Error> {
        let (api, base_url) = match (r.provider.as_deref(), r.api, r.base_url) {
            (Some(id), None, None) => {
                let preset = super::providers::PRESETS
                    .iter()
                    .find(|p| p.id == id)
                    .ok_or("unknown provider")?;
                (preset.api, preset.base_url.to_owned())
            }
            (None, Some(api), Some(url)) => (api, url),
            _ => return Err("choose a provider or supply api and base_url together"),
        };
        Ok(Self {
            id: r.id,
            provider: r.provider,
            api,
            base_url,
            key_env: r.key_env,
            lease: r.lease,
            daily: r.daily,
            rpm: r.rpm,
            key: None,
            grant: None,
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub account: String,
    pub model: String,
    /// Exact ID reported in replies. Relays may strip a provider prefix.
    #[serde(default, deserialize_with = "crate::wire::present")]
    pub expected_model: Option<String>,
    pub max_tokens: u32,
    pub max_input_bytes: Option<usize>,
    #[serde(default)]
    pub priority: u16,
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub stream: bool,
    /// Some chat endpoints require max_completion_tokens.
    #[serde(default)]
    pub completion_tokens: bool,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    pub id: String,
    pub access: Access,
    #[serde(default)]
    pub strategy: Strategy,
    pub max_attempts: Option<usize>,
    pub targets: Vec<Target>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub port: u16,
    pub state: PathBuf,
    pub accounts: Vec<Account>,
    pub routes: Vec<Route>,
    #[serde(skip)]
    pub revision: String,
}

pub(crate) fn valid_id(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub(super) fn valid_model(model: &str) -> bool {
    (1..=192).contains(&model.len())
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:@+".contains(&b))
}

impl Account {
    fn valid_url(&self, port: u16) -> bool {
        let Ok(url) = Url::parse(&self.base_url) else {
            return false;
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || self.base_url.ends_with('/')
            || url.as_str().trim_end_matches('/') != self.base_url
            || url.port() == Some(0)
            || !url
                .path()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-._".contains(&b))
        {
            return false;
        }
        match self.api {
            Api::Local | Api::Relay | Api::Checked => {
                url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.port_or_known_default() != Some(port)
                    && (self.api != Api::Checked || url.path() == "/v1")
            }
            Api::Openai | Api::Anthropic => url.scheme() == "https" && url.host_str().is_some(),
        }
    }
}

impl Manifest {
    pub fn read(path: &Path) -> Result<Self, &'static str> {
        let bytes = read_private(path, 2 * 1024 * 1024)
            .map_err(|_| "expected an absolute 0600 route manifest in a 0700 directory")?;
        Self::from_bytes(&bytes)
    }

    // Digest the exact input bytes, not live credentials loaded after parsing.
    pub(super) fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.is_empty() || bytes.len() > 2 * 1024 * 1024 {
            return Err("route manifest size invalid");
        }
        let mut config: Self =
            serde_json::from_slice(bytes).map_err(|_| "invalid route manifest JSON or field")?;
        config.validate()?;
        config.revision = format!("{:x}", Sha256::digest(bytes));
        Ok(config)
    }

    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.port == 0
            || !self.state.is_absolute()
            || !(1..=128).contains(&self.accounts.len())
            || !(1..=2048).contains(&self.routes.len())
            || self.routes.iter().map(|r| r.targets.len()).sum::<usize>() > 4096
        {
            return Err("check port, absolute state path, account, route and target counts");
        }
        let mut ids = BTreeSet::new();
        let mut vars = BTreeSet::new();
        for a in &self.accounts {
            if !valid_id(&a.id)
                || !ids.insert(&a.id)
                || !a.valid_url(self.port)
                || !(1..=1_000_000).contains(&a.daily)
                || !(1..=600).contains(&a.rpm)
                || a.lease
                    .as_ref()
                    .is_some_and(|p| !p.is_absolute() || *p == self.state)
            {
                return Err("invalid account ID, endpoint, limits or lease");
            }
            match &a.key_env {
                None if a.api == Api::Local => (),
                Some(k)
                    if k.starts_with("RR_KEY_")
                        && (8..=96).contains(&k.len())
                        && k.bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                        && vars.insert(k) => {}
                _ => return Err("use a distinct RR_KEY_* reference for each credential"),
            }
        }
        ids.clear();
        for route in &self.routes {
            if !ids.insert(&route.id) {
                return Err("invalid route ID, target count or attempt limit");
            }
            self.validate_route(route)?;
        }
        Ok(())
    }

    // Reuse the exact target/access/capability validation for draft routes.
    pub(super) fn validate_route(&self, r: &Route) -> Result<(), &'static str> {
        if !valid_id(&r.id)
            || !(1..=128).contains(&r.targets.len())
            || !(1..=4.min(r.targets.len())).contains(&r.max_attempts.unwrap_or(1))
        {
            return Err("invalid route ID, target count or attempt limit");
        }
        let mut seen = BTreeSet::new();
        for t in &r.targets {
            let a = self.account(&t.account).ok_or("unknown target account")?;
            if !seen.insert((&t.account, &t.model))
                || !valid_model(&t.model)
                || t.expected_model
                    .as_deref()
                    .is_some_and(|id| a.api == Api::Checked || !valid_model(id))
                || !(1..=65536).contains(&t.max_tokens)
                || t.max_input_bytes
                    .is_some_and(|n| !(1..=BODY_LIMIT).contains(&n))
                || (a.api == Api::Checked
                    && (validate_model(&t.model).is_err() || t.max_tokens > 4096))
                || (matches!(a.api, Api::Checked | Api::Anthropic)
                    && (t.stream || t.tools || t.completion_tokens))
            {
                return Err("invalid target model, capabilities or bounds");
            }
            if (r.access == Access::Local && a.api != Api::Local)
                || (r.access != Access::Unpriced && a.api.metered())
            {
                return Err("route access does not allow this target");
            }
        }
        Ok(())
    }

    // An absent key disables just that account. Never send an empty credential.
    pub fn load_keys(
        &mut self,
        client: Option<&str>,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<(), &'static str> {
        let mut keys = BTreeSet::new();
        for a in &mut self.accounts {
            a.grant = a.lease.as_deref().and_then(|p| Lease::open(p).ok());
            a.key = a.key_env.as_deref().and_then(&get);
            if let Some(key) = &a.key {
                if !(8..=2048).contains(&key.len())
                    || !key.bytes().all(|b| b.is_ascii_graphic())
                    || Some(key.as_str()) == client
                    || !keys.insert(key)
                {
                    return Err("invalid or shared account credential");
                }
            }
        }
        Ok(())
    }
}
