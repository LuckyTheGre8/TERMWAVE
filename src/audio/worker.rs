//! Background FLAC decoder worker thread and chunk channel coordination.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::playback::{PlaybackController, PlaybackShared};
use super::seek::{PlaybackSpan, ReadySeek, SeekCoordinator};
use super::{AudioError, FlacDecoder};

/// Maximum number of decoded PCM packet buffers kept in flight.
pub(crate) const PACKET_CHANNEL_CAPACITY: usize = 16;

/// Polling interval while waiting for playback completion or shutdown.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(25);

enum ChunkSendOutcome {
    Sent,
    SeekRequested,
    Stopped,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_decoder_worker_with_span(
    mut decoder: FlacDecoder,
    tx: SyncSender<Vec<f32>>,
    recycle_tx: SyncSender<Vec<f32>>,
    recycle_rx: Receiver<Vec<f32>>,
    stop_decoder: Arc<AtomicBool>,
    mut decoder_done: Arc<AtomicBool>,
    shared_error: Arc<Mutex<Option<AudioError>>>,
    seek_coordinator: Arc<SeekCoordinator>,
    playback_shared: Arc<PlaybackShared>,
    span: PlaybackSpan,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut active_tx = Some(tx);
        let mut active_generation: u64 = 0;

        let stream_info = decoder.stream_info();
        let channels = (stream_info.channels as usize).max(1);
        let sample_rate = stream_info.sample_rate as u128;
        let duration_to_frames =
            |d: Duration| -> u64 { ((d.as_nanos() * sample_rate) / 1_000_000_000) as u64 };
        let end_frame_limit = span.end_offset.map(duration_to_frames);
        let mut current_frame: u64 = 0;

        if !span.start_offset.is_zero() {
            match decoder.seek(span.start_offset) {
                Ok(landed) => {
                    current_frame = duration_to_frames(landed);
                }
                Err(err) => {
                    tracing::error!(
                        error = %crate::logging::redact_sensitive_text(&err.to_string()),
                        "decoder worker failed seeking to span start offset"
                    );
                    if let Ok(mut slot) = shared_error.lock() {
                        *slot = Some(err);
                    }
                    active_tx.take();
                    playback_shared.state_changed.notify_all();
                    return;
                }
            }
        }

        while !stop_decoder.load(Ordering::Acquire) {
            if let Some((generation, target)) = seek_coordinator.take_pending_seek() {
                active_tx.take();
                active_generation = generation;
                match decoder.seek(target) {
                    Ok(landed_position) => {
                        current_frame = duration_to_frames(landed_position);
                        let (new_tx, new_rx) =
                            mpsc::sync_channel::<Vec<f32>>(PACKET_CHANNEL_CAPACITY);
                        let new_done = Arc::new(AtomicBool::new(false));
                        decoder_done = Arc::clone(&new_done);
                        active_tx = Some(new_tx);
                        seek_coordinator.publish_ready_seek(ReadySeek {
                            generation,
                            landed_position,
                            rx: new_rx,
                            decoder_done: new_done,
                            recycle_tx: Some(recycle_tx.clone()),
                        });
                        playback_shared.state_changed.notify_all();
                    }
                    Err(err) => {
                        tracing::error!(
                            error = %crate::logging::redact_sensitive_text(&err.to_string()),
                            "decoder worker failed while seeking"
                        );
                        if let Ok(mut slot) = shared_error.lock() {
                            *slot = Some(err);
                        }
                        playback_shared.state_changed.notify_all();
                        break;
                    }
                }
            }

            if let Some(sender) = active_tx.as_ref() {
                if let Some(limit) = end_frame_limit
                    && current_frame >= limit
                {
                    decoder_done.store(true, Ordering::Release);
                    active_tx.take();
                    playback_shared.state_changed.notify_all();
                    continue;
                }

                match decoder.decode_next() {
                    Ok(Some(samples)) => {
                        let frames_in_packet = (samples.len() / channels) as u64;
                        let (slice, reached_span_end) = match end_frame_limit {
                            Some(limit)
                                if current_frame.saturating_add(frames_in_packet) >= limit =>
                            {
                                let remaining_frames = limit.saturating_sub(current_frame) as usize;
                                let sample_limit =
                                    remaining_frames.saturating_mul(channels).min(samples.len());
                                (&samples[..sample_limit], true)
                            }
                            _ => (samples, false),
                        };
                        current_frame =
                            current_frame.saturating_add((slice.len() / channels) as u64);

                        if !slice.is_empty() {
                            // Reuse returned chunk capacities so steady-state decoding
                            // performs zero heap allocations per FLAC packet.
                            let mut chunk = match recycle_rx.try_recv() {
                                Ok(mut reused) => {
                                    reused.clear();
                                    reused
                                }
                                Err(_) => Vec::with_capacity(slice.len()),
                            };
                            chunk.extend_from_slice(slice);
                            match send_chunk_or_interrupt(
                                sender,
                                chunk,
                                &stop_decoder,
                                &seek_coordinator,
                                active_generation,
                            ) {
                                ChunkSendOutcome::Sent => {}
                                ChunkSendOutcome::SeekRequested => continue,
                                ChunkSendOutcome::Stopped => break,
                            }
                        }

                        if reached_span_end {
                            decoder_done.store(true, Ordering::Release);
                            active_tx.take();
                            playback_shared.state_changed.notify_all();
                        }
                    }
                    Ok(None) => {
                        decoder_done.store(true, Ordering::Release);
                        active_tx.take();
                        playback_shared.state_changed.notify_all();
                    }
                    Err(err) => {
                        tracing::error!(
                            error = %crate::logging::redact_sensitive_text(&err.to_string()),
                            "decoder worker encountered decoding failure"
                        );
                        if let Ok(mut slot) = shared_error.lock() {
                            *slot = Some(err);
                        }
                        active_tx.take();
                        playback_shared.state_changed.notify_all();
                        break;
                    }
                }
            } else {
                seek_coordinator.wait_while_idle(&stop_decoder, POLL_INTERVAL);
            }
        }
        decoder_done.store(true, Ordering::Release);
    })
}

