//! Start the hosted API behind a trusted HTTPS edge.

use secrecy::SecretString;
use serde::Deserialize;
use std::fs::File;
use std::io::Read as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;
use telegram_api::identity::{AuthorityConfig, CredentialVerifier};
use telegram_api::service::{
    BrowserConfig, GroupChangesConfig, HostedConfig, TelegramAuthConfig, serve_direct, serve_hosted,
};
use tokio::net::TcpListener;
use url::Url;

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const USAGE: &str = "Usage: telegram-api <config.json>\nOIDC (default) requires TELEGRAM_API_OIDC_SECRET. Telegram mode uses registered backend secrets.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default = "default_listen")]
    listen: SocketAddr,
    #[serde(default)]
    auth_mode: Mode,
    #[serde(default, deserialize_with = "present")]
    authority: Option<AuthorityConfig>,
    #[serde(default, deserialize_with = "present")]
    browser_client_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    browser_callback: Option<Url>,
    #[serde(default, deserialize_with = "present")]
    telegram_auth: Option<TelegramAuthConfig>,
    hosted: HostedConfig,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Oidc,
    Telegram,
}

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn default_listen() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 3000))
}

fn load_config(path: &Path) -> Result<Config, &'static str> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| "Could not read the hosted API configuration")?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err("Hosted API configuration exceeds its size limit");
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        // Serde may append a source position. Only print fixed diagnostics.
        if error
            .to_string()
            .starts_with(GroupChangesConfig::KEEPALIVE_ERROR)
        {
            GroupChangesConfig::KEEPALIVE_ERROR
        } else {
            "Invalid hosted API configuration"
        }
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), &'static str> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or(USAGE)?;
    if args.next().is_some() {
        return Err(USAGE);
    }
    if path == "--help" || path == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut config = load_config(Path::new(&path))?;
    if let Ok(key) = std::env::var("TELEGRAM_API_GROUP_SEND_KEY") {
        config.hosted.set_group_send_key(SecretString::from(key));
    }
    if !config.listen.ip().is_loopback() {
        return Err("The hosted API must bind to loopback behind an HTTPS proxy");
    }
    let (authority, client_id, callback_url) = match (
        config.auth_mode,
        config.authority,
        config.browser_client_id,
        config.browser_callback,
        config.telegram_auth,
    ) {
        (Mode::Oidc, Some(authority), Some(client_id), Some(callback_url), None) => {
            (authority, client_id, callback_url)
        }
        (Mode::Telegram, None, None, None, Some(auth)) => {
            let listener = TcpListener::bind(config.listen)
                .await
                .map_err(|_| "Could not bind the hosted API listener")?;
            return serve_direct(listener, auth, config.hosted, shutdown_signal()).await;
        }
        _ => return Err("Invalid hosted API authentication configuration"),
    };
    let client_secret = SecretString::from(
        std::env::var("TELEGRAM_API_OIDC_SECRET")
            .map_err(|_| "Set TELEGRAM_API_OIDC_SECRET for the hosted API")?,
    );
    let verifier = CredentialVerifier::discover(authority)
        .await
        .map_err(|_| "Could not initialize hosted API identity")?;
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|_| "Could not bind the hosted API listener")?;
    serve_hosted(
        listener,
        verifier,
        BrowserConfig {
            client_id,
            client_secret,
            callback_url,
        },
        config.hosted,
        shutdown_signal(),
    )
    .await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut terminate) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = terminate.recv() => (),
                _ = tokio::signal::ctrl_c() => (),
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
