//! Integration tests for FLAC decoding across supported and error cases.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use termwave::audio::{
    AudioError, BufferedStreamSource, FlacDecoder, HttpClientConfig, HttpStreamSource,
    LocalFileSource, MIN_STREAM_BUFFER_BYTES, MemoryAudioSource,
    NonSeekableSource as EngineNonSeekableSource, SourceCapabilities, SourceKind,
    StreamBufferConfig,
};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn decode_all(decoder: &mut FlacDecoder) -> Result<(usize, usize, f32), AudioError> {
    let mut packets = 0_usize;
    let mut total_samples = 0_usize;
    let mut peak = 0.0_f32;

    while let Some(samples) = decoder.decode_next()? {
        packets += 1;
        total_samples += samples.len();
        for &sample in samples {
            assert!(
                sample.is_finite() && (-1.0..=1.0).contains(&sample),
                "decoded PCM sample out of normalized range: {sample}"
            );
            peak = peak.max(sample.abs());
        }
    }

    // Calling decode_next again after EOF remains cleanly finished.
    assert!(decoder.decode_next()?.is_none());

    Ok((packets, total_samples, peak))
}

#[test]
fn decodes_16bit_44100hz_stereo_flac() {
    let mut decoder = FlacDecoder::open(fixture_path("sine_16bit_44100_stereo.flac"))
        .expect("open 16-bit/44.1kHz stereo fixture");

    let info = decoder.stream_info().clone();
    assert_eq!(info.codec, "FLAC");
    assert_eq!(info.sample_rate, 44_100);
    assert_eq!(info.bits_per_sample, Some(16));
    assert_eq!(info.channels, 2);
    assert_eq!(info.total_frames, Some(4_410));

    let (packets, total_samples, peak) = decode_all(&mut decoder).expect("decode full stream");
    assert!(packets >= 1);
    assert_eq!(decoder.decoded_frames(), 4_410);
    assert_eq!(total_samples, 4_410 * 2);
    assert!(peak > 0.05, "expected audible sine energy, got peak {peak}");
}

#[test]
fn decodes_24bit_48000hz_stereo_flac() {
    let mut decoder = FlacDecoder::open(fixture_path("sine_24bit_48000_stereo.flac"))
        .expect("open 24-bit/48kHz stereo fixture");

    let info = decoder.stream_info().clone();
    assert_eq!(info.sample_rate, 48_000);
    assert_eq!(info.bits_per_sample, Some(24));
    assert_eq!(info.channels, 2);
    assert_eq!(info.total_frames, Some(4_800));

    let (_, total_samples, peak) = decode_all(&mut decoder).expect("decode full stream");
    assert_eq!(decoder.decoded_frames(), 4_800);
    assert_eq!(total_samples, 4_800 * 2);
    assert!(peak > 0.05);
}

#[test]
fn decodes_24bit_96000hz_mono_flac() {
    let mut decoder = FlacDecoder::open(fixture_path("sine_24bit_96000_mono.flac"))
        .expect("open 24-bit/96kHz mono fixture");

    let info = decoder.stream_info().clone();
    assert_eq!(info.sample_rate, 96_000);
    assert_eq!(info.bits_per_sample, Some(24));
    assert_eq!(info.channels, 1);
    assert_eq!(info.total_frames, Some(9_600));

    let (_, total_samples, peak) = decode_all(&mut decoder).expect("decode full stream");
    assert_eq!(decoder.decoded_frames(), 9_600);
    assert_eq!(total_samples, 9_600);
    assert!(peak > 0.05);
}

#[test]
fn decodes_24bit_192000hz_stereo_flac_across_multiple_packets() {
    let mut decoder = FlacDecoder::open(fixture_path("sine_24bit_192000_stereo.flac"))
        .expect("open 24-bit/192kHz stereo fixture");

    let info = decoder.stream_info().clone();
    assert_eq!(info.sample_rate, 192_000);
    assert_eq!(info.bits_per_sample, Some(24));
    assert_eq!(info.channels, 2);
    assert_eq!(info.total_frames, Some(19_200));

    let (packets, total_samples, peak) = decode_all(&mut decoder).expect("decode full stream");
    assert!(packets >= 2, "expected multi-packet stream, got {packets}");
    assert_eq!(decoder.decoded_frames(), 19_200);
    assert_eq!(total_samples, 19_200 * 2);
    assert!(peak > 0.05);
}

