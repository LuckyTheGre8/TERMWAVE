//! Command-line interface boundary.
//!
//! Coordinates user-facing CLI parsing via `clap` and delegates execution
//! without owning audio decoding, playback, or library internals.

use std::fmt::Write as _;
use std::io::{self, BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use clap::{Args, CommandFactory, Parser, Subcommand};

use crate::audio::{
    AudioSource, AudioStreamInfo, DEFAULT_SEEK_STEP, FlacDecoder, HttpStreamSource,
    LocalFileSource, NetworkFileSource, PlaybackController, PlaybackEvent, PlaybackState,
    PlaybackTrackInfo, SourceDescriptor, estimate_bitrate_kbps, format_file_size,
    format_sample_rate_khz,
};

/// Top-level command-line parser for Termwave.
#[derive(Debug, Parser)]
#[command(
    name = "termwave",
    version,
    about = "A lightweight, cross-platform, lossless-first terminal Hi-Fi music player",
    long_about = None
)]
pub struct Cli {
    /// Override the configured logging level (error, warn, info, debug, trace).
    #[arg(long, global = true, value_name = "LEVEL")]
    pub log_level: Option<crate::logging::LogLevel>,

    /// Append structured diagnostic logs to a file.
    #[arg(long, global = true, value_name = "PATH", value_parser = parse_non_empty_path)]
    pub log_file: Option<PathBuf>,

    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Top-level Termwave subcommands.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Commands {
    /// Play a local audio file.
    Play(PlayArgs),

    /// Inspect audio file metadata and stream properties.
    Info(InfoArgs),

    /// Scan one or more directories into the local music library.
    Scan(ScanArgs),

    /// Manage saved playlists and import/export M3U/M3U8 files.
    Playlist(PlaylistArgs),

    /// Launch the interactive terminal user interface.
    Tui,

    /// List available audio output devices.
    Devices,

    /// Generate a sanitized diagnostic report for troubleshooting.
    Diagnostics(DiagnosticsArgs),

    /// Inspect, initialize, or reset persistent user configuration.
    Config(ConfigArgs),
}

/// Arguments for the `diagnostics` subcommand.
#[derive(Debug, Args, PartialEq, Eq, Default)]
pub struct DiagnosticsArgs {
    /// Optional output file path for saving the diagnostic report.
    #[arg(long, value_name = "PATH", value_parser = parse_non_empty_path)]
    pub output: Option<PathBuf>,
}

/// Arguments for the `config` subcommand.
#[derive(Debug, Args, PartialEq, Eq)]
pub struct ConfigArgs {
    /// Configuration action to perform.
    #[command(subcommand)]
    pub action: ConfigAction,

    /// Optional custom configuration file path (defaults to platform user config).
    #[arg(long, global = true, value_name = "PATH", value_parser = parse_non_empty_path)]
    pub path: Option<PathBuf>,
}

/// Subcommands under `termwave config`.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum ConfigAction {
    /// Print the active configuration file path.
    Path,
    /// Display the effective TOML configuration (migrating legacy schemas if present).
    Show,
    /// Write a default configuration file if none exists yet.
    Init,
    /// Overwrite the configuration file with clean default settings.
    Reset,
}

/// Arguments for the `play` subcommand.
#[derive(Debug, Args, PartialEq, Eq)]
pub struct PlayArgs {
    /// Path(s) to one or more local audio files to play sequentially.
    #[arg(value_name = "FILE", required = true, num_args = 1.., value_parser = parse_non_empty_path)]
    pub files: Vec<PathBuf>,

    /// Initial playback volume percentage (0..=100, defaults to persisted config).
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub volume: Option<u8>,

    /// Start playback muted (preserves configured volume level).
    #[arg(long, default_value_t = false)]
    pub mute: bool,

    /// Preferred audio output device name (defaults to persisted config or system default).
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

/// Arguments for the `playlist` subcommand.
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct PlaylistArgs {
    /// Playlist operation to perform.
    #[command(subcommand)]
    pub action: PlaylistAction,

    /// Optional SQLite library database path (defaults to platform user data path).
    #[arg(long, global = true, value_name = "PATH", value_parser = parse_non_empty_path)]
    pub db: Option<PathBuf>,
}

/// Subcommands under `termwave playlist`.
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum PlaylistAction {
    /// List all saved playlists.
    List,
    /// Create a new empty playlist.
    Create {
        /// Playlist name.
        #[arg(value_name = "NAME", value_parser = parse_non_empty_string)]
        name: String,
    },
    /// Rename an existing playlist.
    Rename {
        /// Current playlist name.
        #[arg(value_name = "OLD_NAME", value_parser = parse_non_empty_string)]
        old_name: String,
        /// New playlist name.
        #[arg(value_name = "NEW_NAME", value_parser = parse_non_empty_string)]
        new_name: String,
    },
    /// Delete a saved playlist.
    Delete {
        /// Playlist name.
        #[arg(value_name = "NAME", value_parser = parse_non_empty_string)]
        name: String,
    },
    /// Import an `.m3u` or `.m3u8` playlist file into the library database.
    Import {
        /// Path to `.m3u` or `.m3u8` file.
        #[arg(value_name = "FILE", value_parser = parse_non_empty_path)]
        file: PathBuf,
        /// Optional target playlist name (defaults to file stem).
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty_string)]
        name: Option<String>,
    },
    /// Export a saved playlist to an `.m3u8` or `.m3u` file.
    Export {
        /// Playlist name to export.
        #[arg(value_name = "NAME", value_parser = parse_non_empty_string)]
        name: String,
        /// Output `.m3u` or `.m3u8` file path.
        #[arg(value_name = "FILE", value_parser = parse_non_empty_path)]
        file: PathBuf,
        /// Write relative paths when tracks reside under the output file's directory.
        #[arg(long, default_value_t = false)]
        relative: bool,
    },
}

/// Arguments for the `info` subcommand.
#[derive(Debug, Args, PartialEq, Eq)]
pub struct InfoArgs {
    /// Local file path or remote URL (`http://`, `https://`, `webdav://`, `webdavs://`, `smb://`).
    #[arg(value_name = "TARGET", value_parser = parse_non_empty_string)]
    pub target: String,

    /// Emit machine-readable JSON instead of formatted text.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

/// Arguments for the `scan` subcommand.
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct ScanArgs {
    /// Directory path(s) to scan (defaults to `[library].paths` in `config.toml`).
    #[arg(value_name = "DIR", value_parser = parse_non_empty_path)]
    pub paths: Vec<PathBuf>,

    /// Verify leading container magic headers on each discovered audio file.
    #[arg(long, default_value_t = false)]
    pub verify_headers: bool,

    /// Keep existing database entries for files missing under scanned directories.
    #[arg(long, default_value_t = false)]
    pub no_prune: bool,

    /// Re-extract metadata even when file size and modification time are unchanged.
    #[arg(long, default_value_t = false)]
    pub force: bool,

    /// Optional custom SQLite library database path.
    #[arg(long, value_name = "PATH", value_parser = parse_non_empty_path)]
    pub db: Option<PathBuf>,
}

/// Validates that a CLI path argument is not empty or whitespace-only.
fn parse_non_empty_path(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("path argument cannot be empty or whitespace-only".to_string());
    }
    Ok(PathBuf::from(raw))
}

/// Validates that a CLI string argument (path or URL) is not empty or whitespace-only.
fn parse_non_empty_string(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("target argument cannot be empty or whitespace-only".to_string());
    }
    Ok(trimmed.to_string())
}

