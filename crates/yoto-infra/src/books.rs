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
