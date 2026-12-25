//! One-shot loopback client. Only the server holds a provider key or opens a ledger.
use crate::route_diagnostic::{Diagnostic, Dispatch};
use crate::{
    client, number, read_limited, validate_key, validate_model, wire, ANSWER_LIMIT, BODY_LIMIT,
    DEFAULT_PORT,
};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsString,
    fs::File,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const HELP: &str = "Usage: rr ask [--route ID] [--system-file PATH] [--json] < prompt.txt

Read the user message from stdin. Optionally send a system message first
from a regular file. Use nonempty UTF-8 cleared for all target providers.
The complete JSON request must fit in 128 KiB.
Supply the listener's RR_CLIENT_KEY and optionally RR_MAX_TOKENS (default 384).
By default set RR_MODEL to vendor/model:free for checked OpenRouter on RR_PORT
20138. With --route ID use a named route on RR_PORT 20139. A named route can
contact several providers and incur charges. Use --json for routing and usage; named-route errors include safe diagnostic JSON on stderr.";
const UNCERTAIN: &str = "no verified settlement. Check the gateway ledger before retrying";

#[derive(Debug)]
pub(super) enum AskError {
    Message(&'static str),
    Route {
        status: u16,
        stage: &'static str,
        diagnostic: Diagnostic,
    },
}

impl From<&'static str> for AskError {
    fn from(message: &'static str) -> Self {
        Self::Message(message)
    }
}

impl AskError {
    pub(super) fn diagnostic(&self) -> Option<Value> {
        match self {
            Self::Route {
                status,
                stage,
                diagnostic,
            } => Some(json!({
                "error": {"status":status, "stage":stage, "diagnostic":diagnostic}
            })),
            Self::Message(_) => None,
        }
    }

    pub(super) fn message(&self) -> &'static str {
        match self {
            Self::Message(message) => message,
            Self::Route {
                stage: "refused", ..
            } => "request refused. Check rr routes status",
            Self::Route { .. } => "no confirmed reply. Check route state before retrying",
        }
    }
}

#[derive(serde::Deserialize)]
struct ErrorEnvelope {
    error: ErrorDetails,
}
#[derive(serde::Deserialize)]
struct ErrorDetails {
    stage: String,
    diagnostic: Diagnostic,
}

// Never relay arbitrary text from the listener's body or headers.
async fn route_error(
    mut response: reqwest::Response,
    status: u16,
    stage: &'static str,
) -> Option<AskError> {
    // The shared answer reader intentionally rejects non-200 responses.
    // Read only a bounded error envelope here; never forward its raw bytes.
    const LIMIT: usize = 8192;
    if response.content_length().is_some_and(|n| n > LIMIT as u64) {
        return None;
    }
    let body = tokio::time::timeout(Duration::from_secs(2), async {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if chunk.len() > LIMIT - bytes.len() {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        Some(bytes)
    })
    .await
    .ok()??;
    let reply: ErrorEnvelope = serde_json::from_slice(&body).ok()?;
    let d = reply.error.diagnostic;
    if reply.error.stage != stage
        || d.local_debits.is_some_and(|n| n > 4)
        || (stage == "pending" && d.dispatch != Dispatch::Uncertain)
        || (stage == "unknown" && d.dispatch != Dispatch::Uncertain)
    {
        return None;
    }
    Some(AskError::Route {
        status,
        stage,
        diagnostic: d,
    })
}

pub(super) struct Settings {
    model: String,
    key: String,
    port: u16,
    tokens: u32,
    routed: bool,
}

impl Settings {
    pub(super) fn load(route: Option<String>) -> Result<Self, &'static str> {
        let routed = route.is_some();
        let model = match route {
            Some(id) if crate::routes::valid_id(&id) => id,
            Some(_) => return Err("invalid route ID"),
            None => {
                let model = env::var("RR_MODEL").map_err(|_| "RR_MODEL")?;
                validate_model(&model)?;
                model
            }
        };
        let key = env::var("RR_CLIENT_KEY").map_err(|_| "RR_CLIENT_KEY")?;
        let port = number("RR_PORT", if routed { 20139 } else { DEFAULT_PORT })?;
        let tokens = number("RR_MAX_TOKENS", 384_u32)?;
        validate_key(&key)?;
        if port == 0 || tokens == 0 || tokens > if routed { 65536 } else { 4096 } {
            return Err("invalid RR_PORT or RR_MAX_TOKENS");
        }
        Ok(Self {
            model,
            key,
            port,
            tokens,
            routed,
        })
    }

    pub(super) async fn ask(&self, system: Option<&str>, prompt: &str) -> Result<Value, AskError> {
        if self.routed {
            return self.route(system, prompt).await;
        }
        send(
            self.port,
            &self.key,
            &self.model,
            self.tokens,
            system,
            prompt,
        )
        .await
        .map_err(AskError::from)
    }
}

