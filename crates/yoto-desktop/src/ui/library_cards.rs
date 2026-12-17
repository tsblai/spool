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
    synced: bool,
}
impl Card {
    pub(super) fn new(
        m: &MediaItem,
        names: &BTreeMap<String, String>,
        synced_books: &std::collections::BTreeSet<String>,
    ) -> Self {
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
            synced: synced_books.contains(&key),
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
    fn confirm_delete_book(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.podcast_stop.is_some()
            && (self.rescan_book.as_deref() == Some(key) || self.rescan_book.is_none())
        {
            self.warn(
                "Finish or stop the import before deleting a book.".into(),
                cx,
            );
            return;
        }
        let Some(row) = self.search_index.iter().find(|r| r.card.key == key) else {
            return;
        };
        let title = row.card.title.clone();
        // Include tracks hidden by search, independently of the checkbox selection.
        let media: Vec<_> = self
            .snapshot
            .media
            .iter()
            .filter(|m| m.library_key() == key)
            .map(|m| m.id)
            .collect();
        let count = media.len();
        let files = if count == 1 {
            label("1 file", "1 fichier").to_owned()
        } else {
            format!("{count} {}", label("files", "fichiers"))
        };
        let message = if crate::i18n::language() == crate::i18n::Language::French {
            format!(
                "Supprimer définitivement {files} de cet ordinateur et retirer les pistes des playlists locales. Votre compte Yoto restera inchangé."
            )
        } else {
            format!(
                "This permanently deletes {files} from this computer and removes their tracks from local playlists. Your Yoto account stays unchanged."
            )
        };
        let owner = cx.entity().downgrade();
        let key = key.to_owned();
        confirm_destructive(
            window,
            cx,
            tr!("Supprimer « {title} » ?", title = title),
            message,
            tr!("Supprimer"),
            move |_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    v.send(
                        Command::DeleteBook {
                            key: key.clone(),
                            media: media.clone(),
                        },
                        cx,
                    )
                });
            },
        );
    }
    pub(super) fn browse(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        if key.as_deref().is_some_and(|k| k.starts_with("album:")) {
            self.sort = CatalogueSort::DiscTrack;
        } else if key
            .as_deref()
            .is_some_and(|k| k.starts_with("podcast:") || self.snapshot.archives.contains_key(k))
        {
            self.sort = CatalogueSort::EpisodeOrder;
        } else if matches!(
            self.sort,
            CatalogueSort::DiscTrack | CatalogueSort::EpisodeOrder
        ) {
            self.sort = CatalogueSort::Title;
        }
        self.library_card = key;
        self.filter_library(cx);
        self.book_title_click = None;
        self.selected_media = None;
        cx.notify();
    }
    pub(super) fn visible_tracks(&self) -> Vec<usize> {
        self.library_rows
            .iter()
            .copied()
            .filter(|i| {
                self.library_card
                    .as_ref()
                    .is_none_or(|key| *key == self.search_index[*i].card.key)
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
                    let title_key = key.clone();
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
                                .child(
                                    theme::heading(card.title.clone(), 14.25)
                                        .w_full()
                                        .id(element_id("book-name", &card.key))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|v, _, _, _| v.book_title_click = None),
                                        )
                                        .on_click(cx.listener(
                                            move |v, event: &ClickEvent, window, cx| {
                                                cx.stop_propagation();
                                                if event.click_count() == 2 {
                                                    Edit::Book(title_key.clone())
                                                        .open(v, window, cx);
                                                } else if event.click_count() == 1 {
                                                    // Only a title click waits for GPUI Linux's double-click interval.
                                                    let target = title_key.clone();
                                                    v.book_title_click =
                                                        Some(cx.spawn(async move |weak, cx| {
                                                            cx.background_executor()
                                                                .timer(Duration::from_millis(400))
                                                                .await;
                                                            let _ = weak.update(cx, |v, cx| {
                                                                if v.route == Route::Library
                                                                    && v.library_card.is_none()
                                                                    && v.search_index.iter().any(
                                                                        |r| r.card.key == target,
                                                                    )
                                                                {
                                                                    v.browse(Some(target), cx);
                                                                }
                                                            });
                                                        }));
                                                }
                                            },
                                        )),
                                )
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
                        .child(
                            div()
                                .relative()
                                .flex_shrink_0()
                                .child(if let Some(m) = icon {
                                    view.media_icon_tile(m.id, m.icon.as_ref(), 64., 14., cx)
                                } else {
                                    theme::thumbnail(&card.key, 64., 14.)
                                })
                                .when(card.synced, |tile| {
                                    tile.child(
                                        div()
                                            .absolute()
                                            .right(px(-4.))
                                            .bottom(px(-4.))
                                            .rounded_full()
                                            .bg(theme::c(theme::SURFACE))
                                            .p(px(2.))
                                            .id(element_id("book-synced", &card.key))
                                            .tooltip(|window, cx| {
                                                gpui_kit::component::tooltip::Tooltip::new(label(
                                                    "Synced to Yoto",
                                                    "Synchronisé avec Yoto",
                                                ))
                                                .build(window, cx)
                                            })
                                            .child(theme::done_mark(18.)),
                                    )
                                }),
                        )
                        .context_menu(edit_menu(Edit::Author(card.key.clone()), cx))
                })),
        )
        .into_any_element()
}
pub(super) fn nav(view: &AppView, cx: &mut Context<AppView>) -> AnyElement {
    let mut row = div().flex().items_center().gap(px(10.)).flex_wrap();
    if view.library_card.is_some() {
        row = row.child(theme::round(
            Button::new("show-cards")
                .icon(IconName::ChevronLeft)
                .tooltip(label("Back to library", "Retour à la bibliothèque"))
                .accessibility_label(label("Back to library", "Retour à la bibliothèque"))
                .on_click(cx.listener(|v, _, _, cx| v.browse(None, cx))),
            Look::Ghost,
            32.,
            false,
            cx,
        ));
    }
    if let Some(key) = &view.library_card
        && let Some(card) = view
            .search_index
            .iter()
            .find(|r| r.card.key == *key)
            .map(|r| &r.card)
    {
        let key = key.clone();
        if key.starts_with("podcast:") || key.starts_with("archive:") {
            let target = key.clone();
            let running = view.rescan_book.as_ref() == Some(&key) && view.podcast_stop.is_some();
            row = row.child(theme::pill(
                Button::new("rescan-book")
                    .label(if running { "Stop rescan" } else { "Rescan" })
                    .on_click(cx.listener(move |v, _, window, cx| {
                        if running {
                            v.stop_import(cx);
                        } else {
                            v.rescan_book_source(target.clone(), window, cx);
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
        let title_key = key.clone();
        row = row
            .child(
                theme::heading(card.title.clone(), 20.)
                    .id("open-book-title")
                    .truncate()
                    .min_w_0()
                    .flex_1()
                    .on_click(cx.listener(move |v, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            Edit::Book(title_key.clone()).open(v, window, cx);
                        }
                    }))
                    .context_menu(edit_menu(Edit::Author(key.clone()), cx)),
            )
            .children(compress_button(view, card, cx))
            .child(theme::pill(
                Button::new("sync-book")
                    .label("Sync to Yoto")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let Some(account) = v.snapshot.active_account.clone() else {
                            v.warn(
                                "Connect your Yoto account first, then return to this book.".into(),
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
                            let Some(recipe) = library::default_recipe(&v.snapshot, item) else {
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
            ));
    }
    row.into_any_element()
}

fn compress_button(view: &AppView, card: &Card, cx: &mut Context<AppView>) -> Option<Button> {
    let originals: Vec<_> = view
        .search_index
        .iter()
        .filter(|row| row.card.key == card.key)
        .map(|row| &view.snapshot.media[row.index])
        .filter(|m| m.can_compress())
        .map(|m| (m.id, m.original))
        .collect();
    if originals.is_empty() {
        return None;
    }
    let key = card.key.clone();
    let title = card.title.clone();
    let busy = view.compressing_book.as_ref() == Some(&key);
    let compress = label("Compress", "Compresser");
    let count = originals.len();
    let noun = if count == 1 { "file" } else { "files" };
    let warning = if crate::i18n::language() == crate::i18n::Language::French {
        format!(
            "La compression réduit définitivement la qualité audio. Spool remplacera les fichiers sans perte du livre « {title} » ({count}), même ceux masqués par la recherche, par des fichiers M4A (AAC, environ 128 kbit/s). Cette action est irréversible."
        )
    } else {
        format!(
            "This will permanently reduce audio quality. Spool will replace {count} lossless {noun} across “{title}”, including any hidden by search, with M4A audio (AAC, about 128 kbps). You can’t undo this."
        )
    };
    let button = Button::new("compress-book")
        .label(if busy {
            label("Compressing…", "Compression…")
        } else {
            compress
        })
        .tooltip(label(
            "Convert lossless audio to 128 kbps M4A",
            "Convertir les fichiers sans perte en M4A à 128 kbit/s",
        ))
        .on_click(cx.listener(move |_, _, window, cx| {
            let owner = cx.entity().downgrade();
            let key = key.clone();
            let originals = originals.clone();
            confirm_destructive(
                window,
                cx,
                label(
                    "Compress lossless audio?",
                    "Compresser les fichiers sans perte ?",
                ),
                warning.clone(),
                compress,
                move |_, cx| {
                    let _ = owner.update(cx, |v, cx| {
                        v.send(
                            Command::CompressBook {
                                key: key.clone(),
                                originals: originals.clone(),
                            },
                            cx,
                        );
                    });
                },
            );
        }));
    Some(theme::pill(
        button,
        Look::Outline,
        Height::Small,
        view.compressing_book.is_some(),
        cx,
    ))
}

pub(super) fn book_actions(view: &AppView, cx: &mut Context<AppView>) -> impl IntoElement + use<> {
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
        Look::OnDark,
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
        Look::OnDark,
        Height::Small,
        false,
        cx,
    );
    div()
        .flex()
        .flex_wrap()
        .gap(px(8.))
        .child(add)
        .child(create)
}

#[derive(Clone)]
pub(super) enum Edit {
    Book(String),
    Author(String),
    File(MediaId),
}

pub(super) fn edit_menu(
    target: Edit,
    cx: &Context<AppView>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
    let owner = cx.entity().downgrade();
    move |menu, _, _| {
        let item = |edit: Edit| {
            let owner = owner.clone();
            PopupMenuItem::new(edit.label()).on_click(move |_, window, cx| {
                let _ = owner.update(cx, |v, cx| edit.open(v, window, cx));
            })
        };
        if let Edit::Author(key) = &target {
            let key = key.clone();
            let view = owner.clone();
            menu.item(item(Edit::Book(key.clone())))
                .item(item(target.clone()))
                .separator()
                .item(
                    PopupMenuItem::new(tr!("Supprimer")).on_click(move |_, window, cx| {
                        let _ = view.update(cx, |v, cx| v.confirm_delete_book(&key, window, cx));
                    }),
                )
        } else {
            menu.item(item(target.clone()))
        }
    }
}

impl Edit {
    fn label(&self) -> &'static str {
        match self {
            Self::Book(_) => label("Rename", "Renommer"),
            Self::Author(_) => label("Change author", "Modifier l’auteur"),
            Self::File(_) => label("Rename file", "Renommer le fichier"),
        }
    }
    fn open(&self, v: &mut AppView, window: &mut Window, cx: &mut Context<AppView>) {
        v.book_title_click = None;
        let action = self.label();
        let target = self;
        let initial = match target {
            Edit::Book(key) => v
                .search_index
                .iter()
                .find(|r| &r.card.key == key)
                .map(|r| r.card.title.clone()),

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
                                Edit::Book(key) => {
                                    if let Err(error) = Rules::title(&text) {
                                        v.report_error(error, cx);
                                        return;
                                    }
                                    Command::RenameLibraryCard {
                                        key: key.clone(),
                                        title: text,
                                    }
                                }
                                Edit::Author(key) => Command::SetBookAuthor {
                                    key: key.clone(),
                                    author: text,
                                },
                                Edit::File(id) => {
                                    let Some(m) = v.snapshot.media.iter().find(|m| m.id == *id)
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
    }
}
