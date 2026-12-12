//! Recording file writers: fragmented MP4 for video and float WAV for audio.
//!
//! Video is muxed as ISO BMFF with one fragment per second (and on every keyframe). The file is
//! written to `<name>.part` and renamed only when finalised, so an interrupted take never leaves a
//! half-written MP4 in the library. Samples are AVCC length-prefixed H.264 payloads produced by the
//! platform encoder; `extradata` is the `avcC` payload (SPS/PPS), exactly as a hardware encoder
//! exposes it.

use crate::CaptureError;
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Pending bytes that mean the storage writer is falling behind. Default 8 MiB.
pub const DEFAULT_HIGH_WATER_BYTES: u64 = 8 * 1024 * 1024;

/// Pure accounting for the write queue.
///
/// Encoders have no backpressure API, so the session keeps every chunk on one serial queue and
/// reports the moment storage falls behind; the warning is shown once per congestion episode.
#[derive(Clone, Debug)]
pub struct ChunkBacklog {
    pending: u64,
    chunks: u64,
    high: bool,
    high_water_bytes: u64,
}

impl ChunkBacklog {
    /// Creates a backlog monitor with the default 8 MiB high-water mark.
    #[must_use]
    pub fn new() -> Self {
        Self::with_high_water(DEFAULT_HIGH_WATER_BYTES)
    }

    /// Creates a backlog monitor with a custom high-water mark.
    #[must_use]
    pub fn with_high_water(high_water_bytes: u64) -> Self {
        Self {
            pending: 0,
            chunks: 0,
            high: false,
            high_water_bytes: high_water_bytes.max(1),
        }
    }

    /// Records a queued chunk; returns `true` exactly once per congestion episode.
    pub fn enqueue(&mut self, bytes: u64) -> bool {
        self.pending = self.pending.saturating_add(bytes);
        self.chunks = self.chunks.saturating_add(1);
        if self.high || self.pending < self.high_water_bytes {
            return false;
        }
        self.high = true;
        true
    }

    /// Records a written chunk; returns `true` when a congested queue has drained.
    pub fn settle(&mut self, bytes: u64) -> bool {
        self.pending = self.pending.saturating_sub(bytes);
        self.chunks = self.chunks.saturating_sub(1);
        if !self.high || self.pending > 0 {
            return false;
        }
        self.high = false;
        true
    }

    /// Bytes queued but not yet on disk.
    #[must_use]
    pub fn pending_bytes(&self) -> u64 {
        self.pending
    }

    /// Chunks queued but not yet on disk.
    #[must_use]
    pub fn pending_chunks(&self) -> u64 {
        self.chunks
    }

    /// `true` while the queue is congested.
    #[must_use]
    pub fn congested(&self) -> bool {
        self.high
    }

    /// Clears all accounting.
    pub fn reset(&mut self) {
        self.pending = 0;
        self.chunks = 0;
        self.high = false;
    }
}

impl Default for ChunkBacklog {
    fn default() -> Self {
        Self::new()
    }
}

/// One encoded video sample in presentation order.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct EncodedSample {
    /// Active-timeline seconds since the take started.
    pub timestamp: f64,
    /// Sample duration in seconds; zero falls back to one frame at the stream rate.
    pub duration: f64,
    /// `true` when this sample starts a decodable group.
    pub keyframe: bool,
    /// AVCC length-prefixed H.264 payload.
    pub data: Vec<u8>,
}

/// How many leading silent frames align an audio file to the shared take start.
///
/// Audio sources (mic, system loopback) open after the take clock starts, so their first chunk
/// carries a positive take-relative timestamp. Padding that much silence puts the waveform on
/// the same timeline as the video instead of shifting it early by the device-open latency.
#[must_use]
pub(crate) fn leading_silence_frames(first_timestamp: f64, sample_rate: u32) -> u64 {
    if !first_timestamp.is_finite() || first_timestamp <= 0.0 || sample_rate == 0 {
        return 0;
    }
    (first_timestamp.min(3600.0) * f64::from(sample_rate)).round() as u64
}

/// Shortest sample duration written to the MP4: a duplicated or jittered timestamp must
/// never collapse a frame to zero length (which would shift every later PTS early).
pub const MIN_SAMPLE_DURATION_SECS: f64 = 0.001;

/// Longest sample duration written to the MP4: one glitched timestamp (a queue underflow
/// stamped at `0.0`, a clock hiccup) must not stretch a single frame across the rest of
/// the take. Real frame gaps at any sane capture rate are far below this.
pub const MAX_SAMPLE_DURATION_SECS: f64 = 5.0;

/// Clamps a candidate sample duration into the writable range.
#[must_use]
pub(crate) fn clamp_sample_duration(duration: f64) -> f64 {
    duration.clamp(MIN_SAMPLE_DURATION_SECS, MAX_SAMPLE_DURATION_SECS)
}

/// The encoder-supplied duration when usable, else the stream's nominal frame duration.
fn nominal_duration(duration: f64, fallback: f64) -> f64 {
    let candidate = if duration.is_finite() && duration > 0.0 {
        duration
    } else {
        fallback
    };
    if candidate.is_finite() && candidate > 0.0 {
        clamp_sample_duration(candidate)
    } else {
        MIN_SAMPLE_DURATION_SECS
    }
}

/// Duration for a held frame: the gap to its successor clamped to
/// [`MIN_SAMPLE_DURATION_SECS`]..=[`MAX_SAMPLE_DURATION_SECS`], falling back to the nominal
/// duration for non-finite or non-increasing timestamps.
///
/// This is the VFR rule that keeps a 15 fps screen stream and a 30 fps webcam stream locked
/// to the same wall-clock span even when the configured target is 60 fps: the gap *is* the
/// duration, never the constant `1 / frame_rate`.
#[must_use]
pub fn sample_duration_from_gap(previous_ts: f64, next_ts: f64, nominal: f64) -> f64 {
    if previous_ts.is_finite() && next_ts.is_finite() {
        let delta = next_ts - previous_ts;
        if delta.is_finite() && delta > 0.0 {
            return clamp_sample_duration(delta);
        }
    }
    nominal_duration(nominal, MIN_SAMPLE_DURATION_SECS)
}

