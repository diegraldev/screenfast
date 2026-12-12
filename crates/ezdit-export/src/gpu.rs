//! GPU NV12 conversion and triple-buffered readback.
//!
//! Spike S3 validated the design: the compositor renders RGBA into an offscreen target, two
//! compute passes write packed BT.709 NV12 into one storage buffer, and a 2-slot
//! double-buffered staging ring keeps mapping, encoding and submission overlapped: frame
//! `i`'s render+copy is submitted into slot `i % 2` *before* slot `(i - 1) % 2` is mapped,
//! copied out and piped to FFmpeg, so the GPU conversion of the next frame runs while the
//! CPU hands the previous one to the encoder. One tight `memcpy` per frame reaches it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::ExportError;

/// Staging slots in the double-buffered readback ring: while slot A is being
/// mapped and copied to the encoder, slot B is already receiving frame `i`'s
/// GPU conversion. Two slots are enough because every queue submission is
/// ordered — the conversion for frame `i` is queued before the compositor
/// pass for frame `i + 1` overwrites the shared offscreen target.
const SLOTS: usize = 2;

struct MapState {
    done: AtomicUsize,
    failed: AtomicBool,
}

struct Slot {
    nv12: wgpu::Buffer,
    staging: wgpu::Buffer,
    y_bind_group: wgpu::BindGroup,
    uv_bind_group: wgpu::BindGroup,
    mapped: Arc<MapState>,
    in_flight: bool,
    /// Queue submission that produced this slot's frame; lets a forced drain
    /// wait for exactly this slot instead of every submission in flight
    /// (including the compositor pass just queued for the next frame).
    submission: Option<wgpu::SubmissionIndex>,
}

/// Converts the compositor's RGBA target into NV12 and reads it back asynchronously.
pub struct Nv12Pipeline {
    device: wgpu::Device,
    queue: wgpu::Queue,
    width: u32,
    height: u32,
    frame_bytes: usize,
    y_pipeline: wgpu::ComputePipeline,
    uv_pipeline: wgpu::ComputePipeline,
    slots: Vec<Slot>,
}

