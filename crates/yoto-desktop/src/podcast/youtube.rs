//! yt-dlp provides audio and metadata. Only validated YouTube IDs cross the
//! process boundary or enter the restart file, never user options or signed URLs.
use super::{
    collections::{Source, clean},
    *,
};
use serde_json::Value;
use std::{path::Path, process::Stdio};
use tokio::process::Command as Process;

fn valid(id: &str, playlist: bool) -> bool {
    (if playlist {
        (2..=128).contains(&id.len())
    } else {
        id.len() == 11
    }) && id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn source(raw: &str, playlist: bool) -> Result<Source> {
    let raw = raw.trim();
    let u = Url::parse(raw)
        .or_else(|_| Url::parse(&format!("https://{raw}")))
        .context("Enter a YouTube URL")?;
    ensure!(
        matches!(u.scheme(), "http" | "https")
            && matches!(
                u.domain(),
                Some(
                    "youtube.com"
                        | "www.youtube.com"
                        | "m.youtube.com"
                        | "music.youtube.com"
                        | "youtu.be"
                )
            ),
        "Enter a YouTube URL"
    );
    let mut parts = u.path_segments().context("Invalid YouTube URL")?;
    let first = parts.next();
    let query = |key: &str| {
        u.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let id = if playlist {
        query("list")
    } else if u.domain() == Some("youtu.be") {
        first.map(str::to_owned)
    } else if matches!(first, Some("shorts" | "embed" | "live")) {
        parts.next().map(str::to_owned)
    } else {
        query("v")
    };
    let id = id.filter(|s| valid(s, playlist)).context(if playlist {
        "Paste a YouTube link containing a playlist ID."
    } else {
        "Paste a YouTube video link."
    })?;
    Ok(Source::YouTube { id, playlist })
}

fn tool() -> Process {
    let mut cmd = Process::new(if Path::new("/usr/local/bin/yt-dlp").is_file() {
        "/usr/local/bin/yt-dlp"
    } else {
        "yt-dlp"
    });
    cmd.args([
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-update",
        "--no-progress",
        "--no-warnings",
        "--socket-timeout",
        "20",
        "--retries",
        "2",
        "--extractor-retries",
        "2",
    ]);
    if Path::new("/usr/bin/node").is_file() {
        cmd.args(["--js-runtimes", "node:/usr/bin/node"]);
    }
    cmd
}

async fn execute(cmd: &mut Process, stop: &AtomicBool) -> Result<Vec<u8>> {
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start yt-dlp or FFmpeg. Check that both are installed.")?;
    let mut stdout = child.stdout.take().unwrap().take(32 * 1024 * 1024);
    let mut stderr = child.stderr.take().unwrap().take(65536);
    let read = async {
        let mut data = vec![];
        let mut errors = vec![];
        tokio::try_join!(
            stdout.read_to_end(&mut data),
            stderr.read_to_end(&mut errors)
        )?;
        ensure!(
            data.len() < 32 * 1024 * 1024 && errors.len() < 65536,
            "Import response too large"
        );
        let status = child.wait().await?;
        if !status.success() {
            let error = String::from_utf8_lossy(&errors);
            let line = error
                .lines()
                .find(|s| s.starts_with("ERROR:"))
                .unwrap_or("Could not extract audio. Check availability and update yt-dlp.");
            bail!(
                "{}",
                line.split("https://")
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(240)
                    .collect::<String>()
            );
        }
        Ok(data)
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(3600), read) => result.context("YouTube import timed out")?,
        _ = async {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        } => bail!("Stopped"),
    }
}

fn field(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| v[*k].as_str())
        .map(clean)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

async fn tag(
    dir: &Path,
    output: &Path,
    info: &Value,
    list: Option<&Value>,
    index: usize,
    stop: &AtomicBool,
) -> Result<()> {
    let title = field(info, &["title", "track"]);
    Rules::title(&title)?;
    let artist = field(info, &["artist", "channel", "uploader"]);
    let (album, owner) = if let Some(list) = list {
        (
            field(list, &["title"]),
            field(list, &["channel", "uploader"]),
        )
    } else {
        (field(info, &["album", "title"]), artist.clone())
    };
    Rules::title(&album)?;
    let mut cmd = Process::new("/usr/bin/ffmpeg");
    cmd.current_dir(dir).args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-i",
        "audio.m4a",
    ]);
    if dir.join("audio.jpg").is_file() {
        cmd.args([
            "-protocol_whitelist",
            "file",
            "-f",
            "jpeg_pipe",
            "-i",
            "audio.jpg",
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
        cmd.args(["-map", "0:a:0"]);
    }
    cmd.args(["-c:a", "copy", "-map_metadata", "-1"]);
    let description = info["description"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(5000)
        .collect();
    for (key, value) in [
        ("title", title),
        ("artist", artist),
        ("album", album),
        ("album_artist", owner),
        ("track", index.to_string()),
        ("description", description),
        ("date", field(info, &["release_date", "upload_date"])),
        ("genre", field(info, &["genre"])),
        ("language", field(info, &["language"])),
        (
            "comment",
            format!(
                "https://www.youtube.com/watch?v={}",
                info["id"].as_str().unwrap_or_default()
            ),
        ),
    ] {
        if !value.is_empty() {
            cmd.arg("-metadata").arg(format!("{key}={value}"));
        }
    }
    execute(cmd.arg(output), stop).await?;
    Ok(())
}

async fn one(
    service: &Session,
    id: &str,
    list: Option<&Value>,
    collection: &str,
    index: usize,
    stop: &AtomicBool,
) -> Result<bool> {
    ensure!(valid(id, false), "Unavailable video");
    let dir = tempfile::tempdir()?;
    let key = Sha256::digest(format!("{collection}\0{id}"));
    let output = dir.path().join(format!("youtube-{key:x}.m4a"));
    if service.import_status(&output).await?.0.is_some() {
        return Ok(false);
    }
    let mut cmd = tool();
    cmd.current_dir(dir.path())
        .args([
            "--no-playlist",
            "--match-filter", "!is_live & !is_upcoming",
            "-f", "bestaudio[ext=m4a]/bestaudio/best",
            "-x", "--audio-format", "m4a", "--audio-quality", "160K",
            "--write-thumbnail", "--convert-thumbnails", "jpg",
            "-o", "audio.%(ext)s",
            "--print",
            "after_move:%(.{id,title,track,artist,channel,uploader,album,description,language,genre,upload_date,release_date})j",
            "--",
        ])
        .arg(format!("https://www.youtube.com/watch?v={id}"));
    let info: Value = serde_json::from_slice(&execute(&mut cmd, stop).await?)
        .context("No downloadable audio for this video")?;
    ensure!(info["id"] == id, "YouTube returned a different video");
    tag(dir.path(), &output, &info, list, index, stop).await?;
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    tokio::time::timeout(Duration::from_secs(3600), import_file(service, &output)).await??;
    Ok(true)
}

pub(super) async fn run(
    service: Arc<Session>,
    id: String,
    playlist: bool,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    ensure!(valid(&id, playlist), "Invalid YouTube identifier");
    let list: Option<Value> = if playlist {
        progress.send_replace("Reading YouTube playlist…".into());
        let mut cmd = tool();
        cmd.args(["--flat-playlist", "--dump-single-json", "--"])
            .arg(format!("https://www.youtube.com/playlist?list={id}"));
        Some(serde_json::from_slice(&execute(&mut cmd, &stop).await?)?)
    } else {
        None
    };
    process_entries(service, &id, list, stop, progress).await
}

async fn process_entries(
    service: Arc<Session>,
    id: &str,
    mut list: Option<Value>,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    let collection = if list.is_some() { id } else { "" };
    let entries = if let Some(list) = &mut list {
        let Value::Array(entries) = list["entries"].take() else {
            bail!("Missing YouTube playlist entries")
        };
        entries
    } else {
        vec![serde_json::json!({"id":id})]
    };
    ensure!(!entries.is_empty(), "This playlist has no available videos");
    let mut added = 0;
    let mut skipped = 0;
    let mut failed = vec![];
    for (i, item) in entries.iter().enumerate() {
        let title = field(item, &["title", "id"]);
        progress.send_replace(format!("YouTube · {} / {} · {title}", i + 1, entries.len()));
        let result = one(
            &service,
            item["id"].as_str().unwrap_or_default(),
            list.as_ref(),
            collection,
            i + 1,
            &stop,
        )
        .await;
        ensure!(
            !stop.load(Ordering::Relaxed),
            "Stopped. Completed files remain in Library."
        );
        match result {
            Ok(true) => added += 1,
            Ok(false) => skipped += 1,
            Err(e) => failed.push(format!("{title} — {e}")),
        }
    }
    let mut summary = format!("YouTube · {added} added · {skipped} already imported");
    if let Some(first) = failed.first() {
        summary += &format!(" · {} failed · {first}", failed.len());
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn youtube_link_selects_only_the_requested_source() -> Result<()> {
        let link = "https://music.youtube.com/watch?v=jNQXAC9IVRw&list=PLexample&index=7";
        let video = source(link, false)?;
        assert_eq!(video, source("youtu.be/jNQXAC9IVRw?t=5", false)?);
        assert_eq!(
            video,
            source("https://youtube.com/shorts/jNQXAC9IVRw", false)?
        );
        assert_eq!(
            source(link, true)?,
            Source::YouTube {
                id: "PLexample".into(),
                playlist: true
            }
        );
        for bad in [
            "https://youtube.com.evil.example/watch?v=jNQXAC9IVRw",
            "file:///tmp/test",
            "--config-location",
            "https://youtube.com/watch?v=abc%2Fxyz",
        ] {
            assert!(source(bad, false).is_err());
        }
        assert!(source("https://youtu.be/jNQXAC9IVRw", true).is_err());
        Ok(())
    }

    async fn fixture(dir: &Path) -> Result<Arc<Session>> {
        let profile = dir.join("library");
        std::fs::create_dir_all(profile.join("assets"))?;
        std::fs::write(profile.join("assets/.plaintext"), "1")?;
        Ok(Session::connect(
            profile,
            yoto_infra::media::Tools::at("/usr/bin".into()),
            true,
        )
        .await?)
    }

    #[tokio::test]
    async fn youtube_playlist_keeps_album_order_and_thumbnail() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let service = fixture(dir).await?;
        let stop = AtomicBool::new(false);
        execute(
            Process::new("/usr/bin/ffmpeg").current_dir(dir).args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "audio.m4a",
            ]),
            &stop,
        )
        .await?;
        image::RgbImage::new(320, 180).save(dir.join("audio.jpg"))?;
        let list = json!({"title":"Lessons","channel":"Teacher"});
        for i in [2, 1] {
            let info = json!({"title":format!("Part {i}"),"channel":format!("Guest {i}"),"description":"Lesson description","id":"jNQXAC9IVRw"});
            let output = dir.join(format!("test-{i}.m4a"));
            tag(dir, &output, &info, Some(&list), i, &stop).await?;
            let m = import_file(&service, &output).await?;
            assert_eq!(m.title, format!("Part {i}"));
            assert_eq!(m.library_group().1, "Lessons");
            assert_eq!(m.library_group().2, "Teacher");
            assert_eq!(m.album_position().track, Some(i as u32));
            assert!(m.icon.is_some());
            let probe = execute(
                Process::new("/usr/bin/ffprobe")
                    .args(["-v", "error", "-of", "json", "-show_format"])
                    .arg(output),
                &stop,
            )
            .await?;
            let data: Value = serde_json::from_slice(&probe)?;
            assert_eq!(data["format"]["tags"]["description"], "Lesson description");
            assert_eq!(data["format"]["tags"]["artist"], format!("Guest {i}"));
        }
        let snap = service.snapshot().await?;
        assert_eq!(snap.media.len(), 2);
        assert_eq!(snap.media[0].library_key(), snap.media[1].library_key());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "Uses yt-dlp with a short public video in a temporary profile"]
    async fn youtube_live_import() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let service = fixture(dir.path()).await?;
        let run_once = || {
            run(
                service.clone(),
                "jNQXAC9IVRw".into(),
                false,
                Arc::new(false.into()),
                tokio::sync::watch::channel(String::new()).0,
            )
        };
        let first = run_once().await?;
        assert!(first.contains("1 added"), "{first}");
        let again = run_once().await?;
        assert!(again.contains("1 already imported"), "{again}");
        let snap = service.snapshot().await?;
        assert_eq!(snap.media.len(), 1);
        let m = &snap.media[0];
        assert_eq!(m.title, "Me at the zoo");
        assert_eq!(m.library_group().2, "jawed");
        assert!(m.icon.is_some());
        Ok(())
    }
}