/// Returns the application name and package version.
pub fn app_banner() -> String {
    format!("{} v{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
}

/// Installs a process-wide Ctrl+C handler once and returns the shared shutdown flag.
fn install_shutdown_handler() -> Arc<AtomicBool> {
    static SHUTDOWN_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    let flag = SHUTDOWN_FLAG.get_or_init(|| {
        let shutdown = Arc::new(AtomicBool::new(false));
        let signal_flag = Arc::clone(&shutdown);
        let _ = ctrlc::set_handler(move || {
            signal_flag.store(true, Ordering::SeqCst);
        });
        shutdown
    });
    Arc::clone(flag)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PlaybackControlAction {
    TogglePause,
    Pause,
    Resume,
    NextTrack,
    PreviousTrack,
    SeekForward,
    SeekBackward,
    SeekAbsolute(String),
    VolumeUp,
    VolumeDown,
    SetVolume(String),
    ToggleMute,
    Unmute,
    ShowStatus,
    Stop,
}

fn parse_playback_control_command(line: &str) -> Option<PlaybackControlAction> {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(arg) = lower
        .strip_prefix("vol ")
        .or_else(|| lower.strip_prefix("volume "))
    {
        return Some(PlaybackControlAction::SetVolume(arg.trim().to_string()));
    }
    if let Some(arg) = lower.strip_prefix("seek ") {
        return Some(PlaybackControlAction::SeekAbsolute(arg.trim().to_string()));
    }

    match lower.as_str() {
        "" | "space" | "pp" | "toggle" => Some(PlaybackControlAction::TogglePause),
        "pause" => Some(PlaybackControlAction::Pause),
        "resume" | "play" => Some(PlaybackControlAction::Resume),
        "n" | "next" => Some(PlaybackControlAction::NextTrack),
        "p" | "prev" | "previous" => Some(PlaybackControlAction::PreviousTrack),
        "f" | "ff" | "fwd" | "right" | ">" => Some(PlaybackControlAction::SeekForward),
        "b" | "bb" | "rew" | "back" | "left" | "<" => Some(PlaybackControlAction::SeekBackward),
        "+" | "up" | "vol+" => Some(PlaybackControlAction::VolumeUp),
        "-" | "down" | "vol-" => Some(PlaybackControlAction::VolumeDown),
        "m" | "mute" => Some(PlaybackControlAction::ToggleMute),
        "unmute" => Some(PlaybackControlAction::Unmute),
        "status" | "st" => Some(PlaybackControlAction::ShowStatus),
        "s" | "stop" | "q" | "quit" => Some(PlaybackControlAction::Stop),
        _ => None,
    }
}

fn parse_seek_position(raw: &str) -> Result<Duration, crate::audio::AudioError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(crate::audio::AudioError::SeekError(
            "seek target cannot be empty".to_string(),
        ));
    }

    if let Some((mins_str, secs_str)) = trimmed.split_once(':') {
        let mins: u64 = mins_str.parse().map_err(|_| {
            crate::audio::AudioError::SeekError(format!("invalid seek timestamp '{trimmed}'"))
        })?;
        let secs: f64 = secs_str.parse().map_err(|_| {
            crate::audio::AudioError::SeekError(format!("invalid seek timestamp '{trimmed}'"))
        })?;
        if !secs.is_finite() || !(0.0..60.0).contains(&secs) {
            return Err(crate::audio::AudioError::SeekError(format!(
                "seconds component in '{trimmed}' must be in 0..60"
            )));
        }
        return Ok(Duration::from_secs_f64((mins as f64) * 60.0 + secs));
    }

    let secs: f64 = trimmed.parse().map_err(|_| {
        crate::audio::AudioError::SeekError(format!(
            "expected seconds or mm:ss timestamp, got '{trimmed}'"
        ))
    })?;
    if !secs.is_finite() || secs < 0.0 {
        return Err(crate::audio::AudioError::SeekError(format!(
            "seek position must be a non-negative finite number, got '{trimmed}'"
        )));
    }
    Ok(Duration::from_secs_f64(secs))
}

fn apply_playback_control_action(
    controller: &PlaybackController,
    action: &PlaybackControlAction,
) -> Result<PlaybackState, crate::audio::AudioError> {
    match action {
        PlaybackControlAction::TogglePause => controller.toggle_pause(),
        PlaybackControlAction::Pause => {
            controller.pause()?;
            Ok(PlaybackState::Paused)
        }
        PlaybackControlAction::Resume => {
            controller.resume()?;
            Ok(PlaybackState::Playing)
        }
        PlaybackControlAction::NextTrack => {
            controller.next_track()?;
            Ok(controller.state())
        }
        PlaybackControlAction::PreviousTrack => {
            controller.previous_track()?;
            Ok(controller.state())
        }
        PlaybackControlAction::SeekForward => {
            controller.seek_forward(DEFAULT_SEEK_STEP)?;
            Ok(controller.state())
        }
        PlaybackControlAction::SeekBackward => {
            controller.seek_backward(DEFAULT_SEEK_STEP)?;
            Ok(controller.state())
        }
        PlaybackControlAction::SeekAbsolute(raw) => {
            let pos = parse_seek_position(raw)?;
            controller.seek(pos)?;
            Ok(controller.state())
        }
        PlaybackControlAction::VolumeUp => {
            controller.increase_volume();
            Ok(controller.state())
        }
        PlaybackControlAction::VolumeDown => {
            controller.decrease_volume();
            Ok(controller.state())
        }
        PlaybackControlAction::SetVolume(raw) => {
            let percent: i32 = raw.parse().map_err(|_| {
                crate::audio::AudioError::InvalidVolume(format!(
                    "expected integer percentage 0..=100, got '{raw}'"
                ))
            })?;
            let percent = u8::try_from(percent).map_err(|_| {
                crate::audio::AudioError::InvalidVolume(format!(
                    "volume percentage {percent}% is out of range (0..=100)"
                ))
            })?;
            controller.set_volume_percent(percent)?;
            Ok(controller.state())
        }
        PlaybackControlAction::ToggleMute => {
            controller.toggle_mute();
            Ok(controller.state())
        }
        PlaybackControlAction::Unmute => {
            controller.unmute();
            Ok(controller.state())
        }
        PlaybackControlAction::ShowStatus => Ok(controller.snapshot().state),
        PlaybackControlAction::Stop => {
            controller.stop()?;
            Ok(PlaybackState::Stopped)
        }
    }
}

fn spawn_stdin_control_thread(controller: PlaybackController, active: Arc<AtomicBool>) {
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        let mut line = String::new();
        while active.load(Ordering::Acquire) {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if !active.load(Ordering::Acquire) {
                        break;
                    }
                    if let Some(action) = parse_playback_control_command(&line) {
                        let is_volume_action = matches!(
                            action,
                            PlaybackControlAction::VolumeUp
                                | PlaybackControlAction::VolumeDown
                                | PlaybackControlAction::SetVolume(_)
                                | PlaybackControlAction::ToggleMute
                                | PlaybackControlAction::Unmute
                        );
                        let is_status_action = matches!(action, PlaybackControlAction::ShowStatus);
                        match apply_playback_control_action(&controller, &action) {
                            Ok(_) if is_status_action => {
                                print_snapshot_status(&controller.snapshot());
                            }
                            Ok(PlaybackState::Stopped) => break,
                            Ok(_) if is_volume_action => {
                                if controller.is_muted() {
                                    println!("Volume:  {}% (muted)", controller.volume_percent());
                                } else {
                                    println!("Volume:  {}%", controller.volume_percent());
                                }
                            }
                            Ok(_) => {}
                            Err(err) => eprintln!("Note:    {err}"),
                        }
                    } else {
                        eprintln!(
                            "Note:    unknown control '{}' (Enter/'toggle', 'n'/'p', 'f'/'b'/'seek <t>', '+'/'-'/'m', 'status', 's', Ctrl+C)",
                            line.trim()
                        );
                    }
                }
                Err(_) => break,
            }
        }
    });
}

/// Parses arguments from the process environment and executes the selected command.
pub fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config_path = crate::config::AppConfig::default_config_path();
    let (mut app_cfg, _) =
        crate::config::AppConfig::load_or_default_with_report(&config_path, false, false);
    if let Some(level) = cli.log_level {
        app_cfg.logging.level = level;
    }
    if let Some(path) = &cli.log_file {
        app_cfg.logging.log_file = Some(path.clone());
    }
    let allow_stderr = !matches!(cli.command, Some(Commands::Tui));
    crate::logging::init_logging(
        &app_cfg.logging,
        cli.log_level.map(|l| l.as_directive()),
        allow_stderr,
    )?;

    let shutdown = install_shutdown_handler();
    match &cli.command {
        Some(Commands::Play(args)) if io::stdin().is_terminal() => {
            let controller = PlaybackController::new();
            let active = Arc::new(AtomicBool::new(true));
            spawn_stdin_control_thread(controller.clone(), Arc::clone(&active));
            let result = execute_play(args, controller, shutdown, true);
            active.store(false, Ordering::Release);
            result
        }
        _ => execute_with_shutdown(cli, shutdown),
    }
}

/// Executes a parsed [`Cli`] command.
pub fn execute(cli: Cli) -> anyhow::Result<()> {
    execute_with_shutdown(cli, Arc::new(AtomicBool::new(false)))
}

