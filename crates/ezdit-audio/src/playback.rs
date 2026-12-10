//! Preview playback: chunked decode-ahead, the audio clock and transport synchronisation.
//!
//! One control thread schedules 10 s chunks, two and a half seconds ahead of the playhead, and
//! hands the decoded PCM to the realtime mixer through a lock-free queue. The audio callback owns
//! the clock; this thread reads it and nudges [`ezdit_core::Transport`] when the two disagree, so
//! transport listeners are never invoked from the realtime path.
//!
//! Ported from `src/engine/audio/playback.ts`, with the Web Audio graph replaced by
//! [`crate::mixer`] and cpal.

use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::RecvTimeoutError;
use ezdit_core::Transport;
use ezdit_model::Project;
use tracing::{debug, warn};

use crate::clock::{AudioClock, sync_transport_smooth};
use crate::device::{self, OutputDevice, OutputFormat};
use crate::mixdown::{self, MixdownOptions};
use crate::mixer::{MAX_BUFFER_SLOTS, MasterGain, Mixer, MixerCommand, MixerSegment, segment_id};
use crate::plan::schedule::{
    audio_audibility_key, audio_gain_key, audio_structure_key, plan_audio_segment,
    plan_audio_window,
};
use crate::{AudioBuffer, AudioError, AudioSource};

/// Default decode chunk length in seconds.
pub const DEFAULT_CHUNK_SECONDS: f64 = 10.0;
/// Default decode-ahead distance in seconds.
pub const DEFAULT_PRELOAD_SECONDS: f64 = 2.5;
/// Control-thread wake-up interval.
const WORKER_TICK: Duration = Duration::from_millis(20);
/// Chunks decoded per wake-up, so a seek cannot stall the worker for long.
const MAX_CHUNKS_PER_WAKE: usize = 3;
/// Ring-buffer depth for mixer commands.
const COMMAND_CAPACITY: usize = 256;
/// Ring-buffer depth for buffers handed back by the audio callback.
const RETIRE_CAPACITY: usize = 64;

/// Tuning for [`PlaybackEngine`].
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackOptions {
    /// Seconds of audio decoded per chunk.
    pub chunk_seconds: f64,
    /// How far ahead of the playhead decoding starts.
    pub preload_seconds: f64,
    /// Initial master gain.
    pub master_gain: f64,
}

impl Default for PlaybackOptions {
    fn default() -> Self {
        Self {
            chunk_seconds: DEFAULT_CHUNK_SECONDS,
            preload_seconds: DEFAULT_PRELOAD_SECONDS,
            master_gain: 1.0,
        }
    }
}

/// Decides which decode chunks are due.
///
/// Pure state machine, kept separate from the thread so the 10 s / 2.5 s policy is testable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecodeAhead {
    chunk_seconds: f64,
    preload_seconds: f64,
    next_chunk: f64,
}

impl DecodeAhead {
    /// Creates a planner; both durations are clamped to sensible positive values.
    #[must_use]
    pub fn new(chunk_seconds: f64, preload_seconds: f64) -> Self {
        let chunk = if chunk_seconds.is_finite() && chunk_seconds > 0.0 {
            chunk_seconds
        } else {
            DEFAULT_CHUNK_SECONDS
        };
        let preload = if preload_seconds.is_finite() && preload_seconds > 0.0 {
            preload_seconds
        } else {
            DEFAULT_PRELOAD_SECONDS
        };
        Self {
            chunk_seconds: chunk,
            preload_seconds: preload,
            next_chunk: 0.0,
        }
    }

    /// Restarts decoding at `time`.
    pub fn reset(&mut self, time: f64) {
        self.next_chunk = if time.is_finite() { time.max(0.0) } else { 0.0 };
    }

    /// Returns the next due chunk start, advancing the cursor, or `None` when nothing is due.
    pub fn due(&mut self, now: f64) -> Option<f64> {
        if !now.is_finite() || self.next_chunk > now + self.preload_seconds {
            return None;
        }
        let start = self.next_chunk;
        self.next_chunk += self.chunk_seconds;
        Some(start)
    }