#[test]
fn decodes_from_in_memory_media_source() {
    let bytes = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture bytes");
    let mut decoder = FlacDecoder::from_source(Box::new(Cursor::new(bytes)), Some("flac"))
        .expect("decode from memory cursor");

    let (_, total_samples, _) = decode_all(&mut decoder).expect("decode memory stream");
    assert_eq!(total_samples, 4_410 * 2);
}

#[test]
fn detects_truncated_flac_stream() {
    let full = fs::read(fixture_path("sine_24bit_192000_stereo.flac")).expect("read fixture bytes");

    // Truncation inside metadata header is detected while opening.
    let header_truncated = full[..128].to_vec();
    let header_err =
        FlacDecoder::from_source(Box::new(Cursor::new(header_truncated)), Some("flac"))
            .err()
            .expect("truncated header must fail");
    assert!(
        matches!(header_err, AudioError::DecodeError(_)),
        "expected DecodeError for truncated header, got {header_err:?}"
    );

    // Truncation mid-audio stream is detected while decoding frames.
    let audio_truncated = full[..full.len() - 512].to_vec();
    let mut decoder =
        FlacDecoder::from_source(Box::new(Cursor::new(audio_truncated)), Some("flac"))
            .expect("header still parses before truncated audio frames");

    let err = decode_all(&mut decoder).unwrap_err();
    assert!(
        matches!(err, AudioError::DecodeError(_)),
        "expected DecodeError for truncated audio stream, got {err:?}"
    );
}

#[test]
fn detects_corrupted_flac_frame_data() {
    let mut bytes =
        fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture bytes");
    // Corrupt bytes near the end of the file inside encoded audio frame data.
    let start = bytes.len().saturating_sub(256);
    for byte in &mut bytes[start..start + 64] {
        *byte ^= 0xFF;
    }

    let mut decoder = FlacDecoder::from_source(Box::new(Cursor::new(bytes)), Some("flac"))
        .expect("container header remains intact");

    let err = decode_all(&mut decoder).unwrap_err();
    assert!(
        matches!(err, AudioError::DecodeError(_)),
        "expected DecodeError for corrupted FLAC frame, got {err:?}"
    );
}

#[test]
fn rejects_unsupported_non_flac_container() {
    // Minimal RIFF/WAVE header (unsupported because only FLAC decoding is enabled).
    let wav_header = b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00\x44\xAC\x00\x00\x10\xB1\x02\x00\x04\x00\x10\x00data\x00\x00\x00\x00";
    let err = FlacDecoder::from_source(Box::new(Cursor::new(wav_header.to_vec())), Some("wav"));
    assert!(err.is_err());
}

#[test]
fn detects_stream_truncated_before_audio_frames() {
    let full = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture bytes");
    // Truncate right around end of metadata blocks so no full frame can be decoded.
    let truncated = full[..350.min(full.len())].to_vec();
    if let Ok(mut decoder) =
        FlacDecoder::from_source(Box::new(Cursor::new(truncated)), Some("flac"))
    {
        let err = decode_all(&mut decoder).unwrap_err();
        assert!(matches!(err, AudioError::DecodeError(_)));
    }
}

struct NonSeekableSource {
    inner: Cursor<Vec<u8>>,
}

impl std::io::Read for NonSeekableSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl std::io::Seek for NonSeekableSource {
    fn seek(&mut self, _pos: std::io::SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "stream does not support seeking",
        ))
    }
}

impl symphonia::core::io::MediaSource for NonSeekableSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

#[test]
fn respects_source_seeking_capabilities_when_non_seekable() {
    let bytes = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture bytes");
    let mut decoder = FlacDecoder::from_source(
        Box::new(NonSeekableSource {
            inner: Cursor::new(bytes),
        }),
        Some("flac"),
    )
    .expect("non-seekable FLAC stream should still open and decode sequentially");

    assert!(!decoder.is_seekable());
    assert!(!decoder.seek_capabilities().is_seekable);
    assert!(matches!(
        decoder.seek(std::time::Duration::from_millis(20)),
        Err(AudioError::SeekUnsupported(_))
    ));
    assert!(matches!(
        decoder.seek_forward(std::time::Duration::from_millis(10)),
        Err(AudioError::SeekUnsupported(_))
    ));
    assert!(matches!(
        decoder.seek_backward(std::time::Duration::from_millis(10)),
        Err(AudioError::SeekUnsupported(_))
    ));
}

