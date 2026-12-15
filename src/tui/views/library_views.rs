//! Library, Albums, Artists, Favorites, Recently Played, Search, and Settings view renderers.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, ListItem, Paragraph};

use super::super::TuiState;
use super::super::layout::{
    NavSection, format_duration_ms, render_empty_section, render_selectable_list,
    track_display_title, visible_list_window,
};
use super::super::search::SearchResultItem;

pub(crate) fn render_library(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    viewport_rows: usize,
    is_focused: bool,
) {
    if state.library.tracks.is_empty() {
        render_empty_section(
            frame,
            area,
            block,
            "No tracks indexed in library yet.",
            "Scan a music directory into the library database to browse tracks.",
            &state.theme,
        );
        return;
    }
    let selected = state.library.selected_index(NavSection::Library);
    let (window, win_selected) =
        visible_list_window(state.library.tracks.len(), selected, viewport_rows);
    let items: Vec<ListItem> = state.library.tracks[window]
        .iter()
        .map(|track| {
            let title = track_display_title(track.title.as_deref(), &track.source_path);
            let artist = track.artist.as_deref().unwrap_or("Unknown Artist");
            let album = track.album.as_deref().unwrap_or("Unknown Album");
            let dur = format_duration_ms(track.duration_ms);
            ListItem::new(Line::from(vec![
                Span::styled(title, Style::default().fg(state.theme.text)),
                Span::styled(
                    format!("  —  {artist}  [{album}]  ({dur})"),
                    Style::default().fg(state.theme.muted),
                ),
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

pub(crate) fn render_albums(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    viewport_rows: usize,
    is_focused: bool,
) {
    if state.library.albums.is_empty() {
        render_empty_section(
            frame,
            area,
            block,
            "No albums indexed in library yet.",
            "Albums appear automatically when tagged tracks are scanned.",
            &state.theme,
        );
        return;
    }
    let selected = state.library.selected_index(NavSection::Albums);
    let (window, win_selected) =
        visible_list_window(state.library.albums.len(), selected, viewport_rows);
    let items: Vec<ListItem> = state.library.albums[window]
        .iter()
        .map(|album| {
            let year = album
                .release_year
                .map_or_else(String::new, |y| format!(" ({y})"));
            let count = state.library.track_count_for_album(album.id);
            ListItem::new(Line::from(vec![
                Span::styled(album.name.as_str(), Style::default().fg(state.theme.text)),
                Span::styled(
                    format!("{year}  —  {count} track(s)"),
                    Style::default().fg(state.theme.muted),
                ),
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

pub(crate) fn render_artists(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    viewport_rows: usize,
    is_focused: bool,
) {
    if state.library.artists.is_empty() {
        render_empty_section(
            frame,
            area,
            block,
            "No artists indexed in library yet.",
            "Artists appear automatically when tagged tracks are scanned.",
            &state.theme,
        );
        return;
    }
    let selected = state.library.selected_index(NavSection::Artists);
    let (window, win_selected) =
        visible_list_window(state.library.artists.len(), selected, viewport_rows);
    let items: Vec<ListItem> = state.library.artists[window]
        .iter()
        .map(|artist| {
            let count = state.library.track_count_for_artist(artist.id);
            ListItem::new(Line::from(vec![
                Span::styled(artist.name.as_str(), Style::default().fg(state.theme.text)),
                Span::styled(
                    format!("  —  {count} track(s)"),
                    Style::default().fg(state.theme.muted),
                ),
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

pub(crate) fn render_favorites(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    viewport_rows: usize,
    is_focused: bool,
) {
    if state.library.favorites.is_empty() {
        render_empty_section(
            frame,
            area,
            block,
            "No favorite tracks yet.",
            "Mark tracks as favorites to access them quickly here.",
            &state.theme,
        );
        return;
    }
    let selected = state.library.selected_index(NavSection::Favorites);
    let (window, win_selected) =
        visible_list_window(state.library.favorites.len(), selected, viewport_rows);
    let items: Vec<ListItem> = state.library.favorites[window]
        .iter()
        .map(|fav| {
            let title = track_display_title(fav.track.title.as_deref(), &fav.track.source_path);
            let artist = fav.track.artist.as_deref().unwrap_or("Unknown Artist");
            let missing = if fav.file_exists { "" } else { " [missing]" };
            ListItem::new(Line::from(vec![
                Span::styled("* ", Style::default().fg(state.theme.paused)),
                Span::styled(title, Style::default().fg(state.theme.text)),
                Span::styled(
                    format!("  —  {artist}{missing}"),
                    Style::default().fg(state.theme.muted),
                ),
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

pub(crate) fn render_recently_played(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    viewport_rows: usize,
    is_focused: bool,
) {
    if state.library.recently_played.is_empty() {
        render_empty_section(
            frame,
            area,
            block,
            "No recently played tracks.",
            "Playback history entries will appear here after listening.",
            &state.theme,
        );
        return;
    }
    let selected = state.library.selected_index(NavSection::RecentlyPlayed);
    let (window, win_selected) =
        visible_list_window(state.library.recently_played.len(), selected, viewport_rows);
    let items: Vec<ListItem> = state.library.recently_played[window]
        .iter()
        .map(|entry| {
            let title = track_display_title(entry.track.title.as_deref(), &entry.track.source_path);
            let artist = entry.track.artist.as_deref().unwrap_or("Unknown Artist");
            let dur = format_duration_ms(Some(entry.playback_duration_ms));
            ListItem::new(Line::from(vec![
                Span::styled(title, Style::default().fg(state.theme.text)),
                Span::styled(
                    format!("  —  {artist}  (played {dur})"),
                    Style::default().fg(state.theme.muted),
                ),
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

pub(crate) fn render_search(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    is_focused: bool,
) {
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(1)])
        .split(inner);

    let cursor_glyph = if state.text_input_active { "_" } else { "" };
    let input_title = if state.text_input_active {
        "Query (typing — Enter/Esc to browse results)"
    } else {
        "Query ('/' to edit)"
    };
    let input_border = if state.text_input_active {
        Style::default().fg(state.theme.paused)
    } else {
        Style::default().fg(state.theme.border_unfocused)
    };
    let input = Paragraph::new(format!("> {}{cursor_glyph}", state.search.query)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(input_border)
            .title(input_title),
    );
    frame.render_widget(input, chunks[0]);

    let results_block = Block::default().borders(Borders::NONE);
    if state.search.query.trim().is_empty() {
        render_empty_section(
            frame,
            chunks[1],
            results_block,
            "Type to search tracks, artists, and albums.",
            "Press '/' to focus search input, Up/Down to navigate, 'a' to enqueue.",
            &state.theme,
        );
        return;
    }
    if state.search.is_empty() {
        render_empty_section(
            frame,
            chunks[1],
            results_block,
            &format!("No matching results for '{}'.", state.search.query),
            "Try a shorter or partial query.",
            &state.theme,
        );
        return;
    }

    let results_viewport = usize::from(chunks[1].height).max(1);
    let (window, win_selected) = visible_list_window(
        state.search.items.len(),
        state.search.selected_index(),
        results_viewport,
    );
    let items: Vec<ListItem> = state.search.items[window]
        .iter()
        .map(|item| {
            let badge = format!("[{}] ", item.category_label());
            let badge_color = match item.category_label() {
                "Track" => state.theme.accent,
                "Artist" => state.theme.playing,
                _ => state.theme.paused,
            };
            let detail = match item {
                SearchResultItem::Track(t) => {
                    let artist = t.artist.as_deref().unwrap_or("Unknown Artist");
                    let album = t.album.as_deref().unwrap_or("Unknown Album");
                    format!("  —  {artist}  [{album}]")
                }
                SearchResultItem::Artist(_) => String::new(),
                SearchResultItem::Album(a) => a
                    .release_year
                    .map_or_else(String::new, |y| format!("  ({y})")),
            };
            ListItem::new(Line::from(vec![
                Span::styled(badge, Style::default().fg(badge_color)),
                Span::styled(item.display_title(), Style::default().fg(state.theme.text)),
                Span::styled(detail, Style::default().fg(state.theme.muted)),
            ]))
        })
        .collect();

    render_selectable_list(
        frame,
        chunks[1],
        results_block,
        items,
        win_selected,
        is_focused,
        &state.theme,
    );
}

pub(crate) fn render_settings(frame: &mut Frame, area: Rect, block: Block<'_>, state: &TuiState) {
    let lines = vec![
        Line::from(Span::styled(
            "Themes & Preferences",
            Style::default()
                .fg(state.theme.text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("Theme Preset:   ", Style::default().fg(state.theme.muted)),
            Span::styled(
                state.config.theme.preset.to_string(),
                Style::default()
                    .fg(state.theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("Colors:         ", Style::default().fg(state.theme.muted)),
            Span::styled(
                format!(
                    "accent={}  playing={}  paused={}  error={}",
                    state.config.theme.accent,
                    state.config.theme.playing,
                    state.config.theme.paused,
                    state.config.theme.error
                ),
                Style::default().fg(state.theme.text),
            ),
        ]),
        Line::from(vec![
            Span::styled("Playback:       ", Style::default().fg(state.theme.muted)),
            Span::styled(
                format!(
                    "Default Vol {}%  |  Seek Step {}s",
                    state.config.playback.default_volume_percent,
                    state.config.playback.seek_step_secs
                ),
                Style::default().fg(state.theme.text),
            ),
        ]),
        Line::from(vec![
            Span::styled("ReplayGain:     ", Style::default().fg(state.theme.muted)),
            Span::styled(
                format!(
                    "{}  |  Preamp {:+.1} dB  |  Clip Guard: {}  [y / v / {{ }}]",
                    state.config.playback.replay_gain.mode,
                    state.config.playback.replay_gain.preamp_db,
                    if state.config.playback.replay_gain.prevent_clipping {
                        "On"
                    } else {
                        "Off"
                    }
                ),
                Style::default().fg(state.theme.text),
            ),
        ]),
        Line::from(vec![
            Span::styled("Equalizer:      ", Style::default().fg(state.theme.muted)),
            Span::styled(
                format!(
                    "{}  |  Preset: {}  |  Band {}: {} ({:+.1} dB)  [e / x / , . / < >]",
                    if state.config.playback.equalizer.enabled {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                    state.config.playback.equalizer.preset,
                    state.selected_eq_band + 1,
                    crate::audio::EQ_BAND_LABELS[state.selected_eq_band],
                    state.config.playback.equalizer.band_gains_db[state.selected_eq_band],
                ),
                Style::default().fg(state.theme.text),
            ),
        ]),
        Line::from(
            crate::audio::EQ_BAND_LABELS
                .iter()
                .enumerate()
                .map(|(idx, label)| {
                    let gain = state.config.playback.equalizer.band_gains_db[idx];
                    let style = if idx == state.selected_eq_band {
                        Style::default()
                            .fg(state.theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(state.theme.muted)
                    };
                    Span::styled(format!("[{label}:{gain:+.0}] "), style)
                })
                .collect::<Vec<_>>(),
        ),
        Line::from(vec![
            Span::styled("Shortcuts:      ", Style::default().fg(state.theme.muted)),
            Span::styled(
                format!(
                    "Quit '{}'  |  Search '{}'  |  Library '{}'  |  Help '{}'",
                    state.config.keybindings.quit,
                    state.config.keybindings.open_search,
                    state.config.keybindings.open_library,
                    state.config.keybindings.toggle_help
                ),
                Style::default().fg(state.theme.text),
            ),
        ]),
        Line::from(vec![
            Span::styled("Config File:    ", Style::default().fg(state.theme.muted)),
            Span::styled(
                crate::config::AppConfig::default_config_path()
                    .display()
                    .to_string(),
                Style::default().fg(state.theme.muted),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Press 't' or Enter to cycle theme preset",
            Style::default().fg(state.theme.accent),
        )),
    ];
    let panel = Paragraph::new(lines)
        .alignment(Alignment::Left)
        .block(block);
    frame.render_widget(panel, area);
}
