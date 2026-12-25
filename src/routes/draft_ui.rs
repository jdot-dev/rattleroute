//! Terminal editor for the listener's metadata-only route config preview.
//! It never stages, writes, reloads, spends a debit, or sends a chat prompt.
use super::{
    config::{valid_id, valid_model, Manifest},
    state::state_id,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env,
    io::{BufRead, Write},
    path::Path,
    time::Duration,
};

const BAD: &str = "invalid route draft / unsupported response";
const UNAVAILABLE: &str = "route draft preview unavailable; verify the trusted listener";
const STALE: &str = "stale_revision: reopen the live route configuration and recreate the draft";
const IO: &str = "terminal draft input/output failed";
const MAX_DRAFT: u64 = 65536;
const GET: &str = "/v1/routes/config";
const PATCH: &str = "/v1/routes/config/preview";

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    account: String,
    model: String,
    priority: u16,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: String,
    strategy: String,
    targets: Vec<Target>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    revision: String,
    route: Edit,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Route {
    id: String,
    access: String,
    strategy: String,
    max_attempts: usize,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Catalog {
    state_id: String,
    revision: String,
    strategies: Vec<String>,
    routes: Vec<Route>,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct Selected {
    account: String,
    model: String,
}

#[derive(Deserialize, Serialize)]
struct Candidate {
    account: String,
    model: String,
    priority: u16,
    blocked: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Selection {
    id: String,
    source: String,
    selected: Option<Selected>,
    candidates: Vec<Candidate>,
}

#[derive(Deserialize, Serialize)]
struct Preview {
    revision: String,
    valid: bool,
    applied: bool,
    changed: bool,
    before: Route,
    after: Route,
    selection: Selection,
}

struct Listener {
    base: String,
    key: String,
    http: reqwest::Client,
    catalog: Catalog,
}

// Validation here checks transport shape and identity only. Actual route-policy
// validation and selection are computed by the listener, never by the editor.
fn revision(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn pairs(targets: &[Target]) -> BTreeSet<(&str, &str)> {
    targets
        .iter()
        .map(|t| (t.account.as_str(), t.model.as_str()))
        .collect()
}
fn target_shape(targets: &[Target]) -> bool {
    (1..=128).contains(&targets.len())
        && targets
            .iter()
            .all(|t| valid_id(&t.account) && valid_model(&t.model))
        && pairs(targets).len() == targets.len()
}
impl Draft {
    fn read(path: &Path) -> Result<Self, &'static str> {
        let bytes = crate::ledger::read_private(path, MAX_DRAFT)
            .map_err(|_| "use a private absolute 0600 draft file in a canonical 0700 directory")?;
        let draft: Self = serde_json::from_slice(&bytes).map_err(|_| BAD)?;
        if !revision(&draft.revision)
            || !valid_id(&draft.route.id)
            || !valid_id(&draft.route.strategy)
            || !target_shape(&draft.route.targets)
        {
            return Err(BAD);
        }
        Ok(draft)
    }
}
impl Route {
    fn shape(&self) -> bool {
        valid_id(&self.id)
            && matches!(self.access.as_str(), "local" | "unpriced" | "checked")
            && valid_id(&self.strategy)
            && (1..=4).contains(&self.max_attempts)
            && target_shape(&self.targets)
    }
}
impl Catalog {
    fn valid(&self, expected_state: &str) -> bool {
        self.state_id == expected_state
            && revision(&self.revision)
            && (1..=32).contains(&self.strategies.len())
            && self.strategies.iter().all(|s| valid_id(s))
            && self.strategies.iter().collect::<BTreeSet<_>>().len() == self.strategies.len()
            && (1..=2048).contains(&self.routes.len())
            && self
                .routes
                .iter()
                .all(|r| r.shape() && self.strategies.contains(&r.strategy))
            && self
                .routes
                .iter()
                .map(|r| &r.id)
                .collect::<BTreeSet<_>>()
                .len()
                == self.routes.len()
    }
    fn route(&self, id: &str) -> Result<&Route, &'static str> {
        self.routes
            .iter()
            .find(|r| r.id == id)
            .ok_or("unknown configured route")
    }
    fn draft(&self, id: &str) -> Result<Draft, &'static str> {
        let route = self.route(id)?;
        Ok(Draft {
            revision: self.revision.clone(),
            route: Edit {
                id: route.id.clone(),
                strategy: route.strategy.clone(),
                targets: route.targets.clone(),
            },
        })
    }
}

impl Listener {
    async fn connect(path: &Path) -> Result<Self, &'static str> {
        let config = Manifest::read(path)?;
        // No upstream credentials are loaded in the live editor.
        let key = env::var("RR_CLIENT_KEY").map_err(|_| "RR_CLIENT_KEY")?;
        crate::validate_key(&key)?;
        let base = format!("http://127.0.0.1:{}", config.port);
        let http = crate::client(false)?;
        let raw = http
            .get(format!("{base}{GET}"))
            .bearer_auth(&key)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        let catalog: Catalog = decode(raw).await?;
        if !catalog.valid(&state_id(&config.state)) {
            return Err(UNAVAILABLE);
        }
        Ok(Self {
            base,
            key,
            http,
            catalog,
        })
    }
    async fn preview(&self, draft: &Draft) -> Result<Preview, &'static str> {
        if draft.revision != self.catalog.revision {
            return Err(STALE);
        }
        let old = self.catalog.route(&draft.route.id)?;
        if !self.catalog.strategies.contains(&draft.route.strategy)
            || !target_shape(&draft.route.targets)
            || pairs(&old.targets) != pairs(&draft.route.targets)
        {
            return Err("draft must use an advertised strategy and exactly the existing account/model targets");
        }
        let raw = self
            .http
            .patch(format!("{}{PATCH}", self.base))
            .bearer_auth(&self.key)
            .json(draft)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        let preview: Preview = decode(raw).await?;
        // Reject substituted routes, claimed application, unexpected fields of
        // the draft projection, or selection rows outside the requested pairs.
        if !preview.valid
            || preview.applied
            || preview.revision != draft.revision
            || preview.before != *old
            || preview.after.id != old.id
            || preview.after.access != old.access
            || preview.after.max_attempts != old.max_attempts
            || preview.after.strategy != draft.route.strategy
            || preview.after.targets != draft.route.targets
            || preview.changed != (preview.before != preview.after)
            || !preview.selection.matches(&preview.after)
        {
            return Err(BAD);
        }
        Ok(preview)
    }
}
async fn decode<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, &'static str> {
    match response.status().as_u16() {
        200 => (),
        400 => return Err("listener rejected invalid route draft"),
        401 | 403 => return Err("route configuration authorization refused"),
        404 => return Err("route config endpoint or alias unavailable"),
        409 => return Err(STALE),
        429 => return Err("router busy; draft not previewed"),
        _ => return Err(UNAVAILABLE),
    }
    let bytes = crate::read_limited(response, crate::CATALOG_LIMIT)
        .await
        .ok_or(UNAVAILABLE)?;
    serde_json::from_slice(&bytes).map_err(|_| BAD)
}
impl Selection {
    fn matches(&self, route: &Route) -> bool {
        self.id == route.id
            && self.source == "live"
            && self.candidates.len() == route.targets.len()
            && self
                .candidates
                .iter()
                .map(|c| (&c.account, &c.model))
                .collect::<BTreeSet<_>>()
                .len()
                == route.targets.len()
            && self.candidates.iter().all(|c| {
                route.targets.iter().any(|t| {
                    t.account == c.account && t.model == c.model && t.priority == c.priority
                }) && c.blocked.as_ref().is_none_or(|reason| valid_id(reason))
            })
            && match (
                self.selected.as_ref(),
                self.candidates.iter().find(|c| c.blocked.is_none()),
            ) {
                (None, None) => true,
                (Some(s), Some(c)) => c.account == s.account && c.model == s.model,
                _ => false,
            }
    }
}
fn rows(targets: &[Target]) -> String {
    targets
        .iter()
        .enumerate()
        .map(|(i, t)| {
            format!(
                "  {}. {} -> {} | priority {}",
                i + 1,
                t.account,
                t.model,
                t.priority
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
impl Preview {
    fn text(&self) -> String {
        let selection = self
            .selection
            .selected
            .as_ref()
            .map(|s| format!("{} -> {}", s.account, s.model))
            .unwrap_or_else(|| "NONE".into());
        let states = self
            .selection
            .candidates
            .iter()
            .map(|c| {
                format!(
                    "  {} -> {} | {}",
                    c.account,
                    c.model,
                    c.blocked.as_deref().unwrap_or("eligible")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("Route draft preview | VALID | applied=false | changed={}\nLive revision: {}\nRoute: {} | access={} | max_attempts={}\nBEFORE ({})\n{}\nAFTER ({})\n{}\nDefault-request preview selected: {selection}\n{states}\nDefault output requirement; no streaming/tools, input size unspecified.\nNo file, listener, or ledger was changed. No inference or upstream probe. Eligibility is not a guarantee.\n",
            self.changed,self.revision,self.before.id,self.before.access,self.before.max_attempts,self.before.strategy,rows(&self.before.targets),self.after.strategy,rows(&self.after.targets))
    }
}
fn display(out: &mut impl Write, s: &str) -> Result<(), &'static str> {
    out.write_all(s.as_bytes())
        .and_then(|_| out.flush())
        .map_err(|_| IO)
}
pub(super) async fn run(path: &Path, patch: &Path, json: bool) -> Result<(), &'static str> {
    // Validate exact file schema before sending anything from it. The listener
    // validates again using its own loaded manifest with revision CAS.
    let draft = Draft::read(patch)?;
    let listener = Listener::connect(path).await?;
    let preview = listener.preview(&draft).await?;
    let text = if json {
        format!("{}\n", serde_json::to_string(&preview).map_err(|_| BAD)?)
    } else {
        preview.text()
    };
    display(&mut std::io::stdout().lock(), &text)
}

const EDIT_HELP:&str="Draft commands (Enter): s STRATEGY | p INDEX PRIORITY | m FROM TO | v preview | j show patch JSON | q discard/return\nIndexes start at 1; priority is 0..65535. No apply command.\n";
fn edit(draft: &mut Draft, catalog: &Catalog, command: &str) -> Result<(), &'static str> {
    let words: Vec<_> = command.split_whitespace().collect();
    let len = draft.route.targets.len();
    let index = |s: &str| {
        s.parse::<usize>()
            .ok()
            .filter(|n| (1..=len).contains(n))
            .map(|n| n - 1)
            .ok_or("target index out of range")
    };
    match words.as_slice() {
        ["s", strategy] if catalog.strategies.iter().any(|s| s == strategy) => {
            draft.route.strategy = (*strategy).into()
        }
        ["p", i, priority] => {
            let i = index(i)?;
            draft.route.targets[i].priority =
                priority.parse().map_err(|_| "priority must be 0..65535")?;
        }
        ["m", from, to] => {
            let (from, to) = (index(from)?, index(to)?);
            let target = draft.route.targets.remove(from);
            draft.route.targets.insert(to, target);
        }
        _ => return Err("unknown draft command or strategy"),
    }
    Ok(())
}
pub(super) async fn interactive(
    path: &Path,
    id: &str,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<(), &'static str> {
    let listener = Listener::connect(path).await?;
    let mut draft = listener.catalog.draft(id)?;
    display(
        out,
        &format!(
            "\nLive route draft | {}\nRevision: {}\nStrategies: {}\n{EDIT_HELP}",
            draft.route.id,
            draft.revision,
            listener.catalog.strategies.join(", ")
        ),
    )?;
    loop {
        display(
            out,
            &format!(
                "\nDRAFT ({})\n{}\ndraft> ",
                draft.route.strategy,
                rows(&draft.route.targets)
            ),
        )?;
        let mut line = String::new();
        if input.read_line(&mut line).map_err(|_| IO)? == 0 {
            return Ok(());
        }
        match line.trim(){
            "q"|"quit"=>return Ok(()),
            "?"=>display(out,EDIT_HELP)?,
            "j"=>display(out,&format!("Patch JSON (copy to a private file for separate staging):\n{}\n",serde_json::to_string(&draft).map_err(|_|BAD)?))?,
            "v"=>match listener.preview(&draft).await {
                Ok(preview)=>display(out,&preview.text())?,
                Err(error)=>display(out,&format!("PREVIEW REFUSED: {error}\nNo result assumed; quit and reopen if the revision changed.\n"))?,
            },
            command=>if let Err(error)=edit(&mut draft,&listener.catalog,command) {display(out,&format!("Draft unchanged: {error}\n"))?;},
        }
    }
}
