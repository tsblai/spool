//! A dedicated local MinusPod feed holds audio only while a job runs.
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Method, RequestBuilder, Url, multipart};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub struct MinusPod {
    client: Client,
    feed: String,
    token: String,
}

fn config_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".config")))
        .map(|p| p.join("spool/minuspod.json"))
}

pub fn configured() -> bool {
    config_path().is_some_and(|p| p.is_file())
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Community {
    pub consent: Option<String>,
    pub frequency: String,
    pub community_patterns_matching_enabled: bool,
    pub last_success_at: Option<String>,
}
pub struct Status {
    pub url: String,
    pub community: Community,
    pub provider: String,
}
impl MinusPod {
    fn base(&self) -> &str {
        self.feed.strip_suffix("/api/v1/feeds/spool").unwrap()
    }
    pub fn saved_url() -> Option<String> {
        Self::saved().ok().map(|api| api.base().to_owned())
    }
    fn candidate(url: &str, token: &str) -> Result<Self> {
        let url = url.trim().trim_end_matches('/');
        if token.trim().is_empty() {
            let saved = Self::saved().context("Enter an API token")?;
            ensure!(
                url == saved.base(),
                "Enter a new token when changing servers"
            );
            return Ok(saved);
        }
        Self::from_json(&serde_json::to_vec(
            &serde_json::json!({"url":url,"token":token.trim()}),
        )?)
    }
    fn persist(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("Missing configuration directory")?;
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        serde_json::to_writer(
            &mut tmp,
            &serde_json::json!({"url":self.base(),"token":self.token}),
        )?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }
    fn endpoint(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}/api/v1/{path}", self.base()))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
    }
    async fn community(&self) -> Result<Community> {
        Ok(
            Self::send(self.endpoint(Method::GET, "settings/community-sync"))
                .await?
                .json()
                .await?,
        )
    }
    async fn status(&self) -> Result<Status> {
        let community = self.community().await?;
        let settings: Value = Self::send(self.endpoint(Method::GET, "settings"))
            .await?
            .json()
            .await?;
        let provider = settings["llmProvider"]["value"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        Ok(Status {
            url: self.base().into(),
            community,
            provider,
        })
    }
    pub async fn save_connection(url: String, token: String) -> Result<Status> {
        let api = Self::candidate(&url, &token)?;
        api.verify().await?;
        let status = api.status().await?;
        api.persist(&config_path().context("No configuration directory")?)?;
        Ok(status)
    }
    pub async fn inspect() -> Result<Status> {
        Self::connect().await?.status().await
    }
    async fn apply(&self, changes: &Community) -> Result<()> {
        let current = self.community().await?;
        ensure!(
            current.consent.as_deref() != Some("contribute"),
            "Manage contribution settings in MinusPod"
        );
        let mut body = serde_json::json!({
            "frequency":changes.frequency,
            "communityPatternsMatchingEnabled":changes.community_patterns_matching_enabled
        });
        if let Some(consent) = &changes.consent {
            ensure!(
                matches!(consent.as_str(), "receive" | "neither"),
                "Manage contribution settings in MinusPod"
            );
            body["consent"] = serde_json::json!(consent);
        }
        Self::send(
            self.endpoint(Method::PUT, "settings/community-sync")
                .json(&body),
        )
        .await?;
        Ok(())
    }
    pub async fn configure(expected: String, changes: Option<Community>) -> Result<Status> {
        let api = Self::connect().await?;
        ensure!(
            api.base() == expected,
            "Server changed. Refresh before continuing."
        );
        if let Some(changes) = changes {
            api.apply(&changes).await?;
        } else {
            Self::send(
                api.endpoint(Method::POST, "community-patterns/sync")
                    .json(&serde_json::json!({"full":false})),
            )
            .await?;
        }
        api.status().await
    }
}
impl MinusPod {
    fn from_json(bytes: &[u8]) -> Result<Self> {
        let config: Value =
            serde_json::from_slice(bytes).context("Invalid MinusPod configuration")?;
        let base = Url::parse(config["url"].as_str().context("Missing MinusPod URL")?)?;
        ensure!(
            (base.scheme() == "https"
                || (base.scheme() == "http" && base.host_str() == Some("127.0.0.1")))
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "Use HTTPS or a loopback SSH tunnel for MinusPod"
        );
        let token = config["token"]
            .as_str()
            .filter(|s| s.starts_with("mp_") && s.len() > 4)
            .context("Missing MinusPod API token")?
            .to_owned();
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(90))
            .timeout(Duration::from_secs(1800))
            .build()?;
        Ok(Self {
            client,
            feed: format!("{}/api/v1/feeds/spool", base.as_str().trim_end_matches('/')),
            token,
        })
    }
    fn saved() -> Result<Self> {
        let path = config_path().context("Missing configuration directory")?;
        let f =
            std::fs::File::open(&path).context("Configure ~/.config/spool/minuspod.json first")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                f.metadata()?.permissions().mode() & 0o077 == 0,
                "Restrict minuspod.json permissions to 600"
            );
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut &f, &mut bytes)?;
        Self::from_json(&bytes)
    }
    pub async fn connect() -> Result<Self> {
        let api = Self::saved()?;
        api.verify().await?;
        Ok(api)
    }
    async fn verify(&self) -> Result<()> {
        let info: Value = Self::send(
            self.request(Method::GET, "")
                .timeout(Duration::from_secs(15)),
        )
        .await?
        .json()
        .await?;
        ensure!(
            info["feedType"] == "local"
                && info["slug"] == "spool"
                && info["passthroughEnabled"] != true
                && info["skipAdDetection"] != true,
            "MinusPod needs a local feed named spool with processing enabled"
        );
        Ok(())
    }
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.feed))
            .bearer_auth(&self.token)
    }
    async fn send(req: RequestBuilder) -> Result<reqwest::Response> {
        let r = req
            .send()
            .await
            .context("MinusPod unavailable. Check the server and tunnel.")?;
        ensure!(
            r.status().is_success(),
            "MinusPod returned HTTP {}. Check the token and local feed.",
            r.status()
        );
        Ok(r)
    }
    pub async fn strip(&self, path: &Path, mp3: bool, stop: &AtomicBool) -> Result<()> {
        let converted = path.with_extension("input.mp3");
        let audio = if mp3 {
            path
        } else {
            let tools = yoto_infra::media::Tools::bundled()?;
            let status = tokio::process::Command::new(tools.ffmpeg)
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-protocol_whitelist",
                    "file",
                    "-i",
                ])
                .arg(path)
                .args(["-map", "0:a:0", "-vn", "-c:a", "libmp3lame", "-b:a", "192k"])
                .arg(&converted)
                .kill_on_drop(true)
                .status()
                .await?;
            ensure!(status.success(), "Could not convert audio for MinusPod");
            &converted
        };
        self.process(audio, Some(path), stop).await.map(|_| ())
    }

    pub(super) async fn transcript(&self, clip: &Path, stop: &AtomicBool) -> Result<Value> {
        self.process(clip, None, stop).await
    }

    async fn process(
        &self,
        audio: &Path,
        output: Option<&Path>,
        stop: &AtomicBool,
    ) -> Result<Value> {
        ensure!(!stop.load(Ordering::Relaxed), "Stopped");
        let file = multipart::Part::file(audio)
            .await?
            .file_name("episode.mp3")
            .mime_str("audio/mpeg")?;
        let form = multipart::Form::new()
            .part("audio", file)
            .text("title", "Spool import");
        let uploaded: Value = Self::send(self.request(Method::POST, "/episodes").multipart(form))
            .await?
            .json()
            .await?;
        let id = uploaded["episodeId"]
            .as_str()
            .context("Missing MinusPod episode ID")?;
        ensure!(
            !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()),
            "Invalid MinusPod episode ID"
        );
        let endpoint = format!("/episodes/{id}");
        let processed = tokio::time::timeout(
            Duration::from_secs(6 * 3600),
            self.fetch_result(&endpoint, uploaded["queued"] == true, output, stop),
        )
        .await
        .context("MinusPod timed out")
        .and_then(|r| r);
        if processed.is_err() {
            let _ = self
                .request(Method::POST, &format!("{endpoint}/cancel"))
                .send()
                .await;
        }
        let cleanup = Self::send(self.request(Method::DELETE, &endpoint))
            .await
            .context("Could not remove temporary MinusPod episode. Check the spool feed.")?;
        ensure!(
            cleanup.status() == 200,
            "MinusPod cleanup is pending. Check the spool feed."
        );
        processed
    }
    async fn fetch_result(
        &self,
        ep: &str,
        queued: bool,
        output: Option<&Path>,
        stop: &AtomicBool,
    ) -> Result<Value> {
        if !queued {
            Self::send(
                self.request(Method::POST, &format!("{ep}/reprocess"))
                    .json(&serde_json::json!({})),
            )
            .await?;
        }
        loop {
            ensure!(!stop.load(Ordering::Relaxed), "Stopped");
            let info: Value = Self::send(self.request(Method::GET, ep))
                .await?
                .json()
                .await?;
            ensure!(
                info["awaitingApproval"] != true && info["passthroughEnabled"] != true,
                "MinusPod requires review or has processing disabled"
            );
            match info["status"].as_str() {
                Some("completed") => break,
                Some("pending" | "processing" | "discovered" | "queued" | "deferred") => {
                    tokio::time::sleep(Duration::from_secs(4)).await
                }
                _ => bail!("MinusPod could not process this episode. Check its processing log."),
            }
        }
        let Some(path) = output else {
            return Ok(
                Self::send(self.request(Method::GET, &format!("{ep}/original-segments")))
                    .await?
                    .json()
                    .await?,
            );
        };
        let response =
            Self::send(self.request(Method::GET, &format!("{ep}/processed.mp3"))).await?;
        ensure!(
            response.status() == 200
                && response
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|s| s.starts_with("audio/")),
            "Expected processed audio from MinusPod"
        );
        let cut = path.with_extension("cut.mp3");
        super::write_response(
            response,
            tokio::fs::File::create(&cut).await?,
            512 << 20,
            stop,
        )
        .await?;
        ensure!(
            tokio::fs::metadata(&cut).await?.len() > 0,
            "MinusPod returned empty audio"
        );
        tokio::fs::rename(cut, path).await?;
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cleanup_and_no_fallback() -> Result<()> {
        use serde_json::json;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{header, method, path as route},
        };
        for ok in [true, false] {
            let server = MockServer::start().await;
            let api = MinusPod::from_json(&serde_json::to_vec(
                &json!({"url":server.uri(),"token":"mp_dummy"}),
            )?)?;
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("audio.mp3");
            std::fs::write(&path, b"raw")?;
            let ep = "/api/v1/feeds/spool/episodes/s01e01";
            let mock = |verb: &str, endpoint: &str| {
                Mock::given(method(verb))
                    .and(route(endpoint))
                    .and(header("authorization", "Bearer mp_dummy"))
            };
            mock("POST", "/api/v1/feeds/spool/episodes")
                .respond_with(
                    ResponseTemplate::new(201)
                        .set_body_json(json!({"episodeId":"s01e01","queued":false})),
                )
                .expect(1)
                .mount(&server)
                .await;
            mock("POST", &format!("{ep}/reprocess"))
                .respond_with(ResponseTemplate::new(202))
                .expect(1)
                .mount(&server)
                .await;
            mock("GET", ep)
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"status":if ok {"completed"}else{"failed"}})),
                )
                .expect(1)
                .mount(&server)
                .await;
            mock("GET", &format!("{ep}/processed.mp3"))
                .respond_with(ResponseTemplate::new(200).set_body_raw("cut", "audio/mpeg"))
                .expect(if ok { 1 } else { 0 })
                .mount(&server)
                .await;
            mock("POST", &format!("{ep}/cancel"))
                .respond_with(ResponseTemplate::new(200))
                .expect(if ok { 0 } else { 1 })
                .mount(&server)
                .await;
            mock("DELETE", ep)
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"deleted":1})))
                .expect(1)
                .mount(&server)
                .await;
            let result = api.strip(&path, true, &AtomicBool::new(false)).await;
            assert_eq!(result.is_ok(), ok, "{result:?}");
            assert_eq!(std::fs::read(&path)?, if ok { b"cut" } else { b"raw" });
        }
        Ok(())
    }

    #[tokio::test]
    async fn service_settings_roundtrip() -> Result<()> {
        use serde_json::json;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, header, method, path},
        };
        let server = MockServer::start().await;
        let api = MinusPod::candidate(&server.uri(), "mp_example")?;
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("minuspod.json");
        api.persist(&file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(
            MinusPod::from_json(&std::fs::read(&file)?)?.base(),
            server.uri()
        );
        for (endpoint, body) in [
            (
                "feeds/spool",
                json!({"feedType":"local","slug":"spool","processingMode":"standard"}),
            ),
            ("settings", json!({"llmProvider":{"value":"none"}})),
            (
                "settings/community-sync",
                json!({"consent":"receive","frequency":"daily","communityPatternsMatchingEnabled":true,"lastSuccessAt":null}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/{endpoint}")))
                .and(header("authorization", "Bearer mp_example"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        api.verify().await?;
        let mut status = api.status().await?;
        assert_eq!(status.provider, "none");
        status.community.frequency = "weekly".into();
        Mock::given(method("PUT")).and(path("/api/v1/settings/community-sync")).and(body_json(json!({"consent":"receive","frequency":"weekly","communityPatternsMatchingEnabled":true}))).respond_with(ResponseTemplate::new(200)).expect(1).mount(&server).await;
        api.apply(&status.community).await?;
        Ok(())
    }
    #[test]
    fn requires_private_or_tls_endpoint() {
        for url in [
            "http://hostserver",
            "https://a:b@example.org",
            "file:///tmp/test",
            "http://127.0.0.1.evil.example",
        ] {
            assert!(
                MinusPod::from_json(
                    &serde_json::to_vec(&serde_json::json!({"url":url,"token":"mp_sample"}))
                        .unwrap()
                )
                .is_err()
            );
        }
        assert!(MinusPod::from_json(br#"{"url":"https://example.org"}"#).is_err());
    }
    #[tokio::test]
    #[ignore = "Requires a configured MinusPod service and synthetic MP3"]
    async fn live_cut() -> Result<()> {
        let api = MinusPod::connect().await?;
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("test.audio");
        std::fs::copy(std::env::var("SPOOL_TEST_AD_MP3")?, &path)?;
        let tools = yoto_infra::media::Tools::bundled()?;
        let before = tools.probe(&path)?.duration.seconds();
        api.strip(&path, true, &AtomicBool::new(false)).await?;
        let after = tools.probe(&path)?.duration.seconds();
        println!("Before {before}s, after {after}s");
        ensure!(after > 0. && after < before, "Expected a shorter cut");
        Ok(())
    }
}