/// Executes a parsed [`Cli`] command with an explicit shutdown signal flag.
pub fn execute_with_shutdown(cli: Cli, shutdown: Arc<AtomicBool>) -> anyhow::Result<()> {
    match cli.command {
        Some(Commands::Play(args)) => {
            execute_play(&args, PlaybackController::new(), shutdown, false)
        }
        Some(Commands::Info(args)) => execute_info(&args),
        Some(Commands::Scan(args)) => execute_scan(&args),
        Some(Commands::Playlist(args)) => execute_playlist(&args),
        Some(Commands::Tui) => {
            crate::tui::run_tui(shutdown)?;
            Ok(())
        }
        Some(Commands::Diagnostics(args)) => execute_diagnostics(&args),
        Some(Commands::Config(args)) => execute_config(&args),
        Some(Commands::Devices) => {
            let backends = crate::audio::available_output_backends();
            let backend_list: Vec<String> = backends.iter().map(ToString::to_string).collect();
            println!("Available output backends: {}", backend_list.join(", "));
            let devices = crate::audio::enumerate_output_devices()?;
            if devices.is_empty() {
                println!("No audio output devices found.");
            } else {
                println!("Available audio output devices:");
                for dev in devices {
                    let default_badge = if dev.is_default { " [default]" } else { "" };
                    let driver_badge = dev
                        .driver
                        .as_deref()
                        .map(|d| format!(" ({d})"))
                        .unwrap_or_default();
                    println!("  - {}{driver_badge}{default_badge}", dev.name);
                }
            }
            if let Ok(caps) =
                crate::audio::query_device_capabilities(None, crate::audio::OutputBackend::Auto)
            {
                let rates: Vec<String> = caps
                    .supported_sample_rates_hz
                    .iter()
                    .map(|(min, max)| {
                        if min == max {
                            format!("{min} Hz")
                        } else {
                            format!("{min}..={max} Hz")
                        }
                    })
                    .collect();
                println!(
                    "Default device capabilities ({}): rates [{}], channels {:?}, formats [{}], hardware exclusive verified: {}",
                    caps.backend,
                    rates.join(", "),
                    caps.supported_channels,
                    caps.supported_formats.join(", "),
                    caps.hardware_exclusive_verified
                );
            }
            Ok(())
        }
        None => {
            println!("{} — terminal Hi-Fi music player\n", app_banner());
            Cli::command().print_help()?;
            println!();
            Ok(())
        }
    }
}

