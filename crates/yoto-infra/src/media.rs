use crate::{media_error, storage};
use serde::Deserialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use yoto_domain::*;
fn album_position(disc: &str, track: &str) -> AlbumPosition {
    fn number(s: &str) -> Option<u32> {
        s.trim().parse().ok().filter(|&n| n > 0)
    }
    fn first(s: &str) -> &str {
        s.split('/')
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .next()
            .unwrap_or_default()
    }
    let mut disc = number(first(disc));
    let mut track = first(track);
    if let Some((d, t)) = track.split_once('-')
        && let Some(d) = number(d)
    {
        disc = disc.or(Some(d));
        track = t;
    }
    let side = track
        .chars()
        .next()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase());
    let track = number(if side.is_some() { &track[1..] } else { track });
    AlbumPosition {
        disc,
        side: side.filter(|_| track.is_some()),
        track,
    }
}

pub(crate) struct ImportTags {
    pub metadata: Metadata,
    pub cover: Option<u32>,
    pub album: AlbumMetadata,
    pub title: String,
    pub author: String,
    pub chapters: Vec<MediaChapter>,
}
/// Loudness the prepared audio aims for: −16 LUFS, true peak −1.5 dBTP, range 11 LU.
const LOUDNESS_TARGET: &str = "I=-16:TP=-1.5:LRA=11";
/// What the first loudness pass measured, as FFmpeg's loudnorm filter reports it.
#[derive(Debug, Clone, PartialEq)]
struct LoudnessMeasure {
    integrated: f64,
    true_peak: f64,
    range: f64,
    threshold: f64,
    offset: f64,
}
impl LoudnessMeasure {
    /// Read the JSON summary loudnorm prints last on FFmpeg's error output. Silence measures
    /// as « -inf », which cannot drive a linear correction, so it is refused.
    fn parse(stderr: &str) -> Option<Self> {
        #[derive(Deserialize)]
        struct Summary {
            input_i: String,
            input_tp: String,
            input_lra: String,
            input_thresh: String,
            target_offset: String,
        }
        let start = stderr.rfind('{')?;
        let end = start + stderr[start..].find('}')?;
        let summary: Summary = serde_json::from_str(&stderr[start..=end]).ok()?;
        let number = |text: &str| text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
        Some(Self {
            integrated: number(&summary.input_i)?,
            true_peak: number(&summary.input_tp)?,
            range: number(&summary.input_lra)?,
            threshold: number(&summary.input_thresh)?,
            offset: number(&summary.target_offset)?,
        })
    }
    /// Second-pass filter applying the measured correction linearly.
    fn filter(&self) -> String {
        format!(
            "loudnorm={LOUDNESS_TARGET}:measured_I={:.2}:measured_TP={:.2}:measured_LRA={:.2}:measured_thresh={:.2}:offset={:.2}:linear=true",
            self.integrated, self.true_peak, self.range, self.threshold, self.offset
        )
    }
}
#[derive(Clone)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    version: std::sync::Arc<std::sync::Mutex<Option<(PathBuf, std::time::SystemTime, String)>>>,
}
impl Tools {
    pub fn bundled() -> Result<Self> {
        let exe = std::env::current_exe().map_err(storage)?;
        let parent = exe
            .parent()
            .ok_or_else(|| Failure::Tool("No executable directory".into()))?;
        #[cfg(target_os = "macos")]
        let root = parent.parent().unwrap_or(parent).join("Resources/tools");
        #[cfg(not(target_os = "macos"))]
        let root = parent.join("tools");
        let root = match std::env::var_os("YOTO_DEV_TOOLS") {
            Some(p) if cfg!(debug_assertions) => PathBuf::from(p),
            Some(_) => root,
            None => root,
        };
        // Linux source installs use the distribution's trusted FFmpeg packages.
        #[cfg(target_os = "linux")]
        if !root.try_exists().map_err(storage)? && std::env::var_os("YOTO_DEV_TOOLS").is_none() {
            let tools = Self::at("/usr/bin".into());
            if !tools.ffmpeg.is_file() || !tools.ffprobe.is_file() {
                return Err(Failure::Tool("Install the Linux ffmpeg package".into()));
            }
            return Ok(tools);
        }
        verify_manifest(&root, expected_target())?;
        Ok(Self::at(root))
    }
    pub fn at(root: PathBuf) -> Self {
        let suffix = if cfg!(windows) { ".exe" } else { "" };
        Self {
            version: Default::default(),
            ffmpeg: root.join(format!("ffmpeg{suffix}")),
            ffprobe: root.join(format!("ffprobe{suffix}")),
        }
    }
    pub fn validate(&self) -> Result<String> {
        let modified = std::fs::metadata(&self.ffmpeg)
            .and_then(|m| m.modified())
            .ok();
        if let Some((path, time, version)) = self.version.lock().map_err(storage)?.as_ref()
            && *path == self.ffmpeg
            && Some(*time) == modified
        {
            return Ok(version.clone());
        }
        let mut cmd = command(&self.ffmpeg);
        cmd.arg("-version");
        let o = crate::process::output(cmd, 64_000, std::time::Duration::from_secs(10))
            .map_err(|_| Failure::Tool("FFmpeg is absent from the application bundle".into()))?;
        if !o.status.success() {
            return Err(Failure::Tool("FFmpeg failed to start".into()));
        }
        let version = String::from_utf8_lossy(&o.stdout)
            .lines()
            .next()
            .unwrap_or("FFmpeg")
            .to_owned();
        if let Some(time) = modified {
            *self.version.lock().map_err(storage)? =
                Some((self.ffmpeg.clone(), time, version.clone()));
        }
        Ok(version)
    }
    /// Copy just the tagged still image, never a frame from a video track.
    pub(crate) fn extract_cover(&self, input: &Path, index: u32, output: &Path) -> Result<()> {
        let mut cmd = command(&self.ffmpeg);
        cmd.args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(input)
        .args([
            "-map",
            &format!("0:{index}"),
            "-frames:v",
            "1",
            "-c:v",
            "copy",
            "-f",
            "image2pipe",
            "pipe:1",
        ]);
        let output_data =
            crate::process::output(cmd, 8_000_000, std::time::Duration::from_secs(20))?;
        if !output_data.status.success() || output_data.stdout.is_empty() {
            return Err(Failure::Media("Could not read the embedded cover".into()));
        }
        std::fs::write(output, output_data.stdout).map_err(storage)
    }
    pub fn probe(&self, path: &Path) -> Result<AudioInfo> {
        self.probe_import(path).map(|p| p.0)
    }
    pub(crate) fn probe_import(&self, path: &Path) -> Result<(AudioInfo, ImportTags)> {
        #[derive(Deserialize)]
        struct Probe {
            streams: Vec<Stream>,
            format: Format,
            #[serde(default)]
            chapters: Vec<Chapter>,
        }
        #[derive(Deserialize)]
        struct Chapter {
            start_time: Option<String>,
            #[serde(default)]
            tags: std::collections::BTreeMap<String, String>,
        }
        #[derive(Deserialize)]
        struct Stream {
            index: Option<u32>,
            #[serde(default)]
            disposition: std::collections::BTreeMap<String, u32>,
            #[serde(default)]
            tags: std::collections::BTreeMap<String, String>,
            codec_name: Option<String>,
            sample_rate: Option<String>,
            channels: Option<u16>,
            codec_type: Option<String>,
        }
        #[derive(Deserialize)]
        struct Format {
            #[serde(default)]
            tags: std::collections::BTreeMap<String, String>,
            duration: Option<String>,
            size: Option<String>,
        }
        let mut cmd = command(&self.ffprobe);
        cmd.args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-show_chapters",
            "-of",
            "json",
        ])
        .arg(path);
        let out = crate::process::output(cmd, 1_000_000, std::time::Duration::from_secs(30))?;
        if !out.status.success() {
            return Err(Failure::Media(messages::AUDIO_UNDECODABLE.into()));
        }
        if out.stdout.len() > 1_000_000 {
            return Err(Failure::Media("Probe metadata too large".into()));
        }
        let p: Probe = serde_json::from_slice(&out.stdout).map_err(media_error)?;
        let cover = p
            .streams
            .iter()
            .filter(|s| {
                s.codec_type.as_deref() == Some("video")
                    && s.disposition.get("attached_pic") == Some(&1)
            })
            .min_by_key(|s| {
                !s.tags
                    .values()
                    .any(|v| v.to_ascii_lowercase().contains("front"))
            })
            .and_then(|s| s.index);
        let stream = p
            .streams
            .into_iter()
            .find(|s| s.codec_type.as_deref() == Some("audio"))
            .ok_or_else(|| Failure::Media(messages::NO_AUDIO_STREAM.into()))?;
        let duration = MediaTime::from_seconds(
            p.format
                .duration
                .ok_or_else(|| Failure::Media(messages::NO_DURATION.into()))?
                .parse()
                .map_err(media_error)?,
        )?;
        if duration == MediaTime::ZERO {
            return Err(Failure::Media(messages::AUDIO_EMPTY.into()));
        }
        let tag = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| {
                    p.format
                        .tags
                        .iter()
                        .chain(&stream.tags)
                        .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.trim().is_empty())
                        .map(|(_, v)| v.trim().to_owned())
                })
                .unwrap_or_default()
        };
        let mut album = AlbumMetadata {
            title_checked: true,
            artwork_checked: false,
            position: Some(album_position(
                &tag(&[
                    "disc",
                    "disk",
                    "discnumber",
                    "disknumber",
                    "disc number",
                    "disk number",
                    "part_number",
                    "TPOS",
                ]),
                &tag(&[
                    "track",
                    "tracknumber",
                    "track number",
                    "track_number",
                    "TRCK",
                ]),
            )),
            name: tag(&["album"]),
            artist: tag(&["album_artist", "albumartist", "album artist"]),
        };
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let book =
            ext.eq_ignore_ascii_case("m4b") || tag(&["genre"]).eq_ignore_ascii_case("audiobook");
        // Audio stream tags (notably Vorbis/Opus) and container tags share
        // the same lookup. Keep the RSS title authoritative for podcast enclosures.
        let enclosure = ext == "audio"
            && path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|name| name.starts_with("podcast-"));
        let title = if enclosure {
            String::new()
        } else {
            tag(&[
                "title",
                "TIT2",
                "INAM",
                "tracktitle",
                "track_title",
                "track title",
                "©nam",
            ])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(Rules::TITLE_MAX)
            .collect()
        };
        let mut author = String::new();
        if book {
            author = tag(&["artist"]).chars().take(Rules::TITLE_MAX).collect();
            if author.is_empty() {
                author = album.artist.chars().take(Rules::TITLE_MAX).collect();
            }
            if album.name.is_empty() {
                album.name = if title.is_empty() {
                    path.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                } else {
                    title.clone()
                };
            }
            if album.artist.is_empty() {
                album.artist = author.clone();
            }
        }
        let mut metadata = Metadata::empty();
        metadata.author = tag(&[
            "author",
            "album_artist",
            "albumartist",
            "album artist",
            "artist",
            "composer",
        ]);
        metadata.narrator = tag(&[
            "narrator",
            "narrated_by",
            "narrated by",
            "read_by",
            "readby",
            "read by",
        ]);
        metadata.description = tag(&[
            "synopsis",
            "longdescription",
            "long_description",
            "description",
            "summary",
        ]);
        // FFprobe exposes the Vorbis DESCRIPTION field as "comment".
        if metadata.description.is_empty()
            && matches!(
                stream.codec_name.as_deref(),
                Some("flac" | "vorbis" | "opus")
            )
        {
            metadata.description = tag(&["comment"]);
        }
        metadata.add_languages(&tag(&["language", "languages", "lang"]));
        metadata.min_age = tag(&["min_age", "minage", "minimum age"]).parse().ok();
        metadata.max_age = tag(&["max_age", "maxage", "maximum age"]).parse().ok();
        for (key, value) in [
            ("copyright", tag(&["copyright", "rights"])),
            ("note", tag(&["note", "notes"])),
        ] {
            if !value.is_empty() {
                metadata.extra.insert(key.into(), value.into());
            }
        }
        let genre = tag(&["genre"]).to_lowercase();
        metadata.category = match genre.as_str() {
            "podcast" | "podcasts" => Category::Podcast,
            "sfx" | "sound effects" => Category::Sfx,
            "activities" => Category::Activities,
            "radio" => Category::Radio,
            "audiobook" | "audiobooks" | "audio book" | "stories" | "story" | "spoken word"
            | "fiction" => Category::Stories,
            _ if book || !metadata.narrator.is_empty() => Category::Stories,
            "music" | "pop" | "rock" | "classical" | "jazz" | "folk" | "country" | "blues"
            | "hip-hop" | "electronic" | "children's music" => Category::Music,
            _ => Category::None,
        };
        // Online imports use a generated .audio filename and receive their own title later.
        let mut chapters = Vec::new();
        if book || (ext == "audio" && matches!(stream.codec_name.as_deref(), Some("aac" | "alac")))
        {
            for c in p.chapters {
                let Some(start) = c
                    .start_time
                    .and_then(|v| v.parse().ok())
                    .and_then(|n| MediaTime::from_seconds(n).ok())
                else {
                    continue;
                };
                if start >= duration {
                    continue;
                }
                let title = c
                    .tags
                    .into_iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("title"))
                    .map(|(_, t)| t.trim().chars().take(Rules::TITLE_MAX).collect())
                    .unwrap_or_default();
                chapters.push(MediaChapter { start, title });
            }
            chapters.sort_by_key(|c| c.start);
            chapters.dedup_by_key(|c| c.start);
            if chapters.first().is_some_and(|c| c.start != MediaTime::ZERO) {
                chapters.insert(
                    0,
                    MediaChapter {
                        start: MediaTime::ZERO,
                        title: String::new(),
                    },
                );
            }
        }
        Ok((
            AudioInfo {
                duration,
                bytes: p
                    .format
                    .size
                    .ok_or_else(|| Failure::Media("No size".into()))?
                    .parse()
                    .map_err(media_error)?,
                codec: stream
                    .codec_name
                    .ok_or_else(|| Failure::Media("No codec".into()))?,
                sample_rate: stream
                    .sample_rate
                    .ok_or_else(|| Failure::Media("No sample rate".into()))?
                    .parse()
                    .map_err(media_error)?,
                channels: stream
                    .channels
                    .ok_or_else(|| Failure::Media("No channels".into()))?,
            },
            ImportTags {
                metadata,
                cover,
                album,
                title,
                author,
                chapters,
            },
        ))
    }
    pub fn encode(&self, input: &Path, output: &Path, recipe: &MediaRecipe) -> Result<AudioInfo> {
        let trim = recipe.trim;
        let mut filters = format!(
            "atrim=start={:.6}:end={:.6},asetpts=PTS-STARTPTS",
            trim.start().seconds(),
            trim.end().seconds()
        );
        match recipe.normalization {
            Normalization::Preserve => {}
            Normalization::Loudness => {
                // Linear correction from a measured first pass keeps the track's dynamics;
                // when the measure fails, the single-pass dynamic filter still evens it out.
                let loudnorm = match self.measure_loudness(input, &filters) {
                    Some(measure) => measure.filter(),
                    None => format!("loudnorm={LOUDNESS_TARGET}"),
                };
                filters.push(',');
                filters.push_str(&loudnorm);
            }
        };
        let mut cmd = command(&self.ffmpeg);
        cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(input)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-af",
                &filters,
                "-codec:a",
                "libmp3lame",
                "-b:a",
                &format!("{}k", Rules::MP3_BITRATE),
                "-ar",
                &Rules::SAMPLE_RATE.to_string(),
                "-ac",
                "2",
                "-map_metadata",
                "-1",
                "-map_chapters",
                "-1",
            ])
            .arg(output)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status =
            crate::process::output(cmd, 16_000, std::time::Duration::from_secs(1800))?.status;
        if !status.success() {
            return Err(Failure::Media(messages::ENCODING_FAILED.into()));
        }
        let info = self.probe(output)?;
        let error = (info.duration.seconds() - trim.duration().seconds()).abs();
        if error > 0.1 {
            return Err(Failure::Media(format!(
                "Encoded duration differs by {error:.3} seconds."
            )));
        }
        // A version longer than one part is never sent as is: its parts are, each checked
        // here against Yoto's track limits when it is prepared.
        let (bytes_max, micros_max) = if trim.duration().micros() > Rules::PART_MICROS_MAX {
            (Rules::CARD_BYTES_MAX, Rules::CARD_MICROS_MAX)
        } else {
            (Rules::TRACK_BYTES_MAX, Rules::TRACK_MICROS_MAX)
        };
        if info.bytes > bytes_max || info.duration.micros() > micros_max {
            return Err(Failure::Validation(
                messages::PREPARED_TRACK_TOO_LARGE.into(),
            ));
        }
        Ok(info)
    }
    /// First loudness pass: measure the selected range without writing any audio.
    fn measure_loudness(&self, input: &Path, range_filters: &str) -> Option<LoudnessMeasure> {
        let mut cmd = command(&self.ffmpeg);
        cmd.args(["-nostdin", "-hide_banner", "-nostats", "-v", "info", "-i"])
            .arg(input)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-af",
                &format!("{range_filters},loudnorm={LOUDNESS_TARGET}:print_format=json"),
                "-f",
                "null",
                "-",
            ]);
        let output =
            crate::process::output(cmd, 16_000, std::time::Duration::from_secs(1800)).ok()?;
        if !output.status.success() {
            return None;
        }
        LoudnessMeasure::parse(&String::from_utf8_lossy(&output.stderr))
    }
    /// Decode the selected range locally to a transient, universally playable PCM WAV.
    /// This never creates a recipe or a persistent asset, and accepts the same formats as import.
    pub fn preview(&self, input: &Path, output: &Path, trim: TrimRange) -> Result<AudioInfo> {
        let source = self.probe(input)?;
        TrimRange::new(trim.start(), trim.end(), source.duration)?;
        let size_limit = trim
            .duration()
            .micros()
            .checked_mul(u64::from(Rules::SAMPLE_RATE) * 4)
            .map(|v| v / 1_000_000 + 65_536)
            .filter(|v| *v <= 2_000_000_000)
            .ok_or_else(|| Failure::Validation(messages::PREVIEW_TOO_LONG.into()))?;
        let filter = format!(
            "atrim=start={:.6}:end={:.6},asetpts=PTS-STARTPTS",
            trim.start().seconds(),
            trim.end().seconds()
        );
        let mut cmd = command(&self.ffmpeg);
        cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(input)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-af",
                &filter,
                "-codec:a",
                "pcm_s16le",
                "-ar",
                &Rules::SAMPLE_RATE.to_string(),
                "-ac",
                "2",
                "-map_metadata",
                "-1",
                "-map_chapters",
                "-1",
                "-fs",
                &size_limit.to_string(),
                "-f",
                "wav",
            ])
            .arg(output);
        let result = crate::process::output(cmd, 16_000, std::time::Duration::from_secs(120))?;
        if !result.status.success() {
            return Err(Failure::Media(
                "Local preview decoding failed or exceeded its time limit".into(),
            ));
        }
        let info = self.probe(output)?;
        if info.bytes > size_limit || !preview_covers_range(info.duration, trim, source.duration) {
            return Err(Failure::Media(
                "Preview duration disagrees with the selected range".into(),
            ));
        }
        Ok(info)
    }
    pub fn waveform(&self, input: &Path, duration: MediaTime) -> Result<Waveform> {
        let mut cmd = command(&self.ffmpeg);
        cmd.args(["-nostdin", "-v", "error", "-i"])
            .arg(input)
            .args([
                "-map", "0:a:0", "-vn", "-ac", "1", "-ar", "8000", "-f", "f32le", "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = crate::process::spawn(cmd, std::time::Duration::from_secs(1800))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| Failure::Media(messages::NO_DECODED_AUDIO_STREAM.into()))?;
        let total = (duration.seconds() * 8000.0).ceil() as usize;
        let bucket = total.div_ceil(Rules::WAVEFORM_BUCKETS).max(1);
        let peaks = read_peaks(&mut stdout, bucket)?;
        if !child.wait().map_err(media_error)?.success() {
            return Err(Failure::Media(messages::WAVEFORM_FAILED.into()));
        }
        let mut levels = vec![peaks];
        while levels.last().map_or(0, Vec::len) > 64 {
            let next = levels
                .last()
                .expect("one level")
                .chunks(2)
                .map(|p| {
                    p.iter()
                        .fold((1.0f32, -1.0f32), |(l, h), (a, b)| (l.min(*a), h.max(*b)))
                })
                .collect();
            levels.push(next);
        }
        Ok(Waveform { levels })
    }
}

// A decoder pipe can split a four-byte sample across reads. Carry the partial
// sample forward, and preserve the same min/max buckets as the editor.
fn read_peaks(mut input: impl Read, bucket: usize) -> Result<Vec<(f32, f32)>> {
    let mut bytes = vec![0u8; 64 * 1024];
    let (mut carry, mut count) = (0, 0);
    let (mut lo, mut hi) = (1.0f32, -1.0f32);
    let mut peaks = Vec::with_capacity(Rules::WAVEFORM_BUCKETS);
    loop {
        let size = match input.read(&mut bytes[carry..]) {
            Ok(0) if carry == 0 => break,
            Ok(0) => return Err(Failure::Media(messages::WAVEFORM_FAILED.into())),
            Ok(n) => carry + n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(media_error(e)),
        };
        let (samples, tail) = bytes[..size].as_chunks::<4>();
        for &sample in samples {
            let v = f32::from_le_bytes(sample);
            if !v.is_finite() {
                return Err(Failure::Media("Invalid audio sample".into()));
            }
            lo = lo.min(v);
            hi = hi.max(v);
            count += 1;
            if count == bucket {
                peaks.push((lo, hi));
                if peaks.len() > Rules::WAVEFORM_BUCKETS + 2 {
                    return Err(Failure::Media("Audio duration disagrees with probe".into()));
                }
                (lo, hi, count) = (1., -1., 0);
            }
        }
        carry = tail.len();
        bytes.copy_within(size - carry..size, 0);
    }
    if count > 0 {
        peaks.push((lo, hi))
    }
    Ok(peaks)
}

#[test]
fn waveform_blocks_preserve_split_samples_and_partial_buckets() {
    struct Fragmented<'a>(&'a [u8]);
    impl Read for Fragmented<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(&mut out[..7])
        }
    }
    let data: Vec<_> = [-0.5f32, 0.25, 0.75, -1., 0.5]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    assert_eq!(
        read_peaks(Fragmented(&data), 2).unwrap(),
        vec![(-0.5, 0.25), (-1., 0.75), (0.5, 0.5)]
    );
    assert!(read_peaks(&data[..19], 2).is_err());
    assert!(read_peaks(&f32::NAN.to_le_bytes()[..], 2).is_err());
}

