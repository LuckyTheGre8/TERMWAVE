//! Responsive terminal dashboard layout and region rendering.

use std::ops::Range;
use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, LineGauge, List, ListItem, ListState, Paragraph};

use super::views::{render_help_overlay, render_main_content};
use super::widgets::{fit_text, pill_badge, theme_pill};
use super::{NowPlayingInfo, TuiState};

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
        let header_height = 1;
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
        render_help_overlay(frame, area, &state.theme);
    }
}

fn render_header(frame: &mut Frame, area: Rect, state: &TuiState, np: &NowPlayingInfo) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let brand = if area.width >= 44 {
        pill_badge("◆ TERMWAVE", state.theme.highlight_fg, state.theme.accent)
    } else {
        pill_badge("TERMWAVE", state.theme.highlight_fg, state.theme.accent)
    };

    let mut left_spans = vec![
        brand,
        Span::styled("  ", Style::default().fg(state.theme.muted)),
        Span::styled(
            state.active_section.label(),
            Style::default()
                .fg(state.theme.text)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if let Some(scan) = state.scan_status.as_deref() {
        left_spans.push(Span::styled(
            "  •  ",
            Style::default().fg(state.theme.muted),
        ));
        left_spans.push(pill_badge(
            scan,
            state.theme.highlight_fg,
            state.theme.paused,
        ));
    }

    let mut right_spans = Vec::new();
    if area.width >= 60 {
        if np.has_track {
            if np.output_status_label.contains("Bit-Perfect") {
                right_spans.push(pill_badge(
                    "BIT-PERFECT",
                    state.theme.highlight_fg,
                    state.theme.playing,
                ));
                right_spans.push(Span::raw(" "));
            } else if np.output_status_label.contains("Resampl") {
                right_spans.push(pill_badge(
                    "RESAMPLED",
                    state.theme.highlight_fg,
                    state.theme.paused,
                ));
                right_spans.push(Span::raw(" "));
            }
            right_spans.push(theme_pill(&fit_text(&np.audio_info, 28), &state.theme));
            right_spans.push(Span::raw(" "));
        } else {
            right_spans.push(Span::styled(
                format!("{}  ", np.state_label),
                Style::default().fg(np.state_color),
            ));
        }

        if area.width >= 88 {
            right_spans.push(Span::styled(
                format!("v{}  ", env!("CARGO_PKG_VERSION")),
                Style::default().fg(state.theme.muted),
            ));
        }
        right_spans.push(theme_pill("? Help", &state.theme));
    }

    if right_spans.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(left_spans)).alignment(Alignment::Left),
            area,
        );
    } else {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(18),
                Constraint::Length(right_width(&right_spans)),
            ])
            .split(area);
        frame.render_widget(
            Paragraph::new(Line::from(left_spans)).alignment(Alignment::Left),
            cols[0],
        );
        frame.render_widget(
            Paragraph::new(Line::from(right_spans)).alignment(Alignment::Right),
            cols[1],
        );
    }
}

