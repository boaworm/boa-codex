//! Verify bounded chat discovery, account eligibility, and partial estimate handling.

use super::super::client::tests::live;
use super::*;
use pretty_assertions::assert_eq;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;

#[tokio::test]
async fn incomplete_chat_batches_retain_available_estimates_without_inventing_zeroes() {
    let server = MockServer::start().await;
    let (_home, live) = live(&server, "enterprise_cbp_usage_based").await;
    Mock::given(method("POST")).and(path("/backend-api/wham/usage/thread_usage/query"))
        .respond_with(|request: &wiremock::Request| {
            let body: serde_json::Value = request.body_json().unwrap();
            let ids = body["thread_ids"].as_array().unwrap();
            if ids.len() > 1 || ids[0] == "incomplete" {
                ResponseTemplate::new(/*s*/ 503).set_body_json(json!({"detail": "Thread usage is temporarily unavailable."}))
            } else {
                ResponseTemplate::new(/*s*/ 200).set_body_json(json!({"threads": [{
                    "thread_id": ids[0], "estimated_usage_credits_micros": if ids[0] == "missing" { None } else { Some(1250000) },
                    "estimated_usage_usd_micros": null, "groups": null,
                }]}))
            }
        }).expect(/*r*/ 5).mount(&server).await;
    let session = live.session().await.unwrap();
    assert_eq!(
        estimates(session, &["available", "incomplete", "missing"])
            .await
            .unwrap(),
        vec![ThreadUsage {
            thread_id: "available".into(),
            estimated_usage_credits_micros: 1250000,
            estimated_usage_usd_micros: None,
            native_usage_usd_micros: None,
            groups: Vec::new(),
        }]
    );
}

#[tokio::test]
async fn unavailable_chat_batches_bound_requests_during_an_outage() {
    let server = MockServer::start().await;
    let (_home, live) = live(&server, "enterprise_cbp_usage_based").await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(/*s*/ 503))
        .expect(/*r*/ 15)
        .mount(&server)
        .await;
    let ids = (0..100).map(|i| format!("chat-{i}")).collect::<Vec<_>>();
    let ids = ids.iter().map(String::as_str).collect::<Vec<_>>();
    assert_eq!(
        estimates(live.session().await.unwrap(), &ids)
            .await
            .unwrap(),
        Vec::<ThreadUsage>::new()
    );
}
