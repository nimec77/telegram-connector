use serde_json::{Value, json};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub const SECRET: &str = "fictional-backend-secret-for-loopback-only";

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub issuer: TcpListener,
    pub url: String,
    pub config: Value,
}

impl Fixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let issuer = TcpListener::bind("127.0.0.1:0").unwrap();
        issuer.set_nonblocking(true).unwrap();
        let listen = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let config = json!({
            "listen": listen.to_string(),
            "authority": {
                "issuer": format!("https://{}", issuer.local_addr().unwrap()),
                "api_audience":"https://api.example/v1", "mcp_audience":"https://gateway.example/mcp",
                "gateway_actor":"gateway", "algorithms":["RS256"]
            },
            "browser_client_id":"owner", "browser_callback":"https://api.example/auth/callback",
            "hosted": {
                "data_root":root.path().join("private"),
                "telegram":{"api_id":1,"api_hash":"sentinel-hash"},
                "registered_clients":["app"], "eligible_channels":[], "eligible_groups":[],
                "group_text_clients":{"app":[]}
            }
        });
        Self {
            root,
            issuer,
            url: format!("http://{listen}"),
            config,
        }
    }

    pub fn direct(&mut self) {
        for field in ["authority", "browser_callback", "browser_client_id"] {
            self.config.as_object_mut().unwrap().remove(field);
        }
        self.config["auth_mode"] = json!("telegram");
        self.config["telegram_auth"] = json!({"public_origin":"https://api.example",
            "clients":{"app":{"name":"App","redirect_uri":"https://app.example/callback",
            "secret_env":"TEST_CONNECTOR_SECRET"}}});
    }

    pub fn command(&self) -> Command {
        let path = self.root.path().join("test.json");
        std::fs::write(&path, self.config.to_string()).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_telegram-api"));
        cmd.arg(path)
            .env_remove("TELEGRAM_API_OIDC_SECRET")
            .env_remove("TELEGRAM_API_GROUP_SEND_KEY")
            .env("TEST_CONNECTOR_SECRET", SECRET)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .env("RUST_LOG", "trace");
        cmd
    }

    pub fn failure(&self, oidc: bool) -> String {
        let mut cmd = self.command();
        if oidc {
            cmd.env("TELEGRAM_API_OIDC_SECRET", "sentinel-oidc");
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!stderr.contains("sentinel") && !stderr.contains(SECRET));
        stderr
    }
}

pub struct Server(pub Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub async fn start(f: &Fixture) -> (Server, reqwest::Client) {
    let mut server = Server(
        f.command()
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            assert!(
                server.0.try_wait().unwrap().is_none(),
                "direct startup failed"
            );
            if let Ok(response) = client.get(format!("{}/readyz", f.url)).send().await {
                assert_eq!(response.status(), 204);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    (server, client)
}
