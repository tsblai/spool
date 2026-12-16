//! Import signed playlist audio without storing signed links or creating cloud playlists.
use super::collections::clean;
use super::*;
use serde_json::Value;
use yoto_domain::{AccountId, CardId};

struct Audio {
    media: String,
    title: String,
    url: Url,
    mp3: bool,
}

fn tracks(doc: &Value) -> Result<Vec<Audio>> {
    let chapters = |i: usize| {
        doc[i]["content"]["chapters"]
            .as_array()
            .context("Missing Yoto chapters")
    };
    let mut out = Vec::new();
    let changed = "Playlist changed during download. Try again.";
    let signed = chapters(1)?;
    ensure!(chapters(0)?.len() == signed.len(), changed);
    for (chapter, playable) in chapters(0)?.iter().zip(signed) {
        ensure!(chapter["key"] == playable["key"], changed);
        let original = chapter["tracks"].as_array().context("Missing tracks")?;
        let urls = playable["tracks"]
            .as_array()
            .context("Missing playable tracks")?;
        ensure!(original.len() == urls.len(), changed);
        for (t, p) in original.iter().zip(urls) {
            ensure!(t["key"] == p["key"], changed);
            if t["type"] != "audio" {
                continue;
            }
            let media = t["trackUrl"]
                .as_str()
                .and_then(|s| s.strip_prefix("yoto:#"))
                .context("Unsupported Yoto audio source")?;
            let url = ["trackUrl", "signedUrl", "playableUrl"]
                .iter()
                .filter_map(|k| p[*k].as_str()?.parse::<Url>().ok())
                .find(|u| u.scheme() == "https")
                .context("Yoto didn't supply a playable link for this audio")?;
            let mut title = clean(t["title"].as_str().unwrap_or_default());
            if title.is_empty() {
                title = clean(chapter["title"].as_str().unwrap_or_default());
            }
            if title.is_empty() {
                title = format!("Track {}", out.len() + 1);
            }
            out.push(Audio {
                media: media.into(),
                title,
                url,
                mp3: t["format"] == "mp3",
            });
        }
    }
    ensure!(
        !out.is_empty(),
        "No downloadable audio in this playlist. Live streams cannot be saved."
    );
    Ok(out)
}

async fn save_track(
    service: &Session,
    track: Audio,
    downloads: &mut Downloads,
    album: &str,
    artist: &str,
    index: usize,
    name: &str,
    stop: &AtomicBool,
) -> Result<MediaItem> {
    let dir = downloads.take(&track.url).await?;
    let source = dir.path().join("source");
    let path = dir.path().join(name);
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    // Copy compressed audio without re-encoding. The temporary source is dropped after import.
    let status = tokio::process::Command::new("/usr/bin/ffmpeg")
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(source)
        .args([
            "-map",
            "0:a:0",
            "-c:a",
            "copy",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
        ])
        .arg("-metadata")
        .arg(format!("album={album}"))
        .arg("-metadata")
        .arg(format!("album_artist={artist}"))
        .arg("-metadata")
        .arg(format!("title={}", track.title))
        .arg("-metadata")
        .arg(format!("track={index}"))
        .args(["-f", if track.mp3 { "mp3" } else { "mp4" }])
        .arg(&path)
        .status()
        .await?;
    ensure!(status.success(), "Unable to prepare Yoto audio");
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    tokio::time::timeout(Duration::from_secs(3600), import_file(service, &path)).await?
}

