//! Active playback queue view renderer.

use std::path::Path;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, ListItem};

use super::super::TuiState;
use super::super::layout::{render_empty_section, render_selectable_list, visible_list_window};

pub(crate) fn render_queue(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    viewport_rows: usize,
    is_focused: bool,
) {
    if state.queue.is_empty() {
        render_empty_section(
            frame,
            area,
            block,
            "Playback queue is empty.",
            "Select a track in Library, Favorites, or Recently Played and press 'a' to queue it.",
            &state.theme,
        );
        return;
    }

    let current = state.queue.current_index;
    let selected = state.selected_queue_index();
    let (window, win_selected) =
        visible_list_window(state.queue.tracks.len(), selected, viewport_rows);
    let window_start = window.start;
    let items: Vec<ListItem> = state.queue.tracks[window]
        .iter()
        .enumerate()
        .map(|(local_idx, path)| {
            let index = window_start + local_idx;
            let is_current = current == Some(index);
            let marker = if is_current { "> " } else { "  " };
            let name = Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            let suffix = if is_current { "  [playing]" } else { "" };

            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{marker}{:>2}. ", index + 1),
                    Style::default().fg(state.theme.muted),
                ),
                Span::styled(
                    name,
                    if is_current {
                        Style::default()
                            .fg(state.theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(state.theme.text)
                    },
                ),
                Span::styled(suffix, Style::default().fg(state.theme.playing)),
            ]))
        })
        .collect();

    render_selectable_list(
        frame,
        area,
        block,
        items,
        win_selected,
        is_focused,
        &state.theme,
    );
}
