//! Responsive terminal dashboard layout and region rendering.

use std::ops::Range;
use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, LineGauge, List, ListItem, ListState, Paragraph};

use super::browser::PlaylistFocusPane;
use super::keymap::DOCUMENTED_SHORTCUTS;
use super::{NowPlayingInfo, PlaylistPromptMode, TuiState};

/// Primary navigation sections displayed in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavSection {
    /// Overview and quick summary.
    Home,
    /// All indexed tracks in the local library.
    #[default]
    Library,
    /// Browse by artist.
    Artists,
    /// Browse by album.
    Albums,
    /// User-curated playlists.
    Playlists,
    /// Active playback queue.
    Queue,
    /// Favorited tracks.
    Favorites,
    /// Recently played tracks.
    RecentlyPlayed,
    /// Interactive library search.
    Search,
    /// Application settings and themes.
    Settings,
}

impl NavSection {
    /// Ordered list of all navigation sections for the sidebar.
    pub const ALL: [Self; 10] = [
        Self::Home,
        Self::Library,
        Self::Artists,
        Self::Albums,
        Self::Playlists,
        Self::Queue,
        Self::Favorites,
        Self::RecentlyPlayed,
        Self::Search,
        Self::Settings,
    ];

    /// Human-readable label shown in the navigation sidebar.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Library => "Library",
            Self::Artists => "Artists",
            Self::Albums => "Albums",
            Self::Playlists => "Playlists",
            Self::Queue => "Queue",
            Self::Favorites => "Favorites",
            Self::RecentlyPlayed => "Recently Played",
            Self::Search => "Search",
            Self::Settings => "Settings",
        }
    }

    /// Brief description shown inside the main panel placeholder.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Home => "Welcome to Termwave — lossless-first terminal Hi-Fi music player.",
            Self::Library => "Indexed local music library tracks.",
            Self::Artists => "Browse library artists.",
            Self::Albums => "Browse library albums and release years.",
            Self::Playlists => "Manage and play saved playlists.",
            Self::Queue => "Inspect and reorder the active playback queue.",
            Self::Favorites => "Quick access to your favorited tracks.",
            Self::RecentlyPlayed => "Tracks played in recent listening sessions.",
            Self::Search => "Search tracks, artists, and albums.",
            Self::Settings => "Audio output, themes, and keyboard preferences.",
        }
    }

    /// Returns the next section in sidebar order (wrapping around).
    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&s| s == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    /// Returns the previous section in sidebar order (wrapping around).
    pub fn previous(self) -> Self {
        let idx = Self::ALL.iter().position(|&s| s == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Logical focus regions within the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusRegion {
    /// Left-hand navigation sidebar.
    #[default]
    Sidebar,
    /// Center/right primary content panel.
    MainContent,
    /// Bottom playback status and controls panel.
    PlaybackBar,
}

impl FocusRegion {
    /// Cycles focus forward across dashboard regions.
    pub const fn next(self) -> Self {
        match self {
            Self::Sidebar => Self::MainContent,
            Self::MainContent => Self::PlaybackBar,
            Self::PlaybackBar => Self::Sidebar,
        }
    }
}

/// Computed rectangular regions for the Termwave dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DashboardLayout {
    /// Top application header bar.
    pub header: Rect,
    /// Left navigation sidebar (`None` if viewport is too narrow).
    pub sidebar: Option<Rect>,
    /// Central music library / view content area.
    pub main_content: Rect,
    /// Bottom playback status and progress bar.
    pub playback_bar: Rect,
}

impl DashboardLayout {
    /// Computes responsive dashboard regions for the given terminal viewport `area`.
    pub fn compute(area: Rect) -> Self {
        let header_height = if area.height < 12 { 1 } else { 3 };
        let playback_height = if area.height < 14 {
            3
        } else if area.height < 18 {
            4
        } else {
            5
        };

        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(header_height),
                Constraint::Min(3),
                Constraint::Length(playback_height),
            ])
            .split(area);

        let body = vertical[1];
        let (sidebar, main_content) = if body.width >= 44 {
            let sidebar_width = if body.width >= 80 { 22 } else { 17 };
            let horizontal = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(sidebar_width), Constraint::Min(20)])
                .split(body);
            (Some(horizontal[0]), horizontal[1])
        } else {
            (None, body)
        };

        Self {
            header: vertical[0],
            sidebar,
            main_content,
            playback_bar: vertical[2],
        }
    }
}

