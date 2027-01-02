//! Operator-configured public usernames scoped to each backend's pinned supergroups.

use super::{ApiError, HostedConfig, Registration, invalid};
use crate::contracts::groups::GroupRef;
use serde::de::{Error as _, MapAccess, Visitor};
use std::collections::HashMap;
use telegram_core::telegram::types::Username;

pub(super) fn group_usernames<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<String, Username>, D::Error> {
    struct Usernames;
    impl<'de> Visitor<'de> for Usernames {
        type Value = HashMap<String, Username>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a public username map")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut names = HashMap::new();
            while let Some((target, name)) = map.next_entry::<String, Username>()? {
                if names.len() >= 20
                    || !matches!(target.parse(), Ok(GroupRef::Supergroup(_)))
                    || !Username::is_valid_shape(name.as_str())
                    || names.insert(target, name).is_some()
                {
                    return Err(A::Error::custom("invalid group username"));
                }
            }
            Ok(names)
        }
    }
    deserializer
        .deserialize_map(Usernames)
        .map_err(|_| D::Error::custom("invalid group username configuration"))
}

pub(super) fn validate(
    clients: &HashMap<String, Registration>,
    config: &HostedConfig,
) -> Result<(), ApiError> {
    // Detect contradictory pins at startup. Runtime lookups never share locators.
    let mut pins = HashMap::new();
    for (id, registration) in clients {
        let groups = config.group_text_clients.get(id).ok_or_else(invalid)?;
        for (target, username) in &registration.group_usernames {
            if !groups.contains(target)
                || pins
                    .insert(username.as_str().to_ascii_lowercase(), target)
                    .is_some_and(|previous| previous != target)
            {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{ApiError, Direct, HostedConfig, Registration, TelegramAuthConfig};
    use serde_json::{Value, json};

    fn registrations() -> Value {
        json!({"public_origin":"https://api.example", "clients":{
            "first":{"name":"First", "redirect_uri":"https://one.example/cb", "secret_env":"ONE"},
            "second":{"name":"Second", "redirect_uri":"https://two.example/cb", "secret_env":"TWO"}
        }})
    }

    fn validate(auth: Value) -> Result<Direct, ApiError> {
        let auth: TelegramAuthConfig = serde_json::from_value(auth).expect("backend registrations");
        let hosted: HostedConfig = serde_json::from_value(json!({
            "data_root":"unused", "telegram":{"api_id":1, "api_hash":"fictional"},
            "registered_clients":["first","second"], "sending_enabled":true,
            "eligible_groups":["supergroup:42","supergroup:43"],
            "group_text_clients":{
                "first":["supergroup:42","supergroup:43","supergroup:44"],
                "second":["supergroup:42"]
            }
        }))
        .expect("group policy");
        auth.validate(&hosted, |name| Some(name.repeat(12).into()))
    }

    #[test]
    fn membership_dialog_discovery_requires_explicit_boolean_configuration() {
        let mut auth = registrations();
        for enabled in [false, true] {
            auth["clients"]["first"]["membership_dialog_discovery"] = json!(enabled);
            let Ok(direct) = validate(auth.clone()) else {
                panic!("valid membership discovery configuration");
            };
            assert_eq!(direct.clients["first"].membership_dialog_discovery, enabled);
            assert!(!direct.clients["second"].membership_dialog_discovery);
        }
        for invalid in [json!(1), json!("true"), Value::Null] {
            auth["clients"]["first"]["membership_dialog_discovery"] = invalid;
            assert!(serde_json::from_value::<TelegramAuthConfig>(auth.clone()).is_err());
        }
    }

    #[test]
    fn membership_discovery_diagnostics_requires_a_boolean() {
        let mut auth = registrations();
        for enabled in [false, true] {
            auth["clients"]["first"]["membership_discovery_diagnostics"] = json!(enabled);
            let Ok(direct) = validate(auth.clone()) else {
                panic!("valid diagnostic flag");
            };
            assert!(!direct.clients["first"].membership_discovery_diagnostics);
            let mut discovery = auth.clone();
            discovery["clients"]["first"]["membership_dialog_discovery"] = json!(true);
            let Ok(direct) = validate(discovery) else {
                panic!("valid diagnostic flag with discovery");
            };
            assert_eq!(
                direct.clients["first"].membership_discovery_diagnostics,
                enabled
            );
            assert!(!direct.clients["second"].membership_discovery_diagnostics);
        }
        for invalid in [json!(1), json!("true"), Value::Null] {
            auth["clients"]["first"]["membership_discovery_diagnostics"] = invalid;
            assert!(serde_json::from_value::<TelegramAuthConfig>(auth.clone()).is_err());
        }
    }

    #[test]
    fn accepts_optional_public_usernames_for_configured_supergroups() {
        let mut auth = registrations();
        assert!(validate(auth.clone()).is_ok());
        auth["clients"]["second"]["group_usernames"] = json!({});
        auth["clients"]["first"]["group_usernames"] =
            json!({"supergroup:42":"Public_One", "supergroup:44":"abc"});
        let Ok(direct) = validate(auth) else {
            panic!("valid username configuration");
        };
        let first = &direct.clients["first"].group_usernames;
        assert_eq!(first["supergroup:42"].as_str(), "Public_One");
        assert!(!first.contains_key("supergroup:44"), "deployment ceiling");
        assert!(direct.clients["second"].group_usernames.is_empty());
    }

    #[test]
    fn rejects_usernames_outside_the_registering_clients_group_policy() {
        let mut auth = registrations();
        auth["clients"]["second"]["group_usernames"] = json!({"supergroup:43":"Public_Two"});
        assert!(validate(auth).is_err());
    }

    #[test]
    fn a_username_can_only_identify_one_target_across_registrations() {
        let mut auth = registrations();
        auth["clients"]["first"]["group_usernames"] = json!({"supergroup:43":"Public_One"});
        auth["clients"]["second"]["group_usernames"] = json!({"supergroup:42":"PUBLIC_ONE"});
        assert!(validate(auth.clone()).is_err());
        auth["clients"]["first"]["group_usernames"] = json!({"supergroup:42":"Public_One"});
        assert!(validate(auth.clone()).is_ok());
        auth["clients"]["second"]["group_usernames"] = json!({});
        auth["clients"]["first"]["group_usernames"]["supergroup:43"] = json!("public_one");
        assert!(validate(auth).is_err());
    }

    #[test]
    fn duplicate_target_keys_cannot_silently_replace_a_username() {
        let raw = r#"{"name":"First","redirect_uri":"https://one.example/cb","secret_env":"ONE",
            "group_usernames":{"supergroup:42":"first","supergroup:42":"second"}}"#;
        assert!(serde_json::from_str::<Registration>(raw).is_err());
    }

    #[test]
    fn username_maps_have_a_twenty_target_bound() {
        let mut app = registrations()["clients"]["first"].clone();
        for id in 1..=20 {
            app["group_usernames"][format!("supergroup:{id}")] = json!(format!("group_{id}"));
        }
        assert!(serde_json::from_value::<Registration>(app.clone()).is_ok());
        app["group_usernames"]["supergroup:21"] = json!("group_21");
        assert!(serde_json::from_value::<Registration>(app).is_err());
    }

    #[test]
    fn rejects_malformed_locators_without_echoing_values() {
        let mut app = registrations()["clients"]["first"].clone();
        for mapping in [
            json!("sentinel"),
            json!(null),
            json!([]),
            json!({"chat:42":"sentinel"}),
            json!({"supergroup:042":"sentinel"}),
            json!({"supergroup:0":"sentinel"}),
            json!({"supergroup:42":null}),
            json!({"supergroup:42":""}),
            json!({"supergroup:42":"1sentinel"}),
            json!({"supergroup:42":"é_sentinel"}),
            json!({"supergroup:42":"@sentinel"}),
            json!({"supergroup:42":"https://t.me/+sentinel"}),
            json!({"supergroup:42":"sentinel".repeat(5)}),
        ] {
            app["group_usernames"] = mapping;
            let Err(error) = serde_json::from_value::<Registration>(app.clone()) else {
                panic!("malformed locator accepted");
            };
            assert!(!error.to_string().contains("sentinel"));
        }
    }
}
