use super::*;
use std::collections::BTreeSet;

impl Service {
    /// None for the selection means rename every current member. A new book has
    /// an identity independent of its title so subsequent renames keep Yoto bindings.
    pub(super) fn edit_book(
        &self,
        selection: Option<Vec<MediaId>>,
        key: Option<String>,
        title: String,
    ) -> Result<()> {
        let guard = self.asset_mutation.lock().map_err(storage)?;
        let all = self.db.list::<MediaItem>(Table::Media)?;
        let names = self.db.library_names()?;
        let title = title.trim();
        let rename = selection.is_none();
        let target = if let Some(key) = key {
            let member = all.iter().find(|m| m.library_key() == key);
            if member.is_none() && !rename {
                return Err(Failure::Validation("This book no longer exists.".into()));
            }
            let (_, name, artist, _) = member.map(MediaItem::library_group).unwrap_or_default();
            BookAssignment {
                key,
                name: name.into(),
                artist: artist.into(),
            }
        } else {
            Rules::title(title)?;
            let normalize = |s: &str| {
                s.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
            };
            let normalized = normalize(title);
            if all.iter().any(|m| {
                normalize(
                    names
                        .get(&m.library_key())
                        .map(String::as_str)
                        .unwrap_or(m.library_group().1),
                ) == normalized
            }) {
                return Err(Failure::Validation(
                    "This book already exists. Choose Add to a book.".into(),
                ));
            }
            BookAssignment {
                key: format!("book:{}", MediaId::new()),
                name: title.into(),
                artist: String::new(),
            }
        };
        let album = if rename {
            if title.is_empty() {
                target.name.as_str()
            } else {
                Rules::title(title)?;
                title
            }
        } else {
            names
                .get(&target.key)
                .map(String::as_str)
                .unwrap_or(&target.name)
        };
        let mut ids: BTreeSet<_> = selection.unwrap_or_default().into_iter().collect();
        if !rename && ids.is_empty() {
            return Err(Failure::Validation("Select files first.".into()));
        }
        let mut edits = Vec::new();
        let result = (|| {
            for mut m in all {
                let included = if rename {
                    m.library_key() == target.key
                } else {
                    ids.remove(&m.id)
                };
                if !included {
                    continue;
                }
                let (_, name, artist, _) = m.library_group();
                let book = if rename {
                    BookAssignment {
                        key: target.key.clone(),
                        name: name.into(),
                        artist: artist.into(),
                    }
                } else {
                    target.clone()
                };
                let original = self.asset(m.original)?;
                let lease = self.store.materialize(&original)?;
                let status = std::process::Command::new("/usr/bin/python3")
                    .args(["-I", "-c", include_str!("album.py")])
                    .arg(lease.path())
                    .env("SPOOL_ALBUM", album)
                    .output()
                    .map_err(storage)?;
                if !status.status.success() {
                    return Err(Failure::Validation(format!(
                        "Could not write the Album tag for “{}”. Check the audio format and python3-mutagen installation. No files were moved.",
                        m.title
                    )));
                }
                m.album
                    .get_or_insert_with(|| AlbumMetadata {
                        title_checked: false,
                        artwork_checked: false,
                        position: None,
                        name: String::new(),
                        artist: String::new(),
                    })
                    .name = album.into();
                m.book = Some(book);
                let new = self.store.put(lease.path(), &original.extension)?;
                edits.push((m, new));
            }
            if !ids.is_empty() {
                return Err(Failure::Validation(
                    "Some files are no longer available.".into(),
                ));
            }
            self.db
                .commit_book(&edits, rename.then_some((target.key.as_str(), title)))
        })();
        if let Err(error) = result {
            for (_, asset) in edits {
                let _ = self.store.delete(asset.id);
            }
            return Err(error);
        }
        drop(guard);
        self.collect_garbage()?;
        self.store.organize(&self.db)
    }
}