#[test]
fn seeks_forward_backward_and_absolutely_across_flac_configurations() {
    let fixtures = [
        ("sine_16bit_44100_stereo.flac", 44_100_u32, 2_u16),
        ("sine_24bit_48000_stereo.flac", 48_000, 2),
        ("sine_24bit_96000_mono.flac", 96_000, 1),
        ("sine_24bit_192000_stereo.flac", 192_000, 2),
    ];

    for (name, sample_rate, channels) in fixtures {
        let mut decoder = FlacDecoder::open(fixture_path(name)).expect("open FLAC fixture");
        assert!(
            decoder.is_seekable(),
            "{name} local file should be seekable"
        );
        let duration = decoder
            .stream_info()
            .duration
            .expect("fixture has known duration");
        assert!(duration >= std::time::Duration::from_millis(50));

        // 1. Absolute seek to 50ms midpoint
        let landed_mid = decoder
            .seek(std::time::Duration::from_millis(50))
            .unwrap_or_else(|err| panic!("absolute seek failed for {name}: {err}"));
        assert!(
            landed_mid >= std::time::Duration::from_millis(45)
                && landed_mid <= std::time::Duration::from_millis(55),
            "unexpected midpoint seek landing for {name}: {landed_mid:?}"
        );

        let (_, samples_after_mid, _) = decode_all(&mut decoder)
            .unwrap_or_else(|err| panic!("post-seek decode failed for {name}: {err}"));
        let remaining_frames = samples_after_mid / usize::from(channels);
        let expected_half_frames = usize::try_from(sample_rate / 20).unwrap();
        // Expect roughly the remaining 50ms (+/- small boundary rounding)
        assert!(
            remaining_frames > 0 && remaining_frames <= expected_half_frames + 64,
            "unexpected remaining frame count for {name}: {remaining_frames} (expected ~{expected_half_frames})"
        );

        // 2. Seek backward 25ms from current end back into the stream and decode cleanly
        let landed_back = decoder
            .seek_backward(std::time::Duration::from_millis(25))
            .unwrap_or_else(|err| panic!("backward seek failed for {name}: {err}"));
        assert!(landed_back < landed_mid.saturating_add(std::time::Duration::from_millis(35)));
        let (_, rewound_samples, _) = decode_all(&mut decoder)
            .unwrap_or_else(|err| panic!("post-rewind decode failed for {name}: {err}"));
        assert!(rewound_samples > 0);

        // 3. Seek backward past zero clamps cleanly to Duration::ZERO
        let at_zero = decoder
            .seek_backward(std::time::Duration::from_secs(10))
            .expect("clamped backward seek should succeed");
        assert_eq!(at_zero, std::time::Duration::ZERO);
        let (_, full_samples, _) = decode_all(&mut decoder)
            .unwrap_or_else(|err| panic!("full decode after zero seek failed for {name}: {err}"));
        let full_frames = full_samples / usize::from(channels);
        assert_eq!(
            full_frames as u64,
            decoder.stream_info().total_frames.unwrap(),
            "seek to 0 should replay all frames cleanly for {name}"
        );

        // 4. Seek forward clamped at stream end finishes without error
        decoder
            .seek(std::time::Duration::ZERO)
            .expect("reset to zero");
        let at_end = decoder
            .seek_forward(std::time::Duration::from_secs(10))
            .expect("clamped forward seek should succeed");
        assert!(at_end <= duration);
        let (_, tail_samples, _) = decode_all(&mut decoder).unwrap_or_else(|err| {
            panic!("tail decode after forward clamp failed for {name}: {err}")
        });
        assert!(tail_samples <= usize::from(channels) * 2);
    }
}

#[test]
fn decodes_from_audio_source_abstraction_with_memory_and_local_file() {
    let bytes = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture bytes");
    let mem_source = MemoryAudioSource::new("mem_sine", bytes);
    let mut mem_decoder = FlacDecoder::from_audio_source(Box::new(mem_source))
        .expect("decode from MemoryAudioSource");
    assert!(mem_decoder.is_seekable());
    let (packets, total_samples, _) = decode_all(&mut mem_decoder).expect("decode memory stream");
    assert!(packets >= 1);
    assert_eq!(total_samples, 4_410 * 2);

    let local_source = LocalFileSource::open(fixture_path("sine_24bit_48000_stereo.flac"))
        .expect("open LocalFileSource");
    let local_decoder = FlacDecoder::from_audio_source(Box::new(local_source))
        .expect("decode from LocalFileSource");
    assert!(local_decoder.is_seekable());
    assert_eq!(local_decoder.stream_info().sample_rate, 48_000);
}

