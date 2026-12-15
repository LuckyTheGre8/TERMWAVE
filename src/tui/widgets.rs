//! Reusable styled Ratatui container, pill badge, key-hint, and text helpers.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Borders, Padding};

use super::theme::TuiTheme;

/// Creates a rounded-border container panel with horizontal inner padding.
pub fn rounded_panel<'a>(title: impl Into<String>, focused: bool, theme: &TuiTheme) -> Block<'a> {
    let title_str = title.into();
    let border_color = if focused {
        theme.border_focused
    } else {
        theme.border_unfocused
    };
    let title_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    };

    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .padding(Padding::horizontal(1))
        .title(Span::styled(format!(" {title_str} "), title_style))
}

/// Renders a compact padded pill badge with explicit foreground/background colors.
pub fn pill_badge(label: &str, fg: Color, bg: Color) -> Span<'static> {
    Span::styled(
        format!(" {label} "),
        Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
    )
}

/// Renders a pill badge styled with the active theme's badge palette.
pub fn theme_pill(label: &str, theme: &TuiTheme) -> Span<'static> {
    pill_badge(label, theme.badge_fg, theme.badge_bg)
}

/// Renders formatted `(key, description)` hints cleanly for footers and overlays.
pub fn key_hint_spans(pairs: &[(&str, &str)], theme: &TuiTheme) -> Vec<Span<'static>> {
    let mut spans = Vec::with_capacity(pairs.len() * 4);
    for (idx, (key, desc)) in pairs.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled("  •  ", Style::default().fg(theme.muted)));
        }
        spans.push(Span::styled(
            format!(" {key} "),
            Style::default()
                .fg(theme.badge_fg)
                .bg(theme.badge_bg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {desc}"),
            Style::default().fg(theme.muted),
        ));
    }
    spans
}

/// Truncates `text` cleanly at a UTF-8 character boundary to at most `max_chars` characters,
/// appending `…` when truncated (`max_chars >= 2`).
pub fn fit_text(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_text_truncates_utf8_multibyte_strings_safely() {
        assert_eq!(fit_text("hello", 0), "");
        assert_eq!(fit_text("hello", 1), "…");
        assert_eq!(fit_text("hello", 5), "hello");
        assert_eq!(fit_text("Miles Davis — So What", 12), "Miles Davis…");
        assert_eq!(fit_text("好き好き大好き", 4), "好き好…");
        assert_eq!(fit_text("Café ☕ FLAC", 6), "Café …");
    }

    #[test]
    fn builds_rounded_panel_pill_badges_and_key_hint_spans() {
        let theme = TuiTheme::default();
        let _panel = rounded_panel("Library", true, &theme);

        let pill = pill_badge("BIT-PERFECT", theme.highlight_fg, theme.playing);
        assert_eq!(pill.content.as_ref(), " BIT-PERFECT ");
        assert_eq!(pill.style.fg, Some(theme.highlight_fg));
        assert_eq!(pill.style.bg, Some(theme.playing));

        let theme_p = theme_pill("24/96", &theme);
        assert_eq!(theme_p.style.bg, Some(theme.badge_bg));

        let hints = key_hint_spans(&[("Enter", "Play"), ("/", "Search")], &theme);
        let joined: String = hints.iter().map(|s| s.content.as_ref()).collect();
        assert!(joined.contains(" Enter "));
        assert!(joined.contains("Play"));
        assert!(joined.contains(" / "));
        assert!(joined.contains("Search"));
    }
}