impl Service {
    pub(super) fn compress_book(
        &self,
        key: String,
        originals: Vec<(MediaId, AssetId)>,
    ) -> Result<()> {
        let protection = self.protect_assets()?;
        let mut seen = BTreeSet::new();
        let mut edits = Vec::new();
        let result = (|| {
            if originals.is_empty() {
                return Err(Failure::Validation(
                    "No lossless audio in this book.".into(),
                ));
            }
            for (id, expected) in originals {
                let item = self.media(id)?;
                if !seen.insert(id)
                    || item.original != expected
                    || item.library_key() != key
                    || !item.can_compress()
                {
                    return Err(Failure::Conflict);
                }
                let input = self.store.materialize(&self.asset(expected)?)?;
                let output = self.store.lease("m4a")?;
                let (source, tags) = self.tools.probe_import(input.path())?;
                if source.codec != item.info.codec {
                    return Err(Failure::Conflict);
                }
                let mut cmd = crate::media::command(&self.tools.ffmpeg);
                cmd.args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-xerror",
                    "-y",
                    "-protocol_whitelist",
                    "file",
                    "-i",
                ])
                .arg(input.path())
                .args([
                    "-map",
                    "0:a:0",
                    "-map_metadata",
                    "0",
                    "-map_chapters",
                    "0",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "128k",
                ]);
                if let Some(index) = tags.cover {
                    cmd.args([
                        "-map",
                        &format!("0:{index}"),
                        "-c:v",
                        "copy",
                        "-disposition:v:0",
                        "attached_pic",
                    ]);
                }
                if item.info.sample_rate > 48000 {
                    cmd.args(["-ar", "48000"]);
                }
                if item.info.channels > 2 {
                    cmd.args(["-ac", "2"]);
                }
                cmd.args(["-movflags", "+faststart", "-f", "ipod"])
                    .arg(output.path());
                let encoded =
                    crate::process::output(cmd, 16000, std::time::Duration::from_secs(7200))?;
                if !encoded.status.success() {
                    return Err(Failure::Media(format!(
                        "Could not compress “{}”. No originals were replaced.",
                        item.title
                    )));
                }
                let (mut info, new_tags) = self.tools.probe_import(output.path())?;
                if info.codec != "aac"
                    || info.duration.micros().abs_diff(item.info.duration.micros()) > 100_000
                    || (tags.cover.is_some() && new_tags.cover.is_none())
                {
                    return Err(Failure::Media(format!(
                        "Could not verify “{}”. No originals were replaced.",
                        item.title
                    )));
                }
                // AAC padding must not move existing trim or chapter boundaries.
                info.duration = item.info.duration;
                let peaks = self.tools.waveform(output.path(), info.duration)?;
                let wave = self.store.lease("json")?;
                std::fs::write(wave.path(), serde_json::to_vec(&peaks).map_err(storage)?)
                    .map_err(storage)?;
                let audio = self.store.put(output.path(), "m4a")?;
                let waveform = match self.store.put(wave.path(), "json") {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = self.store.delete(audio.id);
                        return Err(e);
                    }
                };
                edits.push((item, info, audio, waveform));
            }
            let _guard = self.asset_mutation.lock().map_err(storage)?;
            self.db.commit_compression(&edits)
        })();
        if let Err(e) = result {
            for (_, _, audio, waveform) in edits {
                let _ = self.store.delete(audio.id);
                let _ = self.store.delete(waveform.id);
            }
            return Err(e);
        }
        drop(protection);
        self.collect_garbage()?;
        self.store.organize(&self.db)
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn compress_book_keeps_ids_tags_and_lossy_audio_and_rolls_back_on_conflict() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let service = Service::isolated(
        root.path().join("profile"),
        crate::media::Tools::at("/usr/bin".into()),
        [7; 32],
    )?;
    let cover = root.path().join("cover.png");
    image::RgbaImage::from_pixel(64, 64, image::Rgba([10u8, 80, 130, 255]))
        .save(&cover)
        .unwrap();
    let mut selections = vec![];
    for ext in ["flac", "wav", "mp3", "m4a"] {
        let path = root.path().join(format!("sample.{ext}"));
        let mut cmd = crate::media::command(&service.tools.ffmpeg);
        cmd.args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=3"]);
        if ext == "flac" {
            cmd.args(["-i"]).arg(&cover).args([
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:v",
                "copy",
                "-disposition:v",
                "attached_pic",
            ]);
        }
        assert!(
            cmd.args([
                "-ac",
                "2",
                "-metadata",
                "album=Ocean",
                "-metadata",
                "track=3"
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success()
        );
        selections.push(ImportSelection::LocalFile { path });
    }
    let worker = service.start();
    service.execute(Command::Import(selections)).await?;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while service.snapshot().unwrap().media.len() != 4 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    worker.abort();
    let _ = worker.await;
    let before = service.snapshot()?.media;
    let key = before[0].library_key();
    let ids: Vec<_> = before
        .iter()
        .filter(|m| m.can_compress())
        .map(|m| (m.id, m.original))
        .collect();
    assert_eq!(ids.len(), 2);
    let lossy = before.iter().find(|m| !m.can_compress()).unwrap();
    assert!(
        service
            .compress_book(key.clone(), vec![ids[0], (lossy.id, lossy.original)])
            .is_err()
    );
    assert_eq!(service.media(ids[0].0)?.original, ids[0].1);
    service
        .execute(Command::CompressBook {
            key,
            originals: ids,
        })
        .await?;
    for m in before {
        let current = service.media(m.id)?;
        if !m.can_compress() {
            assert_eq!(m.original, current.original);
            continue;
        }
        assert_ne!(current.original, m.original);
        assert!(service.store.missing(m.original)?);
        assert_eq!(current.info.duration, m.info.duration);
        assert_eq!(current.album_position().order(), m.album_position().order());
        assert_eq!(current.library_key(), m.library_key());
        assert_eq!(current.recipes, m.recipes);
        assert_eq!(service.recipe(m.recipes[0])?.original, current.original);
        let asset = service.asset(current.original)?;
        assert_eq!(asset.extension, "m4a");
        let lease = service.store.materialize(&asset)?;
        let (info, tags) = service.tools.probe_import(lease.path())?;
        assert_eq!(info.codec, "aac");
        assert_eq!(current.info.codec, "aac");
        assert_eq!(tags.album.name, "Ocean");
        if m.info.codec == "flac" {
            assert!(tags.cover.is_some());
        }
        service.execute(Command::Waveform(m.id)).await?;
    }
    Ok(())
}
