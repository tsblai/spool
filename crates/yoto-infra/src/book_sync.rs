//! One stable cloud playlist per account, library group and part. Display names
//! and the current number of parts are deliberately outside the identity.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

impl Snapshot {
    /// Confirm whole books against the selected account, independent of search filters.
    pub fn synced_book_keys(&self) -> BTreeSet<String> {
        self.synced_books().into_keys().collect()
    }
    pub fn synced_playlist_ids(&self) -> BTreeSet<PlaylistId> {
        self.synced_books().into_values().flatten().collect()
    }
    fn synced_books(&self) -> BTreeMap<String, Vec<PlaylistId>> {
        let Some(account) = &self.active_account else {
            return BTreeMap::new();
        };
        let cards: BTreeSet<_> = self.remote.iter().map(|c| &c.card).collect();
        let refreshed = matches!(
            self.remote_sync.get(&RemoteCollection::Playlists),
            Some(RemoteSyncState::Ready { .. })
        );
        let bindings: BTreeMap<_, _> = self
            .bindings
            .iter()
            .filter(|b| b.account == *account && (!refreshed || cards.contains(&b.card)))
            .map(|b| (b.playlist, b.revision))
            .collect();
        if bindings.is_empty() {
            return BTreeMap::new();
        }
        let confirmed: BTreeMap<_, _> = self
            .playlists
            .iter()
            .filter(|p| bindings.get(&p.id) == Some(&p.revision))
            .map(|p| (p.downloaded_book.unwrap_or(p.id), p))
            .collect();
        let mut books = BTreeMap::<String, BTreeSet<MediaId>>::new();
        for m in &self.media {
            books.entry(m.library_key()).or_default().insert(m.id);
        }
        books
            .into_iter()
            .filter_map(|(key, expected)| {
                let first = confirmed.get(&part_id(account, &key, 0))?;
                // A single long recording can span several playlists with the same media ID.
                let parts = first
                    .title
                    .rsplit_once(" · 1/")
                    .and_then(|(_, total)| total.parse::<usize>().ok())
                    .unwrap_or(1);
                if parts > confirmed.len() {
                    return None;
                }
                let mut ids = Vec::new();
                let mut published = BTreeSet::new();
                for i in 0..parts {
                    let playlist = confirmed.get(&part_id(account, &key, i))?;
                    ids.push(playlist.id);
                    for track in playlist.chapters.iter().flat_map(|c| &c.tracks) {
                        let TrackMedia::Local { media, .. } = track.media else {
                            return None;
                        };
                        published.insert(media);
                    }
                }
                (published == expected).then_some((key, ids))
            })
            .collect()
    }
}

fn part_id(account: &AccountId, key: &str, index: usize) -> PlaylistId {
    let mut h = Sha256::new();
    h.update(b"spool/book/v1");
    for s in [account.as_str(), key] {
        h.update((s.len() as u64).to_be_bytes());
        h.update(s.as_bytes());
    }
    h.update((index as u64).to_be_bytes());
    PlaylistId::from_book_digest(h.finalize().into())
}

fn same_content(old: &Playlist, new: &Playlist) -> bool {
    fn local(track: &Track) -> Option<(MediaId, RecipeId)> {
        if let TrackMedia::Local { media, recipe } = track.media {
            Some((media, recipe))
        } else {
            None
        }
    }
    old.title == new.title
        && old.chapters.len() == new.chapters.len()
        && old.chapters.iter().zip(&new.chapters).all(|(a, b)| {
            a.title == b.title
                && a.icon == b.icon
                && a.tracks.len() == b.tracks.len()
                && a.tracks
                    .iter()
                    .zip(&b.tracks)
                    .all(|(x, y)| x.title == y.title && x.icon == y.icon && local(x) == local(y))
        })
}

