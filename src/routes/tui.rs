//! Read-only operator terminal. Both views use the same status projection as
//! routes status. No upstream model probes, prompt dispatch, or state writes.
use super::{config::Manifest, live_status, now, Plan, Snapshot};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env,
    io::{self, BufRead, IsTerminal, Write},
    path::Path,
};

const TABS: [&str; 6] = [
    "Overview",
    "Routes",
    "Accounts",
    "Models",
    "Health / Review",
    "Usage",
];
const OUTPUT: &str = "cannot write terminal dashboard";
const INPUT: &str = "cannot read terminal command";
const STATUS: &str = "unsupported or invalid route status response";
const HELP: &str =
    "Keys (then Enter): 1-6 view | n/p page | /text filter, / clear | r refresh | d ALIAS draft (live) | ? help | q quit";

#[derive(Deserialize)]
struct Status {
    source: String,
    observed_at: u64,
    state_updated_at: u64,
    sequence: u64,
    allow_unpriced: bool,
    routes: Vec<Route>,
}

#[derive(Deserialize)]
struct Route {
    id: String,
    access: String,
    strategy: String,
    max_attempts: usize,
    selected: Option<Selection>,
    candidates: Vec<Candidate>,
}

#[derive(Deserialize)]
struct Selection {
    account: String,
    model: String,
}

#[derive(Deserialize)]
struct Candidate {
    account: String,
    api: String,
    provider: Option<String>,
    model: String,
    expected_model: Option<String>,
    priority: u16,
    blocked: Option<String>,
    daily_left: u32,
    minute_left: u32,
    cooldown_seconds: u64,
    pending: Option<u64>,
    pending_state: Option<String>,
    last_outcome: String,
    latency_ms: u64,
    completed: u64,
    usage_reports: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    stream: bool,
    tools: bool,
    max_tokens: u32,
    max_input_bytes: usize,
}

// Live status is trusted only from the configured authenticated listener.
// Even so, never allow its strings (or the search input) to execute terminal
// escape sequences, create extra lines, or hide a following line.
fn safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}

fn value(s: Option<&str>) -> String {
    s.map(safe).unwrap_or_else(|| "-".into())
}

fn sum(rows: &BTreeMap<&str, &Candidate>, f: impl Fn(&Candidate) -> u64) -> u64 {
    rows.values().map(|c| f(c)).fold(0, u64::saturating_add)
}

async fn snapshot(path: &Path, live: bool, allow_unpriced: bool) -> Result<Status, &'static str> {
    let mut config = Manifest::read(path)?;
    let key = env::var("RR_CLIENT_KEY").ok();
    let raw = if live {
        live_status(&config, key.as_deref().ok_or("RR_CLIENT_KEY")?).await?
    } else {
        config.load_keys(key.as_deref(), |var| env::var(var).ok())?;
        let state = Snapshot::read(&config.state)?;
        Plan {
            manifest: &config,
            data: &state,
            at: now()?,
            allow_unpriced,
        }
        .status()
    };
    let status: Status = serde_json::from_value(raw).map_err(|_| STATUS)?;
    if status.source != if live { "live" } else { "disk" } {
        return Err(STATUS);
    }
    Ok(status)
}

impl Status {
    fn accounts(&self) -> BTreeMap<&str, &Candidate> {
        // Accounts share durable counters across every alias and model.
        // Do not sum target rows or count the same pending attempt repeatedly.
        self.routes
            .iter()
            .flat_map(|r| &r.candidates)
            .map(|c| (c.account.as_str(), c))
            .collect()
    }

    fn header(&self) -> String {
        let source = if self.source == "live" {
            "LIVE listener (running configuration / process-local pending activity)"
        } else {
            "DISK snapshot (local credentials/policy; live pending activity unknown)"
        };
        format!("{source}\nObserved: {} UTC epoch | State updated: {} | Ledger sequence: {}\nUnpriced dispatch: {} | Read-only; no upstream probes or inference.",
            self.observed_at, if self.state_updated_at == 0 { "not yet updated".into() } else { format!("{} UTC epoch", self.state_updated_at) },
            self.sequence, if self.allow_unpriced { "ENABLED (may incur charges)" } else { "disabled" })
    }

