//! The websocket listener must not open without a bearer credential.

use super::*;
use std::error::Error;

#[tokio::test]
async fn unauthenticated_policy_refuses_to_bind_even_on_loopback() -> Result<(), Box<dyn Error>> {
    // Loopback is not a credential: any local process can reach the port, and
    // this transport exposes `process/spawn` and `fs/*`. The default policy
    // carries no credential, so the acceptor must fail before binding.
    let (transport_event_tx, _events) = mpsc::channel(CHANNEL_CAPACITY);
    let error = start_websocket_acceptor(
        "127.0.0.1:0".parse()?,
        transport_event_tx,
        CancellationToken::new(),
        WebsocketAuthPolicy::default(),
        WebSocketCompression::Plain,
    )
    .await
    .expect_err("an unauthenticated websocket listener must not start");

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    let message = error.to_string();
    assert!(
        message.contains("refusing to start websocket listener")
            && message.contains("--ws-auth capability-token"),
        "unexpected error: {message}"
    );
    Ok(())
}
