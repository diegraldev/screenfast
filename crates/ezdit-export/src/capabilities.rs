//! Encoder capability probing through the system FFmpeg build.
//!
//! Ported from `src/engine/export/capabilities.ts`. The browser asked WebCodecs which codecs it
//! could encode; the native app asks FFmpeg the same question: list the encoders, probe the ones
//! for the requested size and rate with a few black frames, and pick the first candidate whose
//! video and audio encoder both accept the configuration.
//!
//! Probing shells out to `ffmpeg` (the spike's validated path). Results are cached per settings
//! key so the dialog and [`crate::export_project`] never probe twice.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use crate::{
    CapabilityOptions, ExportCapabilities, ExportContainer, ExportError, ExportFormat,
    ExportHardwarePreference, ProbedCodecPlan,
};

/// One candidate before probing.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodecCandidateSpec {
    pub container: ExportContainer,
    pub video_codec: &'static str,
    pub audio_codec: Option<&'static str>,
    pub label: &'static str,
}

/// Ordered candidates. `auto` prefers MP4 H.264/AAC, then HEVC, then the WebM/AV1 fallbacks.
/// GIF is last: it is only ever chosen when explicitly requested (or as a last resort is never
/// used — see the fallback builder, which skips it unless it is the chosen candidate).
const CANDIDATES: [CodecCandidateSpec; 6] = [
    CodecCandidateSpec {
        container: ExportContainer::Mp4,
        video_codec: "h264",
        audio_codec: Some("aac"),
        label: "MP4 · H.264 + AAC",
    },
    CodecCandidateSpec {
        container: ExportContainer::Mp4,
        video_codec: "hevc",
        audio_codec: Some("aac"),
        label: "MP4 · HEVC + AAC",
    },
    CodecCandidateSpec {
        container: ExportContainer::Webm,
        video_codec: "vp9",
        audio_codec: Some("opus"),
        label: "WebM · VP9 + Opus",
    },
    CodecCandidateSpec {
        container: ExportContainer::Webm,
        video_codec: "av1",
        audio_codec: Some("opus"),
        label: "WebM · AV1 + Opus",
    },
    CodecCandidateSpec {
        container: ExportContainer::Mp4,
        video_codec: "av1",
        audio_codec: Some("aac"),
        label: "MP4 · AV1 + AAC",
    },
    CodecCandidateSpec {
        container: ExportContainer::Gif,
        video_codec: "gif",
        audio_codec: None,
        label: "GIF · palette",
    },
];

const DEFAULT_WIDTH: u32 = 1920;
const DEFAULT_HEIGHT: u32 = 1080;
const DEFAULT_FPS: f64 = 60.0;

fn cache() -> &'static Mutex<HashMap<String, ExportCapabilities>> {
    static CACHE: OnceLock<Mutex<HashMap<String, ExportCapabilities>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clears cached probes. Call after a driver change or from tests.
pub fn reset_capability_cache() {
    if let Ok(mut cache) = cache().lock() {
        cache.clear();
    }
}

/// On-disk encoder capability cache, so a cold process does not re-probe
/// every FFmpeg encoder (~0.5–1.5 s of test encodes) on every export.
///
/// The file is keyed by the FFmpeg version string plus a GPU/OS fingerprint:
/// a hit is only trusted when both match this machine exactly, and the export
/// path keeps its runtime fallback chain if a cached encoder ever fails at
/// spawn. Location: `$EZDIT_ENCODER_CACHE_DIR`, else
/// `<cache home>/screenfast/encoder_caps_v1.json` (`$XDG_CACHE_HOME` or
/// `~/.cache` on Linux, `~/Library/Caches` on macOS, `%LOCALAPPDATA%` on
/// Windows). Set `EZDIT_DISABLE_ENCODER_DISK_CACHE=1` to opt out.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct DiskCapCache {
    version: u32,
    ffmpeg_version: String,
    gpu_fingerprint: String,
    entries: HashMap<String, ExportCapabilities>,
}

const DISK_CACHE_VERSION: u32 = 1;

/// The folder holding the persistent encoder capability cache.
#[must_use]
pub fn encoder_cache_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("EZDIT_ENCODER_CACHE_DIR") {
        return PathBuf::from(value);
    }
    if let Some(value) = std::env::var_os("EZDIT_CACHE_DIR") {
        return PathBuf::from(value).join("screenfast");
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join("Library")
            .join("Caches")
            .join("screenfast");
    }
    #[cfg(target_os = "windows")]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("screenfast");
    }
    if let Some(value) = std::env::var_os("XDG_CACHE_HOME") {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return path.join("screenfast");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".cache").join("screenfast");
    }
    std::env::temp_dir().join("screenfast")
}

/// The persistent encoder capability cache file.
#[must_use]
pub fn encoder_cache_path() -> PathBuf {
    encoder_cache_dir().join("encoder_caps_v1.json")
}

