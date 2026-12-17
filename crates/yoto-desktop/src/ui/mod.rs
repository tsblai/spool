mod account;
mod autosave;
mod chapters;
mod device;
mod editor;
mod group;
mod handoff;
mod imports;
mod library;
mod library_cards;
mod pixelart;
mod playback;
mod players;
mod radio;
mod reconciliation;
mod servers;
mod theme;
mod transfer;
mod trim;
mod update;
mod wording;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
};
use gpui_kit::*;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
pub use theme::install as install_theme;
pub use wording::{PRODUCT_NAME, failure_text, phase_text};
use wording::{confirm_destructive, duration_text};
use yoto_domain::*;
use yoto_infra::projection::{InterfaceDelta, InterfacePart};
use yoto_infra::{Command, Reply, Session as Service, Snapshot};
pub struct AppView {
    /// The window itself, focused when a click lands outside the text field being edited.
    focus_handle: FocusHandle,
    updater: Entity<update::UpdatePanel>,
    pub service: Arc<Service>,
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub snapshot: Arc<Snapshot>,
    revisions: Vec<u64>,
    search_index: Arc<Vec<SearchRow>>,
    media_ids: Arc<std::collections::BTreeSet<MediaId>>,
    book_count: usize,
    pub job_page: Option<Arc<Vec<Job>>>,
    pub job_offset: usize,
    pub receipt_card: Entity<InputState>,
    import_tab: imports::ImportTab,
    youtube_url: Entity<InputState>,
    archive_url: Entity<InputState>,
    vault_title: Entity<InputState>,
    servers: servers::Panel,
    audiobooks: BTreeMap<std::path::PathBuf, String>,
    active_audiobooks: std::collections::BTreeSet<std::path::PathBuf>,
    radio: radio::Panel,
    podcast_url: Entity<InputState>,
    podcast_strip_ads: bool,
    rescan_book: Option<String>,
    podcast_status: String,
    podcast_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub route: Route,
    pub selected_media: Option<MediaId>,
    local_player: Option<playback::NowPlaying>,
    pub selected_media_set: std::collections::BTreeSet<MediaId>,
    pub sort: CatalogueSort,
    search_generation: u64,
    pub account_sync_details_open: bool,
    /// The last export or import dialog, kept while it runs so its result is not lost.
    transfer: Option<Entity<transfer::LibraryTransfer>>,
    library_card: Option<String>,
    book_title_click: Option<Task<()>>,
    pub library_rows: Vec<usize>,
    playlist_media_choices: Arc<editor::MediaChoices>,
    playlist_icon_choices: Arc<pixelart::IconChoices>,
    /// Pixels of local media icons, read once and shared by every view of the library.
    pub icon_previews: BTreeMap<AssetId, PixelArt>,
    icon_requests: std::collections::BTreeSet<AssetId>,
    /// Playlist covers kept on this computer, decoded once for every view that shows them.
    /// `None` marks a cover that could not be read, so it is not asked again.
    pub cover_previews: BTreeMap<AssetId, Option<Arc<Image>>>,
    cover_requests: std::collections::BTreeSet<AssetId>,
    pub playlist_rows: Arc<Vec<editor::PlaylistRow>>,
    pub selected_playlist: Option<PlaylistId>,
    pub opening_playlist: Option<(AccountId, CardId)>,
    playlist_open_generation: u64,
    pub selected_device: Option<DeviceId>,
    pub device_panels: BTreeMap<(AccountId, DeviceId), Entity<device::DevicePanel>>,
    pub editors: BTreeMap<PlaylistId, Entity<editor::PlaylistEditor>>,
    pub trims: BTreeMap<MediaId, Entity<trim::TrimPanel>>,
    pub search: Entity<InputState>,
    pub new_title: Entity<InputState>,
    pub status: String,
    handoff_busy: bool,
    handoff_note: String,
    live_monitor: Option<Task<()>>,
    player_live: BTreeMap<DeviceId, yoto_infra::players::Live>,
    live_failed: bool,
    loading_players: Option<AccountId>,
    connecting: bool,
    pub compressing_book: Option<String>,
    pub creating_playlist: bool,
    pub error: Option<Failure>,
    pub _tasks: Vec<Task<()>>,
    pub _subscriptions: Vec<Subscription>,
    pub group_editors: BTreeMap<(AccountId, Option<GroupId>), Entity<group::GroupEditor>>,
    pub selected_group: Option<Option<GroupId>>,
    /// « Mode avancé » in Compte: shows the technical settings parents rarely need.
    /// Saved in [`Self::settings`]; it starts off.
    pub advanced: bool,
    /// Interface settings saved in the profile: the language and the advanced mode.
    settings: yoto_infra::settings::Settings,
    /// Quitting waits for playlist edits to reach Yoto.
    quitting: bool,
}
impl AppView {
    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.route == Route::Playlists && route != Route::Playlists {
            self.flush_playlists(cx);
        }
        let entering_players = self.route != route && route == Route::Players;
        let entering_playlists = self.route != Route::Playlists && route == Route::Playlists;
        if route == Route::Account && self.route != route && crate::podcast::minuspod::configured()
        {
            self.server_action(servers::Action::Refresh, cx);
        }
        if route == Route::Radio && self.route != route && !self.radio.loaded {
            self.refresh_radio(cx);
        }
        self.book_title_click = None;
        self.route = route;
        if self.route != Route::Players && !self.handoff_busy {
            self.live_monitor = None;
            self.player_live.clear();
        }
        self.error = None;
        self.status = tr!("Prêt.").into();
        if entering_players {
            self.refresh_players(cx);
            self.monitor_players(cx);
        }
        if entering_playlists {
            self.refresh_playlists(cx);
        }
        cx.notify();
    }
    pub fn refresh_playlists(&mut self, cx: &mut Context<Self>) {
        if let Some(account) = self.snapshot.active_account.clone()
            && !matches!(
                self.snapshot.remote_sync.get(&RemoteCollection::Playlists),
                Some(RemoteSyncState::Syncing)
            )
        {
            self.send(Command::RefreshPlaylists(account), cx);
        }
    }
    pub fn new(
        service: Arc<Service>,
        runtime: Arc<tokio::runtime::Runtime>,
        prepared: PreparedSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("Rechercher dans vos médias…")));
        let new_title =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Titre de la playlist")));
        let mut subscriptions = vec![cx.observe(&search, |view, _, cx| {
            view.filter_library(cx);
            cx.notify();
        })];
        subscriptions.push(cx.observe(&new_title, |_, _, cx| cx.notify()));
        let PreparedSnapshot {
            snapshot,
            revisions,
            playlist_media_choices,
            playlist_icon_choices,
            playlist_rows,
            media_ids,
            pending: _,
            index: search_index,
        } = prepared;
        let service_clone = service.clone();
        let rt = runtime.clone();
        let task = cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok((base, previous)) =
                    weak.update(cx, |view, _| (view.prepared(), view.revisions.clone()))
                else {
                    break;
                };
                let service = service_clone.clone();
                let original = base.snapshot.clone();
                let result = rt
                    .spawn(async move {
                        let delta = service.interface_changes(previous).await?;
                        if delta.parts.is_empty() {
                            return Ok::<_, Failure>(None);
                        }
                        tokio::task::spawn_blocking(move || Some(base.refresh(delta)))
                            .await
                            .map_err(|e| Failure::Storage(e.to_string()))
                    })
                    .await;
                if let Ok(Ok(Some(prepared))) = result
                    && weak
                        .update(cx, |view, cx| {
                            if Arc::ptr_eq(&view.snapshot, &original) {
                                drop(original);
                                view.adopt(prepared, cx);
                            }
                        })
                        .is_err()
                {
                    break;
                }
            }
        });
        let library_rows = (0..snapshot.media.len()).collect();
        let updater = cx.new(|cx| update::UpdatePanel::new(runtime.clone(), service.clone(), cx));
        let settings = yoto_infra::settings::Settings::load(service.profile());
        subscriptions.push(cx.observe(&updater, |_, _, cx| cx.notify()));
        let mut view = Self {
            focus_handle: cx.focus_handle(),
            updater,
            service,
            runtime,
            snapshot,
            revisions,
            book_count: book_count(&search_index),
            search_index,
            media_ids,
            job_page: None,
            job_offset: 0,
            audiobooks: BTreeMap::new(),
            active_audiobooks: Default::default(),
            servers: servers::Panel::new(window, cx),
            radio: radio::Panel::new(window, cx),
            podcast_strip_ads: false,
            import_tab: imports::ImportTab::Podcast,
            youtube_url: cx
                .new(|cx| InputState::new(window, cx).placeholder("YouTube video or playlist URL")),
            archive_url: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://archive.org/details/…")),
            vault_title: cx
                .new(|cx| InputState::new(window, cx).placeholder("Film or TV show title")),
            podcast_url: cx
                .new(|cx| InputState::new(window, cx).placeholder("Apple Podcasts or RSS URL")),
            rescan_book: None,
            podcast_status: String::new(),
            podcast_stop: None,
            receipt_card: cx
                .new(|cx| InputState::new(window, cx).placeholder(tr!("Identifiant de la carte"))),
            route: Route::Library,
            selected_media: None,
            local_player: None,
            selected_media_set: Default::default(),
            sort: CatalogueSort::Title,
            search_generation: 0,
            account_sync_details_open: false,
            transfer: None,
            library_card: None,
            book_title_click: None,
            library_rows,
            playlist_media_choices,
            playlist_icon_choices,
            icon_previews: BTreeMap::new(),
            icon_requests: Default::default(),
            cover_previews: BTreeMap::new(),
            cover_requests: Default::default(),
            playlist_rows,
            selected_playlist: None,
            opening_playlist: None,
            playlist_open_generation: 0,
            selected_device: None,
            device_panels: BTreeMap::new(),
            editors: BTreeMap::new(),
            trims: BTreeMap::new(),
            search,
            new_title,
            status: tr!("Votre collection personnelle, même hors ligne.").into(),
            loading_players: None,
            handoff_busy: false,
            handoff_note: String::new(),
            live_monitor: None,
            player_live: BTreeMap::new(),
            live_failed: false,
            connecting: false,
            compressing_book: None,
            creating_playlist: false,
            error: None,
            _tasks: vec![task],
            _subscriptions: subscriptions,
            group_editors: BTreeMap::new(),
            selected_group: None,
            advanced: settings.advanced_mode,
            settings,
            quitting: false,
        };
        view.refresh_playlists(cx);
        view.load_media_icons(cx);
        view.resume_import(cx);
        for receipt in crate::podcast::audiobooks::pending(view.service.profile()) {
            view.queue_audiobook(receipt, true, cx);
        }
        view
    }
    fn prepared(&self) -> PreparedSnapshot {
        PreparedSnapshot {
            snapshot: self.snapshot.clone(),
            revisions: self.revisions.clone(),
            playlist_media_choices: self.playlist_media_choices.clone(),
            playlist_icon_choices: self.playlist_icon_choices.clone(),
            playlist_rows: self.playlist_rows.clone(),
            index: self.search_index.clone(),
            media_ids: self.media_ids.clone(),
            pending: None,
        }
    }
    fn adopt(&mut self, prepared: PreparedSnapshot, cx: &mut Context<Self>) {
        let PreparedSnapshot {
            snapshot,
            revisions,
            playlist_media_choices,
            playlist_icon_choices,
            playlist_rows,
            media_ids,
            index,
            pending,
        } = prepared;
        if let Some(delta) = pending {
            drop(snapshot);
            self.revisions = revisions;
            if !delta.parts.is_empty() {
                let changed: std::collections::BTreeSet<_> = delta
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        InterfacePart::JobUpdates(jobs) => Some(jobs.iter().map(|j| j.id)),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                delta.apply(Arc::make_mut(&mut self.snapshot));
                // Only notify panels following one of these in-flight operations.
                for job in self
                    .snapshot
                    .jobs
                    .iter()
                    .filter(|job| changed.contains(&job.id))
                {
                    match &job.request {
                        JobRequest::Publish { snapshot, .. } => {
                            if let Some(editor) = self.editors.get(&snapshot.id) {
                                editor.update(cx, |e, cx| e.apply_snapshot(&self.snapshot, cx));
                            }
                        }
                        JobRequest::Encode { recipe } => {
                            for panel in self.trims.values() {
                                if panel.read(cx).encoding(*recipe) {
                                    panel.update(cx, |p, cx| p.apply_snapshot(&self.snapshot, cx));
                                }
                            }
                        }
                        JobRequest::Import { .. } => {}
                    }
                }
                cx.notify();
            }
            return;
        }
        let library_changed = !Arc::ptr_eq(&self.search_index, &index);
        let media_changed = !Arc::ptr_eq(&self.media_ids, &media_ids);
        let account_changed = self.snapshot.active_account != snapshot.active_account;
        if account_changed {
            self.handoff_note.clear();
            self.selected_device = None;
            self.selected_group = None;
            self.selected_playlist = None;
            self.opening_playlist = None;
            self.playlist_open_generation = self.playlist_open_generation.wrapping_add(1);
            self.editors.clear();
        }
        if media_changed {
            if self
                .selected_media
                .is_some_and(|id| !media_ids.contains(&id))
            {
                self.selected_media = None;
            }
            if let Some(player) = &mut self.local_player {
                player.queue.retain(|id| media_ids.contains(id));
                if !media_ids.contains(&player.id) {
                    self.local_player = None;
                    self.send(Command::StopPreview, cx);
                }
            }
            self.selected_media_set.retain(|id| media_ids.contains(id));
            self.trims.retain(|id, _| media_ids.contains(id));
            self.media_ids = media_ids;
        }
        for panel in self.trims.values() {
            panel.update(cx, |p, cx| p.apply_snapshot(&snapshot, cx));
        }
        for (id, editor) in &self.editors {
            editor.update(cx, |e, cx| {
                e.apply_snapshot(&snapshot, cx);
                e.reconcile(snapshot.playlists.iter().find(|p| p.id == *id).cloned(), cx);
            });
        }
        self.playlist_media_choices = playlist_media_choices;
        self.playlist_icon_choices = playlist_icon_choices;
        self.playlist_rows = playlist_rows;
        self.snapshot = snapshot;
        if account_changed {
            self.radio.reset();
            if self.route == Route::Radio {
                self.refresh_radio(cx);
            }
        }
        self.revisions = revisions;
        if library_changed {
            if self
                .library_card
                .as_ref()
                .is_some_and(|key| !index.iter().any(|r| r.card.key == *key))
            {
                self.library_card = None;
                if matches!(
                    self.sort,
                    CatalogueSort::DiscTrack | CatalogueSort::EpisodeOrder
                ) {
                    self.sort = CatalogueSort::Title;
                }
                self.book_title_click = None;
            }
            self.library_rows.retain(|i| *i < index.len());
            self.book_count = book_count(&index);
            self.search_index = index;
            self.load_media_icons(cx);
        }
        if let Some(id) = self.selected_playlist
            && !self.editors.contains_key(&id)
            && self
                .snapshot
                .playlists
                .iter()
                .any(|playlist| playlist.id == id)
            && let Some(window) = cx.windows().first().copied()
        {
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = cx.update_window(window, |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        if view.selected_playlist == Some(id) && !view.editors.contains_key(&id) {
                            view.select_playlist(id, window, cx);
                        }
                    });
                });
            });
        }
        if library_changed {
            self.filter_library(cx);
        }
        if account_changed {
            self.refresh_playlists(cx);
            if self.route == Route::Players {
                self.refresh_players(cx);
                self.monitor_players(cx);
            }
        }
        cx.notify();
    }
    fn filter_library(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_lowercase();
        let sort = self.sort;
        self.search_generation = self.search_generation.wrapping_add(1);
        let generation = self.search_generation;
        let index = self.search_index.clone();
        cx.spawn(async move |weak, cx| {
            let indices = cx
                .background_executor()
                .spawn(async move {
                    let mut rows = index
                        .iter()
                        .filter(|row| row.search.contains(&query))
                        .collect::<Vec<_>>();
                    rows.sort_by(|a, b| match sort {
                        CatalogueSort::EpisodeOrder => a.episode.cmp(&b.episode),
                        CatalogueSort::DiscTrack => a
                            .position
                            .order()
                            .cmp(&b.position.order())
                            .then_with(|| a.title.cmp(&b.title)),
                        CatalogueSort::Title => a.title.cmp(&b.title),
                        CatalogueSort::Author => a.author.cmp(&b.author),
                        CatalogueSort::Duration => a.duration.cmp(&b.duration),
                        CatalogueSort::RecentlyImported => b.index.cmp(&a.index),
                    });
                    rows.into_iter().map(|row| row.index).collect::<Vec<_>>()
                })
                .await;
            let _ = weak.update(cx, |view, cx| {
                if view.search_generation == generation {
                    view.library_rows = indices;
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub fn load_job_page(&mut self, offset: usize, cx: &mut Context<Self>) {
        if offset == 0 {
            self.job_page = None;
            self.job_offset = 0;
            cx.notify();
            return;
        }
        let service = self.service.clone();
        let rt = self.runtime.clone();
        cx.spawn(async move |weak, cx| {
            let result = rt
                .spawn(async move {
                    let page = service
                        .execute(Command::JobsPage { offset, limit: 200 })
                        .await?
                        .into_data()?;
                    serde_json::from_value::<Vec<Job>>(page)
                        .map_err(|e| Failure::Storage(e.to_string()))
                })
                .await;
            let _ = weak.update(cx, |view, cx| {
                match joined(result) {
                    Ok(jobs) => {
                        view.job_page = Some(Arc::new(jobs));
                        view.job_offset = offset;
                    }
                    Err(e) => view.report_error(e, cx),
                };
                cx.notify();
            });
        })
        .detach();
    }
    /// An error toast that stays until the parent dismisses it.
    pub fn alert(&self, text: String, cx: &mut Context<Self>) {
        if let Some(window) = cx.windows().first().copied() {
            cx.defer(move |cx| {
                let _ = cx.update_window(window, |_, window, cx| {
                    use gpui_kit::component::{WindowExt, notification::Notification};
                    window.push_notification(Notification::error(text).autohide(false), cx);
                });
            });
        }
    }
    /// Show a failure where a parent will see it: the status line and a toast.
    pub fn report_error(&mut self, failure: Failure, cx: &mut Context<Self>) {
        let text = failure_text(&failure);
        // A hint about what was typed fades by itself; real failures stay until dismissed.
        let persistent = !matches!(failure, Failure::Validation(_));
        self.status = text.clone();
        self.error = Some(failure);
        if let Some(window) = cx.windows().first().copied() {
            cx.defer(move |cx| {
                let _ = cx.update_window(window, |_, window, cx| {
                    use gpui_kit::component::{WindowExt, notification::Notification};
                    window.push_notification(Notification::error(text).autohide(!persistent), cx);
                });
            });
        }
        cx.notify();
    }
    pub fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        let compressing = if let Command::CompressBook { key, .. } = &command {
            if self.compressing_book.is_some() {
                return;
            }
            self.compressing_book = Some(key.clone());
            true
        } else {
            false
        };
        let assigned = match &command {
            Command::AssignBook { media, .. } => Some(media.clone()),
            _ => None,
        };
        let refreshing_devices = match &command {
            Command::RefreshDevices(id) => Some(id.clone()),
            _ => None,
        };
        let refreshing_icons = matches!(&command, Command::RefreshIcons(_));
        let creating_playlist = matches!(
            &command,
            Command::CreateYotoPlaylist { .. } | Command::DuplicateYotoPlaylist { .. }
        );
        if creating_playlist && self.creating_playlist {
            return;
        }
        let clear_new_title = if let Command::CreateYotoPlaylist { title, .. } = &command {
            Some(title.clone())
        } else {
            None
        };
        if creating_playlist {
            self.creating_playlist = true;
        }
        self.error = None;
        cx.notify();
        let service = self.service.clone();
        let rt = self.runtime.clone();
        let window = cx.windows().first().copied();
        let connecting = matches!(&command, Command::Connect);
        let reconciling = matches!(&command, Command::Reconcile(_));
        if connecting {
            self.connecting = true;
        }
        let station = if let Command::CreateStation { account, url, .. } = &command {
            Some((account.clone(), url.clone()))
        } else {
            None
        };
        let progress = command_status(&command);
        if matches!(
            &command,
            Command::NewPlaylist(_)
                | Command::Duplicate(_)
                | Command::SaveCopy(_)
                | Command::LoadRemote { .. }
                | Command::CreateYotoPlaylist { .. }
                | Command::DuplicateYotoPlaylist { .. }
        ) {
            self.playlist_open_generation = self.playlist_open_generation.wrapping_add(1);
        }
        let playlist_open_generation = self.playlist_open_generation;
        if matches!(
            &command,
            Command::NewPlaylist(_)
                | Command::Duplicate(_)
                | Command::SaveCopy(_)
                | Command::CreateYotoPlaylist { .. }
                | Command::DuplicateYotoPlaylist { .. }
        ) {
            self.opening_playlist = None;
        }
        let requested_route = self.route;
        let opening_account = if let Command::LoadRemote { account, .. } = &command {
            Some(account.clone())
        } else if let Command::CreateYotoPlaylist { account, .. }
        | Command::DuplicateYotoPlaylist { account, .. } = &command
        {
            Some(account.clone())
        } else {
            None
        };
        let opening_remote = if let Command::LoadRemote { account, card } = &command {
            Some((account.clone(), card.clone()))
        } else {
            None
        };
        if let Some(request) = &opening_remote {
            self.opening_playlist = Some(request.clone());
        }
        if let Some((pending, _)) = progress {
            self.status = pending.into();
        }
        let selection = self.selected_media;
        let base = self.snapshot.clone();
        let worker_base = self.prepared();
        let previous = self.revisions.clone();
        cx.spawn(async move |weak, cx| {
            let result = rt
                .spawn(async move {
                    if let Command::SyncBook { key, .. } = &command
                        && let Some(feed) = worker_base.snapshot.podcasts.get(key)
                        && (feed.cover.is_none() || feed.metadata.is_none())
                    {
                        // Artwork is optional. A slow or unavailable feed must not block audio sync.
                        let _ = tokio::time::timeout(Duration::from_secs(15),
                            crate::podcast::recover_details(&service, key, &feed.url, feed.cover.is_none())).await;
                    }
                    let reply = service.execute(command).await;
                    let delta = service.interface_changes(previous).await?;
                    let prepared = tokio::task::spawn_blocking(move || {
                        worker_base.refresh(delta)
                    })
                    .await
                    .map_err(|e| Failure::Storage(e.to_string()))?;
                    Ok::<_, Failure>((reply, prepared))
                })
                .await;
            let opened = match &result {
                Ok(Ok((Ok(Reply::OpenedPlaylist(id)), _))) => Some(*id),
                Ok(Ok((Ok(Reply::PlaylistOperation { playlist, .. }), _))) if creating_playlist => {
                    Some(*playlist)
                }
                _ => None,
            };
            let _ = weak.update(cx, |view, cx| {
                if let Some((account, url)) = &station
                    && view.snapshot.active_account.as_ref() == Some(account)
                {
                    view.radio.saving.remove(url);
                }
                if refreshing_devices.is_some() && view.loading_players == refreshing_devices {
                    view.loading_players = None;
                }
                if compressing {view.compressing_book=None;}
                if creating_playlist {
                    view.creating_playlist = false;
                }
                if opening_remote.is_some() && view.opening_playlist == opening_remote {
                    view.opening_playlist = None;
                }
                if connecting {
                    view.connecting = false;
                }
                match result {
                    Ok(Ok((reply, prepared))) => {
                        if Arc::ptr_eq(&view.snapshot, &base)
                            || (view.revisions.len() == prepared.revisions.len()
                                && view
                                    .revisions
                                    .iter()
                                    .zip(&prepared.revisions)
                                    .all(|(current, next)| next >= current))
                        {
                            drop(base); view.adopt(prepared, cx);
                        }
                        if (refreshing_icons || refreshing_devices.is_some())
                            && matches!(reply, Err(Failure::Cancelled))
                        {
                            // Another refresh owns the catalogue now. Preserve its status
                            // and do not present an expected cancellation as a failed edit.
                            cx.notify();
                            return;
                        }
                        if let Some((_, done)) = progress {
                            view.status = done.into();
                        }
                        let reply = match reply {
                            Ok(reply) => reply,
                            Err(Failure::Cancelled) if connecting => {
                                // The parent gave up on the browser sign-in: nothing failed.
                                view.status = wording::connect::cancelled().into();
                                cx.notify();
                                return;
                            }
                            Err(Failure::Authentication) if connecting => {
                                // The browser round trip timed out or was abandoned.
                                view.report_error(
                                    Failure::Validation(
                                        tr!("La connexion n’a pas abouti. Cliquez de nouveau sur « Connecter mon compte Yoto », terminez la connexion dans votre navigateur, puis revenez ici.").into(),
                                    ),
                                    cx,
                                );
                                return;
                            }
                            Err(Failure::Ambiguous) if reconciling => {
                                // Already on the activity list: say what Yoto shows instead
                                // of pointing back to where the parent already is.
                                view.report_error(
                                    Failure::Validation(
                                        tr!("Votre compte ne montre pas exactement cet envoi. Si la playlist vous convient dans l’application Yoto, choisissez « Garder la version du compte » dans « Vérifier la publication ».").into(),
                                    ),
                                    cx,
                                );
                                return;
                            }
                            Err(error) => {
                                view.report_error(error, cx);
                                return;
                            }
                        };
                        if let Some(ids)=&assigned {
                            for id in ids { view.selected_media_set.remove(id); }
                        }
                        match reply {
                            Reply::AppUpdate(_)
                            | Reply::Updated
                            | Reply::Saved(_)
                            | Reply::Prepared(_)
                            | Reply::Asset(_)
                            | Reply::PixelArt(_)
                            | Reply::Picture(_)
                            | Reply::Image(_)
                            | Reply::Images(_) => {}
                            Reply::OpenedPlaylist(id) => {
                                if view.playlist_open_generation == playlist_open_generation
                                    && view.route == requested_route
                                    && opening_account.as_ref().is_none_or(|account| {
                                        view.snapshot.active_account.as_ref() == Some(account)
                                    })
                                {
                                    view.route = Route::Playlists;
                                    view.selected_playlist = Some(id);
                                }
                                view.status = tr!("Playlist ouverte.").into();
                            }
                            Reply::PlaylistOperation { playlist, .. } => {
                                if clear_new_title.as_ref().is_some_and(|title| {
                                    view.new_title.read(cx).value().trim() == title.trim()
                                }) && opening_account.as_ref()
                                    == view.snapshot.active_account.as_ref()
                                    && let Some(window_handle) = window
                                {
                                    let input = view.new_title.clone();
                                    cx.defer(move |cx| {
                                        let _ = cx.update_window(window_handle, |_, window, cx| {
                                            input.update(cx, |input, cx| {
                                                input.set_value("", window, cx)
                                            });
                                        });
                                    });
                                }
                                if creating_playlist
                                    && view.playlist_open_generation == playlist_open_generation
                                    && view.route == requested_route
                                    && opening_account.as_ref().is_none_or(|account| {
                                        view.snapshot.active_account.as_ref() == Some(account)
                                    })
                                {
                                    view.route = Route::Playlists;
                                    view.selected_playlist = Some(playlist);
                                }
                                view.status = tr!("Enregistrement dans votre compte…").into();
                            }
                            Reply::Waveform(w) => {
                                if view.selected_media == selection
                                    && let Some(id) = selection
                                    && let Some(panel) = view.trims.get(&id)
                                {
                                    panel.update(cx, |p, cx| {
                                        p.waveform = Some(w);
                                        cx.notify();
                                    });
                                }
                            }
                            Reply::Player(result) => {
                                view.status = match result {
                                    yoto_infra::players::CommandResult::Sent => {
                                        tr!("Commande envoyée ; effet non confirmé.").into()
                                    }
                                    yoto_infra::players::CommandResult::Accepted => {
                                        tr!("Commande acceptée par le lecteur.").into()
                                    }
                                    yoto_infra::players::CommandResult::Observed { .. } => {
                                        tr!("État du lecteur reçu.").into()
                                    }
                                };
                            }
                            Reply::Data(value) => {
                                if let Some(n) = value.get("book_queued").and_then(serde_json::Value::as_u64) {
                                    let pending = value["book_pending"].as_u64().unwrap_or_default();
                                    let total = &value["book_parts"];
                                    view.status = if pending > 0 {
                                        format!("{n} queued · {pending} pending. See Imports and sync again when finished.")
                                    } else if n == 0 {
                                        "Already synced to Yoto".into()
                                    } else {
                                        format!("Queued {n} of {total} for Yoto · See Imports for progress")
                                    };
                                } else if let (Some(deleted), Some(kept)) = (
                                    value.get("deleted").and_then(serde_json::Value::as_u64),
                                    value.get("kept").and_then(serde_json::Value::as_u64),
                                ) {
                                    view.status = wording::batch_deletion_text(deleted, kept);
                                    if kept > 0 {
                                        view.warn(view.status.clone(), cx);
                                    }
                                } else {
                                    view.status = tr!("Opération terminée.").into();
                                }
                            }
                        }
                    }
                    Ok(Err(e)) => view.report_error(e, cx),
                    Err(e) => view.report_error(Failure::Storage(e.to_string()), cx),
                }
                cx.notify();
            });
            if let (Some(id), Some(window)) = (opened, window) {
                let _ = cx.update_window(window, |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        if view.route == Route::Playlists && view.selected_playlist == Some(id) {
                            view.select_playlist(id, window, cx);
                        }
                    });
                });
            }
        })
        .detach();
    }
    pub fn open_profile(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |weak, cx| {
            let result = runtime.spawn_blocking(move || launch_profile(&path)).await;
            let _ = weak.update(cx, |v, cx| {
                match joined(result) {
                    Ok(()) => {
                        v.status = tr!("La médiathèque choisie s’ouvre dans une autre fenêtre ; celle-ci reste disponible.").into()
                    }
                    Err(e) => v.report_error(e, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub fn choose_profile(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new()
                .set_title(wording::other_library::picker())
                .pick_folder()
                .await
            {
                let _ = weak.update(cx, |v, cx| v.open_profile(folder.path().to_owned(), cx));
            }
        })
        .detach();
    }
    /// Files dropped anywhere on the window: keep the audio, explain the rest, and show
    /// the import queue so the parent sees something happen.
    pub fn import_dropped(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        let paths = paths.to_vec();
        let assets = self.service.profile().join("assets");
        self.status = "Looking for audio files…".into();
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let (audio, ignored, unreadable) = cx
                .background_executor()
                .spawn(async move { expand_drop(&paths, &assets) })
                .await;
            let _ = weak.update(cx, |v, cx| {
                v.status.clear();
                v.queue_drop(audio, ignored, unreadable, cx);
            });
        })
        .detach();
    }
    fn queue_drop(
        &mut self,
        audio: Vec<std::path::PathBuf>,
        ignored: usize,
        unreadable: usize,
        cx: &mut Context<Self>,
    ) {
        if unreadable > 0 {
            self.warn(
                format!("Could not read {unreadable} dropped files or folders."),
                cx,
            );
        }
        if audio.is_empty() {
            self.report_error(
                Failure::Validation("Drop audio files, card.json, TXT or EPUB books.".into()),
                cx,
            );
            return;
        }
        self.navigate(Route::Imports, cx);
        let mut files = vec![];
        for path in audio {
            if crate::podcast::audiobooks::is_book(&path) || crate::podcast::card::is_card(&path) {
                self.queue_audiobook(path, false, cx);
            } else {
                files.push(ImportSelection::LocalFile { path });
            }
        }
        if !files.is_empty() {
            self.send(Command::Import(files), cx);
        }
        if ignored > 0 {
            self.warn(format!("Skipped {ignored} unsupported files."), cx);
        }
    }
    fn queue_audiobook(&mut self, path: std::path::PathBuf, resume: bool, cx: &mut Context<Self>) {
        let label = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if !self.active_audiobooks.insert(path.clone()) {
            return;
        }
        self.audiobooks.insert(
            path.clone(),
            if resume {
                "Resuming audiobook…".into()
            } else {
                format!("{label} · preparing")
            },
        );
        let (tx, mut rx) = tokio::sync::watch::channel(String::new());
        let task = if crate::podcast::card::is_card(&path) {
            self.runtime.spawn(crate::podcast::card::run(
                self.service.clone(),
                path.clone(),
                tx,
            ))
        } else {
            self.runtime.spawn(crate::podcast::audiobooks::run(
                self.service.clone(),
                path.clone(),
                resume,
                tx,
            ))
        };
        cx.spawn(async move |weak, cx| {
            while rx.changed().await.is_ok() {
                let status = rx.borrow_and_update().clone();
                let _ = weak.update(cx, |view, cx| {
                    view.audiobooks.insert(path.clone(), status);
                    cx.notify();
                });
            }
            let msg = match task.await {
                Ok(Ok(msg)) => msg,
                Ok(Err(e)) => format!("{label} · {e}"),
                Err(_) => format!("{label} · conversion interrupted"),
            };
            let _ = weak.update(cx, |view, cx| {
                view.active_audiobooks.remove(&path);
                view.audiobooks.insert(path, msg);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    /// A warning toast that stays until the parent dismisses it.
    pub fn warn(&self, text: String, cx: &mut Context<Self>) {
        if let Some(window) = cx.windows().first().copied() {
            cx.defer(move |cx| {
                let _ = cx.update_window(window, |_, window, cx| {
                    use gpui_kit::component::{WindowExt, notification::Notification};
                    window.push_notification(Notification::warning(text).autohide(false), cx);
                });
            });
        }
    }
    pub fn add_files(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            let mut types = AUDIO_EXTENSIONS.to_vec();
            types.extend(["txt", "epub", "json"]);
            let files = rfd::AsyncFileDialog::new()
                .set_title("Add audio or books")
                .add_filter("Audio, card.json, TXT and EPUB", &types)
                .pick_files()
                .await;
            if let Some(files) = files {
                let paths = files
                    .into_iter()
                    .map(|f| f.path().to_owned())
                    .collect::<Vec<_>>();
                let (files, ignored) = partition_imports(&paths);
                let _ = weak.update(cx, |view, cx| {
                    view.queue_drop(files, ignored.len(), 0, cx);
                });
            }
        })
        .detach();
    }
    /// A click outside the text field being edited ends the editing, as on a web page:
    /// the window takes the focus, so the field's blur runs (and with it the playlist
    /// autosave). This runs after the clicked element: a click in another field has
    /// already focused it, and a click in the edited field itself keeps it.
    fn blur_input_outside(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::component::{WindowExt, input::AnyInputState};
        let Some(input) = window.focused_input(cx) else {
            return;
        };
        let bounds = match &input {
            AnyInputState::Input(state) => Some(state.read(cx).input_bounds()),
            AnyInputState::Textarea(state) => Some(state.read(cx).input_bounds()),
            AnyInputState::Editor(state) => Some(state.read(cx).input_bounds()),
            AnyInputState::Otp(_) => None,
        };
        if bounds.is_some_and(|bounds| !bounds.contains(&event.position)) {
            window.focus(&self.focus_handle, cx);
        }
    }
    pub fn select_media(&mut self, id: MediaId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_media(id, false, window, cx);
    }
    /// Open a media in the side panel; with `play`, start listening to it at once (a new
    /// playback replaces the previous one, so nothing is stopped first).
    pub fn open_media(
        &mut self,
        id: MediaId,
        play: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_media = Some(id);
        self.ensure_panel(id, window, cx);
        if play && let Some(panel) = self.trims.get(&id).cloned() {
            panel.update(cx, |p, cx| p.toggle_play(cx));
        }
        self.send(Command::Waveform(id), cx);
    }
    fn ensure_panel(&mut self, id: MediaId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.trims.contains_key(&id)
            && let Some(media) = self.snapshot.media.iter().find(|m| m.id == id)
        {
            let parent = cx.entity().downgrade();
            let panel = cx.new(|cx| {
                trim::TrimPanel::new(
                    media.clone(),
                    parent.clone(),
                    self.service.clone(),
                    self.runtime.clone(),
                    window,
                    cx,
                )
            });
            panel.update(cx, |p, cx| p.apply_snapshot(&self.snapshot, cx));
            self.trims.insert(id, panel);
        }
    }
    pub fn select_playlist(&mut self, id: PlaylistId, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_playlist != Some(id) {
            self.flush_playlists(cx);
        }
        self.playlist_open_generation = self.playlist_open_generation.wrapping_add(1);
        self.opening_playlist = None;
        self.selected_playlist = Some(id);
        if !self.editors.contains_key(&id)
            && let Some(p) = self.snapshot.playlists.iter().find(|p| p.id == id)
        {
            let parent = cx.entity().downgrade();
            let editor = cx.new(|cx| {
                editor::PlaylistEditor::new(
                    p.clone(),
                    parent,
                    self.service.clone(),
                    self.runtime.clone(),
                    window,
                    cx,
                )
            });
            let advanced = self.advanced;
            let snapshot = &self.snapshot;
            editor.update(cx, |e, cx| {
                e.advanced = advanced;
                e.restore_failure(snapshot);
                e.verify_uncertain(cx);
            });
            self.editors.insert(id, editor);
            if let Some(account) = self.icons_missing(p) {
                self.send(Command::RefreshIcons(account), cx);
            }
        }
        cx.notify();
    }
    /// The account whose Yoto icon list must be read again to draw this playlist: one of
    /// its icons is not in the list the app holds, and no reading of it is under way.
    fn icons_missing(&self, playlist: &Playlist) -> Option<AccountId> {
        let active = self.snapshot.active_account.as_ref()?;
        let missing = playlist
            .chapters
            .iter()
            .flat_map(|c| std::iter::once(&c.icon).chain(c.tracks.iter().map(|t| &t.icon)))
            .any(|icon| match icon {
                Some(IconReference::Yoto { account, media }) => {
                    account == active && self.playlist_icon_choices.url(media).is_none()
                }
                Some(IconReference::Local { .. }) | None => false,
            });
        let reading = matches!(
            self.snapshot.remote_sync.get(&RemoteCollection::Icons),
            Some(RemoteSyncState::Syncing)
        );
        (missing && !reading).then(|| active.clone())
    }
    /// Write the playlists' pending changes now: the parent is leaving them. A write that
    /// fails is reported in a toast naming the playlist.
    pub fn flush_playlists(&mut self, cx: &mut Context<Self>) {
        for editor in self.editors.values() {
            editor.update(cx, |e, cx| e.flush_before_leaving(cx));
        }
    }
    /// The parent asked to quit. Pending playlist edits are written first; the app then
    /// quits, or asks what to do when some could not be written. Returns whether it may
    /// quit at once.
    pub fn request_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.quitting {
            return false;
        }
        self.flush_playlists(cx);
        let (waiting, unsaved) = self.unwritten_playlists(cx);
        if waiting.is_empty() && unsaved.is_empty() {
            return true;
        }
        self.quitting = true;
        if let Some(window) = cx.windows().first().copied() {
            cx.defer(move |cx| {
                let _ = cx.update_window(window, |_, window, cx| {
                    use gpui_kit::component::{WindowExt, notification::Notification};
                    window.push_notification(
                        Notification::info(wording::autosave::quit_saving()),
                        cx,
                    );
                });
            });
        }
        cx.spawn(async move |weak, cx| {
            let started = std::time::Instant::now();
            loop {
                cx.background_executor().timer(autosave::QUIT_POLL).await;
                let Ok((waiting, mut unsaved)) = weak.update(cx, |v, cx| v.unwritten_playlists(cx))
                else {
                    return;
                };
                if !waiting.is_empty() && started.elapsed() < autosave::QUIT_WAIT {
                    continue;
                }
                if waiting.is_empty() && unsaved.is_empty() {
                    cx.update(|cx| cx.quit());
                    return;
                }
                unsaved.extend(
                    waiting
                        .into_iter()
                        .map(|title| (title, wording::autosave::quit_timed_out().to_owned())),
                );
                let _ = weak.update(cx, |v, cx| {
                    v.quitting = false;
                    v.confirm_quit(unsaved, cx);
                });
                return;
            }
        })
        .detach();
        false
    }
    /// Playlists still writing (by title), and those whose edits could not be written.
    fn unwritten_playlists(&self, cx: &App) -> (Vec<String>, Vec<(String, String)>) {
        let (mut waiting, mut unsaved) = (vec![], vec![]);
        for editor in self.editors.values() {
            let editor = editor.read(cx);
            match editor.quit_state() {
                editor::QuitState::Settled => {}
                editor::QuitState::Waiting => waiting.push(editor.title().to_owned()),
                editor::QuitState::Unsaved(reason) => {
                    unsaved.push((editor.title().to_owned(), reason))
                }
            }
        }
        (waiting, unsaved)
    }
    /// Some edits could not be written: let the parent stay, or quit and lose them.
    fn confirm_quit(&self, unsaved: Vec<(String, String)>, cx: &mut Context<Self>) {
        let Some(window) = cx.windows().first().copied() else {
            cx.quit();
            return;
        };
        cx.defer(move |cx| {
            let _ = cx.update_window(window, |_, window, cx| {
                confirm_destructive(
                    window,
                    cx,
                    wording::autosave::quit_title(),
                    wording::autosave::quit_description(&unsaved),
                    wording::autosave::quit_anyway(),
                    |_, cx| cx.quit(),
                );
            });
        });
    }
    /// Turn « Mode avancé » on or off everywhere it applies.
    pub fn set_advanced(&mut self, advanced: bool, cx: &mut Context<Self>) {
        self.advanced = advanced;
        self.settings.advanced_mode = advanced;
        self.save_settings();
        for editor in self.editors.values() {
            editor.update(cx, |e, cx| {
                e.advanced = advanced;
                cx.notify();
            });
        }
        cx.notify();
    }
    /// Switch the interface language now and remember it. Every view renders again in the
    /// new language; texts kept in inputs (their placeholders) are set again too.
    pub fn set_language(
        &mut self,
        language: crate::i18n::Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::i18n::set_language(language);
        // The status line keeps its text until the next action; start it afresh.
        self.status = tr!("Prêt.").into();
        self.settings.language = Some(language.code().into());
        self.save_settings();
        self.relabel(window, cx);
        cx.refresh_windows();
    }
    /// Placeholders of the inputs, in the interface language.
    fn relabel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholders = [
            (&self.search, tr!("Rechercher dans vos médias…")),
            (&self.new_title, tr!("Titre de la playlist")),
            (&self.receipt_card, tr!("Identifiant de la carte")),
        ];
        for (input, placeholder) in placeholders {
            input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        }
        for editor in self.group_editors.values() {
            editor.update(cx, |e, cx| e.relabel(window, cx));
        }
        for panel in self.trims.values() {
            panel.update(cx, |p, cx| p.relabel(window, cx));
        }
        for panel in self.device_panels.values() {
            panel.update(cx, |p, cx| p.relabel(window, cx));
        }
        for editor in self.editors.values() {
            editor.update(cx, |e, cx| e.relabel(window, cx));
        }
    }
    /// Keep the interface settings for the next launch. Failing to write them only costs
    /// the choice at the next launch, so it is reported without interrupting.
    fn save_settings(&mut self) {
        if let Err(e) = self.settings.save(self.service.profile()) {
            self.status = failure_text(&e);
        }
    }
}
/// Start another copy of the app on an existing library folder.
fn launch_profile(path: &std::path::Path) -> yoto_domain::Result<()> {
    let profile = yoto_infra::canonical_profile(path)?;
    if !profile.join("catalogue.db").is_file() {
        return Err(Failure::Validation(
            tr!("Choisissez un profil existant contenant catalogue.db").into(),
        ));
    }
    let executable = std::env::current_exe().map_err(|e| Failure::Storage(e.to_string()))?;
    let mut command = std::process::Command::new(executable);
    command.env("YOTO_PROFILE", profile);
    if cfg!(debug_assertions) && std::env::args().any(|a| a == "--isolated") {
        command.arg("--isolated");
    }
    command
        .spawn()
        .map_err(|e| Failure::Storage(e.to_string()))?;
    Ok(())
}
/// A service call run on the Tokio runtime, with a failed runtime task reported like any
/// other local failure.
fn joined<T>(
    result: std::result::Result<yoto_domain::Result<T>, tokio::task::JoinError>,
) -> yoto_domain::Result<T> {
    result.unwrap_or_else(|error| Err(Failure::Storage(error.to_string())))
}
/// Walk folders off the UI thread. Never descend into links or reimport
/// Spool's own managed audio, waveforms and prepared Yoto tracks.
fn expand_drop(
    paths: &[std::path::PathBuf],
    assets: &std::path::Path,
) -> (Vec<std::path::PathBuf>, usize, usize) {
    use std::fs;
    let mut stack: Vec<_> = paths.iter().rev().cloned().collect();
    let mut seen = std::collections::HashSet::new();
    let mut files = vec![];
    let mut unreadable = 0;
    while let Some(path) = stack.pop() {
        if path.starts_with(assets) || !seen.insert(path.clone()) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            unreadable += 1;
            continue;
        };
        if meta.is_file() {
            files.push(path);
        } else if meta.is_dir() {
            let Ok(dir) = fs::read_dir(&path) else {
                unreadable += 1;
                continue;
            };
            let mut children = vec![];
            for entry in dir {
                match entry {
                    Ok(e) => children.push(e.path()),
                    Err(_) => unreadable += 1,
                }
            }
            children.sort_by_cached_key(|path| {
                (
                    crate::podcast::collections::sort_key(
                        &path.file_name().unwrap_or_default().to_string_lossy(),
                    ),
                    path.file_name().unwrap_or_default().to_owned(),
                )
            });
            stack.extend(children.into_iter().rev());
        }
    }
    let (audio, ignored) = partition_imports(&files);
    (audio, ignored.len(), unreadable)
}
/// Dropped files split into audio and books to import and the rest, by extension, ignoring case.
fn partition_imports(
    paths: &[std::path::PathBuf],
) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    let cards: std::collections::HashSet<_> = paths
        .iter()
        .filter(|p| crate::podcast::card::is_card(p))
        .filter_map(|p| p.parent())
        .collect();
    paths
        .iter()
        .filter(|p| {
            crate::podcast::card::is_card(p) || !p.parent().is_some_and(|d| cards.contains(d))
        })
        .cloned()
        .partition(|path| {
            crate::podcast::card::is_card(path)
                || crate::podcast::audiobooks::is_book(path)
                || path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        })
}
/// Audio formats accepted by the file picker and by drag-and-drop.
pub(crate) const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "m4a", "m4b", "aac", "flac", "wav", "ogg", "opus", "aiff", "aif", "wma",
];
struct SearchRow {
    card: library_cards::Card,
    episode: usize,
    position: AlbumPosition,
    index: usize,
    title: String,
    author: String,
    search: String,
    duration: MediaTime,
}
pub struct PreparedSnapshot {
    snapshot: Arc<Snapshot>,
    revisions: Vec<u64>,
    playlist_media_choices: Arc<editor::MediaChoices>,
    playlist_icon_choices: Arc<pixelart::IconChoices>,
    playlist_rows: Arc<Vec<editor::PlaylistRow>>,
    media_ids: Arc<std::collections::BTreeSet<MediaId>>,
    pending: Option<InterfaceDelta>,
    index: Arc<Vec<SearchRow>>,
}
impl PreparedSnapshot {
    fn search(snapshot: &Snapshot) -> Arc<Vec<SearchRow>> {
        let synced_books = snapshot.synced_book_keys();
        Arc::new(
            snapshot
                .media
                .iter()
                .enumerate()
                .map(|(index, m)| {
                    let card = library_cards::Card::new(m, &snapshot.library_names, &synced_books);
                    SearchRow {
                        episode: snapshot
                            .podcasts
                            .get(&card.key)
                            .map(|f| f.rank(m))
                            .or_else(|| snapshot.archives.get(&card.key).map(|a| a.rank(m)))
                            .unwrap_or(usize::MAX),
                        position: m.album_position(),
                        index,
                        title: m.title.to_lowercase(),
                        author: m.author.to_lowercase(),
                        search: card.search(m),
                        card,
                        duration: m.info.duration,
                    }
                })
                .collect(),
        )
    }
    pub fn new(snapshot: Snapshot, revisions: Vec<u64>) -> Self {
        let index = Self::search(&snapshot);
        let playlist_media_choices = editor::prepare_media_choices(&snapshot);
        let playlist_icon_choices = pixelart::prepare_icon_choices(&snapshot);
        let playlist_rows = Arc::new(editor::playlist_rows(&snapshot));
        let media_ids = snapshot.media.iter().map(|media| media.id).collect();
        Self {
            snapshot: Arc::new(snapshot),
            revisions,
            playlist_media_choices,
            playlist_icon_choices,
            playlist_rows,
            media_ids: Arc::new(media_ids),
            index,
            pending: None,
        }
    }
    fn refresh(mut self, delta: InterfaceDelta) -> Self {
        use InterfacePart::*;
        // The playlist badge stays the same through queuing, running and retry.
        let active = |state: &JobState| {
            matches!(
                state,
                JobState::Queued | JobState::Running { .. } | JobState::Retry { .. }
            )
        };
        // Defer these patches until the view releases the worker's last snapshot reference.
        if delta.parts.iter().all(|part| match part {
            Scheduler(_) | SyncUpdates(_) => true,
            JobUpdates(jobs) => jobs.iter().all(|job| {
                active(&job.state)
                    && self
                        .snapshot
                        .jobs
                        .iter()
                        .any(|old| old.id == job.id && active(&old.state))
            }),
            _ => false,
        }) {
            self.revisions = delta.revisions.clone();
            self.pending = Some(delta);
            return self;
        }
        let (mut media, mut recipes, mut search, mut icons, mut rows) =
            (false, false, false, false, false);
        for part in &delta.parts {
            match part {
                Media(_) => media = true,
                Recipes(_) => recipes = true,
                LibraryNames(_) | Archives(_) | Podcasts(_) => search = true,
                Playlists(_) => {
                    search = true;
                    icons = true;
                    rows = true;
                }
                Bindings(_) => {
                    search = true;
                    rows = true;
                }
                Remote {
                    active,
                    cards,
                    icons: next,
                    sync,
                    ..
                } => {
                    let old = &self.snapshot;
                    let account = old.active_account != *active;
                    let cards_changed = account
                        || cards.len() != old.remote.len()
                        || cards.iter().zip(&old.remote).any(|(a, b)| {
                            a.card != b.card || a.title != b.title || a.document != b.document
                        });
                    rows |= cards_changed;
                    let ready = |s: &BTreeMap<RemoteCollection, RemoteSyncState>| {
                        matches!(
                            s.get(&RemoteCollection::Playlists),
                            Some(RemoteSyncState::Ready { .. })
                        )
                    };
                    search |= cards_changed || ready(sync) != ready(&old.remote_sync);
                    icons |= account
                        || next.len() != old.icons.len()
                        || next.iter().zip(&old.icons).any(|(a, b)| {
                            a.media != b.media
                                || a.title != b.title
                                || a.url != b.url
                                || a.collection != b.collection
                        });
                }
                Jobs(_) => rows = true,
                JobUpdates(jobs) => {
                    rows |= jobs.iter().any(|j| {
                        self.snapshot.jobs.iter().any(|old| {
                            old.id == j.id && matches!(old.request, JobRequest::Publish { .. })
                        })
                    })
                }
                Accounts(_) | Mappings(_) | Sync(_) | SyncUpdates(_) | Scheduler(_) => {}
            }
        }
        let s = Arc::make_mut(&mut self.snapshot);
        self.revisions = delta.apply(s);
        if media {
            self.media_ids = Arc::new(s.media.iter().map(|m| m.id).collect());
        }
        if media || search {
            self.index = Self::search(s);
        }
        if media || recipes {
            self.playlist_media_choices = editor::prepare_media_choices(s);
        }
        if media || icons {
            self.playlist_icon_choices = pixelart::prepare_icon_choices(s);
        }
        if rows || media || search {
            self.playlist_rows = Arc::new(editor::playlist_rows(s));
        }
        self
    }
}
impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.route {
            Route::Library => library::render(self, window, cx),
            Route::Playlists => editor::render(self, window, cx),
            Route::Radio => radio::render(self, cx),
            Route::Imports => imports::render(self, window, cx),
            Route::Players => players::render(self, window, cx),
            Route::Account => account::render(self, cx),
        };
        let nav = sidebar(self, cx);
        let activity = self.transfer_status();
        let warning = self.snapshot.scheduler_warning.as_ref();
        let frame = div()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::blur_input_outside))
            .on_drop(cx.listener(|view, files: &ExternalPaths, _, cx| {
                view.import_dropped(files.paths(), cx);
            }))
            .flex()
            .flex_col()
            .bg(theme::c(theme::CREAM))
            .text_color(theme::c(theme::INK));
        // GNOME Wayland delegates decorations to clients. Other compositors
        // may already provide a native title bar and window buttons.
        #[cfg(target_os = "linux")]
        let frame = if matches!(window.window_decorations(), Decorations::Client { .. })
            && !window.is_fullscreen()
        {
            let view = cx.entity().downgrade();
            frame.child(
                gpui_kit::component::TitleBar::new()
                    .bg(theme::c(theme::CREAM))
                    .border_color(theme::c(theme::DIVIDER))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(PRODUCT_NAME),
                    )
                    .on_close_window(move |_, window, cx| {
                        if view
                            .update(cx, |view, cx| view.request_quit(cx))
                            .unwrap_or(false)
                        {
                            window.remove_window();
                        }
                    }),
            )
        } else {
            frame
        };
        frame
            .child(
                div().flex().flex_1().min_h_0().child(nav).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(div().flex_1().min_h_0().w_full().child(body))
                        .children(self.player_bar(cx).map(|player| {
                            div()
                                .flex()
                                .flex_shrink_0()
                                .justify_end()
                                .px(px(WIDGET_INSET))
                                .pt(px(6.))
                                .pb(px(WIDGET_BOTTOM))
                                .child(player)
                        })),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .pl(px(20.))
                    .pr(px(12.))
                    .py(px(3.))
                    .border_t_2()
                    .border_color(theme::c(theme::DIVIDER))
                    .children(
                        (activity.is_none() || self.error.is_some() || warning.is_some()).then(
                            || {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::c(
                                        if self.error.is_some() || warning.is_some() {
                                            theme::ROSE.ink
                                        } else {
                                            theme::MUTED
                                        },
                                    ))
                                    .truncate()
                                    .child(warning.unwrap_or(&self.status).clone())
                            },
                        ),
                    )
                    .children(activity.map(|(label, more)| {
                        div()
                            .id("transfer-status")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::c(theme::SKY.ink))
                            .child(theme::dot(theme::SKY.accent))
                            .child(div().min_w_0().truncate().child(label))
                            .children(
                                (more > 0)
                                    .then(|| div().flex_shrink_0().child(format!("+{more} more"))),
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.navigate(Route::Imports, cx);
                                v.load_job_page(0, cx);
                            }))
                    }))
                    .child(updates_control(self, cx)),
            )
    }
}

