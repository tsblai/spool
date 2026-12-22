//! Import RSS enclosures through Spool's normal local media and playlist commands.
pub(crate) mod audiobooks;
pub(crate) mod card;
pub(crate) mod collections;
mod downloads;
mod librivox;
pub(crate) mod minuspod;
pub(crate) mod nextcloud;
pub(crate) mod pending;
mod yoto;
pub(crate) mod youtube;
use anyhow::{Context, Result, bail, ensure};
use chrono::DateTime;
use downloads::Downloads;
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
    ImportSelection, JobRequest, JobState, MediaId, MediaItem, MediaMetadata, MediaTime,
    PodcastFeed, Provenance, Rules, TrimRange, plan_chapters,
};
use yoto_infra::{Command, Reply, Session};

struct Episode {
    artwork: Option<Url>,
    title: String,
    id: String,
    url: Url,
    date: Option<i64>,
}
#[derive(Default)]
struct Feed {
    metadata: Option<yoto_domain::Metadata>,
    artwork: Option<Url>,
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
fn artwork(node: roxmltree::Node<'_, '_>, base: &Url) -> Option<Url> {
    node.children()
        .filter(|n| n.is_element() && n.tag_name().name() == "image")
        .find_map(|n| {
            let nested = field(n, "url");
            let href = n.attribute("href").unwrap_or(&nested).trim();
            if href.is_empty() {
                return None;
            }
            base.join(href).ok().filter(|u| u.scheme() == "https")
        })
}

async fn podcast_art(
    service: &Session,
    url: Url,
    stop: &AtomicBool,
    keep_cover: bool,
) -> Result<(yoto_domain::IconReference, Option<yoto_domain::AssetId>)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("artwork");
    download(url, tokio::fs::File::create(&path).await?, 8_000_000, stop).await?;
    let cover = if keep_cover {
        Some(
            service
                .execute(Command::StoreImage {
                    path: path.clone(),
                    pixel_art: false,
                })
                .await?
                .into_asset()?,
        )
    } else {
        None
    };
    let asset = service
        .execute(Command::StoreImage {
            path,
            pixel_art: true,
        })
        .await?
        .into_asset()?;
    Ok((yoto_domain::IconReference::Local { asset }, cover))
}

async fn podcast_icon(
    service: &Session,
    url: Url,
    stop: &AtomicBool,
) -> Result<yoto_domain::IconReference> {
    Ok(podcast_art(service, url, stop, false).await?.0)
}

/// Refresh older imports without reimporting episodes or replacing the rescan order.
pub(crate) async fn recover_details(
    service: &Session,
    key: &str,
    source: &str,
    want_cover: bool,
) -> Result<()> {
    let mut xml = Vec::new();
    let stop = AtomicBool::new(false);
    let base = download(Url::parse(source)?, &mut xml, 32 << 20, &stop).await?;
    let mut feed = Feed::default();
    feed.page(std::str::from_utf8(&xml)?, &base)?;
    let cover = if want_cover && let Some(url) = feed.cover_url() {
        tokio::time::timeout(
            Duration::from_secs(7),
            podcast_art(service, url, &stop, true),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|(_, id)| id)
    } else {
        None
    };
    if let Some(mut latest) = service.snapshot().await?.podcasts.remove(key)
        && latest.url == source
        && (latest.metadata.is_none() || (latest.cover.is_none() && cover.is_some()))
    {
        latest.cover = latest.cover.or(cover);
        latest.metadata = latest.metadata.or(feed.metadata);
        service
            .execute(Command::RememberPodcast {
                key: key.to_owned(),
                feed: latest,
            })
            .await?;
    }
    Ok(())
}

