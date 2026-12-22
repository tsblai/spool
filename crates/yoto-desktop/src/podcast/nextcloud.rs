//! Read-only Nextcloud public-folder WebDAV. Only opaque book IDs enter the restart file.
use super::*;
use collections::{clean, sort_key};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Client, Method};
use std::path::PathBuf;

#[derive(serde::Deserialize, serde::Serialize)]
struct Config {
    url: String,
    password: String,
}
fn path() -> Result<PathBuf> {
    Ok(audiobooks::config()?.with_file_name("nextcloud.json"))
}
fn saved() -> Result<Config> {
    let file = std::fs::File::open(path()?).context("Attach a Nextcloud folder in Settings.")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            file.metadata()?.permissions().mode() & 0o077 == 0,
            "Restrict nextcloud.json permissions to 600"
        );
    }
    Ok(serde_json::from_reader(file)?)
}
pub(crate) fn configured() -> bool {
    path().is_ok_and(|p| p.exists())
}
pub(crate) fn host() -> String {
    saved()
        .ok()
        .and_then(|s| Url::parse(&s.url).ok())
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}
pub(crate) async fn attach(url: String, password: String) -> Result<()> {
    let cfg = Config {
        url: url.trim().to_owned(),
        password,
    };
    let api = Dav::new(&cfg)?;
    api.list(&api.base).await?;
    audiobooks::store(&path()?, &cfg)
}
pub(crate) fn detach() -> Result<()> {
    Ok(std::fs::remove_file(path()?)?)
}