fn disk_cache_enabled() -> bool {
    std::env::var_os("EZDIT_DISABLE_ENCODER_DISK_CACHE")
        .is_none_or(|value| value.is_empty() || value == "0" || value.eq_ignore_ascii_case("false"))
}

/// The bundled `ffmpeg` executable next to the running binary, if any.
///
/// Fresh Windows installs have no FFmpeg on `PATH`, but the installer ships
/// `ffmpeg.exe` beside `screenfast.exe`; prefer it over the system binary.
pub(crate) fn bundled_ffmpeg_in(dir: &std::path::Path) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let name = "ffmpeg.exe";
    #[cfg(not(target_os = "windows"))]
    let name = "ffmpeg";
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

/// Resolves the `ffmpeg` executable: bundled next to the current executable
/// first, then `ffmpeg` on `PATH`.
#[must_use]
pub(crate) fn ffmpeg_executable() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && let Some(bundled) = bundled_ffmpeg_in(dir)
    {
        return bundled;
    }
    #[cfg(target_os = "windows")]
    return PathBuf::from("ffmpeg.exe");
    #[cfg(not(target_os = "windows"))]
    PathBuf::from("ffmpeg")
}

/// Builds an `ffmpeg` command, hidden on Windows (`CREATE_NO_WINDOW`) so it
/// never flashes a console window.
pub(crate) fn ffmpeg_command() -> Command {
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut command = Command::new(ffmpeg_executable());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn ffmpeg_version_string() -> String {
    ffmpeg_command()
        .args(["-hide_banner", "-version"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned()
        })
        .unwrap_or_default()
}

/// Extracts `<key>ProductVersion</key>`'s value from a SystemVersion.plist.
#[cfg(any(target_os = "macos", test))]
fn parse_macos_version(plist: &str) -> Option<String> {
    let key = "<key>ProductVersion</key>";
    let start = plist.find(key)? + key.len();
    let rest = &plist[start..];
    let open = rest.find("<string>")? + "<string>".len();
    let close = rest[open..].find("</string>")? + open;
    Some(rest[open..close].trim().to_owned())
}

/// A fingerprint of the GPU hardware (and OS version off Linux), so a cached
/// probe is never trusted on different hardware than it was measured on.
#[must_use]
pub fn gpu_fingerprint() -> String {
    #[cfg(target_os = "linux")]
    {
        let mut nodes: Vec<(String, String)> = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("renderD") {
                    continue;
                }
                let device = entry.path().join("device");
                let mut pair = String::new();
                if let Ok(vendor) = std::fs::read_to_string(device.join("vendor")) {
                    pair.push_str(vendor.trim());
                }
                pair.push(':');
                if let Ok(device_id) = std::fs::read_to_string(device.join("device")) {
                    pair.push_str(device_id.trim());
                }
                nodes.push((name, pair));
            }
        }
        nodes.sort();
        if !nodes.is_empty() {
            return nodes
                .iter()
                .map(|(name, pair)| format!("{name}={pair}"))
                .collect::<Vec<_>>()
                .join(",");
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(plist) = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
        && let Some(version) = parse_macos_version(&plist)
    {
        return format!("macos-{version}");
    }
    #[cfg(target_os = "windows")]
    if let Some(os) = std::env::var_os("OS") {
        return format!(
            "windows-{}-{}",
            os.to_string_lossy(),
            std::env::var("PROCESSOR_ARCHITECTURE").unwrap_or_default()
        );
    }
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn load_disk_entries_at(
    path: &std::path::Path,
    ffmpeg_version: &str,
    fingerprint: &str,
) -> Option<HashMap<String, ExportCapabilities>> {
    let raw = std::fs::read(path).ok()?;
    let parsed: DiskCapCache = serde_json::from_slice(&raw).ok()?;
    if parsed.version == DISK_CACHE_VERSION
        && parsed.ffmpeg_version == ffmpeg_version
        && parsed.gpu_fingerprint == fingerprint
        && !ffmpeg_version.is_empty()
    {
        Some(parsed.entries)
    } else {
        None
    }
}

fn save_disk_entries_at(
    path: &std::path::Path,
    ffmpeg_version: &str,
    fingerprint: &str,
    entries: &HashMap<String, ExportCapabilities>,
) -> Result<(), String> {
    let parent = path.parent().ok_or("encoder cache path has no folder")?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let payload = DiskCapCache {
        version: DISK_CACHE_VERSION,
        ffmpeg_version: ffmpeg_version.to_owned(),
        gpu_fingerprint: fingerprint.to_owned(),
        entries: entries.clone(),
    };
    let raw = serde_json::to_vec_pretty(&payload)
        .map_err(|error| format!("could not encode the encoder cache: {error}"))?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, &raw)
        .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|error| format!("could not store {}: {error}", path.display()))
}

