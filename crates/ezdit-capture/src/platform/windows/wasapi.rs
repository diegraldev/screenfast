//! WASAPI shared-mode loopback capture for system audio.
//!
//! Windows exposes desktop audio by opening the default **render** endpoint with
//! `AUDCLNT_STREAMFLAGS_LOOPBACK`. Every packet carries a QPC timestamp, so blocks land on the
//! same timeline as WGC frames. The worker only copies and converts; encoding happens on the
//! session's writer thread.

use super::protocol::{PcmFormat, SampleEncoding};
use crate::{AudioSink, CaptureError, CapturedAudio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, EDataFlow,
    ERole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::{GUID, IUnknown};

/// CLSID_MMDeviceEnumerator, the entry point for audio endpoints.
const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xbcde_0395_e52f_467c_8e3d_c457_9291_692e);

const E_RENDER: EDataFlow = EDataFlow(0);
const E_CONSOLE: ERole = ERole(0);
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);

struct Endpoint {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: PcmFormat,
}

/// Captures system audio until the stop flag is raised.
pub(crate) fn run(
    mut sink: AudioSink,
    stop: Arc<AtomicBool>,
    origin_qpc: f64,
    ready: Sender<Result<(), CaptureError>>,
) {
    let com = match ensure_com() {
        Ok(com) => com,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let enumerator: IMMDeviceEnumerator = match unsafe {
        CoCreateInstance(&CLSID_MM_DEVICE_ENUMERATOR, None::<&IUnknown>, CLSCTX_ALL)
    } {
        Ok(enumerator) => enumerator,
        Err(error) => {
            let _ = ready.send(Err(win("CoCreateInstance(MMDeviceEnumerator)", error)));
            com.uninitialize();
            return;
        }
    };
    let mut endpoint = match open_loopback(&enumerator) {
        Ok(endpoint) => endpoint,
        Err(error) => {
            let _ = ready.send(Err(error));
            com.uninitialize();
            return;
        }
    };
    // SAFETY: the client was initialised for shared-mode capture above.
    if let Err(error) = unsafe { endpoint.client.Start() } {
        let _ = ready.send(Err(win("IAudioClient::Start", error)));
        com.uninitialize();
        return;
    }
    let _ = ready.send(Ok(()));
    tracing::info!(
        "WASAPI loopback started: {} Hz, {} channel(s), {:?}",
        endpoint.format.rate,
        endpoint.format.channels,
        endpoint.format.encoding
    );

    let mut silent_packets = 0_u64;
    let mut last_delivery = std::time::Instant::now();
    let mut silence_timestamp = 0.0_f64;
    while !stop.load(Ordering::Relaxed) {
        match pump(&mut endpoint, &mut sink, origin_qpc) {
            Ok(outcome) => {
                silent_packets += outcome.silent;
                if outcome.packets > 0 {
                    last_delivery = std::time::Instant::now();
                    silence_timestamp = outcome.end_timestamp;
                }
            }
            Err(error) => tracing::debug!(%error, "loopback packet skipped"),
        }
        // WASAPI loopback delivers no packets while the system is silent
        // (`GetNextPacketSize` stays 0), which used to leave
        // `system-audio.wav` empty and trigger a false "no system audio
        // detected" warning. After 50 ms without a packet, synthesise
        // silent PCM at the endpoint format on the same clock so the take
        // always carries a valid, timeline-aligned system track.
        if last_delivery.elapsed() >= std::time::Duration::from_millis(50) {
            let gap = last_delivery.elapsed().as_secs_f64();
            let frames = (gap * f64::from(endpoint.format.rate)) as usize;
            if frames > 0 {
                let channels = usize::from(endpoint.format.channels);
                sink(CapturedAudio {
                    timestamp: silence_timestamp,
                    sample_rate: endpoint.format.rate,
                    channels: endpoint.format.channels,
                    samples: vec![0.0; frames * channels],
                });
                silence_timestamp += frames as f64 / f64::from(endpoint.format.rate);
                silent_packets += 1;
                last_delivery = std::time::Instant::now();
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(4));
    }

    // SAFETY: the client is still alive; stopping twice is harmless.
    let _ = unsafe { endpoint.client.Stop() };
    tracing::info!("WASAPI loopback stopped ({silent_packets} silent packets)");
    com.uninitialize();
}

fn open_loopback(enumerator: &IMMDeviceEnumerator) -> Result<Endpoint, CaptureError> {
    // SAFETY: the enumerator is live and the flow/role values are valid.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(E_RENDER, E_CONSOLE) }
        .map_err(|error| win("IMMDeviceEnumerator::GetDefaultAudioEndpoint", error))?;
    // SAFETY: `device` is live and `IAudioClient` is a supported activation.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|error| win("IMMDevice::Activate(IAudioClient)", error))?;
    // SAFETY: returns a CoTaskMem allocation owned by us.
    let raw = unsafe { client.GetMixFormat() }
        .map_err(|error| win("IAudioClient::GetMixFormat", error))?;
    // SAFETY: `raw` is a readable WAVEFORMATEX (or WAVEFORMATEXTENSIBLE) while we hold it.
    let format = unsafe { describe_format(raw) };
    let Some(format) = format else {
        // SAFETY: `raw` came from GetMixFormat and is freed exactly once.
        unsafe { CoTaskMemFree(Some(raw.cast())) };
        return Err(CaptureError::Start {
            message: "the default playback device uses a sample format ezdit cannot record. \
                      Change its format in Sound settings and try again."
                .to_owned(),
        });
    };
    // 200 ms shared-mode buffer; loopback needs room to accumulate.
    let buffer_duration = 2_000_000_i64;
    // SAFETY: `raw` is the mix format and stays alive until Initialize copied it.
    let init = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            buffer_duration,
            0,
            raw,
            None,
        )
    };
    // SAFETY: `raw` came from GetMixFormat and is freed exactly once.
    unsafe { CoTaskMemFree(Some(raw.cast())) };
    init.map_err(|error| win("IAudioClient::Initialize(loopback)", error))?;
    // SAFETY: the client was just initialised for capture semantics.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }
        .map_err(|error| win("IAudioClient::GetService(IAudioCaptureClient)", error))?;
    Ok(Endpoint {
        client,
        capture,
        format,
    })
}

