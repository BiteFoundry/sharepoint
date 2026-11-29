//! Semantic multi-depth color & style tokens for the SharePoint / OneDrive TUI.
//!
//! Embeds [`bitefoundry_theme::SemanticStyles`] via `Deref` for core palette fields and style
//! builders while preserving SharePoint's exact legacy preset tokens and Microsoft Graph presence
//! indicators.

use std::{ops::Deref, path::Path};

use bitefoundry_theme::{NamedThemeResolution, SemanticStyles, TerminalColorTier, ThemeTokens};
use ratatui::style::{Color, Style};

use crate::config::ThemePreset;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub styles: SemanticStyles,
    // SharePoint / M365-specific accents & actively-used legacy aliases
    pub bg_mention_me: Color,
    pub bg_reaction_me: Color,
    pub fg_mention_me: Color,
    pub own: Color,
    pub unread: Color,
    pub unread_divider: Color,
    pub reply: Color,
    pub date_separator: Color,
    pub toast: Color,
    pub code_bg: Color,
    pub subject: Color,
    pub fg: Color,
    pub muted: Color,
}

impl Deref for Theme {
    type Target = SemanticStyles;

    fn deref(&self) -> &Self::Target {
        &self.styles
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::midnight_dark()
    }
}

impl Theme {
    /// Constructs a SharePoint / OneDrive [`Theme`] from shared [`ThemeTokens`].
    pub fn from_tokens(t: &ThemeTokens) -> Self {
        let (bg_mention_me, _) = t.mention_colors();
        let bg_reaction_me = if t.no_color {
            Color::Reset
        } else if t.ansi16_only {
            Color::Blue
        } else if t.tag_bg != Color::Reset {
            t.tag_bg
        } else {
            t.bg_selected
        };
        let fg_mention_me = if t.no_color {
            Color::Reset
        } else if t.ansi16_only {
            Color::Black
        } else if t.is_light {
            Color::Rgb(124, 45, 18)
        } else {
            t.warning
        };
        Self {
            styles: SemanticStyles::from_tokens(t),
            bg_mention_me,
            bg_reaction_me,
            fg_mention_me,
            own: t.accent_soft,
            unread: t.tag_fg,
            unread_divider: t.error,
            reply: t.accent,
            date_separator: t.divider,
            toast: t.toast_color(),
            code_bg: t.bg_code,
            subject: t.accent_soft,
            fg: t.fg_primary,
            muted: t.fg_muted,
        }
    }

    /// Exports this [`Theme`] as shared [`ThemeTokens`] for `bitefoundry-theme` widgets.
    pub fn to_tokens(&self) -> ThemeTokens {
        self.styles.tokens().clone()
    }

    /// Resolves the active theme with precedence:
    /// `NO_COLOR` > `cli_override` (`--theme`) > persisted `theme_name` > legacy `preset`.
    pub fn resolve_theme(
        preset: ThemePreset,
        theme_name: Option<&str>,
        cli_override: Option<&str>,
        config_dir: &Path,
    ) -> Self {
        match bitefoundry_theme::resolve_named_theme(cli_override, theme_name, config_dir) {
            NamedThemeResolution::NoColor => Self::no_color(),
            NamedThemeResolution::Auto => Self::detect(ThemePreset::Auto),
            NamedThemeResolution::Resolved(tokens) => Self::from_tokens(&tokens),
            NamedThemeResolution::Unresolved => Self::detect(preset),
        }
    }

    /// Detects terminal color capabilities when `preset == ThemePreset::Auto`, or applies explicit preset.
    pub fn detect(preset: ThemePreset) -> Self {
        if preset == ThemePreset::NoColor || bitefoundry_theme::is_no_color_env() {
            return Self::no_color();
        }
        match preset {
            ThemePreset::Dark => Self::midnight_dark(),
            ThemePreset::Light => Self::daylight_light(),
            ThemePreset::Ansi256 => Self::ansi256(),
            ThemePreset::Ansi16 => Self::ansi16(),
            ThemePreset::NoColor => Self::no_color(),
            ThemePreset::Auto => match bitefoundry_theme::detect_terminal_tier() {
                TerminalColorTier::TrueColor => Self::midnight_dark(),
                TerminalColorTier::Ansi256 => Self::ansi256(),
                TerminalColorTier::Ansi16 => Self::ansi16(),
                TerminalColorTier::NoColor => Self::no_color(),
            },
        }
    }

    pub fn midnight_dark() -> Self {
        let mut theme =
            Self::from_tokens(&bitefoundry_theme::midnight_dark().with_transparent_canvas());
        theme.own = Color::Rgb(125, 207, 255);
        theme.bg_reaction_me = Color::Rgb(36, 52, 77);
        theme.fg_mention_me = Color::Rgb(255, 203, 107);
        theme
    }