/// Computes the visible index window `(range, adjusted_selection)` for a scrollable list.
pub(crate) fn visible_list_window(
    total: usize,
    selected: Option<usize>,
    viewport_rows: usize,
) -> (Range<usize>, Option<usize>) {
    if total == 0 {
        return (0..0, None);
    }
    if viewport_rows == 0 || total <= viewport_rows {
        return (0..total, selected);
    }
    let clamped_sel = selected.unwrap_or(0).min(total - 1);
    let half = viewport_rows / 2;
    let max_start = total - viewport_rows;
    let start = clamped_sel.saturating_sub(half).min(max_start);
    let end = (start + viewport_rows).min(total);
    let adjusted_sel = selected.map(|sel| sel.min(total - 1).saturating_sub(start));
    (start..end, adjusted_sel)
}

/// Renders the complete Termwave dashboard layout into `frame`.
pub fn render_dashboard(frame: &mut Frame, state: &TuiState) {
    let area = frame.area();
    let layout = DashboardLayout::compute(area);
    let np = state.now_playing();

    render_header(frame, layout.header, state, &np);
    if let Some(sidebar_rect) = layout.sidebar {
        render_sidebar(frame, sidebar_rect, state);
    }
    render_main_content(frame, layout.main_content, state, &np);
    render_playback_bar(frame, layout.playback_bar, state, &np);

    if state.show_help {
        render_help_overlay(frame, area);
    }
}

