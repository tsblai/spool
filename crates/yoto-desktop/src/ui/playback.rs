//! The local player follows the playing book even while another view is open.
use super::*;
use gpui_kit::component::slider::Slider;
use theme::Look;

pub(super) struct NowPlaying {
    pub(super) id: MediaId,
    pub(super) queue: Vec<MediaId>,
    _subscription: Subscription,
}

fn neighbor(queue: &[MediaId], id: MediaId, offset: isize) -> Option<MediaId> {
    let index = queue.iter().position(|item| *item == id)?;
    queue.get(index.checked_add_signed(offset)?).copied()
}

impl AppView {
    pub(super) fn follow_track(&mut self, id: MediaId, cx: &mut Context<Self>) {
        let Some(panel) = self.trims.get(&id).cloned() else {
            return;
        };
        if !panel.read(cx).following || self.local_player.as_ref().is_some_and(|p| p.id == id) {
            return;
        }
        let previous = self.local_player.take();
        if let Some(old) = previous.as_ref().and_then(|p| self.trims.get(&p.id)) {
            old.update(cx, |v, cx| v.detach_playback(cx));
        }
        let queue = if let Some(old) = previous.filter(|p| p.queue.contains(&id)) {
            old.queue
        } else {
            let key = panel.read(cx).media.library_key();
            self.library_rows
                .iter()
                .filter_map(|&i| {
                    let row = self.search_index.get(i)?;
                    (row.card.key == key).then(|| self.snapshot.media[i].id)
                })
                .collect()
        };
        let subscription = cx.observe(&panel, move |v, panel, cx| {
            if !panel.read(cx).following && v.local_player.as_ref().is_some_and(|p| p.id == id) {
                v.local_player = None;
            }
            cx.notify();
        });
        self.local_player = Some(NowPlaying {
            id,
            queue,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn step_track(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self
            .local_player
            .as_ref()
            .and_then(|p| neighbor(&p.queue, p.id, offset))
        else {
            return;
        };
        self.ensure_panel(id, window, cx);
        if let Some(panel) = self.trims.get(&id) {
            panel.update(cx, |p, cx| {
                p.cursor_seconds = p.playback_range().start().seconds();
                p.toggle_play(cx);
            });
        }
    }

    pub(super) fn player_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let player = self.local_player.as_ref()?;
        let id = player.id;
        let panel = self.trims.get(&id)?;
        let p = panel.read(cx);
        let range = p.playback_range();
        let elapsed = (p.cursor_seconds - range.start().seconds()).max(0.);
        let playing = p.playing;
        let busy = p.preview_pending.is_some();
        let key = p.media.library_key();
        let mut bar = div()
            .flex()
            .w_full()
            .max_w(px(580.))
            .h(px(WIDGET_HEIGHT))
            .rounded(px(WIDGET_RADIUS))
            .items_center()
            .gap(px(5.))
            .px(px(12.))
            .bg(theme::c(theme::SURFACE))
            .child(self.media_icon_tile(id, p.media.icon.as_ref(), 34., 9., cx))
            .child(
                div()
                    .id("return-to-book")
                    .cursor_pointer()
                    .flex_1()
                    .min_w_0()
                    .child(theme::heading(p.media.title.clone(), 14.).truncate())
                    .child(
                        theme::meta(format!(
                            "{} / {}",
                            wording::position_text(elapsed),
                            wording::position_text(range.duration().seconds())
                        ))
                        .text_size(px(12.)),
                    )
                    .on_click(cx.listener(move |v, _, window, cx| {
                        v.navigate(Route::Library, cx);
                        v.browse(Some(key.clone()), cx);
                        v.open_media(id, false, window, cx);
                    })),
            );
        let step = |name: &'static str, tip: &'static str, icon, offset| {
            theme::round(
                Button::new(name)
                    .icon(icon)
                    .tooltip(tip)
                    .accessibility_label(tip)
                    .on_click(
                        cx.listener(move |v, _, window, cx| v.step_track(offset, window, cx)),
                    ),
                Look::Ghost,
                30.,
                busy || neighbor(&player.queue, id, offset).is_none(),
                cx,
            )
        };
        let skip = |name: &'static str, tip: &'static str, delta: f64| {
            let target = panel.clone();
            theme::round(
                Button::new(name)
                    .label(name)
                    .tooltip(tip)
                    .accessibility_label(tip)
                    .on_click(move |_, _, cx| {
                        target.update(cx, |v, cx| v.seek(v.cursor_seconds + delta, cx))
                    }),
                Look::Ghost,
                36.,
                busy,
                cx,
            )
        };
        let label = if playing { "Pause" } else { "Play" };
        let target = panel.clone();
        let toggle = theme::round(
            Button::new("toggle-local")
                .icon(if playing {
                    IconName::Pause
                } else {
                    IconName::Play
                })
                .tooltip(label)
                .accessibility_label(label)
                .loading(busy)
                .on_click(move |_, _, cx| target.update(cx, |v, cx| v.toggle_play(cx))),
            Look::Solid(&theme::MINT),
            38.,
            busy,
            cx,
        );
        if self.snapshot.active_account.is_some() {
            bar = bar.child(theme::round(
                Button::new("handoff")
                    .icon(IconName::Speaker)
                    .tooltip("Hand off playback to Yoto")
                    .accessibility_label("Hand off playback to Yoto")
                    .on_click(cx.listener(|v, _, _, cx| v.navigate(Route::Players, cx))),
                Look::Ghost,
                30.,
                busy,
                cx,
            ));
        }
        bar = bar
            .child(step(
                "previous-track",
                "Previous track",
                IconName::ChevronLeft,
                -1,
            ))
            .child(skip("−15", "Back 15 seconds", -15.))
            .child(toggle)
            .child(skip("+15", "Forward 15 seconds", 15.))
            .child(step("next-track", "Next track", IconName::ChevronRight, 1));
        let target = panel.clone();
        Some(
            bar.child(
                div()
                    .w(px(106.))
                    .flex_shrink_0()
                    .child(Slider::new(&p.cursor).bg(theme::c(theme::MINT.accent))),
            )
            .child(theme::round(
                Button::new("stop-local")
                    .icon(IconName::Square)
                    .tooltip("Stop")
                    .accessibility_label("Stop")
                    .on_click(move |_, _, cx| target.update(cx, |p, cx| p.stop(cx))),
                Look::Soft(&theme::PEACH),
                30.,
                false,
                cx,
            ))
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{MediaId, neighbor};
    #[test]
    fn track_controls_respect_the_captured_book_order_and_boundaries() {
        let first = MediaId::new();
        let last = MediaId::new();
        let queue = [first, last];
        assert_eq!(neighbor(&queue, first, -1), None);
        assert_eq!(neighbor(&queue, first, 1), Some(last));
        assert_eq!(neighbor(&queue, last, -1), Some(first));
        assert_eq!(neighbor(&queue, last, 1), None);
        assert_eq!(neighbor(&queue, MediaId::new(), 1), None);
    }
}
