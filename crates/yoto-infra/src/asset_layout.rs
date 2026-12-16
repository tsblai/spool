//! Plain libraries keep human-readable paths while the catalogue and backups
//! continue to identify immutable assets by ID. Never expose encrypted titles.
use super::*;
use crate::db::{Database, Table};
use std::collections::{BTreeMap, BTreeSet};
const INDEX: &str = ".spool-paths.json";
pub(crate) type Paths = BTreeMap<AssetId, PathBuf>;

fn component(text: &str) -> String {
    let mut name = String::new();
    for ch in text.chars() {
        if name.len() + ch.len_utf8() > 170 {
            break;
        }
        name.push(if ch.is_control() || "/\\:*?\"<>|".contains(ch) {
            '-'
        } else {
            ch
        });
    }
    let trimmed = name.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        "Untitled".into()
    } else {
        trimmed.into()
    }
}
fn legacy(id: AssetId) -> PathBuf {
    format!("{id}.yma").into()
}

// Reject directory traversal and symlinks in both the index and generated paths.
fn check(root: &Path, rel: &Path, create: bool) -> Result<bool> {
    use std::path::Component;
    if rel.as_os_str().is_empty() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(storage("Invalid asset path"));
    }
    let mut path = root.to_owned();
    for part in rel.components() {
        let Component::Normal(s) = part else {
            return Err(storage("Invalid asset path"));
        };
        path.push(s);
        let last = path == root.join(rel);
        match path.symlink_metadata() {
            Ok(m) if (last && m.is_file()) || (!last && m.is_dir()) => {}
            Ok(_) => return Err(storage("Unexpected symlink or file in asset path")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if last || !create {
                    return Ok(false);
                }
                fs::create_dir(&path).map_err(storage)?;
                private(&path)?;
            }
            Err(e) => return Err(storage(e)),
        }
    }
    Ok(true)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Index {
    paths: Paths,
    // Before any rename both possible locations are recorded. Restarting
    // resolves a partial batch by checking which file exists.
    moving: Paths,
}
pub(crate) fn load(root: &Path) -> Result<Paths> {
    if !check(root, Path::new(INDEX), false)? {
        return Ok(Paths::new());
    }
    let Index { mut paths, moving } =
        serde_json::from_reader(File::open(root.join(INDEX)).map_err(storage)?).map_err(storage)?;
    let mut used = BTreeSet::new();
    for (id, new) in moving {
        let old = paths.get(&id).cloned().unwrap_or_else(|| legacy(id));
        if !check(root, &old, false)? && check(root, &new, false)? {
            paths.insert(id, new);
        }
    }
    for path in paths.values() {
        if path.components().count() < 2 || !used.insert(path) {
            return Err(storage("Invalid or duplicate asset location"));
        }
        check(root, path, false)?;
    }
    Ok(paths)
}
fn save(root: &Path, paths: &Paths, moving: &Paths) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(root).map_err(storage)?;
    serde_json::to_writer(
        &mut tmp,
        &Index {
            paths: paths.clone(),
            moving: moving.clone(),
        },
    )
    .map_err(storage)?;
    tmp.as_file().sync_all().map_err(storage)?;
    tmp.persist(root.join(INDEX)).map_err(storage)?;
    sync_dir(root)
}
fn prune_empty(root: &Path, mut dir: &Path) {
    while dir != root && dir.starts_with(root) && fs::remove_dir(dir).is_ok() {
        dir = dir.parent().unwrap();
    }
}
fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(storage)?;
    Ok(())
}
fn move_file(old: &Path, new: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        old,
        rustix::fs::CWD,
        new,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(storage)?;
    #[cfg(not(target_os = "linux"))]
    {
        if new.try_exists().map_err(storage)? {
            return Err(storage("Asset name in use"));
        }
        fs::rename(old, new).map_err(storage)?;
    }
    Ok(())
}
pub(crate) fn resolve(root: &Path, paths: &Paths, id: AssetId) -> Result<PathBuf> {
    let rel = paths.get(&id).cloned().unwrap_or_else(|| legacy(id));
    check(root, &rel, false)?;
    Ok(root.join(rel))
}