/// Ordered candidates for a container preference.
#[must_use]
pub fn plan_codec_candidates(format: Option<ExportFormat>, audio: bool) -> Vec<ProbedCodecPlan> {
    let preferred = format.unwrap_or(ExportFormat::Auto);
    CANDIDATES
        .iter()
        .filter(|candidate| match preferred {
            ExportFormat::Auto => candidate.container != ExportContainer::Gif,
            ExportFormat::Mp4 => candidate.container == ExportContainer::Mp4,
            ExportFormat::Webm => candidate.container == ExportContainer::Webm,
            ExportFormat::Gif => candidate.container == ExportContainer::Gif,
        })
        .map(|candidate| {
            let audio_codec = if audio { candidate.audio_codec } else { None };
            let label = if audio {
                candidate.label.to_owned()
            } else {
                format!(
                    "{} · {}",
                    container_name(candidate.container),
                    candidate.video_codec.to_ascii_uppercase()
                )
            };
            ProbedCodecPlan {
                container: candidate.container,
                video_codec: candidate.video_codec.to_owned(),
                encoder: String::new(),
                audio_codec: audio_codec.map(str::to_owned),
                label,
                video_supported: false,
                audio_supported: audio_codec.is_none(),
                hardware_acceleration: "no-preference".to_owned(),
            }
        })
        .collect()
}

/// First candidate whose video and audio encoders both accepted the configuration.
#[must_use]
pub fn select_supported_plan(candidates: &[ProbedCodecPlan]) -> Option<ProbedCodecPlan> {
    candidates
        .iter()
        .find(|candidate| {
            candidate.video_supported
                && (candidate.audio_codec.is_none() || candidate.audio_supported)
        })
        .cloned()
}

fn container_name(container: ExportContainer) -> &'static str {
    match container {
        ExportContainer::Mp4 => "MP4",
        ExportContainer::Webm => "WEBM",
        ExportContainer::Gif => "GIF",
    }
}

/// Parses `ffmpeg -encoders` into the set of available encoder names.
#[must_use]
pub fn parse_encoder_list(output: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        let Some(flags) = fields.next() else {
            continue;
        };
        if !(flags.starts_with('V') || flags.starts_with('A') || flags.starts_with('S')) {
            continue;
        }
        if let Some(name) = fields.next() {
            names.insert(name.to_owned());
        }
    }
    names
}

fn ffmpeg_encoders() -> Option<HashSet<String>> {
    let output = ffmpeg_command()
        .args(["-hide_banner", "-encoders"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(parse_encoder_list(&String::from_utf8_lossy(&output.stdout)))
}

fn hardware_names(codec: &str) -> &'static [&'static str] {
    match codec {
        "h264" => {
            if cfg!(target_os = "macos") {
                &["h264_videotoolbox"]
            } else if cfg!(target_os = "windows") {
                &["h264_nvenc", "h264_qsv", "h264_amf"]
            } else {
                &["h264_nvenc", "h264_vaapi", "h264_vulkan", "h264_qsv"]
            }
        }
        "hevc" => {
            if cfg!(target_os = "macos") {
                &["hevc_videotoolbox"]
            } else if cfg!(target_os = "windows") {
                &["hevc_nvenc", "hevc_qsv", "hevc_amf"]
            } else {
                &["hevc_nvenc", "hevc_vaapi", "hevc_vulkan", "hevc_qsv"]
            }
        }
        "av1" => {
            if cfg!(target_os = "windows") {
                &["av1_nvenc", "av1_qsv", "av1_amf"]
            } else {
                &["av1_nvenc", "av1_vaapi", "av1_vulkan", "av1_qsv"]
            }
        }
        _ => &[],
    }
}

fn software_names(codec: &str) -> &'static [&'static str] {
    match codec {
        // libx264 matters on distro FFmpeg builds (Arch/Ubuntu/Fedora) that ship it
        // without Cisco's libopenh264: without this candidate "prefer software"
        // silently fell through to the slow software AV1 encoders.
        "h264" => &["libopenh264", "libx264"],
        // FFmpeg has no LGPL software HEVC encoder (libx265 is GPL).
        "hevc" => &[],
        "vp9" => &["libvpx-vp9"],
        "av1" => &["libsvtav1", "libaom-av1"],
        _ => &[],
    }
}

fn hardware_preference(preference: Option<ExportHardwarePreference>) -> ExportHardwarePreference {
    preference.unwrap_or(ExportHardwarePreference::Auto)
}

fn hardware_candidates(
    codec: &str,
    preference: ExportHardwarePreference,
) -> Vec<(&'static str, bool)> {
    let mut out = Vec::new();
    if !matches!(preference, ExportHardwarePreference::PreferSoftware) {
        out.extend(hardware_names(codec).iter().map(|name| (*name, true)));
    }
    if !matches!(preference, ExportHardwarePreference::PreferHardware) {
        out.extend(software_names(codec).iter().map(|name| (*name, false)));
    }
    out
}

