//! Persist intent before network I/O. The catalogue is the record of completed tracks.
use super::collections::Source;
use anyhow::{Context, Result};
use std::{fs::File, io::ErrorKind, path::Path};

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
pub(crate) enum Pending {
    Podcast {
        source: String,
        newest: bool,
        strip_ads: bool,
        rescan: Option<String>,
    },
    Collection(Source),
}

const FILE: &str = "pending-web-import-v1.json";

pub(crate) struct ImportLock(File);
impl Drop for ImportLock {
    fn drop(&mut self) {
        // A concurrently spawned process may still hold a copy until exec.
        let _ = self.0.unlock();
    }
}

impl Pending {
    pub fn lock(profile: &Path) -> Result<ImportLock> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(profile.join("web-import.lock"))?;
        lock.try_lock()
            .context("Another window is importing web content")?;
        Ok(ImportLock(lock))
    }
    pub fn load(profile: &Path) -> Result<Option<Self>> {
        match std::fs::read(profile.join(FILE)) {
            Ok(bytes) => {
                let pending: Self = serde_json::from_slice(&bytes)?;
                // Older versions routed LibriVox book pages to the RSS importer.
                // Keep real RSS feeds, rescans and explicitly saved book options intact.
                if let Self::Podcast {
                    source,
                    rescan: None,
                    ..
                } = &pending
                    && let Ok(url) = reqwest::Url::parse(source)
                    && url.scheme() == "https"
                    && url.port().is_none()
                    && matches!(url.domain(), Some("librivox.org" | "www.librivox.org"))
                    && url.path().trim_matches('/').contains('-')
                    && !url.path().trim_matches('/').contains(['/', '.'])
                {
                    return Ok(Some(Self::Collection(Source::LibriVox {
                        url: source.clone(),
                        strip: super::minuspod::configured(),
                    })));
                }
                Ok(Some(pending))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub fn save(&self, profile: &Path) -> Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(profile)?;
        serde_json::to_writer(&mut temp, self)?;
        temp.as_file().sync_all()?;
        temp.persist(profile.join(FILE))?;
        Ok(())
    }
    pub fn clear(profile: &Path) -> Result<()> {
        match std::fs::remove_file(profile.join(FILE)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[test]
fn restart_and_stop_are_profile_scoped() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let profile = dir.path();
    let other = tempfile::tempdir()?;
    for request in [
        Pending::Podcast {
            source: "https://example.org/show.xml".into(),
            newest: true,
            strip_ads: true,
            rescan: Some("podcast:show".into()),
        },
        Pending::Collection(Source::YouTube {
            id: "PLexample".into(),
            playlist: true,
        }),
        Pending::Collection(Source::Archive("collection/audio".into())),
        Pending::Collection(Source::RescanArchive {
            key: "archive:4:show".into(),
            raw: "https://archive.org/download/example".into(),
        }),
        Pending::Collection(Source::Vault("Series".into(), vec!["Season 1.zip".into()])),
    ] {
        let lock = Pending::lock(profile)?;
        request.save(profile)?;
        assert!(Pending::lock(profile).is_err());
        drop(lock);
        let _restart = Pending::lock(profile)?;
        assert_eq!(Pending::load(profile)?, Some(request));
        assert_eq!(Pending::load(other.path())?, None);
        Pending::clear(profile)?;
        assert_eq!(Pending::load(profile)?, None);
    }
    Ok(())
}

#[test]
fn recover_librivox_page_without_changing_feeds() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (path, book) in [
        ("winnie-the-pooh-by-a-a-milne-5/", true),
        ("rss/17503", false),
        ("podcast-feed.xml", false),
    ] {
        let source = format!("https://librivox.org/{path}");
        let request = Pending::Podcast {
            source: source.clone(),
            newest: false,
            strip_ads: false,
            rescan: None,
        };
        request.save(dir.path())?;
        let loaded = Pending::load(dir.path())?.unwrap();
        if book {
            assert!(matches!(loaded,Pending::Collection(Source::LibriVox{url,..}) if url==source));
        } else {
            assert_eq!(loaded, request);
        }
    }
    Ok(())
}
