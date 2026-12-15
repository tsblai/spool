//! Import RSS enclosures through Spool's normal local media and playlist commands.
use anyhow::{Context, Result, bail, ensure};
use chrono::DateTime;
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use yoto_domain::{
    ImportSelection, JobRequest, JobState, MediaItem, MediaMetadata, MediaTime, Provenance, Rules,
    TrimRange, plan_chapters,
};
use yoto_infra::{Command, Reply, Session};

struct Episode {
    title: String,
    id: String,
    url: Url,
    date: Option<i64>,
}
#[derive(Default)]
struct Feed {
    title: String,
    episodes: Vec<Episode>,
    skipped: usize,
}

fn field(node: roxmltree::Node<'_, '_>, key: &str) -> String {
    node.children()
        .find(|n| n.has_tag_name(key))
        .and_then(|n| n.text())
        .unwrap_or("")
        .trim()
        .to_owned()
}
fn title(node: roxmltree::Node<'_, '_>, fallback: &str) -> String {
    let text = field(node, "title");
    if text.is_empty() {
        return fallback.into();
    }
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(Rules::TITLE_MAX)
        .collect()
}
impl Feed {
    fn page(&mut self, xml: &str, base: &Url) -> Result<Option<Url>> {
        let doc = roxmltree::Document::parse_with_options(
            xml,
            roxmltree::ParsingOptions {
                nodes_limit: 500_000,
                ..Default::default()
            },
        )?;
        let channel = doc
            .root_element()
            .children()
            .find(|n| n.has_tag_name("channel"))
            .context("Use an RSS feed URL, not a podcast website")?;
        if self.title.is_empty() {
            self.title = title(channel, "Podcast")
        }
        for item in channel.children().filter(|n| n.has_tag_name("item")) {
            let enclosure = item.children().find(|n| {
                n.has_tag_name("enclosure")
                    && n.attribute("type")
                        .is_none_or(|t| t.starts_with("audio/") || t == "application/octet-stream")
            });
            let Some(url) = enclosure
                .and_then(|n| n.attribute("url"))
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| base.join(s.trim()).ok())
            else {
                self.skipped += 1;
                continue;
            };
            let guid = field(item, "guid");
            let published = field(item, "pubDate");
            let date = DateTime::parse_from_rfc2822(&published)
                .or_else(|_| DateTime::parse_from_rfc3339(&published))
                .or_else(|_| DateTime::parse_from_rfc3339(&field(item, "date")))
                .ok()
                .map(|d| d.timestamp());
            self.episodes.push(Episode {
                title: title(item, &format!("Episode {}", self.episodes.len() + 1)),
                id: if guid.is_empty() {
                    url.to_string()
                } else {
                    guid
                },
                url,
                date,
            });
        }
        channel
            .children()
            .find(|n| n.has_tag_name("link") && n.attribute("rel") == Some("next"))
            .map(|n| Ok(base.join(n.attribute("href").context("Invalid next page")?)?))
            .transpose()
    }
    fn order(&mut self, newest: bool) {
        let mut seen = HashSet::new();
        self.episodes.retain(|e| seen.insert(e.id.clone()));
        self.episodes.sort_by_key(|e| {
            (
                e.date.is_none(),
                e.date.map(|d| if newest { -d } else { d }),
            )
        });
        if !newest {
            let start = self.episodes.partition_point(|e| e.date.is_some());
            self.episodes[start..].reverse();
        }
    }
}

