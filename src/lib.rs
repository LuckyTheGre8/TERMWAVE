//! Termwave core library.
//!
//! Responsibilities are isolated into dedicated top-level modules so that
//! audio playback, metadata extraction, library persistence, configuration,
//! and terminal/CLI presentation remain decoupled.

#![forbid(unsafe_code)]

pub mod audio;
pub mod cli;
pub mod config;
pub mod error;
pub mod library;
pub mod logging;
pub mod media_controls;
pub mod metadata;
pub mod tui;

pub use audio::{
    AudioDeviceDescriptor, AudioResampler, AudioSampleTap, AudioSource, BufferStatus,
    BufferedStreamSource, DEFAULT_BAND_COUNT, DEFAULT_FFT_SIZE, DEFAULT_SMOOTHING, EQ_BAND_COUNT,
    EQ_BAND_FREQUENCIES_HZ, EQ_BAND_LABELS, EqualizerConfig, EqualizerPreset, EqualizerProcessor,
    HttpClientConfig, HttpStreamMetadata, HttpStreamSource, LocalFileSource, MAX_BAND_COUNT,
    MAX_FFT_SIZE, MIN_BAND_COUNT, MIN_FFT_SIZE, MemoryAudioSource, MetadataAvailability,
    NetworkFileSource, NetworkLocation, NonSeekableSource, OutputBackend, OutputCapabilities,
    OutputMode, RangeSupport, RecoveryPolicy, RecoverySnapshot, ReplayGainConfig, ReplayGainMode,
    ReplayGainResult, ResampleQuality, SeekBehavior, SourceCapabilities, SourceDescriptor,
    SourceKind, SourceLifecycleState, SpectrumAnalyzer, StreamBuffer, StreamBufferConfig,
    StreamBufferConsumer, StreamBufferProducer, VisualizerConfig, VisualizerStyle,
    available_output_backends, enumerate_output_devices, is_output_device_available,
    parse_network_location, query_device_capabilities, render_spectrum_string, resolve_smb_uri,
    should_engage_software_resampler, validate_http_url, verify_nas_path_reachable,
};
pub use config::{
    AppConfig, CURRENT_CONFIG_VERSION, ColorSpec, ConfigError, ConfigLoadReport, ConfigLoadStatus,
    KeybindingsConfig, LibraryConfig, PlaybackConfig, ThemeConfig, ThemePreset, migrate_toml_value,
    parse_color_spec,
};

pub use library::{
    AlbumRecord, ArtistRecord, BackgroundScanHandle, DEFAULT_HISTORY_BATCH_SIZE,
    DEFAULT_MIN_HISTORY_DURATION, DEFAULT_SEARCH_LIMIT, FavoriteTrack, HistoryPolicy,
    HistoryRecorder, IndexOptions, IndexSummary, LibraryDatabase, LibraryError,
    NetworkIndexSummary, NetworkLibraryRoot, NetworkRootHealth, NetworkScanOptions,
    NetworkScanSummary, NewTrackRecord, PendingHistoryEntry, PlaybackHistoryEntry,
    RemoteTrackEntry, ScanOptions, ScanProgress, ScanSummary, ScanWarning, ScannedAudioFormat,
    ScannedTrack, SearchOptions, SearchResults, TrackRecord, WebDavEntry, discover_network_library,
    index_directory, index_network_library, index_scan_summary, parse_webdav_propfind_response,
    rescan_library, scan_directories, scan_directory, spawn_directory_scan,
};
pub use logging::{
    DiagnosticReport, LogLevel, LoggingConfig, LoggingError, TERMWAVE_LOG_ENV, build_env_filter,
    generate_diagnostic_report, init_logging, recent_diagnostic_logs, redact_sensitive_text,
    sanitize_path_for_log, sanitize_url_for_log,
};
pub use media_controls::{MediaControlCommand, MediaControlsHandle};
pub use metadata::{
    ArtworkDimensions, ArtworkExtractOptions, ArtworkFormat, ArtworkRole, ArtworkSummary,
    EmbeddedArtwork, MetadataError, ReplayGainMetadata, TerminalArtwork, TerminalArtworkLayout,
    TrackMetadata, extract_artwork, extract_artwork_or_none, extract_metadata,
    extract_metadata_or_default,
};
pub use tui::{
    AudioStatistics, DEFAULT_TICK_RATE, DOCUMENTED_SHORTCUTS, DashboardLayout, FocusRegion,
    LibraryBrowser, ListCursor, NavSection, NowPlayingInfo, RepeatMode, SearchResultItem,
    SearchViewState, ShortcutDoc, TERMWAVE_ARTWORK_IMAGE_ID, TerminalArtworkState,
    TerminalImageProtocol, TuiAction, TuiError, TuiInputEvent, TuiState, TuiTerminal, TuiTheme,
    compute_progress_ratio, detect_terminal_image_protocol, dispatch_playback_action,
    render_dashboard, resolve_key_action, resolve_key_action_with_config, run_tui,
    run_tui_with_controller, seek_target_from_column,
};
