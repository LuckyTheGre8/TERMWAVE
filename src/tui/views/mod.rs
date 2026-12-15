//! Modular view renderers for each [`NavSection`] and modal overlay.

mod home;
mod library_views;
mod modals;
mod playlists_view;
mod queue_view;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders};

use super::layout::{NavSection, main_panel_title, region_border_style};
use super::{FocusRegion, NowPlayingInfo, TuiState};

pub(crate) use modals::render_help_overlay;

/// Renders the primary content region for the active [`NavSection`].
pub(crate) fn render_main_content(
    frame: &mut Frame,
    area: Rect,
    state: &TuiState,
    np: &NowPlayingInfo,
) {
    let is_focused = state.focus == FocusRegion::MainContent;
    let border_style = region_border_style(is_focused, &state.theme);
    let viewport_rows = usize::from(area.height.saturating_sub(2)).max(1);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(main_panel_title(state));

    match state.active_section {
        NavSection::Library => {
            library_views::render_library(frame, area, block, state, viewport_rows, is_focused);
        }
        NavSection::Albums => {
            library_views::render_albums(frame, area, block, state, viewport_rows, is_focused);
        }
        NavSection::Artists => {
            library_views::render_artists(frame, area, block, state, viewport_rows, is_focused);
        }
        NavSection::Favorites => {
            library_views::render_favorites(frame, area, block, state, viewport_rows, is_focused);
        }
        NavSection::RecentlyPlayed => {
            library_views::render_recently_played(
                frame,
                area,
                block,
                state,
                viewport_rows,
                is_focused,
            );
        }
        NavSection::Queue => {
            queue_view::render_queue(frame, area, block, state, viewport_rows, is_focused);
        }
        NavSection::Playlists => {
            playlists_view::render_playlists(frame, area, block, state, is_focused);
        }
        NavSection::Home => home::render_home(frame, area, block, state, np),
        NavSection::Search => library_views::render_search(frame, area, block, state, is_focused),
        NavSection::Settings => library_views::render_settings(frame, area, block, state),
    }
}
