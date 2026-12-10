//! The realtime software mixer.
//!
//! The audio callback owns this mixer and does exactly two things that touch the outside world:
//! it drains a lock-free command queue and it advances the atomic [`AudioClock`]. Everything
//! else happens against inline, preallocated storage: segments live in a fixed array, envelopes
//! in fixed-size arrays and decoded PCM in a fixed number of slots. There is no heap access, no
//! lock and no listener callback on this path.
//!
//! Decoded buffers arrive through the command queue and are *never dropped* on the audio thread.
//! When a slot is replaced the old buffer is pushed back through a retirement queue that the
//! control thread drains, so the allocator only ever runs off the realtime thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::AudioBuffer;
use crate::clock::AudioClock;
use crate::plan::GainPoint;
use crate::plan::schedule::PlannedAudioClip;
use ezdit_core::ClipId;

/// Maximum number of simultaneous mixer segments.
///
/// Sized for two decode chunks being alive at once (the chunk under the playhead plus the
/// preloaded next chunk) of a click/typing-heavy project; see `playback`.
pub const MAX_SEGMENTS: usize = 128;
/// Maximum envelope points carried per segment.
pub const MAX_ENVELOPE_POINTS: usize = 64;
/// Number of decoded PCM slots the mixer can hold.
///
/// Sized for the distinct buffers of two overlapping chunks (long clips split per chunk plus
/// the shared click and the distinct typing-bed windows), so allocating the preloaded chunk
/// never has to evict a buffer the current chunk is still playing.
pub const MAX_BUFFER_SLOTS: usize = 32;
/// Upper bound on commands drained per callback to keep the block deadline predictable.
pub const MAX_COMMANDS_PER_BLOCK: usize = 64;

/// One point on a segment's gain curve, relative to the segment start.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MixerGainPoint {
    pub time: f64,
    pub gain: f64,
}

/// One planned clip as the realtime mixer sees it.
///
/// The struct is [`Copy`] and has a fixed-size envelope so replacing a segment cannot allocate
/// (or deallocate) on the audio thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixerSegment {
    /// Stable id derived from the clip id; an update replaces the segment with the same id.
    pub id: u64,
    /// Timeline second where audible output starts.
    pub start: f64,
    /// Timeline second where audible output stops.
    pub end: f64,
    /// Source-media second that maps to `start`.
    pub source_in: f64,
    /// Decoded-buffer slot, or [`u16::MAX`] when the buffer is still decoding.
    pub buffer: u16,
    /// Number of valid points in `envelope`.
    pub envelope_len: u16,
    /// Piecewise-linear gain, times relative to `start`.
    pub envelope: [MixerGainPoint; MAX_ENVELOPE_POINTS],
}

impl Default for MixerSegment {
    fn default() -> Self {
        Self {
            id: 0,
            start: 0.0,
            end: 0.0,
            source_in: 0.0,
            buffer: u16::MAX,
            envelope_len: 0,
            envelope: [MixerGainPoint::default(); MAX_ENVELOPE_POINTS],
        }
    }
}

impl MixerSegment {
    /// Builds a mixer segment from a planned clip that is backed by `slot`.
    ///
    /// The id is derived from the clip id, so a later plan for the same clip replaces this
    /// segment in place (used for live gain and fade edits).
    #[must_use]
    pub fn from_planned(planned: &PlannedAudioClip, slot: u16) -> Self {
        Self::from_planned_with_id(planned, slot, segment_id(&planned.clip_id))
    }

    /// Builds a mixer segment with an explicit id.
    ///
    /// Decode-ahead splits one long clip into consecutive chunks; each chunk needs its own id so
    /// adding the next chunk does not replace the one still playing.
    #[must_use]
    pub fn from_planned_with_id(planned: &PlannedAudioClip, slot: u16, id: u64) -> Self {
        let mut segment = Self {
            id,
            start: planned.start,
            end: planned.end,
            source_in: planned.source_start,
            buffer: slot,
            ..Self::default()
        };
        segment.set_envelope(&planned.envelope);
        segment
    }