fn execute_diagnostics(args: &DiagnosticsArgs) -> anyhow::Result<()> {
    let config_path = crate::config::AppConfig::default_config_path();
    let (app_cfg, _) =
        crate::config::AppConfig::load_or_default_with_report(&config_path, false, false);
    let report = crate::logging::generate_diagnostic_report(&app_cfg, &config_path);
    let rendered = report.to_formatted_text();

    if let Some(output_path) = &args.output {
        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(output_path, &rendered)?;
        println!(
            "Diagnostic report written to {}",
            crate::logging::sanitize_path_for_log(output_path)
        );
    } else {
        print!("{rendered}");
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct InspectedAudioInfo {
    source: String,
    descriptor: SourceDescriptor,
    stream: AudioStreamInfo,
    metadata: crate::metadata::TrackMetadata,
    bitrate_kbps: Option<u32>,
}

fn is_http_url(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_network_target(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    lower.starts_with("webdav://")
        || lower.starts_with("webdavs://")
        || lower.starts_with("smb://")
        || target.starts_with("\\\\")
}

fn sanitize_source_label(descriptor: &SourceDescriptor) -> String {
    if descriptor.is_local() || descriptor.id.starts_with("\\\\") {
        crate::logging::sanitize_path_for_log(Path::new(&descriptor.id))
    } else {
        crate::logging::sanitize_url_for_log(&descriptor.id)
    }
}

fn build_inspected_audio_info(
    descriptor: SourceDescriptor,
    stream: AudioStreamInfo,
    metadata: crate::metadata::TrackMetadata,
) -> InspectedAudioInfo {
    let bitrate_kbps = descriptor
        .capabilities
        .content_length
        .and_then(|bytes| estimate_bitrate_kbps(bytes, stream.duration))
        .or(metadata.bitrate_kbps);
    let source = sanitize_source_label(&descriptor);
    InspectedAudioInfo {
        source,
        descriptor,
        stream,
        metadata,
        bitrate_kbps,
    }
}

fn inspect_audio_target(target: &str) -> anyhow::Result<InspectedAudioInfo> {
    if is_http_url(target) {
        let http = HttpStreamSource::open(target)?;
        let (decoder, metadata, descriptor) = http.into_decoder_and_metadata()?;
        let stream = decoder.stream_info().clone();
        return Ok(build_inspected_audio_info(descriptor, stream, metadata));
    }

    if is_network_target(target) {
        let network = NetworkFileSource::open(target)?;
        let descriptor = network.descriptor();
        let decoder = FlacDecoder::from_audio_source(Box::new(network))?;
        let stream = decoder.stream_info().clone();
        let metadata = decoder.metadata().clone();
        return Ok(build_inspected_audio_info(descriptor, stream, metadata));
    }

    let local = LocalFileSource::open(Path::new(target))?;
    let validated = local.validated().clone();
    let descriptor = local.descriptor();
    let decoder = FlacDecoder::from_audio_source(Box::new(local))?;
    let stream = decoder.stream_info().clone();
    let mut metadata = crate::metadata::extract_metadata_or_default(&validated.path);
    if metadata.artwork.is_none() {
        metadata.artwork = decoder.metadata().artwork.clone();
        metadata.has_artwork |= decoder.metadata().has_artwork;
    }
    if metadata.title.is_none() {
        metadata.title = decoder.metadata().title.clone();
    }

    Ok(build_inspected_audio_info(descriptor, stream, metadata))
}

fn format_artwork_label(metadata: &crate::metadata::TrackMetadata) -> String {
    if let Some(art) = &metadata.artwork {
        let dims = art
            .dimensions
            .map(|d| format!("{}x{}, ", d.width, d.height))
            .unwrap_or_default();
        format!("{} {} ({dims}{} bytes)", art.format, art.role, art.byte_len)
    } else if metadata.has_artwork {
        "Present (exceeds memory cap)".to_string()
    } else {
        "None".to_string()
    }
}

fn format_info_text(info: &InspectedAudioInfo) -> String {
    let mut out = String::new();
    let duration_label = info
        .stream
        .duration
        .map_or_else(|| "Unknown".to_string(), format_duration);
    let size_label = info
        .descriptor
        .capabilities
        .content_length
        .map_or_else(|| "Unknown".to_string(), format_file_size);
    let bitrate_label = info
        .bitrate_kbps
        .map_or_else(|| "Unknown".to_string(), |b| format!("{b} kbps"));

    let _ = writeln!(out, "Source:          {}", info.source);
    let _ = writeln!(out, "Source Kind:     {}", info.descriptor.kind);
    let _ = writeln!(
        out,
        "Seeking:         {}",
        info.descriptor.capabilities.seek_indicator()
    );
    let _ = writeln!(out, "File Size:       {size_label}");
    let _ = writeln!(out, "Codec:           {}", info.stream.codec);
    let _ = writeln!(out, "Bit Depth:       {}", info.stream.bit_depth_label());
    let _ = writeln!(
        out,
        "Sample Rate:     {}",
        format_sample_rate_khz(info.stream.sample_rate)
    );
    let _ = writeln!(
        out,
        "Channels:        {}",
        info.stream.channel_configuration()
    );
    let _ = writeln!(
        out,
        "Decoded Format:  {}",
        info.stream.decoded_sample_format()
    );
    let _ = writeln!(out, "Duration:        {duration_label}");
    let _ = writeln!(out, "Bitrate:         {bitrate_label}");

    let track_num = match (info.metadata.track_number, info.metadata.track_total) {
        (Some(n), Some(t)) => format!("{n}/{t}"),
        (Some(n), None) => n.to_string(),
        _ => "Unknown".to_string(),
    };
    let disc_num = match (info.metadata.disc_number, info.metadata.disc_total) {
        (Some(n), Some(t)) => format!("{n}/{t}"),
        (Some(n), None) => n.to_string(),
        _ => "Unknown".to_string(),
    };
    let year_label = info
        .metadata
        .date
        .clone()
        .or_else(|| info.metadata.year.map(|y| y.to_string()))
        .unwrap_or_else(|| "Unknown".to_string());

    let _ = writeln!(
        out,
        "Title:           {}",
        info.metadata.title.as_deref().unwrap_or("Unknown")
    );
    let _ = writeln!(
        out,
        "Artist:          {}",
        info.metadata.artist.as_deref().unwrap_or("Unknown")
    );
    let _ = writeln!(
        out,
        "Album:           {}",
        info.metadata.album.as_deref().unwrap_or("Unknown")
    );
    let _ = writeln!(
        out,
        "Album Artist:    {}",
        info.metadata.album_artist.as_deref().unwrap_or("Unknown")
    );
    let _ = writeln!(out, "Track / Disc:    {track_num} / {disc_num}");
    let _ = writeln!(
        out,
        "Genre / Date:    {} / {year_label}",
        info.metadata.genre.as_deref().unwrap_or("Unknown")
    );
    let _ = writeln!(
        out,
        "Artwork:         {}",
        format_artwork_label(&info.metadata)
    );
    out
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_str(val: Option<&str>) -> String {
    match val {
        Some(s) => json_escape(s),
        None => "null".to_string(),
    }
}

fn json_opt_u64(val: Option<u64>) -> String {
    match val {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    }
}

fn format_info_json(info: &InspectedAudioInfo) -> String {
    let duration_ms = info.stream.duration.map(|d| d.as_millis() as u64);
    let (art_fmt, art_role, art_bytes, art_w, art_h) = match &info.metadata.artwork {
        Some(art) => (
            Some(art.format.to_string()),
            Some(art.role.to_string()),
            Some(art.byte_len as u64),
            art.dimensions.map(|d| u64::from(d.width)),
            art.dimensions.map(|d| u64::from(d.height)),
        ),
        None => (None, None, None, None, None),
    };

    format!(
        "{{\n  \"source\": {},\n  \"source_kind\": {},\n  \"seeking\": {},\n  \"file_size_bytes\": {},\n  \"codec\": {},\n  \"bit_depth\": {},\n  \"sample_rate_hz\": {},\n  \"channels\": {},\n  \"channel_layout\": {},\n  \"decoded_format\": {},\n  \"duration_ms\": {},\n  \"bitrate_kbps\": {},\n  \"tags\": {{\n    \"title\": {},\n    \"artist\": {},\n    \"album\": {},\n    \"album_artist\": {},\n    \"track_number\": {},\n    \"track_total\": {},\n    \"disc_number\": {},\n    \"disc_total\": {},\n    \"genre\": {},\n    \"year\": {},\n    \"date\": {}\n  }},\n  \"artwork\": {{\n    \"present\": {},\n    \"format\": {},\n    \"role\": {},\n    \"byte_len\": {},\n    \"width\": {},\n    \"height\": {}\n  }}\n}}\n",
        json_escape(&info.source),
        json_escape(&info.descriptor.kind.to_string()),
        json_escape(info.descriptor.capabilities.seek_indicator()),
        json_opt_u64(info.descriptor.capabilities.content_length),
        json_escape(info.stream.codec),
        json_opt_u64(info.stream.bits_per_sample.map(u64::from)),
        info.stream.sample_rate,
        info.stream.channels,
        json_escape(&info.stream.channel_configuration()),
        json_escape(info.stream.decoded_sample_format()),
        json_opt_u64(duration_ms),
        json_opt_u64(info.bitrate_kbps.map(u64::from)),
        json_opt_str(info.metadata.title.as_deref()),
        json_opt_str(info.metadata.artist.as_deref()),
        json_opt_str(info.metadata.album.as_deref()),
        json_opt_str(info.metadata.album_artist.as_deref()),
        json_opt_u64(info.metadata.track_number.map(u64::from)),
        json_opt_u64(info.metadata.track_total.map(u64::from)),
        json_opt_u64(info.metadata.disc_number.map(u64::from)),
        json_opt_u64(info.metadata.disc_total.map(u64::from)),
        json_opt_str(info.metadata.genre.as_deref()),
        json_opt_u64(info.metadata.year.map(u64::from)),
        json_opt_str(info.metadata.date.as_deref()),
        info.metadata.has_artwork,
        json_opt_str(art_fmt.as_deref()),
        json_opt_str(art_role.as_deref()),
        json_opt_u64(art_bytes),
        json_opt_u64(art_w),
        json_opt_u64(art_h),
    )
}

fn execute_info(args: &InfoArgs) -> anyhow::Result<()> {
    let info = inspect_audio_target(&args.target)?;
    if args.json {
        print!("{}", format_info_json(&info));
    } else {
        print!("{}", format_info_text(&info));
    }
    Ok(())
}

fn run_scan_with_config(
    args: &ScanArgs,
    config: &crate::config::AppConfig,
) -> anyhow::Result<(
    PathBuf,
    crate::library::ScanSummary,
    crate::library::IndexSummary,
)> {
    let roots = if args.paths.is_empty() {
        config.library.paths.clone()
    } else {
        args.paths.clone()
    };

    if roots.is_empty() {
        anyhow::bail!("no scan directories provided and [library].paths in config.toml is empty");
    }

    let db_path = args
        .db
        .clone()
        .unwrap_or_else(crate::library::LibraryDatabase::default_path);
    let mut db = crate::library::LibraryDatabase::open(&db_path)?;

    let scan_options = crate::library::ScanOptions {
        verify_headers: args.verify_headers || config.library.verify_headers,
        ..Default::default()
    };
    let index_options = crate::library::IndexOptions {
        force_reextract: args.force,
        prune_missing: !args.no_prune,
        detect_moves: true,
    };

    let scan_summary = crate::library::scan_directories(&roots, &scan_options)?;
    let index_summary =
        crate::library::index_scan_summary(&mut db, &roots, &scan_summary, &index_options)?;
    Ok((db_path, scan_summary, index_summary))
}

fn format_scan_summary(
    db_path: &Path,
    scan: &crate::library::ScanSummary,
    index: &crate::library::IndexSummary,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Database:    {}",
        crate::logging::sanitize_path_for_log(db_path)
    );
    let _ = writeln!(out, "Discovered:  {} track(s)", scan.tracks.len());
    let _ = writeln!(out, "Added:       {}", index.added_tracks);
    let _ = writeln!(out, "Updated:     {}", index.updated_tracks);
    let _ = writeln!(out, "Moved:       {}", index.moved_tracks);
    let _ = writeln!(out, "Unchanged:   {}", index.unchanged_tracks);
    let _ = writeln!(out, "Removed:     {}", index.removed_tracks);
    let _ = writeln!(out, "Warnings:    {}", scan.warnings.len());
    for warning in scan.warnings.iter().take(10) {
        let loc = warning
            .path
            .as_deref()
            .map(crate::logging::sanitize_path_for_log)
            .unwrap_or_else(|| "<scan>".to_string());
        let _ = writeln!(
            out,
            "  - {loc}: {}",
            crate::logging::redact_sensitive_text(&warning.message)
        );
    }
    if scan.warnings.len() > 10 {
        let _ = writeln!(
            out,
            "  ... and {} more warning(s)",
            scan.warnings.len() - 10
        );
    }
    out
}

fn execute_scan(args: &ScanArgs) -> anyhow::Result<()> {
    let config_path = crate::config::AppConfig::default_config_path();
    let (config, _) =
        crate::config::AppConfig::load_or_default_with_report(&config_path, false, false);
    let (db_path, scan_summary, index_summary) = run_scan_with_config(args, &config)?;
    print!(
        "{}",
        format_scan_summary(&db_path, &scan_summary, &index_summary)
    );
    Ok(())
}

fn execute_playlist(args: &PlaylistArgs) -> anyhow::Result<()> {
    let output = run_playlist_action(args)?;
    print!("{output}");
    Ok(())
}

fn run_playlist_action(args: &PlaylistArgs) -> anyhow::Result<String> {
    use crate::library::{
        LibraryDatabase, M3uWarning, NewTrackRecord, entries_from_playlist_tracks, parse_m3u_file,
        write_m3u8_file,
    };

    let db_path = args
        .db
        .clone()
        .unwrap_or_else(LibraryDatabase::default_path);
    let mut db = LibraryDatabase::open(&db_path)?;
    let mut out = String::new();

    match &args.action {
        PlaylistAction::List => {
            let playlists = db.list_playlists()?;
            if playlists.is_empty() {
                writeln!(out, "No saved playlists.")?;
            } else {
                for pl in playlists {
                    writeln!(out, "{} ({} tracks)", pl.name, pl.track_count)?;
                }
            }
        }
        PlaylistAction::Create { name } => {
            let created = db.create_playlist(name)?;
            writeln!(
                out,
                "Created playlist '{}' (id: {}).",
                created.name, created.id
            )?;
        }
        PlaylistAction::Rename { old_name, new_name } => {
            let pl = db
                .get_playlist_by_name(old_name)?
                .ok_or_else(|| anyhow::anyhow!("playlist '{}' not found", old_name))?;
            let renamed = db
                .rename_playlist(pl.id, new_name)?
                .ok_or_else(|| anyhow::anyhow!("playlist '{}' not found", old_name))?;
            writeln!(out, "Renamed playlist '{}' to '{}'.", pl.name, renamed.name)?;
        }
        PlaylistAction::Delete { name } => {
            let pl = db
                .get_playlist_by_name(name)?
                .ok_or_else(|| anyhow::anyhow!("playlist '{}' not found", name))?;
            db.delete_playlist(pl.id)?;
            writeln!(out, "Deleted playlist '{}'.", pl.name)?;
        }
        PlaylistAction::Import { file, name } => {
            let playlist_name = match name {
                Some(n) => n.clone(),
                None => file
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("cannot derive playlist name from '{}'", file.display())
                    })?,
            };

            let parsed = parse_m3u_file(file)?;
            let mut track_ids = Vec::with_capacity(parsed.entries.len());
            for entry in &parsed.entries {
                let path_str = entry.path.to_string_lossy();
                if let Some(existing) = db.get_track_by_path(&path_str)? {
                    track_ids.push(existing.id);
                    continue;
                }

                let file_size = std::fs::metadata(&entry.path).map(|m| m.len()).unwrap_or(0);
                let inserted = db.upsert_track(&NewTrackRecord {
                    source_path: path_str.into_owned(),
                    title: entry.title.clone(),
                    artist: entry.artist.clone(),
                    album: None,
                    album_artist: None,
                    artist_id: None,
                    album_id: None,
                    genre: None,
                    duration_ms: entry.duration_secs.map(|s| s.saturating_mul(1000)),
                    codec: entry
                        .path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.to_ascii_uppercase())
                        .unwrap_or_else(|| "UNKNOWN".to_string()),
                    sample_rate: None,
                    bit_depth: None,
                    channels: None,
                    file_size,
                    track_number: None,
                    disc_number: None,
                    last_modified: None,
                    ..Default::default()
                })?;
                track_ids.push(inserted.id);
            }

            let playlist = match db.get_playlist_by_name(&playlist_name)? {
                Some(existing) => existing,
                None => db.create_playlist(&playlist_name)?,
            };
            db.replace_playlist_tracks(playlist.id, &track_ids)?;

            writeln!(
                out,
                "Imported {} track(s) into playlist '{}'.",
                track_ids.len(),
                playlist.name
            )?;
            for warning in &parsed.warnings {
                match warning {
                    M3uWarning::MalformedDirective { line, content } => {
                        writeln!(
                            out,
                            "Warning (line {line}): malformed directive '{content}'"
                        )?;
                    }
                    M3uWarning::MissingTarget { line, path } => {
                        writeln!(
                            out,
                            "Warning (line {line}): missing target '{}'",
                            path.display()
                        )?;
                    }
                    M3uWarning::TruncatedByLimit { max_lines } => {
                        writeln!(out, "Warning: truncated playlist at {max_lines} lines")?;
                    }
                    M3uWarning::PathTraversal { line, target } => {
                        writeln!(
                            out,
                            "Warning (line {line}): rejected path traversal entry '{target}'"
                        )?;
                    }
                }
            }
        }
        PlaylistAction::Export {
            name,
            file,
            relative,
        } => {
            let pl = db
                .get_playlist_by_name(name)?
                .ok_or_else(|| anyhow::anyhow!("playlist '{}' not found", name))?;
            let tracks = db.get_playlist_tracks(pl.id)?;
            let entries = entries_from_playlist_tracks(&tracks);
            write_m3u8_file(file, &entries, *relative)?;
            writeln!(
                out,
                "Exported {} track(s) from '{}' to '{}'.",
                entries.len(),
                pl.name,
                file.display()
            )?;
        }
    }

    Ok(out)
}

