//! Modal overlay renderers (keyboard help cheatsheet, drawers, and dialogs).

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use super::super::keymap::DOCUMENTED_SHORTCUTS;
use super::super::theme::TuiTheme;

pub(crate) fn render_help_overlay(frame: &mut Frame, area: Rect, theme: &TuiTheme) {
    let width = area.width.saturating_sub(6).min(68).max(20.min(area.width));
    let height = area
        .height
        .saturating_sub(4)
        .min((DOCUMENTED_SHORTCUTS.len() as u16) + 5)
        .max(5.min(area.height));
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let popup = Rect::new(x, y, width, height);

    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line> = DOCUMENTED_SHORTCUTS
        .iter()
        .map(|s| {
            Line::from(vec![
                Span::styled(
                    format!("{:<18}", s.key),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<15}", format!("[{}]", s.scope)),
                    Style::default().fg(theme.paused),
                ),
                Span::styled(s.description, Style::default().fg(theme.text)),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Press ?, Esc, or q to close help",
        Style::default().fg(theme.muted),
    )));

    let help = Paragraph::new(lines).alignment(Alignment::Left).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.border_focused))
            .title(Span::styled(
                "Keyboard Shortcuts",
                Style::default().fg(theme.accent),
            )),
    );
    frame.render_widget(help, popup);
}
