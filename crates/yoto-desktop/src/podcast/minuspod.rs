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
    pub async fn connect() -> Result<Self> {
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
        let api = Self::from_json(&bytes)?;
        let info: Value = Self::send(api.request(Method::GET, ""))
            .await?
            .json()
            .await?;
        ensure!(
            info["feedType"] == "local"
                && info["slug"] == "spool"
                && info["passthroughEnabled"] != true,
            "MinusPod needs a local feed named spool with processing enabled"
        );
        Ok(api)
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
            self.fetch_cut(&endpoint, uploaded["queued"] == true, path, stop),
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
    async fn fetch_cut(
        &self,
        ep: &str,
        queued: bool,
        path: &Path,
        stop: &AtomicBool,
    ) -> Result<()> {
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
        Ok(())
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