/// Silence frames to insert before a chunk that arrives after a gap of more than one block.
///
/// `expected_next` is where the previous chunk ended on the file timeline. A gap within one
/// block is callback jitter and is absorbed; anything larger means blocks were dropped, and
/// writing the chunk straight away would permanently shift the rest of the track early.
#[must_use]
pub(crate) fn gap_silence_frames(
    expected_next: f64,
    timestamp: f64,
    last_block_frames: u64,
    sample_rate: u32,
) -> u64 {
    if !expected_next.is_finite()
        || !timestamp.is_finite()
        || sample_rate == 0
        || timestamp <= expected_next
    {
        return 0;
    }
    let gap = timestamp - expected_next;
    let block = if last_block_frames > 0 {
        last_block_frames as f64 / f64::from(sample_rate)
    } else {
        0.0
    };
    if gap <= block {
        return 0;
    }
    (gap.min(3600.0) * f64::from(sample_rate)).round() as u64
}

/// What the platform encoder says about one video track.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct VideoSpec {
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    /// `avcC` payload: configurationVersion, profile, compat, level, lengthSize, SPS and PPS.
    pub extradata: Vec<u8>,
}

impl VideoSpec {
    /// Creates a spec after validating the shape and codec configuration.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when the size is zero, the frame rate is not positive or the
    /// `avcC` payload is unusable.
    pub fn new(
        width: u32,
        height: u32,
        frame_rate: f64,
        extradata: Vec<u8>,
    ) -> Result<Self, CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::Start {
                message: "the video encoder reported an empty frame size.".to_owned(),
            });
        }
        if !frame_rate.is_finite() || frame_rate <= 0.0 {
            return Err(CaptureError::Start {
                message: "the video encoder reported an invalid frame rate.".to_owned(),
            });
        }
        if extradata.len() < 7 || extradata.first() != Some(&1) {
            return Err(CaptureError::Start {
                message: "the video encoder did not provide an H.264 codec configuration."
                    .to_owned(),
            });
        }
        Ok(Self {
            width,
            height,
            frame_rate,
            extradata,
        })
    }

    fn frame_duration(&self) -> f64 {
        1.0 / self.frame_rate
    }
}

/// A file that finished writing.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct WrittenAsset {
    pub file_name: String,
    pub bytes: u64,
    pub duration: f64,
    /// Take-relative timestamp of the first sample. Video files start at content time zero, so
    /// a source that delivered its first frame late (webcam warm-up) reports the delay here and
    /// placement shifts the clip by it; audio files pad the delay as leading silence instead
    /// and report zero.
    pub start_offset: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

const MOVIE_TIMESCALE: u32 = 1000;
const VIDEO_TIMESCALE: u32 = 90_000;

/// A fragmented MP4 writer for one H.264 track.
pub struct Mp4AssetWriter {
    part_path: PathBuf,
    final_path: PathBuf,
    file_name: String,
    writer: BufWriter<File>,
    spec: VideoSpec,
    pending: Vec<EncodedSample>,
    pending_seconds: f64,
    sequence: u32,
    next_decode_time: u64,
    /// One-frame lookahead: the previous sample is held until the next one arrives, so its
    /// duration is exactly `ts[i] - ts[i-1]` and its stamped PTS lands on `ts[i-1] - ts[0]`.
    /// Assigning the gap to the *arriving* frame (the old behaviour) played every frame early
    /// by one gap — ~82 ms for webcams and up to hundreds of ms after a static screen gap.
    held: Option<EncodedSample>,
    /// Duration most recently assigned to a held sample; the final held frame reuses it on flush.
    last_gap: Option<f64>,
    /// Whether any sample has been seen yet (the first one only may set `first_timestamp`).
    seen_first: bool,
    /// Take-relative timestamp of the first queued sample: how long after the shared take start
    /// this source actually began delivering frames.
    first_timestamp: Option<f64>,
    bytes_written: u64,
    finished: bool,
}

impl Mp4AssetWriter {
    /// Creates `<media_dir>/<file_name>` and writes the `ftyp` + `moov` initialisation segment.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Write`] when the folder or file cannot be created or the initial
    /// boxes cannot be written.
    pub fn create(
        media_dir: &Path,
        file_name: &str,
        spec: VideoSpec,
    ) -> Result<Self, CaptureError> {
        let file_name = validated_file_name(file_name)?;
        fs::create_dir_all(media_dir).map_err(|error| CaptureError::Write {
            message: format!(
                "the recording folder {} could not be created: {error}",
                media_dir.display()
            ),
        })?;
        let final_path = media_dir.join(&file_name);
        let part_path = media_dir.join(format!("{file_name}.part"));
        let file = File::create(&part_path).map_err(|error| CaptureError::Write {
            message: format!(
                "the recording file {} could not be created: {error}",
                part_path.display()
            ),
        })?;
        let mut writer = BufWriter::new(file);
        let mut written = 0_u64;
        let mut initial = Vec::new();
        initial.extend_from_slice(&ftyp());
        initial.extend_from_slice(&moov(&spec));
        writer
            .write_all(&initial)
            .map_err(|error| write_error(&part_path, &error))?;
        written += initial.len() as u64;
        Ok(Self {
            part_path,
            final_path,
            file_name,
            writer,
            spec,
            pending: Vec::new(),
            pending_seconds: 0.0,
            sequence: 1,
            next_decode_time: 0,
            held: None,
            last_gap: None,
            seen_first: false,
            first_timestamp: None,
            bytes_written: written,
            finished: false,
        })
    }