fn right_width(spans: &[Span<'_>]) -> u16 {
    let chars: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    u16::try_from(chars).unwrap_or(u16::MAX)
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

pub(crate) fn main_panel_title(state: &TuiState) -> String {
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

pub(crate) fn render_empty_section(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    headline: &str,
    hint: &str,
    theme: &super::theme::TuiTheme,
) {
    let lines = vec![
        Line::from(Span::styled(headline, Style::default().fg(theme.text))),
        Line::from(""),
        Line::from(Span::styled(hint, Style::default().fg(theme.muted))),
    ];
    let paragraph = Paragraph::new(lines)
        .alignment(Alignment::Left)
        .block(block);
    frame.render_widget(paragraph, area);
}

pub(crate) fn render_selectable_list(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    items: Vec<ListItem<'_>>,
    selected: Option<usize>,
    is_focused: bool,
    theme: &super::theme::TuiTheme,
) {
    let highlight_style = if is_focused {
        Style::default()
            .fg(theme.highlight_fg)
            .bg(theme.highlight_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(theme.accent)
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

pub(crate) fn track_display_title(title: Option<&str>, source_path: &str) -> String {
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_string();
    }
    Path::new(source_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| source_path.to_string())
}

pub(crate) fn format_duration_ms(duration_ms: Option<u64>) -> String {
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
        Span::styled("  |  ", Style::default().fg(state.theme.muted)),
        Span::styled(
            np.title.as_str(),
            Style::default()
                .fg(state.theme.text)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if np.has_track {
        top_spans.push(Span::styled(
            format!("  —  {}  [{}]", np.artist, np.album),
            Style::default().fg(state.theme.muted),
        ));
    }
    if let Some(queue) = np.queue_label.as_deref() {
        top_spans.push(Span::styled(
            format!("  {queue}"),
            Style::default().fg(state.theme.accent),
        ));
    }

    let bottom_line = if let Some(err) = np.last_error.as_deref() {
        Line::from(Span::styled(
            format!("Error: {err}"),
            Style::default().fg(state.theme.error),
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
            Style::default().fg(state.theme.muted),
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
            Paragraph::new(np.elapsed_label.as_str())
                .style(Style::default().fg(state.theme.accent)),
            progress_cols[0],
        );
        let gauge = LineGauge::default()
            .filled_style(Style::default().fg(state.theme.progress_filled))
            .unfilled_style(Style::default().fg(state.theme.progress_track))
            .label("")
            .ratio(np.progress_ratio);
        frame.render_widget(gauge, progress_cols[1]);
        frame.render_widget(
            Paragraph::new(np.total_label.as_str())
                .alignment(Alignment::Right)
                .style(Style::default().fg(state.theme.muted)),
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

pub(crate) fn region_border_style(focused: bool, theme: &super::theme::TuiTheme) -> Style {
    if focused {
        Style::default().fg(theme.border_focused)
    } else {
        Style::default().fg(theme.border_unfocused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ThemeConfig, ThemePreset};
    use crate::tui::theme::TuiTheme;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn header_and_playback_bar_use_active_theme_colors_instead_of_hardcoded_ansi() {
        let nord_cfg = ThemeConfig::from_preset(ThemePreset::Nord);
        let nord = TuiTheme::from_config(&nord_cfg);
        let mut state = TuiState::new();
        state.theme = nord;

        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_dashboard(frame, &state))
            .unwrap();

        let buf = terminal.backend().buffer();
        // Compact 1-row borderless header renders brand pill on row 0 using theme tokens.
        let header_has_accent =
            (0..100).any(|x| buf[(x, 0)].bg == nord.accent || buf[(x, 0)].fg == nord.accent);
        assert!(
            header_has_accent,
            "expected compact header to render using Nord theme.accent"
        );
        let playback_has_track_color = (0..100)
            .any(|x| buf[(x, 21)].fg == nord.progress_track || buf[(x, 21)].fg == nord.accent);
        assert!(
            playback_has_track_color,
            "expected playback bar to render using Nord theme tokens"
        );
    }

    #[test]
    fn compact_single_row_header_frees_vertical_space_and_renders_badges() {
        let mut state = TuiState::new();
        state.scan_status = Some("Scanning 42 files".to_string());

        for width in [40u16, 60u16, 110u16] {
            let layout = DashboardLayout::compute(Rect::new(0, 0, width, 24));
            assert_eq!(layout.header.height, 1);
            assert_eq!(layout.main_content.height, 18);

            let backend = TestBackend::new(width, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| render_dashboard(frame, &state))
                .unwrap();
            let row0: String = (0..width)
                .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
                .collect();
            assert!(row0.contains("TERMWAVE"));
            if width >= 60 {
                assert!(row0.contains("? Help"));
            }
        }
    }
}
