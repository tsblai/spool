use super::*;
use crate::podcast::{collections::Source, nextcloud as cloud, pending::Pending};
use theme::{Height, Look};

pub(super) struct Panel {
    link: Entity<InputState>,
    password: Entity<InputState>,
    books: Vec<cloud::Book>,
    message: String,
    busy: bool,
    host: String,
    expanded: Option<String>,
}
impl Panel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<AppView>) -> Self {
        Self {
            link: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Nextcloud folder share link")
            }),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Share password")
            }),
            books: vec![],
            message: String::new(),
            busy: false,
            host: cloud::host(),
            expanded: None,
        }
    }
}
impl AppView {
    pub(super) fn refresh_cloud(&mut self, cx: &mut Context<Self>) {
        if self.cloud.busy || !cloud::configured() {
            return;
        }
        self.cloud.busy = true;
        self.cloud.message = "Checking Nextcloud…".into();
        let task = self.runtime.spawn(cloud::browse());
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |v, cx| {
                v.cloud.busy = false;
                v.cloud.message = match result {
                    Ok(Ok(books)) => {
                        v.cloud.books = books;
                        if v.cloud.books.is_empty() {
                            "No audiobook folders found.".into()
                        } else {
                            String::new()
                        }
                    }
                    Ok(Err(err)) => err.to_string(),
                    Err(_) => "Nextcloud refresh interrupted".into(),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
pub(super) fn settings(view: &AppView, cx: &Context<AppView>) -> Div {
    let panel = &view.cloud;
    let disabled = panel.busy || view.podcast_stop.is_some();
    let mut actions = div().flex().gap(px(8.)).child(theme::pill(
        Button::new("cloud-connect")
            .label("Attach folder")
            .on_click(cx.listener(|v, _, window, cx| {
                let link = v.cloud.link.read(cx).value().to_string();
                let password = v.cloud.password.read(cx).value().to_string();
                v.cloud
                    .password
                    .update(cx, |i, cx| i.set_value("", window, cx));
                v.cloud.link.update(cx, |i, cx| i.set_value("", window, cx));
                v.cloud.busy = true;
                v.cloud.message = "Checking folder…".into();
                let task = v.runtime.spawn(cloud::attach(link, password));
                cx.spawn(async move |weak, cx| {
                    let result = task.await;
                    let _ = weak.update(cx, |v, cx| {
                        v.cloud.busy = false;
                        match result {
                            Ok(Ok(())) => {
                                v.cloud.host = cloud::host();
                                v.cloud.books.clear();
                                v.refresh_cloud(cx);
                            }
                            Ok(Err(e)) => v.cloud.message = e.to_string(),
                            Err(_) => v.cloud.message = "Connection interrupted".into(),
                        }
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            })),
        Look::Primary,
        Height::Small,
        disabled,
        cx,
    ));
    if !panel.host.is_empty() {
        actions = actions.child(theme::pill(
            Button::new("cloud-detach")
                .label("Disconnect")
                .on_click(cx.listener(|v, _, _, cx| {
                    match cloud::detach() {
                        Ok(()) => {
                            v.cloud.host.clear();
                            v.cloud.books.clear();
                            v.cloud.message.clear();
                        }
                        Err(e) => v.cloud.message = e.to_string(),
                    }
                    cx.notify();
                })),
            Look::Outline,
            Height::Small,
            disabled,
            cx,
        ));
    }
    theme::inset()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(theme::heading("Nextcloud audiobooks", 16.))
        .children(
            (!panel.host.is_empty()).then(|| theme::meta(format!("Connected to {}", panel.host))),
        )
        .child(theme::small_field(Input::new(&panel.link)))
        .child(theme::small_field(Input::new(&panel.password)))
        .child(actions)
        .children((!panel.message.is_empty()).then(|| theme::note(panel.message.clone())))
}
pub(super) fn cards(view: &AppView, cx: &mut Context<AppView>) -> Div {
    let panel = &view.cloud;
    let mut area = div().flex().flex_col().gap(px(10.)).flex_shrink_0();
    let mut header = div()
        .flex()
        .items_center()
        .justify_between()
        .child(theme::heading("Nextcloud audiobooks", 19.));
    if panel.host.is_empty() {
        return area.child(
            header.child(theme::pill(
                Button::new("cloud-open")
                    .label("Attach folder")
                    .on_click(cx.listener(|v, _, _, cx| v.navigate(Route::Account, cx))),
                Look::Outline,
                Height::Small,
                false,
                cx,
            )),
        );
    }
    header = header.child(theme::pill(
        Button::new("cloud-refresh")
            .label("Refresh")
            .on_click(cx.listener(|v, _, _, cx| v.refresh_cloud(cx))),
        Look::Outline,
        Height::Small,
        panel.busy,
        cx,
    ));
    area = area
        .child(header)
        .children((!panel.message.is_empty()).then(|| theme::note(panel.message.clone())));
    let local = cloud::local_tracks(&view.snapshot.media);
    for (i, book) in panel.books.iter().enumerate() {
        let n = book.tracks.len();
        let have = book.tracks.iter().filter(|t| t.present(&local)).count();
        let id = book.id.clone();
        let mut info = format!("{n} {}", if n == 1 { "file" } else { "files" });
        if book.bytes > 0 {
            info.push_str(&format!(" · {:.1} MB", book.bytes as f64 / 1e6));
        }
        if have > 0 && have < n {
            info.push_str(&format!(" · {have} downloaded"));
        }
        let expanded = panel.expanded.as_ref() == Some(&id);
        let toggle = id.clone();
        let row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(theme::heading(book.title.clone(), 16.).truncate())
                    .child(theme::meta(info)),
            )
            .child(theme::pill(
                Button::new(("cloud-review", i))
                    .label(if expanded { "Hide files" } else { "Files" })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.cloud.expanded = (!expanded).then(|| toggle.clone());
                        cx.notify();
                    })),
                Look::Ghost,
                Height::Small,
                false,
                cx,
            ))
            .child(theme::pill(
                Button::new(("cloud-download", i))
                    .label(if have == n {
                        "In library"
                    } else if have > 0 {
                        "Resume"
                    } else {
                        "Download"
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.begin_import(Some(Pending::Collection(Source::Nextcloud(id.clone()))), cx)
                    })),
                Look::Outline,
                Height::Small,
                have == n || view.podcast_stop.is_some() || panel.busy,
                cx,
            ));
        let mut card = theme::inset().child(row);
        if expanded {
            for track in &book.tracks {
                let ext = track
                    .name
                    .rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_uppercase())
                    .unwrap_or_default();
                card = card.child(theme::meta(format!("{} · {ext}", track.title)));
            }
        }
        area = area.child(card);
    }
    area
}
