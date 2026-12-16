//! Resolve published track positions against the active account's local recipes.
use super::*;
use theme::{Height, Look};
use yoto_infra::players::Live;

#[derive(Clone, Debug, PartialEq)]
struct PointInCard(CardId, ChapterKey, TrackKey, u32);

impl PointInCard {
    fn live(l: &Live, now: u64) -> Option<Self> {
        let e = &l.playback;
        let age = now.saturating_sub(l.updated);
        if !l.connected
            || age > 75
            || !matches!(e["playbackStatus"].as_str(), Some("playing" | "paused"))
        {
            return None;
        }
        let pos = e["position"]
            .as_u64()?
            .checked_add(if e["playbackStatus"] == "playing" {
                age
            } else {
                0
            })?;
        if e["trackLength"].as_u64().is_some_and(|n| n > 0 && pos >= n) {
            return None;
        }
        let id = e["cardId"].as_str()?;
        Some(Self(
            CardId::new(id.strip_prefix("https://yoto.io/").unwrap_or(id)).ok()?,
            ChapterKey::new(e["chapterKey"].as_str()?).ok()?,
            TrackKey::new(e["trackKey"].as_str()?).ok()?,
            pos.try_into().ok()?,
        ))
    }
    fn same(&self, other: &Self) -> bool {
        self.0 == other.0 && self.1 == other.1 && self.2 == other.2
    }
    fn start(&self) -> PlayerCommand {
        PlayerCommand::Start {
            card: self.0.clone(),
            chapter: Some(self.1.clone()),
            track: Some(self.2.clone()),
            seconds: self.3,
        }
    }
}

fn resolve<T>(
    s: &Snapshot,
    wanted: Option<MediaId>,
    mut find: impl FnMut(PointInCard, MediaId, TrimRange) -> Option<T>,
) -> Option<T> {
    let account = s.active_account.as_ref()?;
    for b in s.bindings.iter().filter(|b| &b.account == account) {
        let Some(p) = s
            .playlists
            .iter()
            .find(|p| p.id == b.playlist && p.revision == b.revision)
        else {
            continue;
        };
        for c in &p.chapters {
            for t in &c.tracks {
                let TrackMedia::Local { media, recipe } = t.media else {
                    continue;
                };
                if wanted.is_some_and(|id| id != media) {
                    continue;
                }
                let Some(r) = s
                    .recipes
                    .iter()
                    .find(|r| r.id == recipe && r.media == media)
                else {
                    continue;
                };
                if let Some(x) = find(
                    PointInCard(b.card.clone(), c.key.clone(), t.key.clone(), 0),
                    media,
                    r.trim,
                ) {
                    return Some(x);
                }
            }
        }
    }
    None
}