    /// Queues one encoded sample, flushing a fragment at one second or before a keyframe.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Write`] when the fragment cannot be written.
    pub fn write(&mut self, sample: EncodedSample) -> Result<(), CaptureError> {
        if self.finished {
            return Err(CaptureError::Write {
                message: "the video file was already finalised.".to_owned(),
            });
        }
        if !self.seen_first {
            self.seen_first = true;
            if sample.timestamp.is_finite() && sample.timestamp > 0.0 {
                self.first_timestamp = Some(sample.timestamp);
            }
        }
        // Emit the held frame now that its successor's timestamp fixes its duration. This is
        // the lookahead that keeps every PTS exact: frame `i-1` gets `ts[i] - ts[i-1]`, so a
        // compositor that delivers 48 of 60 frames stretches held frames instead of shortening
        // the take and desyncing it from audio.
        if let Some(mut previous) = self.held.take() {
            let nominal = nominal_duration(previous.duration, self.spec.frame_duration());
            let duration = sample_duration_from_gap(previous.timestamp, sample.timestamp, nominal);
            previous.duration = duration;
            self.last_gap = Some(duration);
            self.pending_seconds += duration;
            self.pending.push(previous);
            if self.pending_seconds >= 1.0 {
                self.flush_fragment()?;
            }
        }
        if sample.keyframe && self.pending_seconds >= 0.5 {
            self.flush_fragment()?;
        }
        self.held = Some(sample);
        Ok(())
    }

    /// Flushes the last fragment, syncs the file and renames it into place.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Write`] when the last fragment or the rename fails.
    pub fn finish(mut self) -> Result<WrittenAsset, CaptureError> {
        // The final held frame has no successor: it keeps the last observed gap (or its
        // nominal duration when it is the only frame), so the track ends one cadence after
        // the last frame instead of collapsing to zero length.
        if let Some(mut last) = self.held.take() {
            let nominal = nominal_duration(last.duration, self.spec.frame_duration());
            last.duration = self.last_gap.unwrap_or(nominal);
            self.pending_seconds += last.duration;
            self.pending.push(last);
        }
        self.flush_fragment()?;
        self.writer
            .flush()
            .map_err(|error| write_error(&self.part_path, &error))?;
        let file = self
            .writer
            .into_inner()
            .map_err(|error| CaptureError::Write {
                message: format!("the recording file could not be closed: {}", error.error()),
            })?;
        file.sync_all()
            .map_err(|error| write_error(&self.part_path, &error))?;
        drop(file);
        fs::rename(&self.part_path, &self.final_path).map_err(|error| CaptureError::Write {
            message: format!(
                "the recording file {} could not be finalised: {error}",
                self.final_path.display()
            ),
        })?;
        self.finished = true;
        let duration = self.next_decode_time as f64 / f64::from(VIDEO_TIMESCALE);
        Ok(WrittenAsset {
            file_name: self.file_name,
            bytes: self.bytes_written,
            duration,
            start_offset: self.first_timestamp.unwrap_or(0.0),
            width: Some(self.spec.width),
            height: Some(self.spec.height),
        })
    }

    /// Removes the partial file; the caller returns to idle.
    pub fn abort(&mut self) {
        self.pending.clear();
        self.held = None;
        let _ = fs::remove_file(&self.part_path);
        let _ = fs::remove_file(&self.final_path);
    }

    /// Bytes written so far, including the initialisation segment.
    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    fn flush_fragment(&mut self) -> Result<(), CaptureError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let samples = std::mem::take(&mut self.pending);
        self.pending_seconds = 0.0;
        let timescale = f64::from(VIDEO_TIMESCALE);
        let base = self.next_decode_time;
        let mut durations = Vec::with_capacity(samples.len());
        for sample in &samples {
            let duration = (sample.duration * timescale).round().max(1.0) as u64;
            durations.push(duration);
            self.next_decode_time = self.next_decode_time.saturating_add(duration);
        }
        let fragment = fragment(self.sequence, base, &samples, &durations);
        self.sequence = self.sequence.saturating_add(1);
        self.writer
            .write_all(&fragment)
            .map_err(|error| write_error(&self.part_path, &error))?;
        self.bytes_written += fragment.len() as u64;
        Ok(())
    }
}

fn write_error(path: &Path, error: &std::io::Error) -> CaptureError {
    CaptureError::Write {
        message: format!("could not write {}: {error}", path.display()),
    }
}

fn validated_file_name(file_name: &str) -> Result<String, CaptureError> {
    let candidate = Path::new(file_name);
    if file_name.is_empty()
        || candidate.components().count() != 1
        || file_name.contains('/')
        || file_name.contains('\\')
    {
        return Err(CaptureError::Write {
            message: "the recorder produced an invalid file name.".to_owned(),
        });
    }
    Ok(file_name.to_owned())
}

struct BoxWriter(Vec<u8>);

impl BoxWriter {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn u16(&mut self, value: u16) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn i16(&mut self, value: i16) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn i32(&mut self, value: i32) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn bytes(&mut self, value: &[u8]) {
        self.0.extend_from_slice(value);
    }

    fn zeros(&mut self, count: usize) {
        self.0.resize(self.0.len() + count, 0);
    }

    fn finish(self) -> Vec<u8> {
        self.0
    }
}

fn boxed(kind: &[u8; 4], payload: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(&payload);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, payload: Vec<u8>) -> Vec<u8> {
    let mut body = Vec::with_capacity(payload.len() + 4);
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..]);
    body.extend_from_slice(&payload);
    boxed(kind, body)
}

fn matrix(writer: &mut BoxWriter) {
    for value in [0x0001_0000_u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        writer.u32(value);
    }
}

fn ftyp() -> Vec<u8> {
    let mut body = BoxWriter::new();
    body.bytes(b"isom");
    body.u32(0x0000_0200);
    for brand in [b"isom", b"iso5", b"iso6", b"avc1", b"mp41"] {
        body.bytes(brand);
    }
    boxed(b"ftyp", body.finish())
}

