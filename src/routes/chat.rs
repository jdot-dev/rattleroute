//! Only function definitions and text cross the chat boundary. RR never
//! executes tools or accepts an endpoint, provider hint or key from a client.
use super::config::{valid_id, valid_model, Api, Target};
use crate::{wire, BODY_LIMIT};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Inspect the original object before decoding it into a Value, which would
/// silently keep only the last of two conflicting model fields.
pub(super) fn model_matches(bytes: &[u8], expected: Option<&str>) -> bool {
    #[derive(Deserialize)]
    struct Reported {
        model: String,
    }
    expected.is_none_or(|id| {
        bytes.trim_ascii_start().starts_with(b"{")
            && serde_json::from_slice::<Reported>(bytes).is_ok_and(|r| r.model == id)
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<Call>>,
}

#[derive(Deserialize, Serialize)]
struct Call {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    function: Function,
}

#[derive(Deserialize, Serialize)]
struct Function {
    name: String,
    arguments: String,
}

pub(super) fn valid_call_id(id: &str) -> bool {
    (1..=256).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_graphic())
}

impl Call {
    fn valid(&self) -> bool {
        self.kind == "function" && valid_call_id(&self.id) && valid_id(&self.function.name)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    #[serde(rename = "type")]
    kind: String,
    function: Definition,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parameters: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    strict: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Chat {
    pub model: String,
    messages: Vec<Message>,
    #[serde(alias = "max_completion_tokens", default = "default_tokens")]
    pub max_tokens: u32,
    temperature: Option<f64>,
    #[serde(default)]
    pub stream: bool,
    stream_options: Option<StreamOptions>,
    tools: Option<Vec<Tool>>,
    tool_choice: Option<Value>,
    n: Option<u8>,
}

pub(super) fn default_tokens() -> u32 {
    384
}

#[derive(Default, Clone, Copy)]
pub(super) struct Needs {
    pub tokens: u32,
    pub bytes: usize,
    pub stream: bool,
    pub tools: bool,
    pub high_temperature: bool,
}

impl Needs {
    pub fn mismatch(&self, target: &Target, api: Api) -> Option<&'static str> {
        if self.tokens > target.max_tokens {
            Some("output_limit")
        } else if self.bytes > target.max_input_bytes.unwrap_or(BODY_LIMIT) {
            Some("input_limit")
        } else if self.stream && !target.stream {
            Some("stream_unsupported")
        } else if self.tools && !target.tools {
            Some("tools_unsupported")
        } else if self.high_temperature && api == Api::Anthropic {
            Some("temperature_unsupported")
        } else {
            None
        }
    }
}

impl Chat {
    pub fn tool_names(&self) -> Vec<String> {
        let choice = self.tool_choice.as_ref();
        if choice.is_some_and(|c| c == "none") {
            return Vec::new();
        }
        let named = choice.and_then(|c| c["function"]["name"].as_str());
        self.tools
            .iter()
            .flatten()
            .filter(|t| named.is_none_or(|n| n == t.function.name))
            .map(|t| t.function.name.clone())
            .collect()
    }

    pub fn needs(&self, bytes: usize) -> Option<Needs> {
        if !valid_id(&self.model)
            || !(1..=65536).contains(&self.max_tokens)
            || self.n.is_some_and(|n| n != 1)
            || self.stream_options.is_some() && !self.stream
            || self.temperature.is_some_and(|t| !(0.0..=2.0).contains(&t))
            || !(1..=128).contains(&self.messages.len())
            || !matches!(self.messages.last()?.role.as_str(), "user" | "tool")
        {
            return None;
        }
        let mut tools = self.tools.is_some();
        let mut pending = BTreeSet::new();
        for (i, m) in self.messages.iter().enumerate() {
            let calls = m.tool_calls.is_some();
            if !matches!(m.role.as_str(), "user" | "assistant" | "system" | "tool")
                || (m.role == "system" && i != 0)
                || (m.role == "tool") != m.tool_call_id.is_some()
                || (m.role != "tool" && !pending.is_empty())
                || m.tool_call_id
                    .as_ref()
                    .is_some_and(|id| !pending.remove(id.as_str()))
                || (calls && m.role != "assistant")
                || (!calls && m.content.as_ref().is_none_or(|s| s.trim().is_empty()))
                || m.tool_calls.as_ref().is_some_and(|v| {
                    !(1..=128).contains(&v.len())
                        || !v.iter().all(|c| c.valid() && pending.insert(c.id.as_str()))
                })
            {
                return None;
            }
            tools |= calls || m.role == "tool";
        }
        if !pending.is_empty() {
            return None;
        }
        if let Some(defs) = &self.tools {
            let mut names = BTreeSet::new();
            if !(1..=128).contains(&defs.len())
                || defs.iter().any(|t| {
                    t.kind != "function"
                        || !valid_id(&t.function.name)
                        || !names.insert(t.function.name.as_str())
                        || t.function
                            .parameters
                            .as_ref()
                            .is_some_and(|p| !p.is_object())
                })
            {
                return None;
            }
        }
        if let Some(choice) = &self.tool_choice {
            let defs = self.tools.as_ref()?;
            let named = choice["type"] == "function"
                && choice.as_object()?.len() == 2
                && choice["function"].as_object()?.len() == 1
                && defs
                    .iter()
                    .any(|t| choice["function"]["name"] == t.function.name);
            if !named && !matches!(choice.as_str(), Some("auto" | "none" | "required")) {
                return None;
            }
        }
        Some(Needs {
            tokens: self.max_tokens,
            bytes,
            stream: self.stream,
            tools,
            high_temperature: self.temperature.is_some_and(|t| t > 1.0),
        })
    }

    pub fn request(&self, t: &Target, api: Api) -> Value {
        let mut body = json!({"model":t.model, "messages":self.messages, "stream":self.stream});
        body[if t.completion_tokens {
            "max_completion_tokens"
        } else {
            "max_tokens"
        }] = json!(self.max_tokens);
        if let Some(temp) = self.temperature {
            body["temperature"] = json!(temp);
        }
        match api {
            Api::Checked => {
                body["model"] = json!(format!("openrouter/{}", t.model));
                body["usage"] = json!({"include":true});
                body["provider"] = json!({"allow_fallbacks":false,"max_price":{"prompt":0,"completion":0,"request":0}});
            }
            Api::Anthropic => {
                if self.messages[0].role == "system" {
                    body["system"] = json!(self.messages[0].content);
                    body["messages"] = json!(&self.messages[1..]);
                }
            }
            _ => {
                if let Some(v) = &self.tools {
                    body["tools"] = json!(v);
                }
                if let Some(v) = &self.tool_choice {
                    body["tool_choice"] = v.clone();
                }
                if let Some(v) = &self.stream_options {
                    body["stream_options"] = json!(v);
                }
            }
        }
        body
    }

    pub fn reply(&self, bytes: &[u8], t: &Target, api: Api) -> Option<Value> {
        if api == Api::Checked {
            return wire::verified_reply(bytes, &t.model, self.max_tokens);
        }
        let data: Value = serde_json::from_slice(bytes).ok()?;
        if data.get("error").is_some() || !valid_model(data["model"].as_str()?) {
            return None;
        }
        if api == Api::Anthropic {
            return anthropic_reply(&data);
        }
        let [only] = data["choices"].as_array()?.as_slice() else {
            return None;
        };
        let msg = &only["message"];
        let finish = only["finish_reason"].as_str()?;
        if only.get("error").is_some() || msg["role"] != "assistant" {
            return None;
        }
        let mut message = json!({"role":"assistant","content":msg["content"].as_str()});
        if finish == "tool_calls" {
            let calls: Vec<Call> = serde_json::from_value(msg["tool_calls"].clone()).ok()?;
            let names = self.tool_names();
            let mut ids = BTreeSet::new();
            if !(1..=128).contains(&calls.len())
                || calls
                    .iter()
                    .any(|c| !c.valid() || !ids.insert(&c.id) || !names.contains(&c.function.name))
            {
                return None;
            }
            message["tool_calls"] = json!(calls);
        } else if !matches!(finish, "stop" | "length") || msg["content"].as_str()?.trim().is_empty()
        {
            return None;
        }
        let mut body = json!({"object":"chat.completion","model":data["model"],
            "choices":[{"index":0,"message":message,"finish_reason":finish}]});
        if !data["usage"].is_null() {
            body["usage"] = usage(&data["usage"])?;
        }
        Some(body)
    }
}

pub(super) fn usage(raw: &Value) -> Option<Value> {
    let input = raw["prompt_tokens"].as_u64()?;
    let output = raw["completion_tokens"].as_u64()?;
    let total = input.checked_add(output)?;
    if raw
        .get("total_tokens")
        .is_some_and(|v| v.as_u64() != Some(total))
    {
        return None;
    }
    Some(json!({"prompt_tokens":input,"completion_tokens":output,"total_tokens":total}))
}

fn anthropic_reply(data: &Value) -> Option<Value> {
    if data["role"] != "assistant" || data["type"] != "message" {
        return None;
    }
    let finish = match data["stop_reason"].as_str()? {
        "end_turn" | "stop_sequence" => "stop",
        "max_tokens" => "length",
        _ => return None,
    };
    let mut text = String::new();
    for block in data["content"].as_array()? {
        match block["type"].as_str()? {
            "text" => text.push_str(block["text"].as_str()?),
            "thinking" | "redacted_thinking" => (),
            _ => return None,
        }
    }
    if text.trim().is_empty() {
        return None;
    }
    let u = &data["usage"];
    let mut input = u["input_tokens"].as_u64()?;
    for field in ["cache_creation_input_tokens", "cache_read_input_tokens"] {
        if let Some(n) = u.get(field) {
            input = input.checked_add(n.as_u64()?)?;
        }
    }
    let output = u["output_tokens"].as_u64()?;
    Some(json!({"object":"chat.completion","model":data["model"],
        "choices":[{"index":0,"message":{"role":"assistant","content":text},"finish_reason":finish}],
        "usage":{"prompt_tokens":input,"completion_tokens":output,"total_tokens":input.checked_add(output)?}}))
}