pub(super) struct Dav {
    client: Client,
    base: Url,
    token: String,
    password: String,
}
struct Entry {
    url: Url,
    name: String,
    folder: bool,
    size: u64,
}
impl Dav {
    fn new(c: &Config) -> Result<Self> {
        let mut base = Url::parse(&c.url).context("Paste a Nextcloud folder share link.")?;
        ensure!(
            base.scheme() == "https"
                && base.domain().is_some()
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "Use a direct HTTPS Nextcloud share link"
        );
        let (root, token) = base
            .path()
            .trim_end_matches('/')
            .rsplit_once("/s/")
            .context("Expected a Nextcloud /s/ folder link")?;
        ensure!(
            !token.is_empty()
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "Invalid share token"
        );
        let token = token.to_owned();
        let path = format!("{}/public.php/webdav/", root.trim_end_matches("/index.php"));
        base.set_path(&path);
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self {
            base,
            client,
            token,
            password: c.password.clone(),
        })
    }
    fn request(&self, method: Method, url: &Url) -> Result<reqwest::RequestBuilder> {
        ensure!(
            url.origin() == self.base.origin()
                && url.path().starts_with(self.base.path())
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Unexpected WebDAV path"
        );
        Ok(self
            .client
            .request(method, url.clone())
            .basic_auth(&self.token, Some(&self.password))
            .header("X-Requested-With", "XMLHttpRequest"))
    }
    pub(super) async fn get(&self, url: &Url) -> Result<reqwest::Response> {
        let r = self
            .request(Method::GET, url)?
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            r.status() == 200,
            "Nextcloud download failed ({})",
            r.status()
        );
        Ok(r)
    }
    async fn list(&self, url: &Url) -> Result<Vec<Entry>> {
        let response=self.request(Method::from_bytes(b"PROPFIND")?,url)?
 .header("Depth","1")
 .header("Content-Type","application/xml")
 .body(r#"<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/></d:prop></d:propfind>"#)
 .send().await.map_err(reqwest::Error::without_url)?;
        ensure!(
            response.status() == 207,
            "Nextcloud folder unavailable ({}). Check the link and password.",
            response.status()
        );
        let mut xml = Vec::new();
        write_response(response, &mut xml, 8 << 20, &AtomicBool::new(false)).await?;
        entries(url, std::str::from_utf8(&xml)?)
    }
    fn key(&self, url: &Url) -> String {
        format!("{:x}", Sha256::digest(format!("{}\0{}", self.token, url)))
    }
    async fn book(&self, root: Entry) -> Result<Option<Book>> {
        let id = self.key(&root.url);
        let mut folders = vec![root.url];
        let mut tracks = vec![];
        let mut scanned = 0;
        while let Some(dir) = folders.pop() {
            scanned += 1;
            ensure!(scanned <= 128, "Too many nested folders in {}", root.name);
            for e in self.list(&dir).await? {
                if e.folder {
                    folders.push(e.url);
                } else if collections::audio(&e.name) {
                    tracks.push(e);
                }
            }
        }
        if tracks.is_empty() {
            return Ok(None);
        }
        tracks.sort_by_cached_key(|e| {
            sort_key(&percent_encoding::percent_decode_str(e.url.path()).decode_utf8_lossy())
        });
        let bytes = tracks
            .iter()
            .map(|e| e.size)
            .fold(0u64, u64::saturating_add);
        let tracks = tracks
            .into_iter()
            .enumerate()
            .map(|(i, e)| {
                let ext = e.name.rsplit_once('.').unwrap().1.to_ascii_lowercase();
                let name = format!("{}_nextcloud-{}.{}", i + 1, self.key(&e.url), ext);
                Track {
                    name,
                    url: e.url,
                    title: collections::stem(&e.name),
                    size: e.size,
                }
            })
            .collect();
        Ok(Some(Book {
            id,
            title: clean(&root.name),
            tracks,
            bytes,
        }))
    }
}
fn entries(parent: &Url, xml: &str) -> Result<Vec<Entry>> {
    let doc = roxmltree::Document::parse(xml)?;
    let mut entries = vec![];
    let mut seen = HashSet::new();
    for node in doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name(("DAV:", "response")))
    {
        let href = field(node, "href");
        let url = parent.join(&href)?;
        ensure!(
            url.origin() == parent.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Invalid Nextcloud entry"
        );
        let decode = |s: &str| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8()
                .map(|s| s.into_owned())
        };
        let path = decode(url.path())?;
        let base = decode(parent.path())?;
        if path.trim_end_matches('/') == base.trim_end_matches('/') {
            continue;
        }
        let name = path
            .strip_prefix(&base)
            .context("Entry outside shared folder")?
            .trim_end_matches('/');
        ensure!(
            !name.is_empty() && !name.contains(['/', '\\', '\0']) && !matches!(name, "." | ".."),
            "Invalid Nextcloud child"
        );
        if name.starts_with('.') || !seen.insert(name.to_owned()) {
            continue;
        }
        let folder = node
            .descendants()
            .any(|n| n.has_tag_name(("DAV:", "collection")));
        let size = node
            .descendants()
            .find(|n| n.has_tag_name(("DAV:", "getcontentlength")))
            .and_then(|n| n.text()?.parse().ok())
            .unwrap_or_default();
        entries.push(Entry {
            url,
            name: name.to_owned(),
            folder,
            size,
        });
    }
    Ok(entries)
}
pub(crate) struct Track {
    pub name: String,
    url: Url,
    pub title: String,
    size: u64,
}
// The ordinal is only a sort hint. Inserting an earlier file must not
// cause later tracks to download a second time.
pub(crate) fn local_tracks(media: &[MediaItem]) -> HashSet<&str> {
    media
        .iter()
        .filter_map(|m| {
            let Provenance::LocalFile { name } = &m.provenance;
            name.split_once("_nextcloud-").map(|(_, key)| key)
        })
        .collect()
}
impl Track {
    pub(crate) fn present(&self, local: &HashSet<&str>) -> bool {
        self.name
            .split_once("_nextcloud-")
            .is_some_and(|(_, key)| local.contains(key))
    }
}
pub(crate) struct Book {
    pub id: String,
    pub title: String,
    pub tracks: Vec<Track>,
    pub bytes: u64,
}
pub(crate) async fn browse() -> Result<Vec<Book>> {
    let api = Arc::new(Dav::new(&saved()?)?);
    let dirs = api.list(&api.base).await?;
    let mut books: Vec<Book> = stream::iter(dirs.into_iter().filter(|e| e.folder))
        .map(|dir| {
            let api = api.clone();
            async move { api.book(dir).await }
        })
        .buffer_unordered(4)
        .try_filter_map(|v| async move { Ok(v) })
        .try_collect()
        .await?;
    books.sort_by_cached_key(|b| sort_key(&b.title));
    Ok(books)
}

