//! Keep PyGObject and playbin alive across tracks, off the UI thread.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::fd::OwnedFd,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use yoto_domain::{Failure, Result};

struct Worker {
    child: Child,
    channel: BufReader<UnixStream>,
}

impl Worker {
    fn open() -> std::io::Result<Self> {
        let (local, remote) = UnixStream::pair()?;
        local.set_read_timeout(Some(Duration::from_secs(4)))?;
        local.set_write_timeout(Some(Duration::from_secs(1)))?;
        let child = Command::new("/usr/bin/python3")
            .args([
                "-I",
                "-u",
                "-c",
                include_str!("gst_player.py"),
                if cfg!(test) {
                    "fakesink"
                } else {
                    "autoaudiosink"
                },
            ])
            .stdin(Stdio::from(OwnedFd::from(remote.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(remote)))
            .spawn()?;
        Ok(Self {
            child,
            channel: BufReader::new(local),
        })
    }
    fn request(&mut self, command: Value) -> std::io::Result<Value> {
        writeln!(self.channel.get_mut(), "{command}")?;
        let mut line = String::new();
        self.channel.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
pub(super) struct Playback {
    worker: Option<Worker>,
    paused: bool,
    loaded: bool,
}

impl Playback {
    fn send(&mut self, command: Value) -> Result<Option<f64>> {
        let result = (|| {
            if self.worker.is_none() {
                self.worker = Some(Worker::open()?);
            }
            self.worker.as_mut().unwrap().request(command)
        })();
        match result {
            Ok(Value::String(error)) => Err(Failure::Media(format!("GStreamer: {error}"))),
            Ok(value) => Ok(value.as_f64()),
            Err(error) => {
                self.worker.take();
                self.loaded = false;
                Err(Failure::Media(format!(
                    "GStreamer unavailable. Check python3-gi and GStreamer plugins. {error}"
                )))
            }
        }
    }
    pub(super) fn start(&mut self, path: &Path, start: f64, end: f64) -> Result<()> {
        self.paused = false;
        self.loaded = false;
        self.send(json!(["play", path, start, end]))?;
        self.loaded = true;
        Ok(())
    }
    pub(super) fn position(&mut self) -> Option<f64> {
        if !self.loaded {
            return None;
        }
        self.send(json!(["position"])).ok().flatten()
    }
    pub(super) fn pause(&mut self) {
        if self.loaded {
            self.paused = self.send(json!(["pause"])).is_ok();
        }
    }
    pub(super) fn paused(&self) -> bool {
        self.paused
    }
    pub(super) fn stop(&mut self) {
        if self.loaded {
            let _ = self.send(json!(["stop"]));
        }
        self.loaded = false;
        self.paused = false;
    }
}

#[test]
fn gst_preview_seek_pause_and_trim() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Test #1.m4b");
    assert!(
        Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=6",
                "-c:a",
                "aac",
                "-f",
                "mp4"
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let mut player = Playback::default();
    player.start(&path, 1., 5.).unwrap();
    std::thread::sleep(Duration::from_millis(120));
    player.pause();
    assert!(player.paused());
    let pos = player.position().unwrap();
    assert!((1.05..2.).contains(&pos), "{pos}");
    std::thread::sleep(Duration::from_millis(60));
    assert!((player.position().unwrap() - pos).abs() < 0.02);
    player.start(&path, 3., 3.3).unwrap();
    assert!((3.0..3.3).contains(&player.position().unwrap()));
    std::thread::sleep(Duration::from_millis(450));
    assert!(player.position().is_none());
    player.stop();
    assert!(player.position().is_none());
}