fn moov(spec: &VideoSpec) -> Vec<u8> {
    let mut mvhd = BoxWriter::new();
    mvhd.u32(0); // creation time
    mvhd.u32(0); // modification time
    mvhd.u32(MOVIE_TIMESCALE);
    mvhd.u32(0); // duration: fragmented
    mvhd.u32(0x0001_0000); // rate 1.0
    mvhd.u16(0x0100); // volume 1.0
    mvhd.zeros(2);
    mvhd.zeros(8);
    matrix(&mut mvhd);
    mvhd.zeros(24);
    mvhd.u32(2); // next track id
    let mvhd = full_box(b"mvhd", 0, 0, mvhd.finish());

    let mut tkhd = BoxWriter::new();
    tkhd.u32(0);
    tkhd.u32(0);
    tkhd.u32(1); // track id
    tkhd.u32(0); // reserved
    tkhd.u32(0); // duration
    tkhd.zeros(8);
    tkhd.u16(0); // layer
    tkhd.u16(0); // alternate group
    tkhd.u16(0); // volume
    tkhd.u16(0); // reserved
    matrix(&mut tkhd);
    tkhd.u32(spec.width << 16);
    tkhd.u32(spec.height << 16);
    let tkhd = full_box(b"tkhd", 0, 3, tkhd.finish());

    let mut mdhd = BoxWriter::new();
    mdhd.u32(0);
    mdhd.u32(0);
    mdhd.u32(VIDEO_TIMESCALE);
    mdhd.u32(0);
    mdhd.u16(0x55C4); // "und"
    mdhd.u16(0);
    let mdhd = full_box(b"mdhd", 0, 0, mdhd.finish());

    let mut hdlr = BoxWriter::new();
    hdlr.u32(0); // pre_defined
    hdlr.bytes(b"vide");
    hdlr.zeros(12);
    hdlr.bytes(b"VideoHandler\0");
    let hdlr = full_box(b"hdlr", 0, 0, hdlr.finish());

    let mut vmhd = BoxWriter::new();
    vmhd.u16(0); // graphics mode
    vmhd.zeros(6); // opcolor
    let vmhd = full_box(b"vmhd", 0, 1, vmhd.finish());

    let url_box = full_box(b"url ", 0, 1, Vec::new());
    let mut dref_body = BoxWriter::new();
    dref_body.u32(1); // entry count
    dref_body.bytes(&url_box);
    let dref = full_box(b"dref", 0, 0, dref_body.finish());
    let dinf = boxed(b"dinf", dref);

    let stsd = avc1(spec);
    let mut stts = BoxWriter::new();
    stts.u32(0);
    let stts = full_box(b"stts", 0, 0, stts.finish());
    let mut stsc = BoxWriter::new();
    stsc.u32(0);
    let stsc = full_box(b"stsc", 0, 0, stsc.finish());
    let mut stsz = BoxWriter::new();
    stsz.u32(0);
    stsz.u32(0);
    let stsz = full_box(b"stsz", 0, 0, stsz.finish());
    let mut stco = BoxWriter::new();
    stco.u32(0);
    let stco = full_box(b"stco", 0, 0, stco.finish());
    let stbl = boxed(b"stbl", [stsd, stts, stsc, stsz, stco].concat());

    let mut minf_body = vmhd;
    minf_body.extend_from_slice(&dinf);
    minf_body.extend_from_slice(&stbl);
    let minf = boxed(b"minf", minf_body);

    let mdia = boxed(b"mdia", [mdhd, hdlr, minf].concat());
    let trak = boxed(b"trak", [tkhd, mdia].concat());

    let mut trex = BoxWriter::new();
    trex.u32(1);
    trex.u32(1);
    trex.u32(0);
    trex.u32(0);
    trex.u32(0);
    let trex = full_box(b"trex", 0, 0, trex.finish());
    let mvex = boxed(b"mvex", trex);

    boxed(b"moov", [mvhd, trak, mvex].concat())
}

fn avc1(spec: &VideoSpec) -> Vec<u8> {
    let mut entry = BoxWriter::new();
    entry.zeros(6);
    entry.u16(1); // data reference index
    entry.u16(0); // pre_defined
    entry.u16(0); // reserved
    entry.zeros(12); // pre_defined
    entry.u16(spec.width.min(u16::MAX as u32) as u16);
    entry.u16(spec.height.min(u16::MAX as u32) as u16);
    entry.u32(0x0048_0000); // 72 dpi horizontal
    entry.u32(0x0048_0000); // 72 dpi vertical
    entry.u32(0);
    entry.u16(1); // frame count
    let mut compressor = [0_u8; 32];
    compressor[0] = 4;
    compressor[1..5].copy_from_slice(b"ezdi");
    entry.bytes(&compressor);
    entry.u16(24); // depth
    entry.i16(-1); // pre_defined
    entry.bytes(&boxed(b"avcC", spec.extradata.clone()));
    let mut body = BoxWriter::new();
    body.u32(1);
    body.bytes(&boxed(b"avc1", entry.finish()));
    full_box(b"stsd", 0, 0, body.finish())
}

