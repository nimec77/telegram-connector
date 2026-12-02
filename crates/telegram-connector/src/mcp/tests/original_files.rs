use super::*;

#[tokio::test]
async fn original_file_discovery_requires_canonical_enabled_store() {
    let temp = tempfile::tempdir().expect("private root");
    let config = crate::config::MediaArtifactsConfig {
        enabled: true,
        root: Some(temp.path().join("artifacts")),
        ..Default::default()
    };
    let listed = |server: &McpServer<_, _>| {
        server
            .tools_list_result()
            .tools
            .iter()
            .any(|tool| tool.name == "download_message_file")
    };
    assert!(!listed(&server()));
    let enabled = server().with_media_artifacts(&config).await.expect("store");
    assert!(
        listed(&enabled),
        "original download requires an advertised tool"
    );
    assert!(!listed(
        &enabled
            .clone()
            .with_output_format(crate::config::OutputFormat::Legacy)
    ));
    assert!(!listed(
        &enabled
            .with_media_artifacts(&Default::default())
            .await
            .expect("disable")
    ));
}

async fn call_file(wire: &mut Wire, arguments: Value) -> Value {
    let mut request = modern(json!(1), "tools/call");
    request["params"]["name"] = json!("download_message_file");
    request["params"]["arguments"] = arguments;
    wire.send(request).await;
    wire.recv().await["result"].clone()
}

#[tokio::test]
async fn original_file_bad_delivery_or_identity_rejects_before_account_work() {
    let temp = tempfile::tempdir().expect("root");
    let server = server()
        .with_media_artifacts(&crate::config::MediaArtifactsConfig {
            enabled: true,
            root: Some(temp.path().join("store")),
            ..Default::default()
        })
        .await
        .expect("store");
    let mut wire = Wire::with_handler(server);
    for args in [
        json!({"channel_id":"news","message_id":1,"delivery":"file"}),
        json!({"channel_id":"news","message_id":1,"delivery":"resource_and_file"}),
        json!({"channel_id":"news","message_id":1,"delivery":"inline"}),
        json!({"channel_id":"news","message_id":0}),
        json!({"channel_id":" ","message_id":1}),
    ] {
        assert_eq!(
            call_file(&mut wire, args).await["structuredContent"]["error"]["code"],
            "invalid_input"
        );
    }
    wire.close().await;
}

fn audio(bytes: Vec<u8>) -> crate::telegram::types::OriginalMediaFile {
    use crate::telegram::types::{ChannelId, MediaType, OriginalMediaFile, PeerNamespace};
    OriginalMediaFile {
        channel_id: ChannelId::new(55).expect("channel"),
        peer_namespace: PeerNamespace::Channel,
        media_type: MediaType::Audio,
        mime_type: "audio/ogg".into(),
        file_name: Some("recording.ogg".into()),
        bytes,
        lease: None,
    }
}

