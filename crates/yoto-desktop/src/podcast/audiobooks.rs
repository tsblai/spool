//! The remote queue owns the source once submitted. Local receipts contain only
//! the server, digest and display title. No plaintext books in the library.
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use yoto_domain::Provenance;
use yoto_infra::Session;

#[derive(Serialize, Deserialize)]
struct Connection {
    url: String,
    token: String,
}

pub(super) fn config() -> Result<PathBuf> {
    Ok(std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".config")))
        .context("Missing home directory")?
        .join("spool/audiobooks.json"))
}
pub(super) fn store(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("Invalid configuration path")?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut temp, value)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}
fn saved() -> Result<Connection> {
    Ok(serde_json::from_slice(&std::fs::read(config()?).context(
        "Configure the audiobook server in Settings first.",
    )?)?)
}
pub fn saved_url() -> String {
    saved().map(|s| s.url).unwrap_or_default()
}
struct Api {
    config: Connection,
    client: Client,
}
impl Api {
    fn new(config: Connection) -> Result<Self> {
        let u = Url::parse(&config.url)?;
        ensure!(
            u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
                && (u.scheme() == "https"
                    || (u.scheme() == "http"
                        && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))),
            "Use HTTPS or a localhost SSH tunnel"
        );
        Ok(Self {
            config,
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(8))
                .read_timeout(Duration::from_secs(60))
                .build()?,
        })
    }
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.config.url))
            .bearer_auth(&self.config.token)
    }
}
#[derive(Deserialize)]
struct Status {
    status: String,
}

pub async fn save(url: String, token: String) -> Result<()> {
    let url = url.trim().trim_end_matches('/').to_string();
    let token = if token.trim().is_empty() {
        let old = saved().context("Enter the server token")?;
        ensure!(old.url == url, "Enter the new server's token");
        old.token
    } else {
        token.trim().to_string()
    };
    let api = Api::new(Connection { url, token })?;
    let reply = api
        .request(Method::GET, "/health")
        .timeout(Duration::from_secs(12))
        .send()
        .await?
        .error_for_status()?
        .json::<Status>()
        .await?;
    ensure!(
        reply.status == "spool-books-v1",
        "Expected the Spool audiobook job server"
    );
    store(&config()?, &api.config)
}

#[derive(Serialize, Deserialize)]
struct Job {
    url: String,
    title: String,
    id: String,
}
fn queue(profile: &Path) -> PathBuf {
    profile.join("audiobook-jobs")
}
pub fn pending(profile: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(queue(profile))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect()
}
pub fn is_book(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("epub") || e.eq_ignore_ascii_case("txt"))
}
pub async fn run(
    service: Arc<Session>,
    path: PathBuf,
    resume: bool,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    convert(Api::new(saved()?)?, service, path, resume, progress).await
}