fn read_system(path: &Path) -> Result<String, &'static str> {
    const INVALID: &str = "expected a regular, nonempty UTF-8 file for --system-file";
    // Reject special files before open (a FIFO could block), then check the handle.
    let selected = path.symlink_metadata().map_err(|_| INVALID)?;
    if !selected.is_file() {
        return Err(INVALID);
    }
    let file = File::open(path).map_err(|_| INVALID)?;
    let metadata = file.metadata().map_err(|_| INVALID)?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(INVALID);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = path.symlink_metadata().map_err(|_| INVALID)?;
        for entry in [&selected, &current] {
            if !entry.is_file() || (entry.dev(), entry.ino()) != (metadata.dev(), metadata.ino()) {
                return Err(INVALID);
            }
        }
    }
    if metadata.len() > BODY_LIMIT as u64 {
        return Err("system file exceeds 128 KiB");
    }
    let mut text = String::new();
    file.take(BODY_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| INVALID)?;
    if text.trim().is_empty() || text.len() > BODY_LIMIT {
        return Err(INVALID);
    }
    Ok(text)
}

pub(super) async fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), &'static str> {
    let mut as_json = false;
    let mut route = None;
    let mut system_file = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--route") if route.is_none() => {
                route = Some(args.next().and_then(|s| s.into_string().ok()).ok_or(HELP)?);
            }
            Some("--json") if !as_json => as_json = true,
            Some("--system-file") if system_file.is_none() => {
                let file = args.next().ok_or(HELP)?;
                if file.is_empty() || file.as_encoded_bytes().starts_with(b"-") {
                    return Err(HELP);
                }
                system_file = Some(PathBuf::from(file));
            }
            Some("--help" | "-h")
                if !as_json
                    && route.is_none()
                    && system_file.is_none()
                    && args.next().is_none() =>
            {
                println!("{HELP}");
                return Ok(());
            }
            _ => return Err(HELP),
        }
    }
    let settings = Settings::load(route)?;
    let system = system_file.as_deref().map(read_system).transpose()?;
    let input = io::stdin();
    if input.is_terminal() {
        eprintln!("Enter a prompt cleared for the configured providers. Finish with Ctrl-D.");
    }
    let mut prompt = String::new();
    input
        .lock()
        .take(BODY_LIMIT as u64 + 1)
        .read_to_string(&mut prompt)
        .map_err(|_| "expected a UTF-8 prompt on stdin")?;
    let answer = match settings.ask(system.as_deref(), &prompt).await {
        Ok(answer) => answer,
        Err(error) => {
            if let Some(diagnostic) = error.diagnostic() {
                eprintln!("{diagnostic}");
            }
            return Err(error.message());
        }
    };
    let text = if as_json {
        answer.to_string()
    } else {
        let content = answer["choices"][0]["message"]["content"]
            .as_str()
            .ok_or(UNCERTAIN)?;
        // Keep line breaks, but never interpret model text as terminal commands.
        content
            .chars()
            .map(|c| {
                if c.is_control() && !matches!(c, '\n' | '\t') {
                    '\u{fffd}'
                } else {
                    c
                }
            })
            .collect()
    };
    writeln!(io::stdout().lock(), "{text}")
        .map_err(|_| "received a reply, but could not write the answer")
}

pub(super) async fn send(
    port: u16,
    key: &str,
    model: &str,
    tokens: u32,
    system: Option<&str>,
    prompt: &str,
) -> Result<Value, &'static str> {
    let messages = messages(system, prompt)?;
    let body = json!({
        "model": format!("openrouter/{model}"),
        "messages": messages,
        "max_tokens": tokens, "stream": false, "usage": {"include":true},
        "provider": {"allow_fallbacks":false, "max_price":{"request":0,"prompt":0,"completion":0}}
    });
    let response = post(port, key, body, 75, UNCERTAIN).await?;
    verified(response, model, tokens).await
}

