use super::*;
use gpui_kit::prelude::FluentBuilder;
use theme::{Height, Look};
fn label(en: &'static str, fr: &'static str) -> &'static str {
    if crate::i18n::language() == crate::i18n::Language::French {
        fr
    } else {
        en
    }
}
#[derive(Clone)]
pub(super) struct Card {
    pub(super) key: String,
    title: String,
    subtitle: String,
    kind: &'static str,
}
impl Card {
    pub(super) fn new(m: &MediaItem, names: &BTreeMap<String, String>) -> Self {
        let Provenance::LocalFile { name: source } = &m.provenance;
        let (kind, name, artist, category) = if source.starts_with("archive-")
            && source.ends_with(".audio")
            && !m.author.is_empty()
        {
            ("archive", m.author.trim(), "", "Internet Archive")
        } else if source.starts_with("vault-") && source.ends_with(".audio") && !m.author.is_empty()
        {
            ("vault", m.author.trim(), "", "AudioVault")
        } else if m.podcast() && !m.author.trim().is_empty() {
            ("podcast", m.author.trim(), "", "Podcast")
        } else if let Some(album) = m.album.as_ref().filter(|a| !a.name.trim().is_empty()) {
            ("album", album.name.trim(), album.artist.trim(), "Album")
        } else {
            ("other", "", "", "Audio")
        };
        let normalize = |s: &str| {
            s.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        };
        let name_key = normalize(name);
        let key = format!("{kind}:{}:{name_key}{}", name_key.len(), normalize(artist));
        let title = names.get(&key).cloned().unwrap_or_else(|| {
            if name.is_empty() {
                label("Other audio", "Autres audios").to_string()
            } else {
                name.to_owned()
            }
        });
        Self {
            key,
            title,
            subtitle: artist.to_owned(),
            kind: category,
        }
    }
    pub(super) fn search(&self, m: &MediaItem) -> String {
        format!(
            "{} {} {} {} {} {}",
            self.title,
            self.subtitle,
            m.album.as_ref().map_or("", |a| a.name.as_str()),
            m.title,
            m.author,
            m.tags.join(" ")
        )
        .to_lowercase()
    }
}
impl AppView {
    fn browse(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        self.library_card = key;
        self.card_input = None;
        if let Some(id) = self.selected_media.take() {
            if let Some(panel) = self.trims.get(&id) {
                panel.update(cx, |p, cx| p.set_active(false, cx));
            }
            self.send(Command::StopPreview, cx);
        }
        cx.notify();
    }
    pub(super) fn visible_tracks(&self) -> Vec<usize> {
        self.library_rows
            .iter()
            .copied()
            .filter(|i| {
                self.library_card
                    .as_ref()
                    .is_none_or(|key| key.is_empty() || *key == self.search_index[*i].card.key)
            })
            .collect()
    }
}
pub(super) fn grid(view: &AppView, cx: &mut Context<AppView>) -> AnyElement {
    let mut groups = BTreeMap::new();
    for i in &view.library_rows {
        let row = &view.search_index[*i];
        let group = groups
            .entry(&row.card.key)
            .or_insert((&row.card, 0usize, 0.0, None));
        let media = &view.snapshot.media[*i];
        if group.3.is_none() && media.icon.is_some() {
            group.3 = Some(media);
        }
        group.1 += 1;
        group.2 += row.duration.seconds();
    }
    let mut groups = groups.into_values().collect::<Vec<_>>();
    groups.sort_by_cached_key(|(card, _, _, _)| card.title.to_lowercase());
    div()
        .id("library-cards")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(16.))
                .pb(px(24.))
                .children(groups.into_iter().map(|(card, count, seconds, icon)| {
                    let key = card.key.clone();
                    let family = theme::family_for(&key);
                    theme::card()
                        .id(element_id("library-card", &key))
                        .w(px(238.))
                        .min_h(px(188.))
                        .justify_between()
                        .cursor_pointer()
                        .hover(move |style| style.bg(theme::c(family.soft)))
                        .on_click(cx.listener(move |v, _, _, cx| v.browse(Some(key.clone()), cx)))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(theme::heading(card.title.clone(), 14.25).w_full())
                                .when(!card.subtitle.is_empty(), |d| {
                                    d.child(
                                        theme::meta(card.subtitle.clone())
                                            .text_size(px(10.))
                                            .w_full(),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(theme::heading(card.kind, 11.5))
                                        .child(
                                            theme::meta(format!(
                                                "{count} • {}",
                                                duration_text(seconds)
                                            ))
                                            .text_size(px(10.)),
                                        ),
                                ),
                        )
                        .child(div().flex().justify_center().child(if let Some(m) = icon {
                            view.media_icon_tile(m.id, m.icon.as_ref(), 72., 16., cx)
                        } else {
                            theme::thumbnail(&card.key, 72., 16.)
                        }))
                })),
        )
        .into_any_element()
}
pub(super) fn nav(view: &AppView, cx: &mut Context<AppView>) -> AnyElement {
    let mut row = div().flex().items_center().gap(px(10.)).flex_wrap();
    let cards = view.library_card.is_none();
    row = row
        .child(theme::segment(
            Button::new("show-cards")
                .label(label("Books", "Livres"))
                .on_click(cx.listener(|v, _, _, cx| v.browse(None, cx))),
            cards,
            Height::Small,
            cx,
        ))
        .child(theme::segment(
            Button::new("show-all")
                .label(label("Files", "Fichiers"))
                .on_click(cx.listener(|v, _, _, cx| v.browse(Some(String::new()), cx))),
            view.library_card.as_deref() == Some(""),
            Height::Small,
            cx,
        ));
    if let Some(key) = &view.library_card
        && let Some(card) = view
            .search_index
            .iter()
            .find(|r| r.card.key == *key)
            .map(|r| &r.card)
    {
        let key = key.clone();
        if let Some(input) = &view.card_input {
            row = row
                .child(theme::field(Input::new(input)).flex_1().min_w(px(150.)))
                .child(theme::pill(
                    Button::new("save-card")
                        .label(label("Save", "Enregistrer"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let Some(input) = &v.card_input else { return };
                            let title = input.read(cx).value().to_string();
                            if let Err(error) = Rules::title(title.trim()) {
                                v.report_error(error, cx);
                                return;
                            }
                            v.send(
                                Command::RenameLibraryCard {
                                    key: key.clone(),
                                    title,
                                },
                                cx,
                            );
                            v.card_input = None;
                            cx.notify();
                        })),
                    Look::Primary,
                    Height::Small,
                    false,
                    cx,
                ))
                .child(theme::pill(
                    Button::new("cancel-card")
                        .label(label("Cancel", "Annuler"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.card_input = None;
                            cx.notify();
                        })),
                    Look::Ghost,
                    Height::Small,
                    false,
                    cx,
                ));
        } else {
            let sync_key = key.clone();
            let sync_title = card.title.clone();
            let title = card.title.clone();
            row = row
                .child(
                    theme::heading(title.clone(), 20.)
                        .truncate()
                        .min_w_0()
                        .flex_1(),
                )
                .child(theme::pill(
                    Button::new("sync-book")
                        .label("Sync to Yoto")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let Some(account) = v.snapshot.active_account.clone() else {
                                v.warn(
                                    "Connect your Yoto account first, then return to this book."
                                        .into(),
                                    cx,
                                );
                                v.navigate(Route::Account, cx);
                                return;
                            };
                            // Use the complete book in import order, independent of search and visible rows.
                            let mut media = vec![];
                            for r in v.search_index.iter().filter(|r| r.card.key == sync_key) {
                                let item = &v.snapshot.media[r.index];
                                let Some(recipe) = library::default_recipe(&v.snapshot, item)
                                else {
                                    v.warn("Wait for all files to finish importing.".into(), cx);
                                    return;
                                };
                                media.push((item.id, recipe));
                            }
                            v.send(
                                Command::SyncBook {
                                    account,
                                    key: sync_key.clone(),
                                    title: sync_title.clone(),
                                    media,
                                },
                                cx,
                            );
                        })),
                    Look::Primary,
                    Height::Small,
                    false,
                    cx,
                ))
                .child(theme::pill(
                    Button::new("rename-card")
                        .label(label("Rename", "Renommer"))
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.card_input = Some(cx.new(|cx| {
                                InputState::new(window, cx).default_value(title.clone())
                            }));
                            cx.notify();
                        })),
                    Look::Outline,
                    Height::Small,
                    false,
                    cx,
                ));
            if view.snapshot.library_names.contains_key(&key) {
                row = row.child(theme::pill(
                    Button::new("reset-card")
                        .label(label("Restore name", "Nom d’origine"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.send(
                                Command::RenameLibraryCard {
                                    key: key.clone(),
                                    title: String::new(),
                                },
                                cx,
                            )
                        })),
                    Look::Ghost,
                    Height::Small,
                    false,
                    cx,
                ));
            }
        }
    }
    row.into_any_element()
}
