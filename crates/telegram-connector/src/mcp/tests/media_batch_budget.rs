//! get_messages_media_batch: payload cap and rate-limit charging/refunds.

use super::media_batch_fixtures::{
    media_batch, no_media, not_found, ok_outcome, request, summary_of,
};
use crate::config::MIN_IMAGE_BASE64_BYTES;
use crate::error::Error;
use crate::mcp::server::McpServer;
use crate::mcp::tools::GetMessageMediaResponse;
use crate::rate_limiter::MockRateLimiterTrait;
use crate::telegram::MockTelegramClientTrait;
use crate::telegram::types::MediaBatch;
use crate::test_helpers::permissive_limiter;
use mockall::predicate::eq;
use rmcp::handler::server::common::RequestId;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{ContentBlock, NumberOrString};
use std::sync::Arc;

#[tokio::test]
async fn channel_level_failure_refunds_all_but_one_token() {
    // A whole-call failure still performed a channel resolution and a fetch
    // RPC before it failed, so it is not free: exactly 1 token stays charged
    // (the same cost get_messages_batch charges for that resolve+fetch
    // shape), and everything else comes back.
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(|_, _, _| Err(Error::InvalidInput("Channel not found: nope".to_string())));

    let mut limiter = MockRateLimiterTrait::new();
    // 4 requested x default cost 3 = 12 acquired up front.
    limiter
        .expect_acquire()
        .with(eq(12))
        .times(1)
        .returning(|_| Ok(()));
    // 12 - 1 = 11 refunded; 1 token stays charged for the attempted call.
    limiter
        .expect_refund()
        .with(eq(11))
        .times(1)
        .return_const(());

    let server = McpServer::new(Arc::new(client), Arc::new(limiter));
    let result = server
        .get_messages_media_batch(
            Parameters(request("nope", vec![10, 11, 12, 13])),
            RequestId(NumberOrString::Number(1)),
        )
        .await;

    assert!(
        result.is_err(),
        "a channel-level failure must still fail the call"
    );
}

// Leave exactly the minimum allowance after one unchanged JPEG. Use small
// images for ordering and refunds so resizes don't tie up both shared workers.
fn photos_with_room_for_two(ids: impl IntoIterator<Item = i32>, side: u32) -> (MediaBatch, u64) {
    let batch = media_batch(
        ids.into_iter()
            .map(|id| ok_outcome(id, side, side))
            .collect(),
    );
    let first = batch.outcomes[0].result.as_ref().expect("fixture photo");
    let encoded = base64::encoded_len(first.bytes.len(), true).expect("small JPEG");
    (batch, (encoded + MIN_IMAGE_BASE64_BYTES) as u64)
}

#[tokio::test]
async fn payload_cap_downscales_then_reports_cap_reached() {
    const SIDE: u32 = 384;
    let (batch, cap) = photos_with_room_for_two(10..=12, SIDE);
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(move |_, _, _| Ok(batch));

    let server = McpServer::new(Arc::new(client), Arc::new(permissive_limiter()))
        .with_media_batch_max_total_bytes(cap);
    let mut request = request("news", vec![10, 11, 12]);
    request.max_dimension = Some(SIDE);
    let result = server
        .get_messages_media_batch(Parameters(request), RequestId(NumberOrString::Number(1)))
        .await
        .expect("hitting the cap is not an error");

    let [
        ContentBlock::Image(first),
        _,
        ContentBlock::Image(second),
        ContentBlock::Text(metadata),
        _,
    ] = &result.content[..]
    else {
        panic!("expected two image/metadata pairs and the summary");
    };
    let photo: GetMessageMediaResponse =
        serde_json::from_str(&metadata.text).expect("image metadata");
    assert_eq!(photo.message_id, 11);
    assert_eq!(first.data.len() + MIN_IMAGE_BASE64_BYTES, cap as usize);
    assert!(photo.returned_width < SIDE);
    assert!(second.data.len() <= MIN_IMAGE_BASE64_BYTES);

    let summary = summary_of(&result.content);
    assert_eq!(
        summary.total_base64_bytes,
        first.data.len() + second.data.len()
    );
    assert!(summary.total_base64_bytes as u64 <= cap);
    assert_eq!(summary.max_total_bytes, cap);
    assert_eq!(summary.returned, 2);
    assert_eq!(summary.failed.len(), 1);
    assert_eq!(summary.failed[0].id, 12);
    assert_eq!(summary.failed[0].reason, "payload_cap_reached");
}

#[tokio::test]
async fn cap_reached_ids_are_reported_in_request_order() {
    let (batch, cap) = photos_with_room_for_two([10, 11, 15, 12, 14, 13], 64);
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(move |_, _, _| Ok(batch));

    let server = McpServer::new(Arc::new(client), Arc::new(permissive_limiter()))
        .with_media_batch_max_total_bytes(cap);
    let result = server
        .get_messages_media_batch(
            Parameters(request("news", vec![10, 11, 15, 12, 14, 13])),
            RequestId(NumberOrString::Number(1)),
        )
        .await
        .expect("tool should succeed");

    let summary = summary_of(&result.content);
    let capped: Vec<i64> = summary
        .failed
        .iter()
        .filter(|f| f.reason == "payload_cap_reached")
        .map(|f| f.id)
        .collect();
    assert_eq!(
        capped,
        vec![15, 12, 14, 13],
        "cap failures must be exactly these ids, in request order"
    );
}