fn render_header(frame: &mut Frame, area: Rect, state: &TuiState, np: &NowPlayingInfo) {
    let scan_suffix = state
        .scan_status
        .as_deref()
        .map(|s| format!("  |  {s}"))
        .unwrap_or_default();
    let status_text = format!(
        "v{}  |  {}  |  {}  |  {}x{}{}",
        env!("CARGO_PKG_VERSION"),
        state.active_section.label(),
        np.state_label,
        state.terminal_size.0,
        state.terminal_size.1,
        scan_suffix
    );

    let line = Line::from(vec![
        Span::styled(
            " TERMWAVE ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("— "),
        Span::styled(status_text, Style::default().fg(Color::Gray)),
    ]);

    let widget = if area.height >= 3 {
        Paragraph::new(line)
            .alignment(Alignment::Left)
            .block(Block::default().borders(Borders::ALL).title("Termwave"))
    } else {
        Paragraph::new(line).alignment(Alignment::Left)
    };

    frame.render_widget(widget, area);
}

fn render_sidebar(frame: &mut Frame, area: Rect, state: &TuiState) {
    let is_focused = state.focus == FocusRegion::Sidebar;
    let border_style = region_border_style(is_focused, &state.theme);

    let items: Vec<ListItem> = NavSection::ALL
        .iter()
        .map(|section| {
            let active = *section == state.active_section;
            let prefix = if active { "> " } else { "  " };
            let style = if active {
                Style::default()
                    .fg(state.theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(state.theme.text)
            };
            ListItem::new(Line::from(Span::styled(
                format!("{prefix}{}", section.label()),
                style,
            )))
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title("Navigation"),
    );
    frame.render_widget(list, area);
}

fn render_main_content(frame: &mut Frame, area: Rect, state: &TuiState, np: &NowPlayingInfo) {
    let is_focused = state.focus == FocusRegion::MainContent;
    let border_style = region_border_style(is_focused, &state.theme);
    let viewport_rows = usize::from(area.height.saturating_sub(2)).max(1);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(main_panel_title(state));

    match state.active_section {
        NavSection::Library => {
            if state.library.tracks.is_empty() {
                render_empty_section(
                    frame,
                    area,
                    block,
                    "No tracks indexed in library yet.",
                    "Scan a music directory into the library database to browse tracks.",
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
                        Span::styled(title, Style::default().fg(Color::White)),
                        Span::styled(
                            format!("  —  {artist}  [{album}]  ({dur})"),
                            Style::default().fg(Color::Gray),
                        ),
                    ]))
                })
                .collect();
            render_selectable_list(frame, area, block, items, win_selected, is_focused);
        }
        NavSection::Albums => {
            if state.library.albums.is_empty() {
                render_empty_section(
                    frame,
                    area,
                    block,
                    "No albums indexed in library yet.",
                    "Albums appear automatically when tagged tracks are scanned.",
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
                        Span::styled(album.name.as_str(), Style::default().fg(Color::White)),
                        Span::styled(
                            format!("{year}  —  {count} track(s)"),
                            Style::default().fg(Color::Gray),
                        ),
                    ]))
                })
                .collect();
            render_selectable_list(frame, area, block, items, win_selected, is_focused);
        }
        NavSection::Artists => {
            if state.library.artists.is_empty() {
                render_empty_section(
                    frame,
                    area,
                    block,
                    "No artists indexed in library yet.",
                    "Artists appear automatically when tagged tracks are scanned.",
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
                        Span::styled(artist.name.as_str(), Style::default().fg(Color::White)),
                        Span::styled(
                            format!("  —  {count} track(s)"),
                            Style::default().fg(Color::Gray),
                        ),
                    ]))
                })
                .collect();
            render_selectable_list(frame, area, block, items, win_selected, is_focused);
        }
        NavSection::Favorites => {
            if state.library.favorites.is_empty() {
                render_empty_section(
                    frame,
                    area,
                    block,
                    "No favorite tracks yet.",
                    "Mark tracks as favorites to access them quickly here.",
                );
                return;
            }
            let selected = state.library.selected_index(NavSection::Favorites);
            let (window, win_selected) =
                visible_list_window(state.library.favorites.len(), selected, viewport_rows);
            let items: Vec<ListItem> = state.library.favorites[window]
                .iter()
                .map(|fav| {
                    let title =
                        track_display_title(fav.track.title.as_deref(), &fav.track.source_path);
                    let artist = fav.track.artist.as_deref().unwrap_or("Unknown Artist");
                    let missing = if fav.file_exists { "" } else { " [missing]" };
                    ListItem::new(Line::from(vec![
                        Span::styled("* ", Style::default().fg(Color::Yellow)),
                        Span::styled(title, Style::default().fg(Color::White)),
                        Span::styled(
                            format!("  —  {artist}{missing}"),
                            Style::default().fg(Color::Gray),
                        ),
                    ]))
                })
                .collect();
            render_selectable_list(frame, area, block, items, win_selected, is_focused);
        }
        NavSection::RecentlyPlayed => {
            if state.library.recently_played.is_empty() {
                render_empty_section(
                    frame,
                    area,
                    block,
                    "No recently played tracks.",
                    "Playback history entries will appear here after listening.",
                );
                return;
            }
            let selected = state.library.selected_index(NavSection::RecentlyPlayed);
            let (window, win_selected) =
                visible_list_window(state.library.recently_played.len(), selected, viewport_rows);
            let items: Vec<ListItem> = state.library.recently_played[window]
                .iter()
                .map(|entry| {
                    let title =
                        track_display_title(entry.track.title.as_deref(), &entry.track.source_path);
                    let artist = entry.track.artist.as_deref().unwrap_or("Unknown Artist");
                    let dur = format_duration_ms(Some(entry.playback_duration_ms));
                    ListItem::new(Line::from(vec![
                        Span::styled(title, Style::default().fg(Color::White)),
                        Span::styled(
                            format!("  —  {artist}  (played {dur})"),
                            Style::default().fg(Color::Gray),
                        ),
                    ]))
                })
                .collect();
            render_selectable_list(frame, area, block, items, win_selected, is_focused);
        }
        NavSection::Queue => {
            if state.queue.is_empty() {
                render_empty_section(
                    frame,
                    area,
                    block,
                    "Playback queue is empty.",
                    "Select a track in Library, Favorites, or Recently Played and press 'a' to queue it.",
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
                            Style::default().fg(Color::DarkGray),
                        ),
                        Span::styled(
                            name,
                            if is_current {
                                Style::default()
                                    .fg(Color::Cyan)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                Style::default().fg(Color::White)
                            },
                        ),
                        Span::styled(suffix, Style::default().fg(Color::Green)),
                    ]))
                })
                .collect();

            render_selectable_list(frame, area, block, items, win_selected, is_focused);
        }
        NavSection::Playlists => {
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

            let left_focused =
                is_focused && state.library.playlist_pane == PlaylistFocusPane::Playlists;
            let right_focused =
                is_focused && state.library.playlist_pane == PlaylistFocusPane::Tracks;

            let left_block = Block::default()
                .title(Span::styled(
                    " Saved Playlists ",
                    Style::default()
                        .fg(if left_focused {
                            Color::Cyan
                        } else {
                            Color::White
                        })
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if left_focused {
                    Color::Cyan
                } else {
                    Color::DarkGray
                }));

            let left_rows = panes[0].height.saturating_sub(2) as usize;
            if state.library.playlists.is_empty() {
                render_empty_section(
                    frame,
                    panes[0],
                    left_block,
                    "No saved playlists yet.",
                    "Press 'z' to create one or 'w' to save the active queue.",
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
                            Span::styled(pl.name.as_str(), Style::default().fg(Color::White)),
                            Span::styled(
                                format!("  ({suffix})"),
                                Style::default().fg(Color::DarkGray),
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
                            Color::Cyan
                        } else {
                            Color::White
                        })
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if right_focused {
                    Color::Cyan
                } else {
                    Color::DarkGray
                }));

            let right_rows = panes[1].height.saturating_sub(2) as usize;
            if state.library.selected_playlist().is_none() {
                render_empty_section(
                    frame,
                    panes[1],
                    right_block,
                    "No playlist selected.",
                    "Create a playlist with 'z' or save the queue with 'w'.",
                );
            } else if state.library.playlist_tracks.is_empty() {
                render_empty_section(
                    frame,
                    panes[1],
                    right_block,
                    "Playlist is empty.",
                    "Select a track in Library/Search and press 'b' to add it here.",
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
                                Style::default().fg(Color::DarkGray),
                            ),
                            Span::styled(title, Style::default().fg(Color::White)),
                            Span::styled(
                                format!(" — {artist}  [{duration}]"),
                                Style::default().fg(Color::Gray),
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
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(prompt.buffer.as_str(), Style::default().fg(Color::White)),
                        Span::styled(
                            "_  (Enter: confirm | Esc: cancel)",
                            Style::default().fg(Color::DarkGray),
                        ),
                    ])
                } else if let Some(status) = &state.playlist_status {
                    Line::from(Span::styled(
                        status.as_str(),
                        Style::default().fg(Color::Yellow),
                    ))
                } else {
                    Line::from("")
                };
                frame.render_widget(Paragraph::new(footer_line), footer);
            }
        }
        NavSection::Home => {
            let mut lines = vec![
                Line::from(Span::styled(
                    "Library Overview",
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(format!(
                    "Tracks: {}  |  Albums: {}  |  Artists: {}  |  Playlists: {}  |  Favorites: {}",
                    state.library.tracks.len(),
                    state.library.albums.len(),
                    state.library.artists.len(),
                    state.library.playlists.len(),
                    state.library.favorites.len(),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "Now Playing",
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled(
                        format!("[{}] ", np.state_label),
                        Style::default()
                            .fg(np.state_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(np.title.as_str(), Style::default().fg(Color::White)),
                ]),
            ];
            if np.has_track {
                lines.push(Line::from(Span::styled(
                    format!("Artist: {}  |  Album: {}", np.artist, np.album),
                    Style::default().fg(Color::Gray),
                )));
                lines.push(Line::from(Span::styled(
                    format!("Source:  {}", np.source_format_label),
                    Style::default().fg(Color::DarkGray),
                )));
                lines.push(Line::from(Span::styled(
                    format!("Decoded: {}", np.decoded_format_label),
                    Style::default().fg(Color::DarkGray),
                )));
                lines.push(Line::from(Span::styled(
                    format!(
                        "Output:  {}  |  {}",
                        np.output_format_label, np.output_status_label
                    ),
                    Style::default().fg(Color::DarkGray),
                )));
                lines.push(Line::from(Span::styled(
                    format!("Stats:   {}", np.stats_line),
                    Style::default().fg(Color::DarkGray),
                )));
                if state.config.playback.visualizer.enabled && !state.visualizer_bands.is_empty() {
                    let bars = crate::audio::render_spectrum_string(
                        &state.visualizer_bands,
                        state.config.playback.visualizer.style,
                    );
                    lines.push(Line::from(Span::styled(
                        format!("Spectrum: {bars}"),
                        Style::default().fg(state.theme.accent),
                    )));
                }
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Tab / Enter: focus list  |  Up/Down (j/k): navigate  |  q: quit",
                Style::default().fg(state.theme.muted),
            )));

            let inner = block.inner(area);
            frame.render_widget(block, area);
            if inner.width >= 48 && inner.height >= 8 {
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(24), Constraint::Length(26)])
                    .split(inner);
                frame.render_widget(Paragraph::new(lines).alignment(Alignment::Left), cols[0]);

                let art_block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(state.theme.border_unfocused))
                    .title(format!("Artwork ({})", state.artwork.protocol));
                let art_inner = art_block.inner(cols[1]);
                frame.render_widget(art_block, cols[1]);
                let art_lines: Vec<Line> = state
                    .artwork
                    .placeholder_lines(art_inner.width, art_inner.height)
                    .into_iter()
                    .map(|l| Line::from(Span::styled(l, Style::default().fg(state.theme.muted))))
                    .collect();
                frame.render_widget(
                    Paragraph::new(art_lines).alignment(Alignment::Center),
                    art_inner,
                );
            } else {
                let panel = Paragraph::new(lines).alignment(Alignment::Left);
                frame.render_widget(panel, inner);
            }
        }
        NavSection::Search => {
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
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::DarkGray)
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
                        "Track" => Color::Cyan,
                        "Artist" => Color::Green,
                        _ => Color::Yellow,
                    };
                    let detail = match item {
                        super::search::SearchResultItem::Track(t) => {
                            let artist = t.artist.as_deref().unwrap_or("Unknown Artist");
                            let album = t.album.as_deref().unwrap_or("Unknown Album");
                            format!("  —  {artist}  [{album}]")
                        }
                        super::search::SearchResultItem::Artist(_) => String::new(),
                        super::search::SearchResultItem::Album(a) => a
                            .release_year
                            .map_or_else(String::new, |y| format!("  ({y})")),
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(badge, Style::default().fg(badge_color)),
                        Span::styled(item.display_title(), Style::default().fg(Color::White)),
                        Span::styled(detail, Style::default().fg(Color::Gray)),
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
            );
        }
        NavSection::Settings => {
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
    }
}

