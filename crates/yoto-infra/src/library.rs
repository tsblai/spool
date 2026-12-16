//! Library conversion runs only with the catalogue's exclusive instance lock.
use crate::{
    assets::{self, AssetStore},
    db::{Database, Table},
    storage,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use yoto_domain::{Asset, Failure, Result};

const REQUEST: &str = ".encryption-request";
const SWITCH: &str = ".encryption-commit";
pub fn encrypted(root: &Path) -> bool {
    !root.join("assets/.plaintext").exists()
}
pub fn requested(root: &Path) -> bool {
    match fs::read(root.join(REQUEST)).as_deref() {
        Ok(b"on") => true,
        Ok(b"off") => false,
        _ => encrypted(root),
    }
}
pub fn request(root: &Path, on: bool) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(root).map_err(storage)?;
    tmp.write_all(if on { b"on" } else { b"off" })
        .map_err(storage)?;
    tmp.as_file().sync_all().map_err(storage)?;
    tmp.persist(root.join(REQUEST)).map_err(storage)?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn paths() -> Result<(PathBuf, PathBuf)> {
    let home = std::env::home_dir().ok_or_else(|| storage("Home directory unavailable"))?;
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    Ok((data.join("spool"), home.join("Audio/Spool")))
}
#[cfg(target_os = "linux")]
pub(crate) fn default_path() -> Result<PathBuf> {
    let (old, new) = paths()?;
    if old.join("catalogue.db").is_file() && !old.is_symlink() {
        if new.try_exists().map_err(storage)? {
            if new.join("catalogue.db").exists() {
                return Ok(new);
            }
            if new.read_dir().map_err(storage)?.next().is_some() {
                return Err(storage(
                    "The new library directory is not empty. Move it aside before migration.",
                ));
            }
        }
        use fs2::FileExt;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(old.join("instance.lock"))
            .map_err(storage)?;
        lock.try_lock_exclusive().map_err(|_| {
            storage("Close all Spool windows before moving the library to ~/Audio/Spool")
        })?;
        fs::create_dir_all(new.parent().unwrap()).map_err(storage)?;
        let old = old.canonicalize().map_err(storage)?;
        // Keep the existing keyring namespace across the move.
        let mut tmp = tempfile::NamedTempFile::new_in(&old).map_err(storage)?;
        tmp.write_all(crate::path_namespace(&old).as_bytes())
            .map_err(storage)?;
        tmp.persist(old.join(".original-namespace"))
            .map_err(storage)?;
        fs::rename(&old, &new).map_err(storage)?;
        std::os::unix::fs::symlink(&new, &old).map_err(storage)?;
    }
    fs::create_dir_all(&new).map_err(storage)?;
    assets::private(&new)?;
    Ok(new)
}

fn sync(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(storage)?;
    Ok(())
}

// A committed staging directory is a redo journal. Never open a mixed pair.
fn finish(root: &Path) -> Result<()> {
    let stage = root.join(SWITCH);
    if !stage.try_exists().map_err(storage)? {
        return Ok(());
    }
    for name in ["assets", "catalogue.db"] {
        let new = stage.join(name);
        let live = root.join(name);
        let old = stage.join(format!("old-{name}"));
        if new.try_exists().map_err(storage)? {
            if live.exists() {
                fs::rename(&live, &old).map_err(storage)?;
                sync(root)?;
                sync(&stage)?;
            }
            fs::rename(new, live).map_err(storage)?;
            sync(root)?;
            sync(&stage)?;
        }
    }
    fs::remove_dir_all(stage).map_err(storage)?;
    sync(root)
}

pub(crate) fn apply(root: &Path, key: [u8; 32]) -> Result<()> {
    finish(root)?;
    let on = requested(root);
    if on == encrypted(root) {
        return Ok(());
    }
    // Clear a failed request so the original library remains usable on retry.
    fs::remove_file(root.join(REQUEST)).map_err(storage)?;
    let path = root.join("catalogue.db");
    let db = Database::open(&path, &key)?;
    let source = AssetStore::new(root.into(), key)?;
    let temp = tempfile::tempdir_in(root).map_err(storage)?;
    let stage = temp.path();
    fs::create_dir(stage.join("assets")).map_err(storage)?;
    if !on {
        fs::write(stage.join("assets/.plaintext"), b"1").map_err(storage)?;
        sync(&stage.join("assets/.plaintext"))?;
    }
    let target = AssetStore::new(stage.into(), key)?;
    let dest = stage.join("catalogue.db");
    db.convert(&dest, on.then_some(&key))?;
    let copy = Database::open(&dest, &key)?;
    copy.verify()?;
    let rows = copy.list::<Asset>(Table::Asset)?;
    source.verify_inventory(&rows)?;
    for asset in rows {
        let file = source.materialize(&asset)?;
        target.put_id(file.path(), &asset.extension, asset.id)?;
        target.materialize(&asset)?;
    }
    drop(copy);
    drop(db);
    for file in ["catalogue.db-wal", "catalogue.db-shm"] {
        if root.join(file).exists() || stage.join(file).exists() {
            return Err(Failure::Storage(
                "Close other database readers before conversion".into(),
            ));
        }
    }
    sync(&dest)?;
    sync(&stage.join("assets"))?;
    sync(stage)?;
    fs::rename(stage, root.join(SWITCH)).map_err(storage)?;
    sync(root)?;
    finish(root)
}

/// Refresh existing metadata under the normal exclusive profile lock, without
/// starting the scheduler, changing job states or contacting remote services.
pub fn refresh_metadata(root: &Path, tools: &crate::media::Tools) -> Result<usize> {
    use fs2::FileExt;
    use yoto_domain::{IconReference, MediaItem};
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("instance.lock"))
        .map_err(storage)?;
    lock.try_lock_exclusive().map_err(storage)?;
    if !root.join("catalogue.db").is_file() || requested(root) != encrypted(root) {
        return Err(storage("Open Spool to finish library setup first"));
    }
    let key = if encrypted(root) {
        assets::library_key(root)?
    } else {
        [0; 32]
    };
    let db = Database::open(&root.join("catalogue.db"), &key)?;
    db.verify()?;
    let store = AssetStore::new(root.to_owned(), key)?;
    let items = db.list::<MediaItem>(Table::Media)?;
    let mut feeds = db.podcasts()?;
    let mut covers = std::collections::BTreeMap::new();
    let save_png = |file: &Path| -> Result<_> {
        let hash = crate::recovery::checksum(file)?;
        if let Some(asset) = db.existing_png(&hash)?
            && !store.missing(asset.id)?
        {
            return Ok(asset.id);
        }
        let asset = store.put(file, "png")?;
        db.put(Table::Asset, &asset.id.to_string(), &asset)?;
        Ok(asset.id)
    };
    for item in &items {
        let asset = db
            .get::<Asset>(Table::Asset, &item.original.to_string())?
            .ok_or_else(|| storage("Missing original"))?;
        let input = store.materialize(&asset)?;
        let (_, tags) = tools.probe_import(input.path())?;
        let mut icon = None;
        if let Some(index) = tags.cover
            && (item.icon.is_none() || item.podcast())
        {
            let raw = store.lease("image")?;
            tools.extract_cover(input.path(), index, raw.path())?;
            if item.icon.is_none() {
                let png = store.lease("png")?;
                crate::media::prepare_icon(raw.path(), png.path())?;
                icon = Some(IconReference::Local {
                    asset: save_png(png.path())?,
                });
            }
            // Only use a common embedded show image. Episode-specific images remain local icons.
            if item.podcast()
                && feeds
                    .get(&item.library_key())
                    .is_some_and(|f| f.cover.is_none())
            {
                let hash = crate::recovery::checksum(raw.path())?;
                use std::collections::btree_map::Entry;
                match covers.entry(item.library_key()) {
                    Entry::Vacant(e) => {
                        e.insert(Some((hash, raw)));
                    }
                    Entry::Occupied(mut e) => {
                        if e.get()
                            .as_ref()
                            .is_some_and(|(previous, _)| previous != &hash)
                        {
                            e.insert(None);
                        }
                    }
                }
            }
        }
        db.set_album(item.id, item.original, &tags.album, &tags.title, icon)?;
    }
    for (key, cover) in covers {
        if let Some((_, raw)) = cover
            && let Some(feed) = feeds.get_mut(&key)
        {
            let png = store.lease("png")?;
            crate::media::read_image(raw.path())?
                .save(png.path())
                .map_err(storage)?;
            feed.cover = Some(save_png(png.path())?);
            db.put(Table::Remote, &format!("rss:{key}"), feed)?;
        }
    }
    eprintln!(
        "Released {} confirmed uploads",
        store.release_uploaded(&db)?
    );
    store.organize(&db)?;
    db.verify()?;
    Ok(items.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_partial_commit() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let stage = root.join(SWITCH);
        fs::create_dir_all(stage.join("old-assets")).unwrap();
        fs::create_dir(root.join("assets")).unwrap();
        fs::write(root.join("catalogue.db"), b"original").unwrap();
        fs::write(stage.join("catalogue.db"), b"converted").unwrap();
        finish(root)?;
        finish(root)?;
        assert_eq!(fs::read(root.join("catalogue.db")).unwrap(), b"converted");
        assert!(!stage.exists());
        Ok(())
    }
    #[test]
    fn plain_upgrade() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("assets")).unwrap();
        fs::write(root.join("assets/.plaintext"), b"1").unwrap();
        let path = root.join("catalogue.db");
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(include_str!("../../../db/migrations/001.sql"))
            .unwrap();
        drop(c);
        Database::open(&path, &[44; 32])?.verify()?;
        let backup = fs::read_dir(root.join("backups"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(
            !fs::read(backup.join("catalogue.db"))
                .unwrap()
                .starts_with(b"SQLite format 3")
        );
        Ok(())
    }
    #[test]
    fn convert_and_restore() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let key = [17; 32];
        let input = root.join("input");
        fs::write(&input, vec![55; 150000]).unwrap();
        let store = AssetStore::new(root.into(), key)?;
        let asset = store.put(&input, "mp3")?;
        let db = Database::open(&root.join("catalogue.db"), &key)?;
        db.put(Table::Asset, &asset.id.to_string(), &asset)?;
        drop(db);
        for on in [false, true] {
            request(root, on)?;
            apply(root, key)?;
            assert_eq!(encrypted(root), on);
            assert_eq!(
                fs::read(root.join("catalogue.db"))
                    .unwrap()
                    .starts_with(b"SQLite format 3"),
                !on
            );
            let store = AssetStore::new(root.into(), key)?;
            assert_eq!(
                fs::read(store.materialize(&asset)?.path()).unwrap(),
                vec![55; 150000]
            );
            assert_eq!(
                fs::read(root.join(format!("assets/{}.yma", asset.id)))
                    .unwrap()
                    .starts_with(b"YOTOAS01"),
                on
            );
            if !on {
                let db = Database::open(&root.join("catalogue.db"), &key)?;
                let recovery = "ab".repeat(32);
                crate::recovery::backup(&db, &store, &root.join("export"), &recovery)?;
                crate::recovery::restore(
                    &root.join("export"),
                    &root.join("restore"),
                    &recovery,
                    false,
                )?;
            }
        }
        Ok(())
    }
}
