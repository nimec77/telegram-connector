use super::*;
use crate::contracts::ReplaceGroupSendGrant;
use crate::service::{AccountGeneration, HostedConfig};
use serde_json::json;
use std::sync::Arc;

fn success<T>(result: Result<T, ApiError>) -> T {
    result.unwrap_or_else(|err| panic!("unexpected error: {:?}", err.0))
}

async fn open(root: &std::path::Path) -> Arc<Hosted> {
    let mut config: HostedConfig = serde_json::from_value(json!({
        "data_root": root,
        "telegram":{"api_id":1, "api_hash":"fixture"},
        "registered_clients":["writer", "other"],
        "sending_enabled":true,
        "group_text_clients":{"writer":["supergroup:42"],"other":["supergroup:42"]}
    }))
    .expect("fixture settings");
    config.set_group_send_key(secrecy::SecretString::from("a".repeat(32)));
    let hosted = success(Hosted::open_direct(config).await);
    success(recover(&hosted).await);
    hosted
}

async fn grant(hosted: &Hosted, generation: &AccountGeneration, revision: u64) -> GroupSendGrant {
    hosted
        .store
        .replace_group_send_grant(
            generation,
            "writer",
            ReplaceGroupSendGrant {
                generation: generation.id().to_owned(),
                expected_revision: revision,
                group_refs: vec!["supergroup:42".into()],
            },
        )
        .await
        .expect("consent")
}

async fn authorize(hosted: &Hosted) -> (AccountGeneration, WriterTokens) {
    let pending = hosted.store.start_direct().await.expect("start");
    hosted
        .store
        .begin_verification(&pending, unix_now().expect("clock"))
        .await
        .expect("verify");
    let generation = hosted
        .store
        .activate_direct(&pending, 101, None)
        .await
        .expect("activate");
    let consent = grant(hosted, &generation, 0).await;
    let _guard = hosted.transition.lock().await;
    assert!(issue(hosted, "writer", "202", &consent).await.is_err());
    assert!(issue(hosted, "other", "101", &consent).await.is_err());
    let issued = success(issue(hosted, "writer", "101", &consent).await);
    (generation, issued)
}

#[tokio::test]
async fn persistent_login_survives_restart_but_not_telegram_revocation() {
    let root = tempfile::tempdir().expect("root");
    let hosted = open(root.path()).await;
    let (generation, _) = authorize(&hosted).await;
    let proof = success(bind_session(&hosted, "writer", generation.id()).await);
    assert!(verify(&hosted, &proof).await.is_err());
    drop(hosted);
    let hosted = open(root.path()).await;
    let check = async |outcome| {
        session_status(&hosted, "writer", "101", &proof, async |_, _, _| outcome).await
    };
    assert!(success(check(Ok(true)).await));
    assert!(check(Err(ApiError::new(ErrorCode::Timeout))).await.is_err());
    assert!(success(check(Ok(true)).await));
    assert!(!success(check(Ok(false)).await));
    assert!(!success(check(Ok(true)).await));
}

#[tokio::test]
async fn persistent_login_bindings_are_client_specific_but_revoked_together() {
    let root = tempfile::tempdir().expect("root");
    let hosted = open(root.path()).await;
    let (generation, writer) = authorize(&hosted).await;
    let bind = async |client: &str| success(bind_session(&hosted, client, generation.id()).await);
    let first = bind("writer").await;
    let other = bind("other").await;
    assert_eq!(first, bind("writer").await);
    assert_ne!(first, other);

    let inactive = async |client: &str, binding: &str| {
        let result = session_status(&hosted, client, "101", binding, async |_, _, _| {
            panic!("an unmatched binding must not contact Telegram")
        })
        .await;
        assert!(!success(result));
    };
    inactive("writer", &other).await;
    let status = async |client: &str, binding: &str, live: bool| {
        success(session_status(&hosted, client, "101", binding, async |_, _, _| Ok(live)).await)
    };
    assert!(status("other", &other, true).await);
    assert!(!status("writer", &first, false).await);
    inactive("writer", &first).await;
    inactive("other", &other).await;
    success(verify(&hosted, &writer.access_token).await);
}

#[tokio::test]
async fn persistent_login_unlink_wins_over_an_in_flight_lookup() {
    let root = tempfile::tempdir().expect("root");
    let hosted = open(root.path()).await;
    for result in [Ok(true), Err(ApiError::new(ErrorCode::UnavailableResource))] {
        let (generation, _) = authorize(&hosted).await;
        let proof = success(bind_session(&hosted, "writer", generation.id()).await);
        let status = session_status(
            &hosted,
            "writer",
            "101",
            &proof,
            async |hosted, subject, _| {
                let _transition = hosted
                    .transition
                    .try_lock()
                    .expect("lookup must allow unlink");
                hosted
                    .store
                    .retire(DIRECT_ISSUER, subject, unix_now()?)
                    .await?;
                result
            },
        )
        .await;
        assert!(!success(status));
    }
}

#[tokio::test]
async fn native_writer_concurrent_refresh_detects_replay_and_revokes_winner() {
    let root = tempfile::tempdir().expect("root");
    let hosted = open(root.path()).await;
    let (_, issued) = authorize(&hosted).await;
    assert!(
        refresh(&hosted, "other", &issued.refresh_token)
            .await
            .is_err()
    );
    let rotate = || refresh(&hosted, "writer", &issued.refresh_token);
    let (winner, loser) = match tokio::join!(rotate(), rotate()) {
        (Ok(issued), Err(error)) | (Err(error), Ok(issued)) => (issued, error),
        _ => panic!("exactly one exchange must succeed"),
    };
    assert_eq!(loser.0, ErrorCode::Unauthenticated);
    assert_ne!(winner.refresh_token, issued.refresh_token);
    assert!(
        refresh(&hosted, "writer", &winner.refresh_token)
            .await
            .is_err()
    );
    assert!(verify(&hosted, &winner.access_token).await.is_err());
}

