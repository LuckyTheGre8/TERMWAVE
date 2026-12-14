//! Terminal album artwork protocol detection, encoding, fallback rendering,
//! resize invalidation, and cleanup.

use std::fmt;
use std::path::PathBuf;

use ratatui::layout::Rect;

use crate::audio::PlaybackTrackInfo;
use crate::metadata::{
    ArtworkExtractOptions, ArtworkFormat, ArtworkSummary, EmbeddedArtwork, TerminalArtworkLayout,
    extract_artwork_or_none, render_placeholder_lines,
};

/// Kitty graphics protocol image ID reserved for Termwave's album cover slot.
pub const TERMWAVE_ARTWORK_IMAGE_ID: u32 = 42_001;

/// Supported terminal image rendering strategies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalImageProtocol {
    /// Kitty graphics protocol (`APC G ... ST`).
    Kitty,
    /// iTerm2 inline image protocol (`OSC 1337`).
    ITerm2,
    /// Universal ASCII/Unicode textual placeholder fallback.
    #[default]
    TextPlaceholder,
}

impl fmt::Display for TerminalImageProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Kitty => "Kitty Graphics",
            Self::ITerm2 => "iTerm2 Inline",
            Self::TextPlaceholder => "Text Placeholder",
        };
        f.write_str(label)
    }
}

/// Detects the active terminal's image protocol support from environment variables.
pub fn detect_terminal_image_protocol() -> TerminalImageProtocol {
    let term_program = std::env::var("TERM_PROGRAM").ok();
    let term = std::env::var("TERM").ok();
    let has_kitty_or_ghostty = std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some();
    detect_protocol_from_env(
        term_program.as_deref(),
        term.as_deref(),
        has_kitty_or_ghostty,
    )
}

/// Pure helper for testing terminal protocol detection without mutating process env.
pub fn detect_protocol_from_env(
    term_program: Option<&str>,
    term: Option<&str>,
    has_kitty_window_id: bool,
) -> TerminalImageProtocol {
    let term_lower = term.unwrap_or_default().to_ascii_lowercase();
    let prog_lower = term_program.unwrap_or_default().to_ascii_lowercase();

    // Terminal multiplexers require explicit passthrough; safely degrade to placeholder unless inside native Kitty.
    if term_lower.starts_with("tmux") || term_lower.starts_with("screen") {
        return if has_kitty_window_id && prog_lower.contains("kitty") {
            TerminalImageProtocol::Kitty
        } else {
            TerminalImageProtocol::TextPlaceholder
        };
    }

    if has_kitty_window_id
        || term_lower.contains("kitty")
        || term_lower.contains("ghostty")
        || prog_lower.contains("ghostty")
    {
        return TerminalImageProtocol::Kitty;
    }
    if prog_lower.contains("iterm")
        || prog_lower.contains("wezterm")
        || prog_lower.contains("mintty")
    {
        return TerminalImageProtocol::ITerm2;
    }
    TerminalImageProtocol::TextPlaceholder
}

/// Encodes PNG bytes into a chunked Kitty graphics protocol display command
/// targeting `cols x rows` cells. Returns `None` for non-PNG payloads or empty data.
pub fn encode_kitty_png(
    data: &[u8],
    format: ArtworkFormat,
    cols: u16,
    rows: u16,
    image_id: u32,
) -> Option<String> {
    if format != ArtworkFormat::Png || data.is_empty() || cols == 0 || rows == 0 {
        return None;
    }

    let b64 = encode_base64(data);
    let chunks: Vec<&str> = b64
        .as_bytes()
        .chunks(4096)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect();

    let mut out = String::new();
    let total = chunks.len();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let more = usize::from(idx + 1 < total);
        if idx == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,f=100,i={image_id},c={cols},r={rows},q=2,m={more};{chunk}\x1b\\"
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
        }
    }
    Some(out)
}

/// Returns the Kitty graphics protocol command to delete a previously placed image.
pub fn kitty_delete_sequence(image_id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={image_id},q=2\x1b\\")
}

/// Encodes supported artwork bytes into an iTerm2 OSC 1337 inline image sequence.
pub fn encode_iterm2_image(
    data: &[u8],
    format: ArtworkFormat,
    cols: u16,
    rows: u16,
) -> Option<String> {
    if !format.is_terminal_supported() || data.is_empty() || cols == 0 || rows == 0 {
        return None;
    }
    let b64 = encode_base64(data);
    Some(format!(
        "\x1b]1337;File=inline=1;width={cols};height={rows};preserveAspectRatio=1:{b64}\x07"
    ))
}

