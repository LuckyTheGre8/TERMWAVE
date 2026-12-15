//! Modal overlay renderers (keyboard help cheatsheet, drawers, and dialogs).

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use super::super::keymap::DOCUMENTED_SHORTCUTS;

pub(crate) fn render_help_overlay(frame: &mut Frame, area: Rect) {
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
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<15}", format!("[{}]", s.scope)),
                    Style::default().fg(Color::Yellow),
                ),
                Span::styled(s.description, Style::default().fg(Color::White)),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Press ?, Esc, or q to close help",
        Style::default().fg(Color::DarkGray),
    )));

    let help = Paragraph::new(lines).alignment(Alignment::Left).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title("Keyboard Shortcuts"),
    );
    frame.render_widget(help, popup);
}