#[tokio::test]
async fn original_file_wire_returns_matching_schema_metadata_and_exact_resource_or_export() {
    use base64::Engine as _;
    use std::path::Path;
    let temp = tempfile::tempdir().expect("fixture");
    let root = temp.path().join("store");
    let original = b"OggS\0\x01\xff";
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_message_file()
        .times(3)
        .returning(|_, _, _| Ok(audio(original.to_vec())));
    let mut limiter = MockRateLimiterTrait::new();
    limiter
        .expect_acquire()
        .with(mockall::predicate::eq(7))
        .times(3)
        .returning(|_| Ok(()));
    let server = McpServer::new(Arc::new(client), Arc::new(limiter))
        .with_media_download_cost(7)
        .with_media_artifacts(&crate::config::MediaArtifactsConfig {
            enabled: true,
            file_export_enabled: true,
            root: Some(root.clone()),
            ..Default::default()
        })
        .await
        .expect("store");
    let tool = server
        .tools_list_result()
        .tools
        .into_iter()
        .find(|tool| tool.name == "download_message_file")
        .expect("advertised");
    let input = jsonschema::validator_for(&Value::Object((*tool.input_schema).clone()))
        .expect("self-contained input");
    let output = jsonschema::validator_for(&Value::Object(
        (*tool.output_schema.expect("output schema")).clone(),
    ))
    .expect("output schema");
    let mut wire = Wire::with_handler(server);
    for delivery in [None, Some("file"), Some("resource_and_file")] {
        let mut args = json!({"channel_id":"news","message_id":"42"});
        if let Some(delivery) = delivery {
            args["delivery"] = json!(delivery);
        }
        let mut schema_input = args.clone();
        schema_input["message_id"] = json!(42);
        assert!(input.is_valid(&schema_input));
        let result = call_file(&mut wire, args).await;
        let structured = &result["structuredContent"];
        assert_eq!(result["isError"], false, "{result}");
        assert!(
            output.is_valid(structured),
            "advertised output schema rejected {structured}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().expect("fallback"))
                .expect("JSON"),
            *structured
        );
        let data = &structured["data"];
        assert_eq!(data["channel_id"], "55");
        assert_eq!(data["peer_namespace"], "channel");
        assert_eq!(data["message_id"], 42);
        assert_eq!(data["media_type"], "audio");
        assert_eq!(data["mime_type"], "audio/ogg");
        assert_eq!(data["file_name"], "recording.ogg");
        assert_eq!(data["size_bytes"], original.len());
        assert!(data["expires_at"].is_string());
        let is_resource = delivery != Some("file");
        assert_eq!(
            result["content"].as_array().expect("content").len(),
            if is_resource { 2 } else { 1 }
        );
        assert_eq!(data.get("resource_uri").is_some(), is_resource);
        assert_eq!(data.get("resource_content_index").is_some(), is_resource);
        if is_resource {
            let uri = data["resource_uri"].as_str().expect("URI");
            assert!(uri.starts_with("telegram-media://file/"));
            assert_eq!(data["resource_content_index"], 1);
            assert_eq!(result["content"][1]["type"], "resource_link");
            assert_eq!(result["content"][1]["uri"], uri);
            assert_eq!(result["content"][1]["mimeType"], "audio/ogg");
            let mut read = modern(json!(2), "resources/read");
            read["params"]["uri"] = json!(uri);
            wire.send(read).await;
            let resource = &wire.recv().await["result"]["contents"][0];
            assert_eq!(resource["mimeType"], "audio/ogg");
            assert_eq!(
                base64::engine::general_purpose::STANDARD
                    .decode(resource["blob"].as_str().expect("resource blob"))
                    .expect("base64"),
                original
            );
        }
        assert_eq!(data.get("file_path").is_some(), delivery.is_some());
        if delivery.is_some() {
            let path = Path::new(data["file_path"].as_str().expect("file path"));
            assert_eq!(
                path.parent(),
                Some(root.canonicalize().expect("root").as_path())
            );
            assert_eq!(path.extension().expect("generated suffix"), "bin");
            assert_ne!(path.file_name().expect("basename"), "recording.ogg");
            assert_eq!(std::fs::read(path).expect("export"), original);
        }
    }
    wire.close().await;
}