fn show_metadata(channel: roxmltree::Node<'_, '_>) -> yoto_domain::Metadata {
    let mut metadata = yoto_domain::Metadata::empty();
    metadata.category = yoto_domain::Category::Podcast;
    let first = |keys: &[&str]| {
        keys.iter()
            .map(|key| field(channel, key))
            .find(|v| !v.is_empty())
            .unwrap_or_default()
    };
    // Only use public channel credits. RSS owner and managingEditor may contain private email.
    metadata.author = ["author", "creator", "publisher"]
        .into_iter()
        .flat_map(|key| channel.children().filter(move |n| n.has_tag_name(key)))
        .filter_map(|n| n.text().map(str::trim))
        .find(|s| !s.is_empty() && !s.contains('@'))
        .unwrap_or_default()
        .to_owned();
    metadata.narrator = first(&["narrator", "readBy"]);
    let description = first(&["description", "summary", "subtitle"]);
    let mut plain = String::new();
    let mut rest = description.as_str();
    while let Some((before, after)) = rest.split_once('<') {
        let Some((_, tail)) = after.split_once('>') else {
            break;
        };
        plain.push_str(before);
        plain.push(' ');
        rest = tail;
    }
    plain.push_str(rest);
    metadata.description = plain
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for value in channel
        .children()
        .filter(|n| n.has_tag_name("language"))
        .filter_map(|n| n.text())
    {
        metadata.add_languages(value);
    }
    metadata.min_age = first(&["minAge", "minimumAge"]).parse().ok();
    metadata.max_age = first(&["maxAge", "maximumAge"]).parse().ok();
    let copyright = first(&["copyright", "rights"]);
    if !copyright.is_empty() {
        metadata.extra.insert("copyright".into(), copyright.into());
    }
    metadata
}