/// Each section's pastel family and icon in the sidebar.
fn route_style(route: Route) -> (&'static theme::Family, gpui_kit::assets::IconName) {
    use gpui_kit::assets::IconName;
    match route {
        Route::Library => (&theme::PEACH, IconName::Music),
        Route::Playlists => (&theme::LILAC, IconName::ListMusic),
        Route::Radio => (&theme::MINT, IconName::Radio),
        Route::Imports => (&theme::BUTTER, IconName::Download),
        Route::Players => (&theme::SKY, IconName::Speaker),
        Route::Account => (&theme::MINT, IconName::Settings2),
    }
}
/// Jobs a parent is still waiting on, shown as the Imports counter.
fn active_jobs(snapshot: &Snapshot) -> usize {
    snapshot
        .jobs
        .iter()
        .filter(|job| match job.state {
            JobState::Queued
            | JobState::Running { .. }
            | JobState::Retry { .. }
            | JobState::WaitingForAuthentication
            | JobState::Conflict { .. }
            | JobState::Reconciling => true,
            JobState::Completed { .. } | JobState::Failed { .. } | JobState::Cancelled => false,
        })
        .count()
}
fn book_count(index: &[SearchRow]) -> usize {
    index
        .iter()
        .map(|row| row.card.key.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len()
}

// Keep the account and player aligned above the status bar.
const WIDGET_HEIGHT: f32 = 58.;
const WIDGET_RADIUS: f32 = 16.;
const WIDGET_BOTTOM: f32 = 18.;
const WIDGET_INSET: f32 = 16.;

fn sidebar(view: &AppView, cx: &mut Context<AppView>) -> Div {
    use gpui_kit::component::{
        Icon,
        button::{ButtonCustomVariant, ButtonRounded},
    };
    let items = Route::ALL.iter().copied().map(|route| {
        let (family, icon) = route_style(route);
        let active = view.route == route;
        let count = match route {
            Route::Library => view.book_count,
            Route::Playlists => view.playlist_rows.len(),
            Route::Imports => active_jobs(&view.snapshot),
            Route::Radio | Route::Players | Route::Account => 0,
        };
        let surface = if active {
            theme::c(theme::SURFACE)
        } else {
            theme::c(theme::SAND)
        };
        let variant = ButtonCustomVariant::new(cx)
            .color(surface)
            .foreground(theme::c(theme::INK))
            .hover(if active {
                surface
            } else {
                theme::c(theme::CREAM)
            })
            .active(theme::c(theme::SURFACE));
        let item = Button::new(wording::labels::route(route))
            .custom(variant)
            .accessibility_label(if count > 0 {
                format!("{} ({count})", wording::labels::route(route))
            } else {
                wording::labels::route(route).to_owned()
            })
            .toggled(active)
            .bg(surface)
            .rounded(ButtonRounded::Size(px(14.)))
            .h(px(48.))
            .px(px(10.))
            .w_full()
            .text_size(px(15.))
            .font_weight(if active {
                FontWeight::EXTRA_BOLD
            } else {
                FontWeight::BOLD
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .size(px(32.))
                            .flex_shrink_0()
                            .rounded(px(10.))
                            .bg(theme::c(family.soft))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(icon)
                                    .size(px(17.))
                                    .text_color(theme::c(family.icon)),
                            ),
                    )
                    .child(div().flex_1().child(wording::labels::route(route)))
                    .children((count > 0).then(|| theme::badge(count, family))),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.navigate(route, cx);
            }));
        if active {
            item.shadow(theme::lift())
        } else {
            item
        }
    });
    let account = view
        .snapshot
        .active_account
        .as_ref()
        .and_then(|id| view.snapshot.accounts.iter().find(|a| &a.id == id));
    let (initial, name, state, connected) = match account {
        Some(account) => (
            account
                .label
                .chars()
                .find(|c| c.is_alphanumeric())
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "Y".into()),
            account.label.clone(),
            tr!("Connecté"),
            true,
        ),
        None => (
            "?".into(),
            tr!("Paramètres").into(),
            tr!("Non connecté"),
            false,
        ),
    };
    let account_card = Button::new("sidebar-account")
        .custom(
            ButtonCustomVariant::new(cx)
                .color(theme::c(theme::SURFACE))
                .foreground(theme::c(theme::INK))
                .hover(theme::c(theme::CREAM))
                .active(theme::c(theme::SAND)),
        )
        .accessibility_label(format!("{name} · {state}"))
        .bg(theme::c(theme::SURFACE))
        .rounded(ButtonRounded::Size(px(WIDGET_RADIUS)))
        .h(px(WIDGET_HEIGHT))
        .px(px(12.))
        .w_full()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .size(px(34.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(theme::c(if connected {
                            theme::MINT.soft
                        } else {
                            theme::SAND
                        }))
                        .text_color(theme::c(if connected {
                            theme::MINT.ink
                        } else {
                            theme::MUTED_WARM
                        }))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(initial),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .truncate()
                                .child(name),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme::c(if connected {
                                    theme::MINT.ink
                                } else {
                                    theme::MUTED_WARM
                                }))
                                .child(theme::dot(if connected {
                                    theme::MINT.accent
                                } else {
                                    theme::OFFLINE
                                }))
                                .child(state),
                        ),
                ),
        )
        .on_click(cx.listener(|view, _, _, cx| view.navigate(Route::Account, cx)));
    div()
        .w(px(244.))
        .flex_shrink_0()
        .h_full()
        .bg(theme::c(theme::SAND))
        .px(px(WIDGET_INSET))
        .pt(px(24.))
        .pb(px(WIDGET_BOTTOM))
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(items)
        .child(div().flex_1())
        .child(account_card)
}