    /// Returns the start of the chunk that will be decoded next.
    #[must_use]
    pub fn next_chunk(&self) -> f64 {
        self.next_chunk
    }

    /// Returns the configured chunk length.
    #[must_use]
    pub fn chunk_seconds(&self) -> f64 {
        self.chunk_seconds
    }
}

/// Commands sent from the UI thread to the playback worker.
enum Control {
    Project(Arc<Project>),
    Play,
    Pause,
    Seek(f64),
    AttachTransport(Transport),
    Stop,
}

/// Preview audio playback backed by a cpal output stream.
///
/// Construct once per editor session, feed it the current project with
/// [`PlaybackEngine::set_project`] and either attach a transport or call
/// [`PlaybackEngine::play`] directly. Dropping the engine stops and joins the worker.
pub struct PlaybackEngine {
    format: OutputFormat,
    clock: AudioClock,
    master: MasterGain,
    control: Option<crossbeam_channel::Sender<Control>>,
    worker: Option<JoinHandle<()>>,
    source: Arc<dyn AudioSource>,
    device: Option<OutputDevice>,
}

impl std::fmt::Debug for PlaybackEngine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PlaybackEngine")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl PlaybackEngine {
    /// Opens the default output device and starts the control thread.
    ///
    /// Returns [`AudioError::NoOutputDevice`] when the machine has no speakers; the caller should
    /// surface that as a status line and keep editing without audio.
    pub fn new(source: Arc<dyn AudioSource>, options: PlaybackOptions) -> Result<Self, AudioError> {
        let (device, supported) = device::default_output()?;
        let format = OutputFormat {
            sample_rate: supported.sample_rate(),
            channels: supported.channels(),
        };
        let (command_tx, command_rx) = rtrb::RingBuffer::new(COMMAND_CAPACITY);
        let (retired_tx, retired_rx) = rtrb::RingBuffer::new(RETIRE_CAPACITY);
        let clock = AudioClock::new(format.sample_rate);
        let master = MasterGain::new(options.master_gain);
        let mixer = Mixer::new(
            command_rx,
            retired_tx,
            clock.clone(),
            master.clone(),
            format.sample_rate,
            format.channels,
        );
        Self::from_parts(
            source,
            options,
            format,
            clock,
            master,
            command_tx,
            retired_rx,
            mixer,
            Some((device, supported)),
        )
    }

    /// Wires an engine around an already-built mixer.
    ///
    /// Used by [`PlaybackEngine::new`] with a real device and by tests with a headless mixer.
    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        source: Arc<dyn AudioSource>,
        options: PlaybackOptions,
        format: OutputFormat,
        clock: AudioClock,
        master: MasterGain,
        commands: rtrb::Producer<MixerCommand>,
        retired: rtrb::Consumer<AudioBuffer>,
        mixer: Mixer,
        device: Option<(cpal::Device, cpal::SupportedStreamConfig)>,
    ) -> Result<Self, AudioError> {
        let output = match device {
            Some((device, supported)) => {
                let mut mixer = mixer;
                Some(device::open_stream(&device, supported, move |block| {
                    mixer.process(block);
                })?)
            }
            None => None,
        };

        let (control_tx, control_rx) = crossbeam_channel::unbounded();
        let worker = Worker {
            source: Arc::clone(&source),
            clock: clock.clone(),
            commands,
            retired,
            control: control_rx,
            ahead: DecodeAhead::new(options.chunk_seconds, options.preload_seconds),
            project: None,
            transport: None,
            structure_key: String::new(),
            audibility_key: String::new(),
            gain_key: String::new(),
            active: Vec::new(),
            slot_end: [0.0; MAX_BUFFER_SLOTS],
            buffer_slots: std::collections::HashMap::new(),
        };
        let handle = thread::Builder::new()
            .name("ezdit-audio-playback".to_owned())
            .spawn(move || worker.run())
            .map_err(|error| AudioError::Start {
                message: format!("the audio worker thread could not start: {error}"),
            })?;

        Ok(Self {
            format,
            clock,
            master,
            control: Some(control_tx),
            worker: Some(handle),
            source,
            device: output,
        })
    }

    /// Returns the negotiated output format.
    #[must_use]
    pub fn format(&self) -> OutputFormat {
        self.format
    }

    /// Returns a handle to the audio clock.
    #[must_use]
    pub fn clock(&self) -> &AudioClock {
        &self.clock
    }

    /// Returns a handle to the master gain.
    #[must_use]
    pub fn master_gain(&self) -> &MasterGain {
        &self.master
    }

    /// Sends a new document to the playback worker. Cheap; the worker plans off-thread.
    pub fn set_project(&self, project: Arc<Project>) {
        self.send(Control::Project(project));
    }

    /// Starts playback at the current clock position, or at the transport's time when attached.
    pub fn play(&self) {
        self.send(Control::Play);
    }

    /// Pauses playback, keeping the current position.
    pub fn pause(&self) {
        self.send(Control::Pause);
    }

    /// Seeks to a timeline time while playing or paused.
    pub fn seek(&self, time: f64) {
        self.send(Control::Seek(time));
    }

    /// Sets the master output gain (`0..=4`).
    pub fn set_master_gain(&self, gain: f64) {
        self.master.set(gain);
    }

    /// Makes the engine follow a transport's play/pause state and correct its drift.
    pub fn attach_transport(&self, transport: Transport) {
        self.send(Control::AttachTransport(transport));
    }

    /// Renders the whole project offline through the same planner.
    pub fn mixdown(&self, project: &Project) -> Result<AudioBuffer, AudioError> {
        let options = MixdownOptions {
            master_volume: self.master.get(),
            ..MixdownOptions::default()
        };
        mixdown::render_mixdown(project, self.source.as_ref(), &options)
    }

    fn send(&self, command: Control) {
        if let Some(control) = &self.control
            && control.send(command).is_err()
        {
            debug!("audio worker is not running; control command dropped");
        }
    }
}