    pub fn daylight_light() -> Self {
        let mut theme =
            Self::from_tokens(&bitefoundry_theme::daylight_light().with_transparent_canvas());
        theme.own = Color::Rgb(11, 114, 133);
        theme.unread = Color::Rgb(103, 65, 217);
        theme.unread_divider = Color::Rgb(224, 49, 49);
        theme.bg_reaction_me = Color::Rgb(215, 231, 255);
        theme
    }

    pub fn ansi256() -> Self {
        let mut theme = Self::from_tokens(&bitefoundry_theme::ansi256());
        theme.own = Color::Indexed(81);
        theme.reply = Color::Indexed(75);
        theme.bg_mention_me = Color::Indexed(58);
        theme.bg_reaction_me = Color::Indexed(24);
        theme.fg_mention_me = Color::Indexed(221);
        theme
    }

    pub fn ansi16() -> Self {
        let mut theme = Self::from_tokens(&bitefoundry_theme::ansi16());
        theme.reply = Color::Blue;
        theme.unread_divider = Color::LightRed;
        theme
    }

    pub fn no_color() -> Self {
        Self::from_tokens(&bitefoundry_theme::no_color())
    }

    /// Non-destructive selection style: tints background without clobbering child span foreground colors.
    pub fn selection(&self) -> Style {
        self.styles.row_selection_style()
    }

    pub fn reaction_style(&self, me_reacted: bool) -> Style {
        self.styles
            .reaction_pill_style(me_reacted, self.bg_reaction_me)
    }

    /// Maps Microsoft Graph presence availability to a colorblind-safe glyph and color.
    pub fn presence_indicator(&self, availability: Option<&str>) -> (&'static str, Color) {
        match availability {
            Some("Available" | "AvailableIdle") => ("●", self.success),
            Some("Busy" | "BusyIdle") => ("●", self.error),
            Some("DoNotDisturb") => ("⊘", self.error),
            Some("Away" | "BeRightBack") => ("◐", self.warning),
            _ => ("○", self.fg_muted),
        }
    }
}