async fn verify(hosted: &Hosted, token: &str) -> Result<VerifiedIdentity, ApiError> {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().expect("header"),
    );
    let (identity, _) = AccessProof::verify(hosted, &headers).await?;
    Ok(identity)
}

#[tokio::test]
async fn native_writer_rotation_is_narrow_digest_only_and_client_bound() {
    let root = tempfile::tempdir().expect("root");
    let hosted = open(root.path()).await;
    let (generation, issued) = authorize(&hosted).await;
    let identity = success(verify(&hosted, &issued.access_token).await);
    assert_eq!(identity.principal().subject(), "101");
    assert_eq!(
        identity.principal().issuer(),
        "urn:telegram-connector:direct:v1"
    );
    assert_eq!(identity.client_id(), "writer");
    assert_eq!(
        identity.scopes().iter().copied().collect::<Vec<_>>(),
        [Scope::GroupSend]
    );
    assert!(verify(&hosted, &issued.refresh_token).await.is_err());
    assert!(
        refresh(&hosted, "writer", &issued.access_token)
            .await
            .is_err()
    );
    let rotated = success(refresh(&hosted, "writer", &issued.refresh_token).await);
    assert_eq!(
        serde_json::to_value(&rotated).expect("writer reply"),
        json!({
            "scope":"telegram.group_send", "sending_enabled":true,
            "telegram_user_id":"101","group_refs":["supergroup:42"],
            "generation":generation.id(),"revision":1,
            "access_token":rotated.access_token,"token_type":"Bearer",
            "refresh_token":rotated.refresh_token,"expires_in":300,
        })
    );
    assert!(verify(&hosted, &issued.access_token).await.is_err());
    success(revoke(&hosted, "other", &rotated.refresh_token).await);
    success(verify(&hosted, &rotated.access_token).await);
    let db = std::fs::read(root.path().join("accounts.db")).expect("private database");
    for token in [
        &issued.access_token,
        &issued.refresh_token,
        &rotated.access_token,
        &rotated.refresh_token,
    ] {
        assert_eq!(token.len(), 43);
        assert!(
            !db.windows(token.len())
                .any(|bytes| bytes == token.as_bytes())
        );
    }
    for _ in 0..2 {
        success(revoke(&hosted, "writer", &rotated.access_token).await);
    }
    let (revoked, _) = hosted
        .store
        .load_group_send_grant(&generation, "writer")
        .await
        .expect("after revocation");
    assert!(revoked.group_refs.is_empty());
    assert_eq!(revoked.revision, 2);
    assert!(verify(&hosted, &rotated.access_token).await.is_err());
    assert!(
        refresh(&hosted, "writer", &rotated.refresh_token)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn native_writer_cannot_follow_a_revised_grant_or_relink() {
    let root = tempfile::tempdir().expect("root");
    let hosted = open(root.path()).await;
    let (generation, issued) = authorize(&hosted).await;
    let revised = grant(&hosted, &generation, 1).await;
    assert!(verify(&hosted, &issued.access_token).await.is_err());
    assert!(
        refresh(&hosted, "writer", &issued.refresh_token)
            .await
            .is_err()
    );
    let second = success(issue(&hosted, "writer", "101", &revised).await);
    hosted
        .store
        .retire(DIRECT_ISSUER, "101", unix_now().expect("clock"))
        .await
        .expect("unlink");
    let (_, relinked) = authorize(&hosted).await;
    assert!(verify(&hosted, &second.access_token).await.is_err());
    assert!(
        refresh(&hosted, "writer", &second.refresh_token)
            .await
            .is_err()
    );
    assert!(issue(&hosted, "writer", "101", &revised).await.is_err());
    success(verify(&hosted, &relinked.access_token).await);
}

#[tokio::test]
async fn native_writer_refresh_cannot_extend_absolute_expiry() {
    let root = tempfile::tempdir().expect("root");
    let hosted = open(root.path()).await;
    let (_, issued) = authorize(&hosted).await;
    let now = i64::try_from(unix_now().expect("clock")).expect("epoch");
    let db = hosted.store.db.lock().await;
    db.execute(
        "UPDATE native_writers SET issued_at=?1, expires_at=?2",
        params![now - 301, now + 90],
    )
    .await
    .expect("last minute");
    drop(db);
    assert!(verify(&hosted, &issued.access_token).await.is_err());
    let rotated = success(refresh(&hosted, "writer", &issued.refresh_token).await);
    assert!((1..=90).contains(&rotated.expires_in));
    let db = hosted.store.db.lock().await;
    db.execute(
        "UPDATE native_writers SET issued_at=?1, expires_at=?2",
        params![now - 10, now - 1],
    )
    .await
    .expect("expired");
    drop(db);
    assert!(verify(&hosted, &rotated.access_token).await.is_err());
    assert!(
        refresh(&hosted, "writer", &rotated.refresh_token)
            .await
            .is_err()
    );
    success(recover(&hosted).await);
    assert!(verify(&hosted, &rotated.access_token).await.is_err());
}
