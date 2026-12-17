//! Local Yoto exports. Only sibling files supply audio and artwork.
//! Never follow URLs, ownership information or paths supplied in the JSON.
use super::{collections::clean, *};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) fn is_card(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("card.json"))
}

struct Card {
    album: String,
    tags: Vec<(String, String)>,
    cover: Option<PathBuf>,
    tracks: Vec<(String, PathBuf, String)>,
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default().trim()
}
fn normalized(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn number(s: &str) -> Option<usize> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    s[..digits].parse().ok()
}

fn read_card(path: &Path) -> Result<Card> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 8 << 20,
        "Expected a local card.json up to 8 MiB"
    );
    let json: Value = serde_json::from_slice(&std::fs::read(path)?).context("Invalid card.json")?;
    let card = json.get("card").unwrap_or(&json);
    let album = clean(text(&card["title"]));
    Rules::title(&album)?;
    let details = &card["metadata"];
    let mut tags = vec![("album".into(), album.clone())];
    for (key, name) in [
        ("author", "artist"),
        ("author", "album_artist"),
        ("description", "description"),
        ("category", "genre"),
        ("narrator", "narrator"),
        ("copyright", "copyright"),
        ("minAge", "min_age"),
        ("maxAge", "max_age"),
    ] {
        let v = &details[key];
        let value = if let Some(n) = v.as_u64() {
            n.to_string()
        } else {
            text(v).to_owned()
        };
        if !value.is_empty() {
            tags.push((name.into(), value));
        }
    }
    if let Some(languages) = details["languages"].as_array() {
        tags.push((
            "language".into(),
            languages
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
        ));
    }
    ensure!(
        tags.iter()
            .all(|(_, v)| v.len() <= 32768 && !v.contains('\0')),
        "Invalid card metadata"
    );
    let mut titles = Vec::new();
    for chapter in card["content"]["chapters"]
        .as_array()
        .context("Missing card chapters")?
    {
        for t in chapter["tracks"]
            .as_array()
            .context("Missing chapter tracks")?
        {
            ensure!(
                t["type"].is_null() || t["type"] == "audio",
                "Only local audio cards are supported"
            );
            let title = [text(&t["title"]), text(&chapter["title"])]
                .into_iter()
                .find(|s| !s.is_empty())
                .context("Missing track title")?;
            titles.push(clean(title));
        }
    }
    ensure!(!titles.is_empty(), "No audio tracks on card");
    let mut files = vec![];
    let mut covers = vec![];
    for entry in std::fs::read_dir(path.parent().context("Missing card folder")?)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let file = entry.path();
        let ext = file
            .extension()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let stem = file
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if matches!(ext.as_str(), "mp3" | "m4a" | "m4b" | "flac") {
            files.push((number(stem), normalized(stem), file, ext));
        } else if stem.eq_ignore_ascii_case("cover")
            && matches!(ext.as_str(), "jpg" | "jpeg" | "png")
        {
            covers.push(file);
        }
    }
    covers.sort();
    let mut tracks = vec![];
    // Resolve every match before importing anything. Chapter keys are not positions.
    for (i, title) in titles.into_iter().enumerate() {
        let index = i + 1;
        let name = normalized(&title);
        let mut candidates = files.iter().enumerate().filter(|(_, f)| f.0 == Some(index));
        let pos = if let Some((pos, _)) = candidates.next() {
            ensure!(
                candidates.next().is_none(),
                "More than one file for track {index}"
            );
            pos
        } else {
            let mut matches = files
                .iter()
                .enumerate()
                .filter(|(_, f)| f.0.is_none() && f.1 == name && !name.is_empty());
            let (pos, _) = matches
                .next()
                .with_context(|| format!("Missing local audio for track {index} — {title}"))?;
            ensure!(matches.next().is_none(), "Ambiguous audio for {title}");
            pos
        };
        let (_, _, file, ext) = files.swap_remove(pos);
        tracks.push((title, file, ext));
    }
    Ok(Card {
        album,
        tags,
        cover: covers.into_iter().next(),
        tracks,
    })
}

