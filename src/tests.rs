use super::*;
use serde_json::Value;
const MODEL: &str = "vendor/sample:free";
const CLIENT: &str = "test-client-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PROVIDER: &str = "test-provider-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn config() -> Config {
    Config {
        model: MODEL.into(),
        client: CLIENT.into(),
        provider: PROVIDER.into(),
        port: 20138,
        requests: 4,
    }
}

#[test]
fn explicit_configuration_is_required() {
    assert!(config().validate().is_ok());
    for value in [
        "",
        "free",
        "openrouter/free",
        "openrouter/auto:free",
        "paid/name",
        "x/a:free?other",
        "x/a/b:free",
        "x/a:paid:free",
        " ./x:free",
    ] {
        assert!(Config {
            model: value.into(),
            ..config()
        }
        .validate()
        .is_err());
    }
    for value in ["", "x", "abcdefghijabcdefghijabcdefghij\n\n", PROVIDER] {
        assert!(Config {
            client: value.into(),
            ..config()
        }
        .validate()
        .is_err());
    }
    for n in [0, 257] {
        assert!(Config {
            requests: n,
            ..config()
        }
        .validate()
        .is_err());
    }
    assert!(Config {
        port: 0,
        ..config()
    }
    .validate()
    .is_err());
}

#[test]
fn reservation_boundaries() {
    for n in [0, 1, 2, 255, 256, u32::MAX] {
        for tokens in [0, 1, 4095, 4096, 4097, u32::MAX] {
            for flags in 0..8 {
                let exact = flags & 1 != 0;
                let priced = flags & 2 != 0;
                let halted = flags & 4 != 0;
                let accepted = n > 0 && (1..=4096).contains(&tokens) && exact && priced && !halted;
                assert_eq!(
                    policy::reserve(n, tokens, exact, priced, halted),
                    (accepted, n - u32::from(accepted))
                );
            }
        }
    }
}

fn row() -> Value {
    json!({"id":MODEL, "pricing":{"prompt":"0", "completion":0, "request":0.0},
          "architecture":{"input_modalities":["text"],"output_modalities":["text"]}})
}

fn body() -> Value {
    json!({"model":format!("openrouter/{MODEL}"),"stream":false,
           "messages":[{"role":"user","content":"hello"}],"max_tokens":32,
           "provider":{"allow_fallbacks":false,"max_price":{"prompt":0,"completion":0,"request":0}},
           "usage":{"include":true}})
}

fn answer() -> Value {
    json!({"model":MODEL, "choices":[{"index":0, "finish_reason":"stop",
            "message":{"role":"assistant","content":"MOCK_OK"}}],
           "usage":{"cost":0,"is_byok":false,"cost_details":{"upstream_inference_cost":"0.00"},
           "prompt_tokens":8,"completion_tokens":2,"total_tokens":10}})
}

