use crate::error::Error;
use crate::telegram::client::client_fixture::{
    AvatarSource, avatar_jpeg, avatar_user, stalled_client,
};
use grammers_client::tl;
use grammers_session::types::PeerId;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

struct Source {
    users: Vec<tl::enums::User>,
    bytes: Vec<u8>,
}

fn group() -> PeerId {
    PeerId::chat(41).expect("basic group")
}

#[async_trait::async_trait]
impl AvatarSource for Source {
    async fn users(
        &self,
        peer: PeerId,
        message_id: i32,
        user_id: i64,
    ) -> Result<Vec<tl::enums::User>, Error> {
        assert_eq!((peer, message_id, user_id), (group(), 78, 91));
        Ok(self.users.clone())
    }

    async fn small_photo(&self, user_id: i64, photo_id: i64) -> Result<Vec<u8>, Error> {
        assert_eq!((user_id, photo_id), (91, 53));
        Ok(self.bytes.clone())
    }
}

fn profile_photo(user: &mut tl::types::User) -> &mut tl::types::UserProfilePhoto {
    let Some(tl::enums::UserProfilePhoto::Photo(photo)) = &mut user.photo else {
        panic!("fixture photo")
    };
    photo
}

fn foreign_profile(stripped_thumb: Option<Vec<u8>>) -> tl::enums::User {
    let tl::enums::User::User(mut user) = avatar_user(91, 53, false) else {
        panic!("full fixture")
    };
    let photo = profile_photo(&mut user);
    photo.dc_id = 4;
    photo.stripped_thumb = stripped_thumb;
    user.into()
}

#[tokio::test]
async fn avatar_foreign_dc_uses_only_the_freshly_confirmed_stripped_thumbnail() {
    let (mut client, _runner, _dir) = stalled_client().await;
    // A single uniform grey 16x16 JPEG MCU in Telegram's stripped format.
    let stripped = vec![1, 16, 16, 0x28, 0xa2, 0x8a, 0];
    client.set_avatar_source(Arc::new(Source {
        users: vec![foreign_profile(Some(stripped))],
        bytes: avatar_jpeg(), // The file RPC would produce a different 32x32 image.
    }));
    let photo = client
        .author_photo(group(), 78, 91)
        .await
        .expect("lookup")
        .expect("photo");
    let bytes = client
        .download_author_avatar(&photo)
        .await
        .expect("local thumbnail");
    let image = image::load_from_memory(&bytes).expect("re-encoded JPEG");
    assert_eq!((image.width(), image.height()), (16, 16));
    assert!(bytes.len() <= 32 * 1024);
}

#[tokio::test(start_paused = true)]
async fn avatar_foreign_dc_never_opens_a_connection_for_missing_or_malformed_thumbnails() {
    let (client, _runner, _dir) = stalled_client().await;
    for stripped in [
        None,
        Some(vec![1, 16, 16]),
        Some(vec![2, 16, 16, 0x28, 0xa2, 0x8a, 0]),
        Some(vec![1, 0, 16, 0x28, 0xa2, 0x8a, 0]),
        Some(vec![1, 16, 16, 0x28]),
        Some(vec![1, 16, 16, 0xff, 0xd9, 0xff, 0xd9]),
    ] {
        let photo = super::AuthorPhoto::confirmed(&[foreign_profile(stripped)], 91).expect("photo");
        let start = Instant::now();
        assert!(matches!(
            client.download_author_avatar(&photo).await,
            Err(Error::DownloadFailed(_))
        ));
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}

#[tokio::test]
async fn avatar_rejects_uncertain_personal_and_ambiguous_profiles() {
    let (mut client, _runner, _dir) = stalled_client().await;
    let profile = avatar_user(91, 53, false);
    let altered = |change: fn(&mut tl::types::User)| {
        let tl::enums::User::User(mut user) = profile.clone() else {
            panic!("full fixture")
        };
        change(&mut user);
        vec![user.into()]
    };
    for users in [
        vec![],
        vec![profile.clone(), profile.clone()],
        vec![avatar_user(92, 53, false)],
        vec![avatar_user(91, 0, false)],
        vec![tl::types::UserEmpty { id: 91 }.into()],
        altered(|user| user.deleted = true),
        altered(|user| user.min = true),
        altered(|user| user.restricted = true),
        altered(|user| user.access_hash = None),
        altered(|user| user.access_hash = Some(0)),
        altered(|user| user.photo = None),
        altered(|user| user.photo = Some(tl::enums::UserProfilePhoto::Empty)),
        altered(|user| profile_photo(user).personal = true),
        altered(|user| profile_photo(user).dc_id = 0),
    ] {
        client.set_avatar_source(Arc::new(Source {
            users,
            bytes: vec![],
        }));
        assert!(
            client
                .author_photo(group(), 78, 91)
                .await
                .expect("lookup")
                .is_none()
        );
    }
}

#[tokio::test]
async fn avatar_confirms_author_and_strips_metadata_even_from_a_fitting_jpeg() {
    let (mut client, _runner, _dir) = stalled_client().await;
    let mut bytes = avatar_jpeg();
    // A JPEG COM segment contains private metadata that must not survive.
    bytes.splice(2..2, [0xff, 0xfe, 0, 8, b's', b'e', b'c', b'r', b'e', b't']);
    assert!(image::load_from_memory(&bytes).is_ok());
    client.set_avatar_source(Arc::new(Source {
        users: vec![avatar_user(91, 53, true)],
        bytes,
    }));
    let photo = client
        .author_photo(group(), 78, 91)
        .await
        .expect("lookup")
        .expect("visible photo");
    assert_eq!(photo.photo_id(), 53);
    assert!(photo.bot());
    let jpeg = client
        .download_author_avatar(&photo)
        .await
        .expect("thumbnail");
    assert!(!jpeg.windows(6).any(|window| window == b"secret"));
    assert_eq!(
        image::guess_format(&jpeg).expect("format"),
        image::ImageFormat::Jpeg
    );
    let image = image::load_from_memory(&jpeg).expect("valid JPEG");
    assert_eq!((image.width(), image.height()), (32, 32));
}

#[tokio::test]
async fn avatar_bounds_source_and_output_and_refuses_malformed_bytes() {
    let (mut client, _runner, _dir) = stalled_client().await;
    client.max_download_bytes = 4096;
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::new(192, 128))
        .expect("synthetic JPEG");
    let install = |bytes| {
        Arc::new(Source {
            users: vec![avatar_user(91, 53, false)],
            bytes,
        })
    };
    client.set_avatar_source(install(bytes));
    let photo = client
        .author_photo(group(), 78, 91)
        .await
        .expect("lookup")
        .expect("visible photo");
    let jpeg = client
        .download_author_avatar(&photo)
        .await
        .expect("thumbnail");
    assert!(jpeg.len() <= 32 * 1024);
    let image = image::load_from_memory(&jpeg).expect("valid JPEG");
    assert_eq!((image.width(), image.height()), (96, 64));

    client.set_avatar_source(install(vec![0; 4097]));
    assert!(matches!(
        client.download_author_avatar(&photo).await,
        Err(Error::MediaTooLarge { .. })
    ));
    client.set_avatar_source(install(b"secret".to_vec()));
    let error = client
        .download_author_avatar(&photo)
        .await
        .expect_err("invalid image");
    assert!(!format!("{error:?}").contains("secret"));
}

