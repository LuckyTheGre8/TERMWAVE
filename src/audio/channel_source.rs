//! Non-blocking real-time `rodio::Source` and lock-free shared equalizer state.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rodio::{ChannelCount, SampleRate, Source};

use super::{AudioSampleTap, EqualizerConfig, EqualizerProcessor, prevent_clipping};

#[derive(Debug, Default)]
pub(crate) struct SharedEqualizerState {
    revision: AtomicU64,
    config: Mutex<EqualizerConfig>,
}

impl SharedEqualizerState {
    pub(crate) fn update(&self, config: EqualizerConfig) {
        let mut guard = self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = config;
        self.revision.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn snapshot(&self) -> (u64, EqualizerConfig) {
        let rev = self.revision.load(Ordering::Acquire);
        let cfg = *self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (rev, cfg)
    }
}

/// Non-blocking `rodio::Source` fed by pre-decoded PCM buffers over a bounded channel.
pub(crate) struct ChannelAudioSource {
    current_chunk: Vec<f32>,
    offset: usize,
    channel_cursor: usize,
    underrun_silence_remaining: usize,
    rx: Receiver<Vec<f32>>,
    recycle_tx: Option<SyncSender<Vec<f32>>>,
    channels: ChannelCount,
    sample_rate: SampleRate,
    total_duration: Option<Duration>,
    decoder_done: Arc<AtomicBool>,
    replay_gain_bits: Arc<AtomicU32>,
    shared_eq: Arc<SharedEqualizerState>,
    eq_revision: u64,
    equalizer: EqualizerProcessor,
    sample_tap: Arc<AudioSampleTap>,
    source_finished: Arc<AtomicBool>,
}

impl ChannelAudioSource {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        initial_chunk: Vec<f32>,
        rx: Receiver<Vec<f32>>,
        channels: ChannelCount,
        sample_rate: SampleRate,
        total_duration: Option<Duration>,
        decoder_done: Arc<AtomicBool>,
        replay_gain_bits: Arc<AtomicU32>,
        shared_eq: Arc<SharedEqualizerState>,
        sample_tap: Arc<AudioSampleTap>,
    ) -> Self {
        let (eq_revision, eq_config) = shared_eq.snapshot();
        let equalizer =
            EqualizerProcessor::new(sample_rate.get(), usize::from(channels.get()), eq_config);
        sample_tap.set_sample_rate(sample_rate.get());
        Self {
            current_chunk: initial_chunk,
            offset: 0,
            channel_cursor: 0,
            underrun_silence_remaining: 0,
            rx,
            recycle_tx: None,
            channels,
            sample_rate,
            total_duration,
            decoder_done,
            replay_gain_bits,
            shared_eq,
            eq_revision,
            equalizer,
            sample_tap,
            source_finished: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn with_finished_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.source_finished = flag;
        self
    }

    pub(crate) fn with_chunk_recycler(mut self, recycle_tx: SyncSender<Vec<f32>>) -> Self {
        self.recycle_tx = Some(recycle_tx);
        self
    }
}

impl Iterator for ChannelAudioSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        let ch_count = usize::from(self.channels.get());
        if self.underrun_silence_remaining > 0 {
            self.underrun_silence_remaining -= 1;
            self.channel_cursor = (self.channel_cursor + 1) % ch_count;
            return Some(0.0);
        }

        loop {
            if self.offset < self.current_chunk.len() {
                let latest_eq_rev = self.shared_eq.revision.load(Ordering::Acquire);
                if latest_eq_rev != self.eq_revision
                    && let Ok(cfg) = self.shared_eq.config.try_lock()
                {
                    self.equalizer.update_config(*cfg);
                    self.eq_revision = latest_eq_rev;
                }

                let raw = self.current_chunk[self.offset];
                let rg = f32::from_bits(self.replay_gain_bits.load(Ordering::Relaxed));
                let rg_scaled = if rg.is_finite() && (rg - 1.0).abs() > f32::EPSILON {
                    raw * rg
                } else {
                    raw
                };
                let eq_out = self
                    .equalizer
                    .process_sample(self.channel_cursor, rg_scaled);
                let sample = prevent_clipping(eq_out);
                if self.channel_cursor == 0 {
                    self.sample_tap.push_sample(sample);
                }
                self.offset += 1;
                self.channel_cursor = (self.channel_cursor + 1) % ch_count;
                return Some(sample);
            }

            match self.rx.try_recv() {
                Ok(chunk) => {
                    let mut previous = std::mem::replace(&mut self.current_chunk, chunk);
                    self.offset = 0;
                    if previous.capacity() > 0
                        && let Some(recycle_tx) = &self.recycle_tx
                    {
                        previous.clear();
                        let _ = recycle_tx.try_send(previous);
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.source_finished.store(true, Ordering::Release);
                    return None;
                }
                Err(TryRecvError::Empty) => {
                    if self.decoder_done.load(Ordering::Acquire) {
                        self.source_finished.store(true, Ordering::Release);
                        return None;
                    }
                    // Emit a full silent frame to preserve channel alignment.
                    self.underrun_silence_remaining = ch_count - 1;
                    self.channel_cursor = (self.channel_cursor + 1) % ch_count;
                    return Some(0.0);
                }
            }
        }
    }
}

impl Source for ChannelAudioSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU16, NonZeroU32};
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn channel_audio_source_recycles_chunk_capacities_for_zero_steady_state_allocations() {
        let (tx, rx) = mpsc::sync_channel(4);
        let (recycle_tx, recycle_rx) = mpsc::sync_channel(4);
        let done = Arc::new(AtomicBool::new(false));
        let channels = NonZeroU16::new(2).unwrap();
        let rate = NonZeroU32::new(48_000).unwrap();

        let mut initial = Vec::with_capacity(64);
        initial.extend_from_slice(&[0.1, 0.2]);
        let initial_ptr = initial.as_ptr();

        let mut second = Vec::with_capacity(64);
        second.extend_from_slice(&[0.3, 0.4]);
        let second_ptr = second.as_ptr();

        tx.send(second).unwrap();
        tx.send(vec![0.5, 0.6]).unwrap();
        drop(tx);
        done.store(true, Ordering::Release);

        let src = ChannelAudioSource::new(
            initial,
            rx,
            channels,
            rate,
            None,
            done,
            Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            Arc::new(SharedEqualizerState::default()),
            Arc::new(AudioSampleTap::new(false)),
        )
        .with_chunk_recycler(recycle_tx);

        let collected: Vec<f32> = src.collect();
        assert_eq!(collected, vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);

        let reused_1 = recycle_rx.try_recv().expect("first chunk recycled");
        let reused_2 = recycle_rx.try_recv().expect("second chunk recycled");
        assert!(reused_1.is_empty());
        assert!(reused_2.is_empty());
        assert_eq!(reused_1.as_ptr(), initial_ptr);
        assert_eq!(reused_2.as_ptr(), second_ptr);
        assert_eq!(reused_1.capacity(), 64);
        assert_eq!(reused_2.capacity(), 64);
    }
}