/// Rounding allowed between the decoded PCM and the selected range: under one 44.1 kHz
/// block of output, anywhere in the file.
const PREVIEW_ROUNDING_SECONDS: f64 = 0.002;
/// How much shorter than its container claims a source's decoded audio may end. WebM and
/// Matroska store a millisecond-rounded duration that counts Opus pre-skip and the padding of
/// the last packet; MP4 and MP3 count encoder priming the same way. An Opus file typically
/// decodes 10 to 20 ms short of its announced length.
const CONTAINER_TAIL_SLACK_SECONDS: f64 = 0.25;
/// Whether a decoded preview really holds the selected range. It may never be longer, nor
/// shorter inside the source. Only a range running to the source's announced end may stop
/// early, by the container's tail slack, since the audio there simply ends sooner; a decode
/// that gave up midway is still refused.
fn preview_covers_range(decoded: MediaTime, trim: TrimRange, source: MediaTime) -> bool {
    let decoded = decoded.seconds();
    let wanted = trim.duration().seconds();
    let reaches_end = source.seconds() - trim.end().seconds() <= CONTAINER_TAIL_SLACK_SECONDS;
    let shortfall_allowed = if reaches_end {
        CONTAINER_TAIL_SLACK_SECONDS
    } else {
        0.0
    };
    decoded <= wanted + PREVIEW_ROUNDING_SECONDS
        && decoded >= wanted - PREVIEW_ROUNDING_SECONDS - shortfall_allowed
}
pub fn command(path: &Path) -> Command {
    let c = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = c;
        c.creation_flags(0x08000000);
        c
    }
    #[cfg(not(windows))]
    c
}
/// Turn a display icon into a square cover without blurring its pixel art.
/// Already large source images retain every original pixel.
pub(crate) fn icon_cover(image: image::DynamicImage) -> image::DynamicImage {
    if image.width() <= 32 && image.height() <= 32 {
        image.resize_to_fill(512, 512, image::imageops::FilterType::Nearest)
    } else {
        image
    }
}