fn main_panel_title(state: &TuiState) -> String {
    let count = match state.active_section {
        NavSection::Queue => state.queue.len(),
        NavSection::Search => state.search.len(),
        other => state.library.section_len(other),
    };
    if count > 0 {
        let pos = match state.active_section {
            NavSection::Queue => state.selected_queue_index().map_or(0, |i| i + 1),
            NavSection::Search => state.search.selected_index().map_or(0, |i| i + 1),
            other => state.library.selected_index(other).map_or(0, |i| i + 1),
        };
        format!("{} ({pos}/{count})", state.active_section.label())
    } else {
        state.active_section.label().to_string()
    }
}

fn render_empty_section(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    headline: &str,
    hint: &str,
) {
    let lines = vec![
        Line::from(Span::styled(headline, Style::default().fg(Color::White))),
        Line::from(""),
        Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))),
    ];
    let paragraph = Paragraph::new(lines)
        .alignment(Alignment::Left)
        .block(block);
    frame.render_widget(paragraph, area);
}

fn render_selectable_list(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    items: Vec<ListItem<'_>>,
    selected: Option<usize>,
    is_focused: bool,
) {
    let highlight_style = if is_focused {
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    };

    let list = List::new(items)
        .block(block)
        .highlight_symbol("> ")
        .highlight_style(highlight_style);

    let mut list_state = ListState::default();
    list_state.select(selected);
    frame.render_stateful_widget(list, area, &mut list_state);
}