#[tokio::test]
async fn original_file_resource_limit_allows_larger_local_exports() {
    let temp = tempfile::tempdir().expect("fixture");
    const SIZE: usize = 6 * 1024 * 1024 + 1;
    let mut client = MockTelegramClientTrait::new();
    let expected = [SIZE - 1, SIZE, SIZE];
    for (id, limit) in expected.into_iter().enumerate() {
        client
            .expect_download_message_file()
            .with(
                mockall::predicate::eq("news"),
                mockall::predicate::eq((id + 1) as i32),
                mockall::predicate::eq(limit as u64),
            )
            .times(1)
            .return_once(|_, _, _| Ok(audio(vec![0; SIZE])));
    }
    let server = McpServer::new(
        Arc::new(client),
        Arc::new(crate::test_helpers::permissive_limiter()),
    )
    .with_media_artifacts(&crate::config::MediaArtifactsConfig {
        enabled: true,
        file_export_enabled: true,
        max_total_bytes: SIZE as u64,
        root: Some(temp.path().join("artifacts")),
        ..Default::default()
    })
    .await
    .expect("store");
    let mut wire = Wire::with_handler(server);
    let too_large = call_file(&mut wire, json!({"channel_id":"news","message_id":1})).await;
    assert_eq!(
        too_large["structuredContent"]["error"]["code"],
        "media_too_large"
    );
    for (id, delivery) in [(2, "file"), (3, "resource_and_file")] {
        let result = call_file(
            &mut wire,
            json!({"channel_id":"news","message_id":id,"delivery":delivery}),
        )
        .await;
        let data = &result["structuredContent"]["data"];
        assert_eq!(data["size_bytes"], SIZE);
        assert_eq!(
            std::fs::metadata(data["file_path"].as_str().expect("path"))
                .expect("export")
                .len(),
            SIZE as u64
        );
        if delivery == "resource_and_file" {
            let mut read = modern(json!(2), "resources/read");
            read["params"]["uri"] = data["resource_uri"].clone();
            wire.send(read).await;
            assert_eq!(
                wire.recv().await["error"]["data"]["code"],
                "artifact_too_large"
            );
        }
    }
    wire.close().await;
}

#[tokio::test]
async fn original_file_failure_is_recoverable_by_key_without_downloading_again() {
    let temp = tempfile::tempdir().expect("fixture");
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_message_file()
        .return_once(|_, _, _| Err(crate::error::Error::NoDownloadableMedia));
    let server = McpServer::new(
        Arc::new(client),
        Arc::new(crate::test_helpers::permissive_limiter()),
    )
    .with_media_artifacts(&crate::config::MediaArtifactsConfig {
        enabled: true,
        root: Some(temp.path().join("store")),
        ..Default::default()
    })
    .await
    .expect("store");
    let mut wire = Wire::with_handler(server);
    let result = call_file(
        &mut wire,
        json!({"channel_id":"news","message_id":1,"recovery_key":"attachment"}),
    )
    .await;
    assert_eq!(
        result["structuredContent"]["error"]["code"],
        "no_downloadable_media"
    );
    let mut recover = modern(json!(2), "tools/call");
    recover["params"]["name"] = json!("get_last_responses");
    recover["params"]["arguments"] = json!({"recovery_keys":["attachment"]});
    wire.send(recover).await;
    let recovered = wire.recv().await;
    let entry = &recovered["result"]["structuredContent"]["data"]["responses"][0];
    assert_eq!(entry["recovery_key"], "attachment");
    assert_eq!(entry["response"]["result"], result);
    wire.close().await;
}

#[tokio::test]
async fn original_file_pin_protects_canonical_data_and_expired_handle_is_never_published() {
    use crate::mcp::tools::types::contract::{self, WireData as _};
    let temp = tempfile::tempdir().expect("fixture");
    let mut client = MockTelegramClientTrait::new();
    client
        .expect_download_message_file()
        .returning(|_, _, _| Ok(audio(vec![1])));
    let server = McpServer::new(
        Arc::new(client),
        Arc::new(crate::test_helpers::permissive_limiter()),
    )
    .with_media_artifacts(&crate::config::MediaArtifactsConfig {
        enabled: true,
        root: Some(temp.path().join("store")),
        max_entries: 1,
        ttl_seconds: 10,
        ..Default::default()
    })
    .await
    .expect("store");
    let request =
        || serde_json::from_value(json!({"channel_id":"news","message_id":1})).expect("request");
    let first = server
        .download_message_file_data(request())
        .await
        .expect("file");
    let (published, _) = first.canonical().expect("canonical");
    assert!(matches!(
        server.download_message_file_data(request()).await,
        Err(crate::error::Error::ArtifactUnavailable)
    ));
    drop(published);
    let second = server
        .download_message_file_data(request())
        .await
        .expect("eviction releases capacity");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    let expired = contract::render(crate::config::OutputFormat::JsonV1, Ok(second));
    assert_eq!(
        expired.structured_content.expect("error response")["error"]["code"],
        "unavailable"
    );
    assert_eq!(expired.content.len(), 1);
}
