//! A small allowlist in both directions. Never proxy a caller's raw JSON or headers.
use crate::{checker::Decision, policy};
use serde::{de, Deserialize, Deserializer, Serialize};
use serde_json::{json, value::RawValue, Value};
use std::collections::BTreeMap;

// Validate the source token. An arbitrarily small positive JSON number can round
// to 0.0 in a float. Keep the actual provider evidence for the caller.
#[derive(Serialize)]
#[serde(transparent)]
struct Zero(Box<RawValue>);

// Keep the spelling of numbers and strings intact, including exponent notation
// and escape sequences. Only the surrounding JSON quotes may be stripped.
fn price_bytes(raw: &RawValue) -> &[u8] {
    let literal = raw.get();
    literal
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(literal)
        .as_bytes()
}

impl<'de> Deserialize<'de> for Zero {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(d)?;
        if policy::explicit_zero(price_bytes(&raw)) {
            Ok(Self(raw))
        } else {
            Err(de::Error::custom("expected an explicit zero"))
        }
    }
}

// Optional means absent. A present field, even null, must pass its validator.
pub(crate) fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn reject<'de, D: Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(de::Error::custom("unsupported field"))
}

// Never merge duplicate charge names or round a decimal to zero. OpenRouter's
// Chat schema can omit the non-BYOK upstream aggregate (null). In that one
// case require both components explicitly, and forward only observed zeros.
type Charges = BTreeMap<String, Zero>;

struct ReadCharges {
    receipt: bool,
}

impl<'de> de::Visitor<'de> for ReadCharges {
    type Value = Charges;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an itemized zero price")
    }

    fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Charges, M::Error> {
        const AGGREGATE: &str = "upstream_inference_cost";
        let mut missing_aggregate = false;
        let mut fields = Charges::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.len() >= 64
                || key.is_empty()
                || key.len() > 96
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                || fields.contains_key(&key)
                || (key == AGGREGATE && missing_aggregate)
            {
                return Err(de::Error::custom("invalid or repeated charge name"));
            }
            match map.next_value::<Option<Zero>>()? {
                Some(value) => {
                    fields.insert(key, value);
                }
                None if self.receipt && key == AGGREGATE => missing_aggregate = true,
                None => return Err(de::Error::custom("unspecified charge")),
            }
        }
        if !policy::itemized(
            missing_aggregate,
            fields.contains_key("upstream_inference_prompt_cost"),
            fields.contains_key("upstream_inference_completions_cost"),
        ) {
            return Err(de::Error::custom("missing cost components"));
        }
        Ok(fields)
    }
}

fn prices<'de, D: Deserializer<'de>>(d: D) -> Result<Charges, D::Error> {
    d.deserialize_map(ReadCharges { receipt: false })
}

fn costs<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Charges>, D::Error> {
    d.deserialize_map(ReadCharges { receipt: true }).map(Some)
}

#[derive(Deserialize)]
struct Catalog {
    data: Vec<Box<RawValue>>,
}

#[derive(Deserialize)]
struct Identifier {
    id: String,
}

#[derive(Deserialize)]
struct Row {
    #[serde(deserialize_with = "prices")]
    pricing: Charges,
    architecture: Architecture,
    #[serde(default, deserialize_with = "reject", rename = "routes")]
    _routes: (),
    #[serde(default, deserialize_with = "reject", rename = "fallback")]
    _fallback: (),
    #[serde(default, deserialize_with = "reject", rename = "fallbacks")]
    _fallbacks: (),
    #[serde(default, deserialize_with = "reject", rename = "combo")]
    _combo: (),
}

#[derive(Deserialize)]
struct Architecture {
    input_modalities: Vec<String>,
    output_modalities: Vec<String>,
}

