use super::*;
use crate::service::RetiredGeneration;
use crate::service::telegram_auth::store::DIRECT_ISSUER;
use grammers_client::InvocationError;
use grammers_client::sender::RpcError;
use std::future;

async fn retired(store: &AccountStore) -> RetiredGeneration {
    let generation = store.start_direct().await.expect("reservation");
    store
        .begin_verification(&generation, 100)
        .await
        .expect("verification");
    std::fs::write(generation.session_file(), b"fixture").expect("temporary session");
    store
        .activate_direct(&generation, 101, None)
        .await
        .expect("owner");
    store
        .retire(DIRECT_ISSUER, "101", 100)
        .await
        .expect("unlink");
    store
        .pending_retirements()
        .await
        .unwrap()
        .pop()
        .expect("retired")
}

fn rpc(code: i32, name: &str, value: Option<u32>) -> InvocationError {
    InvocationError::Rpc(RpcError {
        code,
        name: name.into(),
        value,
        caused_by: None,
    })
}

async fn unexpected() -> Result<(), InvocationError> {
    panic!("unexpected logout")
}

#[tokio::test]
async fn flood_wait_and_backoff_survive_restart_until_revocation_is_confirmed() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path()).await.unwrap();
    let link = retired(&store).await;
    tokio::time::pause();
    cleanup_direct(&store, &link, 100, async {
        Err(rpc(420, "FLOOD_WAIT", Some(420)))
    })
    .await;
    assert!(link.session_file().is_file());
    tokio::time::resume();
    drop(store);
    let store = AccountStore::open_direct(root.path()).await.unwrap();
    cleanup_direct(&store, &link, 519, unexpected()).await;
    cleanup_direct(&store, &link, 521, async {
        Err(rpc(500, "INTERNAL", None))
    })
    .await;
    cleanup_direct(&store, &link, 580, unexpected()).await;
    assert!(link.session_file().is_file());
    cleanup_direct(&store, &link, 581, async {
        Err(rpc(401, "SESSION_REVOKED", None))
    })
    .await;
    assert!(!link.session_file().exists());
    assert_eq!(
        store.status(DIRECT_ISSUER, "101").await.unwrap(),
        LinkState::Unlinked
    );
    cleanup_direct(&store, &link, 800, unexpected()).await;
}

#[tokio::test]
async fn timeout_and_wait_past_deadline_keep_manual_guidance_for_owner() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path()).await.unwrap();
    let link = retired(&store).await;
    tokio::time::pause();
    cleanup_direct(&store, &link, 100, future::pending()).await;
    cleanup_direct(&store, &link, 129, unexpected()).await;
    cleanup_direct(&store, &link, 130, async {
        Err(rpc(420, "FLOOD_WAIT", Some(99_999)))
    })
    .await;
    cleanup_direct(&store, &link, 86_499, unexpected()).await;
    assert!(link.session_file().is_file());
    cleanup_direct(&store, &link, 86_500, unexpected()).await;
    assert!(!link.session_file().exists());
    assert_eq!(
        store.status(DIRECT_ISSUER, "101").await.unwrap(),
        LinkState::ManualRevocation
    );
}

#[tokio::test]
async fn unregistered_key_during_login_waits_out_pending_qr_approval() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path()).await.unwrap();
    let generation = store.start_direct().await.unwrap();
    store.begin_verification(&generation, 100).await.unwrap();
    std::fs::write(generation.session_file(), b"fixture").unwrap();
    store.retire_starting(&generation, 105).await.unwrap();
    let link = store
        .pending_retirements()
        .await
        .unwrap()
        .pop()
        .expect("uncertain");
    cleanup_direct(&store, &link, 105, async {
        Err(rpc(401, "AUTH_KEY_UNREGISTERED", None))
    })
    .await;
    assert!(link.session_file().exists());
    assert!(
        store
            .retirements_after(None, Some(399))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .retirements_after(None, Some(400))
            .await
            .unwrap()
            .len(),
        1
    );
    cleanup_direct(&store, &link, 400, async { Ok(()) }).await;
    assert!(!link.session_file().exists());
    assert!(store.pending_retirements().await.unwrap().is_empty());
}