fn messages(system: Option<&str>, prompt: &str) -> Result<Vec<Value>, &'static str> {
    if prompt.trim().is_empty() {
        return Err("expected a nonempty prompt");
    }
    let mut messages = Vec::with_capacity(2);
    if let Some(content) = system {
        if content.trim().is_empty() {
            return Err("expected a nonempty system message");
        }
        messages.push(json!({"role":"system", "content":content}));
    }
    messages.push(json!({"role":"user", "content":prompt}));
    Ok(messages)
}

async fn post(
    port: u16,
    key: &str,
    body: Value,
    seconds: u64,
    uncertain: &'static str,
) -> Result<reqwest::Response, &'static str> {
    let body = body.to_string();
    if body.len() > BODY_LIMIT {
        return Err("encoded request exceeds 128 KiB");
    }
    client(false)?
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .timeout(Duration::from_secs(seconds))
        .bearer_auth(key)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            if e.is_connect() {
                "cannot connect to the local rr listener"
            } else {
                uncertain
            }
        })
}

async fn verified(
    response: reqwest::Response,
    model: &str,
    tokens: u32,
) -> Result<Value, &'static str> {
    let mut stages = response.headers().get_all("x-hk-stage").iter();
    let stage = stages.next().and_then(|value| value.to_str().ok());
    if stages.next().is_some() {
        return Err(UNCERTAIN);
    }
    match (response.status().as_u16(), stage) {
        (200, Some("settled")) => (),
        (401, Some("refused")) => return Err("listener refused RR_CLIENT_KEY"),
        (400..=599, Some("refused")) => {
            return Err("gateway refused before dispatch. Check the lane status")
        }
        _ => return Err(UNCERTAIN),
    }
    let bytes = read_limited(response, ANSWER_LIMIT)
        .await
        .ok_or(UNCERTAIN)?;
    wire::verified_reply(&bytes, model, tokens).ok_or(UNCERTAIN)
}

impl Settings {
    async fn route(&self, system: Option<&str>, prompt: &str) -> Result<Value, AskError> {
        const UNKNOWN: &str = "no confirmed reply. Check route state before retrying";
        let body = json!({"model":self.model,"messages":messages(system,prompt)?,"max_tokens":self.tokens,"stream":false});
        let response = post(self.port, &self.key, body, 500, UNKNOWN).await?;
        let mut stages = response.headers().get_all("x-rr-stage").iter();
        let stage = stages.next().and_then(|v| v.to_str().ok());
        if stages.next().is_some() {
            return Err(UNKNOWN.into());
        }
        let status = response.status().as_u16();
        match (status, stage) {
            (200, Some("completed")) => (),
            (400..=599, Some(stage @ ("refused" | "pending" | "unknown"))) => {
                // A legacy local listener may not have typed diagnostics. Keep
                // the previous fail-closed guidance in that case.
                let legacy = match (status, stage) {
                    (401, "refused") => "listener refused RR_CLIENT_KEY",
                    (404, "refused") => "unknown route ID",
                    (502, "pending")
                        if response
                            .headers()
                            .get("x-rr-error")
                            .is_some_and(|v| v == "unverified_upstream_model") =>
                    {
                        "upstream model unverified. Review the pending attempt before retrying"
                    }
                    (_, "refused") => "request refused. Check rr routes status",
                    _ => UNKNOWN,
                };
                let stage = match stage {
                    "refused" => "refused",
                    "pending" => "pending",
                    _ => "unknown",
                };
                return Err(route_error(response, status, stage)
                    .await
                    .unwrap_or_else(|| legacy.into()));
            }
            _ => return Err(UNKNOWN.into()),
        }
        let bytes = read_limited(response, ANSWER_LIMIT).await.ok_or(UNKNOWN)?;
        let answer: Value = serde_json::from_slice(&bytes).map_err(|_| UNKNOWN)?;
        if answer["rr"]["route"] != self.model
            || answer["choices"][0]["message"]["content"]
                .as_str()
                .is_none()
        {
            return Err(UNKNOWN.into());
        }
        Ok(answer)
    }
}
