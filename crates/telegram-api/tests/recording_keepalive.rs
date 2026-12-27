//! Exercise startup with only disposable configuration and no identity discovery.

use serde_json::{Value, json};
use std::process::Command;
use telegram_api::service::HostedConfig;

#[test]
fn hosted_keepalive_defaults_to_sixty_and_accepts_whole_seconds() {
    let mut hosted = json!({
        "data_root": "fixture",
        "telegram": {"api_id": 1, "api_hash": "secret-hash"},
        "registered_clients": ["browser"]
    });
    let interval = |value| {
        let config: HostedConfig = serde_json::from_value(value).expect("valid hosted config");
        config.group_changes.keepalive_interval_seconds
    };
    assert_eq!(interval(hosted.clone()), 60);
    hosted["group_changes"] = json!({"retention_seconds": 600});
    assert_eq!(interval(hosted.clone()), 60);
    for seconds in [5, 17, 60] {
        hosted["group_changes"]["keepalive_interval_seconds"] = json!(seconds);
        assert_eq!(interval(hosted.clone()), seconds);
    }
}

fn startup_error(group_changes: Value) -> String {
    let config = json!({
        "authority": {
            "issuer": "https://issuer.example",
            "api_audience": "https://service.example/v1",
            "mcp_audience": "https://mcp.example/mcp",
            "gateway_actor": "gateway",
            "algorithms": ["RS256"]
        },
        "browser_client_id": "browser",
        "browser_callback": "https://service.example/auth/callback",
        "hosted": {
            "data_root": "fixture",
            "telegram": {"api_id": 1, "api_hash": "secret-hash"},
            "registered_clients": ["browser"],
            "group_changes": group_changes
        }
    });
    let file = tempfile::NamedTempFile::new().expect("private API fixture");
    serde_json::to_writer(file.as_file(), &config).expect("write config");
    let output = Command::new(env!("CARGO_BIN_EXE_telegram-api"))
        .arg(file.path())
        .env_remove("TELEGRAM_API_OIDC_SECRET")
        .output()
        .expect("run hosted API");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).expect("startup diagnostic");
    assert!(!error.contains("secret"));
    error
}

#[test]
fn invalid_keepalive_reports_the_field_and_range_before_identity_setup() {
    for value in [
        json!(-1),
        json!(0),
        json!(4),
        json!(61),
        json!(u64::MAX),
        json!(5.5),
        json!(null),
        json!(true),
        json!("secret-value"),
        json!({"secret-key": 5}),
        json!([5]),
    ] {
        let error = startup_error(json!({"keepalive_interval_seconds": value}));
        assert!(
            error.contains("hosted.group_changes.keepalive_interval_seconds"),
            "{value}: {error}"
        );
        assert!(error.contains("5") && error.contains("60"), "{error}");
    }
    let unrelated = startup_error(json!({"secret-key": "secret-value"}));
    assert!(!unrelated.contains("keepalive"));
}