    fn rows(&self, tab: usize) -> Vec<String> {
        let accounts = self.accounts();
        match tab {
            0 => {
                let aliases = self.routes.iter().filter(|r| r.selected.is_some()).count();
                let pending = accounts.values().filter(|c| c.pending.is_some()).count();
                let cooldown = accounts.values().filter(|c| c.cooldown_seconds > 0).count();
                vec![
                    format!("Aliases eligible now: {aliases}/{}", self.routes.len()),
                    format!("Configured targets: {}; eligible: {}", self.routes.iter().map(|r| r.candidates.len()).sum::<usize>(),
                        self.routes.iter().flat_map(|r| &r.candidates).filter(|c| c.blocked.is_none()).count()),
                    format!("Referenced accounts: {} (deduplicated); pending: {pending}; cooldown: {cooldown}", accounts.len()),
                    format!("Local allowance remaining (sum): {} daily / {} minute",
                        sum(&accounts, |c| c.daily_left.into()), sum(&accounts, |c| c.minute_left.into())),
                    "Eligibility is a routing preview, not a guarantee of model health.".into(),
                    "Budget counters are local ledger allowance, not provider credits or dollars.".into(),
                ]
            }
            1 => self.routes.iter().map(|r| {
                let selection = r.selected.as_ref().map(|s| format!("{} -> {}",safe(&s.account),safe(&s.model)))
                    .unwrap_or_else(|| "NONE".into());
                let candidates = r.candidates.iter().map(|c| format!("  {} -> {} | {} | priority {}",
                    safe(&c.account), safe(&c.model), c.blocked.as_deref().map(safe).unwrap_or_else(|| "eligible".into()), c.priority))
                    .collect::<Vec<_>>().join("\n");
                format!("{} | {} / {} | attempts <= {} | selected: {selection}\n{candidates}",
                    safe(&r.id),safe(&r.access),safe(&r.strategy),r.max_attempts)
            }).collect(),
            2 => accounts.values().map(|c| {
                let mut aliases = self.routes.iter().filter(|r| r.candidates.iter().any(|a| a.account == c.account))
                    .map(|r| safe(&r.id)).collect::<Vec<_>>();
                aliases.sort();
                format!("{} | api={} provider={} | daily_left={} minute_left={} cooldown={}s | pending={} ({})\n  aliases: {}",
                    safe(&c.account), safe(&c.api), value(c.provider.as_deref()), c.daily_left, c.minute_left, c.cooldown_seconds,
                    c.pending.map(|n| n.to_string()).unwrap_or_else(|| "-".into()), value(c.pending_state.as_deref()),
                    aliases.join(", "))
            }).collect(),
            3 => self.routes.iter().map(|r| {
                let targets = r.candidates.iter().map(|c| format!("  {} -> {} | expected={} | stream={} tools={} | max_tokens={} max_input_bytes={} | {}",
                    safe(&c.account), safe(&c.model), value(c.expected_model.as_deref()), c.stream, c.tools, c.max_tokens,c.max_input_bytes,
                    c.blocked.as_deref().map(safe).unwrap_or_else(||"eligible".into()))).collect::<Vec<_>>().join("\n");
                format!("Alias: {} | eligible alias (preview of /v1/models): {}\n{targets}",safe(&r.id),r.selected.is_some())
            }).collect(),
            4 => {
                let mut rows = vec![
                    "Busy = known in-flight; review = unresolved debit, no live permit; pending_unknown = disk cannot tell.".into(),
                    "A cooldown or review is not permission to retry. Reconcile provider evidence before a stopped-listener acknowledgement.".into(),
                ];
                for c in accounts.values() {
                    rows.push(format!("{} | pending={} ({}) | cooldown={}s | last_outcome={} | latency={}ms (recorded)",
                         safe(&c.account), c.pending.map(|n| n.to_string()).unwrap_or_else(|| "-".into()), value(c.pending_state.as_deref()),
                         c.cooldown_seconds, value((!c.last_outcome.is_empty()).then_some(c.last_outcome.as_str())), c.latency_ms));
                }
                for r in &self.routes {
                    for c in &r.candidates {
                        if let Some(reason) = &c.blocked {
                            rows.push(format!("{} / {} ({}) blocked: {}",safe(&r.id),safe(&c.account),safe(&c.model),safe(reason)));
                        }
                    }
                }
                rows
            }
            5 => {
                let mut rows = vec![format!("Total referenced-account ledger: completed={} usage_reports={} prompt_tokens={} completion_tokens={}",
                    sum(&accounts, |c| c.completed),sum(&accounts, |c| c.usage_reports),
                    sum(&accounts, |c| c.prompt_tokens),sum(&accounts, |c| c.completion_tokens)),
                    "No dollar estimate: recorded usage can be incomplete; local debits are not provider billing.".into()];
                rows.extend(accounts.values().map(|c| format!("{} | completed={} usage_reports={} prompt_tokens={} completion_tokens={}",
                    safe(&c.account),c.completed,c.usage_reports,c.prompt_tokens,c.completion_tokens)));
                rows
            }
            _ => vec![],
        }
    }
}

