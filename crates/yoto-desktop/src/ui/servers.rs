use super::*;
use crate::podcast::minuspod::{MinusPod, Status};
use gpui_kit::component::checkbox::Checkbox;
use theme::{Height, Look};

pub(super) struct Panel {
    book_url: Entity<InputState>,
    book_token: Entity<InputState>,
    book_status: String,
    testing_books: bool,
    url: Entity<InputState>,
    token: Entity<InputState>,
    status: Option<Status>,
    message: String,
    busy: bool,
    dirty: bool,
}
impl Panel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<AppView>) -> Self {
        let url = MinusPod::saved_url().unwrap_or_default();
        Self {
            book_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(crate::podcast::audiobooks::saved_url())
                    .placeholder("http://127.0.0.1:5002")
            }),
            book_token: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Server token")
            }),
            book_status: String::new(),
            testing_books: false,
            url: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(url)
                    .placeholder("https://…")
            }),
            token: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("mp_…")),
            status: None,
            message: String::new(),
            busy: false,
            dirty: false,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) enum Action {
    Refresh,
    Save,
    Restart,
    Apply,
    Sync,
}
impl AppView {
    pub(super) fn server_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let panel = &mut self.servers;
        if panel.busy {
            return;
        }
        let url = panel.url.read(cx).value().to_string();
        let task = match action {
            Action::Refresh => self.runtime.spawn(MinusPod::inspect()),
            Action::Save => {
                let token = panel.token.read(cx).value().to_string();
                self.runtime.spawn(MinusPod::save_connection(url, token))
            }
            Action::Restart => self.runtime.spawn(async {
                let result = tokio::process::Command::new("/usr/bin/systemctl")
                    .args(["--user", "restart", "spool-minuspod.service"])
                    .output()
                    .await?;
                anyhow::ensure!(
                    result.status.success(),
                    "Could not restart the spool-minuspod user service."
                );
                tokio::time::sleep(Duration::from_secs(2)).await;
                MinusPod::inspect().await
            }),
            Action::Apply | Action::Sync => {
                let Some(status) = &panel.status else { return };
                if url.trim().trim_end_matches('/') != status.url {
                    panel.message = "Save the connection before changing server settings.".into();
                    cx.notify();
                    return;
                }
                let changes = matches!(action, Action::Apply).then(|| status.community.clone());
                self.runtime
                    .spawn(MinusPod::configure(status.url.clone(), changes))
            }
        };
        panel.busy = true;
        panel.message = "Contacting MinusPod…".into();
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |view, cx| {
                let panel = &mut view.servers;
                panel.busy = false;
                panel.message = match result {
                    Ok(Ok(status)) => {
                        panel.dirty = false;
                        panel.status = Some(status);
                        match action {
                            Action::Save => "Connection verified and saved.",
                            Action::Restart => "Tunnel restarted. Connected to MinusPod.",
                            Action::Apply => "AdSieve settings applied.",
                            Action::Sync => "Pattern sync requested.",
                            Action::Refresh => "Connected to MinusPod.",
                        }
                        .into()
                    }
                    Ok(Err(error)) => {
                        panel.status = None;
                        error.to_string()
                    }
                    Err(_) => {
                        panel.status = None;
                        "Server request interrupted.".into()
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }
}
pub(super) fn render(view: &AppView, cx: &mut Context<AppView>) -> Div {
    let panel = &view.servers;
    let busy = panel.busy;
    let importing = view.podcast_stop.is_some();
    let button = |id: &'static str, text: &'static str, action: Action, disabled: bool| {
        theme::pill(
            Button::new(id)
                .label(text)
                .on_click(cx.listener(move |v, _, window, cx| {
                    v.server_action(action, cx);
                    if matches!(action, Action::Save) {
                        v.servers
                            .token
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                })),
            if matches!(action, Action::Apply | Action::Save) {
                Look::Primary
            } else {
                Look::Outline
            },
            Height::Small,
            busy || disabled,
            cx,
        )
    };
    let mut actions = div()
        .flex()
        .flex_wrap()
        .gap(px(8.))
        .child(button(
            "save-server",
            "Test & save",
            Action::Save,
            importing,
        ))
        .child(button(
            "refresh-server",
            "Refresh",
            Action::Refresh,
            !crate::podcast::minuspod::configured(),
        ));
    if cfg!(target_os = "linux")
        && panel.url.read(cx).value().trim_end_matches('/') == "http://127.0.0.1:18271"
    {
        actions = actions.child(button(
            "restart-tunnel",
            "Restart tunnel",
            Action::Restart,
            importing,
        ));
    }
    let mut card = theme::card()
        .child(theme::heading("Server services", 19.))
        .child(cloud::settings(view, cx))
        .child(theme::meta(
            "Audiobook job server · tts-audiobook-tool + Reader",
        ))
        .child(theme::small_field(Input::new(&panel.book_url)).disabled(panel.testing_books))
        .child(theme::meta("Token · leave blank to keep the saved token"))
        .child(theme::small_field(Input::new(&panel.book_token)).disabled(panel.testing_books))
        .child(theme::pill(
            Button::new("save-tts")
                .label("Test & save audiobook server")
                .on_click(cx.listener(|v, _, window, cx| {
                    let panel = &mut v.servers;
                    let url = panel.book_url.read(cx).value().to_string();
                    let token = panel.book_token.read(cx).value().to_string();
                    panel
                        .book_token
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    panel.testing_books = true;
                    panel.book_status = "Checking connection…".into();
                    let task = v
                        .runtime
                        .spawn(crate::podcast::audiobooks::save(url, token));
                    cx.spawn(async move |weak, cx| {
                        let result = task.await;
                        let _ = weak.update(cx, |view, cx| {
                            view.servers.testing_books = false;
                            view.servers.book_status = match result {
                                Ok(Ok(())) => {
                                    "Connected. TXT and EPUB imports will be converted to M4B."
                                        .into()
                                }
                                Ok(Err(e)) => e.to_string(),
                                Err(_) => "Connection interrupted".into(),
                            };
                            cx.notify();
                        });
                    })
                    .detach();
                    cx.notify();
                })),
            Look::Primary,
            Height::Small,
            panel.testing_books,
            cx,
        ))
        .children((!panel.book_status.is_empty()).then(|| theme::note(panel.book_status.clone())))
        .child(theme::meta("MinusPod server URL"))
        .child(theme::small_field(Input::new(&panel.url)).disabled(busy))
        .child(theme::meta(
            "API token · leave blank to keep the saved token",
        ))
        .child(theme::small_field(Input::new(&panel.token)).disabled(busy))
        .child(actions);
    if !panel.message.is_empty() {
        card = card.child(theme::note(panel.message.clone()));
    }
    if let Some(status) = &panel.status {
        let provider = if status.provider == "none" {
            "No LLM"
        } else {
            &status.provider
        };
        let url = format!("{}/settings", status.url);
        card = card
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(theme::meta(format!("Detection · {provider}")))
                    .child(theme::pill(
                        Button::new("open-minuspod")
                            .label("MinusPod settings ↗")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if webbrowser::open(&url).is_err() {
                                    v.warn("Could not open MinusPod settings.".into(), cx);
                                }
                            })),
                        Look::Outline,
                        Height::Small,
                        false,
                        cx,
                    )),
            )
            .child(theme::heading("AdSieve", 17.))
            .child(theme::note("Changes apply to every feed on this server."));
        let settings = &status.community;
        if settings.consent.as_deref() == Some("contribute") {
            return card.child(theme::note(
                "Pattern contributions are enabled. Manage sharing in MinusPod settings.",
            ));
        }
        let receive = settings.consent.as_deref() == Some("receive");
        for (id, text, checked) in [
            ("receive", "Receive patterns", receive),
            (
                "matching",
                "Use community patterns when removing ads",
                settings.community_patterns_matching_enabled,
            ),
            (
                "weekly",
                "Sync weekly instead of daily",
                settings.frequency == "weekly",
            ),
        ] {
            card = card.child(
                Checkbox::new(id)
                    .label(text)
                    .checked(checked)
                    .disabled(busy)
                    .on_click(cx.listener(move |v, checked, _, cx| {
                        if let Some(status) = &mut v.servers.status {
                            let s = &mut status.community;
                            match id {
                                "receive" => {
                                    s.consent =
                                        Some(if *checked { "receive" } else { "neither" }.into())
                                }
                                "matching" => s.community_patterns_matching_enabled = *checked,
                                _ => s.frequency = if *checked { "weekly" } else { "daily" }.into(),
                            }
                            v.servers.dirty = true;
                            v.servers.message = "Unsaved AdSieve changes.".into();
                            cx.notify();
                        }
                    })),
            );
        }
        card = card.child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .child(button(
                    "apply-adsieve",
                    "Apply",
                    Action::Apply,
                    importing || !panel.dirty,
                ))
                .child(button(
                    "sync-adsieve",
                    "Sync now",
                    Action::Sync,
                    !receive || panel.dirty,
                )),
        );
        if let Some(last) = &settings.last_success_at {
            card = card.child(theme::meta(format!("Last successful sync · {last}")));
        }
    }
    card
}