/// Cached terminal artwork state managing track transitions, resize cleanup,
/// and fallback placeholder rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalArtworkState {
    /// Detected or configured terminal image protocol.
    pub protocol: TerminalImageProtocol,
    /// Path of the track whose artwork is currently cached.
    pub track_path: Option<PathBuf>,
    /// Cached embedded artwork bytes + summary for `track_path`.
    pub artwork: Option<EmbeddedArtwork>,
    /// Last rendered terminal viewport rectangle (used to detect resizes).
    pub last_rect: Option<Rect>,
    /// Whether an active protocol image needs cleanup before redraw or exit.
    pub needs_cleanup: bool,
}

impl Default for TerminalArtworkState {
    fn default() -> Self {
        Self::new(detect_terminal_image_protocol())
    }
}

impl TerminalArtworkState {
    /// Creates a new [`TerminalArtworkState`] with an explicit protocol.
    pub fn new(protocol: TerminalImageProtocol) -> Self {
        Self {
            protocol,
            track_path: None,
            artwork: None,
            last_rect: None,
            needs_cleanup: false,
        }
    }

    /// Updates cached artwork when the active playback track changes.
    ///
    /// Returns `true` if the cached artwork changed and requires a UI redraw.
    pub fn sync_for_track(&mut self, track: Option<&PlaybackTrackInfo>) -> bool {
        let new_path = track.map(|t| t.file.path.clone());
        if new_path == self.track_path {
            return false;
        }

        if self.artwork.is_some() && self.protocol == TerminalImageProtocol::Kitty {
            self.needs_cleanup = true;
        }

        self.track_path = new_path.clone();
        self.artwork = new_path
            .as_deref()
            .and_then(|p| extract_artwork_or_none(p, ArtworkExtractOptions::default()));
        true
    }

    /// Marks any active protocol artwork for cleanup when the terminal resizes.
    pub fn handle_resize(&mut self, new_rect: Option<Rect>) {
        if self.last_rect != new_rect {
            if self.last_rect.is_some() && self.protocol == TerminalImageProtocol::Kitty {
                self.needs_cleanup = true;
            }
            self.last_rect = new_rect;
        }
    }

    /// Takes any pending cleanup escape sequence (e.g. Kitty image deletion)
    /// to be written before redrawing or exiting the alternate screen.
    pub fn take_cleanup_sequence(&mut self) -> Option<String> {
        if !self.needs_cleanup {
            return None;
        }
        self.needs_cleanup = false;
        match self.protocol {
            TerminalImageProtocol::Kitty => Some(kitty_delete_sequence(TERMWAVE_ARTWORK_IMAGE_ID)),
            TerminalImageProtocol::ITerm2 | TerminalImageProtocol::TextPlaceholder => None,
        }
    }

    /// Builds a protocol escape sequence for rendering the cached artwork inside `area`,
    /// if the active protocol supports the artwork format.
    pub fn build_protocol_sequence(&self, area: Rect) -> Option<String> {
        let art = self.artwork.as_ref()?;
        let layout =
            TerminalArtworkLayout::fit_within(art.summary.dimensions, area.width, area.height);
        match self.protocol {
            TerminalImageProtocol::Kitty => encode_kitty_png(
                &art.data,
                art.summary.format,
                layout.cols,
                layout.rows,
                TERMWAVE_ARTWORK_IMAGE_ID,
            ),
            TerminalImageProtocol::ITerm2 => {
                encode_iterm2_image(&art.data, art.summary.format, layout.cols, layout.rows)
            }
            TerminalImageProtocol::TextPlaceholder => None,
        }
    }

    /// Returns the lightweight [`ArtworkSummary`] for the cached artwork, if any.
    pub fn summary(&self) -> Option<&ArtworkSummary> {
        self.artwork.as_ref().map(|a| &a.summary)
    }