fn send_chunk_or_interrupt(
    tx: &SyncSender<Vec<f32>>,
    mut chunk: Vec<f32>,
    stop_decoder: &AtomicBool,
    seek_coordinator: &SeekCoordinator,
    generation: u64,
) -> ChunkSendOutcome {
    loop {
        if stop_decoder.load(Ordering::Acquire) {
            return ChunkSendOutcome::Stopped;
        }
        if seek_coordinator.is_superseded(generation) {
            return ChunkSendOutcome::SeekRequested;
        }
        match tx.try_send(chunk) {
            Ok(()) => return ChunkSendOutcome::Sent,
            Err(TrySendError::Full(returned)) => {
                chunk = returned;
                thread::sleep(Duration::from_millis(5));
            }
            Err(TrySendError::Disconnected(_)) => {
                return if seek_coordinator.is_superseded(generation) {
                    ChunkSendOutcome::SeekRequested
                } else {
                    ChunkSendOutcome::Stopped
                };
            }
        }
    }
}

pub(crate) fn wait_for_initial_chunk(
    rx: &Receiver<Vec<f32>>,
    controller: &PlaybackController,
    shutdown: &AtomicBool,
    stop_decoder: &AtomicBool,
    decoder_done: &AtomicBool,
    shared_error: &Mutex<Option<AudioError>>,
) -> Result<Option<Vec<f32>>, AudioError> {
    loop {
        if controller.is_switch_or_stop_requested(shutdown) {
            stop_decoder.store(true, Ordering::Release);
            return Ok(None);
        }
        match rx.try_recv() {
            Ok(chunk) => return Ok(Some(chunk)),
            Err(TryRecvError::Disconnected) => {
                if let Some(err) = take_shared_error(shared_error) {
                    return Err(err);
                }
                return Err(AudioError::DecodeError(
                    "FLAC stream produced no audio samples".to_string(),
                ));
            }
            Err(TryRecvError::Empty) => {
                if let Some(err) = take_shared_error(shared_error) {
                    return Err(err);
                }
                if decoder_done.load(Ordering::Acquire) {
                    return Err(AudioError::DecodeError(
                        "FLAC stream produced no audio samples".to_string(),
                    ));
                }
                controller.wait_poll_or_event(Duration::from_millis(5));
            }
        }
    }
}

pub(crate) fn take_shared_error(shared_error: &Mutex<Option<AudioError>>) -> Option<AudioError> {
    shared_error.lock().ok().and_then(|mut guard| guard.take())
}

pub(crate) fn join_decoder_worker(
    handle: JoinHandle<()>,
    stop_decoder: &AtomicBool,
    seek_coordinator: Option<&SeekCoordinator>,
) {
    stop_decoder.store(true, Ordering::Release);
    if let Some(coord) = seek_coordinator {
        coord.clear_requests();
    }
    let _ = handle.join();
}
