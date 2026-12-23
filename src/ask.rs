//! One-shot loopback client. Only the server holds a provider key or opens a ledger.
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

const HELP: &str = "Usage: rr ask [--system-file PATH] [--json] < prompt.txt

Read the user message from stdin. Optionally send a system message first
from a regular file. Both inputs must be nonempty UTF-8 cleared for OpenRouter.
The complete JSON request must fit in 128 KiB.
Set RR_MODEL to vendor/model:free and supply only the listener's RR_CLIENT_KEY.
RR_PORT defaults to 20138 and RR_MAX_TOKENS to 384 (1..4096).
Use --json for the checked answer and usage. Requests are never retried.";
const UNCERTAIN: &str = "no verified settlement. Check the gateway ledger before retrying";

pub(super) struct Settings {
    model: String,
    key: String,
    port: u16,
    tokens: u32,
}

impl Settings {
    pub(super) fn load() -> Result<Self, &'static str> {
        let model = env::var("RR_MODEL").map_err(|_| "RR_MODEL")?;
        let key = env::var("RR_CLIENT_KEY").map_err(|_| "RR_CLIENT_KEY")?;
        let port = number("RR_PORT", DEFAULT_PORT)?;
        let tokens = number("RR_MAX_TOKENS", 384_u32)?;
        validate_model(&model)?;
        validate_key(&key)?;
        if port == 0 || !(1..=4096).contains(&tokens) {
            return Err("invalid RR_PORT or RR_MAX_TOKENS");
        }
        Ok(Self {
            model,
            key,
            port,
            tokens,
        })
    }

    pub(super) async fn ask(
        &self,
        system: Option<&str>,
        prompt: &str,
    ) -> Result<Value, &'static str> {
        send(
            self.port,
            &self.key,
            &self.model,
            self.tokens,
            system,
            prompt,
        )
        .await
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
    let mut system_file = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--json") if !as_json => as_json = true,
            Some("--system-file") if system_file.is_none() => {
                let file = args.next().ok_or(HELP)?;
                if file.is_empty() || file.as_encoded_bytes().starts_with(b"-") {
                    return Err(HELP);
                }
                system_file = Some(PathBuf::from(file));
            }
            Some("--help" | "-h") if !as_json && system_file.is_none() && args.next().is_none() => {
                println!("{HELP}");
                return Ok(());
            }
            _ => return Err(HELP),
        }
    }
    let settings = Settings::load()?;
    let system = system_file.as_deref().map(read_system).transpose()?;
    let input = io::stdin();
    if input.is_terminal() {
        eprintln!("Enter a prompt cleared for OpenRouter. Finish with Ctrl-D.");
    }
    let mut prompt = String::new();
    input
        .lock()
        .take(BODY_LIMIT as u64 + 1)
        .read_to_string(&mut prompt)
        .map_err(|_| "expected a UTF-8 prompt on stdin")?;
    let answer = settings.ask(system.as_deref(), &prompt).await?;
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
    writeln!(io::stdout().lock(), "{text}").map_err(|_| "settled, but could not write the answer")
}

pub(super) async fn send(
    port: u16,
    key: &str,
    model: &str,
    tokens: u32,
    system: Option<&str>,
    prompt: &str,
) -> Result<Value, &'static str> {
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
    let body = json!({
        "model": format!("openrouter/{model}"),
        "messages": messages,
        "max_tokens": tokens, "stream": false, "usage": {"include":true},
        "provider": {"allow_fallbacks":false, "max_price":{"request":0,"prompt":0,"completion":0}}
    })
    .to_string();
    if body.len() > BODY_LIMIT {
        return Err("encoded request exceeds 128 KiB");
    }
    let response = client(false)?
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .timeout(Duration::from_secs(75))
        .bearer_auth(key)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            if e.is_connect() {
                "cannot connect to the local rr listener"
            } else {
                UNCERTAIN
            }
        })?;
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