/// Picks the VAAPI render node for the first Intel (`0x8086`) or AMD (`0x1002`) GPU in
/// `nodes` (render-node name, vendor id), sorted by node name. Pure for testing.
#[must_use]
pub fn select_vaapi_device(nodes: &[(String, String)]) -> Option<std::path::PathBuf> {
    let mut sorted: Vec<&(String, String)> = nodes.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    sorted
        .iter()
        .find(|(name, vendor)| {
            name.starts_with("renderD")
                && matches!(
                    vendor.trim().to_ascii_lowercase().as_str(),
                    "0x8086" | "0x1002"
                )
        })
        .map(|(name, _)| std::path::PathBuf::from(format!("/dev/dri/{name}")))
}

/// Discovers the Linux VAAPI render device from `/sys/class/drm/renderD*/device/vendor`
/// instead of assuming `/dev/dri/renderD128` (wrong on multi-GPU machines where the
/// Intel/AMD iGPU is `renderD129`+). Falls back to `renderD128` when sysfs has no
/// Intel/AMD node (containers, hybrid NVIDIA-only setups).
#[must_use]
pub fn discover_vaapi_device() -> std::path::PathBuf {
    static CACHE: OnceLock<std::path::PathBuf> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut nodes = Vec::new();
            if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.starts_with("renderD") {
                        continue;
                    }
                    if let Ok(vendor) =
                        std::fs::read_to_string(entry.path().join("device").join("vendor"))
                    {
                        nodes.push((name, vendor));
                    }
                }
            }
            select_vaapi_device(&nodes)
                .unwrap_or_else(|| std::path::PathBuf::from("/dev/dri/renderD128"))
        })
        .clone()
}

/// Encoder arguments shared by probing and the real encode.
#[allow(missing_docs)]
pub(crate) struct EncoderArgs {
    pub pre_input: Vec<String>,
    pub args: Vec<String>,
}