#[derive(Default)]
struct Capacity {
    tracks: usize,
    micros: u64,
    bytes: u64,
}
impl Capacity {
    fn push(&mut self, r: &MediaRecipe) -> Result<bool> {
        let time = r.trim.duration().micros();
        // Encoded size is known after preparation. Otherwise allow MP3 framing
        // overhead at Spool's fixed bitrate. Keep planning stable after encoding.
        let estimate = time * Rules::MP3_BITRATE as u64 / 8000 + 65536;
        let bytes = r.info.as_ref().map_or(estimate, |i| estimate.max(i.bytes));
        if time > Rules::TRACK_MICROS_MAX || bytes > Rules::TRACK_BYTES_MAX {
            return Err(Failure::Validation(
                messages::PLAYLIST_EXCEEDS_LIMITS.into(),
            ));
        }
        let split = self.tracks >= Rules::TRACKS_MAX
            || self.micros + time > Rules::CARD_MICROS_MAX
            || self.bytes + bytes > Rules::CARD_BYTES_MAX;
        if split {
            *self = Self::default();
        }
        self.tracks += 1;
        self.bytes += bytes;
        self.micros += time;
        Ok(split)
    }
}

impl Service {
    pub(crate) fn embedded_book_metadata(
        &self,
        original: AssetId,
        metadata: &mut Metadata,
    ) -> Result<Option<AssetId>> {
        let input = self.store.materialize(&self.asset(original)?)?;
        let (_, tags) = self.tools.probe_import(input.path())?;
        metadata.fill_missing(&tags.metadata);
        let Some(index) = tags.cover else {
            return Ok(None);
        };
        let raw = self.store.lease("image")?;
        self.tools.extract_cover(input.path(), index, raw.path())?;
        Ok(Some(self.full_cover(raw.path())?.id))
    }

