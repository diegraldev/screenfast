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
use std::time::{Duration, Instant};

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
/// How long a control command may wait for ring space before it is reported and dropped.
///
/// The audio callback drains up to `MAX_COMMANDS_PER_BLOCK` commands per block, so a full ring
/// normally frees slots within one block (~25 ms worst case). This budget is a last resort for
/// a stalled or dead stream, where blocking forever would hang the worker's exit join.
const COMMAND_PUSH_BUDGET: Duration = Duration::from_millis(250);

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
    /// Decoded buffers already loaded for this chunk, keyed by [`decode_key`].
    /// Generated SFX clicks all decode the same short range of the same asset;
    /// sharing one slot (and one decode) keeps a click-heavy chunk from exhausting
    /// the mixer's slots and evicting sounds that have not played yet.
    buffer_slots: std::collections::HashMap<(String, i64, i64), u16>,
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
                    self.push_command(MixerCommand::Reset);
                    self.active.clear();
                    self.slot_end = [0.0; MAX_BUFFER_SLOTS];
                    self.buffer_slots.clear();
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
        self.push_command(MixerCommand::Reset);
        self.active.clear();
        self.slot_end = [0.0; MAX_BUFFER_SLOTS];
        self.buffer_slots.clear();
        self.ahead.reset(time);
        self.clock.start(time);
        self.decode_due();
    }

    fn halt(&mut self) {
        self.clock.stop();
        self.push_command(MixerCommand::Reset);
        self.active.clear();
        self.slot_end = [0.0; MAX_BUFFER_SLOTS];
        self.buffer_slots.clear();
    }

    /// Pushes a command the mixer must not lose, waiting briefly for ring space.
    ///
    /// This worker is not the realtime thread, so yielding here is the backpressure the ring
    /// needs: a chunk burst (dozens of SFX segments) can fill the ring between two audio
    /// blocks, and dropping a `LoadBuffer`/`AddSegment` there used to leave the segment
    /// pointing at a stale slot for the whole chunk. Returns `false` only when the budget
    /// expires (stalled/dead stream); callers then skip just that item and log loudly instead
    /// of silently registering state for a buffer the mixer never received.
    fn push_command(&mut self, command: MixerCommand) -> bool {
        let mut command = command;
        let deadline = Instant::now() + COMMAND_PUSH_BUDGET;
        loop {
            match self.commands.push(command) {
                Ok(()) => return true,
                Err(rtrb::PushError::Full(returned)) => {
                    command = returned;
                    if Instant::now() >= deadline {
                        warn!("mixer command ring stayed full; audio command dropped");
                        return false;
                    }
                    std::thread::yield_now();
                }
            }
        }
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
        // Periodic retirement is idempotent and reissued every tick with a fresher time, so a
        // single try is enough here; the retire inside `decode_chunk` uses `push_command`
        // because later loads in that chunk depend on it having taken effect.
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
        self.push_command(MixerCommand::RetireBefore(now));

        let plan = plan_audio_window(&project, start, chunk_seconds);
        for planned in &plan.clips {
            // Identical decodes (every click is source [0, 0.07) of the same
            // asset) share a slot: load once, then point each segment at it. A cached slot is
            // only still loaded in the mixer while some segment referencing it ends after the
            // playhead; once every such segment has ended, the mixer's retire step may have
            // freed the buffer, so the decode must be reloaded rather than pointed at blindly.
            let key = decode_key(
                planned.asset_id.as_str(),
                planned.source_start,
                planned.source_end,
            );
            let cached = self
                .buffer_slots
                .get(&key)
                .copied()
                .filter(|slot| self.slot_end[usize::from(*slot)] > now);
            let slot = if let Some(slot) = cached {
                // The slot is live for every segment referencing it, including later ones in
                // this chunk: extend its lifetime or the allocator will hand it to the next
                // chunk while a click near this chunk's end is still pending.
                self.slot_end[usize::from(slot)] =
                    self.slot_end[usize::from(slot)].max(planned.end);
                slot
            } else {
                let slot = self.allocate_slot(now, planned.end);
                match self.source.decode(
                    &planned.asset_id,
                    planned.source_start,
                    planned.source_end,
                ) {
                    Ok(buffer) => {
                        if buffer.samples.is_empty() {
                            continue;
                        }
                        if !self.push_command(MixerCommand::LoadBuffer(
                            crate::mixer::LoadedBuffer {
                                slot,
                                start: planned.source_start,
                                buffer,
                            },
                        )) {
                            warn!(
                                clip = %planned.clip_name,
                                "decoded audio could not reach the mixer; the clip will be silent"
                            );
                            continue;
                        }
                        // Cache only what the mixer actually received.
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
            if !self.push_command(MixerCommand::AddSegment(segment)) {
                warn!(
                    clip = %planned.clip_name,
                    "audio segment could not reach the mixer; the clip will be silent"
                );
                continue;
            }
            self.active.push(ActiveClip {
                segment_id: id,
                clip_id: planned.clip_id.clone(),
                slot,
                end: planned.end,
            });
        }
    }

    /// Picks a buffer slot whose current contents are no longer audible at `now`.
    ///
    /// The comparison must be against the playhead, never the chunk being decoded: chunks are
    /// decoded `preload_seconds` early, so a slot whose last segment ends at the next chunk's
    /// start is still playing for up to `preload_seconds`. Loading into it replaces the buffer
    /// under that segment, and the mixer then maps its timeline position through the new
    /// buffer's source anchor, which lands before the buffer and renders silence until the
    /// boundary. A seek masked the bug because it re-decoded the region aligned to the seek.
    fn allocate_slot(&mut self, now: f64, end: f64) -> u16 {
        let mut chosen = None;
        for (index, slot_end) in self.slot_end.iter().enumerate() {
            if *slot_end <= now {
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
        // Whatever the slot held before is gone once the caller loads into it; drop every
        // cache entry that still points here so a later identical decode reloads instead of
        // aiming a segment at another asset's buffer.
        self.buffer_slots
            .retain(|_, cached| *cached != index as u16);
        self.slot_end[index] = end.max(self.slot_end[index]);
        index as u16
    }

    fn refresh_gains(&mut self) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let now = self.clock.time();
        self.active.retain(|active| active.end > now);
        let mut updates: Vec<MixerSegment> = Vec::new();
        for active in &self.active {
            let from = now.max(0.0);
            if from >= active.end - 1e-3 {
                continue;
            }
            let Some(planned) = plan_audio_segment(&project, &active.clip_id, from, active.end)
            else {
                continue;
            };
            updates.push(MixerSegment::from_planned_with_id(
                &planned,
                active.slot,
                active.segment_id,
            ));
        }
        for segment in updates {
            // A dropped refresh would keep the stale envelope, not silence the clip, but the
            // reliable push keeps a full ring from turning a gain edit into a lost update.
            self.push_command(MixerCommand::AddSegment(segment));
        }
    }
}

/// Cache key for a decoded range, in whole microseconds.
///
/// Exact `f64` bits must not be used here: a click's `source_end` is computed as
/// `clip_start + duration - clip_start`, so the identical 25 ms SFX range at different
/// timeline positions differs by a few ulps and would miss the cache every time, allocating
/// a fresh mixer slot per click until the slots ran out. Microsecond quantisation (far below
/// one sample period at any supported rate) makes identical ranges share one decode/slot.
fn decode_key(asset: &str, source_start: f64, source_end: f64) -> (String, i64, i64) {
    (
        asset.to_owned(),
        (source_start * 1_000_000.0).round() as i64,
        (source_end * 1_000_000.0).round() as i64,
    )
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
    use ezdit_core::{AssetId, ClipId, ProjectId, TrackId};
    use ezdit_model::{
        Clip, ClipEffects, ClipKeyframes, ClipKind, Extra, Track, TrackKind, Transform,
    };

    /// Constant-level fake source: every asset decodes to a steady tone at its own level, so a
    /// window's mean amplitude identifies exactly which tracks are audible in it.
    struct ConstantSource;

    impl AudioSource for ConstantSource {
        fn decode(&self, asset: &AssetId, start: f64, end: f64) -> Result<AudioBuffer, AudioError> {
            let value = match asset.as_str() {
                "mic" => 0.5,
                "system" => 0.25,
                "sfx-click" => 0.9,
                "sfx-typing" => 0.4,
                _ => 0.0,
            };
            let frames = ((end - start) * 8_000.0).round().max(0.0) as usize;
            Ok(AudioBuffer {
                sample_rate: 8_000,
                channels: 1,
                samples: vec![value; frames],
            })
        }
    }

    fn audio_clip(id: &str, asset: &str, start: f64, duration: f64, source_in: f64) -> Clip {
        Clip {
            id: ClipId::from(id),
            name: id.to_owned(),
            kind: ClipKind::Audio,
            start,
            duration,
            source_in,
            media_id: Some(AssetId::from(asset)),
            transform: Transform::default(),
            keyframes: ClipKeyframes {
                scale: None,
                x: None,
                y: None,
            },
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: ClipEffects::default(),
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: Extra::new(),
        }
    }

    fn audio_track(id: &str, clips: Vec<Clip>) -> Track {
        Track {
            id: TrackId::from(id),
            kind: TrackKind::Audio,
            name: id.to_owned(),
            muted: false,
            locked: false,
            clips,
            extra: Extra::new(),
        }
    }

    fn headless_worker(
        project: Project,
        command_capacity: usize,
    ) -> (
        AudioClock,
        Mixer,
        Worker,
        crossbeam_channel::Sender<Control>,
    ) {
        let (commands, command_rx) = rtrb::RingBuffer::new(command_capacity);
        let (retired, retired_rx) = rtrb::RingBuffer::new(64);
        let clock = AudioClock::new(8_000);
        let master = MasterGain::new(1.0);
        let mixer = Mixer::new(command_rx, retired, clock.clone(), master, 8_000, 1);
        let (control_tx, control_rx) = crossbeam_channel::unbounded();
        let worker = Worker {
            source: Arc::new(ConstantSource),
            clock: clock.clone(),
            commands,
            retired: retired_rx,
            control: control_rx,
            ahead: DecodeAhead::new(DEFAULT_CHUNK_SECONDS, DEFAULT_PRELOAD_SECONDS),
            project: Some(Arc::new(project)),
            transport: None,
            structure_key: String::new(),
            audibility_key: String::new(),
            gain_key: String::new(),
            active: Vec::new(),
            slot_end: [0.0; MAX_BUFFER_SLOTS],
            buffer_slots: std::collections::HashMap::new(),
        };
        (clock, mixer, worker, control_tx)
    }

    fn click_times() -> Vec<f64> {
        (0..40).map(|index| 0.5 + index as f64 * 0.85).collect()
    }

    fn typing_beds() -> Vec<(f64, f64)> {
        // (timeline start, source offset into the typing bed)
        (0..8)
            .map(|index| (2.0 + index as f64 * 4.0, (index % 4) as f64 * 0.37))
            .collect()
    }

    fn multitrack_project() -> Project {
        let clicks: Vec<Clip> = click_times()
            .iter()
            .enumerate()
            .map(|(index, start)| {
                audio_clip(&format!("click-{index}"), "sfx-click", *start, 0.07, 0.0)
            })
            .collect();
        let typing: Vec<Clip> = typing_beds()
            .iter()
            .enumerate()
            .map(|(index, (start, source_in))| {
                audio_clip(
                    &format!("typing-{index}"),
                    "sfx-typing",
                    *start,
                    0.8,
                    *source_in,
                )
            })
            .collect();
        let mut sfx_clips = clicks;
        sfx_clips.extend(typing);
        let mut project = Project::blank(ProjectId::from("project"), "Project");
        project.tracks = vec![
            audio_track("mic-track", vec![audio_clip("mic", "mic", 0.0, 35.0, 0.0)]),
            audio_track(
                "system-track",
                vec![audio_clip("system", "system", 0.0, 35.0, 0.0)],
            ),
            audio_track("sfx-track", sfx_clips),
        ];
        project
    }

    /// Regression: a chunk decoded 2.5 s ahead must never reuse the buffer slot of the chunk
    /// that is still playing. The 35 s project below (mic + system + 40 clicks + typing beds)
    /// is played block by block through the real `Worker` -> command ring -> `Mixer` path, and
    /// every 100 ms window without SFX must carry the constant mic+system level (0.75). Before
    /// the fix the last 2.5 s before each 10 s boundary measured silence: `allocate_slot`
    /// compared slot lifetimes against the future chunk start instead of the playhead.
    #[test]
    fn multitrack_playback_has_no_silent_gaps_at_chunk_boundaries() {
        let project = multitrack_project();
        let (clock, mut mixer, mut worker, _control) = headless_worker(project, 256);
        worker.begin(0.0);

        let mut samples: Vec<f32> = Vec::with_capacity(35 * 8_000);
        let mut mic_slots: Vec<u16> = Vec::new();
        let mut block = [0.0_f32; 256];
        let mut iterations = 0_usize;
        while clock.time() < 35.0 {
            iterations += 1;
            assert!(iterations < 20_000, "playback loop did not terminate");
            worker.tick();
            for chunk in 0..4_usize {
                let start = chunk as f64 * 10.0;
                let end = ((chunk + 1) as f64 * 10.0).min(35.0);
                let key = decode_key("mic", start, end);
                if mic_slots.len() == chunk
                    && let Some(slot) = worker.buffer_slots.get(&key)
                {
                    mic_slots.push(*slot);
                }
            }
            mixer.process(&mut block);
            samples.extend_from_slice(&block);
        }

        // Consecutive mic chunks overlap in the mixer (one playing, one preloaded), so each
        // pair must live in different slots.
        assert_eq!(
            mic_slots.len(),
            4,
            "every mic chunk was decoded: {mic_slots:?}"
        );
        for pair in mic_slots.windows(2) {
            assert_ne!(
                pair[0], pair[1],
                "consecutive mic chunks share a buffer slot: {mic_slots:?}"
            );
        }

        let window = 800_usize; // 100 ms at 8 kHz
        let mut checked = 0_usize;
        for chunk in samples.chunks(window) {
            if chunk.len() < window {
                break;
            }
            let window_start = checked as f64 * window as f64 / 8_000.0;
            let window_end = window_start + window as f64 / 8_000.0;
            let overlaps_sfx = click_times()
                .iter()
                .any(|start| *start < window_end - 0.001 && *start + 0.07 > window_start + 0.001)
                || typing_beds().iter().any(|(start, _)| {
                    *start < window_end - 0.001 && *start + 0.8 > window_start + 0.001
                });
            if !overlaps_sfx {
                let mean = chunk.iter().map(|sample| sample.abs()).sum::<f32>() / window as f32;
                assert!(
                    (mean - 0.75).abs() < 0.05,
                    "silent mic gap at {window_start:.2}s: mean amplitude {mean}"
                );
            }
            checked += 1;
        }
        assert!(
            checked >= 340,
            "expected ~35 s of audio, got {checked} windows"
        );

        // Every click and typing bed must still be audible (no evicted/stale SFX buffers).
        let mean_between = |from: f64, to: f64| -> f32 {
            let lo = (from * 8_000.0) as usize;
            let hi = ((to * 8_000.0) as usize).min(samples.len());
            assert!(hi > lo, "window {from}..{to} outside rendered audio");
            samples[lo..hi].iter().map(|s| s.abs()).sum::<f32>() / (hi - lo) as f32
        };
        for start in click_times() {
            let mean = mean_between(start + 0.015, start + 0.055);
            assert!(
                mean > 1.2,
                "click at {start:.2}s silent or wrong buffer: {mean}"
            );
        }
        for (start, _) in typing_beds() {
            let mean = mean_between(start + 0.1, start + 0.7);
            assert!(mean > 0.95, "typing bed at {start:.2}s silent: {mean}");
        }
    }

    /// Regression: clicks sharing one decoded buffer must extend that slot's lifetime to the
    /// last click referencing it. Before the fix the shared slot kept the first click's end,
    /// so the allocator handed it to a later chunk while later clicks were still pending.
    #[test]
    fn shared_click_slot_lifetime_covers_the_last_click() {
        let mut project = Project::blank(ProjectId::from("project"), "Project");
        project.tracks = vec![audio_track(
            "sfx-track",
            vec![
                audio_clip("click-a", "sfx-click", 1.0, 0.07, 0.0),
                audio_clip("click-b", "sfx-click", 9.0, 0.07, 0.0),
            ],
        )];
        let (_clock, _mixer, mut worker, _control) = headless_worker(project, 256);
        worker.begin(0.0);

        // Both clicks decode the identical source range: exactly one shared slot must exist
        // (their computed `source_end` differs by ulps, so the cache key is quantised), and
        // its lifetime must cover the later click.
        let click_keys: Vec<_> = worker
            .buffer_slots
            .keys()
            .filter(|key| key.0 == "sfx-click")
            .collect();
        assert_eq!(
            click_keys.len(),
            1,
            "identical click ranges did not share one slot: {:?}",
            worker.buffer_slots
        );
        let slot = worker.buffer_slots[click_keys[0]];
        assert!(
            worker.slot_end[usize::from(slot)] >= 9.07 - 1e-9,
            "shared click slot {slot} expires at {} but a click plays at 9.0",
            worker.slot_end[usize::from(slot)]
        );
    }

    /// Regression: a full command ring must apply backpressure, not drop the command. A chunk
    /// burst (many SFX segments decoded between two audio blocks) used to overflow the ring
    /// and silently lose `LoadBuffer`/`AddSegment` commands for the whole chunk.
    #[test]
    fn push_command_retries_until_the_mixer_drains() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let project = Project::blank(ProjectId::from("project"), "Project");
        let (_clock, mixer, mut worker, _control) = headless_worker(project, 4);
        // Fill the ring completely.
        while worker
            .commands
            .push(MixerCommand::RetireBefore(0.0))
            .is_ok()
        {}

        let stop = Arc::new(AtomicBool::new(false));
        let pump_stop = Arc::clone(&stop);
        let pump = thread::spawn(move || {
            let mut mixer = mixer;
            let mut block = [0.0_f32; 16];
            while !pump_stop.load(Ordering::Relaxed) {
                mixer.process(&mut block);
            }
            mixer
        });

        let segment = MixerSegment {
            id: 42,
            start: 0.0,
            end: 1.0,
            source_in: 0.0,
            buffer: u16::MAX,
            ..MixerSegment::default()
        };
        assert!(
            worker.push_command(MixerCommand::AddSegment(segment)),
            "segment was dropped instead of waiting for ring space"
        );

        stop.store(true, Ordering::Relaxed);
        let mut mixer = pump.join().expect("pump thread did not panic");
        let mut block = [0.0_f32; 16];
        mixer.process(&mut block);
        assert_eq!(mixer.segment_count(), 1);
    }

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