#[derive(Default)]
struct Navigation {
    tab: usize,
    page: usize,
    filter: String,
    help: bool,
}

enum Action {
    Draft(String),
    Redraw,
    Refresh,
    Quit,
}

impl Navigation {
    fn command(&mut self, command: &str) -> Action {
        match command.trim() {
            "q" | "quit" => return Action::Quit,
            "r" | "refresh" => return Action::Refresh,
            "n" | "j" => self.page = self.page.saturating_add(1),
            "p" | "k" => self.page = self.page.saturating_sub(1),
            "?" => self.help = !self.help,
            s if s.strip_prefix("d ").is_some_and(super::valid_id) => {
                return Action::Draft(s[2..].to_owned());
            }
            s if s.starts_with('/') => {
                self.filter = safe(s[1..].trim()).to_ascii_lowercase();
                self.page = 0;
            }
            s => {
                if let Some(tab) = s
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=TABS.len()).contains(n))
                {
                    self.tab = tab - 1;
                    self.page = 0;
                    self.filter.clear();
                }
            }
        }
        Action::Redraw
    }

    fn render(
        &mut self,
        status: &Result<Status, &'static str>,
        width: usize,
        height: usize,
    ) -> String {
        let mut frame = String::from("RattleRoute | Terminal Dashboard\n");
        let tabs = TABS
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                format!(
                    "{}{}:{tab}{}",
                    if i == self.tab { "[" } else { "" },
                    i + 1,
                    if i == self.tab { "]" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("  ");
        frame.push_str(&format!("{tabs}\n"));
        let s = match status {
            Ok(s) => s,
            Err(error) => {
                frame.push_str(&format!(
                    "\nSTATUS UNAVAILABLE: {}\nNo cached or substitute data is shown.\n{HELP}\n",
                    safe(error)
                ));
                return frame;
            }
        };
        frame.push_str(&format!("{}\n\n", s.header()));
        let rows = s
            .rows(self.tab)
            .into_iter()
            .filter(|r| self.filter.is_empty() || r.to_ascii_lowercase().contains(&self.filter));
        let mut lines = Vec::new();
        for row in rows {
            // All generated rows are ASCII. Width wrapping avoids hiding
            // details or making a large multi-target alias impossible to page.
            for line in row.lines() {
                for chunk in line.as_bytes().chunks(width) {
                    lines.push(String::from_utf8_lossy(chunk).into_owned());
                }
            }
        }
        let pages = lines.len().div_ceil(height).max(1);
        self.page = self.page.min(pages - 1);
        let start = self.page * height;
        let end = (start + height).min(lines.len());
        if lines.is_empty() {
            frame.push_str("(no matching rows)\n");
        } else {
            frame.push_str(&lines[start..end].join("\n"));
            frame.push('\n');
        }
        frame.push_str(&format!(
            "\nPage {}/{} | Filter: {}\n{HELP}\n",
            self.page + 1,
            pages,
            if self.filter.is_empty() {
                "-"
            } else {
                self.filter.as_str()
            }
        ));
        if self.help {
            frame.push_str("Switch views with numbers. A filter matches all text in a row; use n/p to page. Refresh discards the prior snapshot.\n");
            frame.push_str("Draft an existing route in live mode with d ALIAS; preview only. The dashboard never queries a provider or changes a route, credential, or ledger.\n");
        }
        frame
    }
}

fn print(out: &mut impl Write, text: &str) -> Result<(), &'static str> {
    out.write_all(text.as_bytes())
        .and_then(|_| out.flush())
        .map_err(|_| OUTPUT)
}

