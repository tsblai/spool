//! LibriVox catalogue sections are numbered book tracks, independent of RSS dates.
use super::*;
use collections::clean;
use minuspod::MinusPod;
use serde_json::Value;
use std::path::Path;
use tokio::process::Command as Process;
use yoto_infra::media::Tools;

async fn book_id(url: Url, stop: &AtomicBool) -> Result<u64> {
    ensure!(
        matches!(url.domain(), Some("librivox.org" | "www.librivox.org")) && url.port().is_none(),
        "Invalid LibriVox address"
    );
    if let Some(id) = url.path().trim_end_matches('/').strip_prefix("/rss/") {
        return Ok(id.parse()?);
    }
    let mut page = vec![];
    download(url, &mut page, 8 << 20, stop).await?;
    let page = std::str::from_utf8(&page)?;
    page.split("librivox.org/rss/")
        .skip(1)
        .find_map(|s| s.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
        .context("Paste a LibriVox book page or RSS link")
}

async fn cover(id: u64, path: &Path, stop: &AtomicBool) -> Result<()> {
    let rss = Url::parse(&format!("https://librivox.org/rss/{id}"))?;
    let mut xml = vec![];
    download(rss.clone(), &mut xml, 8 << 20, stop).await?;
    let url = {
        let doc = roxmltree::Document::parse(std::str::from_utf8(&xml)?)?;
        doc.descendants()
            .find(|n| n.has_tag_name("channel"))
            .and_then(|n| artwork(n, &rss))
            .context("No cover")?
    };
    let mut bytes = vec![];
    download(url, &mut bytes, 8 << 20, stop).await?;
    ensure!(
        bytes.starts_with(&[0xff, 0xd8, 0xff]) || bytes.starts_with(b"\x89PNG"),
        "Unsupported cover image"
    );
    tokio::fs::write(path, bytes).await?;
    Ok(())
}

fn words(data: &Value) -> Vec<(String, f64, f64)> {
    data["segments"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|s| s["words"].as_array().into_iter().flatten())
        .filter_map(|w| {
            let text: String = w["word"]
                .as_str()?
                .to_ascii_lowercase()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .collect();
            let a = w["start"].as_f64()?;
            let b = w["end"].as_f64()?;
            (a >= 0. && b >= a && !text.is_empty()).then_some((text, a, b))
        })
        .collect()
}

// Require an actual quiet interval near a word boundary. Whisper often assigns
// the entire pause to the next word, even across a speaker change.
fn pause(pcm: &[u8], at: f64) -> Option<f64> {
    let start = (at - 0.45).max(0.);
    let mut quiet = 0;
    for (i, frame) in pcm
        .chunks_exact(320)
        .enumerate()
        .skip((start * 100.) as usize)
    {
        let t = i as f64 / 100.;
        if t > at + 0.65 {
            break;
        }
        if frame
            .chunks_exact(2)
            .all(|v| i16::from_le_bytes([v[0], v[1]]).unsigned_abs() < 550)
        {
            quiet += 1;
            if quiet >= 16 && t >= at + 0.04 {
                return Some(t - 0.075);
            }
        } else {
            quiet = 0;
        }
    }
    None
}

fn cuts(data: &Value, pcm: &[u8], tail: f64) -> Vec<(f64, f64)> {
    let w = words(data);
    let mut result = vec![];
    for (i, (_, start, _)) in w.iter().enumerate() {
        if *start > 20. {
            break;
        }
        let mut text = String::new();
        for (word, _, end) in w.iter().skip(i).take(48) {
            if *end > 44. {
                break;
            }
            text.push_str(word);
            let normalized = text.replace("librevox", "librivox");
            if normalized.starts_with("thisisalibrivoxrecording")
                && normalized.contains("publicdomain")
                && normalized.ends_with("librivoxorg")
            {
                let left = if i == 0 && *start < 2. {
                    Some(0.)
                } else if i > 0 {
                    pause(pcm, w[i - 1].2)
                } else {
                    None
                };
                if let (Some(a), Some(b)) = (left, pause(pcm, *end))
                    && a <= *start + 0.2
                    && b - a >= 5.
                {
                    result.push((a, b));
                }
                break;
            }
        }
        if !result.is_empty() {
            break;
        }
    }
    // The second window begins at 45s. Never remove an ordinary "end of chapter".
    for i in 1..w.len() {
        let start = w[i].1;
        if start < 45. || w[i - 1].2 < 45. {
            continue;
        }
        let text = w[i..]
            .iter()
            .map(|x| x.0.as_str())
            .collect::<String>()
            .replace("librevox", "librivox");
        if (text.starts_with("endofthislibrivoxrecording")
            || text.starts_with("endofalibrivoxrecording")
            || text.starts_with("endoflibrivoxrecording"))
            && let Some(a) = pause(pcm, w[i - 1].2)
            && a >= 45.
            && a <= start + 0.2
        {
            result.push((tail + a - 45., f64::INFINITY));
            break;
        }
    }
    result
}

async fn detect(
    api: &MinusPod,
    dir: &Path,
    tools: &Tools,
    stop: &AtomicBool,
) -> Result<Vec<(f64, f64)>> {
    let probe = Process::new(&tools.ffprobe)
        .current_dir(dir)
        .args([
            "-v",
            "error",
            "-f",
            "mp3",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
            "source",
        ])
        .kill_on_drop(true)
        .output()
        .await?;
    let duration = std::str::from_utf8(&probe.stdout)?.trim().parse::<f64>()?;
    if !duration.is_finite() || duration < 25. {
        return Ok(vec![]);
    }
    let tail = (duration - 30.).max(45.);
    let mut pcm = Vec::new();
    for (start, len) in [(0., 45), (tail, 30)] {
        if start >= duration {
            break;
        }
        let out = Process::new(&tools.ffmpeg)
            .current_dir(dir)
            .args([
                "-nostdin",
                "-v",
                "error",
                "-ss",
                &start.to_string(),
                "-f",
                "mp3",
                "-i",
                "source",
                "-t",
                &len.to_string(),
                "-vn",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-f",
                "s16le",
                "pipe:1",
            ])
            .kill_on_drop(true)
            .output()
            .await?;
        ensure!(out.status.success(), "Could not sample chapter");
        pcm.extend(out.stdout);
        if pcm.len() < 45 * 32000 {
            break;
        }
    }
    tokio::fs::write(dir.join("sample.raw"), &pcm).await?;
    let status = Process::new(&tools.ffmpeg)
        .current_dir(dir)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "s16le",
            "-ar",
            "16000",
            "-ac",
            "1",
            "-i",
            "sample.raw",
            "sample.mp3",
        ])
        .kill_on_drop(true)
        .status()
        .await?;
    ensure!(status.success(), "Could not encode speech sample");
    let data = api.transcript(&dir.join("sample.mp3"), stop).await?;
    ensure!(
        data["segments"]
            .as_array()
            .is_some_and(|s| s.is_empty() || s.iter().any(|v| v["words"].is_array())),
        "MinusPod did not return word timestamps"
    );
    Ok(cuts(&data, &pcm, tail))
}

