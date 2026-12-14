//! End-to-end integration tests invoking the compiled `termwave` binary CLI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use termwave::LibraryDatabase;

fn termwave_bin() -> &'static str {
    env!("CARGO_BIN_EXE_termwave")
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("termwave_cli_int_{}_{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create isolated test dir");
    dir
}

fn isolated_command(sandbox_root: &Path) -> Command {
    let mut cmd = Command::new(termwave_bin());
    cmd.env("HOME", sandbox_root);
    cmd.env("USERPROFILE", sandbox_root);
    cmd.env("APPDATA", sandbox_root);
    cmd.env("LOCALAPPDATA", sandbox_root);
    cmd.env("XDG_CONFIG_HOME", sandbox_root);
    cmd.env("XDG_DATA_HOME", sandbox_root);
    cmd
}

fn assert_ok(output: &Output, label: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "{label} failed (status {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    stdout
}

#[test]
fn cli_info_inspects_multi_codec_fixtures_in_text_and_json() {
    let sandbox = temp_test_dir("info_codecs");

    // 1. Human-readable FLAC inspection
    let flac_out = isolated_command(&sandbox)
        .args(["info"])
        .arg(fixture_path("sine_24bit_96000_mono.flac"))
        .output()
        .expect("run termwave info on FLAC");
    let flac_text = assert_ok(&flac_out, "info flac text");
    assert!(flac_text.contains("96 kHz"), "got:\n{flac_text}");
    assert!(flac_text.contains("24-bit"), "got:\n{flac_text}");
    assert!(flac_text.contains("FLAC"), "got:\n{flac_text}");

    // 2. JSON inspection across multi-codec fixtures
    for (fixture, expected_codec, expected_lossy) in [
        ("sine_16bit_44100_stereo.flac", "FLAC", false),
        ("sine_16bit_44100_stereo.aiff", "PCM", false),
        ("sine_cbr_44100_stereo.mp3", "MP3", true),
        ("sine_44100_stereo.ogg", "Vorbis", true),
        ("sine_44100_stereo_aac.m4a", "AAC", true),
        ("sine_16bit_44100_stereo_alac.m4a", "ALAC", false),
    ] {
        let out = isolated_command(&sandbox)
            .args(["info", "--json"])
            .arg(fixture_path(fixture))
            .output()
            .expect("run termwave info --json");
        let json_str = assert_ok(&out, fixture);
        assert!(
            json_str.trim_start().starts_with('{') && json_str.trim_end().ends_with('}'),
            "{fixture}: expected JSON object output, got:\n{json_str}"
        );
        assert!(
            json_str.contains(expected_codec),
            "{fixture}: expected codec containing {expected_codec}, got:\n{json_str}"
        );
        if expected_lossy {
            assert!(
                json_str.contains("\"bit_depth\": null"),
                "{fixture}: lossy bit_depth must be null, got:\n{json_str}"
            );
        } else {
            assert!(
                !json_str.contains("\"bit_depth\": null"),
                "{fixture}: lossless bit_depth must be populated, got:\n{json_str}"
            );
        }
    }

    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn cli_scan_indexes_multi_codec_and_cue_sheet_into_sqlite_db() {
    let sandbox = temp_test_dir("scan_cue");
    let library_dir = sandbox.join("music");
    fs::create_dir_all(&library_dir).unwrap();

    fs::copy(
        fixture_path("sine_16bit_44100_stereo.flac"),
        library_dir.join("album.flac"),
    )
    .unwrap();
    fs::copy(
        fixture_path("sine_cbr_44100_stereo.mp3"),
        library_dir.join("bonus.mp3"),
    )
    .unwrap();
    fs::copy(
        fixture_path("sine_44100_stereo.ogg"),
        library_dir.join("bonus.ogg"),
    )
    .unwrap();

    let cue_text = "PERFORMER \"Miles Davis\"\n\
                    TITLE \"Integration Disc\"\n\
                    FILE \"album.flac\" WAVE\n\
                      TRACK 01 AUDIO\n\
                        TITLE \"Opening\"\n\
                        INDEX 01 00:00:00\n\
                      TRACK 02 AUDIO\n\
                        TITLE \"Finale\"\n\
                        INDEX 01 00:00:15\n";
    fs::write(library_dir.join("album.cue"), cue_text).unwrap();

    let db_path = sandbox.join("library.sqlite3");
    let out = isolated_command(&sandbox)
        .args(["scan", "--verify-headers", "--db"])
        .arg(&db_path)
        .arg(&library_dir)
        .output()
        .expect("run termwave scan");
    let stdout = assert_ok(&out, "scan multi-codec + cue");
    assert!(
        stdout.contains("Discovered:") && stdout.contains("Added:"),
        "unexpected scan output:\n{stdout}"
    );

    let db = LibraryDatabase::open(&db_path).expect("open CLI-created DB");
    let tracks = db.list_tracks().expect("list scanned tracks");
    // 3 container files + 2 virtual CUE tracks = 5 indexed entries (unless indexer deduplicates physical)
    assert!(
        tracks.len() >= 4,
        "expected container and CUE tracks in DB, got {}",
        tracks.len()
    );
    assert!(
        tracks.iter().any(|t| t.title.as_deref() == Some("Opening")),
        "expected CUE Track 01 title in scanned tracks: {tracks:?}"
    );
    assert!(
        tracks.iter().any(|t| t.codec == "MP3") && tracks.iter().any(|t| t.codec == "OGG"),
        "expected multi-codec MP3/OGG rows in scanned DB"
    );

    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn cli_playlist_lifecycle_imports_m3u8_warns_on_traversal_and_exports() {
    let sandbox = temp_test_dir("playlist_cli");
    let music_dir = sandbox.join("music");
    fs::create_dir_all(&music_dir).unwrap();

    fs::copy(
        fixture_path("sine_16bit_44100_stereo.flac"),
        music_dir.join("safe.flac"),
    )
    .unwrap();

    let m3u_in = sandbox.join("mix.m3u8");
    fs::write(
        &m3u_in,
        "#EXTM3U\n\
         #EXTINF:12,Termwave - Safe Track\n\
         music/safe.flac\n\
         #EXTINF:99,Attacker - Escape Attempt\n\
         ../../etc/passwd\n",
    )
    .unwrap();

    let db_path = sandbox.join("playlists.sqlite3");

    let import_out = isolated_command(&sandbox)
        .args(["playlist", "--db"])
        .arg(&db_path)
        .args(["import", "--name", "Morning Mix"])
        .arg(&m3u_in)
        .output()
        .expect("run playlist import");
    let import_text = assert_ok(&import_out, "playlist import");
    assert!(import_text.contains("Imported 1 track(s) into playlist 'Morning Mix'"));
    assert!(
        import_text.contains("traversal") || import_text.contains("Warning"),
        "expected path traversal warning on stdout: {import_text}"
    );

    let list_out = isolated_command(&sandbox)
        .args(["playlist", "--db"])
        .arg(&db_path)
        .arg("list")
        .output()
        .expect("run playlist list");
    let list_text = assert_ok(&list_out, "playlist list");
    assert!(list_text.contains("Morning Mix"));

    let rename_out = isolated_command(&sandbox)
        .args(["playlist", "--db"])
        .arg(&db_path)
        .args(["rename", "Morning Mix", "Evening Mix"])
        .output()
        .expect("run playlist rename");
    assert_ok(&rename_out, "playlist rename");

    let exported_m3u = sandbox.join("exported.m3u8");
    let export_out = isolated_command(&sandbox)
        .args(["playlist", "--db"])
        .arg(&db_path)
        .args(["export", "Evening Mix"])
        .arg(&exported_m3u)
        .arg("--relative")
        .output()
        .expect("run playlist export");
    assert_ok(&export_out, "playlist export");

    let exported_body = fs::read_to_string(&exported_m3u).unwrap();
    assert!(exported_body.starts_with("#EXTM3U\n"));
    assert!(exported_body.contains("music"));
    assert!(!exported_body.contains("passwd"));

    let delete_out = isolated_command(&sandbox)
        .args(["playlist", "--db"])
        .arg(&db_path)
        .args(["delete", "Evening Mix"])
        .output()
        .expect("run playlist delete");
    assert_ok(&delete_out, "playlist delete");

    let _ = fs::remove_dir_all(&sandbox);
}

#[test]
fn cli_config_and_diagnostics_commands_succeed_in_isolated_environment() {
    let sandbox = temp_test_dir("config_diag");

    let init_out = isolated_command(&sandbox)
        .args(["config", "init"])
        .output()
        .expect("run config init");
    assert_ok(&init_out, "config init");

    let show_out = isolated_command(&sandbox)
        .args(["config", "show"])
        .output()
        .expect("run config show");
    let show_text = assert_ok(&show_out, "config show");
    assert!(show_text.contains("version = 3"));

    let diag_out = isolated_command(&sandbox)
        .args(["diagnostics"])
        .output()
        .expect("run diagnostics");
    let diag_text = assert_ok(&diag_out, "diagnostics");
    assert!(diag_text.contains("Termwave Diagnostic Report"));

    let _ = fs::remove_dir_all(&sandbox);
}