fn fragment(
    sequence: u32,
    base_decode_time: u64,
    samples: &[EncodedSample],
    durations: &[u64],
) -> Vec<u8> {
    let build = |data_offset: i32| -> Vec<u8> {
        let mut mfhd = BoxWriter::new();
        mfhd.u32(sequence);
        let mfhd = full_box(b"mfhd", 0, 0, mfhd.finish());

        let mut tfhd = BoxWriter::new();
        tfhd.u32(1); // track id
        let tfhd = full_box(b"tfhd", 0, 0x02_0000, tfhd.finish()); // default-base-is-moof

        let mut tfdt = BoxWriter::new();
        tfdt.u64(base_decode_time);
        let tfdt = full_box(b"tfdt", 1, 0, tfdt.finish());

        let mut trun = BoxWriter::new();
        trun.u32(samples.len() as u32);
        trun.i32(data_offset);
        for (sample, duration) in samples.iter().zip(durations) {
            trun.u32(*duration as u32);
            trun.u32(sample.data.len() as u32);
            trun.u32(if sample.keyframe {
                0x0200_0000
            } else {
                0x0101_0000
            });
        }
        let trun = full_box(b"trun", 0, 0x0000_0701, trun.finish());
        let traf = boxed(b"traf", [tfhd, tfdt, trun].concat());
        boxed(b"moof", [mfhd, traf].concat())
    };

    let moof = build(0);
    let data_offset = i32::try_from(moof.len() + 8).unwrap_or(0);
    let moof = build(data_offset);
    let total: usize = samples.iter().map(|sample| sample.data.len()).sum();
    let mut mdat_body = Vec::with_capacity(total);
    for sample in samples {
        mdat_body.extend_from_slice(&sample.data);
    }
    [moof, boxed(b"mdat", mdat_body)].concat()
}

/// Writes one interleaved f32 PCM track as a float WAV file.
///
/// Audio is kept lossless until the platform audio encoder lands; `mimeType` is `audio/wav`, which
/// the media engine already decodes.
pub struct WavAssetWriter {
    part_path: PathBuf,
    final_path: PathBuf,
    file_name: String,
    writer: BufWriter<File>,
    sample_rate: u32,
    channels: u16,
    frames: u64,
    data_bytes: u64,
    /// Frames in the most recent real audio block; gaps larger than this get silence.
    last_block_frames: u64,
    /// Whether a timestamped write has anchored the file to the take timeline yet.
    saw_timestamped: bool,
    finished: bool,
}

impl WavAssetWriter {
    /// Creates `<media_dir>/<file_name>` and writes a placeholder header.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Write`] when the folder or file cannot be created.
    pub fn create(
        media_dir: &Path,
        file_name: &str,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, CaptureError> {
        if sample_rate == 0 || channels == 0 {
            return Err(CaptureError::Start {
                message: "the microphone reported an invalid format.".to_owned(),
            });
        }
        let file_name = validated_file_name(file_name)?;
        fs::create_dir_all(media_dir).map_err(|error| CaptureError::Write {
            message: format!(
                "the recording folder {} could not be created: {error}",
                media_dir.display()
            ),
        })?;
        let final_path = media_dir.join(&file_name);
        let part_path = media_dir.join(format!("{file_name}.part"));
        let file = File::create(&part_path).map_err(|error| CaptureError::Write {
            message: format!(
                "the audio file {} could not be created: {error}",
                part_path.display()
            ),
        })?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(&wav_header(sample_rate, channels, 0))
            .map_err(|error| write_error(&part_path, &error))?;
        Ok(Self {
            part_path,
            final_path,
            file_name,
            writer,
            sample_rate,
            channels,
            frames: 0,
            data_bytes: 0,
            last_block_frames: 0,
            saw_timestamped: false,
            finished: false,
        })
    }

    /// Appends interleaved f32 samples.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Write`] when the samples cannot be written.
    pub fn write(&mut self, samples: &[f32]) -> Result<(), CaptureError> {
        if self.finished {
            return Err(CaptureError::Write {
                message: "the audio file was already finalised.".to_owned(),
            });
        }
        let frames = (samples.len() / usize::from(self.channels)) as u64;
        self.write_raw(samples)?;
        if frames > 0 {
            self.last_block_frames = frames;
        }
        Ok(())
    }

    /// Appends one timestamped block, inserting silence wherever the take timeline has a hole.
    ///
    /// The first timestamped block pads the device-open delay as leading silence; later blocks
    /// that land more than one block after the previous one ended pad the dropped span as
    /// silence instead of compressing it away (which shifted the rest of the track early).
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Write`] when the samples cannot be written.
    pub fn write_at(&mut self, timestamp: f64, samples: &[f32]) -> Result<(), CaptureError> {
        if self.finished {
            return Err(CaptureError::Write {
                message: "the audio file was already finalised.".to_owned(),
            });
        }
        if timestamp.is_finite() {
            let silence_frames = if !self.saw_timestamped {
                leading_silence_frames(timestamp, self.sample_rate)
            } else {
                let expected_next = self.frames as f64 / f64::from(self.sample_rate);
                gap_silence_frames(
                    expected_next,
                    timestamp,
                    self.last_block_frames,
                    self.sample_rate,
                )
            };
            self.saw_timestamped = true;
            if silence_frames > 0 {
                let silence = vec![
                    0.0_f32;
                    (silence_frames as usize)
                        .saturating_mul(usize::from(self.channels))
                ];
                self.write_raw(&silence)?;
            }
        }
        self.write(samples)
    }

    fn write_raw(&mut self, samples: &[f32]) -> Result<(), CaptureError> {
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.writer
            .write_all(&bytes)
            .map_err(|error| write_error(&self.part_path, &error))?;
        self.data_bytes += bytes.len() as u64;
        self.frames += (samples.len() / usize::from(self.channels)) as u64;
        Ok(())
    }

    /// Patches the header with the real sizes and renames the file into place.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Write`] when the header or the rename fails.
    pub fn finish(mut self) -> Result<WrittenAsset, CaptureError> {
        self.writer
            .flush()
            .map_err(|error| write_error(&self.part_path, &error))?;
        self.writer
            .seek(SeekFrom::Start(0))
            .map_err(|error| write_error(&self.part_path, &error))?;
        self.writer
            .write_all(&wav_header(
                self.sample_rate,
                self.channels,
                self.data_bytes,
            ))
            .map_err(|error| write_error(&self.part_path, &error))?;
        self.writer
            .flush()
            .map_err(|error| write_error(&self.part_path, &error))?;
        let file = self
            .writer
            .into_inner()
            .map_err(|error| CaptureError::Write {
                message: format!("the audio file could not be closed: {}", error.error()),
            })?;
        file.sync_all()
            .map_err(|error| write_error(&self.part_path, &error))?;
        drop(file);
        fs::rename(&self.part_path, &self.final_path).map_err(|error| CaptureError::Write {
            message: format!(
                "the audio file {} could not be finalised: {error}",
                self.final_path.display()
            ),
        })?;
        self.finished = true;
        Ok(WrittenAsset {
            file_name: self.file_name,
            bytes: 44 + self.data_bytes,
            duration: self.frames as f64 / f64::from(self.sample_rate),
            // The writer already padded the device-open delay as leading silence, so the file
            // itself is aligned to the take start.
            start_offset: 0.0,
            width: None,
            height: None,
        })
    }

