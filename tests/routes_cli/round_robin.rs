//! Real binary, two aliases sharing accounts, and a disposable loopback provider.
use super::*;
use axum::{
    http::{header, StatusCode},
    response::IntoResponse,
};
use std::sync::Mutex;

#[tokio::test]
async fn round_robin_rotates_only_durable_debits_per_alias_across_restart() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/chat/completions", post(move |Json(body): Json<Value>| async move {
        let model = body["model"].as_str().unwrap().to_owned();
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        seen.lock().unwrap().push(model.clone());
        if model == "a-model" && prompt == "refuse" {
            return (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "90")], "mock refusal").into_response();
        }
        if prompt == "uncertain" {
            return (StatusCode::SERVICE_UNAVAILABLE, "mock outcome uncertain").into_response();
        }
        Json(json!({"model":model,"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}})).into_response()
    }));
    let provider = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = folder();
    let file = dir.path().join("manifest");
    let state = dir.path().join("state");
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let origin = format!("http://127.0.0.1:{port}");
    let accounts: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|id| {
            json!({"id":id,"api":"local",
        "base_url":format!("http://{upstream}/v1"),"daily":20,"rpm":20})
        })
        .collect();
    let targets: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|id| {
            json!({"account":id,"model":format!("{id}-model"),
        "max_tokens":1024,"tools":id!=&"a"})
        })
        .collect();
    save(&file,&json!({"port":port,"state":state,"accounts":accounts,"routes":[
        {"id":"alpha","access":"local","strategy":"round-robin","max_attempts":2,"targets":targets},
        {"id":"beta","access":"local","strategy":"round-robin","max_attempts":2,"targets":targets},
        {"id":"opt-in","access":"unpriced","strategy":"round-robin","max_attempts":2,"targets":targets}
    ]}).to_string());
    routes("init", &file, &[], true).await;
    // This is the original RR1 body shape with no rotation data.
    let pristine = fs::read(&state).unwrap();
    assert_eq!(
        &pristine[69..],
        br#"{"sequence":0,"updated":0,"accounts":{}}"#
    );
    let mut router = start_router(&file, port).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let shape = |route: &str, tools: bool| {
        http.post(format!("{origin}/v1/routes/explain"))
            .bearer_auth(KEY)
            .json(&json!({"model":route,"max_tokens":16,"tools":tools}))
    };
    let preview = |route: &str, tools: bool| {
        let request = shape(route, tools);
        async move {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 200);
            response.json::<Value>().await.unwrap()
        }
    };
    let chat = |route: &str, prompt: &str| {
        http.post(format!("{origin}/v1/chat/completions")).bearer_auth(KEY)
        .json(&json!({"model":route,"messages":[{"role":"user","content":prompt}],"max_tokens":16}))
    };
    let ask = |route: &str, prompt: &str| {
        let request = chat(route, prompt);
        async move {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 200);
            response.json::<Value>().await.unwrap()
        }
    };

    // Repeated explain, including a shape ineligible for the first member,
    // cannot advance the cursor or spend an attempt.
    for _ in 0..3 {
        let result = preview("alpha", false).await;
        assert_eq!(result["selected"]["model"], "a-model");
        assert_eq!(result["round_robin"], json!({}));
        assert_eq!(preview("alpha", true).await["selected"]["model"], "b-model");
    }
    assert_eq!(preview("beta", false).await["selected"]["model"], "a-model");
    assert!(preview("opt-in", false).await["selected"].is_null());
    assert_eq!(
        chat("opt-in", "blocked").send().await.unwrap().status(),
        503
    );
    assert_eq!(fs::read(&state).unwrap(), pristine);
    assert!(calls.lock().unwrap().is_empty());

    // Both aliases start at a despite sharing the same account's last-used
    // history. A different alias's dispatch cannot change our cursor.
    for (route, model) in [
        ("alpha", "a-model"),
        ("beta", "a-model"),
        ("alpha", "b-model"),
        ("beta", "b-model"),
    ] {
        let response = ask(route, "normal").await;
        assert_eq!(response["rr"]["requested_model"], model);
        assert_eq!(response["rr"]["attempts"], 1);
    }
    let next = preview("alpha", false).await;
    assert_eq!(next["selected"]["model"], "c-model");
    assert_eq!(
        next["round_robin"]["0"],
        json!({"account":"b","model":"b-model","attempt":3})
    );
    assert_eq!(
        preview("beta", false).await["round_robin"]["0"]["attempt"],
        4
    );

    let durable = fs::read(&state).unwrap();
    let body: Value = serde_json::from_slice(&durable[69..]).unwrap();
    assert_eq!(body["sequence"], 4);
    assert_eq!(body["round_robin"]["alpha"]["0"]["attempt"], 3);
    assert_eq!(body["round_robin"]["beta"]["0"]["attempt"], 4);
    assert!(body["round_robin"]["opt-in"].is_null());
    router.kill().await.unwrap();
    let detached: Value = serde_json::from_str(&routes("status", &file, &[], true).await).unwrap();
    assert_eq!(detached["source"], "disk");
    assert_eq!(detached["routes"][0]["selected"]["model"], "c-model");
    assert_eq!(fs::read(&state).unwrap(), durable);

    // A restart does not reset either independent cursor.
    let mut router = start_router(&file, port).await;
    assert_eq!(
        ask("alpha", "normal").await["rr"]["requested_model"],
        "c-model"
    );
    assert_eq!(
        ask("beta", "normal").await["rr"]["requested_model"],
        "c-model"
    );
    // Definite upstream refusal consumes a's debit and advances to b. Its
    // successful fallback consumes another position. Neither refunds usage.
    let response = ask("alpha", "refuse").await;
    assert_eq!(response["rr"]["requested_model"], "b-model");
    assert_eq!(response["rr"]["attempts"], 2);
    let after = preview("alpha", false).await;
    assert_eq!(after["sequence"], 8);
    assert_eq!(after["round_robin"]["0"]["attempt"], 8);
    assert_eq!(after["selected"]["model"], "c-model");
    let a = after["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["account"] == "a")
        .unwrap();
    assert_eq!(a["blocked"], "cooldown");
    assert_eq!(a["daily_left"], 17);

    // An ambiguous outcome consumes c's position but cannot replay the
    // original POST to b. The next independently submitted request would
    // skip pending c and cooldown a. That does not unblock c.
    let failure = chat("alpha", "uncertain").send().await.unwrap();
    assert_eq!(failure.status(), 502);
    assert_eq!(failure.headers()["x-rr-stage"], "pending");
    assert_eq!(calls.lock().unwrap().len(), 9);
    let after = preview("alpha", false).await;
    assert_eq!(after["sequence"], 9);
    assert_eq!(after["round_robin"]["0"]["attempt"], 9);
    assert_eq!(after["selected"]["model"], "b-model");
    let c = after["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["account"] == "c")
        .unwrap();
    assert_eq!(c["pending"], 9);
    assert_eq!(c["pending_state"], "review");
    assert_eq!(c["daily_left"], 17);
    assert_eq!(
        preview("beta", false).await["round_robin"]["0"]["attempt"],
        6
    );
    let recovery = fs::read(&state).unwrap();
    router.kill().await.unwrap();
    let mut restarted = start_router(&file, port).await;
    let after = preview("alpha", false).await;
    assert_eq!(after["round_robin"]["0"]["attempt"], 9);
    assert_eq!(after["selected"]["model"], "b-model");
    assert_eq!(
        after["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["account"] == "c")
            .unwrap()["pending"],
        9
    );
    assert_eq!(fs::read(&state).unwrap(), recovery);
    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            "a-model", "a-model", "b-model", "b-model", "c-model", "c-model", "a-model", "b-model",
            "c-model"
        ]
    );
    restarted.kill().await.unwrap();
    provider.abort();
}
