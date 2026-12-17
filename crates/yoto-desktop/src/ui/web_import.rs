//! Classify pasted links locally. Network access starts only after a user action.
use super::*;
use crate::podcast::{
    collections::{self, Source},
    youtube,
};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use reqwest::Url;
use theme::{Height, Look};

#[derive(Debug, PartialEq)]
enum InputKind {
    Search,
    Podcast(String),
    YouTube {
        video: Option<Source>,
        playlist: Option<Source>,
    },
    LibriVox(String),
    Archive(String),
    Vault(Url),
    Invalid(&'static str),
}

fn detect(raw: &str) -> InputKind {
    let text = raw.trim();
    if text.is_empty() || (!text.contains("://") && text.contains(char::is_whitespace)) {
        return InputKind::Search;
    }
    let explicit = text.contains("://");
    let parsed = if explicit {
        Url::parse(text)
    } else {
        Url::parse(&format!("https://{text}"))
    };
    let Ok(mut url) = parsed else {
        return if explicit {
            InputKind::Invalid("Enter a valid URL.")
        } else {
            InputKind::Search
        };
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return InputKind::Invalid("Use an HTTPS link without login credentials.");
    }
    let domain = url.domain().unwrap_or_default().to_owned();
    match domain.as_str() {
        "youtube.com" | "www.youtube.com" | "music.youtube.com" | "m.youtube.com" | "youtu.be" => {
            let video = youtube::source(url.as_str(), false).ok();
            let playlist = youtube::source(url.as_str(), true).ok();
            if video.is_none() && playlist.is_none() {
                return InputKind::Invalid("Paste a YouTube video or playlist link.");
            }
            InputKind::YouTube { video, playlist }
        }
        "podcasts.apple.com" | "itunes.apple.com" => {
            if crate::podcast::apple_lookup(&url).is_err() {
                return InputKind::Invalid("Paste a show or episode link from Apple Podcasts.");
            }
            InputKind::Podcast(url.to_string())
        }
        "librivox.org" | "www.librivox.org" => {
            if url.port().is_some() || url.path() == "/" {
                return InputKind::Invalid("Paste a LibriVox book or RSS link.");
            }
            let _ = url.set_scheme("https");
            url.set_fragment(None);
            url.set_query(None);
            InputKind::LibriVox(url.to_string())
        }
        "archive.org" | "www.archive.org" => {
            let _ = url.set_scheme("https");
            if url.path().starts_with("/services/collection-rss.php")
                || url.path().ends_with(".rss")
                || url.path().ends_with(".xml")
            {
                return InputKind::Podcast(url.to_string());
            }
            if collections::location(url.as_str()).is_err() {
                return InputKind::Invalid(
                    "Paste an Internet Archive item or download folder link.",
                );
            }
            InputKind::Archive(url.to_string())
        }
        "audiovault.net" | "www.audiovault.net" => {
            let _ = url.set_scheme("https");
            if url.port().is_some() {
                return InputKind::Invalid("Use an AudioVault link.");
            }
            InputKind::Vault(url)
        }
        _ if !explicit && (!domain.contains('.') || url.path() == "/") => InputKind::Search,
        _ if url.scheme() != "https" => InputKind::Invalid("Podcast feeds require HTTPS."),
        // Keep the original feed string intact for stable episode identities.
        _ => InputKind::Podcast(if explicit {
            text.to_owned()
        } else {
            url.to_string()
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Provider {
    LibriVox,
    Apple,
    YouTube,
    Archive,
    Movies,
    Shows,
    Radio,
}
impl Provider {
    const ALL: [(Self, &'static str); 7] = [
        (Self::LibriVox, "LibriVox"),
        (Self::Apple, "Apple Podcasts"),
        (Self::YouTube, "YouTube"),
        (Self::Archive, "Internet Archive"),
        (Self::Movies, "AudioVault movies"),
        (Self::Shows, "AudioVault TV shows"),
        (Self::Radio, "Radio Browser"),
    ];
    fn url(self, term: &str) -> Option<Url> {
        let (base, param) = match self {
            Self::LibriVox => ("https://librivox.org/search?search_form=get_results", "q"),
            Self::Apple => ("https://podcasts.apple.com/us/search", "term"),
            Self::YouTube => ("https://www.youtube.com/results", "search_query"),
            Self::Archive => ("https://archive.org/search", "query"),
            Self::Movies => ("https://audiovault.net/movies", "search"),
            Self::Shows => ("https://audiovault.net/shows", "search"),
            Self::Radio => return None,
        };
        let mut url = Url::parse(base).unwrap();
        if !term.is_empty() {
            url.query_pairs_mut().append_pair(param, term);
        } else if self == Self::YouTube {
            url.set_path("/");
        }
        Some(url)
    }
}

fn is_query(term: &str) -> bool {
    matches!(detect(term), InputKind::Search)
        && !term.contains("://")
        && !term.contains("www.")
        && !term.contains("token=")
}

impl AppView {
    fn search_web(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.web_input.read(cx).value();
        let term = value.trim();
        if !is_query(term) {
            self.warn("Replace the link with search terms first.".into(), cx);
            return;
        }
        let Some(url) = provider.url(term) else {
            self.find_station(term.to_owned(), window, cx);
            return;
        };
        if webbrowser::open(url.as_str()).is_err() {
            self.warn("Could not open search in your browser.".into(), cx);
        } else if matches!(provider, Provider::Movies | Provider::Shows) {
            self.web_input
                .update(cx, |input, cx| input.set_value(url.to_string(), window, cx));
        }
    }

    pub(super) fn web_panel(&self, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity().downgrade();
        let value = self.web_input.read(cx).value();
        let raw = value.trim();
        let kind = detect(raw);
        let archive_id = matches!(kind, InputKind::Search) && collections::location(raw).is_ok();
        let search = theme::pill(
            Button::new("web-search")
                .label("Search")
                .icon(IconName::ChevronDown),
            Look::Outline,
            Height::Medium,
            false,
            cx,
        )
        .dropdown_menu(move |mut menu, _, _| {
            for (provider, label) in Provider::ALL {
                let view = owner.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = view.update(cx, |v, cx| v.search_web(provider, window, cx));
                }));
            }
            if archive_id {
                let view = owner.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new("Import by Archive ID").on_click(move |_, _, cx| {
                            let _ = view.update(cx, |v, cx| {
                                let id = v.web_input.read(cx).value().trim().to_owned();
                                if collections::location(&id).is_ok() {
                                    v.begin_import(
                                        Some(Pending::Collection(Source::Archive(id))),
                                        cx,
                                    );
                                }
                            });
                        }),
                    );
            }
            menu
        });
        let panel = theme::inset().flex().flex_col().gap(px(10.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    theme::small_field(Input::new(&self.web_input))
                        .flex_1()
                        .min_w_0(),
                )
                .child(search),
        );
        let mut controls = div().flex().flex_wrap().items_center().gap(px(8.));
        let busy = self.podcast_stop.is_some();
        let action =
            |id: &'static str, label: &'static str, input: Source, look, cx: &mut Context<Self>| {
                theme::pill(
                    Button::new(id)
                        .label(label)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.begin_import(Some(Pending::Collection(input.clone())), cx);
                        })),
                    look,
                    Height::Small,
                    busy,
                    cx,
                )
            };
        match kind {
            InputKind::Search => return panel,
            InputKind::Invalid(message) => return panel.child(theme::note(message)),
            InputKind::Podcast(url) => {
                controls = controls
                    .child(theme::heading("Podcast", 16.))
                    .child(self.podcast_panel(url, cx));
            }
            InputKind::LibriVox(url) => {
                let available = crate::podcast::minuspod::configured();
                let strip = available && self.strip_notices;
                controls = controls
                    .child(theme::heading("LibriVox", 16.))
                    .child(
                        gpui_kit::component::checkbox::Checkbox::new("strip-notices")
                            .label("Remove LibriVox announcements")
                            .checked(strip)
                            .disabled(!available || busy)
                            .on_click(cx.listener(|v, checked, _, cx| {
                                v.strip_notices = *checked;
                                cx.notify();
                            })),
                    )
                    .child(action(
                        "lv-import",
                        "Import book",
                        Source::LibriVox { url, strip },
                        Look::Primary,
                        cx,
                    ));
                if !available {
                    controls = controls.child(theme::note(
                        "Configure MinusPod in Settings to remove announcements.",
                    ));
                }
            }
            InputKind::Archive(url) => {
                controls = controls
                    .child(theme::heading("Internet Archive", 16.))
                    .child(action(
                        "archive-fetch",
                        "Import folder",
                        Source::Archive(url),
                        Look::Primary,
                        cx,
                    ));
            }
            InputKind::YouTube { video, playlist } => {
                controls = controls.child(theme::heading("YouTube", 16.));
                let both = video.is_some();
                if let Some(source) = video {
                    controls = controls.child(action(
                        "yt-video",
                        "Import video",
                        source,
                        Look::Primary,
                        cx,
                    ));
                }
                if let Some(source) = playlist {
                    controls = controls.child(action(
                        "yt-playlist",
                        "Import playlist",
                        source,
                        if both { Look::Outline } else { Look::Primary },
                        cx,
                    ));
                }
            }
            InputKind::Vault(url) => {
                let title = url
                    .query_pairs()
                    .find(|(k, _)| k == "search")
                    .map(|(_, v)| collections::clean(&v))
                    .unwrap_or_default();
                controls = controls
                    .child(theme::heading("AudioVault", 16.))
                    .child(theme::pill(
                        Button::new("vault-open")
                            .label("Open in browser")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if webbrowser::open(url.as_str()).is_err() {
                                    v.warn("Could not open AudioVault.".into(), cx);
                                }
                            })),
                        Look::Outline,
                        Height::Small,
                        false,
                        cx,
                    ))
                    .child(theme::pill(
                        Button::new("vault-pick").label("Import download").on_click(
                            cx.listener(move |v, _, _, cx| v.pick_vault(title.clone(), cx)),
                        ),
                        Look::Primary,
                        Height::Small,
                        busy,
                        cx,
                    ));
            }
        }
        panel.child(controls)
    }

    fn pick_vault(&self, title: String, cx: &mut Context<Self>) {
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
                let paths: Vec<_> = files.into_iter().map(|f| f.path().to_owned()).collect();
                let title = if title.is_empty() {
                    paths
                        .first()
                        .and_then(|p| p.file_stem())
                        .map(|s| collections::clean(&s.to_string_lossy()))
                        .unwrap_or_default()
                } else {
                    title
                };
                let _ = weak.update(cx, |v, cx| {
                    v.begin_import(Some(Pending::Collection(Source::Vault(title, paths))), cx)
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn youtube_only_shows_actions_that_have_an_id() {
        for (url, video, playlist) in [
            ("https://youtu.be/jNQXAC9IVRw", true, false),
            ("youtube.com/playlist?list=PLexample", false, true),
            (
                "https://music.youtube.com/watch?v=jNQXAC9IVRw&list=PLexample",
                true,
                true,
            ),
        ] {
            let InputKind::YouTube {
                video: v,
                playlist: p,
            } = detect(url)
            else {
                panic!("wrong source")
            };
            assert_eq!((v.is_some(), p.is_some()), (video, playlist));
        }
        assert!(matches!(
            detect("https://www.youtube.com/results?search_query=story"),
            InputKind::Invalid(_)
        ));
    }

    #[core::prelude::v1::test]
    fn podcast_links_and_folders_keep_their_source_identity() {
        assert!(matches!(
            detect("librivox.org/rss/47"),
            InputKind::LibriVox(_)
        ));
        let feed = "https://feeds.example.org/show?token=abc%2Fdef&x=1";
        assert_eq!(detect(feed), InputKind::Podcast(feed.into()));
        assert!(!is_query(feed));
        assert!(!is_query("https://feeds.example.org/show?secret=abc"));
        assert!(matches!(
            detect("podcasts.apple.com/us/podcast/name/id12345?i=42"),
            InputKind::Podcast(_)
        ));
        assert!(matches!(
            detect("https://archive.org/download/id/feed.xml"),
            InputKind::Podcast(_)
        ));
        assert_eq!(
            detect(" archive.org/download/item/Folder%20One "),
            InputKind::Archive("https://archive.org/download/item/Folder%20One".into())
        );
        assert!(matches!(
            detect("https://archive.org/details/TGMRAT"),
            InputKind::Archive(_)
        ));
        assert!(matches!(
            detect("https://www.audiovault.net/shows"),
            InputKind::Vault(_)
        ));
        assert!(matches!(
            detect("file:///etc/passwd"),
            InputKind::Invalid(_)
        ));
        assert!(matches!(
            detect("https://user:pass@example.org"),
            InputKind::Invalid(_)
        ));
    }

    #[core::prelude::v1::test]
    fn searches_encode_the_entire_query_for_one_provider() {
        let term = "Wallace & Gromit + friends?";
        assert!(is_query(term));
        for (provider, _) in Provider::ALL {
            if provider == Provider::Radio {
                assert!(provider.url(term).is_none());
                continue;
            }
            let url = provider.url(term).unwrap();
            if provider == Provider::LibriVox {
                assert!(url.query_pairs().any(|(k, v)| k == "q" && v == term));
                continue;
            }
            assert_eq!(url.query_pairs().count(), 1);
            assert_eq!(url.query_pairs().next().unwrap().1, term);
            if matches!(provider, Provider::Movies | Provider::Shows) {
                assert!(matches!(detect(url.as_str()), InputKind::Vault(_)));
            }
        }
    }
}