    pub(super) fn link_download(
        &self,
        account: AccountId,
        card: CardId,
        tracks: Vec<(String, MediaId)>,
        document: serde_json::Value,
    ) -> Result<Reply> {
        if self.remote.lock().map_err(storage)?.active.as_ref() != Some(&account) {
            return Err(Failure::Authentication);
        }
        let mut p = crate::api::read_playlist(&document, &account)?;
        if !matches!(&p.origin,DraftOrigin::Existing{base} if base.card==card)
            || tracks.is_empty()
            || p.chapters.iter().map(|c| c.tracks.len()).sum::<usize>() != tracks.len()
        {
            return Err(Failure::Conflict);
        }
        let mut keys = BTreeSet::new();
        for (track, (remote, id)) in p
            .chapters
            .iter_mut()
            .flat_map(|c| &mut c.tracks)
            .zip(tracks)
        {
            if !matches!(&track.media,TrackMedia::RemoteAudio{media,..} if media.as_str()==remote) {
                return Err(Failure::Conflict);
            }
            let item = self.media(id)?;
            keys.insert(item.library_key());
            let recipe = *item.recipes.first().ok_or(Failure::Conflict)?;
            track.media = TrackMedia::Local { media: id, recipe };
        }
        // A compilation across multiple books cannot safely become the update target of any one.
        if keys.len() != 1 {
            return Ok(Reply::Updated);
        }
        let id = part_id(&account, &keys.pop_first().unwrap(), 0);
        let previous = self
            .db
            .list::<PublicationBinding>(Table::Binding)?
            .into_iter()
            .find(|b| b.account == account && b.card == card);
        // Preserve existing cuts, including a later part of a split book.
        if let Some(b) = &previous {
            let old = self.playlist(b.playlist)?;
            if old.revision == b.revision
                && b.document == document
                && old
                    .chapters
                    .iter()
                    .flat_map(|c| &c.tracks)
                    .all(|t| matches!(t.media, TrackMedia::Local { .. }))
                && self.snapshot()?.synced_playlist_ids().contains(&old.id)
            {
                return Ok(Reply::Updated);
            }
        }
        let playlists = self.db.list::<Playlist>(Table::Playlist)?;
        if playlists.iter().any(|q| {
            q.downloaded_book.unwrap_or(q.id) == id
                && previous.as_ref().is_none_or(|b| b.playlist != q.id)
        }) {
            return Err(Failure::Conflict);
        }
        if let Some(b) = &previous {
            let old = self.playlist(b.playlist)?;
            if old.revision != b.revision || self.db.cloud_playlist_pending(&account, b.playlist)? {
                return Err(Failure::Conflict);
            }
            if old.downloaded_book.is_some_and(|key| key != id) {
                return Err(Failure::Conflict);
            }
            p.retain_ids_from(&old);
            if old.id != id {
                p.downloaded_book = Some(id);
            }
        } else {
            p.id = id;
        }
        let binding = PublicationBinding {
            account,
            playlist: p.id,
            card,
            revision: p.revision,
            document,
        };
        if let Some(b) = previous {
            self.db.refresh_cloud_playlist(&p, &binding, b.revision)?;
        } else {
            self.db.import_remote(&p, &binding)?;
        }
        Ok(Reply::Updated)
    }
    pub(super) fn sync_book(
        &self,
        account: AccountId,
        key: String,
        title: String,
        media: Vec<(MediaId, RecipeId)>,
    ) -> Result<Reply> {
        if self.remote.lock().map_err(storage)?.active.as_ref() != Some(&account) {
            return Err(Failure::Authentication);
        }
        if media.is_empty() || key.is_empty() {
            return Err(Failure::Validation(messages::PLAYLIST_EMPTY.into()));
        }
        let first_id = part_id(&account, &key, 0);
        let downloaded = self
            .db
            .list::<Playlist>(Table::Playlist)?
            .into_iter()
            .find(|p| p.downloaded_book == Some(first_id));
        let mut whole = Playlist::new(title.chars().take(Rules::TITLE_MAX).collect())?;
        let feed = self
            .db
            .get::<PodcastFeed>(Table::Remote, &format!("rss:{key}"))?;
        let mut metadata = Metadata::empty();
        if let Some(source) = feed.as_ref().and_then(|f| f.metadata.as_ref()) {
            metadata.fill_missing(source);
        }
        let podcast = feed.is_some() || key.starts_with("podcast:");
        if podcast {
            metadata.category = Category::Podcast;
        }
        let override_author = self.db.library_names()?.remove(&book_author_key(&key));
        let mut cover = feed
            .and_then(|f| f.cover)
            .filter(|id| matches!(self.store.missing(*id), Ok(false)));
        let mut album_artist = String::new();
        let mut file_authors = std::collections::BTreeSet::new();
        let mut checked = std::collections::BTreeSet::new();
        for (id, recipe) in media {
            let mut item = self.media(id)?;
            if !item.recipes.contains(&recipe) {
                return Err(Failure::Validation(messages::RECIPE_NOT_OF_MEDIA.into()));
            }
            if !podcast {
                let (kind, _, artist, _) = item.library_group();
                if album_artist.is_empty() && !artist.is_empty() {
                    album_artist = artist.to_owned();
                }
                if !matches!(kind, "podcast" | "archive" | "vault")
                    && !item.podcast()
                    && !item.author.trim().is_empty()
                {
                    file_authors.insert(item.author.trim().to_owned());
                }
            }
            // Older imports kept the display icon but the original still contains
            // the full image. Avoid re-reading every episode of a long podcast.
            if cover.is_none()
                && (checked.is_empty() || (!item.podcast() && item.icon.is_some()))
                && checked.insert(item.original)
            {
                // A show description and author must never come from one episode.
                let mut tags = Metadata::empty();
                cover = self
                    .embedded_book_metadata(item.original, &mut tags)
                    .ok()
                    .flatten();
                if !podcast {
                    metadata.fill_missing(&tags);
                }
            }
            if matches!(&item.icon,Some(IconReference::Yoto{account:a,..}) if a!=&account) {
                item.icon = None;
            }
            item.title = item.title.chars().take(Rules::TITLE_MAX).collect();
            self.add_to_playlist(
                &mut whole,
                &item,
                recipe,
                Wording {
                    part: Some("{title} — {part}/{parts}"),
                    mark: Some("Chapter {part}"),
                },
                None,
            )?;
        }
        if metadata.author.is_empty() {
            metadata.author = album_artist;
        }
        if metadata.author.is_empty() && file_authors.len() == 1 {
            metadata.author = file_authors.pop_first().unwrap_or_default();
        }
        if let Some(author) = &override_author {
            metadata.author.clone_from(author);
        }
        metadata.cover = cover;
        // Split after chapter planning, so a single very long audiobook can span cards.
        let mut parts = Vec::new();
        let mut current = Playlist::new(whole.title.clone())?;
        let mut capacity = Capacity::default();
        for mut chapter in whole.chapters {
            let tracks = std::mem::take(&mut chapter.tracks);
            for track in tracks {
                let TrackMedia::Local { recipe, .. } = track.media else {
                    return Err(Failure::Conflict);
                };
                if capacity.push(&self.recipe(recipe)?)? {
                    if !chapter.tracks.is_empty() {
                        let mut next = chapter.clone();
                        next.id = ChapterId::new();
                        next.key = ChapterKey::fresh();
                        next.tracks.clear();
                        current.chapters.push(chapter);
                        chapter = next;
                    }
                    parts.push(current);
                    current = Playlist::new(whole.title.clone())?;
                }
                chapter.tracks.push(track);
            }
            current.chapters.push(chapter);
        }
        parts.push(current);
        let total = parts.len();
        let mut writes = Vec::new();
        let mut pending = 0;
        for (index, mut p) in parts.into_iter().enumerate() {
            let suffix = if total > 1 {
                format!(" · {}/{total}", index + 1)
            } else {
                String::new()
            };
            p.title = title
                .chars()
                .take(Rules::TITLE_MAX - suffix.chars().count())
                .collect::<String>()
                + &suffix;
            p.id = part_id(&account, &key, index);
            if index == 0
                && let Some(old) = &downloaded
            {
                p.id = old.id;
                p.downloaded_book = Some(first_id);
            }
            p.validate()?;
            if self.db.cloud_playlist_pending(&account, p.id)? {
                pending += 1;
                continue;
            }
            let intent = if let Some(binding) = self
                .db
                .get::<PublicationBinding>(Table::Binding, &format!("{account}:{}", p.id))?
            {
                let old = self.playlist(p.id)?;
                if old.revision != binding.revision {
                    return Err(Failure::Conflict);
                }
                p.metadata = old.metadata.clone();
                p.metadata.fill_missing(&metadata);
                if let Some(author) = &override_author {
                    p.metadata.author.clone_from(author);
                }
                p.metadata.cover = cover.or(old.metadata.cover);
                if same_content(&old, &p) && p.metadata == old.metadata {
                    continue;
                }
                p.playback = old.playback.clone();
                p.extra = old.extra.clone();
                p.content_extra = old.content_extra.clone();
                p.origin = DraftOrigin::Existing {
                    base: RemoteBase {
                        account: account.clone(),
                        card: binding.card,
                        document: binding.document,
                    },
                };
                p.validate_structure_against(&old)?;
                CloudPlaylistWrite::Update {
                    expected: old.revision,
                }
            } else {
                if self
                    .db
                    .get::<Playlist>(Table::Playlist, &p.id.to_string())?
                    .is_some()
                {
                    return Err(Failure::Conflict);
                }
                p.metadata = metadata.clone();
                CloudPlaylistWrite::Create
            };
            writes.push((p, intent));
        }
        let queued = writes.len();
        for (playlist, intent) in writes {
            self.enqueue_cloud(account.clone(), playlist, intent)?;
        }
        Ok(Reply::Data(
            serde_json::json!({"book_queued":queued,"book_pending":pending,"book_parts":total}),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rss_cover(service: &Service, key: &str) -> AssetId {
        let file = service.store.lease("png").unwrap();
        image::RgbaImage::from_pixel(512, 384, image::Rgba([3u8, 22, 107, 255]))
            .save(file.path())
            .unwrap();
        let id = service.full_cover(file.path()).unwrap().id;
        let mut details = Metadata::empty();
        details.author = "Show creator".into();
        details.description = "An adventure series".into();
        details.narrator = "A reader".into();
        details.add_languages("eng,en-US;fr");
        details.min_age = Some(6);
        details.max_age = Some(10);
        details.extra.insert("copyright".into(), "Studio".into());
        let feed = PodcastFeed {
            metadata: Some(details),
            cover: Some(id),
            url: "https://example.org/feed".into(),
            show: "Show".into(),
            newest: false,
            strip_ads: false,
            order: Default::default(),
        };
        service
            .db
            .put(Table::Remote, &format!("rss:{key}"), &feed)
            .unwrap();
        assert!(service.db.asset_roots().unwrap().contains(&id));
        id
    }

    fn seed(service: &Service, seconds: f64) -> (MediaId, RecipeId) {
        let base = service.db.path.parent().unwrap().join("fixture.mp3");
        std::fs::write(&base, b"mock original").unwrap();
        let original = service.store.put(&base, "mp3").unwrap();
        service
            .db
            .put(Table::Asset, &original.id.to_string(), &original)
            .unwrap();
        let duration = MediaTime::from_seconds(seconds).unwrap();
        let media = MediaId::new();
        let recipe = RecipeId::new();
        let m = MediaItem {
            id: media,
            title: "First".into(),
            author: "Show".into(),
            tags: vec![],
            book: None,
            album: None,
            original: original.id,
            info: AudioInfo {
                bytes: 100,
                duration,
                codec: "mp3".into(),
                sample_rate: 44100,
                channels: 2,
            },
            provenance: Provenance::LocalFile {
                name: "podcast-test.audio".into(),
            },
            recipes: vec![recipe],
            icon: None,
            chapters: vec![],
        };
        let r = MediaRecipe {
            published_digest: None,
            id: recipe,
            media,
            original: original.id,
            trim: TrimRange::new(MediaTime::ZERO, duration, duration).unwrap(),
            normalization: Normalization::Preserve,
            result: None,
            info: None,
            tool_version: "fixture".into(),
            part: None,
        };
        service
            .db
            .put(Table::Media, &media.to_string(), &m)
            .unwrap();
        service
            .db
            .put(Table::Recipe, &recipe.to_string(), &r)
            .unwrap();
        (media, recipe)
    }
    #[tokio::test]
    async fn book_sync_download_reuses_open_playlist_and_rejects_changed_tracks() {
        for already_open in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (service, account) = super::super::tests::fixture(
                root.path().join("profile"),
                "http://127.0.0.1".into(),
            );
            service.select_account(account.clone()).unwrap();
            let item = seed(&service, 6.);
            let key = service.media(item.0).unwrap().library_key();
            let card = CardId::new("cloud-1").unwrap();
            let doc = serde_json::json!({
                "cardId":"cloud-1","title":"Chansons","metadata":{"category":"music"},
                "content":{"playbackType":"linear","config":{"autoadvance":"next","resumeTimeout":2592000},
                "chapters":[{"key":"01","title":"Une","tracks":[{"key":"01","title":"Une","type":"audio","trackUrl":"yoto:#audio-one","format":"mp3","duration":6.0,"fileSize":1234,"channels":"stereo"}]}]}
            });
            let opened = crate::api::read_playlist(&doc, &account).unwrap();
            let expected = if already_open {
                service
                    .db
                    .import_remote(
                        &opened,
                        &PublicationBinding {
                            account: account.clone(),
                            playlist: opened.id,
                            card: card.clone(),
                            revision: opened.revision,
                            document: doc.clone(),
                        },
                    )
                    .unwrap();
                opened.id
            } else {
                part_id(&account, &key, 0)
            };
            let link = |audio: &str| {
                service.link_download(
                    account.clone(),
                    card.clone(),
                    vec![(audio.into(), item.0)],
                    doc.clone(),
                )
            };
            assert!(link("changed").is_err());
            assert!(service.snapshot().unwrap().synced_playlist_ids().is_empty());
            link("audio-one").unwrap();
            link("audio-one").unwrap();
            let state = service.snapshot().unwrap();
            assert!(state.synced_book_keys().contains(&key));
            assert_eq!(state.synced_playlist_ids(), BTreeSet::from([expected]));
            assert!(state.jobs.is_empty());
            let second = seed(&service, 7.);
            assert!(service.snapshot().unwrap().synced_playlist_ids().is_empty());
            service
                .sync_book(account, key, "Updated".into(), vec![item, second])
                .unwrap();
            let jobs = service.db.list::<Job>(Table::Job).unwrap();
            let JobRequest::Publish { snapshot, .. } = &jobs[0].request else {
                panic!()
            };
            assert_eq!(snapshot.id, expected);
            assert!(matches!(&snapshot.origin,DraftOrigin::Existing{base} if base.card==card));
        }
    }
    #[tokio::test]
    async fn book_sync_creates_once_and_targets_confirmed_card() {
        let root = tempfile::tempdir().unwrap();
        let (service, account) =
            super::super::tests::fixture(root.path().join("profile"), "http://127.0.0.1".into());
        service.select_account(account.clone()).unwrap();
        let item = seed(&service, 90.);
        let key = service.media(item.0).unwrap().library_key();
        let sync = || Command::SyncBook {
            account: account.clone(),
            key: key.clone(),
            title: "Show".into(),
            media: vec![item],
        };
        service.execute(sync()).await.unwrap();
        service.execute(sync()).await.unwrap();
        assert!(service.snapshot().unwrap().synced_book_keys().is_empty());
        let mut jobs = service.db.list::<Job>(Table::Job).unwrap();
        assert_eq!(jobs.len(), 1);
        let mut job = jobs.pop().unwrap();
        let JobRequest::Publish { snapshot, .. } = &job.request else {
            panic!()
        };
        let card = CardId::new("confirmed-card").unwrap();
        let binding = PublicationBinding {
            account: account.clone(),
            playlist: snapshot.id,
            card: card.clone(),
            revision: snapshot.revision,
            document: serde_json::json!({"title":"Show"}),
        };
        service.db.import_remote(snapshot, &binding).unwrap();
        job.state = JobState::Completed {
            output: JobOutput::Published {
                card: card.clone(),
                revision: snapshot.revision,
            },
        };
        service
            .db
            .put(Table::Job, &job.id.to_string(), &job)
            .unwrap();
        service.execute(sync()).await.unwrap();
        assert_eq!(service.db.list::<Job>(Table::Job).unwrap().len(), 1);
        let mut state = service.snapshot().unwrap();
        assert!(state.synced_book_keys().contains(&key));
        state.active_account = Some(AccountId::new("other").unwrap());
        assert!(state.synced_book_keys().is_empty());
        state.active_account = Some(account.clone());
        state.remote_sync.insert(
            RemoteCollection::Playlists,
            RemoteSyncState::Ready { synced: now() },
        );
        assert!(state.synced_book_keys().is_empty());
        let second = seed(&service, 60.);
        assert!(service.snapshot().unwrap().synced_book_keys().is_empty());
        service
            .execute(Command::SyncBook {
                account: account.clone(),
                key: key.clone(),
                title: "Renamed".into(),
                media: vec![item, second],
            })
            .await
            .unwrap();
        let jobs = service.db.list::<Job>(Table::Job).unwrap();
        assert_eq!(jobs.len(), 2);
        let JobRequest::Publish { snapshot, .. } = &jobs[1].request else {
            panic!()
        };
        assert_eq!(snapshot.chapters.len(), 2);
        assert_eq!(snapshot.id, binding.playlist);
        assert!(matches!(&snapshot.origin,DraftOrigin::Existing{base} if base.card==card));
        assert_ne!(
            part_id(&AccountId::new("other").unwrap(), &key, 0),
            snapshot.id
        );
    }
    #[tokio::test]
    async fn book_sync_splits_by_track_count_and_by_time_inside_a_book() {
        let root = tempfile::tempdir().unwrap();
        let (service, account) =
            super::super::tests::fixture(root.path().join("profile"), "http://127.0.0.1".into());
        service.select_account(account.clone()).unwrap();
        let short = seed(&service, 3.);
        let long = seed(&service, 6. * 3600.);
        let cover = rss_cover(&service, "podcast:short");
        rss_cover(&service, "podcast:long");
        for (key, media) in [
            ("podcast:short", vec![short; 101]),
            ("podcast:long", vec![long]),
        ] {
            service
                .execute(Command::SyncBook {
                    account: account.clone(),
                    key: key.into(),
                    title: key.into(),
                    media,
                })
                .await
                .unwrap();
        }
        let jobs = service.db.list::<Job>(Table::Job).unwrap();
        assert_eq!(jobs.len(), 4);
        let mut state = service.snapshot().unwrap();
        state.media.retain(|m| m.id == long.0);
        state.media[0].book = Some(BookAssignment {
            key: "podcast:long".into(),
            name: "Long".into(),
            artist: "Show".into(),
        });
        for (i, job) in jobs.iter().skip(2).enumerate() {
            let JobRequest::Publish { snapshot, .. } = &job.request else {
                panic!()
            };
            state.playlists.push((**snapshot).clone());
            state.bindings.push(PublicationBinding {
                account: account.clone(),
                playlist: snapshot.id,
                revision: snapshot.revision,
                card: CardId::new(format!("part-{i}")).unwrap(),
                document: serde_json::json!({}),
            });
            assert_eq!(state.synced_book_keys().contains("podcast:long"), i == 1);
        }
        for (job, count) in jobs.iter().zip([100, 1, 5, 2]) {
            let JobRequest::Publish { snapshot, .. } = &job.request else {
                panic!()
            };
            assert_eq!(snapshot.metadata.cover, Some(cover));
            assert_eq!(snapshot.metadata.author, "Show creator");
            assert_eq!(snapshot.metadata.category, Category::Podcast);
            assert_eq!(snapshot.metadata.description, "An adventure series");
            assert_eq!(
                snapshot
                    .chapters
                    .iter()
                    .map(|c| c.tracks.len())
                    .sum::<usize>(),
                count
            );
        }
    }
    #[tokio::test]
    async fn book_round_trip_posts_once_then_updates_the_same_yoto_id() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let server = MockServer::start().await;
        let root = tempfile::tempdir().unwrap();
        let (service, account) =
            super::super::tests::fixture(root.path().join("profile"), server.uri());
        service.select_account(account.clone()).unwrap();
        let item = seed(&service, 90.);
        let mut recipe = service.recipe(item.1).unwrap();
        let asset = service
            .store
            .put(
                &service.db.path.parent().unwrap().join("fixture.mp3"),
                "mp3",
            )
            .unwrap();
        assert_ne!(asset.id, recipe.original);
        service
            .db
            .put(Table::Asset, &asset.id.to_string(), &asset)
            .unwrap();
        recipe.result = Some(asset.id);
        let mapping = PublicationMapping {
            account: account.clone(),
            recipe: item.1,
            digest: asset.sha256.clone(),
            media: YotoMediaId::new("existing-audio").unwrap(),
            info: service.media(item.0).unwrap().info,
        };
        service
            .db
            .put(Table::Recipe, &item.1.to_string(), &recipe)
            .unwrap();
        service
            .db
            .put(
                Table::Mapping,
                &format!("{account}:{}:{}", item.1, asset.sha256),
                &mapping,
            )
            .unwrap();
        let sync = |name: &str| Command::SyncBook {
            account: account.clone(),
            key: "podcast:book".into(),
            title: name.into(),
            media: vec![item],
        };
        let mut previous = None::<serde_json::Value>;
        for (index, title) in ["First", "First", "First", "Updated"]
            .into_iter()
            .enumerate()
        {
            // Backfill details and cover, then change just the library author.
            if index == 2 {
                service
                    .execute(Command::SetBookAuthor {
                        key: "podcast:book".into(),
                        author: "Custom author".into(),
                    })
                    .await
                    .unwrap();
            }
            let cover_url = "https://example.test/pub/cover1";
            let cover = (index > 0).then(|| rss_cover(&service, "podcast:book"));
            if cover.is_some() {
                Mock::given(method("POST"))
                    .and(path("/media/coverImage/user/me/upload"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "coverImage":{"mediaId":"cover1","mediaUrl":cover_url}
                    })))
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            service.execute(sync(title)).await.unwrap();
            let job = service.db.list::<Job>(Table::Job).unwrap().pop().unwrap();
            let JobRequest::Publish { snapshot, .. } = &job.request else {
                panic!()
            };
            assert_eq!(snapshot.metadata.cover, cover);
            let mut document = crate::api::write_playlist(
                snapshot,
                &account,
                std::slice::from_ref(&mapping),
                &Default::default(),
                cover.map(|_| cover_url),
            )
            .unwrap();
            document["cardId"] = serde_json::json!("stable-id");
            if let Some(old) = previous {
                Mock::given(method("GET"))
                    .and(path("/content/stable-id"))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_json(serde_json::json!({"card":old})),
                    )
                    .up_to_n_times(1)
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            Mock::given(method("POST"))
                .and(path("/content"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"card":{"cardId":"stable-id"}})),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/content/stable-id"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"card":document})),
                )
                .expect(1)
                .mount(&server)
                .await;
            assert_eq!(service.store.release_uploaded(&service.db).unwrap(), 0);
            service.run_job(job.clone()).await;
            assert_eq!(
                service.store.release_uploaded(&service.db).unwrap(),
                usize::from(index == 0)
            );
            let saved = service.recipe(item.1).unwrap();
            assert!(saved.is_prepared() && saved.result.is_none());
            assert!(service.store.missing(asset.id).unwrap());
            assert!(!service.store.missing(saved.original).unwrap());
            let state = service.job(job.id).unwrap().state;
            assert!(matches!(state, JobState::Completed { .. }), "{state:?}");
            if index > 0 {
                let requests = server.received_requests().await.unwrap();
                let body: serde_json::Value = requests
                    .iter()
                    .find(|r| r.method.as_str() == "POST" && r.url.path() == "/content")
                    .unwrap()
                    .body_json()
                    .unwrap();
                assert_eq!(body["cardId"], "stable-id");
                let details = &body["metadata"];
                assert_eq!(
                    details["author"],
                    if index < 2 {
                        "Show creator"
                    } else {
                        "Custom author"
                    }
                );
                assert_eq!(details["category"], "podcast");
                assert_eq!(details["readBy"], "A reader");
                assert_eq!(details["languages"], serde_json::json!(["en", "fr"]));
                assert_eq!(details["minAge"], 6.0);
                assert_eq!(details["maxAge"], 10.0);
                assert_eq!(details["copyright"], "Studio");
                assert_eq!(body["metadata"]["cover"]["imageL"], cover_url);
            }
            server.verify().await;
            server.reset().await;
            assert_eq!(
                service
                    .execute(sync(title))
                    .await
                    .unwrap()
                    .into_data()
                    .unwrap()["book_queued"],
                0
            );
            previous = Some(document);
        }
    }
}