fn execute_config(args: &ConfigArgs) -> anyhow::Result<()> {
    let target_path = args
        .path
        .clone()
        .unwrap_or_else(crate::config::AppConfig::default_config_path);

    match &args.action {
        ConfigAction::Path => {
            println!("{}", target_path.display());
        }
        ConfigAction::Show => {
            let (cfg, report) =
                crate::config::AppConfig::load_or_default_with_report(&target_path, true, true);
            match &report.status {
                crate::config::ConfigLoadStatus::Migrated {
                    from_version,
                    notes,
                } => {
                    eprintln!(
                        "Note: migrated config from v{from_version} to v{}: {}",
                        crate::config::CURRENT_CONFIG_VERSION,
                        notes.join("; ")
                    );
                }
                crate::config::ConfigLoadStatus::RecoveredFromInvalid {
                    reason,
                    backup_path,
                } => {
                    eprintln!(
                        "Warning: invalid configuration ({reason}); displaying defaults{}",
                        backup_path
                            .as_ref()
                            .map(|b| format!(" (backup saved to {})", b.display()))
                            .unwrap_or_default()
                    );
                }
                crate::config::ConfigLoadStatus::Loaded
                | crate::config::ConfigLoadStatus::DefaultUsed => {}
            }
            let rendered = toml::to_string_pretty(&cfg)?;
            print!("{rendered}");
        }
        ConfigAction::Init => {
            if target_path.exists() {
                println!(
                    "Configuration file already exists at {}",
                    target_path.display()
                );
            } else {
                crate::config::AppConfig::default().save(&target_path)?;
                println!("Default configuration written to {}", target_path.display());
            }
        }
        ConfigAction::Reset => {
            crate::config::AppConfig::default().save(&target_path)?;
            println!(
                "Configuration reset to defaults at {}",
                target_path.display()
            );
        }
    }
    Ok(())
}

fn execute_play(
    args: &PlayArgs,
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
    show_controls_hint: bool,
) -> anyhow::Result<()> {
    let config_path = crate::config::AppConfig::default_config_path();
    let (app_cfg, _) =
        crate::config::AppConfig::load_or_default_with_report(&config_path, true, true);

    let effective_volume = args
        .volume
        .unwrap_or(app_cfg.playback.default_volume_percent);
    controller.set_volume_percent(effective_volume)?;
    if args.mute {
        controller.mute();
    }
    let effective_device = args
        .device
        .clone()
        .or_else(|| app_cfg.playback.output_device.clone());
    if let Some(device) = effective_device {
        controller.set_output_device_preference(Some(device));
    }
    controller.set_output_backend(app_cfg.playback.output_backend);
    controller.set_output_mode(app_cfg.playback.output_mode);
    controller.set_resample_quality(app_cfg.playback.resample_quality);
    controller.set_auto_reconnect(app_cfg.playback.auto_reconnect);
    let _media_controls = crate::media_controls::MediaControlsHandle::start(
        &controller,
        app_cfg.playback.media_controls,
        Arc::clone(&shutdown),
    );
    let _ = controller.set_replay_gain_config(app_cfg.playback.replay_gain);
    let _ = controller.set_equalizer_config(app_cfg.playback.equalizer);
    controller.set_visualizer_enabled(app_cfg.playback.visualizer.enabled);

    println!("{}", app_banner());
    let observer = controller.clone();
    let mut hint_printed = false;
    let is_single_http_url = args.files.len() == 1
        && args.files[0].to_str().is_some_and(|s| {
            let lower = s.trim().to_ascii_lowercase();
            lower.starts_with("http://") || lower.starts_with("https://")
        });
    let is_single_network_target = args.files.len() == 1
        && args.files[0].to_str().is_some_and(|s| {
            let trimmed = s.trim();
            let lower = trimmed.to_ascii_lowercase();
            lower.starts_with("webdav://")
                || lower.starts_with("webdavs://")
                || lower.starts_with("smb://")
                || trimmed.starts_with(r"\\")
        });

    let mut handle_event = |event: PlaybackEvent| match event {
        PlaybackEvent::StateChanged(state) => {
            println!("Status:  {state}");
        }
        PlaybackEvent::TrackLoaded(info) => {
            print_track_info(
                &info,
                observer.current_track_index(),
                observer.track_count(),
            );
            if show_controls_hint && !hint_printed {
                hint_printed = true;
                println!(
                    "Controls: Enter/'toggle' pause, 'n'/'p' track, 'f'/'b'/'seek <t>' seek, '+'/'-'/'m' vol, 'status', 's' stop, Ctrl+C"
                );
            }
        }
    };

    let summary = if is_single_http_url {
        let url = args.files[0].to_string_lossy();
        crate::audio::play_http_flac_with_controller(
            url.trim(),
            crate::audio::HttpClientConfig::default(),
            controller,
            shutdown,
            &mut handle_event,
        )?
    } else if is_single_network_target {
        let loc = args.files[0].to_string_lossy();
        crate::audio::play_network_flac_with_controller(
            loc.trim(),
            crate::audio::HttpClientConfig::default(),
            controller,
            shutdown,
            &mut handle_event,
        )?
    } else {
        crate::audio::play_local_playlist_with_controller(
            &args.files,
            controller,
            shutdown,
            &mut handle_event,
        )?
    };

    if summary.final_state == PlaybackState::Stopped {
        println!(
            "Playback stopped after {}",
            format_duration(summary.elapsed)
        );
    }
    Ok(())
}