#[tokio::test(start_paused = true)]
async fn avatar_requires_group_context_and_never_scans_for_a_missing_channel() {
    let (client, _runner, _dir) = stalled_client().await;
    for (peer, message_id, user_id) in [
        (PeerId::user(41).expect("user"), 78, 91),
        (group(), 0, 91),
        (group(), 78, -1),
    ] {
        assert!(matches!(
            client.author_photo(peer, message_id, user_id).await,
            Err(Error::InvalidInput(_))
        ));
    }
    let unknown = PeerId::channel(41).expect("supergroup");
    assert!(
        client
            .author_photo(unknown, 78, 91)
            .await
            .expect("session lookup")
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn avatar_stalled_telegram_calls_use_distinct_configured_deadlines() {
    let (mut client, _runner, _dir) = stalled_client().await;
    let start = Instant::now();
    assert!(matches!(
        client.author_photo(group(), 78, 91).await,
        Err(Error::Timeout { .. })
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(2));

    client.set_avatar_source(Arc::new(Source {
        users: vec![avatar_user(91, 53, false)],
        bytes: vec![],
    }));
    let photo = client
        .author_photo(group(), 78, 91)
        .await
        .expect("lookup")
        .expect("visible photo");
    client.avatar_source = None;
    let start = Instant::now();
    assert!(matches!(
        client.download_author_avatar(&photo).await,
        Err(Error::Timeout { .. })
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(5));
}

#[tokio::test]
async fn avatar_rpc_preserves_typed_message_context_and_uses_only_a_small_photo() {
    use grammers_session::Session as _;
    use grammers_session::types::{ChannelKind, PeerAuth, PeerInfo};
    let (client, _runner, _dir) = stalled_client().await;
    client
        .session
        .cache_peer(PeerInfo::Channel {
            id: 41,
            auth: Some(PeerAuth::from_hash(93)),
            kind: Some(ChannelKind::Megagroup),
        })
        .await
        .expect("cache group");
    let channel = PeerId::channel(41).expect("supergroup");
    for (peer, expected) in [
        (group(), tl::types::InputPeerChat { chat_id: 41 }.into()),
        (
            channel,
            tl::types::InputPeerChannel {
                channel_id: 41,
                access_hash: 93,
            }
            .into(),
        ),
    ] {
        let request = client
            .author_request(peer, 78, 91)
            .await
            .expect("session lookup")
            .expect("group context");
        let [tl::enums::InputUser::FromMessage(author)] = request.id.as_slice() else {
            panic!("one user from message")
        };
        assert_eq!(author.peer, expected);
        assert_eq!((author.msg_id, author.user_id), (78, 91));
    }

    let photo =
        super::AuthorPhoto::confirmed(&[avatar_user(91, 53, false)], 91).expect("verified photo");
    let request = photo.small_photo_request(1024);
    let tl::enums::InputFileLocation::InputPeerPhotoFileLocation(location) = request.location
    else {
        panic!("profile photo location")
    };
    assert!(!location.big);
    assert_eq!(location.photo_id, 53);
    assert!(matches!(location.peer, tl::enums::InputPeer::User(user) if user.user_id == 91));
    assert!(!request.cdn_supported);
    assert!(request.precise);
    assert_eq!((request.offset, request.limit), (0, 1024));
}

#[test]
fn avatar_rejects_redirects_without_disclosing_tokens() {
    let redirect = tl::types::upload::FileCdnRedirect {
        dc_id: 4,
        file_token: b"secret".to_vec(),
        encryption_key: vec![],
        encryption_iv: vec![],
        file_hashes: vec![],
    };
    let error = super::small_photo_bytes(redirect.into()).expect_err("redirect refused");
    assert!(matches!(error, Error::DownloadFailed(_)));
    assert!(!format!("{error:?}").contains("secret"));

    let photo = tl::types::upload::File {
        r#type: tl::enums::storage::FileType::FileJpeg,
        mtime: 1,
        bytes: avatar_jpeg(),
    };
    assert_eq!(
        super::small_photo_bytes(photo.into()).expect("JPEG"),
        avatar_jpeg()
    );
}