// Resolve and check each hop, including redirects from podcast tracking services.
async fn get(mut url: Url) -> Result<reqwest::Response> {
    for _ in 0..12 {
        ensure!(
            url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
            "Use an HTTPS podcast URL"
        );
        let host = url.domain().context("Use a public DNS name")?;
        let addresses: Vec<_> = tokio::net::lookup_host((host, url.port().unwrap_or(443)))
            .await?
            .filter(|a| match a.ip().to_canonical() {
                std::net::IpAddr::V4(ip) => {
                    !(ip.is_private()
                        || ip.is_loopback()
                        || ip.is_link_local()
                        || ip.is_unspecified()
                        || ip.is_multicast()
                        || ip.octets()[0] == 0
                        || ip.octets()[0] >= 240
                        || ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]))
                }
                std::net::IpAddr::V6(ip) => ip.segments()[0] & 0xe000 == 0x2000,
            })
            .collect();
        ensure!(!addresses.is_empty(), "A public podcast host is required");
        let client = reqwest::Client::builder()
            .no_proxy()
            .resolve_to_addrs(host, &addresses)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Spool/1.0 podcast importer")
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(45))
            .build()?;
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if response.status().is_redirection() {
            url = url.join(
                response
                    .headers()
                    .get("location")
                    .context("Missing redirect")?
                    .to_str()?,
            )?;
        } else {
            ensure!(
                response.status().is_success(),
                "Podcast server returned {}",
                response.status()
            );
            return Ok(response);
        }
    }
    bail!("Too many redirects")
}
async fn download(
    url: Url,
    mut out: impl tokio::io::AsyncWrite + Unpin,
    limit: u64,
    stop: &AtomicBool,
) -> Result<Url> {
    let mut response = get(url).await?;
    let mut bytes = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(!stop.load(Ordering::Relaxed), "Stopped");
        bytes += chunk.len() as u64;
        ensure!(bytes <= limit, "Download exceeds {} MiB", limit >> 20);
        out.write_all(&chunk).await?;
    }
    out.flush().await?;
    Ok(response.url().clone())
}

async fn import_file(service: &Session, path: &std::path::Path) -> Result<MediaItem> {
    service
        .execute(Command::Import(vec![ImportSelection::LocalFile {
            path: path.into(),
        }]))
        .await?;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let snapshot = service.snapshot().await?;
        if let Some(media)=snapshot.media.into_iter().find(|m|matches!(&m.provenance,Provenance::LocalFile{name} if Some(std::ffi::OsStr::new(name))==path.file_name())){
            return Ok(media)
        }
        for job in snapshot.jobs {
            if matches!(job.request,JobRequest::Import{selection:ImportSelection::LocalFile{path:ref p}} if p==path)
            {
                match job.state {
                    JobState::Failed { failure } => bail!("{failure}"),
                    JobState::Cancelled => bail!("Cancelled"),
                    _ => {}
                }
            }
        }
    }
}
fn batches(items: &[MediaItem]) -> Result<Vec<Vec<&MediaItem>>> {
    let mut lists = Vec::new();
    let (mut tracks, mut duration) = (0, 0);
    for item in items {
        let length = item.info.duration;
        let trim = TrimRange::new(MediaTime::ZERO, length, length)?;
        let count: usize = plan_chapters(trim, &item.chapters)
            .iter()
            .map(|p| p.ranges.len())
            .sum();
        ensure!(
            length.micros() <= Rules::CARD_MICROS_MAX && count <= Rules::TRACKS_MAX,
            "{} exceeds one card. Split this episode manually.",
            item.title
        );
        if lists.is_empty()
            || tracks + count > Rules::TRACKS_MAX
            || duration + length.micros() > Rules::CARD_MICROS_MAX
        {
            lists.push(Vec::new());
            tracks = 0;
            duration = 0;
        }
        lists.last_mut().unwrap().push(item);
        tracks += count;
        duration += length.micros();
    }
    Ok(lists)
}
async fn playlists(service: &Session, show: &str, items: &[MediaItem]) -> Result<usize> {
    let lists = batches(items)?;
    for (i, list) in lists.iter().enumerate() {
        let suffix = if lists.len() > 1 {
            format!(" · {}/{}", i + 1, lists.len())
        } else {
            String::new()
        };
        let name = show
            .chars()
            .take(Rules::TITLE_MAX - suffix.chars().count())
            .collect::<String>()
            + &suffix;
        let Reply::OpenedPlaylist(playlist) = service.execute(Command::NewPlaylist(name)).await?
        else {
            bail!("Could not create playlist")
        };
        let media = list
            .iter()
            .map(|m| Ok((m.id, *m.recipes.first().context("Missing episode audio")?)))
            .collect::<Result<_>>()?;
        service
            .execute(Command::AddMedia {
                playlist,
                media,
                part_title: Some("{title} — {part}/{parts}".into()),
                mark_title: None,
                chapter: None,
            })
            .await?;
    }
    Ok(lists.len())
}

