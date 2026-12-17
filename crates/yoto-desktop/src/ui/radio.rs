use super::*;
use gpui_kit::component::input::InputEvent;
use std::collections::BTreeSet;
use theme::{Height, Look};
use yoto_infra::api::{RadioTrack, podcast_card, radio_tracks};
mod browser;

pub(super) struct Panel {
    query: Entity<InputState>,
    results: Vec<browser::Station>,
    searching: bool,
    message: String,
    pub(super) saving: BTreeSet<String>,
    device: Option<DeviceId>,
    tracks: BTreeMap<CardId, Vec<RadioTrack>>,
    loading: bool,
    pub(super) loaded: bool,
    warning: String,
    generation: u64,
    _enter: Subscription,
}

impl Panel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<AppView>) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search Radio Browser by station name")
        });
        let enter = cx.subscribe(&query, |v, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                v.search_radio(cx);
            }
        });
        Self {
            query,
            results: vec![],
            searching: false,
            message: String::new(),
            saving: BTreeSet::new(),
            device: None,
            tracks: BTreeMap::new(),
            loading: false,
            loaded: false,
            warning: String::new(),
            generation: 0,
            _enter: enter,
        }
    }
    pub(super) fn reset(&mut self) {
        self.generation += 1;
        self.tracks.clear();
        self.device = None;
        self.loading = false;
        self.loaded = false;
        self.warning.clear();
        self.saving.clear();
    }
}

// Card summaries omit chapters. Use confirmed documents when available and
// fetch unopened cards without creating editor drafts or changing selection.
async fn discover(
    service: Arc<Service>,
    account: AccountId,
) -> anyhow::Result<(BTreeMap<CardId, Vec<RadioTrack>>, usize)> {
    let sync = service.execute(Command::Sync(account.clone())).await;
    let snapshot = service.snapshot().await?;
    anyhow::ensure!(
        snapshot.active_account.as_ref() == Some(&account),
        "Account changed"
    );
    if !matches!(
        snapshot.remote_sync.get(&RemoteCollection::Playlists),
        Some(RemoteSyncState::Ready { .. })
    ) {
        sync?;
    }
    let mut found = BTreeMap::new();
    let mut failed = 0;
    for chunk in snapshot.remote.chunks(3) {
        let mut requests = tokio::task::JoinSet::new();
        for remote in chunk {
            if podcast_card(&remote.document)
                || snapshot
                    .bindings
                    .iter()
                    .any(|b| b.account == account && b.card == remote.card)
            {
                continue;
            }
            let card = remote.card.clone();
            let service = service.clone();
            let account = account.clone();
            requests.spawn(async move {
                let data = service
                    .execute(Command::RadioTracks {
                        account,
                        card: card.clone(),
                    })
                    .await?
                    .into_data()?;
                Ok::<_, anyhow::Error>((card, serde_json::from_value::<Vec<RadioTrack>>(data)?))
            });
        }
        while let Some(result) = requests.join_next().await {
            match result {
                Ok(Ok((card, tracks))) => {
                    if !tracks.is_empty() {
                        found.insert(card, tracks);
                    }
                }
                _ => failed += 1,
            }
        }
    }
    Ok((found, failed))
}

