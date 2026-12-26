//! Application settings: the choices that are not part of a request.
//!
//! These are deliberately separate from `Environment`. An environment holds the
//! values a request interpolates (`{{base}}`, a token); settings hold how the
//! app itself behaves — which theme, which proxy, whether to follow redirects.
//! Mixing them would put a proxy URL in a variable picker.
//!
//! Network settings take effect on the next launch because `HttpEngine` is
//! built once at startup. Appearance and script snippets can change live.

use serde::{Deserialize, Serialize};

/// Which palette the UI uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    // Preserve the two original settings.json values and Slint indices.
    Dark,
    #[default]
    Light,
    Lagoon,
    SeaSalt,
    Pomelo,
    Terracotta,
}

impl ThemeMode {
    /// The integer the Slint property carries.
    pub fn as_index(self) -> i32 {
        match self {
            Self::Dark => 0,
            Self::Light => 1,
            Self::Lagoon => 2,
            Self::SeaSalt => 3,
            Self::Pomelo => 4,
            Self::Terracotta => 5,
        }
    }

    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Lagoon,
            3 => Self::SeaSalt,
            4 => Self::Pomelo,
            5 => Self::Terracotta,
            _ => Self::Dark,
        }
    }
}

fn default_true() -> bool {
    true
}

/// A user-authored script fragment the script editor can insert.
///
/// It lives in settings rather than in a request: the same fragment is reused
/// across requests and projects, the way a code snippet library is. `phase` is
/// `"pre"` or `"post"` and keeps a fragment out of the editor half it was not
/// written for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScriptSnippet {
    /// Stable identity: renaming or reordering never loses the selection.
    pub id: String,
    pub name: String,
    /// `"pre"` (发送前) or `"post"` (收到响应后).
    pub phase: String,
    pub body: String,
}

impl ScriptSnippet {
    /// `true` when the fragment belongs to the pre-request editor.
    pub fn is_pre_request(&self) -> bool {
        self.phase == "pre"
    }
}

/// Everything [`Settings`] stores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Bumped so a future change can migrate rather than guess.
    pub schema_version: u32,
    pub theme: ThemeMode,
    /// Side-by-side debugging by default, including for pre-layout settings files.
    pub focus_layout: bool,
    /// `http://host:port`, or empty for none.
    #[serde(default)]
    pub proxy: String,
    /// `true` follows 3xx responses.
    #[serde(default = "default_true")]
    pub follow_redirects: bool,
    /// `false` skips certificate validation — the escape hatch for a local
    /// server with a self-signed certificate, and the reason the checkbox says
    /// so in the UI.
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    /// The user's own script fragments, shown next to the built-in templates.
    #[serde(default)]
    pub script_snippets: Vec<ScriptSnippet>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: 1,
            theme: ThemeMode::default(),
            focus_layout: false,
            proxy: String::new(),
            follow_redirects: true,
            verify_tls: true,
            script_snippets: Vec::new(),
        }
    }
}

impl Settings {
    /// `true` when a change only takes effect after a restart.
    ///
    /// Theme and layout are live Slint properties. The 模板 menu reads the
    /// current script snippets whenever it opens.
    pub fn needs_restart(&self, previous: &Settings) -> bool {
        self.proxy != previous.proxy
            || self.follow_redirects != previous.follow_redirects
            || self.verify_tls != previous.verify_tls
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_light_and_permissive() {
        let settings = Settings::default();
        assert_eq!(settings.theme, ThemeMode::Light);
        assert!(!settings.focus_layout);
        assert!(settings.follow_redirects);
        assert!(settings.verify_tls);
        assert!(settings.proxy.is_empty());
    }

    #[test]
    fn all_palettes_round_trip_through_slint_and_settings_json() {
        for (index, mode) in [
            (0, ThemeMode::Dark),
            (1, ThemeMode::Light),
            (2, ThemeMode::Lagoon),
            (3, ThemeMode::SeaSalt),
            (4, ThemeMode::Pomelo),
            (5, ThemeMode::Terracotta),
        ] {
            assert_eq!(mode.as_index(), index);
            assert_eq!(ThemeMode::from_index(index), mode);
            let settings = Settings {
                theme: mode,
                focus_layout: true,
                ..Settings::default()
            };
            let value = serde_json::to_value(&settings).expect("serialise");
            assert_eq!(value["focusLayout"], true);
            let back: Settings = serde_json::from_value(value).expect("deserialise");
            assert_eq!(back, settings);
        }
        assert_eq!(ThemeMode::from_index(99), ThemeMode::Dark);
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = Settings {
            theme: ThemeMode::Light,
            proxy: "http://127.0.0.1:7890".to_string(),
            follow_redirects: false,
            verify_tls: false,
            ..Settings::default()
        };
        let text = serde_json::to_string(&settings).expect("serialise");
        let back: Settings = serde_json::from_str(&text).expect("deserialise");
        assert_eq!(back, settings);
    }

    #[test]
    fn a_partial_document_takes_the_defaults_for_what_it_omits() {
        // A file written by an earlier build must not fail to load.
        let dark: Settings = serde_json::from_str(r#"{ "theme": "dark" }"#).expect("deserialise");
        assert_eq!(dark.theme, ThemeMode::Dark);
        assert!(!dark.focus_layout);

        let text = r#"{ "theme": "light" }"#;
        let settings: Settings = serde_json::from_str(text).expect("deserialise");

        assert_eq!(settings.theme, ThemeMode::Light);
        assert!(!settings.focus_layout);
        assert!(
            settings.follow_redirects,
            "an omitted flag takes its default"
        );
        assert!(settings.verify_tls);
    }

    #[test]
    fn appearance_changes_need_no_restart() {
        let before = Settings::default();
        let after = Settings {
            theme: ThemeMode::SeaSalt,
            focus_layout: true,
            ..before.clone()
        };
        assert!(
            !after.needs_restart(&before),
            "appearance settings take effect immediately"
        );
    }

    #[test]
    fn a_proxy_change_needs_a_restart() {
        let before = Settings::default();
        let after = Settings {
            proxy: "http://127.0.0.1:7890".to_string(),
            ..before.clone()
        };
        assert!(after.needs_restart(&before));
    }

    #[test]
    fn a_redirect_or_tls_change_needs_a_restart() {
        let before = Settings::default();
        let no_redirects = Settings {
            follow_redirects: false,
            ..before.clone()
        };
        let no_tls = Settings {
            verify_tls: false,
            ..before.clone()
        };
        assert!(no_redirects.needs_restart(&before));
        assert!(no_tls.needs_restart(&before));
    }
}
