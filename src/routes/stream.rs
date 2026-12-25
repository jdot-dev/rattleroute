//! Incremental, bounded OpenAI-style SSE. Withhold [DONE] until the account
//! update is durable. Losing the reader before completion leaves a pending debit.
use super::{
    chat::{model_matches, usage, valid_call_id, Chat},
    config::{valid_model, Api},
    dispatch::{completed, Admission, Failure},
    state::{now, Permit},
};
use crate::ANSWER_LIMIT;
use axum::{
    body::{Body, Bytes},
    http::header,
    response::{IntoResponse, Response},
};
use futures_util::stream::try_unfold;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, io, sync::Arc, time::Instant};

struct Reader {
    admission: Arc<Admission>,
    permit: Permit,
    upstream: reqwest::Response,
    started: Instant,
    created: u64,
    left: usize,
    chunk: Bytes,
    line: Vec<u8>,
    relay: bool,
    expected_model: Option<String>,
    model: Option<String>,
    allowed: Vec<String>,
    names: BTreeMap<u64, String>,
    call_ids: BTreeMap<u64, String>,
    sent_text: bool,
    finished: bool,
    usage: Value,
    done: bool,
}

fn broken() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "incomplete upstream stream")
}

// OmniRoute can send this transport heartbeat before the provider responds.
// Accept only its exact empty shape. It cannot establish a model or finish a chat.
pub(super) fn relay_keepalive(data: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Heartbeat<'a> {
        id: &'a str,
        object: &'a str,
        #[serde(rename = "created")]
        _created: u64,
        model: &'a str,
        #[serde(rename = "choices")]
        _choices: [(); 0],
    }
    data.starts_with('{')
        && data.len() <= 256
        && data.contains("chatcmpl-keepalive")
        && serde_json::from_str::<Heartbeat>(data).is_ok_and(|h| {
            h.id == "chatcmpl-keepalive"
                && h.object == "chat.completion.chunk"
                && h.model == "keepalive"
        })
}

