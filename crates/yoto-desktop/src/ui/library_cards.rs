use super::*;
use gpui_kit::component::{
    WindowExt,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
};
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
        let (_, name, artist, category) = m.library_group();
        let key = m.library_key();
        let title = names.get(&key).cloned().unwrap_or_else(|| {
            if name.is_empty() {
                label("Other audio", "Autres audios").to_string()
            } else {
                name.to_owned()
            }
        });
        let subtitle = names
            .get(&book_author_key(&key))
            .cloned()
            .unwrap_or_else(|| artist.to_owned());
        Self {
            key,
            title,
            subtitle,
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
        if key.as_deref().is_some_and(|k| k.starts_with("album:")) {
            self.sort = CatalogueSort::DiscTrack;
        } else if key.as_deref().is_some_and(|k| k.starts_with("podcast:")) {
            self.sort = CatalogueSort::EpisodeOrder;
        } else if matches!(
            self.sort,
            CatalogueSort::DiscTrack | CatalogueSort::EpisodeOrder
        ) {
            self.sort = CatalogueSort::Title;
        }
        self.library_card = key;
        self.filter_library(cx);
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
                        .w(px(268.))
                        .min_h(px(108.))
                        .p(px(14.))
                        .flex_row()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |style| style.bg(theme::c(family.soft)))
                        .on_click(cx.listener(move |v, _, _, cx| v.browse(Some(key.clone()), cx)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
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
                                        .flex_wrap()
                                        .gap_x(px(8.))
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
                        .child(div().flex_shrink_0().child(if let Some(m) = icon {
                            view.media_icon_tile(m.id, m.icon.as_ref(), 64., 14., cx)
                        } else {
                            theme::thumbnail(&card.key, 64., 14.)
                        }))
                        .context_menu(edit_menu(Edit::Author(card.key.clone()), cx))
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
            if key.starts_with("podcast:") {
                let target = key.clone();
                let running =
                    view.rescan_book.as_ref() == Some(&key) && view.podcast_stop.is_some();
                row = row.child(theme::pill(
                    Button::new("rescan-podcast")
                        .label(if running { "Stop rescan" } else { "Rescan" })
                        .on_click(cx.listener(move |v, _, window, cx| {
                            if running {
                                if let Some(stop) = &v.podcast_stop {
                                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                            } else {
                                v.rescan_podcast(target.clone(), window, cx);
                            }
                        })),
                    Look::Outline,
                    Height::Small,
                    !running && view.podcast_stop.is_some(),
                    cx,
                ));
            }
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
                            // Sync the entire book independently of search or temporary view sorting.
                            let mut media = vec![];
                            let mut items: Vec<_> = v
                                .search_index
                                .iter()
                                .filter(|r| r.card.key == sync_key)
                                .map(|r| &v.snapshot.media[r.index])
                                .collect();
                            library::order_book(&v.snapshot, &mut items);
                            for item in items {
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
    if !view.selected_media_set.is_empty() || view.selected_media.is_some() {
        row = row.child(book_actions(view, cx));
    }
    row.into_any_element()
}

fn book_actions(view: &AppView, cx: &mut Context<AppView>) -> impl IntoElement + use<> {
    use gpui_kit::component::{
        WindowExt,
        menu::{DropdownMenu, PopupMenuItem},
    };
    let batch: Vec<_> = if view.selected_media_set.is_empty() {
        view.selected_media.into_iter().collect()
    } else {
        view.selected_media_set.iter().copied().collect()
    };
    let existing = batch.clone();
    let mut books = BTreeMap::new();
    for row in view.search_index.iter() {
        let c = &row.card;
        if c.key.starts_with("other:") && !view.snapshot.library_names.contains_key(&c.key) {
            continue;
        }
        let text = if c.subtitle.is_empty() {
            c.title.clone()
        } else {
            format!("{} · {}", c.title, c.subtitle)
        };
        books.insert((text.to_lowercase(), c.key.clone()), text);
    }
    let owner = cx.entity().downgrade();
    let add = theme::pill(
        Button::new("assign-book").label(label("Add to a book", "Ajouter à un livre")),
        Look::Outline,
        Height::Small,
        books.is_empty(),
        cx,
    )
    .dropdown_menu(move |mut menu, _, _| {
        for ((_, key), text) in &books {
            let owner = owner.clone();
            let media = existing.clone();
            let key = key.clone();
            menu = menu.item(PopupMenuItem::new(text.clone()).on_click(move |_, _, cx| {
                let _ = owner.update(cx, |v, cx| {
                    v.send(
                        Command::AssignBook {
                            media: media.clone(),
                            key: Some(key.clone()),
                            title: String::new(),
                        },
                        cx,
                    )
                });
            }));
        }
        menu
    });
    let create = theme::pill(
        Button::new("create-book")
            .label(label("Create new book", "Créer un livre"))
            .on_click(cx.listener(move |_, _, window, cx| {
                let field = cx.new(|cx| {
                    InputState::new(window, cx).placeholder(label("Book title", "Titre du livre"))
                });
                let owner = cx.entity().downgrade();
                let media = batch.clone();
                window.open_dialog(cx, move |dialog, _, cx| {
                    let input = field.clone();
                    let owner = owner.clone();
                    let ids = media.clone();
                    let save = theme::pill(
                        Button::new("save-new-book")
                            .label(label("Create new book", "Créer un livre"))
                            .on_click(move |_, window, cx| {
                                let title = input.read(cx).value().trim().to_owned();
                                if let Err(error) = Rules::title(&title) {
                                    let _ = owner.update(cx, |v, cx| v.report_error(error, cx));
                                    window.close_dialog(cx);
                                    return;
                                }
                                let _ = owner.update(cx, |v, cx| {
                                    v.send(
                                        Command::AssignBook {
                                            media: ids.clone(),
                                            key: None,
                                            title,
                                        },
                                        cx,
                                    )
                                });
                                window.close_dialog(cx);
                            }),
                        Look::Primary,
                        Height::Medium,
                        false,
                        cx,
                    );
                    dialog
                        .title(label("Create new book", "Créer un livre"))
                        .w(px(440.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(14.))
                                .child(theme::note(if media.len() == 1 {
                                    "Move one file and update its Album tag.".to_owned()
                                } else {
                                    format!(
                                        "Move {} files and update their Album tags.",
                                        media.len()
                                    )
                                }))
                                .child(theme::field(Input::new(&field)))
                                .child(save),
                        )
                });
            })),
        Look::Primary,
        Height::Small,
        false,
        cx,
    );
    div().flex().gap(px(8.)).child(add).child(create)
}

#[derive(Clone)]
pub(super) enum Edit {
    Author(String),
    File(MediaId),
}

pub(super) fn edit_menu(
    target: Edit,
    cx: &Context<AppView>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
    let owner = cx.entity().downgrade();
    let action = match target {
        Edit::Author(_) => label("Change author", "Modifier l’auteur"),
        Edit::File(_) => label("Rename file", "Renommer le fichier"),
    };
    move |menu, _, _| {
        let owner = owner.clone();
        let target = target.clone();
        menu.item(PopupMenuItem::new(action).on_click(move |_, window, cx| {
            let _ = owner.update(cx, |v, cx| {
                let initial = match &target {
                    Edit::Author(key) => v
                        .search_index
                        .iter()
                        .find(|r| &r.card.key == key)
                        .map(|r| r.card.subtitle.clone()),
                    Edit::File(id) => v
                        .snapshot
                        .media
                        .iter()
                        .find(|m| m.id == *id)
                        .map(|m| m.title.clone()),
                };
                let Some(initial) = initial else { return };
                let field = cx.new(|cx| InputState::new(window, cx).default_value(initial));
                let target = target.clone();
                let owner = cx.entity().downgrade();
                window.open_dialog(cx, move |dialog, _, cx| {
                    let input = field.clone();
                    let owner = owner.clone();
                    let edit = target.clone();
                    let save = theme::pill(
                        Button::new("save-library-edit")
                            .label(label("Save", "Enregistrer"))
                            .on_click(move |_, window, cx| {
                                let text = input.read(cx).value().trim().to_owned();
                                let _ = owner.update(cx, |v, cx| {
                                    let command = match &edit {
                                        Edit::Author(key) => Command::SetBookAuthor {
                                            key: key.clone(),
                                            author: text,
                                        },
                                        Edit::File(id) => {
                                            let Some(m) =
                                                v.snapshot.media.iter().find(|m| m.id == *id)
                                            else {
                                                return;
                                            };
                                            Command::UpdateMedia {
                                                media: *id,
                                                metadata: MediaMetadata {
                                                    title: text,
                                                    author: m.author.clone(),
                                                    tags: m.tags.clone(),
                                                },
                                            }
                                        }
                                    };
                                    v.send(command, cx);
                                });
                                window.close_dialog(cx);
                            }),
                        Look::Primary,
                        Height::Medium,
                        false,
                        cx,
                    );
                    dialog.title(action).w(px(440.)).child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .child(theme::field(Input::new(&field)))
                            .when(matches!(target, Edit::Author(_)), |d| {
                                d.child(theme::note(
                                    label(
                                        "Clear to restore the original author.",
                                        "Effacez pour restaurer l’auteur d’origine.",
                                    )
                                    .to_owned(),
                                ))
                            })
                            .child(save),
                    )
                });
            });
        }))
    }
}
