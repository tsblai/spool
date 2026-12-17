use super::*;
use crate::podcast::pending::Pending;
use gpui_kit::component::WindowExt;
use gpui_kit::component::spinner::Spinner;
use yoto_infra::service::ConflictChoice;
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ImportTab {
    Podcast,
    YouTube,
    Archive,
    Vault,
}
impl AppView {
    /// Remove finished activities from the list. An older page is a copy taken when it
    /// was opened, so it is updated here as well.
    fn dismiss_jobs(&mut self, ids: Vec<JobId>, cx: &mut Context<Self>) {
        if let Some(page) = self.job_page.as_mut() {
            for job in Arc::make_mut(page).iter_mut() {
                if ids.contains(&job.id) {
                    job.dismissed = true;
                }
            }
        }
        self.send(Command::DismissJobs(ids), cx);
        cx.notify();
    }
}
pub fn render(view: &mut AppView, _: &mut Window, cx: &mut Context<AppView>) -> AnyElement {
    let drop_zone = {
        use gpui_kit::component::button::{ButtonCustomVariant, ButtonRounded};
        Button::new("imports-add-file")
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(theme::c(theme::SAND))
                    .hover(theme::c(theme::CREAM))
                    .active(theme::c(theme::SAND)),
            )
            .accessibility_label("Add audio or books from this computer")
            .bg(theme::c(theme::SAND))
            .rounded(ButtonRounded::Size(px(22.)))
            .border_2()
            .border_dashed()
            .border_color(theme::c(theme::BOX_BORDER))
            .w_full()
            .h_auto()
            .min_h(px(170.))
            .p(px(16.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .size(px(44.))
                            .rounded_full()
                            .bg(theme::c(theme::SURFACE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                gpui_kit::component::Icon::new(IconName::Upload)
                                    .size(px(20.))
                                    .text_color(theme::c(theme::PEACH.icon)),
                            ),
                    )
                    .child(theme::heading("Add audio, card.json, TXT or EPUB", 17.))
                    .child(
                        theme::meta(tr!("ou déposez des fichiers ou dossiers ici"))
                            .text_size(px(14.)),
                    ),
            )
            .on_click(cx.listener(|v, _, _, cx| v.add_files(cx)))
    };
    let main = div()
        .id("imports-content")
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scroll()
        .py(px(24.))
        .px(px(28.))
        .flex()
        .flex_col()
        .gap(px(18.))
        .child(theme::screen_header(
            tr!("Importer de l’audio"),
            "Files, podcasts, YouTube, Internet Archive and AudioVault",
        ))
        .child(drop_zone)
        .child(theme::meta(
            "TXT and EPUB files are sent to the audiobook server configured in Settings.",
        ))
        .children(
            view.audiobooks
                .values()
                .map(|status| theme::note(status.clone())),
        )
        .child(
            div().flex().flex_wrap().gap(px(6.)).children(
                [
                    (ImportTab::Podcast, "Podcast"),
                    (ImportTab::YouTube, "YouTube"),
                    (ImportTab::Archive, "Internet Archive"),
                    (ImportTab::Vault, "AudioVault"),
                ]
                .map(|(tab, label)| {
                    theme::segment(
                        Button::new(label).label(label).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.import_tab = tab;
                                cx.notify();
                            },
                        )),
                        view.import_tab == tab,
                        theme::Height::Small,
                        cx,
                    )
                }),
            ),
        )
        .child(match view.import_tab {
            ImportTab::Podcast => view.podcast_panel(cx),
            ImportTab::YouTube => view.youtube_panel(cx),
            ImportTab::Archive => view.archive_panel(cx),
            ImportTab::Vault => view.vault_panel(cx),
        })
        .children(view.podcast_stop.as_ref().map(|_| {
            theme::pill(
                Button::new("stop-import")
                    .label(
                        if crate::i18n::language() == crate::i18n::Language::French {
                            "Arrêter"
                        } else {
                            "Stop import"
                        },
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.stop_import(cx);
                    })),
                theme::Look::Outline,
                theme::Height::Medium,
                false,
                cx,
            )
        }))
        .children(
            (!view.podcast_status.is_empty()).then(|| theme::note(view.podcast_status.clone())),
        )
        .child(view.podcast_lists(cx));
    div()
        .size_full()
        .flex()
        .child(main)
        .child(activity(view, cx))
        .into_any_element()
}

