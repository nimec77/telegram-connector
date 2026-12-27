//! The production binary must select exactly one trust boundary.
#![cfg(feature = "service")]

#[path = "support/direct.rs"]
mod direct;
use direct::Fixture;
use serde_json::{Value, json};
#[test]
fn legacy_config_is_oidc() {
    let fixture = Fixture::new();
    assert!(fixture.failure(false).contains("TELEGRAM_API_OIDC_SECRET"));
}

#[test]
fn unavailable_issuer_never_falls_back() {
    let fixture = Fixture::new();
    // Count real discovery attempts without adding an insecure mode to the binary.
    let listener = fixture.issuer.try_clone().unwrap();
    let failed_tls = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            if listener.accept().is_ok() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    assert!(
        fixture
            .failure(true)
            .contains("initialize hosted API identity")
    );
    assert!(failed_tls.join().unwrap());
    assert!(!fixture.root.path().join("private").exists());
}

#[test]
fn mixed_auth_config_is_rejected() {
    let mut f = Fixture::new();
    f.direct();
    for (field, value) in [
        ("browser_client_id", json!("other")),
        ("authority", Value::Null),
        ("auth_mode", json!("auto")),
    ] {
        let original = f.config.clone();
        f.config[field] = value;
        assert!(f.failure(false).contains("configuration"));
        f.config = original;
    }
}

#[tokio::test]
async fn direct_boot_needs_no_issuer() {
    let mut f = Fixture::new();
    f.direct();
    let (_server, client) = direct::start(&f).await;
    for path in [
        "/auth/start",
        "/v1/messages/search",
        "/v1/uploads",
        "/.well-known/oauth-protected-resource",
    ] {
        assert_eq!(
            client
                .get(format!("{}{path}", f.url))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    for token in ["oidc.jwt.invalid", "delegated.jwt.invalid", "101", "opaque"] {
        let res = client
            .get(format!("{}/v1/group-sends/context", f.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert!(matches!(res.status().as_u16(), 401 | 403));
    }
    let res = client
        .get(format!("{}/v1/group-sends/context", f.url))
        .header("cookie", "__Host-direct_owner=101")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    assert!(f.issuer.accept().is_err());
}