pub fn prepare_icon(input: &Path, output: &Path) -> Result<()> {
    let image = read_image(input)?;
    if image.width() > 8192 || image.height() > 8192 {
        return Err(Failure::Validation(
            messages::IMAGE_DIMENSIONS_TOO_LARGE.into(),
        ));
    }
    let image = image
        .resize_to_fill(16, 16, image::imageops::FilterType::Nearest)
        .to_rgba8();
    image.save(output).map_err(media_error)
}

pub fn read_image(path: &Path) -> Result<image::DynamicImage> {
    if std::fs::metadata(path).map_err(storage)?.len() > 8_000_000 {
        return Err(Failure::Validation(messages::IMAGE_TOO_LARGE.into()));
    }
    read_stored_cover(path)
}

/// A PNG made from an accepted compressed image can exceed the import byte
/// limit. Keep the same decoded size and allocation limits for managed files.
pub(crate) fn read_stored_cover(path: &Path) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::open(path)
        .map_err(media_error)?
        .with_guessed_format()
        .map_err(media_error)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64_000_000);
    reader.limits(limits);
    reader.decode().map_err(media_error)
}

pub fn expected_target() -> &'static str {
    env!("YOTO_BUILD_TARGET")
}
/// Verify all packaged files and contained link targets before either entrypoint can execute a helper.
pub fn verify_manifest(root: &Path, target: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    #[derive(Deserialize)]
    struct Manifest {
        target: String,
        files: std::collections::BTreeMap<String, String>,
        #[serde(default)]
        links: std::collections::BTreeMap<String, String>,
    }
    let root = root.canonicalize().map_err(storage)?;
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).map_err(storage)?)
            .map_err(storage)?;
    if manifest.target != target {
        return Err(Failure::Tool(
            "Tool manifest targets a different platform".into(),
        ));
    }
    for (name, digest) in &manifest.files {
        let relative = Path::new(name);
        if !relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            || name == "manifest.json"
        {
            return Err(Failure::Tool("Invalid manifest path".into()));
        }
        let path = root.join(relative);
        let resolved = path.canonicalize().map_err(storage)?;
        if !resolved.starts_with(&root)
            || std::fs::symlink_metadata(&path)
                .map_err(storage)?
                .file_type()
                .is_symlink()
        {
            return Err(Failure::Tool("Invalid tool file target".into()));
        }
        let mut input = std::fs::File::open(path).map_err(storage)?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 65536];
        loop {
            let n = input.read(&mut buffer).map_err(storage)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        if hex::encode(hash.finalize()) != *digest {
            return Err(Failure::Tool(format!("Tool integrity failure: {name}")));
        }
    }
    for (name, link) in &manifest.links {
        let path = root.join(name);
        let actual = std::fs::read_link(&path).map_err(storage)?;
        if actual != Path::new(link) || !path.canonicalize().map_err(storage)?.starts_with(&root) {
            return Err(Failure::Tool("Tool symlink integrity failure".into()));
        }
    }
    for required in [
        if target.contains("windows") {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        },
        if target.contains("windows") {
            "ffprobe.exe"
        } else {
            "ffprobe"
        },
    ] {
        if !manifest.files.contains_key(required) {
            return Err(Failure::Tool(format!(
                "Required helper missing from manifest: {required}"
            )));
        }
    }
    fn inventory(
        root: &Path,
        path: &Path,
        files: &std::collections::BTreeMap<String, String>,
        links: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(path).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            let path = entry.path();
            let name = path
                .strip_prefix(root)
                .map_err(storage)?
                .to_string_lossy()
                .replace('\\', "/");
            if name == "manifest.json" {
                continue;
            }
            let kind = entry.file_type().map_err(storage)?;
            if kind.is_symlink() {
                if !links.contains_key(&name) {
                    return Err(Failure::Tool(format!("Unlisted tool link: {name}")));
                }
            } else if kind.is_file() {
                if !files.contains_key(&name) {
                    return Err(Failure::Tool(format!("Unlisted tool file: {name}")));
                }
            } else if kind.is_dir() {
                inventory(root, &path, files, links)?;
            }
        }
        Ok(())
    }
    inventory(&root, &root, &manifest.files, &manifest.links)?;
    if target.contains("windows") {
        for dependency in [
            "avcodec-63.dll",
            "avformat-63.dll",
            "avutil-61.dll",
            "avfilter-12.dll",
            "avdevice-63.dll",
            "swresample-7.dll",
            "swscale-10.dll",
        ] {
            if !manifest.files.contains_key(dependency) {
                return Err(Failure::Tool(format!(
                    "Required FFmpeg dependency absent: {dependency}"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod loudness_tests {
    use super::LoudnessMeasure;
    const REPORT: &str = r#"Input #0, mp3, from 'in.mp3':
  Duration: 00:00:03.00, start: 0.000000, bitrate: 192 kb/s
[Parsed_loudnorm_2 @ 0x600000] 
{
	"input_i" : "-23.54",
	"input_tp" : "-7.12",
	"input_lra" : "5.30",
	"input_thresh" : "-33.90",
	"output_i" : "-16.02",
	"output_tp" : "-1.50",
	"output_lra" : "4.80",
	"output_thresh" : "-26.40",
	"normalization_type" : "dynamic",
	"target_offset" : "0.02"
}
"#;
    #[test]
    fn the_first_pass_summary_drives_a_linear_second_pass() {
        let measure = LoudnessMeasure::parse(REPORT).unwrap();
        assert_eq!(measure.integrated, -23.54);
        assert_eq!(measure.offset, 0.02);
        assert_eq!(
            measure.filter(),
            "loudnorm=I=-16:TP=-1.5:LRA=11:measured_I=-23.54:measured_TP=-7.12:measured_LRA=5.30:measured_thresh=-33.90:offset=0.02:linear=true"
        );
    }
    #[test]
    fn silence_or_missing_output_falls_back() {
        assert!(LoudnessMeasure::parse(&REPORT.replace("\"-23.54\"", "\"-inf\"")).is_none());
        assert!(LoudnessMeasure::parse("Conversion failed!").is_none());
        assert!(LoudnessMeasure::parse("").is_none());
    }
}
#[cfg(test)]
mod preview_range_tests {
    use super::preview_covers_range;
    use yoto_domain::{MediaTime, TrimRange};
    fn at(seconds: f64) -> MediaTime {
        MediaTime::from_seconds(seconds).unwrap()
    }
    fn range(start: f64, end: f64, source: f64) -> TrimRange {
        TrimRange::new(at(start), at(end), at(source)).unwrap()
    }
    #[test]
    fn a_whole_opus_track_may_end_where_its_audio_ends() {
        // Container announces 99.421 s; the decoded Opus audio stops at 99.404649 s.
        let whole = range(0., 99.421, 99.421);
        assert!(preview_covers_range(at(99.404649), whole, at(99.421)));
        assert!(preview_covers_range(at(99.421), whole, at(99.421)));
    }
    #[test]
    fn truncation_and_overrun_are_still_refused() {
        let whole = range(0., 99.421, 99.421);
        assert!(!preview_covers_range(at(60.), whole, at(99.421)));
        assert!(!preview_covers_range(at(99.1), whole, at(99.421)));
        assert!(!preview_covers_range(at(99.5), whole, at(99.421)));
        // Inside the source the range must be decoded exactly.
        let middle = range(10., 40., 99.421);
        assert!(preview_covers_range(at(30.001), middle, at(99.421)));
        assert!(!preview_covers_range(at(29.98), middle, at(99.421)));
    }
}

#[cfg(test)]
mod icon_cover_tests {
    use super::*;
    #[test]
    fn catalogue_cover_enlargement_retains_hard_pixel_boundaries_and_alpha() {
        let source = image::RgbaImage::from_fn(16, 16, |x, _| {
            if x < 8 {
                image::Rgba([10, 20, 30, 255])
            } else {
                image::Rgba([80, 90, 100, 0])
            }
        });
        let cover = icon_cover(image::DynamicImage::ImageRgba8(source)).to_rgba8();
        assert_eq!(cover.dimensions(), (512, 512));
        assert_eq!(cover.get_pixel(255, 511).0, [10, 20, 30, 255]);
        assert_eq!(cover.get_pixel(256, 0).0, [80, 90, 100, 0]);
        assert_eq!(
            cover
                .pixels()
                .map(|p| p.0)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            2
        );
    }
    #[test]
    fn high_resolution_cover_is_preserved_pixel_for_pixel() {
        let source =
            image::RgbaImage::from_fn(1024, 768, |x, y| image::Rgba([x as u8, y as u8, 55, 255]));
        assert_eq!(
            icon_cover(image::DynamicImage::ImageRgba8(source.clone())).to_rgba8(),
            source
        );
    }
}

#[test]
fn album_numbers_are_numeric_and_support_totals_and_sides() {
    let mut positions = [
        ("2", "1"),
        ("", "10/12"),
        ("1/2", "02"),
        ("", "1-1"),
        ("", "bad"),
    ]
    .map(|(d, t)| album_position(d, t));
    positions.sort_by_key(|p| p.order());
    assert_eq!(
        positions.map(|p| p.label().unwrap_or_default()),
        ["1-1", "1-2", "1-10", "2-1", ""]
    );
    assert!(album_position("", "A10").order() < album_position("", "B2").order());
}