/// The right column: every import, preparation and sending, newest first.
fn activity(view: &AppView, cx: &mut Context<AppView>) -> AnyElement {
    use theme::{Height, Look};
    let page = view
        .job_page
        .as_ref()
        .map_or(&view.snapshot.jobs, |v| v.as_ref());
    let jobs: Vec<&Job> = page.iter().filter(|job| !job.dismissed).collect();
    let finished: Vec<JobId> = jobs
        .iter()
        .filter(|job| dismissable(&job.state))
        .map(|job| job.id)
        .collect();
    let mut aside = div()
        .w(px(380.))
        .flex_shrink_0()
        .h_full()
        .border_l_2()
        .border_color(theme::c(theme::DIVIDER))
        .flex()
        .flex_col()
        .child(
            div()
                .pt(px(24.))
                .px(px(22.))
                .pb(px(12.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(theme::heading(tr!("Activités"), 22.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .children((!jobs.is_empty()).then(|| {
                            theme::meta(format!(
                                "{}–{}",
                                view.job_offset + 1,
                                view.job_offset + jobs.len()
                            ))
                        }))
                        .children((finished.len() > 1).then(|| {
                            theme::pill(
                                Button::new("dismiss-finished-jobs")
                                    .label(tr!("Tout effacer"))
                                    .tooltip(tr!("Retirer de la liste les activités terminées"))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.dismiss_jobs(finished.clone(), cx)
                                    })),
                                Look::Ghost,
                                Height::Tiny,
                                false,
                                cx,
                            )
                        })),
                ),
        );
    if jobs.is_empty() {
        return aside
            .child(div().px(px(22.)).child(theme::note(tr!(
                "Vos imports apparaîtront ici, avec leur progression."
            ))))
            .into_any_element();
    }
    let mut list = div()
        .id("durable-job-list")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(22.))
        .pb(px(12.))
        .flex()
        .flex_col()
        .gap(px(12.));
    for job in jobs {
        list = list.child(job_card(view, job, cx));
    }
    aside = aside.child(list);
    if view.job_offset > 0 || page.len() >= 200 {
        aside = aside.child(
            div()
                .px(px(22.))
                .py(px(12.))
                .flex()
                .justify_between()
                .child(theme::pill(
                    Button::new("jobs-newer")
                        .label(tr!("Plus récentes"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.load_job_page(v.job_offset.saturating_sub(200), cx)
                        })),
                    Look::Soft(&theme::LIGHT_SAND),
                    Height::Small,
                    view.job_offset == 0,
                    cx,
                ))
                .child(theme::pill(
                    Button::new("jobs-older")
                        .label(tr!("Plus anciennes"))
                        .on_click(
                            cx.listener(|v, _, _, cx| v.load_job_page(v.job_offset + 200, cx)),
                        ),
                    Look::Soft(&theme::LIGHT_SAND),
                    Height::Small,
                    page.len() < 200,
                    cx,
                )),
        );
    }
    aside.into_any_element()
}
fn job_card(view: &AppView, job: &Job, cx: &mut Context<AppView>) -> AnyElement {
    use theme::{Height, Look};
    let id = job.id;
    let title = job_title(job, &view.snapshot);
    let family = match job.request {
        JobRequest::Publish { .. } => &theme::SKY,
        JobRequest::Import { .. } | JobRequest::Encode { .. } => &theme::BUTTER,
    };
    let details = theme::pill(
        Button::new(element_id("import-details", id))
            .label(tr!("Détails"))
            .on_click(cx.listener(move |v, _, window, cx| show_details(v, id, window, cx))),
        Look::Ghost,
        Height::Tiny,
        false,
        cx,
    );
    let spinner = || {
        Spinner::new()
            .color(theme::c(family.accent))
            .into_any_element()
    };
    let rose_mark = || {
        div()
            .size(px(26.))
            .flex_shrink_0()
            .rounded_full()
            .bg(theme::c(theme::ROSE.soft))
            .text_color(theme::c(theme::ROSE.ink))
            .font_weight(FontWeight::EXTRA_BOLD)
            .flex()
            .items_center()
            .justify_center()
            .child("!")
            .into_any_element()
    };
    let (mark, line, line_color, actions): (AnyElement, String, u32, Vec<AnyElement>) = match &job
        .state
    {
        JobState::Queued => (
            spinner(),
            tr!("En attente…").into(),
            family.ink,
            vec![
                theme::pill(
                    Button::new(element_id("cancel", id))
                        .label(tr!("Annuler"))
                        .on_click(cx.listener(move |v, _, _, cx| v.send(Command::Cancel(id), cx))),
                    Look::Outline,
                    Height::Tiny,
                    false,
                    cx,
                )
                .into_any_element(),
                details.into_any_element(),
            ],
        ),
        JobState::Running { phase } => (
            spinner(),
            match &job.request {
                JobRequest::Publish { snapshot, .. } => {
                    tr!(
                        "{phase} · « {title} »",
                        phase = phase_text(phase),
                        title = snapshot.title
                    )
                }
                JobRequest::Import { .. } | JobRequest::Encode { .. } => {
                    format!("{}…", phase_text(phase))
                }
            },
            family.ink,
            vec![
                theme::pill(
                    Button::new(element_id("cancel", id))
                        .label(tr!("Annuler"))
                        .on_click(cx.listener(move |v, _, _, cx| v.send(Command::Cancel(id), cx))),
                    Look::Outline,
                    Height::Tiny,
                    false,
                    cx,
                )
                .into_any_element(),
                details.into_any_element(),
            ],
        ),
        JobState::Failed { failure } | JobState::Retry { failure, .. } => (
            rose_mark(),
            if matches!(job.state, JobState::Retry { .. }) {
                format!(
                    "{} · {}",
                    wording::labels::job_state(&job.state),
                    failure_text(failure)
                )
            } else {
                failure_text(failure)
            },
            theme::MUTED,
            vec![
                theme::pill(
                    Button::new(element_id("retry", id))
                        .label(tr!("Réessayer"))
                        .on_click(cx.listener(move |v, _, _, cx| v.send(Command::Retry(id), cx))),
                    Look::Outline,
                    Height::Tiny,
                    false,
                    cx,
                )
                .into_any_element(),
                details.into_any_element(),
            ],
        ),
        JobState::WaitingForAuthentication => (
            rose_mark(),
            wording::labels::job_state(&job.state).into(),
            theme::MUTED,
            vec![
                theme::pill(
                    Button::new(element_id("connect-job", id))
                        .label(tr!("Se connecter"))
                        .on_click(cx.listener(|v, _, _, cx| v.send(Command::Connect, cx))),
                    Look::Primary,
                    Height::Tiny,
                    false,
                    cx,
                )
                .into_any_element(),
                details.into_any_element(),
            ],
        ),
        JobState::Conflict { .. } => {
            let mut actions = vec![];
            for (choice, look) in CONFLICT_CHOICES {
                let label = conflict_label(choice);
                actions.push(
                    theme::pill(
                        Button::new(element_id(label, id))
                            .label(label)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.send(Command::Resolve { job: id, choice }, cx)
                            })),
                        look,
                        Height::Tiny,
                        false,
                        cx,
                    )
                    .into_any_element(),
                );
            }
            let playlist = match &job.request {
                JobRequest::Publish { snapshot, .. } => snapshot.title.clone(),
                JobRequest::Import { .. } | JobRequest::Encode { .. } => title.clone(),
            };
            return theme::card()
                    .p(px(14.))
                    .gap(px(10.))
                    .rounded(px(18.))
                    .border_t_4()
                    .border_color(theme::c(theme::BUTTER.accent))
                    .child(
                        div()
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .child(tr!("Conflit sur « {playlist} »", playlist = playlist)),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(relative(1.45))
                            .text_color(theme::c(theme::INK_SOFT))
                            .child(tr!("La playlist a aussi été modifiée ailleurs. Choisissez la version à conserver.")),
                    )
                    .child(div().flex().flex_wrap().gap(px(6.)).children(actions))
                    .into_any_element();
        }
        JobState::Reconciling => (
            rose_mark(),
            wording::labels::job_state(&job.state).into(),
            theme::MUTED,
            vec![
                theme::pill(
                    Button::new(element_id("resolve-job", id))
                        .label(tr!("Vérifier la publication"))
                        .on_click(
                            cx.listener(move |v, _, window, cx| show_details(v, id, window, cx)),
                        ),
                    Look::Primary,
                    Height::Tiny,
                    false,
                    cx,
                )
                .into_any_element(),
            ],
        ),
        JobState::Completed { output } => match output {
            JobOutput::Imported { media } => {
                let media = *media;
                let present = view.snapshot.media.iter().any(|item| item.id == media);
                (
                    theme::done_mark(26.).into_any_element(),
                    if present {
                        tr!("Prêt dans la médiathèque").into()
                    } else {
                        tr!("Média retiré de votre médiathèque").into()
                    },
                    if present {
                        theme::MINT.ink
                    } else {
                        theme::MUTED
                    },
                    if present {
                        vec![
                            theme::pill(
                                Button::new(element_id("open-imported-media", id))
                                    .label(tr!("Écouter"))
                                    .on_click(cx.listener(move |v, _, window, cx| {
                                        v.navigate(Route::Library, cx);
                                        v.select_media(media, window, cx);
                                        cx.notify();
                                    })),
                                Look::Soft(&theme::MINT),
                                Height::Tiny,
                                false,
                                cx,
                            )
                            .into_any_element(),
                        ]
                    } else {
                        vec![]
                    },
                )
            }
            JobOutput::Encoded { .. } => (
                theme::done_mark(26.).into_any_element(),
                tr!("Version préparée").into(),
                theme::MINT.ink,
                vec![],
            ),
            JobOutput::Published { .. } => (
                theme::done_mark(26.).into_any_element(),
                tr!("Synchronisé").into(),
                theme::MINT.ink,
                vec![details.into_any_element()],
            ),
        },
        JobState::Cancelled => (
            div()
                .size(px(26.))
                .flex_shrink_0()
                .rounded_full()
                .bg(theme::c(theme::SAND))
                .into_any_element(),
            tr!("Annulé").into(),
            theme::MUTED,
            vec![details.into_any_element()],
        ),
    };
    // Running tasks keep their « Annuler »; only what is over can leave the list.
    let dismiss = dismissable(&job.state).then(|| {
        theme::round(
            Button::new(element_id("dismiss-job", id))
                .icon(IconName::X)
                .accessibility_label(tr!("Retirer de la liste"))
                .tooltip(tr!("Retirer de la liste"))
                .on_click(cx.listener(move |v, _, _, cx| v.dismiss_jobs(vec![id], cx))),
            Look::Ghost,
            28.,
            false,
            cx,
        )
    });
    let mut card = theme::card()
        .p(px(14.))
        .gap(px(8.))
        .rounded(px(18.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(mark)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .truncate()
                        .child(title),
                )
                .children(dismiss),
        )
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::c(line_color))
                .child(line),
        );
    if !actions.is_empty() {
        card = card.child(div().flex().flex_wrap().gap(px(6.)).children(actions));
    }
    card.into_any_element()
}
/// Finished, failed and cancelled tasks can be removed from the list; the others are
/// still waiting on something and keep their own actions.
fn dismissable(state: &JobState) -> bool {
    match state {
        JobState::Completed { .. } | JobState::Failed { .. } | JobState::Cancelled => true,
        JobState::Queued
        | JobState::Running { .. }
        | JobState::Retry { .. }
        | JobState::WaitingForAuthentication
        | JobState::Conflict { .. }
        | JobState::Reconciling => false,
    }
}
fn job_title(job: &Job, snapshot: &Snapshot) -> String {
    if let JobState::Completed {
        output: JobOutput::Imported { media },
    } = &job.state
        && let Some(item) = snapshot.media.iter().find(|item| item.id == *media)
    {
        return item.title.clone();
    }
    match &job.request {
        JobRequest::Import {
            selection: ImportSelection::LocalFile { path },
        } => path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
        JobRequest::Encode { recipe } => snapshot
            .recipes
            .iter()
            .find(|item| item.id == *recipe)
            .and_then(|recipe| snapshot.media.iter().find(|item| item.id == recipe.media))
            .map_or_else(
                || tr!("Préparation audio locale").into(),
                |item| tr!("Préparation · {title}", title = item.title),
            ),
        JobRequest::Publish { snapshot, .. } => {
            tr!("Publication · {title}", title = snapshot.title)
        }
    }
}
fn show_details(view: &mut AppView, id: JobId, window: &mut Window, cx: &mut Context<AppView>) {
    let Some(job) = view
        .job_page
        .as_ref()
        .map_or(&view.snapshot.jobs, |v| v.as_ref())
        .iter()
        .find(|job| job.id == id)
        .cloned()
    else {
        return;
    };
    let title = job_title(&job, &view.snapshot);
    let owner = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, cx| {
        let content = owner
            .update(cx, |view, cx| details_content(view, &job, cx))
            .unwrap_or_else(|_| {
                div()
                    .child(tr!("Cette médiathèque a été fermée."))
                    .into_any_element()
            });
        dialog.title(title.clone()).w(px(700.)).child(content)
    });
}
/// The three answers to a playlist changed both here and on Yoto, in the order offered.
const CONFLICT_CHOICES: [(ConflictChoice, theme::Look); 3] = [
    (ConflictChoice::KeepLocal, theme::Look::Primary),
    (ConflictChoice::UseRemote, theme::Look::Outline),
    (ConflictChoice::CreateCopy, theme::Look::Ghost),
];
/// One label per conflict answer, shared by the job card and its details.
pub(super) fn conflict_label(choice: ConflictChoice) -> &'static str {
    match choice {
        ConflictChoice::KeepLocal => tr!("Publier ma version"),
        ConflictChoice::UseRemote => tr!("Garder la version du compte"),
        ConflictChoice::CreateCopy => tr!("Créer une copie"),
    }
}
fn details_content(view: &mut AppView, job: &Job, cx: &mut Context<AppView>) -> AnyElement {
    use theme::{Height, Look};
    let id = job.id;
    let state_family = match &job.state {
        JobState::Completed { .. } => &theme::MINT,
        JobState::Failed { .. }
        | JobState::Retry { .. }
        | JobState::WaitingForAuthentication
        | JobState::Reconciling => &theme::ROSE,
        JobState::Conflict { .. } => &theme::BUTTER,
        JobState::Queued | JobState::Running { .. } => &theme::SKY,
        JobState::Cancelled => &theme::STONE,
    };
    let actions = || div().flex().flex_wrap().gap(px(8.));
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(div().flex().child(theme::tag(
            wording::labels::job_state(&job.state),
            state_family,
        )));
    match &job.state {
        JobState::Failed { failure } | JobState::Retry { failure, .. } => {
            body = body
                .child(
                    theme::inset().bg(theme::c(theme::ROSE.soft)).child(
                        div()
                            .text_color(theme::c(theme::ROSE.ink))
                            .font_weight(FontWeight::BOLD)
                            .child(failure_text(failure)),
                    ),
                )
                .child(
                    actions().child(theme::pill(
                        Button::new(element_id("retry-details", id))
                            .label(tr!("Réessayer"))
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.send(Command::Retry(id), cx);
                                window.close_dialog(cx);
                            })),
                        Look::Primary,
                        Height::Medium,
                        false,
                        cx,
                    )),
                );
        }
        JobState::Conflict { .. } => {
            let mut choices = actions();
            for (choice, look) in CONFLICT_CHOICES {
                let label = conflict_label(choice);
                choices = choices.child(theme::pill(
                    Button::new(element_id(label, id))
                        .label(label)
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.send(Command::Resolve { job: id, choice }, cx);
                            window.close_dialog(cx);
                        })),
                    look,
                    Height::Medium,
                    false,
                    cx,
                ));
            }
            body = body
                .child(theme::note(tr!(
                    "La playlist a aussi été modifiée ailleurs. Choisissez la version à conserver."
                )))
                .child(choices);
        }
        JobState::Reconciling => {
            body = body
                .child(theme::note(
                    tr!("Cet envoi n’a pas été confirmé. Vérifiez-le avant de le renvoyer, pour ne pas créer la playlist deux fois."),
                ))
                .child(actions().child(theme::pill(
                    Button::new(element_id("reconcile", id))
                        .label(tr!("Vérifier dans votre compte"))
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.send(Command::Reconcile(id), cx);
                            window.close_dialog(cx);
                        })),
                    Look::Primary,
                    Height::Medium,
                    false,
                    cx,
                )))
                .child(theme::note(
                    tr!("Vous avez regardé dans l’application Yoto et la playlist vous convient ? Gardez-la telle quelle : rien n’est renvoyé, et la playlist se met à jour ici."),
                ))
                .child(actions().child(theme::pill(
                    Button::new(element_id("keep-yoto", id))
                        .label(tr!("Garder la version du compte"))
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.send(Command::KeepYotoVersion(id), cx);
                            window.close_dialog(cx);
                        })),
                    Look::Outline,
                    Height::Medium,
                    false,
                    cx,
                )));
            if view.advanced {
                body = body.child(
                    theme::inset()
                        .child(
                            div()
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .child(tr!("La carte existe déjà ?")),
                        )
                        .child(theme::note(
                            tr!("Si l’envoi a créé une carte avant une déconnexion, collez son identifiant (affiché dans l’application Yoto) pour la relier à cet envoi."),
                        ))
                        .child(theme::small_field(Input::new(&view.receipt_card)))
                        .child(div().flex().child(theme::pill(
                            Button::new(element_id("attach-receipt", id))
                                .label(tr!("Relier cette carte"))
                                .on_click(cx.listener(move |v, _, window, cx| {
                                    match CardId::new(v.receipt_card.read(cx).value().trim()) {
                                        Ok(card) => {
                                            v.send(
                                                Command::AttachPublicationReceipt { job: id, card },
                                                cx,
                                            );
                                            window.close_dialog(cx);
                                        }
                                        Err(_) => v.report_error(
                                            Failure::Validation(
                                                tr!("Collez l’identifiant de la carte, tel qu’il apparaît dans l’application Yoto.")
                                                    .into(),
                                            ),
                                            cx,
                                        ),
                                    }
                                })),
                            Look::Outline,
                            Height::Small,
                            false,
                            cx,
                        ))),
                );
            }
        }
        JobState::Completed { output } => match output {
            JobOutput::Published { .. } => {
                body = body.child(theme::note(
                    tr!("Enregistré dans votre compte. Pour l’écouter sur une carte, associez cette playlist à une carte « Make Your Own » dans l’application Yoto."),
                ));
            }
            JobOutput::Imported { .. } | JobOutput::Encoded { .. } => {}
        },
        JobState::Queued
        | JobState::Running { .. }
        | JobState::WaitingForAuthentication
        | JobState::Cancelled => {}
    }
    body.child(div().flex().justify_end().child(theme::dialog_close(
        element_id("close-job-details-footer", id),
        theme::pill(
            Button::new(element_id("close-job-details", id)).label(tr!("Fermer")),
            Look::Outline,
            Height::Medium,
            false,
            cx,
        ),
    )))
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn job(request: JobRequest, state: JobState) -> Job {
        Job {
            id: JobId::new(),
            request,
            state,
            attempts: 0,
            created: 0,
            checkpoint: None,
            dismissed: false,
        }
    }
    #[core::prelude::v1::test]
    fn queued_imports_show_their_file_name() {
        let snapshot = Snapshot::default();
        let local = job(
            JobRequest::Import {
                selection: ImportSelection::LocalFile {
                    path: "/musique/berceuse.mp3".into(),
                },
            },
            JobState::Queued,
        );
        assert_eq!(job_title(&local, &snapshot), "berceuse.mp3");
    }
}
impl AppView {
    fn podcast_lists(&self, cx: &mut Context<Self>) -> Div {
        let mut lists = div().flex().flex_col().gap(px(10.));
        let ids:std::collections::HashSet<_>=self.snapshot.media.iter().filter(|m|matches!(&m.provenance,Provenance::LocalFile{name} if name.starts_with("podcast-")&&name.ends_with(".audio"))).map(|m|m.id).collect();
        for playlist in &self.snapshot.playlists {
            if !matches!(playlist.origin, DraftOrigin::New)
                || !playlist
                    .chapters
                    .iter()
                    .flat_map(|c| &c.tracks)
                    .any(|t| matches!(t.media,TrackMedia::Local{media,..} if ids.contains(&media)))
            {
                continue;
            }
            let id = playlist.id;
            let mut row = theme::inset()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(theme::heading(playlist.title.clone(), 16.))
                .child(theme::note(
                    playlist
                        .chapters
                        .iter()
                        .enumerate()
                        .map(|(i, c)| format!("{}. {}", i + 1, c.title))
                        .collect::<Vec<_>>()
                        .join("  ·  "),
                ));
            if let Some(account) = self.snapshot.active_account.clone() {
                if self
                    .snapshot
                    .bindings
                    .iter()
                    .any(|b| b.playlist == id && b.account == account)
                {
                    row = row.child(theme::note("Sent to Yoto"));
                } else if self.snapshot.jobs.iter().any(|j| {
                    matches!(&j.request,JobRequest::Publish{snapshot,..} if snapshot.id==id)
                        && !matches!(
                            j.state,
                            JobState::Failed { .. }
                                | JobState::Cancelled
                                | JobState::Completed { .. }
                        )
                }) {
                    row = row.child(theme::note("See activity for upload progress"));
                } else {
                    row = row.child(
                        div().flex().child(theme::pill(
                            Button::new(element_id("send-podcast", id))
                                .label("Send playlist to Yoto")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.send(
                                        Command::Publish {
                                            account: account.clone(),
                                            playlist: id,
                                        },
                                        cx,
                                    )
                                })),
                            theme::Look::Outline,
                            theme::Height::Medium,
                            false,
                            cx,
                        )),
                    );
                }
            } else {
                row = row.child(theme::note("Sign in to send this playlist to Yoto."));
            }
            lists = lists.child(row);
        }
        lists
    }
    fn vault_panel(&self, cx: &mut Context<Self>) -> Div {
        use crate::podcast::collections::Source;
        use theme::{Height, Look};
        let busy = self.podcast_stop.is_some();
        let mut search = div().flex().flex_wrap().gap(px(8.));
        for (id, label) in [("movies", "Find movie"), ("shows", "Find TV show")] {
            search = search.child(theme::pill(
                Button::new(id)
                    .label(label)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        let name = v.vault_title.read(cx).value();
                        if name.trim().is_empty() {
                            v.warn("Enter a film or TV show title.".into(), cx);
                            return;
                        }
                        let mut url =
                            reqwest::Url::parse(&format!("https://audiovault.net/{id}")).unwrap();
                        url.query_pairs_mut().append_pair("search", name.trim());
                        if webbrowser::open(url.as_str()).is_err() {
                            v.warn("Could not open AudioVault in your browser.".into(), cx);
                        }
                    })),
                Look::Outline,
                Height::Medium,
                false,
                cx,
            ));
        }
        search = search.child(theme::pill(
            Button::new("vault-pick")
                .label("Import download")
                .on_click(cx.listener(|v, _, _, cx| {
                    let title = v.vault_title.read(cx).value().trim().to_owned();
                    if title.is_empty() {
                        v.warn("Enter the title for this book.".into(), cx);
                        return;
                    }
                    cx.spawn(async move |weak, cx| {
                        let mut types = AUDIO_EXTENSIONS.to_vec();
                        types.push("zip");
                        let mut dialog = rfd::AsyncFileDialog::new()
                            .set_title("Choose AudioVault audio or season ZIP")
                            .add_filter("Audio and ZIP", &types);
                        if let Some(home) = std::env::home_dir() {
                            dialog = dialog.set_directory(home.join("Downloads"));
                        }
                        if let Some(files) = dialog.pick_files().await {
                            let paths = files.into_iter().map(|f| f.path().to_owned()).collect();
                            let _ = weak.update(cx, |v, cx| {
                                v.start_import(Some(Source::Vault(title, paths)), false, cx)
                            });
                        }
                    })
                    .detach();
                })),
            Look::Primary,
            Height::Medium,
            busy,
            cx,
        ));
        let help = "Enter a title, choose a result in your browser and download it. Import the saved audio or season ZIP here.";
        theme::inset()
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(theme::heading("AudioVault", 17.))
            .child(theme::note(help))
            .child(theme::small_field(Input::new(&self.vault_title)))
            .child(search)
    }
    fn youtube_panel(&self, cx: &mut Context<Self>) -> Div {
        let mut actions = div().flex().flex_wrap().gap(px(8.));
        for (id, label, playlist) in [
            ("yt-video", "Import video", false),
            ("yt-playlist", "Import playlist", true),
        ] {
            let button = Button::new(id)
                .label(label)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let raw = v.youtube_url.read(cx).value().to_string();
                    match crate::podcast::youtube::source(&raw, playlist) {
                        Ok(input) => v.start_import(Some(input), false, cx),
                        Err(error) => v.warn(error.to_string(), cx),
                    }
                }));
            actions = actions.child(theme::pill(
                button,
                if playlist {
                    theme::Look::Outline
                } else {
                    theme::Look::Primary
                },
                theme::Height::Medium,
                self.podcast_stop.is_some(),
                cx,
            ));
        }
        theme::inset()
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(theme::heading("YouTube", 17.))
            .child(theme::small_field(Input::new(&self.youtube_url)))
            .child(actions)
    }
    fn archive_panel(&self, cx: &mut Context<Self>) -> Div {
        use theme::{Height, Look};
        let help =
            "Paste an item or download folder URL to import available audio in filename order.";
        let button = Button::new("archive-fetch")
            .label("Import folder")
            .on_click(cx.listener(|v, _, _, cx| {
                let raw = v.archive_url.read(cx).value().to_string();
                v.start_import(
                    Some(crate::podcast::collections::Source::Archive(raw)),
                    false,
                    cx,
                )
            }));
        theme::inset()
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(theme::heading("Internet Archive", 17.))
            .child(theme::note(help))
            .child(theme::small_field(Input::new(&self.archive_url)))
            .child(div().flex().child(theme::pill(
                button,
                Look::Primary,
                Height::Medium,
                self.podcast_stop.is_some(),
                cx,
            )))
    }
    fn start_import(
        &mut self,
        online: Option<crate::podcast::collections::Source>,
        newest: bool,
        cx: &mut Context<Self>,
    ) {
        if self.podcast_stop.is_some() {
            return;
        }
        let source = self.podcast_url.read(cx).value().to_string();
        self.launch_import(online, source, newest, self.podcast_strip_ads, None, cx);
    }
    pub(super) fn rescan_book_source(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let archive = key.starts_with("archive:");
        if let Some(saved) = self.snapshot.archives.get(&key) {
            self.rescan_archive(key, saved.url.clone(), cx);
            return;
        }
        if let Some(feed) = self.snapshot.podcasts.get(&key) {
            self.launch_import(
                None,
                feed.url.clone(),
                feed.newest,
                feed.strip_ads,
                Some(key),
                cx,
            );
            return;
        }
        let field = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if archive {
                "Internet Archive URL or identifier"
            } else {
                "Apple Podcasts or RSS URL"
            })
        });
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let mut actions = div().flex().gap(px(8.));
            let choices: &[(&'static str, &'static str, bool)] = if archive {
                &[("link-archive", "Rescan", false)]
            } else {
                &[("old-first", "Oldest first", false), ("new-first", "Newest first", true)]
            };
            for &(id, label, newest) in choices {
                let input = field.clone();
                let owner = owner.clone();
                let key = key.clone();
                let button = Button::new(id).label(label).on_click(move |_, window, cx| {
                    let url = input.read(cx).value().to_string();
                    let _ = owner.update(cx, |view, cx| {
                        if archive {
                            view.rescan_archive(key.clone(), url, cx);
                        } else {
                            view.launch_import(None, url, newest, false, Some(key.clone()), cx);
                        }
                    });
                    window.close_dialog(cx);
                });
                actions = actions.child(theme::pill(
                    button, theme::Look::Primary, theme::Height::Medium, false, cx,
                ));
            }
            let heading = if archive { "Link Internet Archive folder" } else { "Link podcast for rescans" };
            let help = "Paste an Apple Podcasts link or the original RSS URL and choose episode order. Spool will verify the feed and remember these settings.";
            dialog.title(heading).w(px(480.)).child(
                div().flex().flex_col().gap(px(12.))
                    .children((!archive).then(|| theme::note(help)))
                    .child(theme::field(Input::new(&field)))
                    .child(actions),
            )
        });
    }
    fn rescan_archive(&mut self, key: String, raw: String, cx: &mut Context<Self>) {
        if self.podcast_stop.is_none() {
            self.begin_import(
                Some(Pending::Collection(
                    crate::podcast::collections::Source::RescanArchive { key, raw },
                )),
                cx,
            )
        }
    }
    fn launch_import(
        &mut self,
        online: Option<crate::podcast::collections::Source>,
        source: String,
        newest: bool,
        strip_ads: bool,
        rescan: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.podcast_stop.is_some() {
            return;
        }
        let pending = match online {
            Some(input) => Pending::Collection(input),
            None => Pending::Podcast {
                source,
                newest,
                strip_ads,
                rescan,
            },
        };
        self.begin_import(Some(pending), cx);
    }
    pub(super) fn stop_import(&mut self, cx: &mut Context<Self>) {
        if let Some(stop) = &self.podcast_stop {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            self.podcast_status = "Stopping…".into();
            if let Err(e) = Pending::clear(self.service.profile()) {
                self.warn(format!("Could not clear saved import: {e}"), cx);
            }
            cx.notify();
        }
    }
    pub(super) fn resume_import(&mut self, cx: &mut Context<Self>) {
        self.begin_import(None, cx);
    }
    pub(super) fn download_playlist(
        &mut self,
        account: AccountId,
        card: CardId,
        cx: &mut Context<Self>,
    ) {
        if self.podcast_stop.is_some() {
            return;
        }
        self.navigate(Route::Imports, cx);
        self.begin_import(
            Some(Pending::Collection(
                crate::podcast::collections::Source::Yoto(account, card),
            )),
            cx,
        );
    }
    fn begin_import(&mut self, request: Option<Pending>, cx: &mut Context<Self>) {
        use crate::podcast::collections::Source;
        let profile = self.service.profile().to_owned();
        let lock = match Pending::lock(&profile) {
            Ok(lock) => lock,
            Err(e) => {
                self.podcast_status = e.to_string();
                return;
            }
        };
        let pending = match request {
            Some(pending) => {
                if let Err(e) = pending.save(&profile) {
                    self.warn(format!("Could not save import: {e}"), cx);
                    return;
                }
                pending
            }
            None => match Pending::load(&profile) {
                Ok(Some(pending)) => pending,
                Ok(None) => return,
                Err(e) => {
                    self.podcast_status = format!("Could not resume import: {e}");
                    return;
                }
            },
        };
        self.import_tab = match &pending {
            Pending::Podcast { .. } => ImportTab::Podcast,
            Pending::Collection(Source::Yoto(..)) => self.import_tab,
            Pending::Collection(Source::YouTube { .. }) => ImportTab::YouTube,
            Pending::Collection(Source::Archive(_) | Source::RescanArchive { .. }) => {
                ImportTab::Archive
            }
            Pending::Collection(Source::Vault(..)) => ImportTab::Vault,
        };
        self.rescan_book = match &pending {
            Pending::Podcast { rescan, .. } => rescan.clone(),
            Pending::Collection(Source::RescanArchive { key, .. }) => Some(key.clone()),
            _ => None,
        };
        if self.rescan_book.is_some() {
            self.sort = CatalogueSort::EpisodeOrder;
            self.filter_library(cx);
        }
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.podcast_stop = Some(stop.clone());
        self.podcast_status = if matches!(pending, Pending::Collection(_)) {
            "Reading audio collection…"
        } else {
            "Looking up podcast…"
        }
        .into();
        let (tx, mut rx) = tokio::sync::watch::channel(String::new());
        let task = match pending {
            Pending::Collection(input) => self.runtime.spawn(crate::podcast::collections::run(
                self.service.clone(),
                input,
                stop,
                tx,
            )),
            Pending::Podcast {
                source,
                newest,
                strip_ads,
                rescan,
            } => self.runtime.spawn(crate::podcast::run(
                self.service.clone(),
                source,
                newest,
                strip_ads,
                rescan,
                stop,
                tx,
            )),
        };
        cx.spawn(async move |weak, cx| {
            while rx.changed().await.is_ok() {
                let message = rx.borrow_and_update().clone();
                let _ = weak.update(cx, |view, cx| {
                    view.podcast_status = message;
                    cx.notify()
                });
            }
            let status = match task.await {
                Ok(Ok(message)) => match Pending::clear(&profile) {
                    Ok(()) => message,
                    Err(e) => format!("{message} · Could not clear saved import: {e}"),
                },
                Ok(Err(err)) => format!("{err}"),
                Err(_) => "Import interrupted".into(),
            };
            drop(lock);
            let _ = weak.update(cx, |view, cx| {
                view.podcast_stop = None;
                view.podcast_status = status;
                cx.notify()
            });
        })
        .detach();
        cx.notify();
    }
    fn podcast_panel(&self, cx: &mut Context<Self>) -> Div {
        use theme::{Height, Look};
        let fr = crate::i18n::language() == crate::i18n::Language::French;
        let mut actions = div().flex().flex_wrap().gap(px(8.));
        if self.podcast_stop.is_none() {
            for (newest, id, label) in [
                (
                    true,
                    "podcast-new",
                    if fr {
                        "Plus récents en premier"
                    } else {
                        "Newest first"
                    },
                ),
                (
                    false,
                    "podcast-old",
                    if fr {
                        "Plus anciens en premier"
                    } else {
                        "Oldest first"
                    },
                ),
            ] {
                actions = actions.child(theme::pill(
                    Button::new(id)
                        .label(label)
                        .on_click(cx.listener(move |v, _, _, cx| v.start_import(None, newest, cx))),
                    Look::Primary,
                    Height::Medium,
                    false,
                    cx,
                ));
            }
        }
        let available = crate::podcast::minuspod::configured();
        let checkbox = gpui_kit::component::checkbox::Checkbox::new("strip-ads")
            .label(if fr {
                "Supprimer les publicités"
            } else {
                "Strip ads"
            })
            .checked(self.podcast_strip_ads)
            .disabled(!available || self.podcast_stop.is_some())
            .on_click(cx.listener(|v, checked, _, cx| {
                v.podcast_strip_ads = *checked;
                cx.notify();
            }));
        theme::inset().flex().flex_col().gap(px(10.))
            .child(theme::heading(if fr{"Importer un podcast"}else{"Import a podcast"},17.))
            .child(theme::note(if fr{"Collez un lien Apple Podcasts ou RSS pour importer toute la série."}else{"Paste an Apple Podcasts or RSS link. Show and episode links import the entire available series."}))
            .child(theme::small_field(Input::new(&self.podcast_url)))
            .child(checkbox).child(actions)
    }
}