impl AppView {
    pub(super) fn refresh_radio(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.snapshot.active_account.clone() else {
            return;
        };
        if self.radio.loading {
            return;
        }
        self.radio.loading = true;
        self.radio.warning.clear();
        let generation = self.radio.generation;
        let task = self.runtime.spawn(discover(self.service.clone(), account));
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |v, cx| {
                if generation != v.radio.generation {
                    return;
                }
                v.radio.loading = false;
                match result {
                    Ok(Ok((tracks, failed))) => {
                        v.radio.loaded = true;
                        v.radio.tracks = tracks;
                        if failed > 0 {
                            v.radio.warning =
                                format!("Could not read {failed} cards. Refresh to retry.");
                        }
                    }
                    Ok(Err(e)) => v.radio.warning = format!("Could not load stations. {e}"),
                    Err(_) => v.radio.warning = "Station refresh interrupted.".into(),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn find_station(
        &mut self,
        term: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(Route::Radio, cx);
        if self.radio.searching {
            self.warn("A station search is already running.".into(), cx);
            return;
        }
        self.radio
            .query
            .update(cx, |input, cx| input.set_value(term.clone(), window, cx));
        if !term.is_empty() {
            self.search_radio(cx);
        }
    }
    fn search_radio(&mut self, cx: &mut Context<Self>) {
        let query = self.radio.query.read(cx).value().trim().to_owned();
        if self.radio.searching {
            return;
        }
        self.radio.results.clear();
        if query.is_empty() {
            self.radio.message = "Enter a station name.".into();
            cx.notify();
            return;
        }
        self.radio.searching = true;
        self.radio.message.clear();
        let task = self.runtime.spawn(browser::search(query));
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |v, cx| {
                v.radio.searching = false;
                match result {
                    Ok(Ok(rows)) => {
                        if rows.is_empty() {
                            v.radio.message = "No direct HTTPS MP3 or AAC streams found.".into();
                        }
                        v.radio.results = rows;
                    }
                    Ok(Err(e)) => v.radio.message = e.to_string(),
                    Err(_) => v.radio.message = "Search interrupted.".into(),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn row(title: String, detail: String) -> Div {
    theme::inset()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .flex_shrink_0()
        .child(theme::icon_tile(IconName::Radio, &theme::MINT, 40., 12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(theme::heading(title, 16.).truncate())
                .child(theme::meta(detail).truncate()),
        )
}

pub(super) fn render(view: &AppView, cx: &mut Context<AppView>) -> AnyElement {
    let panel = &view.radio;
    let snap = &view.snapshot;
    let account = snap.active_account.clone();
    let mut saved = panel.tracks.clone();

    for binding in &snap.bindings {
        if Some(&binding.account) == account.as_ref() {
            saved.insert(binding.card.clone(), radio_tracks(&binding.document));
        }
    }
    saved.retain(|id, tracks| {
        !tracks.is_empty()
            && snap
                .remote
                .iter()
                .any(|c| &c.card == id && !podcast_card(&c.document))
    });
    let known: BTreeSet<_> = saved.values().flatten().map(|t| t.url.clone()).collect();
    let mut pending = panel.saving.clone();
    for job in &snap.jobs {
        if let JobRequest::Publish {
            account: owner,
            snapshot,
        } = &job.request
            && account.as_ref() == Some(owner)
            && !matches!(
                job.state,
                JobState::Failed { .. } | JobState::Cancelled | JobState::Completed { .. }
            )
        {
            for track in snapshot.chapters.iter().flat_map(|c| &c.tracks) {
                if let TrackMedia::Stream { url, .. } = &track.media {
                    pending.insert(url.clone());
                }
            }
        }
    }
    let mut body = div()
        .id("radio-scroll")
        .size_full()
        .overflow_y_scroll()
        .py(px(24.))
        .px(px(28.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(theme::header_row(
            theme::heading("Radio", 32.),
            vec![
                theme::pill(
                    Button::new("refresh-radio")
                        .label(if panel.loading {
                            "Refreshing…"
                        } else {
                            "Refresh"
                        })
                        .icon(IconName::RefreshCw)
                        .on_click(cx.listener(|v, _, _, cx| v.refresh_radio(cx))),
                    Look::Outline,
                    Height::Medium,
                    panel.loading || account.is_none(),
                    cx,
                )
                .into_any_element(),
            ],
        ));
    let mut search = theme::card()
        .flex_shrink_0()
        .gap(px(10.))
        .child(theme::heading("Find a station", 18.))
        .child(
            div()
                .flex()
                .gap(px(10.))
                .items_center()
                .child(theme::field(Input::new(&panel.query)).flex_1())
                .child(theme::pill(
                    Button::new("search-radio")
                        .label(if panel.searching {
                            "Searching…"
                        } else {
                            "Search"
                        })
                        .on_click(cx.listener(|v, _, _, cx| v.search_radio(cx))),
                    Look::Primary,
                    Height::Medium,
                    panel.searching,
                    cx,
                )),
        );
    if !panel.message.is_empty() {
        search = search.child(theme::note(panel.message.clone()));
    }
    let mut results = div()
        .id("radio-results")
        .overflow_y_scroll()
        .max_h(px(275.))
        .flex()
        .flex_col()
        .gap(px(6.));
    for (index, station) in panel.results.iter().enumerate() {
        let station = station.clone();
        let owner = account.clone();
        let added = known.contains(&station.url);
        let busy = pending.contains(&station.url);
        let label = if added {
            "On Yoto"
        } else if busy {
            "Saving…"
        } else {
            "Add to Yoto"
        };
        results = results.child(
            row(station.title.clone(), station.detail.clone()).child(theme::pill(
                Button::new(element_id("station-add", index))
                    .label(label)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let Some(account) = owner.clone() else { return };
                        if v.snapshot.active_account.as_ref() != Some(&account)
                            || !v.radio.saving.insert(station.url.clone())
                        {
                            return;
                        }
                        v.send(
                            Command::CreateStation {
                                account,
                                title: station.title.clone(),
                                url: station.url.clone(),
                                format: station.format,
                            },
                            cx,
                        );
                        cx.notify();
                    })),
                Look::Solid(&theme::MINT),
                Height::Medium,
                added || busy || account.is_none() || panel.loading,
                cx,
            )),
        );
    }
    if !panel.results.is_empty() {
        search = search.child(results).child(theme::pill(
            Button::new("clear-stations")
                .label("Close results")
                .on_click(cx.listener(|v, _, _, cx| {
                    v.radio.results.clear();
                    cx.notify();
                })),
            Look::Ghost,
            Height::Small,
            false,
            cx,
        ));
    }
    body = body.child(search);
    let Some(account) = account else {
        return body
            .child(theme::note(
                "Connect your Yoto account to save and play stations.",
            ))
            .child(theme::pill(
                Button::new("radio-login")
                    .label("Connect Yoto")
                    .on_click(cx.listener(|v, _, _, cx| v.send(Command::Connect, cx))),
                Look::Outline,
                Height::Medium,
                view.connecting,
                cx,
            ))
            .into_any_element();
    };
    body = body.child(theme::heading("My Yoto stations", 21.));
    if !panel.warning.is_empty() {
        body = body.child(theme::note(panel.warning.clone()));
    }
    let device = panel
        .device
        .clone()
        .filter(|id| snap.devices.iter().any(|d| d.online && d.id == *id))
        .or_else(|| snap.devices.iter().find(|d| d.online).map(|d| d.id.clone()));
    if matches!(
        snap.remote_sync.get(&RemoteCollection::Devices),
        Some(RemoteSyncState::Failed { .. })
    ) {
        body = body.child(theme::note(remote_sync_message(
            snap,
            RemoteCollection::Devices,
        )));
    }
    let mut controls = div().flex().items_center().flex_wrap().gap(px(8.));
    for d in &snap.devices {
        let id = d.id.clone();
        let selected = device.as_ref() == Some(&id);
        controls = controls.child(theme::pill(
            Button::new(element_id("radio-device", &id))
                .label(d.name.clone())
                .icon(IconName::Speaker)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.radio.device = Some(id.clone());
                    cx.notify();
                })),
            if selected {
                Look::Solid(&theme::SKY)
            } else {
                Look::Outline
            },
            Height::Medium,
            !d.online,
            cx,
        ));
    }
    if let Some(id) = device.clone() {
        let owner = account.clone();
        controls = controls.child(theme::pill(
            Button::new("radio-stop")
                .label("Stop")
                .icon(IconName::Square)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.send(
                        Command::Player {
                            account: owner.clone(),
                            device: id.clone(),
                            command: PlayerCommand::Stop,
                        },
                        cx,
                    )
                })),
            Look::Outline,
            Height::Medium,
            false,
            cx,
        ));
    } else if !panel.loading {
        controls = controls.child(theme::note(
            "No online Yoto player. Turn one on and refresh.",
        ));
    }
    body = body.child(controls);
    if known.is_empty() && !panel.loading && panel.warning.is_empty() {
        body = body.child(theme::note("Search above to add your first station."));
    }
    for (card, tracks) in saved {
        let title = snap
            .remote
            .iter()
            .find(|r| r.card == card)
            .map(|r| r.title.clone())
            .unwrap_or_default();
        for station in tracks {
            let detail = reqwest::Url::parse(&station.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default();
            let name = if title.is_empty() || title == station.title {
                station.title.clone()
            } else {
                format!("{title} · {}", station.title)
            };
            let key = format!("{card}-{}-{}", station.chapter, station.track);
            let edit_card = card.clone();
            let owner = account.clone();
            let play_card = card.clone();
            let listener = account.clone();
            let target = device.clone();
            body = body.child(
                row(name, detail)
                    .child(theme::pill(
                        Button::new(element_id("station-edit", &key))
                            .label("Edit card")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                editor::open_remote(v, owner.clone(), edit_card.clone(), cx)
                            })),
                        Look::Outline,
                        Height::Medium,
                        false,
                        cx,
                    ))
                    .child(theme::pill(
                        Button::new(element_id("station-play", &key))
                            .label("Play")
                            .icon(IconName::Play)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(device) = target.clone() {
                                    v.send(
                                        Command::Player {
                                            account: listener.clone(),
                                            device,
                                            command: PlayerCommand::Start {
                                                card: play_card.clone(),
                                                chapter: Some(station.chapter.clone()),
                                                track: Some(station.track.clone()),
                                                seconds: 0,
                                            },
                                        },
                                        cx,
                                    );
                                }
                            })),
                        Look::Primary,
                        Height::Medium,
                        device.is_none(),
                        cx,
                    )),
            );
        }
    }
    body.into_any_element()
}