/// Right end of the status bar: opens the update dialog, with a dot when a new
/// version is waiting.
fn updates_control(view: &AppView, cx: &mut Context<AppView>) -> Div {
    let updater = view.updater.read(cx);
    let (available, label) = (updater.update_available(), updater.status_label());
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(6.))
        .children(available.then(|| theme::dot(theme::PEACH.accent)))
        .child(
            theme::pill(
                Button::new("updates-status")
                    .label(label)
                    .on_click(cx.listener(|view, _, window, cx| {
                        let updater = view.updater.clone();
                        // Opening a Kit dialog mutates the window root; defer outside the AppView borrow.
                        window.defer(cx, move |window, cx| {
                            update::UpdatePanel::open(updater, window, cx)
                        });
                    })),
                if available {
                    theme::Look::Link(&theme::PEACH)
                } else {
                    theme::Look::Ghost
                },
                theme::Height::Tiny,
                false,
                cx,
            )
            .h(px(24.))
            .px(px(8.))
            .text_size(px(13.)),
        )
}

/// « Annuler » beside a connect button while the browser sign-in runs: a sign-in that
/// failed on Yoto's side never comes back, and the parent must be able to start over.
fn cancel_connect(id: &'static str, height: theme::Height, cx: &mut Context<AppView>) -> Button {
    theme::pill(
        Button::new(id)
            .label(wording::connect::cancel())
            .tooltip(wording::connect::cancel_hint())
            .on_click(cx.listener(|v, _, _, cx| v.send(Command::CancelConnect, cx))),
        theme::Look::Ghost,
        height,
        false,
        cx,
    )
}
fn element_id(label: &str, id: impl std::fmt::Display) -> ElementId {
    SharedString::from(format!("{label}:{id}")).into()
}
/// Status line while a command runs and once it succeeds. `None` keeps the line as it is:
/// background lookups (waveform, preview) must not claim anything was saved.
fn command_status(command: &Command) -> Option<(&'static str, &'static str)> {
    Some(match command {
        Command::CreateStation { .. } => ("Adding station to Yoto…", "Station queued"),
        Command::LinkDownload { .. }
        | Command::PlayableCard { .. }
        | Command::RadioTracks { .. }
        | Command::RememberArchive { .. }
        | Command::RememberPodcast { .. }
        | Command::MissingEpisodes { .. }
        | Command::RestoreEpisode { .. } => return None,
        Command::CompressBook { .. } => ("Compressing lossless audio…", "Compression complete"),
        Command::AssignBook { .. } => ("Updating Album tags…", "Files moved to book"),
        Command::Connect => (
            tr!("Connexion en cours dans votre navigateur…"),
            tr!("Compte connecté. Chargement de vos playlists…"),
        ),
        Command::Disconnect(_) => (tr!("Déconnexion du compte…"), tr!("Compte déconnecté.")),
        Command::SelectAccount(_) => (tr!("Changement de compte…"), tr!("Compte sélectionné.")),
        Command::LivePlayers(_) | Command::RefreshDevices(_) => return None,
        Command::Sync(_) | Command::RefreshPlaylists(_) | Command::RefreshIcons(_) => (
            tr!("Chargement depuis votre compte…"),
            tr!("Données actualisées."),
        ),
        Command::Import(_) => (
            tr!("Ajout à la file d’import…"),
            tr!("Import lancé. Suivez sa progression dans « Imports »."),
        ),
        Command::CreateYotoPlaylist { .. } => {
            (tr!("Création de la playlist…"), tr!("Playlist créée."))
        }
        Command::DuplicateYotoPlaylist { .. } => {
            (tr!("Copie de la playlist…"), tr!("Copie créée."))
        }
        Command::LoadRemote { .. } => (tr!("Ouverture de la playlist…"), tr!("Playlist ouverte.")),
        Command::DeleteRemote { .. } => (
            tr!("Suppression…"),
            tr!("Playlist supprimée de votre compte."),
        ),
        Command::DeleteGroup { .. } => (tr!("Suppression du groupe…"), tr!("Groupe supprimé.")),
        Command::DeleteBook { .. }
        | Command::DeleteMedia { .. }
        | Command::DeleteMediaBatch { .. } => (
            tr!("Suppression…"),
            tr!("Média supprimé de votre médiathèque."),
        ),
        Command::CollectGarbage => (tr!("Nettoyage…"), tr!("Fichiers inutilisés supprimés.")),
        Command::Retry(_) => (tr!("Relance de la tâche…"), tr!("Tâche relancée.")),
        Command::Cancel(_) => (tr!("Annulation…"), tr!("Tâche annulée.")),
        Command::KeepYotoVersion(_) => (
            tr!("Lecture de la playlist depuis votre compte…"),
            tr!("Version du compte gardée : la playlist est à jour."),
        ),
        Command::Reconcile(_) => (
            tr!("Vérification dans votre compte…"),
            tr!("Envoi confirmé : la playlist est à jour."),
        ),
        Command::Resolve { .. } | Command::AttachPublicationReceipt { .. } => (
            tr!("Vérification dans votre compte…"),
            tr!("Vérification lancée."),
        ),
        Command::Backup { .. } => (
            tr!("Export de la médiathèque…"),
            tr!("Médiathèque exportée."),
        ),
        Command::Restore { .. } => (
            tr!("Import de la médiathèque…"),
            tr!("Médiathèque importée."),
        ),
        Command::Waveform(_)
        | Command::StopPreview
        | Command::PreviewStatus
        | Command::PausePreview
        | Command::PreparePreview(_)
        | Command::Preview(_)
        | Command::PreviewTrim { .. }
        | Command::ReleaseAsset(_)
        | Command::ReadPixelArt(_)
        | Command::Thumbnail(_)
        | Command::CoverPreview(_)
        | Command::AppUpdate(_)
        | Command::CancelConnect
        | Command::JobsPage { .. }
        | Command::DismissJobs(_) => return None,
        Command::NewPlaylist(_)
        | Command::SavePlaylist { .. }
        | Command::Duplicate(_)
        | Command::SaveCopy(_)
        | Command::DeletePlaylist(_)
        | Command::AddMedia { .. }
        | Command::DeleteRecipe { .. }
        | Command::SetBookAuthor { .. }
        | Command::RenameLibraryCard { .. }
        | Command::UpdateMedia { .. }
        | Command::SetMediaIcon { .. }
        | Command::SetMediaChapters { .. }
        | Command::Prepare { .. }
        | Command::Export { .. }
        | Command::UpdateYotoPlaylist { .. }
        | Command::AddYotoMedia { .. }
        | Command::DeviceConfig { .. }
        | Command::DeviceStatus { .. }
        | Command::SaveDeviceConfig { .. }
        | Command::SaveShortcuts { .. }
        | Command::SyncBook { .. }
        | Command::Publish { .. }
        | Command::Player { .. }
        | Command::RenameDevice { .. }
        | Command::SaveGroup { .. }
        | Command::LoadGroup { .. }
        | Command::FamilyImages(_)
        | Command::FamilyImage { .. }
        | Command::UploadFamilyImage { .. }
        | Command::SavePixelArt(_)
        | Command::StoreIconCover { .. }
        | Command::StoreImage { .. }
        | Command::ImportIcon { .. }
        | Command::SetCover { .. } => (tr!("Traitement en cours…"), tr!("Terminé.")),
    })
}
fn remote_syncing(snapshot: &Snapshot) -> bool {
    snapshot
        .remote_sync
        .values()
        .any(|state| matches!(state, RemoteSyncState::Syncing))
}
fn remote_sync_message(snapshot: &Snapshot, collection: RemoteCollection) -> String {
    let label = wording::labels::remote_collection(collection);
    match snapshot.remote_sync.get(&collection) {
        None => tr!(
            "{label} · Synchroniser pour actualiser les données.",
            label = label
        ),
        Some(RemoteSyncState::Syncing) => tr!("{label} · Synchronisation en cours…", label = label),
        Some(RemoteSyncState::Ready { .. }) => tr!("{label} · À jour", label = label),
        Some(RemoteSyncState::Failed { failure }) => {
            tr!(
                "{label} · Actualisation impossible : {reason}",
                label = label,
                reason = failure_text(failure)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[core::prelude::v1::test]
    fn dropped_files_card_folders_import_once() {
        let paths = [
            "one/card.json",
            "one/01. Intro.mp3",
            "one/cover.jpg",
            "two/music.mp3",
        ]
        .map(std::path::PathBuf::from);
        let (files, ignored) = partition_imports(&paths);
        assert_eq!(files, [paths[0].clone(), paths[3].clone()]);
        assert!(ignored.is_empty());
    }
    #[core::prelude::v1::test]
    fn dropped_files_keep_audio_whatever_the_case() {
        let paths: Vec<std::path::PathBuf> = [
            "a/conte.MP3",
            "b/chanson.m4a",
            "c/photo.jpg",
            "d/sans-extension",
            "e/Berceuse.FlAc",
            "f/Book.M4B",
            "g/story.EPUB",
            "h/story.Txt",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        let (audio, ignored) = partition_imports(&paths);
        assert_eq!(
            audio,
            [
                "a/conte.MP3",
                "b/chanson.m4a",
                "e/Berceuse.FlAc",
                "f/Book.M4B",
                "g/story.EPUB",
                "h/story.Txt"
            ]
            .map(std::path::PathBuf::from)
            .to_vec()
        );
        assert_eq!(
            ignored,
            ["c/photo.jpg", "d/sans-extension"]
                .map(std::path::PathBuf::from)
                .to_vec()
        );
    }
    #[core::prelude::v1::test]
    fn drops_expand_nested_discs_without_duplicates_or_link_loops() {
        let root = tempfile::tempdir().unwrap();
        let album = root.path().join("Album");
        let assets = album.join("assets");
        for dir in ["CD 2", "CD 1", "assets"] {
            std::fs::create_dir_all(album.join(dir)).unwrap();
        }
        for file in [
            "CD 1/b.FLAC",
            "CD 2/a.mp3",
            "CD 2/10.mp3",
            "CD 2/2.mp3",
            "cover.jpg",
            "assets/copy.mp3",
        ] {
            std::fs::write(album.join(file), []).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&album, album.join("CD 1/loop")).unwrap();
        let (files, ignored, failed) = expand_drop(
            &[
                album.clone(),
                album.join("CD 2"),
                album.join("CD 1/b.FLAC"),
                album.join("missing"),
            ],
            &assets,
        );
        assert_eq!(
            files,
            [
                album.join("CD 1/b.FLAC"),
                album.join("CD 2/2.mp3"),
                album.join("CD 2/10.mp3"),
                album.join("CD 2/a.mp3")
            ]
        );
        assert_eq!((ignored, failed), (1, 1));
    }
}

#[cfg(test)]
mod projection_tests {
    use super::{InterfaceDelta, InterfacePart, PreparedSnapshot, Snapshot};
    use std::sync::Arc;
    use yoto_domain::*;
    use yoto_infra::projection::JobUpdate;

    #[test]
    fn progress_reuses_snapshot_and_all_picker_caches() {
        let id = JobId::new();
        let mut s = Snapshot::default();
        s.jobs.push(Job {
            id,
            request: JobRequest::Encode {
                recipe: RecipeId::new(),
            },
            state: JobState::Running {
                phase: JobPhase::Analyzing,
            },
            attempts: 1,
            created: 0,
            checkpoint: None,
            dismissed: false,
        });
        let p = PreparedSnapshot::new(s, vec![]);
        let before = p.snapshot.clone();
        let index = p.index.clone();
        let choices = p.playlist_media_choices.clone();
        let icons = p.playlist_icon_choices.clone();
        let rows = p.playlist_rows.clone();
        let ids = p.media_ids.clone();
        let mut p = p.refresh(InterfaceDelta {
            revisions: vec![1],
            parts: vec![InterfacePart::JobUpdates(vec![JobUpdate {
                id,
                state: JobState::Running {
                    phase: JobPhase::Encoding,
                },
                attempts: 1,
                checkpoint: Some(JobPhase::Encoding),
                dismissed: false,
            }])],
        });
        assert!(Arc::ptr_eq(&before, &p.snapshot));
        drop(before);
        p.pending
            .take()
            .unwrap()
            .apply(Arc::get_mut(&mut p.snapshot).unwrap());
        assert!(matches!(
            p.snapshot.jobs[0].state,
            JobState::Running {
                phase: JobPhase::Encoding
            }
        ));
        assert!(Arc::ptr_eq(&choices, &p.playlist_media_choices));
        let p = p.refresh(InterfaceDelta {
            revisions: vec![2],
            parts: vec![InterfacePart::Recipes(vec![])],
        });
        assert!(!Arc::ptr_eq(&choices, &p.playlist_media_choices));
        assert!(Arc::ptr_eq(&icons, &p.playlist_icon_choices));
        assert!(Arc::ptr_eq(&index, &p.index));
        assert!(Arc::ptr_eq(&ids, &p.media_ids));
        assert!(Arc::ptr_eq(&rows, &p.playlist_rows));
    }
}
