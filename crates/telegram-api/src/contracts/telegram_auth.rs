//! Native handoff inputs. Secret-bearing requests deliberately have no debug representation.

use super::ReplaceGroupSendGrant;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    SignIn,
    Connect,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Transaction {
    pub purpose: Purpose,
    pub scope: String,
    pub redirect_uri: String,
    pub state: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    #[serde(default, deserialize_with = "present")]
    pub expected_telegram_user_id: Option<String>,
}

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub approve: bool,
    #[serde(default, deserialize_with = "grant_object")]
    pub grant: Option<ReplaceGroupSendGrant>,
}

fn grant_object<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ReplaceGroupSendGrant>, D::Error> {
    use serde::de::value::MapAccessDeserializer;
    use serde::de::{MapAccess, Visitor};
    struct Grant;
    impl<'de> Visitor<'de> for Grant {
        type Value = ReplaceGroupSendGrant;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a named group grant")
        }
        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            ReplaceGroupSendGrant::deserialize(MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Grant).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exchange {
    pub grant_type: String,
    pub code: Option<String>,
    pub code_verifier: Option<String>,
    pub redirect_uri: Option<String>,
    pub refresh_token: Option<String>,
    pub telegram_user_id: Option<String>,
    pub session_binding: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EligibilityRequest {
    pub telegram_user_id: String,
    #[serde(default, deserialize_with = "present")]
    pub session_binding: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub joined_groups_consent: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JoinIntentRequest {
    pub telegram_user_id: String,
    pub session_binding: String,
    pub operation_id: String,
    pub state: String,
    pub redirect_uri: String,
    pub group_refs: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JoinStatusRequest {
    pub telegram_user_id: String,
    pub session_binding: String,
    pub operation_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JoinReview {
    pub intent: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JoinDecision {
    pub confirmation: String,
    pub approve: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EligibilityStatus {
    Eligible,
    None,
    Unknown,
    ConnectionRequired,
}

#[derive(Serialize)]
pub(crate) struct WriterEligibility {
    pub status: EligibilityStatus,
    pub group_refs: Vec<String>,
    pub complete: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MembershipStatus {
    Ok,
    ConnectionRequired,
}

#[derive(Serialize)]
pub(crate) struct GroupMemberships {
    pub status: MembershipStatus,
    pub complete: bool,
    pub groups: Vec<MembershipRow>,
}

#[derive(Serialize)]
pub(crate) struct MembershipRow {
    pub group_ref: String,
    pub membership: Membership,
    pub join_action: JoinAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<MembershipReason>,
}

#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Membership {
    Member,
    NotMember,
    Unavailable,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JoinAction {
    Manual,
    None,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MembershipReason {
    UnresolvedPeer,
    TargetMismatch,
    AccessDenied,
    Inconclusive,
    UpstreamUnavailable,
    Timeout,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Revoke {
    pub token: String,
}