async fn save(
    tools: &Tools,
    dir: &Path,
    output: &Path,
    cover: Option<&Path>,
    ranges: &[(f64, f64)],
    tags: &[(&str, &str)],
) -> Result<()> {
    let mut cmd = Process::new(&tools.ffmpeg);
    cmd.current_dir(dir)
        .args(["-nostdin", "-v", "error", "-protocol_whitelist", "file"]);
    if ranges.is_empty() {
        cmd.args(["-f", "mp3", "-i", "source"]);
    } else {
        // Only fixed local names enter the concat manifest. Preserve original MP3 frames.
        let mut manifest = String::new();
        let mut from = 0.;
        for &(a, b) in ranges {
            if a > from {
                manifest.push_str(&format!("file source\ninpoint {from}\noutpoint {a}\n"));
            }
            from = b;
        }
        if from.is_finite() {
            manifest.push_str(&format!("file source\ninpoint {from}\n"));
        }
        tokio::fs::write(dir.join("parts"), manifest).await?;
        cmd.args(["-f", "concat", "-safe", "1", "-i", "parts"]);
    }
    if let Some(pic) = cover {
        cmd.args(["-protocol_whitelist", "file", "-i"])
            .arg(pic)
            .args([
                "-map",
                "0:a:0",
                "-map",
                "1:v:0",
                "-c:v",
                "copy",
                "-disposition:v",
                "attached_pic",
            ]);
    } else {
        cmd.args(["-map", "0:a:0"]);
    }
    cmd.args(["-c:a", "copy", "-map_metadata", "-1"]);
    for (key, value) in tags {
        cmd.arg("-metadata").arg(format!("{key}={value}"));
    }
    ensure!(
        cmd.arg(output).kill_on_drop(true).status().await?.success(),
        "Could not save LibriVox chapter"
    );
    Ok(())
}