impl Feed {
    fn cover_url(&self) -> Option<Url> {
        self.artwork
            .clone()
            .or_else(|| self.episodes.iter().find_map(|e| e.artwork.clone()))
    }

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
            .context("Paste an Apple Podcasts link or a direct RSS feed URL")?;
        let details = show_metadata(channel);
        self.metadata
            .get_or_insert_with(yoto_domain::Metadata::empty)
            .fill_missing(&details);
        if self.title.is_empty() {
            self.title = title(channel, "Podcast")
        }
        if self.artwork.is_none() {
            self.artwork = artwork(channel, base);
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
                artwork: artwork(item, base),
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

// Filter at connection setup, so the pool reuses checked HTTPS connections
// and every fresh connection (including a redirect) resolves to public IPs.
struct PublicDns;
impl reqwest::dns::Resolve for PublicDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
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
            if addresses.is_empty() {
                return Err(std::io::Error::other("A public podcast host is required").into());
            }
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

async fn get(mut url: Url) -> Result<reqwest::Response> {
    static CLIENT: tokio::sync::OnceCell<reqwest::Client> = tokio::sync::OnceCell::const_new();
    let client = CLIENT
        .get_or_try_init(|| async {
            reqwest::Client::builder()
                .no_proxy()
                .dns_resolver(PublicDns)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent("Spool/1.0 podcast importer")
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(45))
                .pool_max_idle_per_host(3)
                .build()
        })
        .await?;
    for _ in 0..12 {
        ensure!(
            url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
            "Use an HTTPS podcast URL"
        );
        // Literal IPs bypass the connector's DNS resolver.
        url.domain().context("Use a public DNS name")?;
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
#[cfg(test)]
tokio::task_local! { static FIXTURES: HashMap<String,Vec<u8>>; }

async fn download(
    url: Url,
    out: impl tokio::io::AsyncWrite + Unpin,
    limit: u64,
    stop: &AtomicBool,
) -> Result<Url> {
    #[cfg(test)]
    if let Ok(data) = FIXTURES.try_with(|map| map.get(url.path()).cloned()) {
        let data = data.context("Unexpected duplicate or unknown request")?;
        let mut out = out;
        out.write_all(&data).await?;
        out.flush().await?;
        return Ok(url);
    }
    write_response(get(url).await?, out, limit, stop).await
}
async fn write_response(
    mut response: reqwest::Response,
    out: impl tokio::io::AsyncWrite + Unpin,
    limit: u64,
    stop: &AtomicBool,
) -> Result<Url> {
    let mut out = tokio::io::BufWriter::with_capacity(256 * 1024, out);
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
    // A catalogue job can outlive the desktop that submitted it. Join it
    // by stable source name before submitting a replacement from a new tempdir.
    let mut submitted = false;
    loop {
        let (found, jobs) = service.import_status(path).await?;
        if let Some(media) = found {
            return Ok(media);
        }
        let mut active = false;
        for job in jobs {
            let JobRequest::Import {
                selection: ImportSelection::LocalFile { path: ref p },
            } = job.request
            else {
                continue;
            };
            if p.file_name() != path.file_name() {
                continue;
            }
            match job.state {
                JobState::Failed { failure } if p == path && submitted => bail!("{failure}"),
                JobState::Cancelled if p == path && submitted => bail!("Cancelled"),
                JobState::Queued | JobState::Running { .. } | JobState::Retry { .. } => {
                    active = true
                }
                _ => {}
            }
        }
        if !submitted && !active {
            service
                .execute(Command::Import(vec![ImportSelection::LocalFile {
                    path: path.into(),
                }]))
                .await?;
            submitted = true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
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
    let existing = service.snapshot().await?.playlists;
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
        // A shutdown may have committed earlier parts of a multi-playlist import.
        if existing.iter().any(|p| {
            if p.title != name || !matches!(p.origin, yoto_domain::DraftOrigin::New) {
                return false;
            }
            let mut ids = p
                .chapters
                .iter()
                .flat_map(|c| &c.tracks)
                .map(|t| match t.media {
                    yoto_domain::TrackMedia::Local { media, .. } => Some(media),
                    _ => None,
                })
                .collect::<Vec<_>>();
            ids.dedup();
            ids.into_iter().eq(list.iter().map(|m| Some(m.id)))
        }) {
            continue;
        }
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

fn episode_name(source: &str, strip: bool, id: &str) -> String {
    let prefix = if strip { "minuspod:" } else { "" };
    format!(
        "podcast-{:x}.audio",
        Sha256::digest(format!("{prefix}{}\0{id}", source.trim()))
    )
}

// Keep local episodes that have fallen off a rolling RSS feed. Attach each run
// of archived entries to its next surviving neighbour, or to the older edge.
fn merge_order(
    old: Vec<String>,
    fresh: Vec<String>,
    newest: bool,
) -> std::collections::BTreeMap<String, usize> {
    let live: HashSet<_> = fresh.iter().cloned().collect();
    let mut before = HashMap::new();
    let mut pending = vec![];
    for name in old {
        if live.contains(&name) {
            before.insert(name, std::mem::take(&mut pending));
        } else {
            pending.push(name);
        }
    }
    let mut ordered = vec![];
    if !newest && before.is_empty() {
        ordered.append(&mut pending);
    }
    let last = fresh.iter().rposition(|n| before.contains_key(n));
    for (i, name) in fresh.into_iter().enumerate() {
        if let Some(mut earlier) = before.remove(&name) {
            ordered.append(&mut earlier);
        }
        ordered.push(name);
        if !newest && Some(i) == last {
            ordered.append(&mut pending);
        }
    }
    ordered.append(&mut pending);
    ordered
        .into_iter()
        .enumerate()
        .map(|(i, n)| (n, i))
        .collect()
}

async fn episode(
    service: &Session,
    show: &str,
    source: &str,
    e: &Episode,
    processor: Option<&minuspod::MinusPod>,
    library: &mut HashMap<String, MediaItem>,
    restore: Option<MediaItem>,
    downloads: &mut Downloads,
    stop: &AtomicBool,
) -> Result<MediaItem> {
    let name = episode_name(source, processor.is_some(), &e.id);
    let key = name.trim_end_matches(".audio").to_string();
    let mut m = if let Some(m) = library.remove(&name) {
        m
    } else {
        let tmp = downloads.take(&e.url).await?;
        let path = tmp.path().join(name);
        tokio::fs::rename(tmp.path().join("source"), &path).await?;
        let mut header = [0; 12];
        tokio::fs::File::open(&path)
            .await?
            .read_exact(&mut header)
            .await?;
        ensure!(
            header.starts_with(b"ID3")
                || header[0] == 255 && header[1] & 224 == 224
                || &header[4..8] == b"ftyp"
                || matches!(&header[..4], b"OggS" | b"fLaC" | b"RIFF"),
            "Unsupported podcast audio format"
        );
        if let Some(processor) = processor {
            let mp3 = header.starts_with(b"ID3")
                || header[0] == 255 && header[1] & 224 == 224 && header[1] & 6 != 0;
            processor.strip(&path, mp3, stop).await?;
        }
        if let Some(m) = restore {
            service
                .execute(Command::RestoreEpisode { media: m.id, path })
                .await?;
            m
        } else {
            tokio::time::timeout(Duration::from_secs(3600), import_file(service, &path)).await??
        }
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
    Ok(m)
}

/// Resolve only the show ID. Do not forward tracking parameters or an episode's ?i=.
pub(crate) fn apple_lookup(url: &Url) -> Result<Option<(u64, Url)>> {
    if !matches!(
        url.domain(),
        Some("podcasts.apple.com" | "itunes.apple.com")
    ) {
        return Ok(None);
    }
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none(),
        "Use an HTTPS Apple Podcasts link"
    );
    let parts: Vec<_> = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    let (country, rest) = match parts.as_slice() {
        [cc, rest @ ..] if cc.len() == 2 && cc.bytes().all(|b| b.is_ascii_alphabetic()) => {
            (Some(cc.to_ascii_lowercase()), rest)
        }
        rest => (None, rest),
    };
    let id = match rest {
        ["podcast", id] | ["podcast", _, id] => id.strip_prefix("id"),
        _ => None,
    }
    .and_then(|v| v.parse::<u64>().ok())
    .filter(|n| *n > 0)
    .context("Paste a show or episode link from Apple Podcasts")?;
    let mut lookup = Url::parse("https://itunes.apple.com/lookup")?;
    lookup
        .query_pairs_mut()
        .append_pair("id", &id.to_string())
        .append_pair("entity", "podcast");
    if let Some(cc) = country {
        lookup.query_pairs_mut().append_pair("country", &cc);
    }
    Ok(Some((id, lookup)))
}

async fn resolve_source(input: &str, stop: &AtomicBool) -> Result<String> {
    let source = input.trim();
    let url = Url::parse(source).context("Paste an Apple Podcasts link or HTTPS RSS URL")?;
    let Some((id, lookup)) = apple_lookup(&url)? else {
        // Old imports hash the exact RSS string, including its original escaping.
        return Ok(source.to_owned());
    };
    let mut bytes = Vec::new();
    download(lookup, &mut bytes, 1_000_000, stop)
        .await
        .context("Apple Podcasts lookup failed. Try again or paste the RSS URL.")?;
    let data: serde_json::Value =
        serde_json::from_slice(&bytes).context("Apple returned an invalid podcast listing")?;
    let feed = data["results"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["kind"] == "podcast" && row["collectionId"].as_u64() == Some(id))
        .and_then(|row| row["feedUrl"].as_str())
        .map(str::trim)
        .filter(|url| url.starts_with("https://"))
        .context("Apple has no public HTTPS feed for this show. Try the publisher’s RSS URL.")?;
    Ok(feed.to_owned())
}

pub async fn run(
    service: Arc<Session>,
    source: String,
    newest: bool,
    strip_ads: bool,
    rescan: Option<String>,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    let source = resolve_source(&source, &stop).await?;
    let mut page = Some(Url::parse(&source).context("Invalid podcast feed URL")?);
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
    let snapshot = service.snapshot().await?;
    let key = rescan
        .clone()
        .unwrap_or_else(|| MediaItem::group_key("podcast", &feed.title, ""));
    let saved = snapshot.podcasts.get(&key);
    let members: Vec<_> = snapshot
        .media
        .iter()
        .filter(|m| m.podcast() && m.library_key() == key)
        .collect();
    let mut old: Vec<_> = members
        .iter()
        .map(|m| {
            let Provenance::LocalFile { name } = &m.provenance;
            name.clone()
        })
        .collect();
    let mut strip_ads = strip_ads;
    if rescan.is_some() {
        if let Some(config) = saved {
            feed.title = config.show.clone();
        } else {
            // A legacy provenance digest includes the literal feed URL, GUID and ad mode.
            let names: HashSet<_> = old.iter().collect();
            let matched = |strip| {
                feed.episodes
                    .iter()
                    .any(|e| names.contains(&episode_name(&source, strip, &e.id)))
            };
            strip_ads = match (matched(false), matched(true)) {
                (true, false) => false,
                (false, true) => true,
                (true, true) => bail!(
                    "Both original and MinusPod episodes are present. Reimport the preferred feed mode first."
                ),
                _ => bail!("No episodes matched this book. Use the original RSS URL."),
            };
            feed.title = members
                .first()
                .context("This podcast is no longer in the library")?
                .library_group()
                .1
                .to_string();
        }
    }
    if let Some(config) = saved {
        old.sort_by_key(|name| config.order.get(name).copied().unwrap_or(usize::MAX));
        if config.newest != newest {
            old.reverse();
        }
    }
    let fresh = feed
        .episodes
        .iter()
        .map(|e| episode_name(&source, strip_ads, &e.id))
        .collect();
    let mut icons = HashMap::new();
    let mut cover = saved.and_then(|f| f.cover);
    if let Some(url) = feed.cover_url()
        && let Ok(Ok((icon, original))) = tokio::time::timeout(
            Duration::from_secs(25),
            podcast_art(&service, url.clone(), &stop, true),
        )
        .await
    {
        icons.insert(url, Some(icon));
        cover = original;
    }
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    if let Some(previous) = saved.and_then(|f| f.metadata.as_ref()) {
        feed.metadata
            .get_or_insert_with(yoto_domain::Metadata::empty)
            .fill_missing(previous);
    }
    let config = PodcastFeed {
        metadata: feed.metadata,
        cover,
        url: source.clone(),
        show: feed.title.clone(),
        newest,
        strip_ads,
        order: merge_order(old, fresh, newest),
    };
    let mut absent: HashSet<MediaId> = if rescan.is_some() {
        let Reply::Data(ids) = service
            .execute(Command::MissingEpisodes { key: key.clone() })
            .await?
        else {
            bail!("Could not check recordings")
        };
        serde_json::from_value(ids)?
    } else {
        HashSet::new()
    };
    service
        .execute(Command::RememberPodcast { key, feed: config })
        .await?;
    let mut library: HashMap<_, _> = snapshot
        .media
        .into_iter()
        .map(|m| {
            let Provenance::LocalFile { name } = &m.provenance;
            (name.clone(), m)
        })
        .collect();
    let mut processor = None;
    let mut added = 0;
    let mut restored = 0;
    let mut items = Vec::new();
    let mut errors = Vec::new();
    let mut missing = 0;
    let mut downloads = Downloads::new(
        feed.episodes
            .iter()
            .filter(|e| {
                let name = episode_name(&source, strip_ads, &e.id);
                library.get(&name).is_none_or(|m| absent.contains(&m.id))
            })
            .map(|e| e.url.clone()),
        stop.clone(),
        512 << 20,
    );
    for (i, e) in feed.episodes.into_iter().enumerate() {
        ensure!(
            !stop.load(Ordering::Relaxed),
            "Stopped. Imported episodes remain in the library."
        );
        let name = episode_name(&source, strip_ads, &e.id);
        let mut restore = None;
        if rescan.is_some()
            && let Some(existing) = library.get(&name)
        {
            if absent.remove(&existing.id) {
                restore = library.remove(&name);
            } else if existing.title != name.trim_end_matches(".audio") {
                continue;
            }
        }
        let repairing = restore.is_some();
        if strip_ads && processor.is_none() {
            progress.send_replace("Connecting to MinusPod…".into());
            processor = Some(minuspod::MinusPod::connect().await?);
        }
        let stage = if strip_ads {
            "MinusPod · "
        } else {
            "Downloading "
        };
        progress.send_replace(format!("{stage}{} / {total} · {}", i + 1, e.title));
        match episode(
            &service,
            &feed.title,
            &source,
            &e,
            processor.as_ref(),
            &mut library,
            restore,
            &mut downloads,
            &stop,
        )
        .await
        {
            Ok(mut m) => {
                if repairing {
                    restored += 1;
                } else {
                    added += 1;
                }
                if m.icon.is_none() {
                    for url in e.artwork.iter().chain(feed.artwork.iter()) {
                        if !icons.contains_key(url) {
                            let icon = tokio::time::timeout(
                                Duration::from_secs(25),
                                podcast_icon(&service, url.clone(), &stop),
                            )
                            .await
                            .ok()
                            .and_then(Result::ok);
                            icons.insert(url.clone(), icon);
                        }
                        if let Some(icon) = icons.get(url).cloned().flatten() {
                            if service
                                .execute(Command::SetMediaIcon {
                                    media: m.id,
                                    icon: Some(icon.clone()),
                                })
                                .await
                                .is_ok()
                            {
                                m.icon = Some(icon);
                                break;
                            }
                        }
                    }
                    if m.icon.is_none() && (e.artwork.is_some() || feed.artwork.is_some()) {
                        missing += 1;
                    }
                }
                items.push(m);
            }
            Err(err) => errors.push(format!("{} — {err}", e.title)),
        }
    }
    ensure!(
        !stop.load(Ordering::Relaxed),
        "Stopped. Imported episodes remain in the library."
    );
    let playlist_title = if strip_ads {
        format!("{} · MinusPod", feed.title)
    } else {
        feed.title.clone()
    };
    let mut summary = if rescan.is_some() {
        format!("{} · {added} added · {restored} restored", feed.title)
    } else {
        let count = playlists(&service, &playlist_title, &items).await?;
        format!(
            "{} · {} episodes · {count} playlists",
            feed.title,
            items.len()
        )
    };
    if !absent.is_empty() {
        summary += &format!(" · {} missing recordings no longer in feed", absent.len());
    }
    if feed.skipped + errors.len() > 0 {
        summary += &format!(
            " · {} skipped. {}",
            feed.skipped + errors.len(),
            errors.first().cloned().unwrap_or_default()
        );
    }
    if missing > 0 {
        summary += &format!(" · Artwork unavailable for {missing}");
    }
    Ok(summary)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn apple_podcasts_resolves_show_and_episode_to_rss() -> Result<()> {
        let stop = AtomicBool::new(false);
        let link = "https://podcasts.apple.com/gb/podcast/test/id1234?i=5678&uo=4";
        let (_, url) = apple_lookup(&Url::parse(link)?)?.unwrap();
        assert_eq!(
            url.as_str(),
            "https://itunes.apple.com/lookup?id=1234&entity=podcast&country=gb"
        );
        let rss = "https://example.org/feed";
        let data=br#"{"results":[{"kind":"podcast","collectionId":10,"feedUrl":"https://example.org/other"},{"kind":"podcast","collectionId":1234,"feedUrl":"https://example.org/feed"}]}"#;
        for input in [
            link,
            "https://podcasts.apple.com/podcast/id1234/",
            "https://itunes.apple.com/us/podcast/show/id1234",
            rss,
        ] {
            let result = FIXTURES
                .scope(
                    HashMap::from([("/lookup".into(), data.to_vec())]),
                    resolve_source(input, &stop),
                )
                .await?;
            assert_eq!(result, rss);
        }
        assert!(apple_lookup(&Url::parse("https://podcasts.apple.com/us/chart")?).is_err());
        assert!(
            apple_lookup(&Url::parse(
                "https://podcasts.apple.com.example.org/podcast/id1234"
            )?)?
            .is_none()
        );
        assert!(
            FIXTURES
                .scope(
                    HashMap::from([("/lookup".into(), br#"{"results":[]}"#.to_vec())]),
                    resolve_source(link, &stop)
                )
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "Live Apple Podcasts lookup only"]
    async fn apple_podcasts_live_lookup() -> Result<()> {
        let feed=resolve_source("https://podcasts.apple.com/us/podcast/the-alien-adventures-of-finn-caspian-science-fiction/id1139672164?uo=4",&AtomicBool::new(false)).await?;
        assert!(feed.starts_with("https://") && !feed.contains("podcasts.apple.com"));
        Ok(())
    }
    #[test]
    fn archived_episodes_survive_rolling_feeds() {
        for newest in [true, false] {
            let names = |mut v: Vec<&str>| {
                if newest {
                    v.reverse();
                }
                v.into_iter().map(str::to_string).collect()
            };
            let order = merge_order(
                names(vec!["A", "B", "D"]),
                names(vec!["B", "C", "D", "E"]),
                newest,
            );
            let mut result: Vec<_> = order.keys().cloned().collect();
            result.sort_by_key(|n| order[n]);
            assert_eq!(result, names(vec!["A", "B", "C", "D", "E"]));
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rescan_restores_and_inserts_without_duplicate_jobs_or_playlists() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let profile = dir.path().join("test");
        std::fs::create_dir_all(profile.join("assets"))?;
        std::fs::write(profile.join("assets/.plaintext"), "1")?;
        let service = Session::connect(
            profile.clone(),
            yoto_infra::media::Tools::at("/usr/bin".into()),
            true,
        )
        .await?;
        let audio = std::process::Command::new("/usr/bin/ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-f",
                "mp3",
                "-",
            ])
            .output()?
            .stdout;
        let key = MediaItem::group_key("podcast", "Show", "");
        let mut image = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(320, 240, image::Rgba([12, 23, 34, 255]))
            .write_to(&mut image, image::ImageFormat::Png)?;
        let scan = |numbers: &[u8], downloads: &[u8], rescan: bool| {
            let mut xml =
                "<rss><channel><title>Show</title><image><url>/cover.png</url></image>".to_string();
            for n in numbers {
                xml += &format!(
                    r#"<item><title>Episode {n}</title><guid>id{n}</guid><pubDate>2025-01-0{n}T00:00:00Z</pubDate><enclosure url="/{n}.mp3"/></item>"#
                );
            }
            xml += "</channel></rss>";
            let mut files = HashMap::from([("/feed".to_string(), xml.into_bytes())]);
            files.insert("/cover.png".into(), image.get_ref().clone());
            for n in downloads {
                files.insert(format!("/{n}.mp3"), audio.clone());
            }
            FIXTURES.scope(
                files,
                run(
                    service.clone(),
                    "https://example.org/feed".into(),
                    false,
                    false,
                    rescan.then(|| key.clone()),
                    Arc::new(AtomicBool::new(false)),
                    tokio::sync::watch::channel(String::new()).0,
                ),
            )
        };
        scan(&[3, 1], &[1, 3], false).await?;
        let first = service.snapshot().await?;
        assert_eq!(first.media.len(), 2);
        assert_eq!(first.playlists.len(), 1);
        let cover = first.podcasts[&key]
            .cover
            .context("Missing original cover")?;
        assert!(first.media.iter().all(
            |m| matches!(m.icon,Some(yoto_domain::IconReference::Local{asset}) if asset!=cover)
        ));
        let Reply::Picture(bytes) = service.execute(Command::CoverPreview(cover)).await? else {
            bail!("no cover")
        };
        assert!(image::load_from_memory(&bytes)?.width() > 16);
        let original = first
            .media
            .iter()
            .find(|m| m.title == "Episode 1")
            .unwrap()
            .id;
        let path = profile.join("assets/Podcasts/Show/Episode 1.mp3");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await?;
        std::fs::remove_file(&path)?;
        let summary = scan(&[4, 3, 2, 1], &[1, 2, 4], true).await?;
        assert!(
            summary.contains("2 added · 1 restored") && !summary.contains("skipped"),
            "{summary}"
        );
        assert_eq!(std::fs::read(path)?, audio);
        std::fs::remove_file(profile.join("assets/Podcasts/Show/Episode 1.mp3"))?;
        let mut changed = audio.clone();
        changed.extend_from_slice(&[0; 64]);
        let files=HashMap::from([("/1.mp3".to_owned(),changed.clone()),("/feed".to_owned(),br#"<rss><channel><title>Show</title><item><guid>id1</guid><enclosure url="/1.mp3"/></item></channel></rss>"#.to_vec())]);
        let fixed = FIXTURES
            .scope(
                files,
                run(
                    service.clone(),
                    "https://example.org/feed".into(),
                    false,
                    false,
                    Some(key.clone()),
                    Arc::new(AtomicBool::new(false)),
                    tokio::sync::watch::channel(String::new()).0,
                ),
            )
            .await?;
        assert!(fixed.contains("1 restored"), "{fixed}");
        assert_eq!(
            std::fs::read(profile.join("assets/Podcasts/Show/Episode 1.mp3"))?,
            changed
        );
        let again = scan(&[4, 3, 2, 1], &[], true).await?;
        assert!(
            again.contains("0 added · 0 restored") && !again.contains("skipped"),
            "{again}"
        );
        let mut after = service.snapshot().await?;
        assert_eq!(after.playlists.len(), 1);
        assert_eq!(after.media.len(), 4);
        let feed = &after.podcasts[&key];
        after.media.sort_by_key(|m| feed.rank(m));
        assert_eq!(after.media[0].id, original);
        assert_eq!(
            after
                .media
                .iter()
                .map(|m| m.title.as_str())
                .collect::<Vec<_>>(),
            ["Episode 1", "Episode 2", "Episode 3", "Episode 4"]
        );
        service.shutdown();
        Ok(())
    }
    #[test]
    fn podcast_metadata_uses_public_show_credits() -> Result<()> {
        let mut feed = Feed::default();
        feed.page(r#"<rss xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel>
        <title>Our Show</title><author>private@example.org</author><itunes:author>Public Studio</itunes:author>
        <description><![CDATA[<p>Fun &amp; games</p>]]></description><language>en-US</language><copyright>Studio</copyright>
        <item><author>Guest</author><description>Episode summary</description><enclosure url="/audio.mp3"/></item>
        </channel></rss>"#,&Url::parse("https://example.org/feed")?)?;
        let m = feed.metadata.unwrap();
        assert_eq!(m.author, "Public Studio");
        assert_eq!(m.description, "Fun & games");
        assert_eq!(m.languages, ["en"]);
        assert_eq!(m.category, yoto_domain::Category::Podcast);
        assert_eq!(m.extra["copyright"], "Studio");
        assert_eq!(m.min_age, None);
        Ok(())
    }
    #[test]
    fn feed_and_episode_artwork() -> Result<()> {
        let mut feed = Feed::default();
        feed.page(r#"<rss xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel><image><url>/cover.jpg</url></image><item><itunes:image href="special.png"/><enclosure url="/audio.mp3"/></item></channel></rss>"#,&Url::parse("https://example.org/shows/feed")?)?;
        assert_eq!(
            feed.artwork.unwrap().as_str(),
            "https://example.org/cover.jpg"
        );
        assert_eq!(
            feed.episodes[0].artwork.as_ref().unwrap().as_str(),
            "https://example.org/shows/special.png"
        );
        Ok(())
    }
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
        #[cfg(target_os = "linux")]
        {
            let profile = tempfile::tempdir()?;
            let service = Session::connect(
                profile.path().join("icons"),
                yoto_infra::media::Tools::at("/usr/bin".into()),
                true,
            )
            .await?;
            let cover = feed.artwork.clone().context("RSS artwork missing")?;
            let yoto_domain::IconReference::Local { asset } =
                podcast_icon(&service, cover, &AtomicBool::new(false)).await?
            else {
                bail!("Missing local artwork")
            };
            let art = service
                .execute(Command::ReadPixelArt(asset))
                .await?
                .into_pixel_art()?;
            assert!(art.pixels.iter().flatten().any(|pixel| pixel[3] > 0));
            service.shutdown();
        }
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
            let mut downloads = Downloads::new(
                std::iter::once(entry.url.clone()),
                Arc::new(AtomicBool::new(false)),
                512 << 20,
            );
            let m = episode(
                &service,
                &feed.title,
                base.as_str(),
                entry,
                None,
                &mut library,
                None,
                &mut downloads,
                &stop,
            )
            .await?;
            assert_eq!(m.title, entry.title);
            let Provenance::LocalFile { name } = &m.provenance;
            library.insert(name.clone(), m.clone());
            let reused = episode(
                &service,
                &feed.title,
                base.as_str(),
                entry,
                None,
                &mut library,
                None,
                &mut downloads,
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
        let file = dir.path().join("cover.png");
        image::RgbaImage::from_pixel(512, 384, image::Rgba([22, 69, 120, 255])).save(&file)?;
        let asset = service
            .execute(Command::StoreImage {
                path: file,
                pixel_art: true,
            })
            .await?
            .into_asset()?;
        let art = service
            .execute(Command::ReadPixelArt(asset))
            .await?
            .into_pixel_art()?;
        assert_eq!(art.pixels, [[[22, 69, 120, 255]; 16]; 16]);
        let icon = Some(yoto_domain::IconReference::Local { asset });
        service
            .execute(Command::SetMediaIcon {
                media: items[0].id,
                icon: icon.clone(),
            })
            .await?;
        for name in ["Old", "New"] {
            playlists(&service, name, &items).await?;
            playlists(&service, name, &items).await?;
            let snapshot = service.snapshot().await?;
            assert_eq!(
                snapshot
                    .playlists
                    .iter()
                    .filter(|p| p.title == name)
                    .count(),
                1
            );
            let p = snapshot.playlists.iter().find(|p| p.title == name).unwrap();
            assert_eq!(p.chapters[0].title, name);
            assert_eq!(p.chapters.len(), 2);
            let old = p.chapters.iter().find(|c| c.title == "Old").unwrap();
            assert_eq!(old.icon, icon);
            assert_eq!(old.tracks[0].icon, icon);
            items.reverse();
        }
        assert_eq!(batches(&vec![items[0].clone(); 101])?.len(), 2);
        items[0].info.duration = MediaTime::from_seconds(10000.)?;
        assert_eq!(batches(&vec![items[0].clone(); 2])?.len(), 2);
        service.shutdown();
        Ok(())
    }
}

#[tokio::test]
async fn download_pool_rejects_local_addresses() {
    use reqwest::dns::Resolve;
    assert!(
        PublicDns
            .resolve("localhost".parse().unwrap())
            .await
            .is_err()
    );
    for raw in [
        "https://127.0.0.1/audio",
        "https://[::1]/audio",
        "http://example.org/audio",
    ] {
        assert!(get(Url::parse(raw).unwrap()).await.is_err());
    }
}
