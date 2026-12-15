//! Home dashboard view renderer.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::super::{NowPlayingInfo, TuiState};

pub(crate) fn render_home(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    state: &TuiState,
    np: &NowPlayingInfo,
) {
    let mut lines = vec![
        Line::from(Span::styled(
            "Library Overview",
            Style::default()
                .fg(state.theme.text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!(
                "Tracks: {}  |  Albums: {}  |  Artists: {}  |  Playlists: {}  |  Favorites: {}",
                state.library.tracks.len(),
                state.library.albums.len(),
                state.library.artists.len(),
                state.library.playlists.len(),
                state.library.favorites.len(),
            ),
            Style::default().fg(state.theme.text),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Now Playing",
            Style::default()
                .fg(state.theme.text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(
                format!("[{}] ", np.state_label),
                Style::default()
                    .fg(np.state_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(np.title.as_str(), Style::default().fg(state.theme.text)),
        ]),
    ];
    if np.has_track {
        lines.push(Line::from(Span::styled(
            format!("Artist: {}  |  Album: {}", np.artist, np.album),
            Style::default().fg(state.theme.muted),
        )));
        lines.push(Line::from(Span::styled(
            format!("Source:  {}", np.source_format_label),
            Style::default().fg(state.theme.muted),
        )));
        lines.push(Line::from(Span::styled(
            format!("Decoded: {}", np.decoded_format_label),
            Style::default().fg(state.theme.muted),
        )));
        lines.push(Line::from(Span::styled(
            format!(
                "Output:  {}  |  {}",
                np.output_format_label, np.output_status_label
            ),
            Style::default().fg(state.theme.muted),
        )));
        lines.push(Line::from(Span::styled(
            format!("Stats:   {}", np.stats_line),
            Style::default().fg(state.theme.muted),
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
