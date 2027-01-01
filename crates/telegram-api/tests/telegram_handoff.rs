//! Production router tests stop before any Telegram connection is made.
#![cfg(feature = "service")]

#[path = "support/direct.rs"]
mod direct;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use direct::{Fixture, SECRET};
use serde_json::{Value, json};

#[tokio::test]
async fn one_browser_claims_request_and_no_get_starts_telegram() {
    let mut f = Fixture::new();
    f.direct();
    let (_server, client) = direct::start(&f).await;
    assert!(f.issuer.accept().is_err());
    let url = format!("{}/v1/telegram/transactions", f.url);
    let fresh = || {
        let mut b = [0; 32];
        getrandom::fill(&mut b).unwrap();
        URL_SAFE_NO_PAD.encode(b)
    };
    let mut request = json!({"purpose":"connect","expected_telegram_user_id":"101","scope":"identity",
        "redirect_uri":"https://app.example/callback","state":fresh(),
        "code_challenge":fresh(),"code_challenge_method":"S256"});
    assert_eq!(
        client
            .post(&url)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let post = |body: &Value| {
        client
            .post(&url)
            .basic_auth("app", Some(SECRET))
            .json(body)
            .send()
    };
    for (field, value, expected) in [
        ("scope", "identity telegram.group_send", 403),
        ("redirect_uri", "https://other.example/", 400),
        ("code_challenge_method", "plain", 400),
        ("expected_telegram_user_id", "01", 400),
    ] {
        let mut bad = request.clone();
        bad[field] = json!(value);
        assert_eq!(post(&bad).await.unwrap().status(), expected);
    }
    let response = post(&request).await.unwrap();
    assert_eq!(response.status(), 201);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let auth = response.json::<Value>().await.unwrap();
    assert_eq!(auth["expires_in"], 300);
    let target = auth["authorization_url"]
        .as_str()
        .unwrap()
        .replace("https://api.example", &f.url);
    let plain = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let first = plain.get(&target).send().await.unwrap();
    assert_eq!(first.status(), 303);
    assert_eq!(first.headers()["location"], "/account");
    let cookie = first.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.contains("Secure; HttpOnly; SameSite=Lax") && !cookie.contains("Domain="));
    assert_eq!(plain.get(&target).send().await.unwrap().status(), 404);
    let login = format!("{}/v1/telegram/login", f.url);
    assert_eq!(plain.get(&login).send().await.unwrap().status(), 401);
    let read = plain
        .get(&login)
        .header("cookie", cookie.split(';').next().unwrap())
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), 200);
    let view = read.json::<Value>().await.unwrap();
    assert_eq!(view["step"], "ready");
    assert_eq!(view["app"], "App");
    assert!(view.get("telegram_user_id").is_none());
    assert_eq!(
        plain
            .post(&login)
            .header("cookie", cookie.split(';').next().unwrap())
            .json(&json!({"method":"qr"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    request["scope"] = json!("identity telegram.group_send");
    assert_eq!(post(&request).await.unwrap().status(), 403);
}

#[test]
fn reused_secret_and_wildcard_callback_are_rejected() {
    let mut f = Fixture::new();
    f.direct();
    f.config["telegram_auth"]["clients"]["app"]["redirect_uri"] = json!("https://app.example/*");
    assert!(f.failure(false).contains("configuration"));
    f.direct();
    f.config["hosted"]["registered_clients"] = json!(["app", "other"]);
    f.config["hosted"]["group_text_clients"]["other"] = json!([]);
    f.config["telegram_auth"]["clients"]["other"] =
        f.config["telegram_auth"]["clients"]["app"].clone();
    assert!(f.failure(false).contains("configuration"));
}

#[tokio::test]
async fn direct_startup_keeps_pinned_names_private_and_accepts_suspended_targets() {
    let mut f = Fixture::new();
    f.direct();
    let names = json!({"supergroup:192837":"sentinel_public"});
    f.config["telegram_auth"]["clients"]["app"]["group_usernames"] = names;
    let error = f.failure(false);
    assert!(error.contains("configuration"));
    assert!(!error.contains("192837"));

    // A deployment ceiling can disable a configured group without deleting its pin.
    f.config["hosted"]["group_text_clients"]["app"] = json!(["supergroup:192837"]);
    let (_server, _client) = direct::start(&f).await;
    assert!(f.issuer.accept().is_err());
}