    /// Renders aspect-ratio-aware placeholder lines for terminals without image
    /// protocol support (or when no artwork is embedded).
    pub fn placeholder_lines(&self, max_cols: u16, max_rows: u16) -> Vec<String> {
        let dims = self.summary().and_then(|s| s.dimensions);
        let layout = TerminalArtworkLayout::fit_within(dims, max_cols, max_rows);
        render_placeholder_lines(
            self.summary(),
            layout.cols.max(max_cols.min(18)),
            layout.rows.max(max_rows.min(5)),
        )
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;

        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0F) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3F] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_terminal_image_protocols_from_environment() {
        assert_eq!(
            detect_protocol_from_env(None, Some("xterm-kitty"), false),
            TerminalImageProtocol::Kitty
        );
        assert_eq!(
            detect_protocol_from_env(Some("ghostty"), Some("xterm-256color"), false),
            TerminalImageProtocol::Kitty
        );
        assert_eq!(
            detect_protocol_from_env(None, Some("xterm-256color"), true),
            TerminalImageProtocol::Kitty
        );
        assert_eq!(
            detect_protocol_from_env(Some("iTerm.app"), Some("xterm-256color"), false),
            TerminalImageProtocol::ITerm2
        );
        assert_eq!(
            detect_protocol_from_env(Some("WezTerm"), Some("xterm-256color"), false),
            TerminalImageProtocol::ITerm2
        );
        assert_eq!(
            detect_protocol_from_env(None, Some("xterm-256color"), false),
            TerminalImageProtocol::TextPlaceholder
        );
    }

    #[test]
    fn encodes_kitty_iterm2_and_cleanup_sequences() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let kitty = encode_kitty_png(&png, ArtworkFormat::Png, 20, 10, 42_001).unwrap();
        assert!(kitty.starts_with("\x1b_Ga=T,f=100,i=42001,c=20,r=10,q=2,m=0;"));
        assert!(kitty.ends_with("\x1b\\"));

        // Non-PNG returns None for Kitty direct PNG helper
        assert!(encode_kitty_png(&png, ArtworkFormat::Jpeg, 20, 10, 42_001).is_none());

        let iterm = encode_iterm2_image(&png, ArtworkFormat::Png, 20, 10).unwrap();
        assert!(
            iterm.starts_with("\x1b]1337;File=inline=1;width=20;height=10;preserveAspectRatio=1:")
        );
        assert!(iterm.ends_with('\x07'));

        let del = kitty_delete_sequence(42_001);
        assert_eq!(del, "\x1b_Ga=d,d=I,i=42001,q=2\x1b\\");
    }

    #[test]
    fn manages_resize_cleanup_and_placeholder_fallback() {
        let mut art_state = TerminalArtworkState::new(TerminalImageProtocol::Kitty);
        art_state.handle_resize(Some(Rect::new(0, 0, 24, 12)));
        assert!(!art_state.needs_cleanup);

        // Resizing triggers cleanup for Kitty protocol
        art_state.handle_resize(Some(Rect::new(0, 0, 30, 14)));
        assert!(art_state.needs_cleanup);
        assert!(art_state.take_cleanup_sequence().is_some());
        assert!(!art_state.needs_cleanup);

        // Missing artwork renders clean textual placeholder
        let lines = art_state.placeholder_lines(20, 6);
        assert!(!lines.is_empty());
        assert!(lines.iter().any(|l| l.contains("No Artwork")));
    }

    #[test]
    fn supports_cross_platform_terminal_profiles_and_safe_fallback() {
        // Unsupported or multiplexer environments fall back safely to textual placeholder.
        for (prog, term) in [
            (None, Some("linux")),
            (None, Some("tmux-256color")),
            (None, Some("screen-256color")),
            (None, Some("alacritty")),
            (Some("WindowsTerminal"), Some("xterm-256color")),
            (Some("vscode"), None),
            (None, None),
        ] {
            assert_eq!(
                detect_protocol_from_env(prog, term, false),
                TerminalImageProtocol::TextPlaceholder,
                "prog={prog:?}, term={term:?}"
            );
        }

        // Git Bash / mintty on Windows & WezTerm cross-platform select iTerm2 protocol.
        assert_eq!(
            detect_protocol_from_env(Some("mintty"), Some("xterm-256color"), false),
            TerminalImageProtocol::ITerm2
        );
        // Ghostty via TERM=xterm-ghostty selects Kitty graphics; tmux degrades cleanly.
        assert_eq!(
            detect_protocol_from_env(None, Some("xterm-ghostty"), false),
            TerminalImageProtocol::Kitty
        );
        assert_eq!(
            detect_protocol_from_env(Some("ghostty"), Some("tmux-256color"), false),
            TerminalImageProtocol::TextPlaceholder
        );
    }
}