fn extension(asset: &Asset, codec: &str, path: &Path) -> String {
    let ext = asset.extension.to_ascii_lowercase();
    if !ext.is_empty()
        && ext.len() < 12
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext != "audio"
    {
        return ext;
    }
    let mut bytes = [0; 12];
    if File::open(path)
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok()
    {
        if &bytes[4..8] == b"ftyp" {
            return "m4a".into();
        }
        if &bytes[..4] == b"OggS" {
            return "ogg".into();
        }
        if &bytes[..4] == b"RIFF" {
            return "wav".into();
        }
    }
    match codec {
        "mp3" | "aac" | "flac" | "opus" => codec,
        _ => "audio",
    }
    .to_owned()
}

impl AssetStore {
    pub(crate) fn missing(&self, id: AssetId) -> Result<bool> {
        let paths = self.paths.lock().map_err(storage)?;
        let rel = paths.get(&id).cloned().unwrap_or_else(|| legacy(id));
        Ok(!check(&self.root.join("assets"), &rel, false)?)
    }
    /// Keep the asset ID and all dependent recipes. Never replace an existing file.
    pub(crate) fn restore_missing(&self, original: &Asset, source: &Path) -> Result<()> {
        let root = self.root.join("assets");
        let paths = self.paths.lock().map_err(storage)?;
        let id = original.id;
        let rel = paths.get(&id).cloned().unwrap_or_else(|| legacy(id));
        if check(&root, &rel, true)? {
            return Err(storage("Episode already exists"));
        }
        let staged = self.put(source, &original.extension)?;
        let path = root.join(legacy(staged.id));
        if staged.sha256 != original.sha256 {
            let _ = fs::remove_file(path);
            return Err(storage("Recording changed during recovery"));
        }
        let result = move_file(&path, &root.join(&rel));
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result
    }
    pub(crate) fn organize(&self, db: &Database) -> Result<()> {
        if self.encrypted {
            return Ok(());
        }
        let root = self.root.join("assets");
        let mut paths = self.paths.lock().map_err(storage)?;
        let names = db.library_names()?;
        let assets: BTreeMap<_, _> = db
            .list::<Asset>(Table::Asset)?
            .into_iter()
            .map(|a| (a.id, a))
            .collect();
        let mut planned = Paths::new();
        for feed in db.podcasts()?.values() {
            if let Some(id) = feed.cover {
                planned
                    .entry(id)
                    .or_insert(Path::new("Artwork/Covers").join(component(&feed.show)));
            }
        }
        let mut tracks = BTreeMap::new();
        let mut codecs = BTreeMap::new();
        for m in db.list::<MediaItem>(Table::Media)? {
            let (kind, name, artist, _) = m.library_group();
            let label = names
                .get(&m.library_key())
                .map(String::as_str)
                .unwrap_or(name);
            let mut folder = PathBuf::from(match kind {
                "album" => "Albums",
                "book" => "Books",
                "podcast" => "Podcasts",
                "vault" => "AudioVault",
                "archive" => "Internet Archive",
                _ => "Other audio",
            });
            if !artist.is_empty() {
                folder.push(component(artist));
            }
            if !label.is_empty() {
                folder.push(component(label));
            }
            let title = component(&m.title);
            let stem = folder.join(&title);
            planned.entry(m.original).or_insert(stem.clone());
            tracks.insert(m.id, stem.clone());
            codecs.insert(m.original, m.info.codec);
            if let Some(w) = db.get::<AssetId>(Table::Remote, &format!("waveform:{}", m.id))? {
                planned.insert(w, Path::new("Waveforms").join(&stem));
            }
            if let Some(IconReference::Local { asset }) = m.icon {
                planned
                    .entry(asset)
                    .or_insert(Path::new("Artwork").join(&stem));
            }
        }
        for r in db.list::<MediaRecipe>(Table::Recipe)? {
            if let Some(result) = r.result
                && let Some(stem) = tracks.get(&r.media)
            {
                let mut file = Path::new("Yoto").join(stem);
                if let Some(part) = r.part {
                    file.as_mut_os_string()
                        .push(format!(" - Part {:03}", part.index));
                }
                planned.entry(result).or_insert(file);
            }
        }
        for p in db.list::<Playlist>(Table::Playlist)? {
            if let Some(id) = p.metadata.cover {
                planned
                    .entry(id)
                    .or_insert(Path::new("Artwork/Covers").join(component(&p.title)));
            }
            for c in p.chapters {
                for icon in std::iter::once(c.icon).chain(c.tracks.into_iter().map(|t| t.icon)) {
                    if let Some(IconReference::Local { asset }) = icon {
                        planned.entry(asset).or_insert(
                            Path::new("Artwork/Playlists")
                                .join(component(&p.title))
                                .join(component(&c.title)),
                        );
                    }
                }
            }
        }
        // A first publication can own the only full cover before its receipt.
        for job in db.indexed_jobs("account IS NOT NULL AND state!='Completed'", [])? {
            if let JobRequest::Publish { snapshot, .. } = job.request
                && let Some(id) = snapshot.metadata.cover
            {
                planned.entry(id).or_insert_with(|| {
                    Path::new("Artwork/Covers").join(component(&snapshot.title))
                });
            }
        }
        let mut moving = Paths::new();
        let mut reserved = BTreeSet::new();
        for (id, stem) in planned {
            let Some(asset) = assets.get(&id) else {
                continue;
            };
            let old = paths.get(&id).cloned().unwrap_or_else(|| legacy(id));
            if !check(&root, &old, false)? {
                continue;
            }
            let codec = codecs.get(&id).map(String::as_str).unwrap_or("");
            let ext = extension(asset, codec, &root.join(&old));
            let mut n = 1;
            loop {
                let suffix = if n == 1 {
                    String::new()
                } else {
                    format!(" ({n})")
                };
                let mut new = stem.clone();
                new.as_mut_os_string().push(format!("{suffix}.{ext}"));
                if old == new {
                    break;
                }
                if !reserved.contains(&new) && !check(&root, &new, true)? {
                    reserved.insert(new.clone());
                    moving.insert(id, new);
                    break;
                }
                n += 1;
            }
        }
        if moving.is_empty() {
            return Ok(());
        }
        save(&root, &paths, &moving)?;
        let mut dirs = BTreeSet::new();
        for (id, new) in moving {
            let old = resolve(&root, &paths, id)?;
            move_file(&old, &root.join(&new))?;
            dirs.insert(old.parent().unwrap().to_owned());
            dirs.insert(root.join(new.parent().unwrap()));
            paths.insert(id, new);
        }
        for dir in &dirs {
            for ancestor in dir.ancestors().take_while(|p| p.starts_with(&root)) {
                sync_dir(ancestor)?;
            }
        }
        save(&root, &paths, &Paths::new())?;
        for dir in dirs.iter().rev() {
            prune_empty(&root, dir);
        }
        Ok(())
    }
    pub(crate) fn verify_inventory(&self, assets: &[Asset]) -> Result<()> {
        let root = self.root.join("assets");
        let paths = self.paths.lock().map_err(storage)?;
        let mut known = BTreeSet::new();
        for a in assets {
            known.insert(resolve(&root, &paths, a.id)?);
        }
        if !self.encrypted {
            known.insert(root.join(".plaintext"));
            if root.join(INDEX).is_file() {
                known.insert(root.join(INDEX));
            }
        }
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(dir).map_err(storage)? {
                let entry = entry.map_err(storage)?;
                let ty = entry.file_type().map_err(storage)?;
                if ty.is_dir() {
                    stack.push(entry.path());
                } else if !ty.is_file() || !known.contains(&entry.path()) {
                    return Err(storage(
                        "Unexpected files in the assets folder. Conversion cancelled to preserve them.",
                    ));
                }
            }
        }
        Ok(())
    }
    pub(super) fn remove_indexed(&self, id: AssetId) -> Result<()> {
        let mut paths = self.paths.lock().map_err(storage)?;
        let root = self.root.join("assets");
        let path = resolve(&root, &paths, id)?;
        if let Err(e) = fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(storage(e));
        }
        prune_empty(&root, path.parent().unwrap());
        if paths.remove(&id).is_some() {
            save(&root, &paths, &Paths::new())?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_files_round_trip_rename_backup_conversion_and_cleanup() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let folder = root.join("assets");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join(".plaintext"), b"1").unwrap();
        let key = [13; 32];
        let store = AssetStore::new(root.into(), key)?;
        let path = root.join("catalogue.db");
        // Initial empty database must be plaintext.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(include_str!("../../../db/migrations/001.sql"))
            .unwrap();
        drop(conn);
        let db = Database::open(&path, &key)?;
        let input = root.join("input");
        let mut originals = Vec::new();
        let mut card = String::new();
        for i in 0..2 {
            fs::write(&input, format!("audio fixture {i}")).unwrap();
            let asset = store.put(&input, "audio")?;
            let waveform = store.put(&input, "json")?;
            for a in [&asset, &waveform] {
                db.put(Table::Asset, &a.id.to_string(), a)?;
            }
            let media = MediaItem {
                id: MediaId::new(),
                title: "Test: Episode".into(),
                author: "My Show".into(),
                tags: vec![],
                book: None,
                album: None,
                original: asset.id,
                info: AudioInfo {
                    duration: MediaTime::from_seconds(1.)?,
                    bytes: asset.bytes,
                    codec: "mp3".into(),
                    sample_rate: 44100,
                    channels: 2,
                },
                provenance: Provenance::LocalFile {
                    name: format!("podcast-{i}.audio"),
                },
                recipes: vec![],
                icon: None,
                chapters: vec![],
            };
            db.put(Table::Media, &media.id.to_string(), &media)?;
            db.put(
                Table::Remote,
                &format!("waveform:{}", media.id),
                &waveform.id,
            )?;
            card = media.library_key();
            originals.push(asset);
        }
        store.organize(&db)?;
        assert!(folder.join("Podcasts/My Show/Test- Episode.mp3").exists());
        assert!(
            folder
                .join("Podcasts/My Show/Test- Episode (2).mp3")
                .exists()
        );
        assert!(
            folder
                .join("Waveforms/Podcasts/My Show/Test- Episode.json")
                .exists()
        );
        db.rename_card(&card, "../Other Show")?;
        store.organize(&db)?;
        assert!(!folder.join("Podcasts/My Show").exists());
        assert!(
            folder
                .join("Podcasts/-Other Show/Test- Episode.mp3")
                .exists()
        );
        drop(store);
        let store = AssetStore::new(root.into(), key)?;
        assert_eq!(store.inventory()?.len(), 4);
        for a in &originals {
            store.materialize(a)?;
        }
        let recovery = "ab".repeat(32);
        crate::recovery::backup(&db, &store, &root.join("export"), &recovery)?;
        crate::recovery::restore(
            &root.join("export"),
            &root.join("restore"),
            &recovery,
            false,
        )?;
        drop(store);
        drop(db);
        crate::library::request(root, true)?;
        crate::library::apply(root, key)?;
        assert!(!folder.join(INDEX).exists());
        for a in &originals {
            AssetStore::new(root.into(), key)?.materialize(a)?;
        }
        crate::library::request(root, false)?;
        crate::library::apply(root, key)?;
        let store = AssetStore::new(root.into(), key)?;
        store.organize(&Database::open(&path, &key)?)?;
        store.delete(originals[0].id)?;
        assert_eq!(store.inventory()?.len(), 3);
        store.materialize(&originals[1])?;
        Ok(())
    }
    #[test]
    fn interrupted_move_and_unmanaged_files_are_safe() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let a = AssetId::new();
        let b = AssetId::new();
        fs::create_dir(root.join("Podcasts")).unwrap();
        fs::write(root.join(legacy(a)), b"A").unwrap();
        fs::write(root.join(legacy(b)), b"B").unwrap();
        let plan = Paths::from([(a, "Podcasts/A.mp3".into()), (b, "Podcasts/B.mp3".into())]);
        save(root, &Paths::new(), &plan)?;
        move_file(&root.join(legacy(a)), &root.join(&plan[&a]))?;
        let loaded = load(root)?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(fs::read(resolve(root, &loaded, b)?).unwrap(), b"B");
        assert_eq!(fs::read(resolve(root, &loaded, a)?).unwrap(), b"A");
        assert!(check(root, Path::new("../escape"), true).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root, root.join("link")).unwrap();
            assert!(check(root, Path::new("link/escape.mp3"), true).is_err());
        }
        Ok(())
    }
}