impl Reader {
    async fn line(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if self.chunk.is_empty() {
                self.chunk = self
                    .upstream
                    .chunk()
                    .await
                    .map_err(|_| broken())?
                    .ok_or_else(broken)?;
                self.left = self.left.checked_sub(self.chunk.len()).ok_or_else(broken)?;
            }
            if let Some(n) = self.chunk.iter().position(|v| *v == b'\n') {
                self.line
                    .extend_from_slice(&self.chunk.split_to(n + 1)[..n]);
                if self.line.last() == Some(&b'\r') {
                    self.line.pop();
                }
                return Ok(std::mem::take(&mut self.line));
            }
            self.line
                .extend_from_slice(&std::mem::take(&mut self.chunk));
        }
    }

    fn calls(&mut self, calls: &Value) -> Option<Value> {
        if self.allowed.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        for call in calls.as_array()? {
            let index = call["index"].as_u64()?;
            if index > 127 || !call["type"].is_null() && call["type"] != "function" {
                return None;
            }
            let mut clean = json!({"index":index, "function":{}});
            if let Some(id) = call["id"].as_str() {
                if !valid_call_id(id)
                    || self.call_ids.values().any(|other| other == id)
                    || self.call_ids.insert(index, id.into()).is_some()
                {
                    return None;
                }
                clean["id"] = json!(id);
                clean["type"] = json!("function");
            }
            let name = self.names.entry(index).or_default();
            if let Some(s) = call["function"]["name"].as_str() {
                name.push_str(s);
                if !self.allowed.iter().any(|t| t.starts_with(name.as_str())) {
                    return None;
                }
                clean["function"]["name"] = json!(s);
            }
            if let Some(s) = call["function"]["arguments"].as_str() {
                clean["function"]["arguments"] = json!(s);
            }
            out.push(clean);
        }
        Some(json!(out))
    }

    fn event(&mut self, raw: Value) -> Option<Value> {
        let model = raw["model"].as_str()?;
        if raw.get("error").is_some()
            || !valid_model(model)
            || self.model.as_ref().is_some_and(|m| m != model)
        {
            return None;
        }
        self.model.get_or_insert_with(|| model.to_owned());
        let mut event = json!({"object":"chat.completion.chunk", "model":model,
            "id":format!("chatcmpl-rr-{}",self.permit.id), "created":self.created, "choices":[]});
        if !raw["usage"].is_null() {
            self.usage = usage(&raw["usage"])?;
            event["usage"] = self.usage.clone();
        }
        let choices = raw["choices"].as_array()?;
        if choices.is_empty() && !raw["usage"].is_null() {
            return Some(event);
        }
        let [one] = choices.as_slice() else {
            return None;
        };
        if self.finished
            || one.get("error").is_some()
            || one["index"] != 0
            || !one["delta"].is_object()
        {
            return None;
        }
        let delta = &one["delta"];
        let mut out = json!({});
        if !delta["role"].is_null() {
            if delta["role"] != "assistant" {
                return None;
            }
            out["role"] = json!("assistant");
        }
        if let Some(content) = delta["content"].as_str() {
            self.sent_text |= !content.is_empty();
            out["content"] = json!(content);
        }
        if !delta["tool_calls"].is_null() {
            out["tool_calls"] = self.calls(&delta["tool_calls"])?;
        }
        let reason = &one["finish_reason"];
        if !reason.is_null() {
            match reason.as_str()? {
                "stop" | "length" if self.sent_text && self.names.is_empty() => (),
                "tool_calls"
                    if !self.names.is_empty()
                        && self.names.len() == self.call_ids.len()
                        && self.names.values().all(|n| self.allowed.contains(n)) => {}
                _ => return None,
            }
            self.finished = true;
        }
        event["choices"] = json!([{"index":0, "delta":out, "finish_reason":reason}]);
        Some(event)
    }

    async fn next(mut self) -> io::Result<Option<(Bytes, Self)>> {
        if self.done {
            return Ok(None);
        }
        loop {
            let line = self.line().await?;
            if line.is_empty() || line.starts_with(b":") {
                continue;
            }
            let value = line.strip_prefix(b"data:").ok_or_else(broken)?;
            let data = std::str::from_utf8(value).map_err(|_| broken())?.trim();
            if self.relay && relay_keepalive(data) {
                continue;
            }
            if data == "[DONE]" && self.finished {
                self.admission
                    .engine
                    .finish(&self.permit, completed(self.started, &self.usage))
                    .await
                    .map_err(|_| broken())?;
                self.done = true;
                return Ok(Some((Bytes::from_static(b"data: [DONE]\n\n"), self)));
            }
            if !model_matches(data.as_bytes(), self.expected_model.as_deref()) {
                return Err(broken());
            }
            let raw = serde_json::from_str(data).map_err(|_| broken())?;
            let event = self.event(raw).ok_or_else(broken)?;
            return Ok(Some((format!("data: {event}\n\n").into(), self)));
        }
    }
}

pub(super) fn response(
    admission: Arc<Admission>,
    permit: Permit,
    upstream: reqwest::Response,
    started: Instant,
    chat: &Chat,
    api: Api,
    expected_model: Option<String>,
) -> Result<Response, Failure> {
    let mime = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next());
    if !mime.is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream")) {
        return Err(Failure::Pending);
    }
    let reader = Reader {
        admission,
        permit,
        upstream,
        started,
        created: now().map_err(|_| Failure::Storage)?,
        left: ANSWER_LIMIT,
        chunk: Bytes::new(),
        line: Vec::new(),
        relay: api == Api::Relay,
        expected_model,
        model: None,
        allowed: chat.tool_names(),
        names: BTreeMap::new(),
        call_ids: BTreeMap::new(),
        sent_text: false,
        finished: false,
        usage: Value::Null,
        done: false,
    };
    let body = Body::from_stream(try_unfold(reader, Reader::next));
    Ok(([(header::CONTENT_TYPE, "text/event-stream")], body).into_response())
}
