//! Saved playlists split-pane view renderer.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, ListItem, Paragraph};

use super::super::browser::PlaylistFocusPane;
use super::super::layout::{
    format_duration_ms, render_empty_section, render_selectable_list, visible_list_window,
};
use super::super::{PlaylistPromptMode, TuiState};

pub(crate) fn render_playlists(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    is_focused: bool,
) {
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let has_footer = state.playlist_prompt.is_some() || state.playlist_status.is_some();
    let (split_area, footer_area) = if has_footer && inner.height > 4 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(1)])
            .split(inner);
        (chunks[0], Some(chunks[1]))
    } else {
        (inner, None)
    };

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(split_area);

    let left_focused = is_focused && state.library.playlist_pane == PlaylistFocusPane::Playlists;
    let right_focused = is_focused && state.library.playlist_pane == PlaylistFocusPane::Tracks;

    let left_block = Block::default()
        .title(Span::styled(
            " Saved Playlists ",
            Style::default()
                .fg(if left_focused {
                    state.theme.accent
                } else {
                    state.theme.text
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if left_focused {
            state.theme.border_focused
        } else {
            state.theme.border_unfocused
        }));

    let left_rows = panes[0].height.saturating_sub(2) as usize;
    if state.library.playlists.is_empty() {
        render_empty_section(
            frame,
            panes[0],
            left_block,
            "No saved playlists yet.",
            "Press 'z' to create one or 'w' to save the active queue.",
            &state.theme,
        );
    } else {
        let selected = state.library.selected_playlist_index();
        let (window, win_selected) =
            visible_list_window(state.library.playlists.len(), selected, left_rows);
        let items: Vec<ListItem> = state.library.playlists[window]
            .iter()
            .map(|pl| {
                let suffix = if pl.track_count == 1 {
                    "1 track".to_string()
                } else {
                    format!("{} tracks", pl.track_count)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(pl.name.as_str(), Style::default().fg(state.theme.text)),
                    Span::styled(
                        format!("  ({suffix})"),
                        Style::default().fg(state.theme.muted),
                    ),
                ]))
            })
            .collect();
        render_selectable_list(
            frame,
            panes[0],
            left_block,
            items,
            win_selected,
            left_focused,
            &state.theme,
        );
    }

    let right_title = match state.library.selected_playlist() {
        Some(pl) => format!(" Tracks — {} ", pl.name),
        None => " Tracks ".to_string(),
    };
    let right_block = Block::default()
        .title(Span::styled(
            right_title,
            Style::default()
                .fg(if right_focused {
                    state.theme.accent
                } else {
                    state.theme.text
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if right_focused {
            state.theme.border_focused
        } else {
            state.theme.border_unfocused
        }));

    let right_rows = panes[1].height.saturating_sub(2) as usize;
    if state.library.selected_playlist().is_none() {
        render_empty_section(
            frame,
            panes[1],
            right_block,
            "No playlist selected.",
            "Create a playlist with 'z' or save the queue with 'w'.",
            &state.theme,
        );
    } else if state.library.playlist_tracks.is_empty() {
        render_empty_section(
            frame,
            panes[1],
            right_block,
            "Playlist is empty.",
            "Select a track in Library/Search and press 'b' to add it here.",
            &state.theme,
        );
    } else {
        let selected = state.library.selected_playlist_track_index();
        let (window, win_selected) =
            visible_list_window(state.library.playlist_tracks.len(), selected, right_rows);
        let items: Vec<ListItem> = state.library.playlist_tracks[window]
            .iter()
            .map(|entry| {
                let title = entry.track.title.as_deref().unwrap_or("Unknown Title");
                let artist = entry.track.artist.as_deref().unwrap_or("Unknown Artist");
                let duration = format_duration_ms(entry.track.duration_ms);
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{:>2}. ", entry.position + 1),
                        Style::default().fg(state.theme.muted),
                    ),
                    Span::styled(title, Style::default().fg(state.theme.text)),
                    Span::styled(
                        format!(" — {artist}  [{duration}]"),
                        Style::default().fg(state.theme.muted),
                    ),
                ]))
            })
            .collect();
        render_selectable_list(
            frame,
            panes[1],
            right_block,
            items,
            win_selected,
            right_focused,
            &state.theme,
        );
    }

    if let Some(footer) = footer_area {
        let footer_line = if let Some(prompt) = &state.playlist_prompt {
            let label = match prompt.mode {
                PlaylistPromptMode::Create => "New playlist: ",
                PlaylistPromptMode::Rename(_) => "Rename playlist: ",
                PlaylistPromptMode::SaveQueue => "Save queue as: ",
            };
            Line::from(vec![
                Span::styled(
                    label,
                    Style::default()
                        .fg(state.theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    prompt.buffer.as_str(),
                    Style::default().fg(state.theme.text),
                ),
                Span::styled(
                    "_  (Enter: confirm | Esc: cancel)",
                    Style::default().fg(state.theme.muted),
                ),
            ])
        } else if let Some(status) = &state.playlist_status {
            Line::from(Span::styled(
                status.as_str(),
                Style::default().fg(state.theme.paused),
            ))
        } else {
            Line::from("")
        };
        frame.render_widget(Paragraph::new(footer_line), footer);
    }
}
