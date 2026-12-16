use crate::{assets::AssetStore, media::Tools, storage};
use yoto_domain::*;
pub fn import(
    tools: &Tools,
    store: &AssetStore,
    selection: &ImportSelection,
) -> Result<(MediaItem, Asset, MediaRecipe, Asset)> {
    import_with_cover(tools, store, selection, |_, _| None)
}
pub(crate) fn import_with_cover(
    tools: &Tools,
    store: &AssetStore,
    selection: &ImportSelection,
    cover: impl FnOnce(&std::path::Path, u32) -> Option<IconReference>,
) -> Result<(MediaItem, Asset, MediaRecipe, Asset)> {
    let ImportSelection::LocalFile { path } = selection;
    if !path.is_file() {
        return Err(Failure::Validation(messages::AUDIO_FILE_MISSING.into()));
    }
    let (info, tags) = tools.probe_import(path)?;
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| s.len() < 12 && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("audio");
    // Keep FFmpeg on this thread so the operation's cancellation guard stays active.
    let (original, waveform) = std::thread::scope(|scope| -> Result<_> {
        let copy = std::thread::Builder::new()
            .spawn_scoped(scope, || store.put(path, extension))
            .map_err(storage)?;
        let waveform = tools.waveform(path, info.duration);
        let original = copy
            .join()
            .map_err(|_| storage("Audio copy worker stopped"))??;
        match waveform {
            Ok(waveform) => Ok((original, waveform)),
            Err(e) => {
                store.delete(original.id)?;
                Err(e)
            }
        }
    })?;
    let lease = store.lease("json")?;
    std::fs::write(
        lease.path(),
        serde_json::to_vec(&waveform).map_err(storage)?,
    )
    .map_err(storage)?;
    let waveform = store.put(lease.path(), "json")?;
    let id = MediaId::new();
    let recipe = MediaRecipe {
        published_digest: None,
        id: RecipeId::new(),
        media: id,
        original: original.id,
        trim: TrimRange::new(MediaTime::ZERO, info.duration, info.duration)?,
        normalization: Normalization::Preserve,
        result: None,
        info: None,
        tool_version: tools.validate()?,
        part: None,
    };
    let mut media = MediaItem {
        id,
        title: if tags.title.is_empty() {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into()
        } else {
            tags.title
        },
        author: tags.author,
        tags: vec![],
        original: original.id,
        info,
        book: None,
        album: Some(tags.album),
        provenance: Provenance::LocalFile {
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
        },
        recipes: vec![recipe.id],
        icon: None,
        chapters: vec![],
    };
    media.set_chapters(tags.chapters)?;
    // Podcast artwork is supplied by RSS and can be episode-specific.
    if !media.podcast() {
        media.icon = tags.cover.and_then(|index| cover(path, index));
        if let Some(album) = &mut media.album {
            album.artwork_checked = tags.cover.is_none() || media.icon.is_some();
        }
    }
    Ok((media, original, recipe, waveform))
}