pub(super) async fn run(
    path: &Path,
    live: bool,
    once: bool,
    allow_unpriced: bool,
) -> Result<(), &'static str> {
    let mut status = snapshot(path, live, allow_unpriced).await;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let interactive = !once && stdin.is_terminal() && stdout.is_terminal();
    let mut out = stdout.lock();
    if !interactive {
        let status = status?;
        print(
            &mut out,
            &format!("RattleRoute | Terminal Dashboard\n{}\n", status.header()),
        )?;
        for (i, tab) in TABS.iter().enumerate() {
            print(
                &mut out,
                &format!("\n== {tab} ==\n{}\n", status.rows(i).join("\n")),
            )?;
        }
        return Ok(());
    }

    // Use normal terminal line input, not raw mode. Ctrl-C/EOF and terminal
    // teardown need no special termios recovery. No alternate-screen state.
    let clear = env::var("TERM").is_ok_and(|t| !t.is_empty() && t != "dumb");
    let columns = || {
        env::var("COLUMNS")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(96)
            .clamp(40, 240)
    };
    let height = || {
        env::var("LINES")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(24)
            .saturating_sub(11)
            .clamp(4, 50)
    };
    let mut input = stdin.lock();
    let mut nav = Navigation::default();
    loop {
        if clear {
            print(&mut out, "\x1b[2J\x1b[H")?;
        }
        print(&mut out, &nav.render(&status, columns(), height()))?;
        print(&mut out, "> ")?;
        let mut line = String::new();
        if input.read_line(&mut line).map_err(|_| INPUT)? == 0 {
            return Ok(());
        }
        match nav.command(&line) {
            Action::Quit => return Ok(()),
            Action::Refresh => {
                status = snapshot(path, live, allow_unpriced).await;
                nav.page = 0;
            }
            Action::Draft(id) => {
                let result = if live {
                    super::draft_ui::interactive(path, &id, &mut input, &mut out).await
                } else {
                    Err("route drafts require --live; use rr routes config FILE for an offline projection")
                };
                if let Err(error) = result {
                    print(
                        &mut out,
                        &format!(
                            "Draft unavailable: {}\nPress Enter to return.\n",
                            safe(error)
                        ),
                    )?;
                    let mut ignored = String::new();
                    if input.read_line(&mut ignored).map_err(|_| INPUT)? == 0 {
                        return Ok(());
                    }
                }
            }
            Action::Redraw => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrusted_text_cannot_emit_terminal_controls() {
        assert_eq!(safe("a\x1b[2J\r\n\u{202e}b"), "a?[2J???b");
    }
    #[test]
    fn navigate_filter_and_page() {
        let mut nav = Navigation::default();
        assert!(matches!(nav.command("3"), Action::Redraw));
        assert_eq!(nav.tab, 2);
        nav.command("n");
        assert_eq!(nav.page, 1);
        nav.command("/QwEn");
        assert_eq!(nav.filter, "qwen");
        assert_eq!(nav.page, 0);
        nav.command("/");
        assert!(nav.filter.is_empty());
        assert!(matches!(nav.command("d local-route"), Action::Draft(id) if id == "local-route"));
        assert!(matches!(nav.command("r"), Action::Refresh));
        assert!(matches!(nav.command("q"), Action::Quit));
    }
}
