use super::super::media_fixtures::{cached_size, video};
use super::*;
use crate::telegram::types::VideoKind;

#[test]
fn original_documents_expose_full_file_location_even_with_unknown_or_underreported_size() {
    for kind in [
        MediaType::Audio,
        MediaType::Voice,
        MediaType::Document,
        MediaType::Sticker,
    ] {
        let Media::Document(mut doc) =
            video(VideoKind::Video, Some(vec![cached_size("m", 10, 10, &[9])]))
        else {
            panic!("document fixture")
        };
        let Some(tl::enums::Document::Document(raw)) = doc.raw.document.as_mut() else {
            panic!("document fixture")
        };
        raw.size = if kind == MediaType::Audio { -1 } else { 1 };
        raw.mime_type = "Audio/OGG".into();
        raw.attributes.clear();
        match kind {
            MediaType::Audio | MediaType::Voice => raw.attributes.push(
                tl::types::DocumentAttributeAudio {
                    voice: kind == MediaType::Voice,
                    duration: 1,
                    title: None,
                    performer: None,
                    waveform: None,
                }
                .into(),
            ),
            MediaType::Sticker => raw.attributes.push(
                tl::types::DocumentAttributeSticker {
                    mask: false,
                    alt: String::new(),
                    stickerset: tl::enums::InputStickerSet::Empty,
                    mask_coords: None,
                }
                .into(),
            ),
            _ => {}
        }
        raw.attributes.push(
            tl::types::DocumentAttributeFilename {
                file_name: r"../private\песня.ogg".into(),
            }
            .into(),
        );
        let media = if kind == MediaType::Sticker {
            Media::Sticker(grammers_client::media::Sticker::from_document(&doc).unwrap())
        } else {
            Media::Document(doc)
        };
        let attachment = select_attachment(media).unwrap();
        assert_eq!(attachment.media_type, kind);
        assert_eq!(attachment.file_name.as_deref(), Some("песня.ogg"));
        assert_eq!(attachment.mime_type, "audio/ogg");
        assert_eq!(
            attachment.declared_size,
            u64::from(kind != MediaType::Audio)
        );
        let FileContent::Remote(file) = attachment.content else {
            panic!("remote file")
        };
        assert!(
            matches!(file.to_raw_input_location(), Some(tl::enums::InputFileLocation::InputDocumentFileLocation(location)) if location.thumb_size.is_empty() && location.id == 1)
        );
        assert_eq!(file.dc_id(), Some(2));
        assert_eq!(
            file.size(),
            None,
            "only the actual EOF can end the transfer"
        );
    }
}

#[test]
fn original_untrusted_metadata_is_bounded_and_safe_for_output() {
    for unsafe_type in [
        "text/html\r\nx: yes",
        "image/*",
        "mp4",
        "a/b/c",
        "audio/ogg; codecs=opus\r\nInjected: value",
    ] {
        assert_eq!(safe_mime_type(unsafe_type), "application/octet-stream");
    }
    assert_eq!(safe_mime_type("audio/ogg; codecs=opus"), "audio/ogg");
    assert_eq!(
        safe_file_name("A & B [live].ogg").as_deref(),
        Some("A & B [live].ogg")
    );
    for unsafe_name in [
        "..",
        "a\u{202e}gpj.exe",
        "a\nb.txt",
        "path/",
        &"x".repeat(256),
    ] {
        assert!(safe_file_name(unsafe_name).is_none());
    }
}