unsafe fn describe_format(raw: *mut WAVEFORMATEX) -> Option<PcmFormat> {
    // SAFETY: the caller guarantees `raw` points at a live mix format.
    let base = unsafe { raw.read_unaligned() };
    let channels = base.nChannels;
    let rate = base.nSamplesPerSec;
    if channels == 0 || rate == 0 {
        return None;
    }
    let bits = base.wBitsPerSample;
    let encoding = if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
        // SAFETY: an extensible mix format always carries the full struct.
        let extensible = unsafe { (raw.cast::<WAVEFORMATEXTENSIBLE>()).read_unaligned() };
        // SAFETY: the packed struct may be misaligned, so the GUID is copied out.
        let sub_format: GUID = unsafe { std::ptr::addr_of!(extensible.SubFormat).read_unaligned() };
        if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            SampleEncoding::F32
        } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM {
            encoding_for_bits(bits)?
        } else {
            return None;
        }
    } else if base.wFormatTag == WAVE_FORMAT_IEEE_FLOAT {
        SampleEncoding::F32
    } else {
        encoding_for_bits(bits)?
    };
    Some(PcmFormat {
        rate,
        channels,
        encoding,
    })
}

fn encoding_for_bits(bits: u16) -> Option<SampleEncoding> {
    match bits {
        8 => Some(SampleEncoding::U8),
        16 => Some(SampleEncoding::I16),
        24 => Some(SampleEncoding::I24),
        32 => Some(SampleEncoding::I32),
        _ => None,
    }
}

/// What one [`pump`] pass delivered: packet/silent counts and the timeline
/// end (seconds) of the last packet, for contiguous silence synthesis.
struct PumpOutcome {
    packets: u64,
    silent: u64,
    end_timestamp: f64,
}

/// Moves every queued packet to the sink.
fn pump(
    endpoint: &mut Endpoint,
    sink: &mut AudioSink,
    origin_qpc: f64,
) -> Result<PumpOutcome, CaptureError> {
    let mut packets = 0_u64;
    let mut silent = 0_u64;
    let mut end_timestamp = 0.0_f64;
    loop {
        // SAFETY: the capture client is live for the whole session.
        let available = unsafe { endpoint.capture.GetNextPacketSize() }
            .map_err(|error| win("IAudioCaptureClient::GetNextPacketSize", error))?;
        if available == 0 {
            return Ok(PumpOutcome {
                packets,
                silent,
                end_timestamp,
            });
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut frames = 0_u32;
        let mut flags = 0_u32;
        let mut qpc = 0_u64;
        // SAFETY: all out-parameters are valid stack slots.
        unsafe {
            endpoint
                .capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))
        }
        .map_err(|error| win("IAudioCaptureClient::GetBuffer", error))?;

        let frame_count = frames as usize;
        let mut samples = Vec::with_capacity(frame_count * usize::from(endpoint.format.channels));
        if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
            silent += 1;
            samples.resize(frame_count * usize::from(endpoint.format.channels), 0.0);
        } else {
            let byte_len = frame_count * endpoint.format.block_align();
            // SAFETY: GetBuffer guarantees `data` is readable for
            // `frames * block_align` bytes until ReleaseBuffer.
            let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
            endpoint.format.decode(bytes, &mut samples);
        }
        // SAFETY: the buffer is released exactly once after copying.
        unsafe { endpoint.capture.ReleaseBuffer(frames) }
            .map_err(|error| win("IAudioCaptureClient::ReleaseBuffer", error))?;

        let timestamp = (qpc as f64 / 10_000_000.0 - origin_qpc).max(0.0);
        packets += 1;
        if endpoint.format.rate > 0 {
            end_timestamp = timestamp + frame_count as f64 / f64::from(endpoint.format.rate);
        }
        sink(CapturedAudio {
            timestamp,
            sample_rate: endpoint.format.rate,
            channels: endpoint.format.channels,
            samples,
        });
    }
}

struct ComGuard {
    owns: bool,
}

impl ComGuard {
    fn uninitialize(self) {
        if self.owns {
            // SAFETY: this thread initialised COM on the matching call.
            unsafe { CoUninitialize() };
        }
    }
}

fn ensure_com() -> Result<ComGuard, CaptureError> {
    // SAFETY: no pointers are passed. S_FALSE and RPC_E_CHANGED_MODE mean COM is already usable.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_ok() {
        Ok(ComGuard { owns: true })
    } else if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        Ok(ComGuard { owns: false })
    } else {
        Err(CaptureError::Start {
            message: format!("Windows audio could not initialise on the capture thread ({hr:?})."),
        })
    }
}

fn win(call: &'static str, error: windows::core::Error) -> CaptureError {
    tracing::debug!(call, %error, "WASAPI call failed");
    CaptureError::Start {
        message: format!(
            "system audio could not start because {call} failed: {error}. \
             Check that a playback device is enabled in Sound settings."
        ),
    }
}