#[tokio::test]
async fn payload_cap_drops_refund_their_cost() {
    let (batch, cap) = photos_with_room_for_two(10..=15, 64);
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(move |_, _, _| Ok(batch));

    let mut limiter = MockRateLimiterTrait::new();
    // 6 requested x default cost 3 = 18 acquired up front.
    limiter
        .expect_acquire()
        .with(eq(18))
        .times(1)
        .returning(|_| Ok(()));
    // 4 ids dropped by the payload cap (12-15) x 3 = 12 refunded.
    limiter
        .expect_refund()
        .with(eq(12))
        .times(1)
        .return_const(());

    let server =
        McpServer::new(Arc::new(client), Arc::new(limiter)).with_media_batch_max_total_bytes(cap);
    let result = server
        .get_messages_media_batch(
            Parameters(request("news", vec![10, 11, 12, 13, 14, 15])),
            RequestId(NumberOrString::Number(1)),
        )
        .await
        .expect("hitting the cap is not an error");

    assert_eq!(summary_of(&result.content).returned, 2);
}

#[tokio::test]
async fn a_generous_cap_returns_every_image() {
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(|_, _, _| {
            Ok(media_batch(vec![
                ok_outcome(10, 200, 100),
                ok_outcome(11, 200, 100),
            ]))
        });

    let server = McpServer::new(Arc::new(client), Arc::new(permissive_limiter()))
        .with_media_batch_max_total_bytes(8 * 1024 * 1024);
    let result = server
        .get_messages_media_batch(
            Parameters(request("news", vec![10, 11])),
            RequestId(NumberOrString::Number(1)),
        )
        .await
        .expect("tool should succeed");

    let summary = summary_of(&result.content);
    assert_eq!(summary.returned, 2);
    assert!(summary.failed.is_empty());
}

#[tokio::test]
async fn charges_for_every_requested_id_then_refunds_the_failures() {
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(|_, _, _| {
            Ok(media_batch(vec![
                ok_outcome(10, 80, 80),
                no_media(11),
                ok_outcome(12, 80, 80),
                not_found(13),
                ok_outcome(14, 80, 80),
            ]))
        });

    let mut limiter = MockRateLimiterTrait::new();
    // 5 requested x default cost 3 = 15 acquired up front.
    limiter
        .expect_acquire()
        .with(eq(15))
        .times(1)
        .returning(|_| Ok(()));
    // 2 produced nothing x 3 = 6 refunded.
    limiter
        .expect_refund()
        .with(eq(6))
        .times(1)
        .return_const(());

    let server = McpServer::new(Arc::new(client), Arc::new(limiter));
    let result = server
        .get_messages_media_batch(
            Parameters(request("news", vec![10, 11, 12, 13, 14])),
            RequestId(NumberOrString::Number(1)),
        )
        .await
        .expect("tool should succeed");

    assert_eq!(summary_of(&result.content).returned, 3);
}

#[tokio::test]
async fn a_fully_successful_batch_refunds_nothing() {
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(|_, _, _| {
            Ok(media_batch(vec![
                ok_outcome(10, 80, 80),
                ok_outcome(11, 80, 80),
            ]))
        });

    let mut limiter = MockRateLimiterTrait::new();
    limiter
        .expect_acquire()
        .with(eq(6))
        .times(1)
        .returning(|_| Ok(()));
    limiter
        .expect_refund()
        .with(eq(0))
        .times(1)
        .return_const(());

    let server = McpServer::new(Arc::new(client), Arc::new(limiter));
    let result = server
        .get_messages_media_batch(
            Parameters(request("news", vec![10, 11])),
            RequestId(NumberOrString::Number(1)),
        )
        .await;

    assert!(result.is_ok());
}

#[tokio::test]
async fn a_rejected_acquire_performs_no_download() {
    let mut client = MockTelegramClientTrait::new();
    client.expect_download_messages_media_pipeline().never();

    let mut limiter = MockRateLimiterTrait::new();
    limiter.expect_acquire().returning(|_| {
        Err(Error::RateLimit {
            retry_after_seconds: 4,
            detail: ": requested 30 tokens, 12.00 available".to_string(),
        })
    });
    limiter.expect_refund().never();

    let server = McpServer::new(Arc::new(client), Arc::new(limiter));
    let result = server
        .get_messages_media_batch(
            Parameters(request("news", (1..=10).collect())),
            RequestId(NumberOrString::Number(1)),
        )
        .await;

    let err = result.expect_err("an unaffordable batch must be refused before any work");
    assert!(
        err.contains("retry after 4 seconds"),
        "the rate-limit error must carry the wait hint: {err}"
    );
}

#[test]
fn rate_limit_errors_carry_a_retry_hint() {
    // Pre-existing behaviour (src/error.rs). Pinned here because batch callers
    // are the ones most likely to hit the limiter and need a precise wait.
    let error = Error::RateLimit {
        retry_after_seconds: 7,
        detail: ": requested 30 tokens, 9.00 available".to_string(),
    };
    assert_eq!(
        error.to_string(),
        "rate limit exceeded: requested 30 tokens, 9.00 available, retry after 7 seconds"
    );
}

#[tokio::test]
async fn an_enormous_media_cost_refunds_without_overflowing() {
    // Every id fails, so the refund multiplies the cost by the full request
    // size. With an unchecked `*` this panics in debug builds.
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_messages_media_pipeline()
        .return_once(|_, _, _| {
            Ok(media_batch(vec![
                not_found(10),
                not_found(11),
                not_found(12),
            ]))
        });

    let mut limiter = MockRateLimiterTrait::new();
    limiter.expect_acquire().times(1).returning(|_| Ok(()));
    limiter.expect_refund().times(1).return_const(());

    let server =
        McpServer::new(Arc::new(client), Arc::new(limiter)).with_media_download_cost(u32::MAX / 2);

    let result = server
        .get_messages_media_batch(
            Parameters(request("chan", vec![10, 11, 12])),
            RequestId(NumberOrString::Number(1)),
        )
        .await;

    assert!(
        result.is_ok(),
        "a huge configured cost must not panic the call"
    );
}
