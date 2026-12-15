//! Ratatui theme color resolution from [`ThemeConfig`].

use ratatui::style::Color;

use crate::config::{ColorSpec, ThemeConfig, parse_color_spec};

/// Resolved Ratatui color palette used by TUI widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TuiTheme {
    pub accent: Color,
    pub text: Color,
    pub muted: Color,
    pub highlight_fg: Color,
    pub highlight_bg: Color,
    pub border_focused: Color,
    pub border_unfocused: Color,
    pub playing: Color,
    pub paused: Color,
    pub error: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub badge_bg: Color,
    pub badge_fg: Color,
    pub accent_secondary: Color,
    pub progress_filled: Color,
    pub progress_track: Color,
}

impl Default for TuiTheme {
    fn default() -> Self {
        Self::from_config(&ThemeConfig::default())
    }
}

impl TuiTheme {
    /// Converts a [`ThemeConfig`] into concrete Ratatui [`Color`] values,
    /// falling back to defaults for any unrecognized color string.
    pub fn from_config(config: &ThemeConfig) -> Self {
        Self {
            accent: resolve_color(&config.accent, Color::Cyan),
            text: resolve_color(&config.text, Color::White),
            muted: resolve_color(&config.muted, Color::DarkGray),
            highlight_fg: resolve_color(&config.highlight_fg, Color::Black),
            highlight_bg: resolve_color(&config.highlight_bg, Color::Cyan),
            border_focused: resolve_color(&config.border_focused, Color::Cyan),
            border_unfocused: resolve_color(&config.border_unfocused, Color::DarkGray),
            playing: resolve_color(&config.playing, Color::Green),
            paused: resolve_color(&config.paused, Color::Yellow),
            error: resolve_color(&config.error, Color::Red),
            surface: resolve_color(&config.surface, Color::Reset),
            surface_alt: resolve_color(&config.surface_alt, Color::Rgb(20, 24, 32)),
            badge_bg: resolve_color(&config.badge_bg, Color::Rgb(27, 38, 56)),
            badge_fg: resolve_color(&config.badge_fg, Color::LightCyan),
            accent_secondary: resolve_color(&config.accent_secondary, Color::LightBlue),
            progress_filled: resolve_color(&config.progress_filled, Color::Cyan),
            progress_track: resolve_color(&config.progress_track, Color::DarkGray),
        }
    }
}

fn resolve_color(raw: &str, fallback: Color) -> Color {
    match parse_color_spec(raw) {
        Ok(ColorSpec::Black) => Color::Black,
        Ok(ColorSpec::Red) => Color::Red,
        Ok(ColorSpec::Green) => Color::Green,
        Ok(ColorSpec::Yellow) => Color::Yellow,
        Ok(ColorSpec::Blue) => Color::Blue,
        Ok(ColorSpec::Magenta) => Color::Magenta,
        Ok(ColorSpec::Cyan) => Color::Cyan,
        Ok(ColorSpec::Gray) => Color::Gray,
        Ok(ColorSpec::DarkGray) => Color::DarkGray,
        Ok(ColorSpec::White) => Color::White,
        Ok(ColorSpec::LightRed) => Color::LightRed,
        Ok(ColorSpec::LightGreen) => Color::LightGreen,
        Ok(ColorSpec::LightYellow) => Color::LightYellow,
        Ok(ColorSpec::LightBlue) => Color::LightBlue,
        Ok(ColorSpec::LightMagenta) => Color::LightMagenta,
        Ok(ColorSpec::LightCyan) => Color::LightCyan,
        Ok(ColorSpec::Rgb(r, g, b)) => Color::Rgb(r, g, b),
        Ok(ColorSpec::Reset) => Color::Reset,
        Err(_) => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ThemePreset;

    #[test]
    fn resolves_semantic_surface_badge_and_progress_tokens_across_presets() {
        for preset in ThemePreset::BUILTIN {
            let cfg = ThemeConfig::from_preset(preset);
            cfg.validate().unwrap();
            let resolved = TuiTheme::from_config(&cfg);
            assert_eq!(resolved.surface, Color::Reset);
            assert_ne!(resolved.progress_filled, resolved.progress_track);
            assert_ne!(resolved.badge_fg, resolved.badge_bg);
        }
    }

    #[test]
    fn cycles_through_all_built_in_presets_including_modern_rgb_palettes() {
        let mut seen = Vec::new();
        let mut cursor = ThemePreset::Midnight;
        for _ in 0..ThemePreset::BUILTIN.len() {
            seen.push(cursor);
            cursor = cursor.next();
        }
        assert_eq!(seen.len(), 9);
        assert_eq!(cursor, ThemePreset::Midnight);
        assert!(matches!(
            TuiTheme::from_config(&ThemeConfig::from_preset(ThemePreset::Catppuccin)).accent,
            Color::Rgb(_, _, _)
        ));
        assert!(matches!(
            TuiTheme::from_config(&ThemeConfig::from_preset(ThemePreset::Nord)).accent,
            Color::Rgb(_, _, _)
        ));
        assert!(matches!(
            TuiTheme::from_config(&ThemeConfig::from_preset(ThemePreset::TokyoNight)).accent,
            Color::Rgb(_, _, _)
        ));
        assert!(matches!(
            TuiTheme::from_config(&ThemeConfig::from_preset(ThemePreset::Gruvbox)).accent,
            Color::Rgb(_, _, _)
        ));
    }
}