#[test]
fn audio_source_non_seekable_wrapper_rejects_decoder_seeking() {
    let bytes = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture bytes");
    let non_seekable = EngineNonSeekableSource::new("stream_sine", Cursor::new(bytes));
    let mut decoder = FlacDecoder::from_audio_source(Box::new(non_seekable))
        .expect("open from non-seekable AudioSource");
    assert!(!decoder.is_seekable());
    assert!(!decoder.seek_capabilities().is_seekable);
    assert!(matches!(
        decoder.seek(std::time::Duration::from_millis(15)),
        Err(AudioError::SeekUnsupported(_))
    ));
}

#[test]
fn decodes_flac_through_bounded_streaming_buffer_with_partial_reads() {
    struct SmallChunkReader {
        inner: Cursor<Vec<u8>>,
    }

    impl std::io::Read for SmallChunkReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let cap = buf.len().min(333);
            self.inner.read(&mut buf[..cap])
        }
    }

    let bytes =
        fs::read(fixture_path("sine_24bit_192000_stereo.flac")).expect("read fixture bytes");
    let config = StreamBufferConfig {
        capacity_bytes: MIN_STREAM_BUFFER_BYTES,
        prebuffer_bytes: 4096,
        read_chunk_size: 1024,
        underrun_timeout_ms: 2_000,
    };

    let (source, producer_handle) = BufferedStreamSource::from_reader(
        "http://example.test/192k.flac",
        SourceKind::HttpStream,
        SmallChunkReader {
            inner: Cursor::new(bytes),
        },
        SourceCapabilities::streaming(),
        config,
    )
    .expect("create buffered stream source");

    let mut decoder = FlacDecoder::from_audio_source(Box::new(source))
        .expect("decode buffered 192kHz FLAC stream");
    assert!(!decoder.is_seekable());
    assert_eq!(decoder.stream_info().sample_rate, 192_000);
    assert_eq!(decoder.stream_info().bits_per_sample, Some(24));

    let (packets, total_samples, peak) = decode_all(&mut decoder).expect("decode full stream");
    assert!(packets >= 2);
    assert_eq!(total_samples, 19_200 * 2);
    assert!(peak > 0.05);

    producer_handle.join().expect("producer thread finishes");
}

fn crc8_flac(data: &[u8]) -> u8 {
    let mut crc = 0_u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16_flac(data: &[u8]) -> u16 {
    let mut crc = 0_u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn encode_utf8_frame_number(mut n: u32, out: &mut Vec<u8>) {
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x800 {
        out.push((0xC0 | (n >> 6)) as u8);
        out.push((0x80 | (n & 0x3F)) as u8);
    } else {
        let mut buf = [0_u8; 4];
        buf[3] = (0x80 | (n & 0x3F)) as u8;
        n >>= 6;
        buf[2] = (0x80 | (n & 0x3F)) as u8;
        n >>= 6;
        buf[1] = (0x80 | (n & 0x3F)) as u8;
        n >>= 6;
        buf[0] = (0xE0 | (n & 0x0F)) as u8;
        out.extend_from_slice(&buf);
    }
}

/// Builds a valid multi-megabyte 16-bit/44.1kHz stereo FLAC stream using VERBATIM frames.
fn build_large_verbatim_flac(frame_count: u32) -> Vec<u8> {
    const BLOCK_SIZE: u16 = 4096;
    let total_samples = u64::from(frame_count) * u64::from(BLOCK_SIZE);
    let mut out = Vec::with_capacity((total_samples as usize) * 4 + 128);

    // fLaC marker + last metadata block (STREAMINFO, type 0, length 34)
    out.extend_from_slice(b"fLaC");
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);

    let mut streaminfo = [0_u8; 34];
    streaminfo[0..2].copy_from_slice(&BLOCK_SIZE.to_be_bytes()); // min block size
    streaminfo[2..4].copy_from_slice(&BLOCK_SIZE.to_be_bytes()); // max block size
    // min/max frame size = 0 (unknown)
    // sample rate = 44100 (20 bits), channels - 1 = 1 (3 bits), bps - 1 = 15 (5 bits), total_samples (36 bits)
    let packed: u64 =
        (44_100_u64 << 44) | (1_u64 << 41) | (15_u64 << 36) | (total_samples & 0xF_FFFF_FFFF);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&streaminfo);

    for frame_idx in 0..frame_count {
        let frame_start = out.len();
        // Fixed block size (0xFFF8), block size 4096 (code 0xC), sample rate 44.1kHz (code 0x9)
        // Stereo (0x1 << 4), 16-bit (0x4 << 1), reserved 0 => 0x18
        out.push(0xFF);
        out.push(0xF8);
        out.push(0xC9);
        out.push(0x18);
        encode_utf8_frame_number(frame_idx, &mut out);
        let crc8 = crc8_flac(&out[frame_start..]);
        out.push(crc8);

        // Two VERBATIM subframes (subframe header 0x02: type=verbatim(1), wasted=0)
        for ch in 0..2_i16 {
            out.push(0x02);
            for s in 0..BLOCK_SIZE {
                let sample = (((frame_idx as i32 + i32::from(s) + i32::from(ch) * 50) % 2000)
                    - 1000) as i16
                    * 8;
                out.extend_from_slice(&sample.to_be_bytes());
            }
        }

        let crc16 = crc16_flac(&out[frame_start..]);
        out.extend_from_slice(&crc16.to_be_bytes());
    }

    out
}