async fn convert(
    api: Api,
    service: Arc<Session>,
    path: PathBuf,
    resume: bool,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    // A folder may contain hundreds of books. Limit in-memory sources independently
    // of the number of jobs waiting for the model.
    static UPLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let slot = UPLOADS.acquire().await?;
    let (job, upload) = if resume {
        let job: Job = serde_json::from_slice(&tokio::fs::read(&path).await?)?;
        ensure!(
            job.url == api.config.url,
            "Reconnect the original audiobook server to resume"
        );
        ensure!(
            job.id.len() == 64 && job.id.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid job ID"
        );
        (job, None)
    } else {
        ensure!(is_book(&path), "Expected TXT or EPUB");
        let ext = path
            .extension()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase();
        let title = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .take(150)
            .collect::<String>();
        let meta = tokio::fs::metadata(&path).await?;
        ensure!(
            meta.is_file() && (1..=64 << 20).contains(&meta.len()),
            "Book must be between 1 byte and 64 MiB"
        );
        let bytes = tokio::fs::read(&path).await?;
        let id = format!(
            "{:x}",
            Sha256::new()
                .chain_update(ext.as_bytes())
                .chain_update(&bytes)
                .finalize()
        );
        (
            Job {
                url: api.config.url.clone(),
                title,
                id,
            },
            Some((ext, bytes)),
        )
    };
    let title = &job.title;
    let dir = queue(service.profile());
    std::fs::create_dir_all(&dir)?;
    let receipt = dir.join(format!("{}.json", job.id));
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(receipt.with_extension("lock"))?;
    lock.try_lock().context("This book is already queued")?;
    let endpoint = format!("/jobs/{}", job.id);
    let name = format!("tts-{}.m4b", job.id);
    let local = service
        .snapshot()
        .await?
        .media
        .iter()
        .any(|m| matches!(&m.provenance,Provenance::LocalFile{name:n} if n==&name));
    if local && !receipt.exists() {
        return Ok(format!("{title} · already in Library"));
    }
    if let Some((ext, bytes)) = upload
        && !local
    {
        progress.send_replace(format!("{title} · uploading"));
        store(&receipt, &job)?;
        let encoded = title
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        api.request(Method::PUT, &format!("{endpoint}/{ext}"))
            .header("X-Book-Title", encoded)
            .timeout(Duration::from_secs(180))
            .body(bytes)
            .send()
            .await?
            .error_for_status()?
            .json::<Status>()
            .await?;
    }
    drop(slot);
    if !local {
        loop {
            let response = api.request(Method::GET, &endpoint).send().await;
            match response {
                Ok(r) if r.status().is_success() => {
                    let status = r.json::<Status>().await?.status;
                    match status.as_str() {
                        "ready" => break,
                        "failed" => {
                            bail!("Conversion failed. Check server logs and import the book again.")
                        }
                        _ => progress.send_replace(format!("{title} · {status}")),
                    };
                }
                Ok(r) if r.status().is_client_error() => bail!(
                    "Server returned {}. Check Settings and import the book again.",
                    r.status()
                ),
                _ => {
                    progress.send_replace(format!("{title} · reconnecting…"));
                }
            }
            tokio::time::sleep(Duration::from_secs(6)).await;
        }
        progress.send_replace(format!("{title} · downloading audiobook"));
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join(name);
        let response = api
            .request(Method::GET, &format!("{endpoint}/audio"))
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.status() == 200
                && response
                    .content_length()
                    .is_some_and(|n| n > 0 && n <= 8 << 30),
            "Unexpected audiobook response"
        );
        super::write_response(
            response,
            tokio::fs::File::create(&file).await?,
            8 << 30,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .await?;
        progress.send_replace(format!("{title} · importing M4B"));
        super::import_file(&service, &file).await?;
    }
    let cleanup = api.request(Method::DELETE, &endpoint).send().await?;
    ensure!(
        cleanup.status().is_success() || cleanup.status() == 404,
        "Imported, but server cleanup needs a retry"
    );
    tokio::fs::remove_file(receipt).await?;
    Ok(format!("{title} · in Library"))
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn audiobook_round_trip() -> Result<()> {
    use tokio::io::AsyncBufReadExt;
    let dir = tempfile::tempdir()?;
    let mut server = tokio::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/audiobooks/test_server.py"
        ))
        .arg(dir.path().join("server"))
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let addr = tokio::io::BufReader::new(server.stdout.take().unwrap())
        .lines()
        .next_line()
        .await?
        .context("Server failed")?;
    let url = format!("http://{}", addr.split_whitespace().last().unwrap());
    let api = || {
        Api::new(Connection {
            url: url.clone(),
            token: "integration-test-token".into(),
        })
    };
    let service = Session::connect(
        dir.path().join("profile"),
        yoto_infra::media::Tools::at("/usr/bin".into()),
        true,
    )
    .await?;
    let path = dir.path().join("A Story.txt");
    tokio::fs::write(&path, "One sunny morning.").await?;
    let (tx, _rx) = tokio::sync::watch::channel(String::new());
    let msg = tokio::time::timeout(
        Duration::from_secs(30),
        convert(api()?, service.clone(), path.clone(), false, tx.clone()),
    )
    .await??;
    assert!(msg.contains("in Library"));
    assert!(pending(service.profile()).is_empty());
    assert_eq!(std::fs::read_dir(dir.path().join("server"))?.count(), 0);
    assert!(
        convert(api()?, service.clone(), path, false, tx)
            .await?
            .contains("already")
    );
    let snapshot = service.snapshot().await?;
    assert_eq!(snapshot.media.len(), 1);
    assert_eq!(snapshot.media[0].library_group().1, "A Story");
    service.shutdown();
    server.kill().await?;
    Ok(())
}
