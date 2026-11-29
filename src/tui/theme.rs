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
        Err(_) => fallback,
    }
}
