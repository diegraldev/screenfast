//! Headless wgpu device creation.
//!
//! The app supplies the device created by Rune's window surface; tests and export use
//! [`GpuContext::new`] to get one without a window. `wgpu` picks the best adapter for the
//! platform and falls back to a software driver (lavapipe/SwiftShader) when none is present.

use crate::RenderError;

/// A wgpu device, queue and adapter summary.
///
/// The compositor borrows only the device and queue; the context keeps the adapter alive for
/// tests and diagnostics.
pub struct GpuContext {
    /// Instance used to create the adapter.
    pub instance: wgpu::Instance,
    /// Adapter selected for this process.
    pub adapter: wgpu::Adapter,
    /// Device used by every pass.
    pub device: wgpu::Device,
    /// Queue used for uploads and command submission.
    pub queue: wgpu::Queue,
    /// Human-readable adapter name, backend and device type.
    pub summary: String,
}

impl GpuContext {
    /// Creates a headless context with the default high-performance adapter.
    ///
    /// Falls back to [`Self::new_software`] when no hardware adapter is available, so the
    /// documented software driver (lavapipe/SwiftShader) is used on headless machines instead of
    /// failing outright.
    pub fn new() -> Result<Self, RenderError> {
        match Self::with_options(wgpu::PowerPreference::HighPerformance, false) {
            Ok(context) => Ok(context),
            Err(_) => Self::new_software(),
        }
    }

    /// Creates a headless context that prefers a software adapter, for deterministic tests.
    pub fn new_software() -> Result<Self, RenderError> {
        Self::with_options(wgpu::PowerPreference::LowPower, true)
    }

    fn with_options(
        power_preference: wgpu::PowerPreference,
        force_fallback_adapter: bool,
    ) -> Result<Self, RenderError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference,
            force_fallback_adapter,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|_| RenderError::NoAdapter)?;
        let info = adapter.get_info();
        let summary = format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ezdit-render"),
            ..Default::default()
        }))
        .map_err(|error| RenderError::Setup {
            message: error.to_string(),
        })?;
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            summary,
        })
    }

    /// Splits the context into the handles the compositor needs.
    #[must_use]
    pub fn parts(&self) -> (wgpu::Device, wgpu::Queue) {
        (self.device.clone(), self.queue.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_device_is_available() {
        let context = GpuContext::new().expect("a headless adapter is required for render tests");
        assert!(!context.summary.is_empty());
    }
}
