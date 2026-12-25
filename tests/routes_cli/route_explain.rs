//! User-facing named-route catalog and dry-run contract against a fake local provider.
use super::*;
use axum::{
    http::{header, StatusCode},
    response::IntoResponse,
};
use std::sync::Mutex;

#[tokio::test]
async fn live_shape_preview_catalog_and_priority_match_dispatch_without_spending() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/chat/completions", post(move |Json(body): Json<Value>| async move {
        let model = body["model"].as_str().unwrap().to_owned();
        seen.lock().unwrap().push(model.clone());
        if model == "first-model" && body["messages"][0]["content"] == "refuse" {
            return (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "90")], "mock").into_response();
        }
        Json(json!({"model":model,"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}})).into_response()
    }));
    let provider = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = folder();
    let path = dir.path().join("manifest");
    let state = dir.path().join("state");
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let origin = format!("http://127.0.0.1:{port}");
    let manifest = json!({"port":port,"state":state,
        "accounts":[
            {"id":"private-primary-account","api":"local","base_url":format!("http://{upstream}/v1"),"daily":8,"rpm":8},
            {"id":"private-fallback-account","api":"local","base_url":format!("http://{upstream}/v1"),"daily":8,"rpm":8}],
        "routes":[
            {"id":"work","access":"local","strategy":"priority","max_attempts":2,
             "targets":[
              {"account":"private-primary-account","model":"first-model","max_tokens":64,"max_input_bytes":512},
              {"account":"private-fallback-account","model":"second-model","max_tokens":1024,"tools":true,"stream":true}]},
            {"id":"opt-in","access":"unpriced","targets":[{"account":"private-fallback-account","model":"second-model","max_tokens":1024}]}]});
    save(&path, &manifest.to_string());
    routes("init", &path, &[], true).await;
    let original = fs::read(&state).unwrap();
    let mut router = start_router(&path, port).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let get = |path: &str| http.get(format!("{origin}{path}")).bearer_auth(KEY);
    let explain = |body: Value| {
        http.post(format!("{origin}/v1/routes/explain"))
            .bearer_auth(KEY)
            .json(&body)
    };
    let preview = |body: Value| async {
        let response = explain(body).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        response.json::<Value>().await.unwrap()
    };

    // Public catalog exposes actual flat aliases and conservative capabilities,
    // without internal connection identifiers, credentials or endpoint URLs.
    let combos = get("/v1/combos")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(combos["object"], "list");
    assert_eq!(combos["data"][0]["name"], "work");
    assert_eq!(combos["data"][0]["strategy"], "priority");
    assert_eq!(
        combos["data"][0]["models"][0],
        json!({"kind":"model","model":"first-model","accountPinned":true,"supportsVision":false})
    );
    assert_eq!(
        combos["data"][0]["capabilities"],
        json!({"multimodal":false,"reasoning":false,"caching":false})
    );
    assert_eq!(combos["data"][0]["rr"]["tools"], false);
    assert_eq!(combos["data"][1]["rr"]["available"], false);
    let public = combos.to_string();
    for forbidden in [
        "private-primary-account",
        "private-fallback-account",
        KEY,
        &upstream.to_string(),
    ] {
        assert!(!public.contains(forbidden));
    }
    let models = get("/v1/models")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let model = get("/v1/models/work")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(models["data"], json!([model]));
    assert_eq!(get("/v1/models/opt-in").send().await.unwrap().status(), 404);

    let small = preview(json!({"model":"work","max_tokens":16,"input_bytes":128})).await;
    assert_eq!(small["source"], "live");
    assert_eq!(small["reservation"], false);
    assert_eq!(small["sequence"], 0);
    assert_eq!(small["selected"]["model"], "first-model");
    assert_eq!(small["requirements"]["input_bytes"], 128);
    for (body, blocked) in [
        (json!({"model":"work","max_tokens":65}), "output_limit"),
        (
            json!({"model":"work","max_tokens":16,"input_bytes":513}),
            "input_limit",
        ),
        (
            json!({"model":"work","max_tokens":16,"stream":true}),
            "stream_unsupported",
        ),
        (
            json!({"model":"work","max_tokens":16,"tools":true}),
            "tools_unsupported",
        ),
    ] {
        let result = preview(body).await;
        assert_eq!(result["selected"]["model"], "second-model");
        let candidates = result["candidates"].as_array().unwrap();
        assert_eq!(
            candidates
                .iter()
                .find(|c| c["model"] == "first-model")
                .unwrap()["blocked"],
            blocked
        );
    }
    assert!(preview(json!({"model":"opt-in"})).await["selected"].is_null());

    for body in [
        json!({"model":"work","messages":[{"role":"user","content":"private-should-not-echo"}]}),
        json!({"model":"work","allow_unpriced":true}),
        json!({"model":"work","provider":"other"}),
        json!({"model":"work","max_tokens":0}),
        json!({"model":"work","input_bytes":0}),
        json!({"model":"work","temperature":3}),
        json!({"model":"work","tools":[]}),
    ] {
        let response = explain(body).send().await.unwrap();
        assert_eq!(response.status(), 400);
        assert!(!response
            .text()
            .await
            .unwrap()
            .contains("private-should-not-echo"));
    }
    assert_eq!(
        explain(json!({"model":"missing"}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        http.post(format!("{origin}/v1/routes/explain"))
            .json(&json!({"model":"work"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        http.post(format!("{origin}/v1/routes/explain"))
            .bearer_auth(KEY)
            .header("content-type", "application/json")
            .body("x".repeat(4097))
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    // The browser exception is restricted to this metadata endpoint at the
    // exact loopback origin, with a matching Host and the existing bearer key.
    let shaped = json!({"model":"work","max_tokens":16});
    assert_eq!(
        explain(shaped.clone())
            .header("origin", &origin)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        explain(shaped.clone())
            .header("origin", "https://elsewhere.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        explain(shaped.clone())
            .header("origin", &origin)
            .header("origin", &origin)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        explain(shaped)
            .header("origin", &origin)
            .header("host", "elsewhere.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let chat_body = |prompt: &str| json!({"model":"work","messages":[{"role":"user","content":prompt}],"max_tokens":16});
    let chat = |prompt: &str| {
        http.post(format!("{origin}/v1/chat/completions"))
            .bearer_auth(KEY)
            .json(&chat_body(prompt))
    };
    assert_eq!(
        chat("forbidden")
            .header("origin", &origin)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        http.post(format!("{origin}/v1/routes/explain?foo=bar"))
            .bearer_auth(KEY)
            .json(&json!({"model":"work"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        get("/v1/combos")
            .header("origin", &origin)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(fs::read(&state).unwrap(), original);
    assert!(calls.lock().unwrap().is_empty());

    // Equal priority means strict manifest order, not balanced recency.
    for _ in 0..2 {
        let result = chat("normal")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(result["rr"]["requested_model"], "first-model");
    }
    // Only a definite upstream refusal permits the next eligible account.
    let result = chat("refuse")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["rr"]["requested_model"], "second-model");
    assert_eq!(result["rr"]["attempts"], 2);
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["first-model", "first-model", "first-model", "second-model"]
    );
    let after = preview(json!({"model":"work","max_tokens":16})).await;
    assert_eq!(after["selected"]["model"], "second-model");
    assert_eq!(after["sequence"], 4);
    let primary = after["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["model"] == "first-model")
        .unwrap();
    assert_eq!(primary["blocked"], "cooldown");
    assert_eq!(primary["daily_left"], 5);
    assert_eq!(calls.lock().unwrap().len(), 4);
    router.kill().await.unwrap();
    provider.abort();
}