fn print_track_info(info: &PlaybackTrackInfo, track_index: Option<usize>, track_count: usize) {
    let display_name = info.metadata.display_title(&info.file.path);
    let bit_depth = info.stream.bit_depth_label();
    let duration = info
        .stream
        .duration
        .map_or_else(|| "unknown".to_string(), format_duration);

    let album_details = match (&info.metadata.album, info.metadata.year) {
        (Some(album), Some(year)) => format!(" ({album}, {year})"),
        (Some(album), None) => format!(" ({album})"),
        (None, Some(year)) => format!(" ({year})"),
        (None, None) => String::new(),
    };

    let file_size = crate::audio::format_file_size(info.file.size_bytes);
    let bitrate_part =
        crate::audio::estimate_bitrate_kbps(info.file.size_bytes, info.stream.duration)
            .map(|kbps| format!(" | {kbps} kbps"))
            .unwrap_or_default();

    if track_count > 1
        && let Some(idx) = track_index
    {
        println!(
            "Track:   [{}/{}] {display_name}{album_details} ({file_size}, {} bytes)",
            idx + 1,
            track_count,
            info.file.size_bytes
        );
    } else {
        println!(
            "Track:   {display_name}{album_details} ({file_size}, {} bytes)",
            info.file.size_bytes
        );
    }
    println!(
        "Source:  {} | {} Hz | {} | {} | {}{bitrate_part} | {}",
        info.stream.codec,
        info.stream.sample_rate,
        bit_depth,
        info.stream.channel_configuration(),
        duration,
        info.source.capabilities.seek_indicator()
    );
    println!(
        "Decoded: {} | {} Hz | {}",
        info.stream.decoded_sample_format(),
        info.stream.sample_rate,
        info.stream.channel_configuration(),
    );
    let status_label = info
        .output
        .status_telemetry_label(info.stream.sample_rate, false);
    println!(
        "Output:  {} | {} Hz | {} | {} | {} | {status_label}",
        info.output.name,
        info.output.sample_rate,
        crate::audio::format_channel_configuration(info.output.channels, None),
        info.output.sample_format,
        info.output.backend,
    );
    if let Some(reason) = &info.output.fallback_reason {
        println!("Note:    {reason}");
    }
    if let Some(artwork) = &info.metadata.artwork {
        println!("Artwork: {}", artwork.display_label());
    }
}

fn print_snapshot_status(snapshot: &crate::audio::PlaybackSnapshot) {
    let track_label = snapshot.track.as_ref().map_or_else(
        || "none".to_string(),
        |info| info.metadata.display_title(&info.file.path),
    );
    let total = snapshot
        .duration
        .map_or_else(|| "unknown".to_string(), format_duration);
    let volume_label = if snapshot.muted {
        format!("{}% (muted)", snapshot.volume_percent)
    } else {
        format!("{}%", snapshot.volume_percent)
    };
    let queue_label = match (snapshot.track_index, snapshot.track_count) {
        (Some(idx), count) if count > 1 => format!(" [{}/{}]", idx + 1, count),
        _ => String::new(),
    };
    let preload_label = if snapshot.is_next_preloaded {
        " [next preloaded]"
    } else {
        ""
    };
    println!(
        "Status:  {} | {}/{} | Vol {} | {track_label}{queue_label}{preload_label} (rev {})",
        snapshot.state,
        format_duration(snapshot.position),
        total,
        volume_label,
        snapshot.revision,
    );
    if let Some(err) = &snapshot.last_error {
        println!("Error:   {err}");
    }
}