#[test]
fn decodes_remote_flac_progressively_before_complete_download() {
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    // 70 frames (~1.15 MiB) — send initial 128 KiB and hold back the remaining ~1 MiB.
    let flac_bytes = build_large_verbatim_flac(70);
    let total_len = flac_bytes.len();
    let split_at = 128 * 1024;
    assert!(total_len > split_at * 4);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock HTTP port");
    let addr = listener.local_addr().unwrap();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0_u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut req_buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nContent-Type: audio/flac\r\nicy-name: Progressive Radio\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            // Send only the header + initial frames, then wait before sending the rest.
            let _ = stream.write_all(&flac_bytes[..split_at]);
            let _ = stream.flush();

            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            for chunk in flac_bytes[split_at..].chunks(4096) {
                let _ = stream.write_all(chunk);
                let _ = stream.flush();
            }
        }
    });

    let cfg = HttpClientConfig::default().with_buffer_config(StreamBufferConfig {
        capacity_bytes: MIN_STREAM_BUFFER_BYTES * 4,
        prebuffer_bytes: 8 * 1024,
        read_chunk_size: 4096,
        underrun_timeout_ms: 5_000,
    });

    let url = format!("http://{addr}/progressive.flac");
    let source = HttpStreamSource::open_with_config(&url, cfg).expect("open progressive stream");
    let (mut decoder, metadata, desc) = source
        .into_decoder_and_metadata()
        .expect("probe FLAC header before full download completes");

    assert_eq!(desc.kind, SourceKind::HttpStream);
    assert_eq!(metadata.title.as_deref(), Some("Progressive Radio"));
    let availability = decoder.metadata_availability();
    assert!(availability.has_stream_properties);
    assert!(availability.has_duration);

    // Decode first audio packet while the server is still holding back ~1 MiB of the file.
    let first_packet = decoder
        .decode_next()
        .expect("decode first packet")
        .expect("first packet present");
    assert!(!first_packet.is_empty());
    let mut total_samples = first_packet.len();

    // Now release the remainder of the remote file and finish decoding.
    release_tx.send(()).expect("release remaining bytes");
    while let Some(samples) = decoder.decode_next().expect("decode remaining packets") {
        total_samples += samples.len();
    }
    assert_eq!(total_samples, 70 * 4096 * 2);

    server.join().unwrap();
}

#[test]
fn decodes_large_remote_flac_stream_with_bounded_buffer() {
    use std::io::Write as _;
    use std::net::TcpListener;

    // 70 frames * 4096 stereo 16-bit samples => ~1.15 MiB valid FLAC stream.
    let large_flac = build_large_verbatim_flac(70);
    assert!(large_flac.len() > 1_000_000);
    let total_len = large_flac.len();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock HTTP port");
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0_u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut req_buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            for chunk in large_flac.chunks(4096) {
                let _ = stream.write_all(chunk);
            }
            let _ = stream.flush();
        }
    });

    // Bounded 32 KiB buffer — much smaller than the >1 MiB FLAC stream.
    let cfg = HttpClientConfig::default().with_buffer_config(StreamBufferConfig {
        capacity_bytes: 32 * 1024,
        prebuffer_bytes: 8 * 1024,
        read_chunk_size: 4096,
        underrun_timeout_ms: 5_000,
    });

    let url = format!("http://{addr}/large.flac");
    let source = HttpStreamSource::open_with_config(&url, cfg).expect("open large HTTP FLAC");
    let (mut decoder, _, _) = source
        .into_decoder_and_metadata()
        .expect("initialize decoder on large HTTP stream");

    let (packets, total_samples, peak) =
        decode_all(&mut decoder).expect("decode large FLAC stream");
    assert_eq!(packets, 70);
    assert_eq!(total_samples, 70 * 4096 * 2);
    assert!(peak > 0.05);

    server.join().unwrap();
}