    /// Copies (and, when needed, decimates) a gain envelope into the fixed-size array.
    pub fn set_envelope(&mut self, points: &[GainPoint]) {
        let count = points.len().min(MAX_ENVELOPE_POINTS);
        if count == 0 {
            self.envelope_len = 0;
            return;
        }
        if points.len() <= MAX_ENVELOPE_POINTS {
            for (slot, point) in self.envelope[..count].iter_mut().zip(points) {
                *slot = MixerGainPoint {
                    time: point.time,
                    gain: point.gain,
                };
            }
        } else {
            // Decimate evenly, always keeping the final point so the curve ends correctly.
            for (index, slot) in self.envelope.iter_mut().enumerate().take(count) {
                let source = index * (points.len() - 1) / (MAX_ENVELOPE_POINTS - 1);
                let point = points[source];
                *slot = MixerGainPoint {
                    time: point.time,
                    gain: point.gain,
                };
            }
        }
        self.envelope_len = count as u16;
    }

    /// Returns `true` when this segment overlaps `[from, to)`.
    #[must_use]
    pub fn overlaps(&self, from: f64, to: f64) -> bool {
        self.end > from && self.start < to
    }
}

/// Derives the stable segment id for a clip id.
#[must_use]
pub fn segment_id(clip_id: &ClipId) -> u64 {
    // FNV-1a: deterministic across runs and cheap to compute off the audio thread.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in clip_id.as_str().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A decoded PCM buffer together with the source second of its first frame.
#[allow(missing_docs)]
#[derive(Debug)]
pub struct LoadedBuffer {
    pub slot: u16,
    pub start: f64,
    pub buffer: AudioBuffer,
}

/// Commands the control thread sends to the mixer.
///
/// Segments are large by design (their envelope is inline so the audio thread never allocates),
/// so the enum is boxed-free but wide; commands are pushed at most once per chunk.
#[allow(missing_docs)]
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum MixerCommand {
    /// Clears every segment, keeping decoded buffers for reuse.
    Reset,
    /// Adds a segment, replacing any segment with the same id.
    AddSegment(MixerSegment),
    /// Drops one segment by id.
    RemoveSegment { id: u64 },
    /// Loads decoded PCM into a slot, replacing and retiring the previous buffer.
    LoadBuffer(LoadedBuffer),
    /// Drops every segment that ends at or before this timeline second and retires buffers that
    /// are no longer referenced.
    RetireBefore(f64),
}

/// The master gain, shared without locks so level changes are audible on the next block.
#[derive(Clone, Debug)]
pub struct MasterGain(Arc<AtomicU64>);

impl Default for MasterGain {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl MasterGain {
    /// Creates a gain handle clamped to `0..=4`.
    #[must_use]
    pub fn new(gain: f64) -> Self {
        let value = clamp_gain(gain);
        Self(Arc::new(AtomicU64::new(value.to_bits())))
    }

    /// Sets the gain, clamped to `0..=4`. Safe to call from any thread.
    pub fn set(&self, gain: f64) {
        self.0.store(clamp_gain(gain).to_bits(), Ordering::Relaxed);
    }

    /// Returns the current gain.
    #[must_use]
    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
}

fn clamp_gain(gain: f64) -> f64 {
    if gain.is_finite() {
        gain.clamp(0.0, 4.0)
    } else {
        1.0
    }
}

struct BufferSlot {
    start: f64,
    buffer: AudioBuffer,
}

/// The realtime mixer. Create it on the control thread and move it into the stream callback.
pub struct Mixer {
    commands: rtrb::Consumer<MixerCommand>,
    retired: rtrb::Producer<AudioBuffer>,
    clock: AudioClock,
    master: MasterGain,
    sample_rate: u32,
    channels: u16,
    segments: [MixerSegment; MAX_SEGMENTS],
    segment_count: usize,
    buffers: [Option<BufferSlot>; MAX_BUFFER_SLOTS],
    retired_overflows: u64,
}

impl Mixer {
    /// Wires a mixer to its command and retirement queues.
    ///
    /// `commands` is drained by the callback; `retired` receives buffers the callback no longer
    /// needs so that the control thread can drop them.
    #[must_use]
    pub fn new(
        commands: rtrb::Consumer<MixerCommand>,
        retired: rtrb::Producer<AudioBuffer>,
        clock: AudioClock,
        master: MasterGain,
        sample_rate: u32,
        channels: u16,
    ) -> Self {
        Self {
            commands,
            retired,
            clock,
            master,
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
            segments: [MixerSegment::default(); MAX_SEGMENTS],
            segment_count: 0,
            buffers: std::array::from_fn(|_| None),
            retired_overflows: 0,
        }
    }

    /// Returns `(sample_rate, channels)` this mixer renders to.
    #[must_use]
    pub fn format(&self) -> (u32, u16) {
        (self.sample_rate, self.channels)
    }

    /// Number of decoded buffers that could not be handed back and were dropped on the audio
    /// thread. Should stay at zero; exported for the control thread's diagnostics.
    #[must_use]
    pub fn retired_overflows(&self) -> u64 {
        self.retired_overflows
    }

    /// Returns the number of live segments.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.segment_count
    }

    /// Renders one interleaved block. Real-time safe: no allocation, no locks, no callbacks.
    pub fn process(&mut self, output: &mut [f32]) {
        let channels = self.channels as usize;
        if channels == 0 || output.is_empty() {
            return;
        }
        let frames = output.len() / channels;
        if frames == 0 {
            output.fill(0.0);
            return;
        }

        self.drain_commands();
        if !self.clock.is_running() {
            output.fill(0.0);
            return;
        }

        let base = self.clock.time();
        let rate = f64::from(self.sample_rate);
        let master = self.master.get();

        output.fill(0.0);
        if master > 0.0 && self.segment_count > 0 {
            let block_start = base;
            let block_end = base + frames as f64 / rate;
            for index in 0..self.segment_count {
                let segment = self.segments[index];
                if !segment.overlaps(block_start, block_end) {
                    continue;
                }
                self.mix_segment(&segment, output, frames, base, rate, master);
            }
        }

        self.clock.advance(frames as u64);
    }

    fn mix_segment(
        &self,
        segment: &MixerSegment,
        output: &mut [f32],
        frames: usize,
        base: f64,
        rate: f64,
        master: f64,
    ) {
        if segment.buffer == u16::MAX {
            return;
        }
        let Some(slot) = self.buffers.get(usize::from(segment.buffer)) else {
            return;
        };
        let Some(slot) = slot.as_ref() else {
            return;
        };
        let buffer = &slot.buffer;
        let source_frames = buffer.samples.len() / usize::from(buffer.channels.max(1));
        if source_frames == 0 || buffer.sample_rate == 0 {
            return;
        }
        let source_rate = f64::from(buffer.sample_rate);
        let source_channels = usize::from(buffer.channels.max(1));
        let channels = self.channels as usize;

        for frame in 0..frames {
            let time = base + frame as f64 / rate;
            if time < segment.start || time >= segment.end {
                continue;
            }
            let local = time - segment.start;
            let gain = sample_envelope(
                &segment.envelope[..usize::from(segment.envelope_len)],
                local,
            ) * master;
            if gain <= 0.0 {
                continue;
            }
            let position = (segment.source_in + local - slot.start) * source_rate;
            if !position.is_finite() || position < 0.0 || position >= source_frames as f64 {
                continue;
            }
            let first = position.floor() as usize;
            let second = (first + 1).min(source_frames - 1);
            let fraction = position - first as f64;
            let offset = frame * channels;
            for channel in 0..channels {
                let source_channel = channel.min(source_channels - 1);
                // `AudioBuffer::samples` is interleaved: frame-major, then channel.
                let a = buffer
                    .samples
                    .get(first * source_channels + source_channel)
                    .copied()
                    .unwrap_or(0.0);
                let b = buffer
                    .samples
                    .get(second * source_channels + source_channel)
                    .copied()
                    .unwrap_or(a);
                let sample = a + (b - a) * fraction as f32;
                if let Some(destination) = output.get_mut(offset + channel) {
                    *destination += sample * gain as f32;
                }
            }
        }
    }

    fn drain_commands(&mut self) {
        for _ in 0..MAX_COMMANDS_PER_BLOCK {
            let Ok(command) = self.commands.pop() else {
                break;
            };
            match command {
                MixerCommand::Reset => {
                    self.segment_count = 0;
                }
                MixerCommand::AddSegment(segment) => self.add_segment(segment),
                MixerCommand::RemoveSegment { id } => self.remove_segment(id),
                MixerCommand::LoadBuffer(loaded) => self.load_buffer(loaded),
                MixerCommand::RetireBefore(time) => self.retire_before(time),
            }
        }
    }

    fn add_segment(&mut self, segment: MixerSegment) {
        if let Some(existing) = self.segments[..self.segment_count]
            .iter_mut()
            .find(|existing| existing.id == segment.id)
        {
            *existing = segment;
            return;
        }
        if segment.end <= segment.start {
            return;
        }
        if self.segment_count < MAX_SEGMENTS {
            self.segments[self.segment_count] = segment;
            self.segment_count += 1;
            return;
        }
        // Full: evict the earliest-finishing segment that ends before the newcomer starts,
        // but never one that is playing right now. The previous chunk's long mic segment ends
        // first at a chunk boundary, so the earliest-ending entry used to be exactly the
        // segment still audible; evicting it silenced the rest of the boundary. When every
        // candidate is playing, drop the newcomer instead: the worker retires finished
        // segments before the next chunk, which frees a slot without losing live audio.
        let now = self.clock.time();
        let mut victim: Option<usize> = None;
        for index in 0..self.segment_count {
            let candidate = &self.segments[index];
            let playing = candidate.start <= now && now < candidate.end;
            if playing || candidate.end > segment.start {
                continue;
            }
            let is_earlier =
                victim.is_none_or(|current| candidate.end < self.segments[current].end);
            if is_earlier {
                victim = Some(index);
            }
        }
        if let Some(index) = victim {
            self.segments[index] = segment;
        }
    }

    fn remove_segment(&mut self, id: u64) {
        let mut index = 0;
        while index < self.segment_count {
            if self.segments[index].id == id {
                self.segment_count -= 1;
                self.segments[index] = self.segments[self.segment_count];
                continue;
            }
            index += 1;
        }
    }

    fn load_buffer(&mut self, loaded: LoadedBuffer) {
        let slot = usize::from(loaded.slot);
        if slot >= MAX_BUFFER_SLOTS {
            self.retire_buffer(loaded.buffer);
            return;
        }
        if let Some(previous) = self.buffers[slot].take() {
            self.retire_buffer(previous.buffer);
        }
        self.buffers[slot] = Some(BufferSlot {
            start: loaded.start,
            buffer: loaded.buffer,
        });
    }

    fn retire_before(&mut self, time: f64) {
        let mut index = 0;
        while index < self.segment_count {
            if self.segments[index].end <= time {
                self.segment_count -= 1;
                self.segments[index] = self.segments[self.segment_count];
                continue;
            }
            index += 1;
        }

        let mut referenced = [false; MAX_BUFFER_SLOTS];
        for segment in &self.segments[..self.segment_count] {
            if let Some(slot) = referenced.get_mut(usize::from(segment.buffer)) {
                *slot = true;
            }
        }
        for slot in 0..MAX_BUFFER_SLOTS {
            if !referenced[slot]
                && let Some(previous) = self.buffers[slot].take()
            {
                self.retire_buffer(previous.buffer);
            }
        }
    }

    fn retire_buffer(&mut self, buffer: AudioBuffer) {
        if let Err(rtrb::PushError::Full(buffer)) = self.retired.push(buffer) {
            // Last resort: the queue is full, so the audio thread has to free it after all.
            self.retired_overflows = self.retired_overflows.saturating_add(1);
            drop(buffer);
        }
    }
}

/// Samples a piecewise-linear segment envelope. Missing points mean unity, matching the planner's
/// convention that an empty envelope is a plain, unfaded clip.
fn sample_envelope(points: &[MixerGainPoint], time: f64) -> f64 {
    let Some(first) = points.first() else {
        return 1.0;
    };
    if time <= first.time {
        return first.gain;
    }
    let Some(last) = points.last() else {
        return 1.0;
    };
    if time >= last.time {
        return last.gain;
    }
    for pair in points.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        if time <= right.time {
            let span = right.time - left.time;
            if span <= 0.0 {
                return right.gain;
            }
            let ratio = (time - left.time) / span;
            return left.gain + (right.gain - left.gain) * ratio;
        }
    }
    last.gain
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock_and_mixer(
        sample_rate: u32,
        channels: u16,
        buffer_capacity: usize,
    ) -> (
        AudioClock,
        MasterGain,
        rtrb::Producer<MixerCommand>,
        rtrb::Consumer<AudioBuffer>,
        Mixer,
    ) {
        let (commands, command_rx) = rtrb::RingBuffer::new(8);
        let (retired, retired_rx) = rtrb::RingBuffer::new(buffer_capacity);
        let clock = AudioClock::new(sample_rate);
        let master = MasterGain::new(1.0);
        let mixer = Mixer::new(
            command_rx,
            retired,
            clock.clone(),
            master.clone(),
            sample_rate,
            channels,
        );
        (clock, master, commands, retired_rx, mixer)
    }

    fn ramp_buffer(sample_rate: u32, channels: u16, frames: usize) -> AudioBuffer {
        let mut samples = Vec::with_capacity(frames * usize::from(channels));
        for frame in 0..frames {
            let value = frame as f32 / frames as f32;
            for _ in 0..channels {
                samples.push(value);
            }
        }
        AudioBuffer {
            sample_rate,
            channels,
            samples,
        }
    }

    fn plain_segment(id: u64, start: f64, end: f64, slot: u16) -> MixerSegment {
        MixerSegment {
            id,
            start,
            end,
            source_in: 0.0,
            buffer: slot,
            ..MixerSegment::default()
        }
    }

    #[test]
    fn silence_when_the_clock_is_stopped() {
        let (_clock, _master, _commands, _retired, mut mixer) = clock_and_mixer(48_000, 2, 4);
        let mut out = vec![1.0; 8];
        mixer.process(&mut out);
        assert!(out.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn mixes_a_unity_segment_and_advances_the_clock() {
        let (clock, _master, mut commands, _retired, mut mixer) = clock_and_mixer(8, 2, 4);
        clock.start(0.0);
        commands
            .push(MixerCommand::LoadBuffer(LoadedBuffer {
                slot: 0,
                start: 0.0,
                buffer: AudioBuffer {
                    sample_rate: 8,
                    channels: 2,
                    samples: vec![0.5; 16],
                },
            }))
            .expect("queue space");
        commands
            .push(MixerCommand::AddSegment(plain_segment(1, 0.0, 1.0, 0)))
            .expect("queue space");

        let mut out = vec![0.0; 8];
        mixer.process(&mut out);
        assert!(out.iter().all(|sample| (*sample - 0.5).abs() < 1e-6));
        assert_eq!(clock.frames(), 4);
        assert!(mixer.segment_count() == 1);
    }

    #[test]
    fn mixes_interleaved_channels_into_their_own_output() {
        let (clock, _master, mut commands, _retired, mut mixer) = clock_and_mixer(8, 2, 4);
        clock.start(0.0);
        let mut samples = Vec::new();
        for _ in 0..4 {
            samples.push(0.25_f32); // left
            samples.push(0.75_f32); // right
        }
        commands
            .push(MixerCommand::LoadBuffer(LoadedBuffer {
                slot: 0,
                start: 0.0,
                buffer: AudioBuffer {
                    sample_rate: 8,
                    channels: 2,
                    samples,
                },
            }))
            .expect("queue space");
        commands
            .push(MixerCommand::AddSegment(plain_segment(1, 0.0, 1.0, 0)))
            .expect("queue space");

        let mut out = vec![0.0; 8];
        mixer.process(&mut out);
        for frame in 0..4 {
            assert!((out[frame * 2] - 0.25).abs() < 1e-6, "{out:?}");
            assert!((out[frame * 2 + 1] - 0.75).abs() < 1e-6, "{out:?}");
        }
    }

    #[test]
    fn add_segment_replaces_by_id_for_live_gain_edits() {
        let (clock, _master, mut commands, _retired, mut mixer) = clock_and_mixer(8, 1, 4);
        clock.start(0.0);
        commands
            .push(MixerCommand::LoadBuffer(LoadedBuffer {
                slot: 0,
                start: 0.0,
                buffer: AudioBuffer {
                    sample_rate: 8,
                    channels: 1,
                    samples: vec![1.0; 8],
                },
            }))
            .expect("queue space");
        commands
            .push(MixerCommand::AddSegment(plain_segment(7, 0.0, 1.0, 0)))
            .expect("queue space");
        let mut updated = plain_segment(7, 0.0, 1.0, 0);
        updated.set_envelope(&[GainPoint {
            time: 0.0,
            gain: 0.25,
        }]);
        commands
            .push(MixerCommand::AddSegment(updated))
            .expect("queue space");

        let mut out = vec![0.0; 4];
        mixer.process(&mut out);
        assert_eq!(mixer.segment_count(), 1);
        assert!(out.iter().all(|sample| (*sample - 0.25).abs() < 1e-6));
    }

    #[test]
    fn retires_finished_segments_and_their_buffers() {
        let (clock, _master, mut commands, mut retired, mut mixer) = clock_and_mixer(8, 1, 4);
        clock.start(0.0);
        commands
            .push(MixerCommand::LoadBuffer(LoadedBuffer {
                slot: 0,
                start: 0.0,
                buffer: AudioBuffer {
                    sample_rate: 8,
                    channels: 1,
                    samples: vec![0.0; 8],
                },
            }))
            .expect("queue space");
        commands
            .push(MixerCommand::AddSegment(plain_segment(1, 0.0, 0.5, 0)))
            .expect("queue space");
        commands
            .push(MixerCommand::RetireBefore(0.5))
            .expect("queue space");
        let mut out = vec![0.0; 4];
        mixer.process(&mut out);
        assert_eq!(mixer.segment_count(), 0);
        assert!(retired.pop().is_ok());
    }

    #[test]
    fn resamples_from_the_buffer_rate() {
        let (clock, _master, mut commands, _retired, mut mixer) = clock_and_mixer(8, 1, 4);
        clock.start(0.0);
        commands
            .push(MixerCommand::LoadBuffer(LoadedBuffer {
                slot: 0,
                start: 0.0,
                buffer: AudioBuffer {
                    sample_rate: 4,
                    channels: 1,
                    samples: vec![0.0, 1.0],
                },
            }))
            .expect("queue space");
        commands
            .push(MixerCommand::AddSegment(plain_segment(1, 0.0, 1.0, 0)))
            .expect("queue space");
        let mut out = vec![0.0; 4];
        mixer.process(&mut out);
        assert!((out[0] - 0.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);
        assert!((out[2] - 1.0).abs() < 1e-6);
        assert!((out[3] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn envelope_is_sampled_linearly() {
        let points = [
            MixerGainPoint {
                time: 0.0,
                gain: 0.0,
            },
            MixerGainPoint {
                time: 2.0,
                gain: 1.0,
            },
        ];
        assert_eq!(sample_envelope(&points, -1.0), 0.0);
        assert_eq!(sample_envelope(&points, 1.0), 0.5);
        assert_eq!(sample_envelope(&points, 3.0), 1.0);
        assert_eq!(sample_envelope(&[], 1.0), 1.0);
    }

    #[test]
    fn long_envelopes_are_decimated_to_the_fixed_capacity() {
        let points: Vec<GainPoint> = (0..200)
            .map(|index| GainPoint {
                time: index as f64 / 100.0,
                gain: index as f64 / 199.0,
            })
            .collect();
        let mut segment = MixerSegment::default();
        segment.set_envelope(&points);
        assert_eq!(usize::from(segment.envelope_len), MAX_ENVELOPE_POINTS);
        assert_eq!(segment.envelope[0].time, 0.0);
        assert!((segment.envelope[MAX_ENVELOPE_POINTS - 1].time - 1.99).abs() < 1e-9);
    }

    #[test]
    fn segment_id_is_stable() {
        let id = ClipId::from("clip-a");
        assert_eq!(segment_id(&id), segment_id(&ClipId::from("clip-a")));
        assert_ne!(segment_id(&id), segment_id(&ClipId::from("clip-b")));
    }

    /// Regression: when the segment table is full, eviction must never take a segment that is
    /// currently playing. A long mic segment ending at a chunk boundary used to be the
    /// earliest-ending entry and was overwritten by the next chunk's first segment, silencing
    /// the remainder of the boundary. A not-yet-started segment may still be evicted instead.
    #[test]
    fn add_segment_never_evicts_a_playing_segment() {
        let (commands, command_rx) = rtrb::RingBuffer::new(4 * MAX_SEGMENTS);
        let (retired, _retired_rx) = rtrb::RingBuffer::new(64);
        let clock = AudioClock::new(8_000);
        let master = MasterGain::new(1.0);
        let mut mixer = Mixer::new(command_rx, retired, clock.clone(), master, 8_000, 1);
        let mut commands = commands;
        clock.start(5.0);

        let push = |commands: &mut rtrb::Producer<MixerCommand>, command: MixerCommand| {
            commands.push(command).expect("command queue has room");
        };
        push(
            &mut commands,
            MixerCommand::LoadBuffer(LoadedBuffer {
                slot: 0,
                start: 0.0,
                buffer: AudioBuffer {
                    sample_rate: 8_000,
                    channels: 1,
                    samples: vec![0.5; 8_000 * 32],
                },
            }),
        );
        // The playing mic segment: starts at 0, ends at the 10 s chunk boundary.
        push(
            &mut commands,
            MixerCommand::AddSegment(plain_segment(1, 0.0, 10.0, 0)),
        );
        // Fill every remaining slot with future segments that start after now (5 s).
        for index in 0..(MAX_SEGMENTS - 1) {
            let start = 11.0 + index as f64 * 0.01;
            push(
                &mut commands,
                MixerCommand::AddSegment(plain_segment(
                    100 + index as u64,
                    start,
                    start + 0.005,
                    0,
                )),
            );
        }
        // The next chunk's first segment, arriving while the mic segment still plays.
        push(
            &mut commands,
            MixerCommand::AddSegment(plain_segment(999, 20.0, 21.0, 0)),
        );

        let mut block = [0.0_f32; 8];
        // Drain the queue (64 commands per block) while the clock stays near 5 s.
        for _ in 0..16 {
            mixer.process(&mut block);
        }
        assert_eq!(mixer.segment_count(), MAX_SEGMENTS);
        assert!(
            block.iter().all(|sample| (*sample - 0.5).abs() < 1e-6),
            "playing mic segment was evicted or silenced: {block:?}"
        );

        // The newcomer itself must have landed (by evicting a future segment, not the mic).
        clock.start(20.0);
        mixer.process(&mut block);
        assert!(
            block.iter().all(|sample| (*sample - 0.5).abs() < 1e-6),
            "newcomer segment never landed: {block:?}"
        );
    }

    #[allow(dead_code)]
    fn _use_ramp() {
        let _ = ramp_buffer(48_000, 2, 4);
    }
}
