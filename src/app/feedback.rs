// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Feedback button: opens the site's feedback page, where people record
//! or type a message. The app itself sends nothing.

use super::{App, ViewMode};
use crate::i18n::Lang;

/// Which build this is, as the feedback page shows it.
const BUILD: &str = if cfg!(target_arch = "wasm32") {
    "web"
} else if cfg!(feature = "app-store") {
    "app-store"
} else {
    "desktop"
};

/// The feedback page in `lang`. The details ride in the fragment, which a
/// browser keeps to itself: the page shows them and sends them only with a
/// message. Every value is a fixed word or a version, so none needs escaping.
fn feedback_url(lang: Lang, mode: ViewMode) -> String {
    let page = crate::update::site_url(lang, "feedback");
    let view = match mode {
        ViewMode::Grid => "grid",
        ViewMode::Loupe => "loupe",
    };
    let mut url = format!("{page}#app={BUILD}&lang={}&view={view}", lang.code());
    // The browser build has no version, and its page can see the system itself.
    if cfg!(not(target_arch = "wasm32")) {
        let version = option_env!("LIGHTPHOTOS_VERSION")
            .and_then(crate::update::Version::parse)
            .map_or_else(|| "dev".into(), |v| v.to_string());
        url += &format!(
            "&version={version}&os={}&arch={}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
    }
    url
}

impl App {
    pub(super) fn open_feedback(&mut self) {
        self.egui_ctx.open_url(egui::OpenUrl::new_tab(feedback_url(
            crate::i18n::lang(),
            self.mode,
        )));
        self.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_opens_in_the_apps_language_with_the_details_in_the_fragment() {
        for (lang, page) in [
            (Lang::En, "https://lightphotos.app/feedback"),
            (Lang::ZhHans, "https://lightphotos.app/zh-cn/feedback"),
            (Lang::ZhHant, "https://lightphotos.app/zh-tw/feedback"),
            (Lang::Ja, "https://lightphotos.app/ja/feedback"),
            (Lang::Ko, "https://lightphotos.app/ko/feedback"),
            (Lang::De, "https://lightphotos.app/de/feedback"),
            (Lang::Fr, "https://lightphotos.app/fr/feedback"),
        ] {
            let url = feedback_url(lang, ViewMode::Loupe);
            let (before, details) = url.split_once('#').expect("a fragment");
            assert_eq!(before, page);
            assert!(details.contains(&format!("lang={}", lang.code())));
            assert!(details.contains("view=loupe"));
            assert!(details.contains(&format!("os={}", std::env::consts::OS)));
            assert!(
                details
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"=&.-_".contains(&b)),
                "{details}"
            );
        }
    }
}