#[test]
fn exact_prices_and_receipts() {
    let query = |price: &str| {
        let catalog = format!(
            r#"{{"data":[{{"id":"{MODEL}","pricing":{{"prompt":0,"completion":0,"extra":{price}}},"architecture":{{"input_modalities":["text"],"output_modalities":["text"]}}}}]}}"#
        );
        let receipt = answer()
            .to_string()
            .replace(r#""cost":0"#, &format!(r#""cost":{price}"#));
        let request = body()
            .to_string()
            .replace(r#""request":0"#, &format!(r#""request":{price}"#));
        (
            wire::quote(catalog.as_bytes(), MODEL).is_some(),
            wire::verified_answer(receipt.as_bytes(), MODEL, 32).is_some(),
            serde_json::from_str::<wire::Chat>(&request).is_ok(),
        )
    };
    for price in ["0", "0.000", r#""0""#, r#""0.00""#] {
        assert_eq!(query(price), (true, true, true), "{price}");
    }
    for price in [
        "true",
        "null",
        "1",
        "-0",
        "0.01",
        "1e-999",
        "0e0",
        "[]",
        r#""0.""#,
        r#""00""#,
        r#"" 0""#,
        r#""\u0030""#,
        r#""0.0\u0030""#,
        r#""0\n""#,
        r#""-0""#,
        r#""1e-999""#,
    ] {
        assert_eq!(query(price), (false, false, false), "{price}");
    }
}

#[cfg(unix)]
mod http;
#[cfg(unix)]
mod journal;

#[test]
fn require_unambiguous_direct_text_catalog() {
    let free = |rows: Value| {
        wire::quote(&serde_json::to_vec(&json!({"data":rows})).unwrap(), MODEL).is_some()
    };
    assert!(!free(json!([])));
    assert!(!free(json!([row(), row()])));
    for key in ["combo", "fallback", "fallbacks", "routes"] {
        let mut r = row();
        r[key] = Value::Null;
        assert!(!free(json!([r])));
    }
    for field in ["prompt", "completion"] {
        let mut r = row();
        r["pricing"].as_object_mut().unwrap().remove(field);
        assert!(!free(json!([r])));
    }
    for field in ["input_modalities", "output_modalities"] {
        let mut r = row();
        r["architecture"][field] = json!(["audio"]);
        assert!(!free(json!([r])));
    }
}

#[test]
fn only_a_complete_itemized_receipt_releases_text() {
    let ok =
        |a: &Value| wire::verified_answer(&serde_json::to_vec(a).unwrap(), MODEL, 32).is_some();
    assert!(ok(&answer()));
    for (path, value) in [
        ("/usage/cost_details", Value::Null),
        ("/usage/cost_details", json!({"fee":1})),
        ("/usage/is_byok", json!(true)),
        ("/usage/total_tokens", json!(9)),
        ("/usage/prompt_tokens", json!(u64::MAX)),
        ("/usage/completion_tokens", json!(0)),
        ("/choices/0/finish_reason", json!("length")),
        ("/choices/0/message/role", json!("user")),
        ("/choices/0/message/content", json!(" ")),
        ("/model", json!(format!("openrouter/{MODEL}"))),
    ] {
        let mut a = answer();
        *a.pointer_mut(path).unwrap() = value;
        assert!(!ok(&a), "{path}");
    }
    for key in [
        "cost",
        "is_byok",
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
    ] {
        let mut a = answer();
        a["usage"].as_object_mut().unwrap().remove(key);
        assert!(!ok(&a), "{key}");
    }
    let mut a = answer();
    a["cost"] = Value::Null;
    assert!(!ok(&a));
    a["cost"] = json!(0.000001);
    assert!(!ok(&a));
    let mut a = answer();
    a["choices"][0]["message"]["tool_calls"] = json!([{}]);
    assert!(!ok(&a));
    let mut a = answer();
    a["choices"][0]["error"] = json!({});
    assert!(!ok(&a));
    let mut a = answer();
    a["usage"]["completion_tokens"] = json!(33);
    a["usage"]["total_tokens"] = json!(41);
    assert!(!ok(&a));
}

#[test]
fn rust_and_rattle_policies_have_identical_signatures_and_bodies() {
    fn functions(source: &str, rattle: bool) -> std::collections::BTreeMap<&str, &str> {
        let mut found = std::collections::BTreeMap::new();
        for f in source.split("\npub fn ").skip(1) {
            let (decl, body) = f.split_once(if rattle { "\n{" } else { " {" }).unwrap();
            let signature = if rattle {
                decl.split_once("\n    ensures ").unwrap().0
            } else {
                decl
            };
            let implementation = body.split_once("\n}").unwrap().0;
            assert!(found.insert(signature, implementation).is_none());
        }
        found
    }
    let rust = functions(include_str!("policy.rs"), false);
    let mut rattle = functions(include_str!("../rattle/src/lib.rt"), true);
    // The cross-repository test compiles these directly from HK's policy module.
    let hk = [
        "shareable(",
        "cloud_allowed(",
        "eligible_route(",
        "local_refusal(",
        "quality_tier(",
    ];
    rattle.retain(|decl, _| !hk.iter().any(|name| decl.starts_with(name)));
    assert_eq!(rust.len(), 12);
    assert_eq!(rust, rattle);
}

#[test]
fn chat_receipt_with_an_inapplicable_aggregate_requires_zero_components() {
    let mut sample = answer();
    sample["usage"]["cost_details"] = json!({
        "upstream_inference_cost":null,
        "upstream_inference_prompt_cost":"0.00",
        "upstream_inference_completions_cost":0,
    });
    sample["usage"]["prompt_tokens_details"] = json!({"cached_tokens":3,"irrelevant":"other"});
    sample["usage"]["completion_tokens_details"] = json!({"reasoning_tokens":1});
    let check = |a: &Value| wire::verified_answer(&serde_json::to_vec(a).unwrap(), MODEL, 32);
    let verified = check(&sample).unwrap().into_json();
    assert_eq!(
        verified["usage"]["cost_details"],
        json!({
            "upstream_inference_prompt_cost":"0.00","upstream_inference_completions_cost":0,
        })
    );
    assert_eq!(
        verified["usage"]["prompt_tokens_details"],
        json!({"cached_tokens":3})
    );
    assert_eq!(
        verified["usage"]["completion_tokens_details"],
        json!({"reasoning_tokens":1})
    );
    for (path, value) in [
        ("/usage/cost", Value::Null),
        ("/usage/cost", json!("0.01")),
        ("/usage/is_byok", json!(true)),
        (
            "/usage/cost_details/upstream_inference_prompt_cost",
            json!(0.01),
        ),
        (
            "/usage/cost_details/upstream_inference_completions_cost",
            Value::Null,
        ),
        (
            "/usage/completion_tokens_details/reasoning_tokens",
            json!(3),
        ),
        ("/usage/prompt_tokens_details/cached_tokens", json!(9)),
    ] {
        let mut a = sample.clone();
        *a.pointer_mut(path).unwrap() = value;
        assert!(check(&a).is_none(), "{path}");
    }
    for key in [
        "upstream_inference_prompt_cost",
        "upstream_inference_completions_cost",
    ] {
        let mut a = sample.clone();
        a["usage"]["cost_details"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(check(&a).is_none(), "{key}");
    }
    for key in ["deferred_tools_details", "is_byok"] {
        let mut a = sample.clone();
        a["usage"][key] = json!({"turns":2});
        assert!(check(&a).is_none(), "{key}");
    }
    sample["usage"]["cost_details"]["extra"] = Value::Null;
    assert!(check(&sample).is_none());
}

#[test]
fn duplicate_charge_or_model_fields_are_not_ambiguous() {
    let catalog = json!({"data":[row()]}).to_string();
    for (old, new) in [
        (r#""prompt":"0""#, r#""prompt":"0","prompt":"0""#),
        (r#""request":0.0"#, r#""request":0,"request":0"#),
        (
            r#""id":"vendor/sample:free""#,
            r#""id":"vendor/sample:free","id":"vendor/sample:free""#,
        ),
    ] {
        let raw = catalog.replace(old, new);
        assert_ne!(catalog, raw);
        assert!(wire::quote(raw.as_bytes(), MODEL).is_none());
    }
    let raw = answer().to_string().replace(
        r#""upstream_inference_cost":"0.00""#,
        r#""upstream_inference_cost":null,"upstream_inference_cost":0"#,
    );
    assert!(wire::verified_answer(raw.as_bytes(), MODEL, 32).is_none());
}

#[test]
fn exact_u64_accounting_and_raw_charge_evidence_are_required() {
    let mut sample = answer();
    sample["usage"]["prompt_tokens"] = json!(u64::MAX - 2);
    sample["usage"]["total_tokens"] = json!(u64::MAX);
    let raw = sample.to_string();
    let accepts = |s: &str| wire::verified_answer(s.as_bytes(), MODEL, 32).is_some();
    assert!(accepts(&raw));
    for charge in [
        r#""cost":0,"cost":0"#,
        r#""cost":1e-999"#,
        r#""cost":"0.00\u0030""#,
    ] {
        let changed = raw.replace(r#""cost":0"#, charge);
        assert_ne!(raw, changed);
        assert!(!accepts(&changed));
    }
    sample["usage"]["prompt_tokens"] = json!(u64::MAX);
    sample["usage"]["total_tokens"] = json!(1);
    assert!(!accepts(&sample.to_string()));
}