#[derive(Serialize)]
pub struct Quote {
    id: String,
    owned_by: &'static str,
    pricing: Charges,
    output_modalities: [&'static str; 1],
}

pub fn quote(bytes: &[u8], model: &str) -> Option<Quote> {
    let catalog: Catalog = serde_json::from_slice(bytes).ok()?;
    let mut matched = None;
    for raw in &catalog.data {
        if serde_json::from_str::<Identifier>(raw.get()).ok()?.id == model
            && matched.replace(raw).is_some()
        {
            return None;
        }
    }
    let row: Row = serde_json::from_str(matched?.get()).ok()?;
    if !row.pricing.contains_key("prompt")
        || !row.pricing.contains_key("completion")
        || !row
            .architecture
            .input_modalities
            .iter()
            .any(|t| t == "text")
        || !row
            .architecture
            .output_modalities
            .iter()
            .any(|t| t == "text")
    {
        return None;
    }
    Some(Quote {
        id: format!("openrouter/{model}"),
        owned_by: "openrouter",
        pricing: row.pricing,
        output_modalities: ["text"],
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Caps {
    #[serde(rename = "prompt")]
    _prompt: Zero,
    #[serde(rename = "completion")]
    _completion: Zero,
    #[serde(rename = "request")]
    _request: Zero,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    allow_fallbacks: bool,
    #[serde(rename = "max_price")]
    _max_price: Caps,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Accounting {
    include: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chat {
    model: String,
    messages: Vec<Message>,
    pub max_tokens: u32,
    #[serde(default, deserialize_with = "present")]
    temperature: Option<f64>,
    stream: bool,
    provider: Provider,
    usage: Accounting,
}

impl Chat {
    pub fn eligible(&self, model: &str) -> bool {
        self.model.strip_prefix("openrouter/") == Some(model)
            && !self.stream
            && !self.provider.allow_fallbacks
            && self.usage.include
            && self.temperature.is_none_or(|t| (0.0..=2.0).contains(&t))
            && (1..=64).contains(&self.messages.len())
            && self.messages.iter().all(|m| {
                matches!(m.role.as_str(), "user" | "assistant" | "system")
                    && !m.content.trim().is_empty()
            })
            && self.messages.last().is_some_and(|m| m.role == "user")
    }

    pub fn outbound(self, model: &str) -> Value {
        let mut body = json!({
            "model": model,
            "messages": self.messages,
            "max_tokens": self.max_tokens,
            "stream": false,
            "reasoning": { "enabled": false },
            "usage": { "include": true },
            "provider": {
                "allow_fallbacks": false,
                "max_price": { "prompt": 0, "completion": 0, "request": 0 }
            }
        });
        if let Some(t) = self.temperature {
            body["temperature"] = json!(t);
        }
        body
    }
}

#[derive(Deserialize, Serialize)]
struct PromptDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    cached_tokens: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct CompletionDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_tokens: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_tokens_details: Option<PromptDetails>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completion_tokens_details: Option<CompletionDetails>,
    // Validated together with model and usage by policy::release.
    cost: Box<RawValue>,
    is_byok: bool,
    #[serde(
        default,
        deserialize_with = "costs",
        skip_serializing_if = "Option::is_none"
    )]
    cost_details: Option<Charges>,
    #[serde(
        default,
        deserialize_with = "reject",
        rename = "deferred_tools_details",
        skip_serializing
    )]
    _deferred_tools: (),
}

#[derive(Deserialize)]
struct Answer {
    role: String,
    content: String,
    #[serde(default)]
    tool_calls: (),
    #[serde(default)]
    function_call: (),
    #[serde(default)]
    refusal: (),
}

#[derive(Deserialize)]
struct Choice {
    message: Answer,
    finish_reason: String,
    #[serde(default, deserialize_with = "reject", rename = "error")]
    _error: (),
}

#[derive(Deserialize)]
struct Response {
    model: String,
    usage: Receipt,
    #[serde(default, deserialize_with = "present")]
    cost: Option<Zero>,
    choices: [Choice; 1],
    #[serde(default, deserialize_with = "reject", rename = "error")]
    _error: (),
}

/// Only the wire validator can produce the evidence needed to settle an attempt.
pub struct VerifiedAnswer {
    body: Value,
    evidence: Option<[Decision; 2]>,
}

impl VerifiedAnswer {
    pub fn into_json(self) -> Value {
        self.body
    }

    pub(super) fn evidence(&mut self) -> Option<[Decision; 2]> {
        self.evidence.take()
    }
}

pub fn verified_answer(bytes: &[u8], model: &str, max_tokens: u32) -> Option<VerifiedAnswer> {
    let mut answer = validate_response(bytes, model, max_tokens)?;
    answer.body["model"] = json!(format!("openrouter/{model}"));
    Some(answer)
}

/// A listener returns the public model ID rather than the upstream ID.
pub fn verified_reply(bytes: &[u8], model: &str, max_tokens: u32) -> Option<Value> {
    validate_response(bytes, &format!("openrouter/{model}"), max_tokens)
        .map(VerifiedAnswer::into_json)
}

fn validate_response(bytes: &[u8], model: &str, max_tokens: u32) -> Option<VerifiedAnswer> {
    let response: Response = serde_json::from_slice(bytes).ok()?;
    let usage = response.usage;
    let [choice] = response.choices;
    let Answer {
        role,
        content,
        tool_calls: (),
        function_call: (),
        refusal: (),
    } = choice.message;
    let (prompt, completion, total) = (
        usage.prompt_tokens,
        usage.completion_tokens,
        usage.total_tokens,
    );
    let cached = usage
        .prompt_tokens_details
        .as_ref()
        .and_then(|v| v.cached_tokens)
        .unwrap_or(0);
    let reasoning = usage
        .completion_tokens_details
        .as_ref()
        .and_then(|v| v.reasoning_tokens)
        .unwrap_or(0);
    let balanced = policy::balanced(prompt, completion, total, max_tokens, cached, reasoning);
    let complete =
        choice.finish_reason == "stop" && role == "assistant" && !content.trim().is_empty();
    if !policy::release(
        price_bytes(&usage.cost),
        response.model == model,
        usage.is_byok,
        complete,
        balanced,
    ) {
        return None;
    }
    let evidence = Decision::release(
        price_bytes(&usage.cost),
        [response.model == model, usage.is_byok, complete, balanced],
    )
    .map(|release| {
        [
            Decision::usage(
                [
                    prompt,
                    completion,
                    total,
                    max_tokens.into(),
                    cached,
                    reasoning,
                ],
                balanced,
            ),
            release,
        ]
    });
    let mut answer = json!({
        "object": "chat.completion",
        "model": response.model,
        "choices": [{
            "index": 0,
            "message": {"role": role, "content": content},
            "finish_reason": "stop"
        }],
        "usage": usage
    });
    if let Some(cost) = response.cost {
        answer["cost"] = json!(cost);
    }
    Some(VerifiedAnswer {
        body: answer,
        evidence,
    })
}