    /// Removes the partial file.
    pub fn abort(&mut self) {
        let _ = fs::remove_file(&self.part_path);
        let _ = fs::remove_file(&self.final_path);
    }
}

fn wav_header(sample_rate: u32, channels: u16, data_bytes: u64) -> Vec<u8> {
    let data_size = u32::try_from(data_bytes.min(u64::from(u32::MAX - 44))).unwrap_or(0);
    let block_align = u32::from(channels) * 4;
    let byte_rate = sample_rate * block_align;
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_size).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&3_u16.to_le_bytes()); // IEEE float
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&(block_align as u16).to_le_bytes());
    out.extend_from_slice(&32_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("ezdit-capture-{label}-{stamp}"));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn spec() -> VideoSpec {
        // Minimal avcC: version 1, baseline profile, no SPS/PPS. Enough to exercise the muxer.
        VideoSpec::new(
            320,
            180,
            30.0,
            vec![1, 0x42, 0x00, 0x1E, 0xFF, 0xE1, 0x00, 0x00],
        )
        .expect("spec")
    }

    fn sample(index: u32) -> EncodedSample {
        EncodedSample {
            timestamp: f64::from(index) / 30.0,
            duration: 1.0 / 30.0,
            keyframe: index.is_multiple_of(30),
            data: vec![
                0,
                0,
                0,
                4,
                0x65,
                0x88,
                0x84,
                u8::try_from(index % 255).unwrap_or(0),
            ],
        }
    }

    fn top_level_boxes(bytes: &[u8]) -> Vec<[u8; 4]> {
        let mut boxes = Vec::new();
        let mut offset = 0;
        while offset + 8 <= bytes.len() {
            let size = u32::from_be_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ]) as usize;
            let mut kind = [0_u8; 4];
            kind.copy_from_slice(&bytes[offset + 4..offset + 8]);
            boxes.push(kind);
            if size < 8 {
                break;
            }
            offset += size;
        }
        boxes
    }

    #[test]
    fn backlog_reports_one_warning_per_episode() {
        let mut backlog = ChunkBacklog::with_high_water(10);
        assert!(!backlog.enqueue(4));
        assert!(!backlog.enqueue(4));
        assert!(backlog.enqueue(4));
        assert!(backlog.congested());
        assert!(!backlog.enqueue(4));
        assert!(!backlog.settle(4));
        assert!(backlog.settle(12));
        assert!(!backlog.congested());
        assert_eq!(backlog.pending_bytes(), 0);
        assert_eq!(backlog.pending_chunks(), 2);
        let _ = backlog.settle(0);
        let _ = backlog.settle(0);
        backlog.reset();
    }

    #[test]
    fn mp4_has_initialisation_and_media_fragments() {
        let dir = temp_dir("mp4");
        let mut writer = Mp4AssetWriter::create(&dir, "take-screen.mp4", spec()).expect("writer");
        for index in 0..40 {
            writer.write(sample(index)).expect("sample");
        }
        let asset = writer.finish().expect("finish");
        assert_eq!(asset.file_name, "take-screen.mp4");
        assert!(asset.bytes > 0);
        assert!(asset.duration > 1.0);
        assert_eq!(asset.width, Some(320));
        let bytes = fs::read(dir.join("take-screen.mp4")).expect("read file");
        assert_eq!(bytes.len() as u64, asset.bytes);
        let boxes = top_level_boxes(&bytes);
        assert_eq!(&boxes[0], b"ftyp");
        assert_eq!(&boxes[1], b"moov");
        assert!(boxes.iter().any(|kind| kind == b"moof"));
        assert!(boxes.iter().any(|kind| kind == b"mdat"));
        assert!(!boxes.iter().any(|kind| kind == b"free"));
        let _ = fs::remove_dir_all(dir);
    }

    /// Per-sample durations from every `trun` box, in `VIDEO_TIMESCALE` units.
    fn trun_durations(bytes: &[u8]) -> Vec<u64> {
        let mut durations = Vec::new();
        let mut at = 0;
        while at + 16 <= bytes.len() {
            if &bytes[at..at + 4] == b"trun" {
                let count = u32::from_be_bytes([
                    bytes[at + 8],
                    bytes[at + 9],
                    bytes[at + 10],
                    bytes[at + 11],
                ]) as usize;
                for index in 0..count {
                    let entry = at + 16 + index * 12;
                    if entry + 4 > bytes.len() {
                        break;
                    }
                    durations.push(u64::from(u32::from_be_bytes([
                        bytes[entry],
                        bytes[entry + 1],
                        bytes[entry + 2],
                        bytes[entry + 3],
                    ])));
                }
                at += 16 + count * 12;
            } else {
                at += 1;
            }
        }
        durations
    }

    #[test]
    fn per_frame_pts_match_capture_timestamps_exactly() {
        // Regression: the gap to a frame used to be assigned *to that frame*, so with input
        // [0.0, 0.5, 1.0] the muxed PTS were [0, 1/30, 0.5167] — every frame early, the last
        // by almost half a second. The lookahead must stamp [0.0, 0.5, 1.0] exactly.
        let dir = temp_dir("pts-exact");
        let mut writer = Mp4AssetWriter::create(&dir, "take-screen.mp4", spec()).expect("writer");
        for timestamp in [0.0, 0.5, 1.0] {
            writer
                .write(EncodedSample {
                    timestamp,
                    duration: 1.0 / 30.0,
                    keyframe: timestamp == 0.0,
                    data: vec![0, 0, 0, 2, 0x65, 0x01],
                })
                .expect("sample");
        }
        let _ = writer.finish().expect("finish");
        let bytes = fs::read(dir.join("take-screen.mp4")).expect("read file");
        let durations = trun_durations(&bytes);
        // 0.5 s at 90 kHz twice; the final held frame reuses the last gap as its tail.
        assert_eq!(
            durations,
            vec![45_000, 45_000, 45_000],
            "per-frame durations"
        );
        let pts: Vec<f64> = durations
            .iter()
            .scan(0.0_f64, |clock, duration| {
                let now = *clock;
                *clock += *duration as f64 / 90_000.0;
                Some(now)
            })
            .collect();
        for (actual, expected) in pts.iter().zip([0.0, 0.5, 1.0]) {
            assert!(
                (actual - expected).abs() < 1e-9,
                "PTS {actual} != {expected}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    fn spec_at(frame_rate: f64) -> VideoSpec {
        VideoSpec::new(
            320,
            180,
            frame_rate,
            vec![1, 0x42, 0x00, 0x1E, 0xFF, 0xE1, 0x00, 0x00],
        )
        .expect("spec")
    }

    /// Regression for the field desync (`webcam.mp4` 97.06 s vs `screen.mp4` 88.06 s on one
    /// take): with a 60 fps configured target, a 30 fps webcam stream and a ~15 fps VFR screen
    /// stream must both mux to the real 10 s wall-clock span. The encoder stamps a constant
    /// `1/60` duration on every sample (as `FfmpegEncoder` does); the writer must ignore it
    /// and derive each duration from consecutive capture timestamps.
    #[test]
    fn vfr_streams_at_60fps_target_both_span_the_wall_clock() {
        let run = |label: &str, timestamps: &[f64]| {
            let dir = temp_dir(label);
            let mut writer =
                Mp4AssetWriter::create(&dir, "take.mp4", spec_at(60.0)).expect("writer");
            for (index, timestamp) in timestamps.iter().enumerate() {
                writer
                    .write(EncodedSample {
                        timestamp: *timestamp,
                        duration: 1.0 / 60.0,
                        keyframe: index == 0,
                        data: vec![0, 0, 0, 2, 0x65, 0x01],
                    })
                    .expect("sample");
            }
            let asset = writer.finish().expect("finish");
            let _ = fs::remove_dir_all(&dir);
            asset.duration
        };

        // 30 fps webcam over exactly 10 s (301 frames including both endpoints).
        let webcam: Vec<f64> = (0..=300).map(|index| index as f64 / 30.0).collect();
        let webcam_duration = run("vfr-webcam", &webcam);
        assert!(
            (webcam_duration - 10.0).abs() <= 0.15,
            "30 fps webcam span {webcam_duration} must match the 10 s wall clock"
        );

        // ~15 fps VFR screen (irregular gaps, static stretches) over the same 10 s.
        let mut screen: Vec<f64> = vec![0.0];
        let mut now = 0.0_f64;
        let mut step = 0;
        while now < 10.0 {
            let gap = [0.061, 0.074, 0.052, 0.09, 0.066][step % 5];
            now = (now + gap).min(10.0);
            screen.push(now);
            step += 1;
        }
        let screen_duration = run("vfr-screen", &screen);
        assert!(
            (screen_duration - 10.0).abs() <= 0.15,
            "15 fps screen span {screen_duration} must match the 10 s wall clock"
        );
        assert!(
            (webcam_duration - screen_duration).abs() <= 0.15,
            "webcam {webcam_duration} and screen {screen_duration} must stay in sync"
        );
    }

    #[test]
    fn a_glitched_timestamp_cannot_stretch_one_frame_across_the_take() {
        // One bogus jump (20 s) must clamp to MAX_SAMPLE_DURATION_SECS instead of inflating
        // the track duration, and a duplicated/backwards timestamp falls back to nominal.
        let dir = temp_dir("gap-clamp");
        let mut writer = Mp4AssetWriter::create(&dir, "take.mp4", spec_at(60.0)).expect("writer");
        for timestamp in [0.0, 0.1, 20.0] {
            writer
                .write(EncodedSample {
                    timestamp,
                    duration: 1.0 / 60.0,
                    keyframe: timestamp == 0.0,
                    data: vec![0, 0, 0, 2, 0x65, 0x01],
                })
                .expect("sample");
        }
        let asset = writer.finish().expect("finish");
        let bytes = fs::read(dir.join("take.mp4")).expect("read file");
        let durations = trun_durations(&bytes);
        assert_eq!(
            durations,
            vec![
                (0.1 * 90_000.0) as u64,
                (MAX_SAMPLE_DURATION_SECS * 90_000.0) as u64,
                (MAX_SAMPLE_DURATION_SECS * 90_000.0) as u64,
            ],
            "gaps clamp to the 5 s ceiling"
        );
        assert!(
            asset.duration < 10.2,
            "duration {} must not be 20 s",
            asset.duration
        );
        let _ = fs::remove_dir_all(dir);

        assert!((sample_duration_from_gap(1.0, 1.0, 1.0 / 60.0) - 1.0 / 60.0).abs() < 1e-12);
        assert!((sample_duration_from_gap(2.0, 1.0, 1.0 / 60.0) - 1.0 / 60.0).abs() < 1e-12);
        assert!(
            (sample_duration_from_gap(0.0, 0.000_1, 1.0 / 60.0) - MIN_SAMPLE_DURATION_SECS).abs()
                < 1e-12
        );
    }

    #[test]
    fn wav_inserts_silence_for_a_mid_take_gap() {
        let dir = temp_dir("wav-gap");
        let mut writer = WavAssetWriter::create(&dir, "take-mic.wav", 48_000, 1).expect("writer");
        writer.write_at(0.0, &[0.5_f32; 480]).expect("first block");
        // Second block lands 0.5 s into the take: the 0.49 s hole must become silence, not
        // be compressed away (which would shift this block to t=0.01).
        writer
            .write_at(0.5, &[0.25_f32; 480])
            .expect("second block");
        let asset = writer.finish().expect("finish");
        assert!(
            (asset.duration - 0.51).abs() < 1e-9,
            "duration {}",
            asset.duration
        );
        let bytes = fs::read(dir.join("take-mic.wav")).expect("read");
        let sample_at = |frame: usize| {
            let offset = 44 + frame * 4;
            f32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ])
        };
        assert_eq!(sample_at(0), 0.5);
        assert_eq!(sample_at(479), 0.5);
        assert_eq!(sample_at(480), 0.0, "gap starts with silence");
        assert_eq!(sample_at(23_999), 0.0, "gap stays silent until t=0.5");
        assert_eq!(
            sample_at(24_000),
            0.25,
            "second block sits at its timestamp"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn wav_absorbs_sub_block_jitter_without_silence() {
        let dir = temp_dir("wav-jitter");
        let mut writer = WavAssetWriter::create(&dir, "take-mic.wav", 48_000, 1).expect("writer");
        writer.write_at(0.0, &[0.5_f32; 480]).expect("first block");
        writer
            .write_at(0.011, &[0.25_f32; 480])
            .expect("second block");
        let asset = writer.finish().expect("finish");
        assert!(
            (asset.duration - 960.0 / 48_000.0).abs() < 1e-12,
            "no silence for a 1 ms jitter, got {}",
            asset.duration
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn decode_times_follow_capture_timestamps_when_frames_are_dropped() {
        let dir = temp_dir("pts");
        let mut writer = Mp4AssetWriter::create(&dir, "take-screen.mp4", spec()).expect("writer");
        for timestamp in [0.0, 0.5, 1.0] {
            writer
                .write(EncodedSample {
                    timestamp,
                    duration: 1.0 / 30.0,
                    keyframe: timestamp == 0.0,
                    data: vec![0, 0, 0, 2, 0x65, 0x01],
                })
                .expect("sample");
        }
        let asset = writer.finish().expect("finish");
        assert!(
            asset.duration > 0.9,
            "a gap between frames must lengthen the track, got {}",
            asset.duration
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_late_first_frame_reports_a_start_offset_instead_of_shifting_the_track() {
        // A webcam that warms up for a second delivers its first frame at take-relative
        // t=1.0, then at a steady (VFR) 10 fps. The file must keep content-relative decode
        // times and report the delay separately, so placement can shift the clip instead of
        // the whole track playing a second early against the mic.
        let dir = temp_dir("latefirst");
        let mut writer = Mp4AssetWriter::create(&dir, "take-webcam.mp4", spec()).expect("writer");
        for timestamp in [1.0, 1.1, 1.2] {
            writer
                .write(EncodedSample {
                    timestamp,
                    duration: 1.0 / 30.0,
                    keyframe: timestamp == 1.0,
                    data: vec![0, 0, 0, 2, 0x65, 0x01],
                })
                .expect("sample");
        }
        let asset = writer.finish().expect("finish");
        assert!(
            (asset.start_offset - 1.0).abs() < 1e-9,
            "start offset {}",
            asset.start_offset
        );
        assert!(
            asset.duration > 0.2 && asset.duration <= 0.300_001,
            "content duration {} must not include the warm-up delay",
            asset.duration
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn leading_silence_aligns_a_late_audio_source_to_the_take_start() {
        assert_eq!(leading_silence_frames(0.0, 48_000), 0);
        assert_eq!(leading_silence_frames(-1.0, 48_000), 0);
        assert_eq!(leading_silence_frames(f64::NAN, 48_000), 0);
        assert_eq!(leading_silence_frames(1.25, 48_000), 60_000);
        assert_eq!(leading_silence_frames(0.5, 0), 0);
    }

    #[test]
    fn abort_removes_partial_files() {
        let dir = temp_dir("abort");
        let mut writer = Mp4AssetWriter::create(&dir, "take-screen.mp4", spec()).expect("writer");
        writer.write(sample(0)).expect("sample");
        writer.abort();
        assert!(!dir.join("take-screen.mp4").exists());
        assert!(!dir.join("take-screen.mp4.part").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn wav_round_trips_float_samples() {
        let dir = temp_dir("wav");
        let mut writer = WavAssetWriter::create(&dir, "take-mic.wav", 48_000, 1).expect("writer");
        let frames = vec![0.0_f32, 0.5, -0.5, 1.0];
        writer.write(&frames).expect("samples");
        let asset = writer.finish().expect("finish");
        assert_eq!(asset.bytes, 44 + 16);
        assert!((asset.duration - 4.0 / 48_000.0).abs() < 1e-12);
        let bytes = fs::read(dir.join("take-mic.wav")).expect("read");
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            16
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_spec_and_file_names_are_rejected() {
        assert!(VideoSpec::new(0, 10, 30.0, vec![1; 8]).is_err());
        assert!(VideoSpec::new(10, 10, 0.0, vec![1; 8]).is_err());
        assert!(VideoSpec::new(10, 10, 30.0, vec![0; 8]).is_err());
        let dir = temp_dir("names");
        assert!(Mp4AssetWriter::create(&dir, "../escape.mp4", spec()).is_err());
        assert!(WavAssetWriter::create(&dir, "take-mic.wav", 0, 1).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