pub(super) async fn run(
    service: Arc<Session>,
    url: String,
    strip: bool,
    stop: Arc<AtomicBool>,
    progress: tokio::sync::watch::Sender<String>,
) -> Result<String> {
    progress.send_replace("Reading LibriVox catalogue".into());
    let id = book_id(Url::parse(&url)?, &stop).await?;
    let mut bytes = vec![];
    download(
        Url::parse(&format!(
            "https://librivox.org/api/feed/audiobooks/?id={id}&format=json&extended=1"
        ))?,
        &mut bytes,
        16 << 20,
        &stop,
    )
    .await?;
    let data: Value = serde_json::from_slice(&bytes)?;
    let book = &data["books"][0];
    ensure!(book["id"] == id.to_string(), "LibriVox book unavailable");
    let title = clean(book["title"].as_str().context("Missing book title")?);
    let author = clean(
        &book["authors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                format!(
                    "{} {}",
                    a["first_name"].as_str().unwrap_or(""),
                    a["last_name"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
    );
    let sections = book["sections"]
        .as_array()
        .filter(|v| !v.is_empty())
        .context("No LibriVox chapters")?;
    // Track zero is treated as missing by the library. Compute the offset
    // before skipping existing files so resumed imports keep the same order.
    let offset = u32::from(sections.iter().any(|s| {
        s["section_number"]
            .as_str()
            .and_then(|n| n.parse::<u32>().ok())
            == Some(0)
    }));
    let mut pending = vec![];
    for s in sections {
        let number = s["section_number"]
            .as_str()
            .context("Missing chapter number")?
            .parse::<u32>()?;
        let sid = s["id"]
            .as_str()
            .context("Missing chapter ID")?
            .parse::<u64>()?;
        let name = format!("librivox-{id}-{sid}.mp3");
        if service.import_status(Path::new(&name)).await?.0.is_some() {
            continue;
        }
        let mut link = Url::parse(s["listen_url"].as_str().context("Missing chapter URL")?)?;
        ensure!(
            matches!(link.domain(), Some("archive.org" | "www.archive.org"))
                && link.path().starts_with("/download/"),
            "Unexpected LibriVox audio source"
        );
        let _ = link.set_scheme("https");
        let track = number
            .checked_add(offset)
            .context("Invalid chapter number")?;
        pending.push((track, s, link, name));
    }
    pending.sort_by_key(|p| p.0);
    if pending.is_empty() {
        return Ok(format!("{title} is already in your library"));
    }
    let api = if strip && book["language"] == "English" {
        Some(MinusPod::connect().await?)
    } else {
        None
    };
    let tools = Tools::bundled()?;
    let work = tempfile::tempdir()?;
    let pic = work.path().join("cover.jpg");
    let image = cover(id, &pic, &stop).await.ok().map(|_| pic.as_path());
    let mut downloads =
        Downloads::new(pending.iter().map(|p| p.2.clone()), stop.clone(), 512 << 20);
    let count = pending.len();
    let mut trimmed = 0;
    for (index, (number, s, link, name)) in pending.into_iter().enumerate() {
        progress.send_replace(format!("{title} · Chapter {} of {count}", index + 1));
        let dir = downloads.take(&link).await.map_err(|err| {
            anyhow::anyhow!(
                "LibriVox track {number} download failed: {err}. Retry the book to continue."
            )
        })?;
        let ranges = if let Some(api) = &api
            && s["language"].as_str().is_none_or(|lang| lang == "English")
        {
            progress.send_replace(format!("Checking announcements · {} of {count}", index + 1));
            detect(api, dir.path(), &tools, &stop).await?
        } else {
            vec![]
        };
        trimmed += ranges.len();
        let readers = clean(
            &s["readers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["display_name"].as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
        let mut chapter = clean(s["title"].as_str().unwrap_or(""));
        if chapter.is_empty() {
            chapter = format!("Chapter {number}");
        }
        let output = dir.path().join(name);
        save(
            &tools,
            dir.path(),
            &output,
            image,
            &ranges,
            &[
                ("album", &title),
                ("album_artist", &author),
                ("artist", &author),
                ("narrator", &readers),
                ("comment", &format!("LibriVox · Read by {readers}")),
                ("title", &chapter),
                ("track", &number.to_string()),
                ("genre", "Audiobook"),
            ],
        )
        .await?;
        ensure!(!stop.load(Ordering::Relaxed), "Stopped");
        import_file(&service, &output).await?;
    }
    Ok(format!(
        "{title} · {count} chapters imported · {trimmed} announcements removed"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protects_heading_and_requires_pause() {
        let data = serde_json::json!({"segments":[{"words":[
        {"start":0.,"end":2.,"word":"Chapter one."},
        {"start":3.,"end":8.,"word":"This is a LibreVox recording. All recordings are in the public domain."},
        {"start":8.,"end":13.,"word":"Visit LibreVox.org."},
        {"start":14.,"end":16.,"word":"Once upon a time"},
        {"start":62.,"end":65.,"word":"last line."},
        {"start":66.,"end":69.,"word":"End of this LibriVox recording."}
        ]}]});
        let ranges = cuts(&data, &vec![0; 75 * 32000], 270.);
        assert_eq!(ranges.len(), 2);
        assert!((1.9..2.3).contains(&ranges[0].0) && (12.9..13.3).contains(&ranges[0].1));
        assert!((289.9..290.3).contains(&ranges[1].0));
        assert!(cuts(&data, &vec![42; 75 * 32000], 270.).is_empty());
        assert!(cuts(&serde_json::json!({"segments":[]}), &[], 45.).is_empty());
    }

    #[tokio::test]
    #[ignore = "Uses configured MinusPod and a public chapter sample"]
    async fn librivox_live_sample() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = root.path().join("library");
        std::fs::create_dir_all(profile.join("assets"))?;
        std::fs::write(profile.join("assets/.plaintext"), "1")?;
        let tools = Tools::at("/usr/bin".into());
        let service = Session::connect(profile, tools.clone(), true).await?;
        let stop = Arc::new(AtomicBool::new(false));
        let id = book_id(
            Url::parse("https://librivox.org/the-count-of-monte-cristo-by-alexandre-dumas/")?,
            &stop,
        )
        .await?;
        assert_eq!(id, 47);
        let mut data = vec![];
        download(
            Url::parse("https://librivox.org/api/feed/audiobooks/?id=47&format=json&extended=1")?,
            &mut data,
            16 << 20,
            &stop,
        )
        .await?;
        let mut catalog: Value = serde_json::from_slice(&data)?;
        let list = catalog["books"][0]["sections"].as_array_mut().unwrap();
        list.truncate(1);
        let link = Url::parse(list[0]["listen_url"].as_str().unwrap())?;
        let clip = root.path().join("clip.mp3");
        let mut response = get(link.clone()).await?;
        let mut sample = vec![];
        while sample.len() < 480000 {
            sample.extend(response.chunk().await?.context("Short sample")?);
        }
        std::fs::write(&clip, sample)?;
        ensure!(
            Process::new(&tools.ffmpeg)
                .current_dir(root.path())
                .args([
                    "-v",
                    "error",
                    "-i",
                    "clip.mp3",
                    "-t",
                    "55",
                    "-c:a",
                    "copy",
                    "sample.mp3"
                ])
                .status()
                .await?
                .success(),
            "Sample failed"
        );
        let pic = root.path().join("cover.jpg");
        cover(id, &pic, &stop).await?;
        let fixtures=HashMap::from([
 ("/api/feed/audiobooks/".into(),serde_json::to_vec(&catalog)?),
 (link.path().into(),std::fs::read(root.path().join("sample.mp3"))?),
 ("/rss/47".into(),b"<rss><channel><image><url>https://example.org/art.jpg</url></image></channel></rss>".to_vec()),
 ("/art.jpg".into(),std::fs::read(pic)?)
 ]);
        let (tx, _rx) = tokio::sync::watch::channel(String::new());
        FIXTURES
            .scope(fixtures, async {
                let run_once = || {
                    run(
                        service.clone(),
                        "https://librivox.org/rss/47".into(),
                        true,
                        stop.clone(),
                        tx.clone(),
                    )
                };
                let msg = run_once().await?;
                assert!(msg.contains("1 announcements removed"), "{msg}");
                assert!(run_once().await?.contains("already"));
                let library = service.snapshot().await?;
                assert_eq!(library.media.len(), 1);
                let media = &library.media[0];
                assert!(media.title.contains("Marseilles"));
                assert_eq!(media.album_position().track, Some(1));
                assert!(media.icon.is_some());
                assert_eq!(media.author, "Alexandre Dumas");
                assert_eq!(media.album.as_ref().unwrap().name, "Count of Monte Cristo");
                let seconds = media.info.duration.seconds();
                assert!((42.5..45.).contains(&seconds), "Saved duration {seconds}");
                Ok(())
            })
            .await
    }

    #[tokio::test]
    #[ignore = "Downloads the complete LibriVox dramatic reading to a temporary library"]
    async fn librivox_zero_based_live() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = root.path().join("library");
        std::fs::create_dir_all(profile.join("assets"))?;
        std::fs::write(profile.join("assets/.plaintext"), "1")?;
        let service = Session::connect(profile, Tools::at("/usr/bin".into()), true).await?;
        let (tx, _rx) = tokio::sync::watch::channel(String::new());
        let url = "https://librivox.org/winnie-the-pooh-by-a-a-milne-5/";
        run(
            service.clone(),
            url.into(),
            false,
            Arc::new(AtomicBool::new(false)),
            tx,
        )
        .await?;
        let mut library = service.snapshot().await?;
        library.media.sort_by_key(|m| m.album_position().track);
        assert_eq!(library.media.len(), 11);
        assert!(library.media[0].title.starts_with("Dedication"));
        for (i, m) in library.media.iter().enumerate() {
            assert_eq!(m.album_position().track, Some(i as u32 + 1));
            assert_eq!(m.author, "A. A. Milne");
        }
        Ok(())
    }
}