pub(super) async fn run(
    service: Arc<Session>,
    id: String,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    let api = Arc::new(Dav::new(&saved()?)?);
    let dir = api
        .list(&api.base)
        .await?
        .into_iter()
        .find(|e| e.folder && api.key(&e.url) == id)
        .context("Nextcloud book moved or share changed. Refresh Imports.")?;
    let book = api.book(dir).await?.context("No audio in this folder")?;
    Rules::title(&book.title)?;
    let pending: Vec<_> = {
        let snapshot = service.snapshot().await?;
        let local = local_tracks(&snapshot.media);
        book.tracks
            .into_iter()
            .filter(|t| !t.present(&local))
            .collect()
    };
    let count = pending.len();
    let mut downloads =
        Downloads::new(pending.iter().map(|t| t.url.clone()), stop.clone(), 8 << 30)
            .with_cloud(api);
    for (i, t) in pending.into_iter().enumerate() {
        progress.send_replace(format!("Downloading {} · {} of {count}", book.title, i + 1));
        let temp = downloads.take(&t.url).await?;
        let path = temp.path().join(&t.name);
        tokio::fs::rename(temp.path().join("source"), &path).await?;
        let len = tokio::fs::metadata(&path).await?.len();
        ensure!(
            len > 0 && (t.size == 0 || len == t.size),
            "Incomplete download of {}",
            t.title
        );
        progress.send_replace(format!("Importing {} · {} of {count}", book.title, i + 1));
        let status = tokio::process::Command::new("/usr/bin/python3")
            .args(["-I", "-c", include_str!("../../../yoto-infra/src/album.py")])
            .arg(&path)
            .env("SPOOL_ALBUM", &book.title)
            .kill_on_drop(true)
            .status()
            .await?;
        ensure!(status.success(), "Could not set the album for {}", t.title);
        ensure!(!stop.load(Ordering::Relaxed), "Stopped");
        let media = import_file(&service, &path).await?;
        if media.title == collections::stem(&t.name) {
            service
                .execute(Command::UpdateMedia {
                    media: media.id,
                    metadata: MediaMetadata {
                        title: t.title,
                        author: media.author,
                        tags: media.tags,
                    },
                })
                .await?;
        }
    }
    Ok(format!("{} · {count} files downloaded", book.title))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dav_paths() -> Result<()> {
        let base = Url::parse("https://example.org/public.php/webdav/")?;
        let xml = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/public.php/webdav/</d:href></d:response><d:response><d:href>/public.php/webdav/The%20Wild%20Robot/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response></d:multistatus>"#;
        let kids = entries(&base, xml)?;
        assert_eq!(kids.len(), 1);
        assert!(kids[0].folder);
        assert_eq!(kids[0].name, "The Wild Robot");
        for bad in [
            "https://elsewhere.org/",
            "/public.php/webdav/foo%2fbar/",
            "/another/",
        ] {
            assert!(
                entries(
                    &base,
                    &xml.replace("/public.php/webdav/The%20Wild%20Robot/", bad)
                )
                .is_err()
            );
        }
        Ok(())
    }
    #[tokio::test]
    #[ignore = "Downloads the first two books from the configured share into an isolated library"]
    async fn nextcloud_live() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = root.path().join("library");
        std::fs::create_dir_all(profile.join("assets"))?;
        std::fs::write(profile.join("assets/.plaintext"), "1")?;
        let service = Session::connect(
            profile,
            yoto_infra::media::Tools::at("/usr/bin".into()),
            true,
        )
        .await?;
        let books = browse().await?;
        ensure!(!books.is_empty(), "No folders");
        for book in books.into_iter().take(2) {
            let (tx, _) = tokio::sync::watch::channel(String::new());
            let start = std::time::Instant::now();
            for pass in 0..2 {
                let msg = run(
                    service.clone(),
                    book.id.clone(),
                    Arc::new(AtomicBool::new(false)),
                    tx.clone(),
                )
                .await?;
                if pass == 1 {
                    assert!(msg.contains("· 0 files"));
                }
            }
            let snap = service.snapshot().await?;
            let items: Vec<_> = snap
                .media
                .iter()
                .filter(|m| m.library_group().1 == book.title)
                .collect();
            assert_eq!(items.len(), book.tracks.len());
            assert!(
                items
                    .iter()
                    .all(|m| m.library_key() == items[0].library_key())
            );
            eprintln!(
                "{} files, {} bytes in {:?}",
                items.len(),
                book.bytes,
                start.elapsed()
            );
        }
        Ok(())
    }
}
