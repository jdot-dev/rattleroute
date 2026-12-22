//! One-shot loopback client. Only the server holds a provider key or opens a ledger.
use crate::{
    client, number, read_limited, validate_key, validate_model, wire, ANSWER_LIMIT, BODY_LIMIT,
    DEFAULT_PORT,
};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsStr,
    io::{self, IsTerminal, Read, Write},
    time::Duration,
};

const HELP: &str = "Usage: rr ask [--json] < prompt.txt

Read one UTF-8 prompt from stdin. The local listener may send it to OpenRouter.
Set RR_MODEL to vendor/model:free and supply only the listener's RR_CLIENT_KEY.
RR_PORT defaults to 20138 and RR_MAX_TOKENS to 384 (1..4096).
Use --json for the checked answer and usage. Requests are never retried.";
const UNCERTAIN: &str = "no verified settlement. Check the gateway ledger before retrying";

pub(super) async fn run(flag: Option<&OsStr>) -> Result<(), &'static str> {
    let as_json = match flag {
        None => false,
        Some(f) if f == "--json" => true,
        Some(f) if f == "--help" || f == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        _ => return Err(HELP),
    };
    let model = env::var("RR_MODEL").map_err(|_| "RR_MODEL")?;
    let key = env::var("RR_CLIENT_KEY").map_err(|_| "RR_CLIENT_KEY")?;
    let port = number("RR_PORT", DEFAULT_PORT)?;
    let tokens = number("RR_MAX_TOKENS", 384_u32)?;
    validate_model(&model)?;
    validate_key(&key)?;
    if port == 0 || !(1..=4096).contains(&tokens) {
        return Err("invalid RR_PORT or RR_MAX_TOKENS");
    }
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
    let answer = send(port, &key, &model, tokens, &prompt).await?;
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
    prompt: &str,
) -> Result<Value, &'static str> {
    if prompt.trim().is_empty() {
        return Err("expected a nonempty prompt on stdin");
    }
    let body = json!({
        "model": format!("openrouter/{model}"),
        "messages": [{"role":"user", "content":prompt}],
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