impl Drop for PlaybackEngine {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.send(Control::Stop);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.clock.stop();
        self.device.take();
    }
}

struct ActiveClip {
    segment_id: u64,
    clip_id: ezdit_core::ClipId,
    slot: u16,
    end: f64,
}

struct Worker {
    source: Arc<dyn AudioSource>,
    clock: AudioClock,
    commands: rtrb::Producer<MixerCommand>,
    retired: rtrb::Consumer<AudioBuffer>,
    control: crossbeam_channel::Receiver<Control>,
    ahead: DecodeAhead,
    project: Option<Arc<Project>>,
    transport: Option<Transport>,
    structure_key: String,
    audibility_key: String,
    gain_key: String,
    active: Vec<ActiveClip>,
    slot_end: [f64; MAX_BUFFER_SLOTS],
    /// Decoded buffers already loaded for this chunk, keyed by
    /// `(asset id, source_start bits, source_end bits)`. Generated SFX clicks
    /// all decode the same 25 ms of the same asset; sharing one slot (and one
    /// decode) keeps a click-heavy chunk from exhausting the mixer's slots
    /// and evicting sounds that have not played yet.
    buffer_slots: std::collections::HashMap<(String, u64, u64), u16>,
}

impl Worker {
    fn run(mut self) {
        loop {
            let mut stop = false;
            loop {
                match self.control.try_recv() {
                    Ok(Control::Stop) | Err(crossbeam_channel::TryRecvError::Disconnected) => {
                        stop = true;
                        break;
                    }
                    Ok(command) => self.handle(command),
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                }
            }
            if stop {
                break;
            }

            self.tick();

            match self.control.recv_timeout(WORKER_TICK) {
                Ok(Control::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        self.clock.stop();
        debug!("audio playback worker stopped");
    }

    fn handle(&mut self, command: Control) {
        match command {
            Control::Project(project) => self.set_project(project),
            Control::Play => {
                let time = self
                    .transport
                    .as_ref()
                    .map_or_else(|| self.clock.time(), |transport| transport.time());
                self.begin(time);
            }
            Control::Pause => self.halt(),
            Control::Seek(time) => {
                if self.clock.is_running() {
                    self.begin(time);
                } else {
                    self.clock.locate(time);
                    let _ = self.commands.push(MixerCommand::Reset);
                    self.active.clear();
                    self.ahead.reset(time);
                }
            }
            Control::AttachTransport(transport) => {
                if transport.is_playing() {
                    self.begin(transport.time());
                }
                self.transport = Some(transport);
            }
            Control::Stop => {}
        }
    }

    fn set_project(&mut self, project: Arc<Project>) {
        let structure = audio_structure_key(&project);
        let audibility = audio_audibility_key(&project);
        let gain = audio_gain_key(&project);
        let structure_changed = structure != self.structure_key;
        let audibility_changed = audibility != self.audibility_key;
        let gain_changed = gain != self.gain_key;

        self.project = Some(project);
        self.structure_key = structure;
        self.audibility_key = audibility;
        self.gain_key = gain;

        if !self.clock.is_running() {
            return;
        }
        if structure_changed || audibility_changed {
            self.begin(self.clock.time());
        } else if gain_changed {
            self.refresh_gains();
        }
    }

    fn begin(&mut self, time: f64) {
        if self.project.is_none() {
            return;
        }
        let _ = self.commands.push(MixerCommand::Reset);
        self.active.clear();
        self.slot_end = [0.0; MAX_BUFFER_SLOTS];
        self.buffer_slots.clear();
        self.ahead.reset(time);
        self.clock.start(time);
        self.decode_due();
    }

    fn halt(&mut self) {
        self.clock.stop();
        let _ = self.commands.push(MixerCommand::Reset);
        self.active.clear();
    }

    fn tick(&mut self) {
        while let Ok(buffer) = self.retired.pop() {
            // Dropped here, on the control thread, never in the audio callback.
            drop(buffer);
        }

        if let Some(transport) = self.transport.clone() {
            if transport.is_playing() {
                if !self.clock.is_running() {
                    self.begin(transport.time());
                }
            } else if self.clock.is_running() {
                self.halt();
            }
        }

        if !self.clock.is_running() {
            return;
        }

        let now = self.clock.time();
        let duration = self
            .transport
            .as_ref()
            .map(Transport::duration)
            .or_else(|| self.project.as_ref().map(|project| project.duration()));
        if duration.is_some_and(|duration| now >= duration) {
            self.halt();
            if let Some(transport) = &self.transport
                && transport.is_playing()
            {
                transport.pause();
            }
            return;
        }

        self.decode_due();
        let _ = self.commands.push(MixerCommand::RetireBefore(now));

        if let Some(transport) = &self.transport {
            // Silent per-tick follow: the transport glides with the clock in ~20 ms steps
            // instead of freezing for a 150 ms drift window and then seeking nine frames.
            sync_transport_smooth(&self.clock, transport);
        }
    }

    fn decode_due(&mut self) {
        let now = self.clock.time();
        for _ in 0..MAX_CHUNKS_PER_WAKE {
            let Some(start) = self.ahead.due(now) else {
                break;
            };
            self.decode_chunk(start);
        }
    }

    fn decode_chunk(&mut self, start: f64) {
        let Some(project) = self.project.clone() else {
            return;
        };
        if start < 0.0 {
            return;
        }
        let chunk_seconds = self.ahead.chunk_seconds();

        // Retire against the playhead, never the chunk being decoded: chunks are decoded up to
        // `preload_seconds` early, so retiring at `start` would cut the tail of the previous chunk.
        let now = self.clock.time();
        self.active.retain(|active| active.end > now);
        let _ = self.commands.push(MixerCommand::RetireBefore(now));

        let plan = plan_audio_window(&project, start, chunk_seconds);
        for planned in &plan.clips {
            // Identical decodes (every click is source [0, 0.025) of the same
            // asset) share a slot: load once, then point each segment at it.
            let key = (
                planned.asset_id.as_str().to_owned(),
                planned.source_start.to_bits(),
                planned.source_end.to_bits(),
            );
            let slot = if let Some(slot) = self.buffer_slots.get(&key) {
                *slot
            } else {
                let slot = self.allocate_slot(start, planned.end);
                match self.source.decode(
                    &planned.asset_id,
                    planned.source_start,
                    planned.source_end,
                ) {
                    Ok(buffer) => {
                        if buffer.samples.is_empty() {
                            continue;
                        }
                        drop(self.commands.push(MixerCommand::LoadBuffer(
                            crate::mixer::LoadedBuffer {
                                slot,
                                start: planned.source_start,
                                buffer,
                            },
                        )));
                        self.buffer_slots.insert(key, slot);
                        slot
                    }
                    Err(error) => {
                        warn!(
                            clip = %planned.clip_name,
                            %error,
                            "could not decode audio for playback; the clip will be silent"
                        );
                        continue;
                    }
                }
            };

            let id = chunk_segment_id(&planned.clip_id, start);
            let segment = MixerSegment::from_planned_with_id(planned, slot, id);
            let _ = self.commands.push(MixerCommand::AddSegment(segment));
            self.active.push(ActiveClip {
                segment_id: id,
                clip_id: planned.clip_id.clone(),
                slot,
                end: planned.end,
            });
        }
    }

    fn allocate_slot(&mut self, start: f64, end: f64) -> u16 {
        let mut chosen = None;
        for (index, end) in self.slot_end.iter().enumerate() {
            if *end <= start {
                chosen = Some(index);
                break;
            }
        }
        let index = chosen.unwrap_or_else(|| {
            // Every slot is still referenced (unusual): take the one that frees up first.
            let mut oldest = 0;
            for candidate in 1..MAX_BUFFER_SLOTS {
                if self.slot_end[candidate] < self.slot_end[oldest] {
                    oldest = candidate;
                }
            }
            oldest
        });
        self.slot_end[index] = end.max(self.slot_end[index]);
        index as u16
    }

    fn refresh_gains(&mut self) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let now = self.clock.time();
        self.active.retain(|active| active.end > now);
        for active in &self.active {
            let from = now.max(0.0);
            if from >= active.end - 1e-3 {
                continue;
            }
            let Some(planned) = plan_audio_segment(&project, &active.clip_id, from, active.end)
            else {
                continue;
            };
            let segment =
                MixerSegment::from_planned_with_id(&planned, active.slot, active.segment_id);
            let _ = self.commands.push(MixerCommand::AddSegment(segment));
        }
    }
}

/// Mixer segment ids must differ per decode chunk; combine the clip hash with the chunk index.
fn chunk_segment_id(clip_id: &ezdit_core::ClipId, chunk_start: f64) -> u64 {
    let start = if chunk_start.is_finite() {
        chunk_start.to_bits()
    } else {
        0
    };
    segment_id(clip_id)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .rotate_left(17)
        ^ start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_ahead_schedules_chunks_ahead_of_the_playhead() {
        let mut ahead = DecodeAhead::new(10.0, 2.5);
        ahead.reset(0.0);
        assert_eq!(ahead.due(0.0), Some(0.0));
        assert_eq!(ahead.due(0.0), None);
        assert_eq!(ahead.due(7.4), None);
        assert_eq!(ahead.due(7.5), Some(10.0));
        assert_eq!(ahead.next_chunk(), 20.0);
    }

    #[test]
    fn decode_ahead_resets_after_a_seek() {
        let mut ahead = DecodeAhead::new(10.0, 2.5);
        ahead.due(1_000.0);
        ahead.reset(42.0);
        assert_eq!(ahead.due(42.0), Some(42.0));
        assert!((ahead.next_chunk() - 52.0).abs() < 1e-12);
    }

    #[test]
    fn decode_ahead_rejects_invalid_settings() {
        let ahead = DecodeAhead::new(-1.0, f64::NAN);
        assert_eq!(ahead.chunk_seconds(), DEFAULT_CHUNK_SECONDS);
        assert_eq!(ahead.next_chunk(), 0.0);
    }

    #[test]
    fn chunk_segment_ids_differ_per_chunk() {
        let clip = ezdit_core::ClipId::from("clip");
        assert_ne!(chunk_segment_id(&clip, 0.0), chunk_segment_id(&clip, 10.0));
        assert_eq!(chunk_segment_id(&clip, 20.0), chunk_segment_id(&clip, 20.0));
    }
}
