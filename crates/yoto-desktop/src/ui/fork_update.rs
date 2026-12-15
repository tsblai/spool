use super::*;

#[derive(Default)]
pub(super) enum ForkUpdate {
    #[default]
    Idle,
    Checking,
    Current,
    Available(String),
    Installing,
    Installed,
    Failed(String),
}

impl UpdatePanel {
    fn fork_action(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        let installing = target.is_some();
        self.fork = if installing {
            ForkUpdate::Installing
        } else {
            ForkUpdate::Checking
        };
        cx.notify();
        let job = self.runtime.spawn_blocking(move || {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.arg("-c")
                .arg(include_str!("../../../../scripts/linux-update.sh"))
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../scripts/linux-update.sh"
                ));
            if let Some(hash) = target {
                cmd.arg("--install").arg(hash);
            } else {
                cmd.arg("--check");
            }
            let output = cmd
                .output()
                .map_err(|_| "Unable to launch updater.".to_string())?;
            if !output.status.success() {
                let message = String::from_utf8_lossy(&output.stderr);
                return Err(message
                    .lines()
                    .last()
                    .unwrap_or("Update failed.")
                    .chars()
                    .take(200)
                    .collect::<String>());
            }
            if installing {
                return Ok(ForkUpdate::Installed);
            }
            let hash = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Invalid revision.".into());
            }
            Ok(
                if Some(hash.as_str()) == option_env!("SPOOL_LINUX_REVISION") {
                    ForkUpdate::Current
                } else {
                    ForkUpdate::Available(hash)
                },
            )
        });
        cx.spawn(async move |weak, cx| {
            let state = job
                .await
                .unwrap_or_else(|_| Err("Updater stopped.".into()))
                .unwrap_or_else(ForkUpdate::Failed);
            let _ = weak.update(cx, |panel, cx| {
                panel.fork = state;
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn fork_dialog(&self, cx: &mut Context<Self>) -> Div {
        use theme::{Height, Look};
        let installed = option_env!("SPOOL_LINUX_REVISION").unwrap_or("local build");
        let mut button = None;
        let message = match &self.fork {
            ForkUpdate::Idle => "Check for a newer Linux build from this fork.".to_string(),
            ForkUpdate::Checking => tr!("Recherche de mises à jour…").to_string(),
            ForkUpdate::Installed => "Installed. Quit and reopen Spool to use the update.".into(),
            ForkUpdate::Installing => "Building, testing and installing. Keep Spool open.".into(),
            ForkUpdate::Failed(message) => format!("Update failed. {message}"),
            ForkUpdate::Current => "You have the latest Linux build.".into(),
            ForkUpdate::Available(hash) => {
                let revision = hash.clone();
                button = Some(theme::pill(
                    Button::new("install-fork")
                        .label("Build and install")
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.fork_action(Some(revision.clone()), cx)
                        })),
                    Look::Primary,
                    Height::Medium,
                    false,
                    cx,
                ));
                format!(
                    "Revision {} is available. Building locally may take several minutes.",
                    &hash[..8]
                )
            }
        };
        if matches!(
            self.fork,
            ForkUpdate::Idle | ForkUpdate::Current | ForkUpdate::Failed(_)
        ) {
            button = Some(theme::pill(
                Button::new("check-fork")
                    .label(tr!("Rechercher une mise à jour"))
                    .on_click(cx.listener(|panel, _, _, cx| panel.fork_action(None, cx))),
                Look::Primary,
                Height::Medium,
                false,
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(theme::heading("tsblai/spool · linux", 19.))
            .child(theme::meta(format!(
                "Installed build · {}",
                installed.chars().take(8).collect::<String>()
            )))
            .child(theme::note(message))
            .child(
                theme::dialog_actions()
                    .child(theme::dialog_close(
                        "close-fork",
                        theme::pill(
                            Button::new("close-fork-button").label(tr!("Fermer")),
                            Look::Outline,
                            Height::Medium,
                            false,
                            cx,
                        ),
                    ))
                    .children(button),
            )
    }
}