fn track_display_title(title: Option<&str>, source_path: &str) -> String {
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_string();
    }
    Path::new(source_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| source_path.to_string())
}

fn format_duration_ms(duration_ms: Option<u64>) -> String {
    let Some(ms) = duration_ms else {
        return "--:--".to_string();
    };
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Computes the exact progress bar [`Rect`] inside `playback_bar` when the 3-row layout fits.
pub fn progress_bar_rect(playback_bar: Rect, np: &NowPlayingInfo) -> Option<Rect> {
    let block = Block::default().borders(Borders::ALL).title("Now Playing");
    let inner = block.inner(playback_bar);
    if inner.height < 3 || inner.width == 0 {
        return None;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let elapsed_width = (np.elapsed_label.len() as u16).saturating_add(1);
    let total_width = (np.total_label.len() as u16).saturating_add(1);
    let progress_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(elapsed_width),
            Constraint::Min(4),
            Constraint::Length(total_width),
        ])
        .split(rows[1]);

    Some(progress_cols[1])
}

fn render_playback_bar(frame: &mut Frame, area: Rect, state: &TuiState, np: &NowPlayingInfo) {
    let is_focused = state.focus == FocusRegion::PlaybackBar;
    let border_style = region_border_style(is_focused, &state.theme);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title("Now Playing");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let mut top_spans = vec![
        Span::styled(
            np.state_label,
            Style::default()
                .fg(np.state_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  "),
        Span::styled(
            np.title.as_str(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if np.has_track {
        top_spans.push(Span::styled(
            format!("  —  {}  [{}]", np.artist, np.album),
            Style::default().fg(Color::Gray),
        ));
    }
    if let Some(queue) = np.queue_label.as_deref() {
        top_spans.push(Span::styled(
            format!("  {queue}"),
            Style::default().fg(Color::Cyan),
        ));
    }

    let bottom_line = if let Some(err) = np.last_error.as_deref() {
        Line::from(Span::styled(
            format!("Error: {err}"),
            Style::default().fg(Color::Red),
        ))
    } else {
        let shuffle_label = if state.shuffle_enabled { "On" } else { "Off" };
        let seek_badge = if np.has_track {
            format!("  |  {}", np.seek_status_label)
        } else {
            String::new()
        };
        Line::from(Span::styled(
            format!(
                "{}  |  {}  |  {}  |  Shuffle: {shuffle_label}  |  Repeat: {}  |  {}  |  {}{seek_badge}",
                np.volume_label,
                np.replay_gain_label,
                np.equalizer_label,
                state.repeat_mode,
                np.audio_info,
                np.output_status_label
            ),
            Style::default().fg(Color::DarkGray),
        ))
    };

    if inner.height >= 3 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(inner);

        frame.render_widget(
            Paragraph::new(Line::from(top_spans)).alignment(Alignment::Left),
            rows[0],
        );

        let elapsed_width = (np.elapsed_label.len() as u16).saturating_add(1);
        let total_width = (np.total_label.len() as u16).saturating_add(1);
        let progress_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(elapsed_width),
                Constraint::Min(4),
                Constraint::Length(total_width),
            ])
            .split(rows[1]);

        frame.render_widget(
            Paragraph::new(np.elapsed_label.as_str()).style(Style::default().fg(Color::Cyan)),
            progress_cols[0],
        );
        let gauge = LineGauge::default()
            .filled_style(Style::default().fg(Color::Cyan))
            .unfilled_style(Style::default().fg(Color::DarkGray))
            .label("")
            .ratio(np.progress_ratio);
        frame.render_widget(gauge, progress_cols[1]);
        frame.render_widget(
            Paragraph::new(np.total_label.as_str())
                .alignment(Alignment::Right)
                .style(Style::default().fg(Color::Gray)),
            progress_cols[2],
        );

        frame.render_widget(
            Paragraph::new(bottom_line).alignment(Alignment::Left),
            rows[2],
        );
    } else {
        let info =
            Paragraph::new(vec![Line::from(top_spans), bottom_line]).alignment(Alignment::Left);
        frame.render_widget(info, inner);
    }
}

fn region_border_style(focused: bool, theme: &super::theme::TuiTheme) -> Style {
    if focused {
        Style::default().fg(theme.border_focused)
    } else {
        Style::default().fg(theme.border_unfocused)
    }
}

fn render_help_overlay(frame: &mut Frame, area: Rect) {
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