impl AppView {
    /// The footer follows the live snapshot, independent of the Imports history page.
    pub(super) fn transfer_status(&self) -> Option<(String, usize)> {
        let mut activity = Vec::new();
        if self.podcast_stop.is_some() {
            activity.push(self.podcast_status.clone());
        }
        for job in &self.snapshot.jobs {
            let JobState::Running { phase } = &job.state else {
                continue;
            };
            if let JobRequest::Publish { snapshot, .. } = &job.request {
                activity.push(format!("{} · {}", phase_text(phase), snapshot.title));
            }
        }
        activity.extend(
            self.active_audiobooks
                .iter()
                .filter_map(|p| self.audiobooks.get(p).cloned()),
        );
        for job in &self.snapshot.jobs {
            if let JobState::Running { phase } = &job.state
                && !matches!(job.request, JobRequest::Publish { .. })
            {
                activity.push(format!(
                    "{} · {}",
                    phase_text(phase),
                    job_title(job, &self.snapshot)
                ));
            }
        }
        summarize_activity(activity)
    }
}

fn summarize_activity(mut items: Vec<String>) -> Option<(String, usize)> {
    items.retain(|s| !s.trim().is_empty());
    if items.is_empty() {
        return None;
    }
    let more = items.len().saturating_sub(2);
    items.truncate(2);
    Some((items.join("   •   "), more))
}

#[cfg(test)]
mod footer_tests {
    use super::summarize_activity;
    #[test]
    fn idle_and_parallel_activity() {
        assert_eq!(summarize_activity(vec!["".into()]), None);
        assert_eq!(
            summarize_activity(vec!["Downloading 2/8".into()]),
            Some(("Downloading 2/8".into(), 0))
        );
        assert_eq!(
            summarize_activity(vec![
                "Uploading".into(),
                "Downloading".into(),
                "Encoding".into()
            ]),
            Some(("Uploading   •   Downloading".into(), 1))
        );
    }
}
