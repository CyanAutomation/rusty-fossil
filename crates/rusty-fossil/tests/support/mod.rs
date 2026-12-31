pub mod soyuz_simulator;

use base64::Engine as _;
use fossil_core::queue::{CloudflarePullResponse, CloudflareQueueMessage};
use std::sync::OnceLock;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Build a runtime queue delivery from the stable protocol fixture while
/// keeping its creation time inside the production retention window.
pub fn fresh_queue_message() -> CloudflareQueueMessage {
    static QUEUE_TIMESTAMP: OnceLock<(String, u64)> = OnceLock::new();
    let response: CloudflarePullResponse = serde_json::from_slice(include_bytes!(
        "../../../fossil-core/tests/fixtures/cloudflare-pull-v1.json"
    ))
    .expect("queue fixture is valid");
    let mut message = response
        .result
        .expect("queue fixture has a result")
        .messages
        .into_iter()
        .next()
        .expect("queue fixture has a message");
    let mut envelope = message
        .decode_envelope()
        .expect("queue fixture has a valid envelope");
    let (created_at, timestamp_ms) = QUEUE_TIMESTAMP.get_or_init(|| {
        let now = OffsetDateTime::now_utc();
        (
            now.format(&Rfc3339)
                .expect("current time formats as RFC3339"),
            u64::try_from(now.unix_timestamp_nanos() / 1_000_000)
                .expect("current time fits the Cloudflare timestamp range"),
        )
    });
    envelope.created_at = created_at.clone();
    message.timestamp_ms = Some(*timestamp_ms);
    message.body = base64::engine::general_purpose::STANDARD.encode(
        serde_json::to_vec(&envelope).expect("queue envelope serializes"),
    );
    message
}

#[test]
fn generated_runtime_queue_fixture_is_inside_its_retention_window() {
    let message = fresh_queue_message();
    let envelope = message.decode_envelope().unwrap();
    let redelivery = fresh_queue_message().decode_envelope().unwrap();
    let now_ms = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
    let now_ms = i64::try_from(now_ms).unwrap();

    assert!(!envelope.is_expired_at(now_ms));
    assert_eq!(envelope.created_at, redelivery.created_at);
    assert_eq!(
        message.timestamp_ms,
        Some(u64::try_from(envelope.created_at_unix_ms().unwrap()).unwrap())
    );
}