impl AppView {
    fn local_point(&self, cx: &App) -> Option<(MediaId, PointInCard)> {
        let id = self.local_player.as_ref()?.id;
        let p = self.trims.get(&id)?.read(cx);
        if p.preview_pending.is_some() {
            return None;
        }
        resolve(&self.snapshot, Some(id), |mut point, media, trim| {
            let pos = p.cursor_seconds;
            if id != media || pos < trim.start().seconds() || pos >= trim.end().seconds() {
                return None;
            }
            point.3 = (pos - trim.start().seconds()) as u32;
            Some((id, point))
        })
    }
    fn live_point(&self, id: &DeviceId) -> Option<PointInCard> {
        PointInCard::live(self.player_live.get(id)?, yoto_infra::now())
    }
    pub(super) fn handoff_controls(&self, cx: &mut Context<Self>) -> Option<Div> {
        let local = self.local_player.is_some();
        let remote = self.selected_device.as_ref().filter(|id| {
            self.snapshot
                .devices
                .iter()
                .any(|d| d.online && d.id == **id)
                && self.live_point(id).is_some()
        });
        if !local && remote.is_none() && self.handoff_note.is_empty() {
            return None;
        }
        let mut card = theme::card().child(theme::heading("Playback handoff", 17.));
        if !self.handoff_note.is_empty() {
            card = card.child(theme::note(self.handoff_note.clone()));
        }
        for source in [None, remote.cloned()]
            .into_iter()
            .take(1 + usize::from(remote.is_some()))
        {
            let name = if let Some(id) = &source {
                self.snapshot
                    .devices
                    .iter()
                    .find(|d| d.id == *id)?
                    .name
                    .clone()
            } else if local {
                "This computer".into()
            } else {
                continue;
            };
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(theme::meta(format!("From {name}")));
            if source.is_none() && self.local_point(cx).is_none() {
                card = card.child(row.child(theme::note("Sync this book to Yoto first.")));
                continue;
            }
            for (dest, label) in self
                .snapshot
                .devices
                .iter()
                .filter(|d| d.online && Some(&d.id) != source.as_ref())
                .map(|d| (Some(d.id.clone()), d.name.clone()))
                .chain(
                    source
                        .is_some()
                        .then_some((None, "this computer".to_owned())),
                )
            {
                let from = source.clone();
                row = row.child(theme::pill(
                    Button::new(element_id("handoff-to", format!("{from:?}-{dest:?}")))
                        .label(format!("Move to {label}"))
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.handoff(from.clone(), dest.clone(), window, cx)
                        })),
                    Look::Soft(&theme::SKY),
                    Height::Small,
                    self.handoff_busy,
                    cx,
                ));
            }
            card = card.child(row);
        }
        Some(card)
    }

    pub(super) fn handoff(
        &mut self,
        from: Option<DeviceId>,
        to: Option<DeviceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handoff_busy {
            return;
        }
        let Some(account) = self.snapshot.active_account.clone() else {
            return;
        };
        let (local, point) = if let Some(id) = &from {
            let Some(point) = self.live_point(id) else {
                return;
            };
            (None, point)
        } else {
            let Some((id, point)) = self.local_point(cx) else {
                self.warn("Sync this book to Yoto before moving playback.".into(), cx);
                return;
            };
            (Some(id), point)
        };
        let target = if to.is_none() {
            let Some((id, pos)) = resolve(&self.snapshot, None, |p, id, trim| {
                let pos = trim.start().seconds() + point.3 as f64;
                (point.same(&p) && pos < trim.end().seconds()).then_some((id, pos))
            }) else {
                self.handoff_note = "This track needs a matching synced local file.".into();
                cx.notify();
                return;
            };
            self.ensure_panel(id, window, cx);
            let Some(panel) = self.trims.get(&id) else {
                return;
            };
            let range = panel.read(cx).playback_range();
            if pos < range.start().seconds() || pos >= range.end().seconds() {
                self.handoff_note = "Position outside the current local trim.".into();
                cx.notify();
                return;
            }
            panel.update(cx, |p, cx| {
                p.cursor_seconds = pos;
                p.play_from_cursor(cx)
            });
            Some((id, pos))
        } else {
            None
        };
        self.handoff_busy = true;
        if self.live_monitor.is_none() {
            self.monitor_players(cx);
        }
        self.handoff_note = "Waiting for playback on the destination…".into();
        cx.notify();
        let rt = self.runtime.clone();
        let service = self.service.clone();
        let before = to
            .as_ref()
            .and_then(|id| self.player_live.get(id))
            .map(|l| (l.updated, l.event_sequence));
        cx.spawn(async move |weak, cx| {
            let started = yoto_infra::now();
            let mut ok = true;
            if let Some(id) = to.clone() {
                let command = Command::Player {
                    account: account.clone(),
                    device: id,
                    command: point.start(),
                };
                let s = service.clone();
                ok = matches!(
                    rt.spawn(async move { s.execute(command).await }).await,
                    Ok(Ok(Reply::Player(_)))
                );
            }
            let mut confirmed = false;
            for _ in 0..30 {
                if !ok {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let check = weak
                    .update(cx, |v, cx| {
                        if v.snapshot.active_account.as_ref() != Some(&account) {
                            return None;
                        }
                        let elapsed = yoto_infra::now().saturating_sub(started);
                        if let Some((id, pos)) = target {
                            let p = v.trims.get(&id)?.read(cx);
                            return Some(
                                p.playing
                                    && p.preview_pending.is_none()
                                    && (p.cursor_seconds - pos).abs() <= elapsed as f64 + 3.,
                            );
                        }
                        let l = to.as_ref().and_then(|id| v.player_live.get(id));
                        Some(l.is_some_and(|l| {
                            Some((l.updated, l.event_sequence)) != before
                                && l.updated >= started
                                && l.playback["playbackStatus"] == "playing"
                                && PointInCard::live(l, yoto_infra::now()).is_some_and(|p| {
                                    point.same(&p) && p.3.abs_diff(point.3) as u64 <= elapsed + 3
                                })
                        }))
                    })
                    .ok()
                    .flatten();
                match check {
                    Some(true) => {
                        confirmed = true;
                        break;
                    }
                    Some(false) => {}
                    None => break,
                }
            }
            let _ = weak.update(cx, |v, cx| {
                v.handoff_busy = false;
                if v.route != Route::Players {
                    v.live_monitor = None;
                }
                let unchanged = |p: &PointInCard| {
                    point.same(p)
                        && u64::from(point.3.abs_diff(p.3))
                            <= yoto_infra::now().saturating_sub(started) + 3
                };
                cx.notify();
                if v.snapshot.active_account.as_ref() != Some(&account) {
                    return;
                }
                if !confirmed {
                    v.handoff_note =
                        "Playback unconfirmed. Check both devices. The source was left alone."
                            .into();
                    if v.route != Route::Players {
                        v.warn(v.handoff_note.clone(), cx);
                    }
                    return;
                }
                v.handoff_note = "Playback started on the destination.".into();
                if let Some(id) = from {
                    if v.live_point(&id).is_some_and(|p| unchanged(&p))
                        && v.player_live[&id].playback["playbackStatus"] == "playing"
                    {
                        v.send(
                            Command::Player {
                                account,
                                device: id,
                                command: PlayerCommand::Pause,
                            },
                            cx,
                        );
                    }
                } else if let Some(id) = local
                    && v.local_point(cx)
                        .is_some_and(|(i, p)| i == id && unchanged(&p))
                    && let Some(panel) = v.trims.get(&id)
                    && panel.read(cx).playing
                {
                    panel.update(cx, |p, cx| p.pause(cx));
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Live, PointInCard};
    use serde_json::json;
    fn sample() -> Live {
        Live {
            connected: true,
            updated: 100,
            playback: json!({"cardId":"https://yoto.io/book","chapterKey":"02","trackKey":"03","playbackStatus":"playing","position":17,"trackLength":60}),
            ..Default::default()
        }
    }
    #[test]
    fn handoff_preserves_keys_and_advances_only_playing_tracks() {
        let mut l = sample();
        let p = PointInCard::live(&l, 105).unwrap();
        let (topic, body) = yoto_infra::players::encode(&p.start()).unwrap();
        assert_eq!(topic, "card/start");
        assert_eq!(
            body,
            json!({"uri":"https://yoto.io/book","chapterKey":"02","trackKey":"03","secondsIn":22})
        );
        l.playback["playbackStatus"] = "paused".into();
        assert_eq!(PointInCard::live(&l, 105).unwrap().3, 17);
        l.playback["trackKey"] = "04".into();
        assert!(!p.same(&PointInCard::live(&l, 105).unwrap()));
    }
    #[test]
    fn skips_expired_incomplete_or_finished_playback() {
        let mut l = sample();
        assert!(PointInCard::live(&l, 143).is_none());
        l.playback["playbackStatus"] = "paused".into();
        assert!(PointInCard::live(&l, 176).is_none());
        l.playback["position"] = json!(null);
        assert!(PointInCard::live(&l, 101).is_none());
    }
}