fn safe_name(value: &str) -> String {
    let mut name = String::new();
    for c in value.trim().trim_matches('.').chars() {
        if name.len() + c.len_utf8() > 180 {
            break;
        }
        name.push(if c.is_control() || matches!(c, '/' | '\\') {
            '_'
        } else {
            c
        });
    }
    if name.trim().is_empty() {
        "Untitled".into()
    } else {
        name
    }
}

async fn audio_extension(path: &std::path::Path) -> Result<&'static str> {
    let mut h = [0; 12];
    tokio::fs::File::open(path)
        .await?
        .read_exact(&mut h)
        .await?;
    Ok(match &h[..4] {
        b"OggS" => "ogg",
        b"fLaC" => "flac",
        b"RIFF" => "wav",
        _ if &h[4..8] == b"ftyp" => "m4a",
        _ if h[0] == 255 && h[1] & 246 == 240 => "aac",
        _ if h.starts_with(b"ID3") || h[0] == 255 && h[1] & 224 == 224 => "mp3",
        _ => bail!("Unsupported podcast audio format"),
    })
}

async fn episode(
    service: &Session,
    folder: &std::path::Path,
    show: &str,
    source: &str,
    e: &Episode,
    library: &mut HashMap<String, MediaItem>,
    stop: &AtomicBool,
) -> Result<MediaItem> {
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{}\0{}", source.trim(), e.id))
    );
    let key = format!("podcast-{digest}");
    let name = format!("{key}.audio");
    let stem = format!("{} [{}]", safe_name(&e.title), &digest[..12]);
    tokio::fs::create_dir_all(folder)
        .await
        .context("Cannot create podcast folder in ~/Audio")?;
    let tmp = tempfile::tempdir_in(folder)?;
    let path = tmp.path().join(name.clone());
    let mut m = if let Some(m) = library.remove(&name) {
        for ext in ["mp3", "aac", "m4a", "ogg", "flac", "wav"] {
            let existing = folder.join(format!("{stem}.{ext}"));
            if let Ok(meta) = tokio::fs::symlink_metadata(&existing).await {
                ensure!(
                    meta.is_file() && meta.len() == m.info.bytes,
                    "Existing audio file differs. Move it before retrying."
                );
                return Ok(m);
            }
        }
        service
            .execute(Command::Export {
                media: m.id,
                destination: path.clone(),
            })
            .await?;
        m
    } else {
        download(
            e.url.clone(),
            tokio::fs::File::create(&path).await?,
            512 << 20,
            stop,
        )
        .await?;
        audio_extension(&path).await?;
        tokio::time::timeout(Duration::from_secs(3600), import_file(service, &path)).await??
    };
    if m.title == key {
        service
            .execute(Command::UpdateMedia {
                media: m.id,
                metadata: MediaMetadata {
                    title: e.title.clone(),
                    author: show.into(),
                    tags: vec![],
                },
            })
            .await?;
        m.title = e.title.clone();
    }
    // Publish the completed file atomically without replacing a user's existing file.
    let ext = audio_extension(&path).await?;
    tokio::fs::hard_link(&path, folder.join(format!("{stem}.{ext}")))
        .await
        .context("Cannot save podcast in ~/Audio. Check permissions or existing files.")?;
    Ok(m)
}

