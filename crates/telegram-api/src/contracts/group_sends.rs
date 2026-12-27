//! Direct, generation-bound personal supergroup text operations.

use serde::{Deserialize, Serialize};

/// One confirmed action. The draft must never enter diagnostics or persistent storage.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSendRequest {
    pub operation_id: String,
    pub expected_generation: String,
    pub expected_revision: u64,
    pub expected_telegram_user_id: String,
    pub group_ref: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "reply"
    )]
    pub reply_to_message_id: Option<i32>,
    pub text: String,
}

// An explicitly malformed parent (including null) may never become a root.
fn reply<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
    i32::deserialize(d).map(Some)
}

/// Owner consent, independent of recording, read and generic send grants.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSendGrant {
    pub generation: String,
    pub revision: u64,
    pub group_refs: Vec<String>,
}

/// An explicit, conditional replacement. An empty list revokes access.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceGroupSendGrant {
    pub generation: String,
    pub expected_revision: u64,
    pub group_refs: Vec<String>,
}

/// Account identity and effective policy disclosed only after owner consent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSendContext {
    pub telegram_user_id: String,
    pub generation: String,
    pub revision: u64,
    pub group_refs: Vec<String>,
}

/// Telegram acknowledgement. This does not prove capture or ride recognition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSendReceipt {
    pub operation_id: String,
    pub delivery: String,
    pub group_ref: String,
    pub message_id: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<i32>,
    pub date: String,
}

/// Stored refusal or indeterminate outcome. The submitted draft is never returned.
#[derive(Deserialize, Serialize)]
pub struct GroupSendError {
    pub operation_id: String,
    pub error: GroupSendFailure,
}

/// Safe operation error details.
#[derive(Deserialize, Serialize)]
pub struct GroupSendFailure {
    pub code: String,
    pub delivery: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}