impl Nv12Pipeline {
    /// Creates the conversion pipelines and readback slots.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) -> Result<Self, ExportError> {
        if !width.is_multiple_of(4) || !height.is_multiple_of(2) {
            return Err(ExportError::Setup {
                message: format!(
                    "NV12 packing needs a width multiple of 4 and an even height, got {width}×{height}."
                ),
            });
        }
        let y_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-export-convert-y"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/convert_y.wgsl").into()),
        });
        let uv_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-export-convert-uv"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/convert_uv.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-export-convert-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let y_pipeline = compute_pipeline(device, &y_module, &layout, "ezdit-export-nv12-y");
        let uv_pipeline = compute_pipeline(device, &uv_module, &layout, "ezdit-export-nv12-uv");

        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| ExportError::Setup {
                message: "The export frame is too large for this GPU.".to_owned(),
            })?;
        let frame_bytes = pixels.checked_mul(3).ok_or_else(|| ExportError::Setup {
            message: "The export frame is too large for this GPU.".to_owned(),
        })? / 2;
        let mut slots = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            let nv12 = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ezdit-export-nv12"),
                size: frame_bytes as wgpu::BufferAddress,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let staging = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ezdit-export-readback"),
                size: frame_bytes as wgpu::BufferAddress,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let y_bind_group = convert_bind_group(device, &layout, view, &nv12, "y");
            let uv_bind_group = convert_bind_group(device, &layout, view, &nv12, "uv");
            slots.push(Slot {
                nv12,
                staging,
                y_bind_group,
                uv_bind_group,
                mapped: Arc::new(MapState {
                    done: AtomicUsize::new(0),
                    failed: AtomicBool::new(false),
                }),
                in_flight: false,
                submission: None,
            });
        }

        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            width,
            height,
            frame_bytes,
            y_pipeline,
            uv_pipeline,
            slots,
        })
    }

    /// Size of one tight NV12 frame in bytes.
    #[must_use]
    pub fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// `(width, height)` this pipeline was built for.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Drops every in-flight slot so the pipeline can be reused after a failed
    /// encode attempt (e.g. before retrying with the next encoder candidate).
    /// Waits for the GPU first, so no map callback can fire into a reused slot.
    pub fn reset(&mut self) {
        let _ = self.wait_idle();
        for slot in &mut self.slots {
            if slot.in_flight
                && slot.mapped.done.load(Ordering::SeqCst) == 1
                && !slot.mapped.failed.load(Ordering::SeqCst)
            {
                slot.staging.unmap();
            }
            slot.in_flight = false;
            slot.submission = None;
            slot.mapped.done.store(0, Ordering::SeqCst);
            slot.mapped.failed.store(false, Ordering::SeqCst);
        }
    }

    /// Index of a slot that is not in flight, if any.
    #[must_use]
    pub fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|slot| !slot.in_flight)
    }

    /// Number of frames currently submitted to the GPU.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.slots.iter().filter(|slot| slot.in_flight).count()
    }

    /// Records the conversion pass and copies NV12 into a staging buffer.
    pub fn submit(&mut self, slot: usize, view: &wgpu::TextureView) -> Result<(), ExportError> {
        let (width, height, frame_bytes) = (self.width, self.height, self.frame_bytes as u64);
        let y_pipeline = &self.y_pipeline;
        let uv_pipeline = &self.uv_pipeline;
        let slot_ref = self.slots.get_mut(slot).ok_or_else(|| ExportError::Setup {
            message: "The export readback slot does not exist.".to_owned(),
        })?;
        if slot_ref.in_flight {
            return Err(ExportError::Setup {
                message: "The export readback slot is already in flight.".to_owned(),
            });
        }
        // Bind groups were created for the target view that was passed to `new`.
        let _ = view;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ezdit-export-convert"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ezdit-export-convert-y"),
                timestamp_writes: None,
            });
            pass.set_pipeline(y_pipeline);
            pass.set_bind_group(0, &slot_ref.y_bind_group, &[]);
            pass.dispatch_workgroups(width.div_ceil(64), height.div_ceil(16), 1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ezdit-export-convert-uv"),
                timestamp_writes: None,
            });
            pass.set_pipeline(uv_pipeline);
            pass.set_bind_group(0, &slot_ref.uv_bind_group, &[]);
            pass.dispatch_workgroups((width / 2).div_ceil(32), (height / 2).div_ceil(16), 1);
        }
        encoder.copy_buffer_to_buffer(&slot_ref.nv12, 0, &slot_ref.staging, 0, frame_bytes);
        slot_ref.mapped.done.store(0, Ordering::SeqCst);
        slot_ref.mapped.failed.store(false, Ordering::SeqCst);
        slot_ref.submission = Some(self.queue.submit(Some(encoder.finish())));

        let state = Arc::clone(&slot_ref.mapped);
        slot_ref
            .staging
            .map_async(wgpu::MapMode::Read, .., move |result| {
                if result.is_err() {
                    state.failed.store(true, Ordering::SeqCst);
                }
                state.done.fetch_add(1, Ordering::SeqCst);
            });
        slot_ref.in_flight = true;
        Ok(())
    }

    /// Non-blocking poll that also fires map callbacks.
    pub fn poll(&self) -> Result<(), ExportError> {
        self.device
            .poll(wgpu::PollType::Poll)
            .map(|_| ())
            .map_err(|error| ExportError::Setup {
                message: format!("The GPU readback poll failed: {error}"),
            })
    }

    /// Blocks until one slot's conversion submission is done (its map
    /// callback fires during the poll). Unlike [`Self::wait_idle`] this does
    /// not wait for later submissions — e.g. the compositor pass for the
    /// frame currently being rendered — so a forced drain of the oldest
    /// slot does not serialize the whole queue behind it.
    pub fn wait_slot(&self, slot: usize) -> Result<(), ExportError> {
        let Some(slot_ref) = self.slots.get(slot) else {
            return Err(ExportError::Setup {
                message: "The export readback slot does not exist.".to_owned(),
            });
        };
        let Some(submission) = slot_ref.submission.clone() else {
            return Ok(());
        };
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map(|_| ())
            .map_err(|error| ExportError::Setup {
                message: format!("Waiting for the GPU readback failed: {error}"),
            })
    }

    /// Blocks until all submitted work, including mapping, is done.
    pub fn wait_idle(&self) -> Result<(), ExportError> {
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map(|_| ())
            .map_err(|error| ExportError::Setup {
                message: format!("Waiting for the GPU readback failed: {error}"),
            })
    }

    /// True when the slot's staging buffer is mapped.
    #[must_use]
    pub fn is_ready(&self, slot: usize) -> bool {
        self.slots
            .get(slot)
            .is_some_and(|slot| slot.in_flight && slot.mapped.done.load(Ordering::SeqCst) == 1)
    }

    /// True when the slot's mapping callback failed.
    #[must_use]
    pub fn failed(&self, slot: usize) -> bool {
        self.slots
            .get(slot)
            .is_some_and(|slot| slot.mapped.failed.load(Ordering::SeqCst))
    }

    /// Copies a mapped NV12 frame into `out` and frees the slot.
    pub fn write_frame(&mut self, slot: usize, out: &mut Vec<u8>) -> Result<(), ExportError> {
        let frame_bytes = self.frame_bytes;
        let slot_ref = self.slots.get_mut(slot).ok_or_else(|| ExportError::Setup {
            message: "The export readback slot does not exist.".to_owned(),
        })?;
        if !slot_ref.in_flight || slot_ref.mapped.done.load(Ordering::SeqCst) != 1 {
            return Err(ExportError::Setup {
                message: "The GPU readback slot is not ready.".to_owned(),
            });
        }
        if slot_ref.mapped.failed.load(Ordering::SeqCst) {
            return Err(ExportError::Setup {
                message: "The GPU readback mapping failed.".to_owned(),
            });
        }
        out.clear();
        out.reserve(frame_bytes);
        let mapped = slot_ref
            .staging
            .get_mapped_range(..)
            .map_err(|error| ExportError::Setup {
                message: format!("Could not read the GPU staging buffer: {error}"),
            })?;
        out.extend_from_slice(&mapped[..frame_bytes.min(mapped.len())]);
        drop(mapped);
        slot_ref.staging.unmap();
        slot_ref.in_flight = false;
        slot_ref.submission = None;
        Ok(())
    }
}

fn convert_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    src: &wgpu::TextureView,
    dst: &wgpu::Buffer,
    label: &str,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(src),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: dst.as_entire_binding(),
            },
        ],
    })
}

fn compute_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::BindGroupLayout,
    label: &str,
) -> wgpu::ComputePipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    })
}
