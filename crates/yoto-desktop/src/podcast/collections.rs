//! Internet Archive folders and audio files saved from AudioVault.
use super::*;
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub enum Source {
    Yoto(yoto_domain::AccountId, yoto_domain::CardId),
    Archive(String),
    Nextcloud(String),
    LibriVox { url: String, strip: bool },
    YouTube { id: String, playlist: bool },
    RescanArchive { key: String, raw: String },
    Vault(String, Vec<PathBuf>),
}
enum Input {
    Web(Url),
    File(PathBuf),
    Zip(PathBuf, usize),
}
struct Track {
    name: String,
    title: String,
    input: Input,
}

pub(super) fn audio(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        crate::ui::AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
    })
}
pub(crate) fn clean(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(Rules::TITLE_MAX)
        .collect()
}
pub(super) fn stem(s: &str) -> String {
    clean(
        Path::new(s)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(s),
    )
}
pub(crate) fn location(raw: &str) -> Result<(String, String)> {
    let raw = raw.trim();
    let (id, folder) = if raw.contains("://") {
        let u = Url::parse(raw)?;
        ensure!(
            u.scheme() == "https" && matches!(u.domain(), Some("archive.org" | "www.archive.org")),
            "Use an archive.org item or download folder URL"
        );
        let path = percent_encoding::percent_decode_str(u.path()).decode_utf8()?;
        let mut p = path.trim_matches('/').splitn(3, '/');
        ensure!(
            matches!(p.next(), Some("details" | "download" | "metadata")),
            "Use an item or download folder URL"
        );
        (
            p.next().unwrap_or_default().to_string(),
            p.next().unwrap_or_default().to_string(),
        )
    } else {
        (raw.to_owned(), String::new())
    };
    ensure!(
        !id.is_empty()
            && id != "."
            && id != ".."
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "Enter an Internet Archive identifier or item URL"
    );
    Ok((id, folder))
}
fn archive_tracks(id: &str, folder: &str, data: Value) -> Result<(String, Vec<Track>)> {
    let files = data["files"]
        .as_array()
        .context("Archive item unavailable or private")?;
    let title = data["metadata"]["title"].as_str().unwrap_or(id);
    let title = if folder.is_empty() {
        clean(title)
    } else {
        clean(&format!(
            "{} · {title}",
            folder.rsplit('/').next().unwrap_or(folder)
        ))
    };
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    // Prefer playable originals. Fall back to a single derivative for each remaining recording.
    for original in [true, false] {
        for f in files {
            let Some(name) = f["name"].as_str() else {
                continue;
            };
            if (f["source"] == "original") != original
                || !audio(name)
                || f["private"] == true
                || f["private"] == "true"
                || name.split('/').any(|s| matches!(s, "" | "." | ".."))
            {
                continue;
            }
            if !folder.is_empty()
                && !name
                    .strip_prefix(folder)
                    .is_some_and(|s| s.starts_with('/'))
            {
                continue;
            }
            if !seen.insert(f["original"].as_str().unwrap_or(name).to_owned()) {
                continue;
            }
            let mut url = Url::parse("https://archive.org/download/")?;
            url.path_segments_mut()
                .unwrap()
                .pop_if_empty()
                .push(id)
                .extend(name.split('/'));
            let mut title = clean(f["title"].as_str().unwrap_or_default());
            if title.is_empty() {
                title = stem(name)
            }
            tracks.push(Track {
                name: name.into(),
                title,
                input: Input::Web(url),
            });
        }
    }
    Ok((title, tracks))
}
fn vault_tracks(paths: Vec<PathBuf>) -> Result<Vec<Track>> {
    let mut tracks = Vec::new();
    let mut total = 0u64;
    for path in paths {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid file name")?
            .to_string();
        if audio(&name) {
            tracks.push(Track {
                title: stem(&name),
                name,
                input: Input::File(path),
            });
            continue;
        }
        ensure!(
            name.to_lowercase().ends_with(".zip"),
            "Select audio files or a ZIP"
        );
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&path)?)?;
        ensure!(zip.len() <= 5000, "Too many ZIP entries");
        for i in 0..zip.len() {
            let f = zip.by_index(i)?;
            if !f.is_file()
                || f.is_symlink()
                || f.enclosed_name().is_none()
                || !audio(f.name())
                || f.name().starts_with("__MACOSX/")
            {
                continue;
            }
            total = total.saturating_add(f.size());
            ensure!(
                total <= 8 << 30 && f.size() <= 1 << 30,
                "ZIP exceeds 8 GiB total or 1 GiB per track"
            );
            tracks.push(Track {
                name: format!("{name}/{}", f.name()),
                title: stem(f.name()),
                input: Input::Zip(path.clone(), i),
            });
        }
    }
    Ok(tracks)
}
fn extract(path: PathBuf, i: usize, dest: PathBuf) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
    let mut entry = zip.by_index(i)?;
    let size = entry.size();
    ensure!(size <= 1 << 30, "Track too large");
    // Only stream into a generated name. No archive path is ever written to disk.
    let n = std::io::copy(
        &mut (&mut entry).take(size + 1),
        &mut std::fs::File::create(dest)?,
    )?;
    ensure!(n == size, "Invalid ZIP length");
    Ok(())
}
pub(crate) fn sort_key(name: &str) -> String {
    let mut key = String::new();
    let mut digits = String::new();
    for c in name.to_lowercase().chars().chain([' ']) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if !digits.is_empty() {
            key.push_str(&format!("{digits:0>20}"));
            digits.clear();
        }
        key.push(c);
    }
    key
}
pub async fn run(
    service: Arc<Session>,
    source: Source,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    let rescan = match &source {
        Source::RescanArchive { key, .. } => Some(key.clone()),
        _ => None,
    };
    let mut archive_url = None;
    let (prefix, identity, mut title, mut tracks) = match source {
        Source::Nextcloud(id) => return super::nextcloud::run(service, id, stop, progress).await,
        Source::LibriVox { url, strip } => {
            return super::librivox::run(service, url, strip, stop, progress).await;
        }
        Source::YouTube { id, playlist } => {
            return super::youtube::run(service, id, playlist, stop, progress).await;
        }
        Source::Yoto(account, card) => {
            return super::yoto::run(service, account, card, stop, progress).await;
        }
        Source::Archive(raw) | Source::RescanArchive { raw, .. } => {
            let (id, folder) = location(&raw)?;
            let mut canonical = Url::parse("https://archive.org/download/")?;
            canonical
                .path_segments_mut()
                .unwrap()
                .pop_if_empty()
                .push(&id)
                .extend(folder.split('/').filter(|s| !s.is_empty()));
            archive_url = Some(canonical.to_string());
            let mut bytes = vec![];
            download(
                Url::parse(&format!("https://archive.org/metadata/{id}"))?,
                &mut bytes,
                32 << 20,
                &stop,
            )
            .await?;
            let (title, tracks) = archive_tracks(&id, &folder, serde_json::from_slice(&bytes)?)?;
            ("archive", format!("{id}/{folder}"), title, tracks)
        }
        Source::Vault(title, paths) => {
            let title = clean(&title);
            let tracks = tokio::task::spawn_blocking(move || vault_tracks(paths)).await??;
            ("vault", title.clone(), title, tracks)
        }
    };
    Rules::title(&title)?;
    ensure!(
        !tracks.is_empty(),
        "No supported audio found in this folder or selection"
    );
    tracks.sort_by_cached_key(|t| sort_key(&t.name));
    let total = tracks.len();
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
    let mut items = vec![];
    let filename = |t: &Track| {
        let key = format!(
            "{prefix}-{:x}",
            Sha256::digest(format!("{identity}\0{}", t.name))
        );
        let name = format!("{key}.audio");
        (key, name)
    };
    let mut absent = HashSet::<MediaId>::new();
    if let Some(url) = archive_url {
        let order: std::collections::BTreeMap<_, _> = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (filename(t).1, i))
            .collect();
        let key = rescan
            .clone()
            .unwrap_or_else(|| MediaItem::group_key("archive", &title, ""));
        if rescan.is_some() {
            let existing = library
                .iter()
                .find(|(name, m)| m.library_key() == key && order.contains_key(*name));
            let (_,matched)=existing.context(
 "This folder has no matching files in this book. Check the original Internet Archive URL.",
 )?;
            // The item title can change upstream. Keep the original grouping and any local display overrides.
            title = matched.library_group().1.to_owned();
            let Reply::Data(ids) = service
                .execute(Command::MissingEpisodes { key: key.clone() })
                .await?
            else {
                bail!("Could not check recordings")
            };
            absent = serde_json::from_value(ids)?;
        }
        service
            .execute(Command::RememberArchive {
                key,
                source: yoto_domain::ArchiveSource { url, order },
            })
            .await?;
    }
    let mut added = 0;
    let mut restored = 0;
    let mut downloads = Downloads::new(
        tracks.iter().filter_map(|t| match &t.input {
            Input::Web(url)
                if library
                    .get(&filename(t).1)
                    .is_none_or(|m| absent.contains(&m.id)) =>
            {
                Some(url.clone())
            }
            _ => None,
        }),
        stop.clone(),
        1 << 30,
    );
    let mut failures = vec![];
    for (i, t) in tracks.into_iter().enumerate() {
        ensure!(
            !stop.load(Ordering::Relaxed),
            "Stopped. Completed files remain in Library."
        );
        let stage = if prefix == "archive" {
            "Downloading"
        } else {
            "Importing"
        };
        progress.send_replace(format!("{stage} {} / {total} · {}", i + 1, t.title));
        let (key, name) = filename(&t);
        let existing = library.remove(&name);
        let new = existing.is_none();
        let repair = existing.as_ref().is_some_and(|m| absent.remove(&m.id));
        if rescan.is_some()
            && !repair
            && !new
            && existing
                .as_ref()
                .is_some_and(|m| m.title != key && !m.author.is_empty())
        {
            continue;
        }
        let result: Result<MediaItem> = async {
            let mut m = if let Some(m) = existing.as_ref().filter(|_| !repair) {
                m.clone()
            } else {
                let dir = match &t.input {
                    Input::Web(url) => downloads.take(url).await?,
                    _ => tempfile::tempdir()?,
                };
                let path = dir.path().join(name);
                match t.input {
                    Input::Web(_) => tokio::fs::rename(dir.path().join("source"), &path).await?,
                    Input::File(file) => {
                        tokio::fs::copy(file, &path).await?;
                    }
                    Input::Zip(file, i) => {
                        let dest = path.clone();
                        tokio::task::spawn_blocking(move || extract(file, i, dest)).await??;
                    }
                }
                ensure!(!stop.load(Ordering::Relaxed), "Stopped");
                if let Some(m) = existing {
                    service
                        .execute(Command::RestoreEpisode { media: m.id, path })
                        .await?;
                    m
                } else {
                    tokio::time::timeout(Duration::from_secs(3600), import_file(&service, &path))
                        .await??
                }
            };
            if m.title == key || m.author.is_empty() || (new && prefix == "archive") {
                if m.title == key {
                    m.title = t.title.clone();
                }
                service
                    .execute(Command::UpdateMedia {
                        media: m.id,
                        metadata: MediaMetadata {
                            title: m.title.clone(),
                            author: title.clone(),
                            tags: m.tags.clone(),
                        },
                    })
                    .await?;
                m.author = title.clone();
            }
            Ok(m)
        }
        .await;
        match result {
            Ok(m) => {
                added += usize::from(new);
                restored += usize::from(repair);
                items.push(m)
            }
            Err(e) => failures.push(format!("{} — {e}", t.title)),
        }
    }
    ensure!(
        !stop.load(Ordering::Relaxed),
        "Stopped. Completed files remain in Library."
    );
    let mut msg = if rescan.is_some() {
        format!("{title} · {added} added · {restored} restored")
    } else {
        let n = playlists(&service, &title, &items).await?;
        let file_label = if items.len() == 1 { "file" } else { "files" };
        let list_label = if n == 1 { "playlist" } else { "playlists" };
        format!("{title} · {} {file_label} · {n} {list_label}", items.len())
    };
    if !absent.is_empty() {
        msg += &format!(" · {} missing files no longer in archive", absent.len());
    }
    if let Some(first) = failures.first() {
        msg += &format!(" · {} skipped. {first}", failures.len())
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_subfolder_and_derivatives() -> Result<()> {
        let (id, folder) = location("https://archive.org/download/Book_1/Side%20A/")?;
        assert_eq!(folder, "Side A");
        assert!(location("https://example.com/details/book").is_err());
        let (_, tracks) = archive_tracks(
            &id,
            &folder,
            serde_json::json!({"files":[
            {"name":"Side A/one.mp3","source":"derivative","original":"Side A/one #1.flac"},
            {"name":"Side A/one #1.flac","source":"original"},
            {"name":"Side A/hidden.mp3","private":"true"},
            {"name":"Side AA/other.mp3"},
            {"name":"Side A/../bad.mp3"},
            {"name":"Side A/two.ogg","source":"derivative","original":"Side A/two.shn"}
            ]}),
        )?;
        assert_eq!(tracks.len(), 2);
        let Input::Web(url) = &tracks[0].input else {
            panic!()
        };
        assert_eq!(
            url.as_str(),
            "https://archive.org/download/Book_1/Side%20A/one%20%231.flac"
        );
        assert!(sort_key("episode 2") < sort_key("episode 10"));
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn archive_rescan_retries_missing_tracks_in_order_without_duplicate_playlists()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let profile = dir.path().join("profile");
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
        let key = MediaItem::group_key("archive", "Show", "");
        let scan = |source: Source, available: &[usize]| {
            let files = [10, 2, 1]
                .map(|n| serde_json::json!({"name":format!("{n}.mp3"),"source":"original"}));
            let mut data = HashMap::from([(
                "/metadata/example".to_string(),
                serde_json::to_vec(
                    &serde_json::json!({"metadata":{"title":"Show"},"files":files}),
                )?,
            )]);
            for n in available {
                data.insert(format!("/download/example/{n}.mp3"), audio.clone());
            }
            Ok::<_, anyhow::Error>(FIXTURES.scope(
                data,
                run(
                    service.clone(),
                    source,
                    Arc::new(false.into()),
                    tokio::sync::watch::channel(String::new()).0,
                ),
            ))
        };
        let partial = scan(Source::Archive("example".into()), &[1, 10])?.await?;
        assert!(partial.contains("1 skipped"), "{partial}");
        let before = service.snapshot().await?;
        let url = before.archives[&key].url.clone();
        let rescan = || Source::RescanArchive {
            key: key.clone(),
            raw: url.clone(),
        };
        let first = before.media.iter().find(|m| m.title == "1").unwrap();
        let path = service.recording_path(first.original)?;
        std::fs::remove_file(path)?;
        let result = scan(rescan(), &[1, 2])?.await?;
        assert!(
            result.contains("1 added · 1 restored") && !result.contains("skipped"),
            "{result}"
        );
        let again = scan(rescan(), &[])?.await?;
        assert!(
            again.contains("0 added · 0 restored") && !again.contains("skipped"),
            "{again}"
        );
        let after = service.snapshot().await?;
        assert_eq!(after.playlists.len(), before.playlists.len());
        assert_eq!(after.jobs.len(), before.jobs.len() + 1);
        let mut tracks = after.media.iter().collect::<Vec<_>>();
        tracks.sort_by_key(|m| after.archives[&key].rank(m));
        assert_eq!(
            tracks.iter().map(|m| m.title.as_str()).collect::<Vec<_>>(),
            ["1", "2", "10"]
        );
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn season_zip_import() -> Result<()> {
        use std::io::Write;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("season.zip");
        let mp3 = std::process::Command::new("/usr/bin/ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-f",
                "mp3",
                "pipe:1",
            ])
            .output()?;
        assert!(mp3.status.success());
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&path)?);
        for name in [
            "season/10.mp3",
            "season/2.mp3",
            "../outside.mp3",
            "cover.jpg",
        ] {
            writer.start_file(name, zip::write::SimpleFileOptions::default())?;
            writer.write_all(&mp3.stdout)?;
        }
        writer.finish()?;
        let service = Session::connect(
            dir.path().join("profile"),
            yoto_infra::media::Tools::at("/usr/bin".into()),
            true,
        )
        .await?;
        // Simulate exiting after the first catalogue commit but before tagging it.
        use crate::podcast::pending::Pending;
        let profile = service.profile().to_owned();
        Pending::Collection(Source::Vault("Sample show".into(), vec![path])).save(&profile)?;
        let first = dir.path().join(format!(
            "vault-{:x}.audio",
            Sha256::digest(b"Sample show\0season.zip/season/2.mp3")
        ));
        std::fs::write(&first, &mp3.stdout)?;
        let original = import_file(&service, &first).await?.id;
        service.shutdown();
        drop(service);
        let service = Session::connect(
            profile.clone(),
            yoto_infra::media::Tools::at("/usr/bin".into()),
            true,
        )
        .await?;
        let Some(Pending::Collection(source)) = Pending::load(&profile)? else {
            panic!("lost import")
        };
        let msg = run(
            service.clone(),
            source,
            Arc::new(false.into()),
            tokio::sync::watch::channel(String::new()).0,
        )
        .await?;
        assert!(msg.contains("2 files · 1 playlist"), "{msg}");
        let snap = service.snapshot().await?;
        assert_eq!(snap.media.len(), 2);
        assert!(
            snap.media
                .iter()
                .any(|m| m.id == original && m.title == "2")
        );
        assert_eq!(snap.playlists.len(), 1);
        assert!(
            snap.media
                .iter()
                .all(|m| m.author == "Sample show" && !m.podcast())
        );
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "live Internet Archive test"]
    async fn live_archive_folder() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let service = Session::connect(
            dir.path().join("profile"),
            yoto_infra::media::Tools::at("/usr/bin".into()),
            true,
        )
        .await?;
        let msg = run(
            service.clone(),
            Source::Archive("https://archive.org/details/testmp3testfile".into()),
            Arc::new(false.into()),
            tokio::sync::watch::channel(String::new()).0,
        )
        .await?;
        assert!(msg.contains("1 file · 1 playlist"), "{msg}");
        Ok(())
    }
}