pub(super) async fn run(
    service: Arc<Session>,
    account: AccountId,
    card: CardId,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    let snapshot = service.snapshot().await?;
    ensure!(
        snapshot.active_account.as_ref() == Some(&account),
        "Select the original Yoto account to download this playlist."
    );
    let doc = service
        .execute(Command::PlayableCard {
            account: account.clone(),
            card: card.clone(),
        })
        .await?
        .into_data()?;
    let album = clean(doc[0]["title"].as_str().context("Missing playlist title")?);
    Rules::title(&album)?;
    let artist = clean(doc[0]["metadata"]["author"].as_str().unwrap_or_default());
    let audio = tracks(&doc)?;
    let total = audio.len();
    let local: HashMap<_, _> = snapshot.recipes.iter().map(|r| (r.id, r.media)).collect();
    let uploaded: HashMap<_, _> = snapshot
        .mappings
        .iter()
        .filter(|m| m.account == account && local.contains_key(&m.recipe))
        .map(|m| (m.media.as_str(), local[&m.recipe]))
        .collect();
    let existing: HashMap<_, _> = snapshot
        .media
        .iter()
        .map(|m| {
            let Provenance::LocalFile { name } = &m.provenance;
            (name.as_str(), m)
        })
        .collect();
    let filename = |index: usize, t: &Audio| {
        let key = format!(
            "yoto-{:x}",
            Sha256::digest(format!("{account}\0{card}\0{index}\0{}", t.media))
        );
        let name = format!("{key}.{}", if t.mp3 { "mp3" } else { "m4a" });
        (key, name)
    };
    let mut downloads = Downloads::new(
        audio.iter().enumerate().filter_map(|(i, t)| {
            let (_, name) = filename(i + 1, t);
            (!uploaded.contains_key(t.media.as_str()) && !existing.contains_key(name.as_str()))
                .then(|| t.url.clone())
        }),
        stop.clone(),
        1 << 30,
    );
    let mut linked = Vec::new();
    let mut added = 0;
    for (i, t) in audio.into_iter().enumerate() {
        ensure!(!stop.load(Ordering::Relaxed), "Stopped");
        let index = i + 1;
        progress.send_replace(format!("Downloading {index} / {total} · {}", t.title));
        if let Some(&id) = uploaded.get(t.media.as_str()) {
            linked.push((t.media, id));
            continue;
        }
        let (key, name) = filename(index, &t);
        let remote = t.media.clone();
        let title = t.title.clone();
        let item = if let Some(m) = existing.get(name.as_str()) {
            (*m).clone()
        } else {
            let m = save_track(
                &service,
                t,
                &mut downloads,
                &album,
                &artist,
                index,
                &name,
                &stop,
            )
            .await?;
            added += 1;
            m
        };
        linked.push((remote, item.id));
        if item.title == key || (item.author.is_empty() && !artist.is_empty()) {
            let title = if item.title == key { title } else { item.title };
            service
                .execute(Command::UpdateMedia {
                    media: item.id,
                    metadata: MediaMetadata {
                        title,
                        author: artist.clone(),
                        tags: item.tags,
                    },
                })
                .await?;
        }
    }
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    let all_audio = doc[0]["content"]["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| {
            c["tracks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["type"] == "audio")
        });
    if all_audio {
        service
            .execute(Command::LinkDownload {
                account,
                card,
                tracks: linked,
            })
            .await?;
    }
    Ok(format!(
        "{album} · {added} downloaded to Library · {} already local",
        total - added
    ))
}

#[test]
fn signed_tracks_keep_playlist_order_and_skip_streams() {
    let mut card = serde_json::json!({"content":{"chapters":[{"key":"c","tracks":[
        {"key":"a","type":"audio","format":"mp3","title":"Z","trackUrl":"yoto:#first"},
        {"key":"s","type":"stream","trackUrl":"https://radio.example/live"},
        {"key":"b","type":"audio","format":"aac","title":"A","trackUrl":"yoto:#last"}
    ]}]}});
    let original = card.clone();
    card["content"]["chapters"][0]["tracks"][0]["trackUrl"] =
        "https://example.org/z?signature=123".into();
    card["content"]["chapters"][0]["tracks"][2]["trackUrl"] = "https://example.org/a".into();
    let mut doc = serde_json::json!([original, card]);
    let list = tracks(&doc).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].media, "first");
    assert_eq!(list[1].title, "A");
    doc[1]["content"]["chapters"][0]["tracks"][2]["key"] = "other".into();
    assert!(tracks(&doc).is_err());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn download_imports_tagged_mp3_and_aac() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let service = Session::connect(
        dir.path().join("profile"),
        yoto_infra::media::Tools::at("/usr/bin".into()),
        true,
    )
    .await?;
    for (i, format) in ["mp3", "adts"].into_iter().enumerate() {
        let sample = std::process::Command::new("/usr/bin/ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-f",
                format,
                "pipe:1",
            ])
            .output()?;
        assert!(sample.status.success());
        let track = Audio {
            media: "media".into(),
            title: "Track".into(),
            url: Url::parse("https://example.org/audio")?,
            mp3: i == 0,
        };
        let name = if i == 0 { "first.mp3" } else { "second.m4a" };
        let mut downloads = Downloads::new(
            std::iter::once(track.url.clone()),
            Arc::new(AtomicBool::new(false)),
            1 << 30,
        );
        let item = FIXTURES
            .scope(
                HashMap::from([("/audio".into(), sample.stdout)]),
                save_track(
                    &service,
                    track,
                    &mut downloads,
                    "Stories",
                    "Author",
                    i + 1,
                    name,
                    &AtomicBool::new(false),
                ),
            )
            .await?;
        assert_eq!(item.library_group().1, "Stories");
        assert_eq!(item.library_group().2, "Author");
        assert_eq!(item.album_position().track, Some(i as u32 + 1));
    }
    service.shutdown();
    Ok(())
}