pub(crate) fn encoder_args(
    name: &str,
    bitrate: u64,
    key_frame_interval: f64,
    fps: f64,
) -> EncoderArgs {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let gop = (key_frame_interval.max(0.25) * fps.max(1.0))
        .round()
        .max(1.0) as u64;
    let bitrate = bitrate.max(100_000);
    let maxrate = bitrate.saturating_mul(2);
    let bufsize = bitrate.saturating_mul(3);
    let args: Vec<String> = match name {
        "h264_nvenc" | "hevc_nvenc" | "av1_nvenc" => vec![
            "-c:v".into(),
            name.into(),
            "-preset".into(),
            "p4".into(),
            "-tune".into(),
            "ll".into(),
            "-rc".into(),
            "vbr".into(),
            "-cq".into(),
            "23".into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-maxrate".into(),
            maxrate.to_string(),
            "-bufsize".into(),
            bufsize.to_string(),
            "-g".into(),
            gop.to_string(),
        ],
        "h264_vaapi" | "hevc_vaapi" | "av1_vaapi" => vec![
            "-vf".into(),
            "format=nv12,hwupload".into(),
            "-c:v".into(),
            name.into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-g".into(),
            gop.to_string(),
        ],
        "libopenh264" => vec![
            "-c:v".into(),
            "libopenh264".into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-g".into(),
            gop.to_string(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ],
        // `fast` keeps export throughput high on multi-core machines; at the
        // plan's bitrate the visual difference vs `medium` is negligible for
        // screen content, and the hardware NVENC path (p4, low-latency tune)
        // remains the first choice wherever it probes successfully.
        "libx264" => vec![
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "fast".into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-g".into(),
            gop.to_string(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ],
        // Two-pass-in-one palette: generate an adaptive palette from the diff stats,
        // then map through it with Bayer dithering. Frame rate/size caps live in the
        // export plan (≤15 fps, ≤720p long edge); `-loop 0` loops forever.
        "gif" => vec![
            "-filter_complex".into(),
            format!(
                "fps={fps},split[s][p];[p]palettegen=stats_mode=diff[p];\
                 [s][p]paletteuse=dither=bayer:bayer_scale=5[out]"
            ),
            "-map".into(),
            "[out]".into(),
            "-loop".into(),
            "0".into(),
        ],
        "libvpx-vp9" => vec![
            "-c:v".into(),
            "libvpx-vp9".into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-row-mt".into(),
            "1".into(),
            "-deadline".into(),
            "good".into(),
            "-cpu-used".into(),
            "4".into(),
            "-g".into(),
            gop.to_string(),
        ],
        "libsvtav1" => vec![
            "-c:v".into(),
            "libsvtav1".into(),
            "-preset".into(),
            "8".into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-g".into(),
            gop.to_string(),
        ],
        "libaom-av1" => vec![
            "-c:v".into(),
            "libaom-av1".into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-cpu-used".into(),
            "8".into(),
            "-row-mt".into(),
            "1".into(),
            "-g".into(),
            gop.to_string(),
        ],
        _ => vec![
            "-c:v".into(),
            name.into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-g".into(),
            gop.to_string(),
        ],
    };
    let pre_input = if name.ends_with("_vaapi") {
        vec![
            "-vaapi_device".to_owned(),
            discover_vaapi_device().to_string_lossy().into_owned(),
        ]
    } else {
        Vec::new()
    };
    EncoderArgs { pre_input, args }
}

fn probe_video(name: &str, width: u32, height: u32, fps: f64, bitrate: u64) -> bool {
    let args = encoder_args(name, bitrate, 2.0, fps);
    let rate = format!("{fps}");
    let source = format!("color=c=black:s={width}x{height}:r={rate}:d=0.1");
    let mut command = ffmpeg_command();
    command.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi"]);
    command.args(["-i", &source]);
    command.args(&args.pre_input);
    command.args(&args.args);
    command.args(["-frames:v", "3", "-f", "null", "-"]);
    command
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn probe_audio(codec: &str, sample_rate: u32, channels: u16, bitrate: u64) -> bool {
    let encoder = match codec {
        "aac" => "aac",
        "opus" => "libopus",
        _ => return false,
    };
    let mut command = ffmpeg_command();
    command.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi"]);
    command.args([
        "-i",
        &format!("anullsrc=r={sample_rate}:cl=stereo"),
        "-t",
        "0.1",
        "-ac",
        &channels.to_string(),
        "-c:a",
        encoder,
        "-b:a",
        &bitrate.to_string(),
        "-f",
        "null",
        "-",
    ]);
    command
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn probe_key(options: &CapabilityOptions) -> String {
    let quantize = |value: Option<f64>| value.map(|v| (v * 1000.0).round() / 1000.0);
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        options.width,
        options.height,
        quantize(options.fps),
        options.bitrate,
        options.format,
        options.quality,
        options.hardware_acceleration,
        options.audio,
        options.audio_bitrate,
        options.audio_sample_rate,
        options.full_probe,
    )
}

fn notes_for(
    options: &CapabilityOptions,
    chosen: Option<&ProbedCodecPlan>,
    candidates: &[ProbedCodecPlan],
    ffmpeg_found: bool,
) -> Vec<String> {
    let mut notes = Vec::new();
    if !ffmpeg_found {
        notes.push("FFmpeg was not found on PATH. Install FFmpeg 7+ to export video.".to_owned());
        return notes;
    }
    if chosen.is_none() {
        notes.push(
            "No encoder accepted these dimensions and bitrate. Try a smaller size or a different \
             format."
                .to_owned(),
        );
    }
    if let Some(chosen) = chosen {
        if chosen.hardware_acceleration != "prefer-hardware" {
            notes.push(
                "Hardware encoding is unavailable; this export will use software encoding."
                    .to_owned(),
            );
        }
        if chosen.container == ExportContainer::Webm {
            notes.push("MP4 is unavailable; this export will be WebM.".to_owned());
        }
        if options.audio.unwrap_or(true) && chosen.audio_codec.is_none() {
            notes.push("Audio was requested but no audio encoder is available.".to_owned());
        }
    }
    if options.audio.unwrap_or(true)
        && chosen.is_none()
        && candidates.iter().any(|candidate| {
            candidate.video_supported
                && candidate.audio_codec.is_some()
                && !candidate.audio_supported
        })
    {
        notes.push(
            "This resolution is encodable but the audio codec is not. Turn audio off to export."
                .to_owned(),
        );
    }
    notes
}

/// Builds the runtime fallback chain after `chosen`: first the chosen codec's remaining
/// encoders (hardware → software, e.g. NVENC → libx264), then each later candidate's
/// encoders in preference order. GIF is never a fallback for a video container (and a
/// GIF export has no fallbacks). In full-probe mode only candidates that verified are
/// included; in lazy mode later candidates were not probed, so every listed encoder is
/// included and tried only if the chosen one actually fails at encode time.
fn build_fallbacks(
    candidates: &[ProbedCodecPlan],
    chosen: Option<&ProbedCodecPlan>,
    chosen_index: usize,
    preference: ExportHardwarePreference,
    available: &HashSet<String>,
    full: bool,
) -> Vec<ProbedCodecPlan> {
    let Some(chosen) = chosen else {
        return Vec::new();
    };
    let mut out: Vec<ProbedCodecPlan> = Vec::new();
    let mut push_encoder = |base: &ProbedCodecPlan, name: &str, is_hardware: bool| {
        let entry = out.iter().any(|plan| {
            plan.container == base.container
                && plan.video_codec == base.video_codec
                && plan.encoder == name
        });
        if entry {
            return;
        }
        let mut plan = base.clone();
        plan.encoder = name.to_owned();
        plan.hardware_acceleration = if is_hardware {
            "prefer-hardware".to_owned()
        } else {
            "prefer-software".to_owned()
        };
        out.push(plan);
    };
    for (name, is_hardware) in hardware_candidates(&chosen.video_codec, preference) {
        if name != chosen.encoder && available.contains(name) {
            push_encoder(chosen, name, is_hardware);
        }
    }
    if chosen.video_codec == "gif" {
        return out;
    }
    for candidate in candidates.iter().skip(chosen_index.saturating_add(1)) {
        if candidate.video_codec == "gif" || candidate.container == ExportContainer::Gif {
            continue;
        }
        if full {
            if !candidate.encoder.is_empty() {
                let is_hardware = candidate.hardware_acceleration == "prefer-hardware";
                push_encoder(candidate, &candidate.encoder.clone(), is_hardware);
            }
        } else {
            for (name, is_hardware) in hardware_candidates(&candidate.video_codec, preference) {
                if available.contains(name) {
                    push_encoder(candidate, name, is_hardware);
                }
            }
        }
    }
    out
}

fn detect(options: &CapabilityOptions) -> ExportCapabilities {
    let width = crate::plan::round_dimension(f64::from(options.width.unwrap_or(DEFAULT_WIDTH)));
    let height = crate::plan::round_dimension(f64::from(options.height.unwrap_or(DEFAULT_HEIGHT)));
    let fps = options.fps.filter(|fps| *fps >= 1.0).unwrap_or(DEFAULT_FPS);
    let audio = options.audio.unwrap_or(true);
    let format = options.format.unwrap_or(ExportFormat::Auto);
    let quality = options.quality.unwrap_or_default();
    let bitrate = crate::plan::resolve_video_bitrate(options.bitrate, width, height, fps, quality);
    let sample_rate = options.audio_sample_rate.unwrap_or(48_000);
    let channels = options.audio_channels.unwrap_or(2);
    let audio_bitrate = options.audio_bitrate.unwrap_or(192_000);
    let preference = hardware_preference(options.hardware_acceleration);

    let Some(available) = ffmpeg_encoders() else {
        let candidates = plan_codec_candidates(Some(format), audio);
        return ExportCapabilities {
            available: false,
            chosen: None,
            fallbacks: Vec::new(),
            notes: notes_for(options, None, &candidates, false),
            candidates,
        };
    };

    // Lazy by default: stop probing once a candidate verifies, instead of serially
    // probing every unrelated codec (e.g. AV1) when exporting H.264 MP4. The export
    // dialog's probe opts into a full scan (`full_probe`) to light up every tile.
    let full = options.full_probe.unwrap_or(false);
    let specs = plan_codec_candidates(Some(format), audio);
    let mut candidates = Vec::with_capacity(specs.len());
    let mut chosen: Option<ProbedCodecPlan> = None;
    let mut chosen_index = usize::MAX;
    for (index, mut candidate) in specs.into_iter().enumerate() {
        if chosen.is_some() && !full {
            // Unprobed remainder (lazy mode): record the first encoder FFmpeg lists
            // for this codec so the fallback builder can walk them without probing.
            if candidate.video_codec != "gif"
                && let Some((name, is_hardware)) =
                    hardware_candidates(&candidate.video_codec, preference)
                        .into_iter()
                        .find(|(name, _)| available.contains(*name))
            {
                candidate.encoder = name.to_owned();
                candidate.hardware_acceleration = if is_hardware {
                    "prefer-hardware".to_owned()
                } else {
                    "prefer-software".to_owned()
                };
            }
            candidates.push(candidate);
            continue;
        }
        if candidate.video_codec == "gif" {
            // The native GIF encoder needs no black-frame probe: being listed by
            // `ffmpeg -encoders` is sufficient, and the palette filter runs at
            // encode time.
            let listed = available.contains("gif");
            candidate.encoder = if listed {
                "gif".to_owned()
            } else {
                String::new()
            };
            candidate.video_supported = listed;
            candidate.audio_supported = true;
            candidate.hardware_acceleration = "prefer-software".to_owned();
        } else {
            let probe_order = hardware_candidates(&candidate.video_codec, preference);
            let mut video_supported = false;
            let mut hardware = "no-preference".to_owned();
            for (name, is_hardware) in probe_order {
                if !available.contains(name) {
                    continue;
                }
                if probe_video(name, width, height, fps, bitrate) {
                    video_supported = true;
                    candidate.encoder = name.to_owned();
                    hardware = if is_hardware {
                        "prefer-hardware".to_owned()
                    } else {
                        "prefer-software".to_owned()
                    };
                    break;
                }
            }
            let audio_supported = match candidate.audio_codec.as_deref() {
                None => true,
                Some(codec) => probe_audio(
                    codec,
                    if codec == "opus" { 48_000 } else { sample_rate },
                    channels,
                    audio_bitrate,
                ),
            };
            candidate.video_supported = video_supported;
            candidate.audio_supported = audio_supported;
            candidate.hardware_acceleration = hardware;
        }
        let supported = candidate.video_supported
            && (candidate.audio_codec.is_none() || candidate.audio_supported);
        if supported && chosen.is_none() {
            chosen = Some(candidate.clone());
            chosen_index = index;
        }
        candidates.push(candidate);
    }
    let fallbacks = build_fallbacks(
        &candidates,
        chosen.as_ref(),
        chosen_index,
        preference,
        &available,
        full,
    );
    let notes = notes_for(options, chosen.as_ref(), &candidates, true);
    ExportCapabilities {
        available: chosen.is_some(),
        chosen,
        fallbacks,
        candidates,
        notes,
    }
}

/// Probes available encoders for the requested settings.
///
/// In-memory hits are free. On a miss the persistent disk cache is consulted
/// first (same FFmpeg version + same GPU fingerprint → reuse, no test
/// encodes); only a genuine miss runs the full probe, whose result is then
/// persisted for the next cold process.
#[must_use]
pub fn probe_capabilities(options: &CapabilityOptions) -> ExportCapabilities {
    let key = probe_key(options);
    if let Ok(cache) = cache().lock()
        && let Some(hit) = cache.get(&key)
    {
        return hit.clone();
    }

    let use_disk = disk_cache_enabled();
    let ffmpeg_version = use_disk.then(ffmpeg_version_string).unwrap_or_default();
    let fingerprint = use_disk.then(gpu_fingerprint).unwrap_or_default();
    let path = encoder_cache_path();
    let mut disk_entries = if use_disk && !ffmpeg_version.is_empty() {
        load_disk_entries_at(&path, &ffmpeg_version, &fingerprint)
    } else {
        None
    };
    if let Some(hit) = disk_entries.as_ref().and_then(|entries| entries.get(&key)) {
        let hit = hit.clone();
        if let Ok(mut cache) = cache().lock() {
            cache.insert(key, hit.clone());
        }
        return hit;
    }

    let result = detect(options);
    if let Ok(mut cache) = cache().lock() {
        cache.insert(key.clone(), result.clone());
    }
    if use_disk && !ffmpeg_version.is_empty() {
        let mut entries = disk_entries.take().unwrap_or_default();
        entries.insert(key, result.clone());
        if let Err(error) = save_disk_entries_at(&path, &ffmpeg_version, &fingerprint, &entries) {
            tracing::debug!(%error, "the encoder capability cache could not be saved");
        }
    }
    result
}

/// Turns a failed probe into one readable error.
pub(crate) fn unsupported_error(capabilities: &ExportCapabilities) -> ExportError {
    let reason = capabilities
        .notes
        .first()
        .map_or("No video encoder is available.", String::as_str);
    ExportError::Unsupported {
        message: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const ENCODERS: &str = "Encoders:\n V..... = Video\n ------\n \
        V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)\n \
        V..... libsvtav1            SVT-AV1 encoder (codec av1)\n \
        A....D aac                  AAC encoder\n \
        S..... sdl                  SDL output device\n";

    #[test]
    fn bundled_ffmpeg_is_found_next_to_the_executable() {
        let dir = std::env::temp_dir().join(format!("ezdit-bundled-ffmpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        #[cfg(target_os = "windows")]
        let name = "ffmpeg.exe";
        #[cfg(not(target_os = "windows"))]
        let name = "ffmpeg";
        let bundled = dir.join(name);
        assert_eq!(bundled_ffmpeg_in(&dir), None);
        std::fs::write(&bundled, b"fake").expect("write fake ffmpeg");
        assert_eq!(bundled_ffmpeg_in(&dir), Some(bundled));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encoder_list_skips_headers_and_descriptions() {
        let names = parse_encoder_list(ENCODERS);
        assert!(names.contains("h264_nvenc"));
        assert!(names.contains("libsvtav1"));
        assert!(names.contains("aac"));
        assert!(!names.contains("Encoders:"));
        assert!(!names.contains("NVIDIA"));
    }

    #[test]
    fn auto_prefers_mp4_h264_first() {
        let candidates = plan_codec_candidates(None, true);
        assert_eq!(candidates[0].video_codec, "h264");
        assert_eq!(candidates[0].container, ExportContainer::Mp4);
    }

    #[test]
    fn webm_only_offers_webm_candidates() {
        let candidates = plan_codec_candidates(Some(ExportFormat::Webm), true);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.container == ExportContainer::Webm)
        );
        assert_eq!(candidates.len(), 2);
    }

    #[test]
    fn audio_off_drops_audio_codecs() {
        let candidates = plan_codec_candidates(None, false);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.audio_codec.is_none())
        );
    }

    #[test]
    fn first_fully_supported_candidate_wins() {
        let mut candidates = plan_codec_candidates(None, true);
        candidates[0].video_supported = true;
        candidates[0].audio_supported = false;
        candidates[1].video_supported = true;
        candidates[1].audio_supported = true;
        let chosen = select_supported_plan(&candidates).expect("second candidate");
        assert_eq!(chosen.video_codec, "hevc");
    }

    #[test]
    fn software_preference_never_asks_for_hardware() {
        let names = hardware_candidates("h264", ExportHardwarePreference::PreferSoftware);
        assert!(names.iter().all(|(_, hardware)| !hardware));
        assert!(names.iter().any(|(name, _)| *name == "libopenh264"));
        // Distro FFmpeg builds ship libx264 without libopenh264; it must be a candidate
        // (after libopenh264) so "prefer software" yields H.264, not slow AV1.
        assert!(names.iter().any(|(name, _)| *name == "libx264"));
        let position = |needle: &str| {
            names
                .iter()
                .position(|(name, _)| *name == needle)
                .expect("candidate present")
        };
        assert!(position("libopenh264") < position("libx264"));
    }

    fn nodes(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, vendor)| ((*name).to_owned(), (*vendor).to_owned()))
            .collect()
    }

    #[test]
    fn vaapi_device_skips_nvidia_and_picks_intel_or_amd() {
        // NVIDIA on renderD128, Intel iGPU on renderD129: must pick the Intel node.
        let found = select_vaapi_device(&nodes(&[
            ("renderD128", "0x10de"),
            ("renderD129", "0x8086"),
        ]));
        assert_eq!(found, Some(std::path::PathBuf::from("/dev/dri/renderD129")));
        // AMD APU.
        let found = select_vaapi_device(&nodes(&[("renderD128", "0x1002\n")]));
        assert_eq!(found, Some(std::path::PathBuf::from("/dev/dri/renderD128")));
        // No Intel/AMD node: caller falls back to the historical default.
        assert_eq!(
            select_vaapi_device(&nodes(&[("renderD128", "0x10de")])),
            None
        );
        assert_eq!(select_vaapi_device(&[]), None);
    }

    #[test]
    fn gif_format_only_offers_the_gif_candidate() {
        let candidates = plan_codec_candidates(Some(ExportFormat::Gif), true);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].container, ExportContainer::Gif);
        assert_eq!(candidates[0].video_codec, "gif");
        assert!(candidates[0].audio_codec.is_none());
        // Auto never offers GIF.
        assert!(
            plan_codec_candidates(None, true)
                .iter()
                .all(|candidate| candidate.container != ExportContainer::Gif)
        );
    }

    #[test]
    fn fallback_chain_walks_encoders_down_to_software() {
        let mut candidates = plan_codec_candidates(Some(ExportFormat::Mp4), true);
        candidates[0].encoder = "h264_nvenc".to_owned();
        candidates[0].video_supported = true;
        candidates[0].audio_supported = true;
        let available: HashSet<String> = ["h264_nvenc", "libx264", "aac"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let fallbacks = build_fallbacks(
            &candidates,
            Some(&candidates[0].clone()),
            0,
            ExportHardwarePreference::Auto,
            &available,
            false,
        );
        let encoders: Vec<&str> = fallbacks.iter().map(|plan| plan.encoder.as_str()).collect();
        assert!(encoders.contains(&"libx264"), "{encoders:?}");
        assert!(!encoders.contains(&"h264_nvenc"));
    }

    #[test]
    fn macos_version_parses_from_system_version_plist() {
        let plist = "<key>ProductVersion</key><string>15.5</string>";
        assert_eq!(parse_macos_version(plist).as_deref(), Some("15.5"));
        assert_eq!(parse_macos_version("<key>Other</key>"), None);
    }

    #[test]
    fn disk_cache_roundtrips_only_on_matching_fingerprints() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ezdit-encoder-cache-{}-{stamp}",
            std::process::id()
        ));
        let path = dir.join("encoder_caps_v1.json");
        let mut entries = HashMap::new();
        entries.insert(
            "key".to_owned(),
            ExportCapabilities {
                available: true,
                chosen: None,
                candidates: Vec::new(),
                fallbacks: Vec::new(),
                notes: Vec::new(),
            },
        );
        save_disk_entries_at(
            &path,
            "ffmpeg version 9.1",
            "renderD128=0x10de:0x2c02",
            &entries,
        )
        .expect("save disk cache");
        let hit = load_disk_entries_at(&path, "ffmpeg version 9.1", "renderD128=0x10de:0x2c02");
        assert_eq!(hit.expect("same fingerprint hits").len(), 1);
        assert!(
            load_disk_entries_at(&path, "ffmpeg version 9.2", "renderD128=0x10de:0x2c02").is_none(),
            "a different FFmpeg build must re-probe"
        );
        assert!(
            load_disk_entries_at(&path, "ffmpeg version 9.1", "renderD129=0x8086:0x9a49").is_none(),
            "different GPU hardware must re-probe"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encoder_args_for_gif_uses_the_palette_filter() {
        let args = encoder_args("gif", 1_000_000, 2.0, 15.0);
        let joined = args.args.join(" ");
        assert!(joined.contains("palettegen=stats_mode=diff"), "{joined}");
        assert!(
            joined.contains("paletteuse=dither=bayer:bayer_scale=5"),
            "{joined}"
        );
        assert!(joined.contains("[out]"), "{joined}");
        assert!(args.pre_input.is_empty());
    }
}