/// Formats the human-readable label for the currently selected theme name or legacy preset.
pub fn theme_display_label(theme_name: Option<&str>, theme_preset: ThemePreset) -> String {
    if let Some(name) = theme_name.map(str::trim).filter(|s| !s.is_empty()) {
        return bitefoundry_theme::display_label_for(name);
    }
    theme_preset.label().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn author_colors_are_stable_and_empty_safe() {
        let theme = Theme::default();
        assert_eq!(
            theme.author("alice@contoso.com"),
            theme.author("alice@contoso.com")
        );
        let _ = theme.author("");
    }

    #[test]
    fn presence_indicators_map_teams_states_with_accessible_glyphs() {
        let theme = Theme::default();
        assert_eq!(
            theme.presence_indicator(Some("Available")),
            ("●", theme.success)
        );
        assert_eq!(theme.presence_indicator(Some("Busy")), ("●", theme.error));
        assert_eq!(
            theme.presence_indicator(Some("DoNotDisturb")),
            ("⊘", theme.error)
        );
        assert_eq!(theme.presence_indicator(Some("Away")), ("◐", theme.warning));
        assert_eq!(
            theme.presence_indicator(Some("Offline")),
            ("○", theme.fg_muted)
        );
        assert_eq!(theme.presence_indicator(None), ("○", theme.fg_muted));
    }

    #[test]
    fn selection_preserves_child_foreground_and_border_uses_accents() {
        let theme = Theme::default();
        assert_eq!(theme.selection().fg, None);
        assert_eq!(theme.selection().bg, Some(theme.bg_selected));
        assert_ne!(theme.border_style(true).fg, theme.border_style(false).fg);
    }

    #[test]
    fn presets_construct_cleanly() {
        assert!(!Theme::detect(ThemePreset::Dark).no_color);
        assert!(!Theme::detect(ThemePreset::Light).no_color);
        assert!(!Theme::detect(ThemePreset::Ansi256).no_color);
        assert!(Theme::detect(ThemePreset::Ansi16).ansi16_only);
        assert!(Theme::detect(ThemePreset::NoColor).no_color);
    }

    #[test]
    fn from_tokens_and_to_tokens_preserve_core_palette() {
        for tokens in [
            bitefoundry_theme::dracula(),
            bitefoundry_theme::daylight_light(),
            bitefoundry_theme::terminal_default(),
            bitefoundry_theme::ansi16(),
            bitefoundry_theme::no_color(),
        ] {
            let theme = Theme::from_tokens(&tokens);
            assert_eq!(theme.no_color, tokens.no_color);
            assert_eq!(theme.ansi16_only, tokens.ansi16_only);
            assert_eq!(theme.bg_canvas, tokens.bg_canvas);
            assert_eq!(theme.bg_sidebar, tokens.bg_sidebar);
            assert_eq!(theme.fg_primary, tokens.fg_primary);
            assert_eq!(theme.accent, tokens.accent);
            assert_eq!(theme.error, tokens.error);
            assert_eq!(theme.author_palette, tokens.author_palette);

            let roundtrip = theme.to_tokens();
            assert_eq!(roundtrip.no_color, tokens.no_color);
            assert_eq!(roundtrip.ansi16_only, tokens.ansi16_only);
            assert_eq!(roundtrip.bg_canvas, tokens.bg_canvas);
            assert_eq!(roundtrip.bg_sidebar, tokens.bg_sidebar);
            assert_eq!(roundtrip.fg_primary, tokens.fg_primary);
            assert_eq!(roundtrip.accent, tokens.accent);
            assert_eq!(roundtrip.author_palette, tokens.author_palette);
        }
    }

    #[tokio::test]
    async fn resolve_theme_covers_builtin_default_user_toml_cli_override_and_no_color() {
        let _lock = crate::config::TEST_ENV_LOCK.lock().await;
        let _clear_no_color = crate::config::EnvVarGuard::set(&[("NO_COLOR", None)]);

        let tmp = tempfile::tempdir().expect("tempdir");
        let themes_dir = tmp.path().join("themes");
        std::fs::create_dir_all(&themes_dir).expect("create themes dir");
        std::fs::write(
            themes_dir.join("acme-custom.toml"),
            "name = \"Acme Custom\"\nbase = \"nord\"\naccent = \"#ff3399\"\n",
        )
        .expect("write custom theme");

        // 1. Built-in named theme
        let dracula = Theme::resolve_theme(ThemePreset::Dark, Some("dracula"), None, tmp.path());
        let expected_dracula = Theme::from_tokens(&bitefoundry_theme::dracula());
        assert_eq!(dracula.accent, expected_dracula.accent);
        assert_eq!(dracula.bg_sidebar, expected_dracula.bg_sidebar);
        assert_eq!(dracula.fg_primary, expected_dracula.fg_primary);

        // 2. Terminal inherit (`default`)
        let term = Theme::resolve_theme(ThemePreset::Dark, Some("default"), None, tmp.path());
        assert!(!term.no_color);
        assert_eq!(term.bg_canvas, Color::Reset);
        assert_eq!(term.bg_sidebar, Color::Reset);
        assert_eq!(term.fg_primary, Color::Reset);

        // 3. Drop-in user `.toml` theme in tempdir
        let custom = Theme::resolve_theme(ThemePreset::Dark, Some("acme-custom"), None, tmp.path());
        assert_eq!(custom.accent, Color::Rgb(255, 51, 153));
        assert_eq!(custom.error, bitefoundry_theme::nord().error);

        // 4. `--theme` CLI override takes precedence over persisted `theme_name`
        let cli_wins = Theme::resolve_theme(
            ThemePreset::Dark,
            Some("nord"),
            Some("catppuccin-mocha"),
            tmp.path(),
        );
        let expected_catppuccin = Theme::from_tokens(&bitefoundry_theme::catppuccin_mocha());
        assert_eq!(cli_wins.accent, expected_catppuccin.accent);
        assert_eq!(cli_wins.bg_sidebar, expected_catppuccin.bg_sidebar);

        // 5. `NO_COLOR` overrides everything including `--theme`
        let _set_no_color = crate::config::EnvVarGuard::set(&[("NO_COLOR", Some("1"))]);
        let mono =
            Theme::resolve_theme(ThemePreset::Dark, Some("nord"), Some("dracula"), tmp.path());
        assert!(mono.no_color);
        assert_eq!(mono.accent, Color::Reset);
        assert_eq!(mono.fg_primary, Color::Reset);
    }

    #[test]
    fn config_theme_name_preserves_legacy_preset_compatibility() {
        let legacy: crate::config::AppConfig =
            toml::from_str("theme = \"light\"\n").expect("parse legacy config");
        assert_eq!(legacy.theme, ThemePreset::Light);
        assert_eq!(legacy.theme_name, None);
        let serialized = toml::to_string_pretty(&legacy).expect("serialize legacy config");
        assert!(!serialized.contains("theme_name"));

        let named: crate::config::AppConfig =
            toml::from_str("theme = \"dark\"\ntheme_name = \"tokyo-night\"\n")
                .expect("parse named theme config");
        assert_eq!(named.theme, ThemePreset::Dark);
        assert_eq!(named.theme_name.as_deref(), Some("tokyo-night"));
    }
}