pub(crate) async fn run(
    service: Arc<Session>,
    path: PathBuf,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    let card = tokio::task::spawn_blocking(move || read_card(&path)).await??;
    // Exports sometimes name a PNG cover.jpg. Probe the signature once.
    let cover_format = if let Some(path) = &card.cover {
        let mut header = [0; 8];
        tokio::fs::File::open(path)
            .await?
            .read_exact(&mut header)
            .await?;
        match image::guess_format(&header)? {
            image::ImageFormat::Png => "png_pipe",
            image::ImageFormat::Jpeg => "jpeg_pipe",
            _ => bail!("Expected a PNG or JPEG cover"),
        }
    } else {
        ""
    };
    let total = card.tracks.len();
    let dir = tempfile::tempdir()?;
    let mut added = 0;
    for (i, (title, input, ext)) in card.tracks.iter().enumerate() {
        let n = i + 1;
        progress.send_replace(format!("{} · {n}/{total} · {title}", card.album));
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(&card.tags, n, title))?);
        let mut file = tokio::fs::File::open(input).await?;
        let mut buf = vec![0; 65536];
        loop {
            let len = file.read(&mut buf).await?;
            if len == 0 {
                break;
            }
            hash.update(&buf[..len]);
        }
        let output = dir.path().join(format!("card-{:x}.{ext}", hash.finalize()));
        if service.import_status(&output).await?.0.is_some() {
            continue;
        }
        let mut cmd = tokio::process::Command::new("/usr/bin/ffmpeg");
        cmd.kill_on_drop(true)
            .args([
                "-nostdin",
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-f",
                match ext.as_str() {
                    "mp3" => "mp3",
                    "flac" => "flac",
                    _ => "mov",
                },
                "-i",
            ])
            .arg(input);
        if let Some(cover) = &card.cover {
            cmd.args(["-protocol_whitelist", "file", "-f", cover_format, "-i"])
                .arg(cover)
                .args([
                    "-map",
                    "0:a:0",
                    "-map",
                    "1:v:0",
                    "-c:v",
                    "copy",
                    "-disposition:v:0",
                    "attached_pic",
                ]);
        } else {
            cmd.args(["-map", "0:a:0", "-map", "0:v:0?", "-c:v", "copy"]);
        }
        cmd.args(["-c:a", "copy", "-map_metadata", "0"]);
        for (key, value) in &card.tags {
            cmd.arg("-metadata").arg(format!("{key}={value}"));
        }
        cmd.arg("-metadata")
            .arg(format!("title={title}"))
            .arg("-metadata")
            .arg(format!("track={n}/{total}"))
            .args(["-metadata", "disc=1"]);
        let result = cmd.arg(&output).output().await?;
        ensure!(result.status.success(), "Could not tag track {n} — {title}");
        tokio::time::timeout(Duration::from_secs(3600), import_file(&service, &output)).await??;
        tokio::fs::remove_file(output).await?;
        added += 1;
    }
    Ok(format!(
        "{} · {added} added · {} already imported",
        card.album,
        total - added
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn card_manifest_checks_all_sibling_matches_before_import() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let json = dir.path().join("card.json");
        std::fs::write(
            &json,
            serde_json::to_vec(
                &serde_json::json!({"card":{"title":"Book","metadata":{"author":"Writer"},"content":{"chapters":[{"key":"7","title":"Opening","tracks":[{"type":"audio","trackUrl":"https://example.invalid/file"}]},{"key":"1","tracks":[{"title":"Story"}]}]}}}),
            )?,
        )?;
        std::fs::write(dir.path().join("02. Story.mp3"), [])?;
        assert!(read_card(&json).is_err());
        std::fs::write(dir.path().join("01. Opening.mp3"), [])?;
        let card = read_card(&json)?;
        assert_eq!(card.tracks[0].0, "Opening");
        assert_eq!(card.tracks[1].0, "Story");
        std::fs::write(dir.path().join("01. Other.mp3"), [])?;
        assert!(read_card(&json).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn import_card_with_mislabeled_png_and_untagged_mp3() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let manifest = if let Some(example) = std::env::var_os("SPOOL_CARD_EXAMPLE") {
            PathBuf::from(example)
        } else {
            let json = dir.path().join("card.json");
            std::fs::write(
                &json,
                serde_json::to_vec(
                    &serde_json::json!({"card":{"title":"Book","metadata":{"author":"Writer","description":"A story","languages":["en"],"category":"stories"},"content":{"chapters":[{"tracks":[{"title":"Story","format":"aac"}]}]}}}),
                )?,
            )?;
            image::RgbImage::new(64, 96)
                .save_with_format(dir.path().join("cover.jpg"), image::ImageFormat::Png)?;
            assert!(
                std::process::Command::new("/usr/bin/ffmpeg")
                    .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=1"])
                    .arg(dir.path().join("01. Story.mp3"))
                    .status()?
                    .success()
            );
            json
        };
        let card = read_card(&manifest)?;
        let profile = dir.path().join("profile");
        // FFprobe below inspects the tagged library file directly.
        std::fs::create_dir_all(profile.join("assets"))?;
        std::fs::write(profile.join("assets/.plaintext"), "1")?;
        let service = Session::connect(
            profile,
            yoto_infra::media::Tools::at("/usr/bin".into()),
            true,
        )
        .await?;
        for _ in 0..2 {
            run(
                service.clone(),
                manifest.clone(),
                tokio::sync::watch::channel(String::new()).0,
            )
            .await?;
            let mut snap = service.snapshot().await?;
            assert_eq!(snap.media.len(), card.tracks.len());
            snap.media.sort_by_key(|m| m.album_position().order());
            for (i, m) in snap.media.iter().enumerate() {
                assert_eq!(m.title, card.tracks[i].0);
                assert_eq!(m.album_position().track, Some(i as u32 + 1));
                let album = m.album.as_ref().unwrap();
                assert_eq!(album.name, card.album);
                assert!(card.tags.contains(&("artist".into(), album.artist.clone())));
                assert!(m.icon.is_some());
                assert_eq!(m.info.codec, "mp3");
            }
            let original = service.recording_path(snap.media[0].original)?;
            let output = std::process::Command::new("/usr/bin/ffprobe")
                .args(["-v", "error", "-show_format", "-of", "json"])
                .arg(original)
                .output()?;
            let probe: Value = serde_json::from_slice(&output.stdout)?;
            for (key, value) in &card.tags {
                assert_eq!(probe["format"]["tags"][key], *value, "{key}");
            }
        }
        Ok(())
    }
}