pub async fn run(
    service: Arc<Session>,
    source: String,
    newest: bool,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    let mut page = Some(Url::parse(source.trim()).context("Paste an HTTPS podcast RSS URL")?);
    let mut feed = Feed::default();
    let mut pages = HashSet::new();
    while let Some(url) = page {
        ensure!(
            pages.len() < 100 && pages.insert(url.clone()),
            "Repeated or excessive RSS pagination"
        );
        let mut xml = Vec::new();
        let base = download(url, &mut xml, 32 << 20, &stop).await?;
        page = feed.page(std::str::from_utf8(&xml)?, &base)?;
        ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    }
    feed.order(newest);
    let total = feed.episodes.len();
    ensure!(total > 0, "No podcast audio enclosures found");
    let folder = std::env::home_dir()
        .context("No home directory")?
        .join("Audio/Podcasts")
        .join(safe_name(&feed.title));
    let mut library: HashMap<_, _> = service
        .snapshot()
        .await?
        .media
        .into_iter()
        .map(|m| {
            let Provenance::LocalFile { name } = &m.provenance;
            (name.clone(), m)
        })
        .collect();
    let mut items = Vec::new();
    let mut errors = Vec::new();
    for (i, e) in feed.episodes.into_iter().enumerate() {
        ensure!(
            !stop.load(Ordering::Relaxed),
            "Stopped. Imported episodes remain in the library."
        );
        progress.send_replace(format!("{} / {total} · {}", i + 1, e.title));
        match episode(
            &service,
            &folder,
            &feed.title,
            &source,
            &e,
            &mut library,
            &stop,
        )
        .await
        {
            Ok(m) => items.push(m),
            Err(err) => errors.push(format!("{} — {err}", e.title)),
        }
    }
    ensure!(
        !stop.load(Ordering::Relaxed),
        "Stopped. Imported episodes remain in the library."
    );
    let count = playlists(&service, &feed.title, &items).await?;
    let mut summary = format!(
        "{} · {} episodes · {count} playlists",
        feed.title,
        items.len()
    );
    if feed.skipped + errors.len() > 0 {
        summary += &format!(
            " · {} skipped. {}",
            feed.skipped + errors.len(),
            errors.first().cloned().unwrap_or_default()
        );
    }
    Ok(summary)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rss_pages_and_dates() -> Result<()> {
        let mut feed = Feed::default();
        let base = Url::parse("https://example.org/feed")?;
        let next=feed.page(r#"<rss xmlns:atom="http://www.w3.org/2005/Atom"><channel><title>A &amp; B</title>
        <atom:link rel="next" href="/2"/>
        <item><guid>1</guid><title>Old</title><pubDate>Sat, 12 Dec 2026 01:00:00 +0000</pubDate><enclosure url="/1.mp3" type="audio/mpeg"/></item>
        <item><title>Missing</title></item>
        </channel></rss>"#,&base)?.unwrap();
        assert_eq!(next.as_str(), "https://example.org/2");
        feed.page(r#"<rss><channel>
        <item><guid>1</guid><enclosure url="/1.mp3"/></item>
        <item><title><![CDATA[New]]></title><pubDate>2026-12-13T03:00:00+01:00</pubDate><enclosure url="/2.mp3"/></item>
        </channel></rss>"#,&next)?;
        assert_eq!(feed.title, "A & B");
        assert_eq!(feed.skipped, 1);
        for (newest, expected) in [(true, ["New", "Old"]), (false, ["Old", "New"])] {
            feed.order(newest);
            assert_eq!(
                feed.episodes
                    .iter()
                    .map(|e| e.title.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
        Ok(())
    }
    #[tokio::test]
    #[ignore = "live RSS network check"]
    async fn live_rss() -> Result<()> {
        let mut bytes = Vec::new();
        let base = download(
            Url::parse("https://feeds.npr.org/510289/podcast.xml")?,
            &mut bytes,
            32 << 20,
            &AtomicBool::new(false),
        )
        .await?;
        let mut feed = Feed::default();
        feed.page(std::str::from_utf8(&bytes)?, &base)?;
        feed.order(true);
        assert!(feed.episodes.len() > 1);
        if let Ok(keyword) = std::env::var("SPOOL_TEST_EPISODE") {
            let entry = feed
                .episodes
                .iter()
                .find(|e| e.title.contains(&keyword))
                .context("Episode not in RSS")?;
            let dir = tempfile::tempdir()?;
            let service = Session::connect(
                dir.path().join("live"),
                yoto_infra::media::Tools::at("/usr/bin".into()),
                true,
            )
            .await?;
            let mut library = HashMap::new();
            let stop = AtomicBool::new(false);
            let m = episode(
                &service,
                &dir.path().join("Audio/Podcasts/Test"),
                &feed.title,
                base.as_str(),
                entry,
                &mut library,
                &stop,
            )
            .await?;
            assert_eq!(m.title, entry.title);
            let Provenance::LocalFile { name } = &m.provenance;
            library.insert(name.clone(), m.clone());
            let reused = episode(
                &service,
                &dir.path().join("Audio/Podcasts/Test"),
                &feed.title,
                base.as_str(),
                entry,
                &mut library,
                &stop,
            )
            .await?;
            assert_eq!(m.id, reused.id);
            assert_eq!(playlists(&service, &feed.title, &[m]).await?, 1);
            assert_eq!(service.snapshot().await?.media.len(), 1);
            service.shutdown();
        }
        println!("{} · {} episodes", feed.title, feed.episodes.len());
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn local_playlists() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tools = yoto_infra::media::Tools::at("/usr/bin".into());
        let service = Session::connect(dir.path().join("test"), tools, true).await?;
        let mut items = vec![];
        for name in ["Old", "New"] {
            let path = dir.path().join(format!("{name}.audio"));
            assert!(
                std::process::Command::new("/usr/bin/ffmpeg")
                    .args([
                        "-v",
                        "error",
                        "-f",
                        "lavfi",
                        "-i",
                        "sine=duration=2",
                        "-f",
                        "mp3"
                    ])
                    .arg(&path)
                    .status()?
                    .success()
            );
            items.push(
                tokio::time::timeout(Duration::from_secs(30), import_file(&service, &path))
                    .await??,
            );
        }
        let folder = dir.path().join("Audio/Podcasts/Test");
        let e = Episode {
            title: "../Episode/one".into(),
            id: "1".into(),
            url: Url::parse("https://example.org/episode")?,
            date: None,
        };
        let digest = format!("{:x}", Sha256::digest("source\01"));
        let key = format!("podcast-{digest}.audio");
        let saved = folder.join(format!("_Episode_one [{}].mp3", &digest[..12]));
        for _ in 0..2 {
            let mut library = HashMap::from([(key.clone(), items[0].clone())]);
            episode(
                &service,
                &folder,
                "Test",
                "source",
                &e,
                &mut library,
                &AtomicBool::new(false),
            )
            .await?;
            assert_eq!(
                std::fs::read(&saved)?,
                std::fs::read(dir.path().join("Old.audio"))?
            );
        }
        std::fs::write(&saved, b"keep me")?;
        let mut library = HashMap::from([(key, items[0].clone())]);
        assert!(
            episode(
                &service,
                &folder,
                "Test",
                "source",
                &e,
                &mut library,
                &AtomicBool::new(false)
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(&saved)?, b"keep me");
        for name in ["Old", "New"] {
            playlists(&service, name, &items).await?;
            let snapshot = service.snapshot().await?;
            let p = snapshot.playlists.iter().find(|p| p.title == name).unwrap();
            assert_eq!(p.chapters[0].title, name);
            assert_eq!(p.chapters.len(), 2);
            items.reverse();
        }
        assert_eq!(batches(&vec![items[0].clone(); 101])?.len(), 2);
        items[0].info.duration = MediaTime::from_seconds(10000.)?;
        assert_eq!(batches(&vec![items[0].clone(); 2])?.len(), 2);
        service.shutdown();
        Ok(())
    }
}