fn format_duration(duration: Duration) -> String {
    let total_millis = duration.as_millis();
    let minutes = total_millis / 60_000;
    let seconds = (total_millis % 60_000) / 1_000;
    let hundredths = (total_millis % 1_000) / 10;
    format!("{minutes:02}:{seconds:02}.{hundredths:02}")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::error::ErrorKind;

    use super::*;

    #[test]
    fn clap_configuration_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn app_banner_includes_name_and_version() {
        let banner = app_banner();
        assert!(banner.starts_with("termwave v"));
        assert!(banner.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn version_flag_reports_package_version() {
        let err = Cli::try_parse_from(["termwave", "--version"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayVersion);
        let rendered = err.to_string();
        assert!(rendered.contains("termwave"));
        assert!(rendered.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn help_flag_lists_play_and_planned_commands() {
        let err = Cli::try_parse_from(["termwave", "--help"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayHelp);
        let rendered = err.to_string();
        assert!(rendered.contains("play"));
        assert!(rendered.contains("info"));
        assert!(rendered.contains("scan"));
        assert!(rendered.contains("tui"));
        assert!(rendered.contains("devices"));
    }

    #[test]
    fn parses_play_command_with_file_argument() {
        let cli = Cli::try_parse_from(["termwave", "play", "music/sample.flac"]).unwrap();
        assert_eq!(
            cli.command,
            Some(Commands::Play(PlayArgs {
                files: vec![PathBuf::from("music/sample.flac")],
                volume: None,
                mute: false,
                device: None,
            }))
        );

        let multi = Cli::try_parse_from([
            "termwave", "play", "--volume", "75", "--mute", "a.flac", "b.flac",
        ])
        .unwrap();
        assert_eq!(
            multi.command,
            Some(Commands::Play(PlayArgs {
                files: vec![PathBuf::from("a.flac"), PathBuf::from("b.flac")],
                volume: Some(75),
                mute: true,
                device: None,
            }))
        );

        let bad_vol = Cli::try_parse_from(["termwave", "play", "--volume", "150", "a.flac"]);
        assert!(bad_vol.is_err());
    }

    #[test]
    fn execute_play_plays_valid_flac_and_rejects_missing_file() {
        let missing = Cli::try_parse_from(["termwave", "play", "does_not_exist_12345.flac"])
            .expect("CLI syntax is valid");
        assert!(execute(missing).is_err());

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let valid = Cli::try_parse_from(["termwave", "play", &fixture.to_string_lossy()])
            .expect("CLI syntax is valid");
        match execute(valid) {
            Ok(()) => {}
            Err(err) => {
                // Allow headless CI without audio hardware, fail on any other error.
                let is_no_device = err
                    .downcast_ref::<crate::audio::AudioError>()
                    .is_some_and(|e| matches!(e, crate::audio::AudioError::NoOutputDevice));
                assert!(is_no_device, "unexpected CLI play error: {err}");
            }
        }
    }

    #[test]
    fn formats_duration_and_channels_cleanly() {
        assert_eq!(format_duration(Duration::from_millis(100)), "00:00.10");
        assert_eq!(format_duration(Duration::from_secs(125)), "02:05.00");
        assert_eq!(
            crate::audio::format_channel_configuration(1, None),
            "1 ch (Mono)"
        );
        assert_eq!(
            crate::audio::format_channel_configuration(2, None),
            "2 ch (Stereo)"
        );
        assert_eq!(
            crate::audio::format_channel_configuration(6, Some("5.1")),
            "6 ch (5.1)"
        );
    }

    #[test]
    fn rejects_play_command_without_file_argument() {
        let err = Cli::try_parse_from(["termwave", "play"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn rejects_empty_or_whitespace_file_argument() {
        for invalid in ["", "   ", "\t"] {
            let err = Cli::try_parse_from(["termwave", "play", invalid]).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::ValueValidation);
        }
    }

    #[test]
    fn rejects_unknown_flags() {
        let err = Cli::try_parse_from(["termwave", "--not-a-flag"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn parses_planned_commands_and_reports_unimplemented() {
        let scan = Cli::try_parse_from([
            "termwave",
            "scan",
            "/music",
            "--verify-headers",
            "--no-prune",
        ])
        .unwrap();
        assert_eq!(
            scan.command,
            Some(Commands::Scan(ScanArgs {
                paths: vec![PathBuf::from("/music")],
                verify_headers: true,
                no_prune: true,
                force: false,
                db: None,
            }))
        );

        let tui = Cli::try_parse_from(["termwave", "tui"]).unwrap();
        assert_eq!(tui.command, Some(Commands::Tui));
        assert!(execute(tui).is_err());

        let info = Cli::try_parse_from(["termwave", "info", "track.flac", "--json"]).unwrap();
        assert_eq!(
            info.command,
            Some(Commands::Info(InfoArgs {
                target: "track.flac".to_string(),
                json: true,
            }))
        );

        let devices = Cli::try_parse_from(["termwave", "devices"]).unwrap();
        assert_eq!(devices.command, Some(Commands::Devices));
        assert!(execute(devices).is_ok());
    }

    #[test]
    fn execute_with_no_subcommand_succeeds() {
        let cli = Cli::try_parse_from(["termwave"]).unwrap();
        assert_eq!(cli.command, None);
        assert!(execute(cli).is_ok());
    }

    #[test]
    fn parses_interactive_playback_control_commands() {
        assert_eq!(
            parse_playback_control_command("\n"),
            Some(PlaybackControlAction::TogglePause)
        );
        assert_eq!(
            parse_playback_control_command("  space "),
            Some(PlaybackControlAction::TogglePause)
        );
        assert_eq!(
            parse_playback_control_command("TOGGLE"),
            Some(PlaybackControlAction::TogglePause)
        );
        assert_eq!(
            parse_playback_control_command("pause"),
            Some(PlaybackControlAction::Pause)
        );
        assert_eq!(
            parse_playback_control_command("RESUME"),
            Some(PlaybackControlAction::Resume)
        );
        assert_eq!(
            parse_playback_control_command("play"),
            Some(PlaybackControlAction::Resume)
        );
        assert_eq!(
            parse_playback_control_command("n"),
            Some(PlaybackControlAction::NextTrack)
        );
        assert_eq!(
            parse_playback_control_command("NEXT"),
            Some(PlaybackControlAction::NextTrack)
        );
        assert_eq!(
            parse_playback_control_command("  p "),
            Some(PlaybackControlAction::PreviousTrack)
        );
        assert_eq!(
            parse_playback_control_command("prev"),
            Some(PlaybackControlAction::PreviousTrack)
        );
        assert_eq!(
            parse_playback_control_command("previous"),
            Some(PlaybackControlAction::PreviousTrack)
        );
        assert_eq!(
            parse_playback_control_command("s"),
            Some(PlaybackControlAction::Stop)
        );
        assert_eq!(
            parse_playback_control_command("STOP"),
            Some(PlaybackControlAction::Stop)
        );
        assert_eq!(
            parse_playback_control_command("+"),
            Some(PlaybackControlAction::VolumeUp)
        );
        assert_eq!(
            parse_playback_control_command("down"),
            Some(PlaybackControlAction::VolumeDown)
        );
        assert_eq!(
            parse_playback_control_command("m"),
            Some(PlaybackControlAction::ToggleMute)
        );
        assert_eq!(
            parse_playback_control_command("unmute"),
            Some(PlaybackControlAction::Unmute)
        );
        assert_eq!(
            parse_playback_control_command("vol 65"),
            Some(PlaybackControlAction::SetVolume("65".to_string()))
        );
        assert_eq!(
            parse_playback_control_command("quit"),
            Some(PlaybackControlAction::Stop)
        );
        assert_eq!(
            parse_playback_control_command("f"),
            Some(PlaybackControlAction::SeekForward)
        );
        assert_eq!(
            parse_playback_control_command("back"),
            Some(PlaybackControlAction::SeekBackward)
        );
        assert_eq!(
            parse_playback_control_command("seek 1:30"),
            Some(PlaybackControlAction::SeekAbsolute("1:30".to_string()))
        );
        assert_eq!(parse_playback_control_command("seek"), None);

        assert_eq!(parse_seek_position("90").unwrap(), Duration::from_secs(90));
        assert_eq!(
            parse_seek_position("1:30").unwrap(),
            Duration::from_secs(90)
        );
        assert_eq!(
            parse_seek_position("0:02.5").unwrap(),
            Duration::from_millis(2500)
        );
        assert!(parse_seek_position("-5").is_err());
        assert!(parse_seek_position("1:75").is_err());
        assert!(parse_seek_position("abc").is_err());
    }

    #[test]
    fn applies_playback_control_actions_with_state_validation() {
        let controller = PlaybackController::new();
        assert!(matches!(
            apply_playback_control_action(&controller, &PlaybackControlAction::TogglePause),
            Err(crate::audio::AudioError::InvalidState(_))
        ));
        assert!(matches!(
            apply_playback_control_action(&controller, &PlaybackControlAction::NextTrack),
            Err(crate::audio::AudioError::InvalidState(_))
        ));
        assert!(matches!(
            apply_playback_control_action(&controller, &PlaybackControlAction::PreviousTrack),
            Err(crate::audio::AudioError::InvalidState(_))
        ));
        assert!(matches!(
            apply_playback_control_action(&controller, &PlaybackControlAction::SeekForward),
            Err(crate::audio::AudioError::InvalidState(_))
        ));
        assert!(matches!(
            apply_playback_control_action(
                &controller,
                &PlaybackControlAction::SeekAbsolute("10".into())
            ),
            Err(crate::audio::AudioError::InvalidState(_))
        ));
        assert!(matches!(
            apply_playback_control_action(&controller, &PlaybackControlAction::Stop),
            Err(crate::audio::AudioError::InvalidState(_))
        ));

        apply_playback_control_action(&controller, &PlaybackControlAction::SetVolume("50".into()))
            .unwrap();
        assert_eq!(controller.volume_percent(), 50);
        apply_playback_control_action(&controller, &PlaybackControlAction::VolumeUp).unwrap();
        assert_eq!(controller.volume_percent(), 55);
        apply_playback_control_action(&controller, &PlaybackControlAction::VolumeDown).unwrap();
        assert_eq!(controller.volume_percent(), 50);
        apply_playback_control_action(&controller, &PlaybackControlAction::ToggleMute).unwrap();
        assert!(controller.is_muted());
        assert_eq!(
            apply_playback_control_action(&controller, &PlaybackControlAction::ShowStatus).unwrap(),
            PlaybackState::Stopped
        );
        assert_eq!(
            parse_playback_control_command("status"),
            Some(PlaybackControlAction::ShowStatus)
        );
        assert_eq!(
            parse_playback_control_command("st"),
            Some(PlaybackControlAction::ShowStatus)
        );
        assert!(matches!(
            apply_playback_control_action(
                &controller,
                &PlaybackControlAction::SetVolume("150".into())
            ),
            Err(crate::audio::AudioError::InvalidVolume(_))
        ));
    }

    #[test]
    fn parses_logging_flags_and_writes_diagnostic_report() {
        let cli = Cli::try_parse_from([
            "termwave",
            "--log-level",
            "debug",
            "--log-file",
            "termwave.log",
            "diagnostics",
        ])
        .unwrap();
        assert_eq!(cli.log_level, Some(crate::logging::LogLevel::Debug));
        assert_eq!(cli.log_file, Some(PathBuf::from("termwave.log")));
        assert_eq!(
            cli.command,
            Some(Commands::Diagnostics(DiagnosticsArgs { output: None }))
        );

        let report_path = std::env::temp_dir().join("termwave_phase53_diag_report.txt");
        let _ = std::fs::remove_file(&report_path);
        let cli_write = Cli::try_parse_from([
            "termwave",
            "diagnostics",
            "--output",
            report_path.to_str().unwrap(),
        ])
        .unwrap();
        execute(cli_write).expect("diagnostics command should succeed");

        let written = std::fs::read_to_string(&report_path).expect("read diagnostic output");
        assert!(written.contains("Termwave Diagnostic Report"));
        assert!(written.contains("Audio Subsystem"));
        let _ = std::fs::remove_file(&report_path);
    }

    #[test]
    fn executes_config_init_show_and_reset_commands() {
        let dir = std::env::temp_dir().join("termwave_phase54_cli_config");
        let _ = std::fs::remove_dir_all(&dir);
        let cfg_path = dir.join("config.toml");

        let init_cli = Cli::try_parse_from([
            "termwave",
            "config",
            "--path",
            cfg_path.to_str().unwrap(),
            "init",
        ])
        .unwrap();
        execute(init_cli).expect("config init should succeed");
        assert!(cfg_path.exists());

        // Customize, show, and reset cleanly back to defaults
        let mut custom = crate::config::AppConfig::load(&cfg_path).unwrap();
        custom.playback.default_volume_percent = 64;
        custom.save(&cfg_path).unwrap();

        let show_cli = Cli::try_parse_from([
            "termwave",
            "config",
            "--path",
            cfg_path.to_str().unwrap(),
            "show",
        ])
        .unwrap();
        execute(show_cli).expect("config show should succeed");

        let reset_cli = Cli::try_parse_from([
            "termwave",
            "config",
            "--path",
            cfg_path.to_str().unwrap(),
            "reset",
        ])
        .unwrap();
        execute(reset_cli).expect("config reset should succeed");
        let reset_cfg = crate::config::AppConfig::load(&cfg_path).unwrap();
        assert_eq!(reset_cfg, crate::config::AppConfig::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_info_inspects_valid_flac_and_formats_text_and_json() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let target = fixture.to_string_lossy().into_owned();

        let inspected = inspect_audio_target(&target).expect("fixture info should succeed");
        assert_eq!(inspected.stream.codec, "FLAC");
        assert_eq!(inspected.stream.bits_per_sample, Some(16));
        assert_eq!(inspected.stream.sample_rate, 44_100);
        assert_eq!(inspected.stream.channels, 2);
        assert_eq!(
            inspected.descriptor.capabilities.seek_indicator(),
            "Seekable"
        );

        let text = format_info_text(&inspected);
        assert!(text.contains("Codec:           FLAC"));
        assert!(text.contains("Bit Depth:       16-bit"));
        assert!(text.contains("Sample Rate:     44.1 kHz"));
        assert!(text.contains("Seeking:         Seekable"));
        assert!(text.contains("Artwork:"));

        let json = format_info_json(&inspected);
        assert!(json.contains("\"codec\": \"FLAC\""));
        assert!(json.contains("\"bit_depth\": 16"));
        assert!(json.contains("\"sample_rate_hz\": 44100"));
        assert!(json.contains("\"channels\": 2"));
        assert!(json.contains("\"seeking\": \"Seekable\""));

        let cli = Cli::try_parse_from(["termwave", "info", &target, "--json"]).unwrap();
        execute(cli).expect("termwave info CLI execution should succeed");
    }

    #[test]
    fn execute_info_rejects_missing_and_unsupported_files() {
        let missing = Cli::try_parse_from(["termwave", "info", "does_not_exist_12345.flac"])
            .expect("CLI syntax valid");
        assert!(execute(missing).is_err());

        let dir = std::env::temp_dir().join(format!(
            "termwave_cli_info_bad_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bad_file = dir.join("not_audio.mp3");
        std::fs::write(&bad_file, b"ID3dummy_payload").unwrap();

        let unsupported =
            Cli::try_parse_from(["termwave", "info", bad_file.to_str().unwrap()]).unwrap();
        assert!(execute(unsupported).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_info_inspects_remote_http_flac_and_sanitizes_credentials() {
        use std::io::Write as _;
        use std::net::TcpListener;

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_24bit_96000_mono.flac");
        let bytes = std::fs::read(&fixture).expect("fixture readable");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0_u8; 1024];
                let _ = io::Read::read(&mut stream, &mut req_buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&bytes);
                let _ = stream.flush();
            }
        });

        let secret_url = format!(
            "http://alice:super_secret@127.0.0.1:{}/track.flac?token=xyz",
            addr.port()
        );
        let inspected = inspect_audio_target(&secret_url).expect("remote HTTP info should succeed");
        assert_eq!(inspected.stream.codec, "FLAC");
        assert_eq!(inspected.stream.bits_per_sample, Some(24));
        assert_eq!(inspected.stream.sample_rate, 96_000);
        assert_eq!(inspected.stream.channels, 1);
        assert!(!inspected.source.contains("super_secret"));
        assert!(!inspected.source.contains("alice"));
        assert!(!inspected.source.contains("token=xyz"));

        let _ = server.join();
    }

    #[test]
    fn execute_scan_indexes_directory_and_respects_flags() {
        let dir = std::env::temp_dir().join(format!(
            "termwave_cli_scan_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let music_dir = dir.join("music");
        std::fs::create_dir_all(&music_dir).unwrap();
        let db_path = dir.join("library.db");

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let track_path = music_dir.join("song.flac");
        std::fs::copy(&fixture, &track_path).unwrap();

        let cli = Cli::try_parse_from([
            "termwave",
            "scan",
            music_dir.to_str().unwrap(),
            "--verify-headers",
            "--db",
            db_path.to_str().unwrap(),
        ])
        .unwrap();
        execute(cli).expect("initial scan should succeed");

        let db = crate::library::LibraryDatabase::open(&db_path).unwrap();
        assert_eq!(db.list_tracks().unwrap().len(), 1);
        drop(db);

        // Second scan sees unchanged track
        let args = ScanArgs {
            paths: vec![music_dir.clone()],
            verify_headers: true,
            no_prune: false,
            force: false,
            db: Some(db_path.clone()),
        };
        let cfg = crate::config::AppConfig::default();
        let (_, scan2, idx2) = run_scan_with_config(&args, &cfg).unwrap();
        assert_eq!(scan2.tracks.len(), 1);
        assert_eq!(idx2.unchanged_tracks, 1);
        assert_eq!(idx2.added_tracks, 0);

        // Remove file and scan with --no-prune: entry stays in DB
        std::fs::remove_file(&track_path).unwrap();
        let no_prune_args = ScanArgs {
            no_prune: true,
            ..args.clone()
        };
        let (_, scan3, idx3) = run_scan_with_config(&no_prune_args, &cfg).unwrap();
        assert_eq!(scan3.tracks.len(), 0);
        assert_eq!(idx3.removed_tracks, 0);

        // Scan without --no-prune: entry is pruned
        let (_, _, idx4) = run_scan_with_config(&args, &cfg).unwrap();
        assert_eq!(idx4.removed_tracks, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_scan_rejects_empty_roots_and_missing_directory() {
        let empty_args = ScanArgs {
            paths: Vec::new(),
            verify_headers: false,
            no_prune: false,
            force: false,
            db: None,
        };
        let cfg = crate::config::AppConfig::default();
        assert!(run_scan_with_config(&empty_args, &cfg).is_err());

        let missing_cli =
            Cli::try_parse_from(["termwave", "scan", "does_not_exist_scan_dir_12345"]).unwrap();
        assert!(execute(missing_cli).is_err());
    }

    #[test]
    fn parses_and_executes_playlist_cli_subcommands_end_to_end() {
        let temp_dir = std::env::temp_dir().join("termwave_phase73_playlist_cli_test");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let db_path = temp_dir.join("library.db");
        let db_str = db_path.to_string_lossy().into_owned();
        let track_path = temp_dir.join("track_01.flac");
        std::fs::write(&track_path, b"fLaC").unwrap();

        let m3u_in = temp_dir.join("import.m3u8");
        std::fs::write(
            &m3u_in,
            "#EXTM3U\n#EXTINF:200,Miles Davis - Blue\ntrack_01.flac\nmissing.flac\n",
        )
        .unwrap();

        // Create & Rename
        let cli_create =
            Cli::try_parse_from(["termwave", "playlist", "--db", &db_str, "create", "Jazz"])
                .unwrap();
        assert!(matches!(
            cli_create.command,
            Some(Commands::Playlist(PlaylistArgs {
                action: PlaylistAction::Create { .. },
                ..
            }))
        ));
        if let Some(Commands::Playlist(args)) = cli_create.command {
            let out = run_playlist_action(&args).unwrap();
            assert!(out.contains("Created playlist 'Jazz'"));
        }

        let cli_rename = Cli::try_parse_from([
            "termwave",
            "playlist",
            "--db",
            &db_str,
            "rename",
            "Jazz",
            "Late Jazz",
        ])
        .unwrap();
        if let Some(Commands::Playlist(args)) = cli_rename.command {
            let out = run_playlist_action(&args).unwrap();
            assert!(out.contains("Renamed playlist 'Jazz' to 'Late Jazz'"));
        }

        // Import M3U8 (with warning for missing.flac)
        let cli_import = Cli::try_parse_from([
            "termwave",
            "playlist",
            "--db",
            &db_str,
            "import",
            &m3u_in.to_string_lossy(),
            "--name",
            "Imported",
        ])
        .unwrap();
        if let Some(Commands::Playlist(args)) = cli_import.command {
            let out = run_playlist_action(&args).unwrap();
            assert!(out.contains("Imported 1 track(s) into playlist 'Imported'"));
            assert!(out.contains("Warning (line 4): missing target"));
        }

        // List
        let cli_list =
            Cli::try_parse_from(["termwave", "playlist", "--db", &db_str, "list"]).unwrap();
        if let Some(Commands::Playlist(args)) = cli_list.command {
            let out = run_playlist_action(&args).unwrap();
            assert!(out.contains("Imported (1 tracks)"));
            assert!(out.contains("Late Jazz (0 tracks)"));
        }

        // Export
        let m3u_out = temp_dir.join("exported.m3u8");
        let cli_export = Cli::try_parse_from([
            "termwave",
            "playlist",
            "--db",
            &db_str,
            "export",
            "Imported",
            &m3u_out.to_string_lossy(),
            "--relative",
        ])
        .unwrap();
        if let Some(Commands::Playlist(args)) = cli_export.command {
            let out = run_playlist_action(&args).unwrap();
            assert!(out.contains("Exported 1 track(s) from 'Imported'"));
        }
        let exported_text = std::fs::read_to_string(&m3u_out).unwrap();
        assert!(exported_text.contains("track_01.flac"));

        // Delete
        let cli_delete = Cli::try_parse_from([
            "termwave",
            "playlist",
            "--db",
            &db_str,
            "delete",
            "Late Jazz",
        ])
        .unwrap();
        if let Some(Commands::Playlist(args)) = cli_delete.command {
            let out = run_playlist_action(&args).unwrap();
            assert!(out.contains("Deleted playlist 'Late Jazz'"));
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
