//! boa-codex: a model that refuses images must not leave the session stuck.
//!
//! vLLM serving a text-only model answers a request that carries an image with a 400. The
//! image stays in history, so without handling every later request is refused as well.

use codex_core::TurnInputRequest;
use codex_protocol::protocol::EventMsg;
use codex_protocol::user_input::UserInput;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_response_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::sse_response;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use image::ImageBuffer;
use image::Rgba;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use wiremock::ResponseTemplate;

fn image_count(body: &Value) -> usize {
    body.to_string().matches("\"input_image\"").count()
}

fn answer(id: &str) -> ResponseTemplate {
    sse_response(sse(vec![
        ev_response_created(id),
        ev_assistant_message(&format!("msg-{id}"), "done"),
        ev_completed(id),
    ]))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_refusal_resends_without_images_and_stays_text_only() -> anyhow::Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    // The body vLLM sent on gh200-1 for qwen, word for word.
    let refusal = ResponseTemplate::new(400).set_body_json(json!({
        "error": {
            "message": "At most 0 image(s) may be provided in one prompt. (parameter=image)",
            "type": "BadRequestError",
            "param": "image",
            "code": 400,
        },
    }));
    let mock =
        mount_response_sequence(&server, vec![refusal, answer("resp-1"), answer("resp-2")]).await;
    let test = test_codex().build_with_auto_env(&server).await?;

    let image_dir = tempfile::tempdir()?;
    let image_path = image_dir.path().join("screenshot.png");
    ImageBuffer::from_pixel(8, 8, Rgba([20u8, 40, 60, 255])).save(&image_path)?;

    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![
            UserInput::Text {
                text: "look at this".to_string(),
                text_elements: Vec::new(),
            },
            UserInput::LocalImage {
                path: image_path,
                detail: None,
            },
        ]))
        .await?;
    wait_for_event(&test.codex, |event| match event {
        EventMsg::Warning(warning) => {
            warnings.push(warning.message.clone());
            false
        }
        EventMsg::Error(error) => {
            errors.push(error.message.clone());
            false
        }
        EventMsg::TurnComplete(_) => true,
        _ => false,
    })
    .await;

    assert_eq!(errors, Vec::<String>::new());
    assert_eq!(
        warnings
            .iter()
            .filter(|message| message.contains("does not accept images"))
            .count(),
        1,
        "warnings: {warnings:?}"
    );

    // A later turn must not bring the image back.
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "continue".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        image_count(&requests[0].body_json()),
        1,
        "the refused request"
    );
    assert_eq!(image_count(&requests[1].body_json()), 0, "the resend");
    assert_eq!(image_count(&requests[2].body_json()), 0, "the next turn");
    // The user's words survive; only the image is replaced.
    assert!(requests[1].body_json().to_string().contains("look at this"));
    Ok(())
}
