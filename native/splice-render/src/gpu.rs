//! Adapter and device selection.

use serde::Serialize;

use crate::{Error, Result};

/// How to pick the GPU.
#[derive(Clone, Debug, Default)]
pub struct GpuOptions {
    /// Use the software adapter (lavapipe on Linux, WARP on Windows). Also set by
    /// `SPLICE_GPU=software`.
    pub software: bool,
    /// Ask for DMA-BUF import support (Linux, Vulkan) when the adapter has it.
    pub want_dmabuf: bool,
    /// Ask for GPU timestamps (benchmarks, [`crate::GpuTimer`]) when the adapter has them.
    pub timestamps: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct AdapterSummary {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub driver: String,
    pub driver_info: String,
    pub software: bool,
    pub dmabuf_import: bool,
}

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub summary: AdapterSummary,
    /// How a frame's plane textures are bound (group 0 of every compositor pipeline), shared so
    /// a frame's bind group is made once, at upload, and works with every pipeline.
    pub(crate) frame_layout: wgpu::BindGroupLayout,
    /// Nearest, clamp-to-edge: gathers and loads of integer plane textures.
    pub(crate) nearest: wgpu::Sampler,
    /// The compositors' pipelines, each made once ([`crate::pipelines`]).
    pub(crate) pipelines: crate::pipelines::Pipelines,
    /// Set by an application whose window shares this device (see [`Gpu::set_submit_gate`]).
    submit_gate: std::sync::OnceLock<std::sync::Arc<crate::SubmitGate>>,
}

impl Gpu {
    /// Creates a device without a window (headless rendering and tests).
    pub fn new(options: &GpuOptions) -> Result<Gpu> {
        Self::with_instance(Self::instance(None), options, None)
    }

    /// The instance, optionally bound to a display (winit's owned display handle).
    pub fn instance(display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>) -> wgpu::Instance {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle().with_env();
        if std::env::var_os("WGPU_BACKEND").is_none() {
            desc.backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12;
        }
        desc.display = display;
        wgpu::Instance::new(desc)
    }

    pub fn with_instance(
        instance: wgpu::Instance,
        options: &GpuOptions,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<Gpu> {
        let software = options.software || std::env::var("SPLICE_GPU").map(|v| v == "software").unwrap_or(false);
        // SPLICE_GPU_ADAPTER picks an adapter by (part of) its name, e.g. "Intel" or "llvmpipe".
        let wanted = std::env::var("SPLICE_GPU_ADAPTER").ok().filter(|w| !w.is_empty() && !software);
        let adapter = match wanted {
            Some(w) => pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()))
                .into_iter()
                .find(|a| {
                    a.get_info().name.to_lowercase().contains(&w.to_lowercase())
                        && surface.is_none_or(|s| a.is_surface_supported(s))
                })
                .ok_or_else(|| Error::NoAdapter(format!("no adapter named like {w:?}")))?,
            None => pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: software,
                compatible_surface: surface,
                apply_limit_buckets: false,
            }))
            .map_err(|e| Error::NoAdapter(format!("{e} (software adapter requested: {software})")))?,
        };
        let info = adapter.get_info();
        let mut features = wgpu::Features::empty();
        let dmabuf = adapter.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
        if options.want_dmabuf && dmabuf {
            features |= wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        }
        let timestamps = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        if options.timestamps && adapter.features().contains(timestamps) {
            features |= timestamps;
        }
        // wgpu's defaults hold buffers to 256 MiB (storage bindings 128 MiB), which an 8K 4:4:4
        // read-back passes: ask for what the adapter offers.
        let offered = adapter.limits();
        let mut limits = wgpu::Limits::default().using_resolution(offered.clone());
        limits.max_buffer_size = offered.max_buffer_size;
        limits.max_storage_buffer_binding_size = offered.max_storage_buffer_binding_size;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("splice"),
            required_features: features,
            required_limits: limits,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| Error::Device(e.to_string()))?;
        // wgpu's default handler panics on any error outside an error scope. Log instead: the
        // converter and presenter wrap their work in scopes and report errors as `Err`.
        device.on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| log::error!("wgpu: {e}")));
        let summary = AdapterSummary {
            name: info.name.clone(),
            backend: format!("{:?}", info.backend),
            device_type: format!("{:?}", info.device_type),
            driver: info.driver.clone(),
            driver_info: info.driver_info.clone(),
            software: info.device_type == wgpu::DeviceType::Cpu,
            dmabuf_import: options.want_dmabuf && dmabuf,
        };
        let frame_layout = crate::composite::frame_bind_layout(&device);
        let nearest = Self::nearest_sampler(&device);
        Ok(Gpu {
            pipelines: crate::pipelines::Pipelines::new(&device),
            instance,
            adapter,
            device,
            queue,
            summary,
            frame_layout,
            nearest,
            submit_gate: Default::default(),
        })
    }

    /// Wraps a device someone else made (the application's window toolkit), so the engine
    /// renders on the same device and its textures can be shown without a copy. The device
    /// should have been created with `Limits::default().using_resolution(adapter.limits())` or
    /// larger (and the adapter's own `max_buffer_size`, or large pictures are refused with a
    /// message about the card's buffer limit).
    pub fn from_device(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Gpu {
        let info = adapter.get_info();
        let summary = AdapterSummary {
            name: info.name.clone(),
            backend: format!("{:?}", info.backend),
            device_type: format!("{:?}", info.device_type),
            driver: info.driver.clone(),
            driver_info: info.driver_info.clone(),
            software: info.device_type == wgpu::DeviceType::Cpu,
            dmabuf_import: device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF),
        };
        let frame_layout = crate::composite::frame_bind_layout(&device);
        let nearest = Self::nearest_sampler(&device);
        Gpu {
            pipelines: crate::pipelines::Pipelines::new(&device),
            instance,
            adapter,
            device,
            queue,
            summary,
            frame_layout,
            nearest,
            submit_gate: Default::default(),
        }
    }

    /// Makes every [`Gpu::submit`] on another thread wait while `gate` is raised (the window's
    /// surface is being reconfigured). Once per device; false if one was already set.
    pub fn set_submit_gate(&self, gate: std::sync::Arc<crate::SubmitGate>) -> bool {
        self.submit_gate.set(gate).is_ok()
    }

    /// Submits command buffers, after waiting while a [`crate::SubmitGate`] is raised. Every
    /// submission Splice makes goes through here.
    pub fn submit<I: IntoIterator<Item = wgpu::CommandBuffer>>(&self, buffers: I) -> wgpu::SubmissionIndex {
        let _entered = self.submit_gate.get().and_then(|g| g.enter());
        self.queue.submit(buffers)
    }

    fn nearest_sampler(device: &wgpu::Device) -> wgpu::Sampler {
        device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("nearest clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        })
    }

    /// Refuses a single buffer of `bytes` that the graphics card cannot make, in plain words
    /// (instead of wgpu's validation text).
    pub(crate) fn check_buffer(&self, bytes: u64, what: &str) -> Result<()> {
        let most = self.device.limits().max_buffer_size;
        if bytes > most {
            const MIB: u64 = 1 << 20;
            return Err(Error::TooLarge(format!(
                "{what} needs {} MiB of graphics memory in one piece, and this graphics card allows {} MiB",
                bytes.div_ceil(MIB),
                most / MIB
            )));
        }
        Ok(())
    }

    /// Blocks until `submission` (and everything before it) is done; a lost device or a poll
    /// that cannot finish is an error.
    pub fn wait_for(&self, submission: &wgpu::SubmissionIndex) -> Result<()> {
        self.device
            .poll(wgpu::PollType::Wait { submission_index: Some(submission.clone()), timeout: None })
            .map(|_| ())
            .map_err(|e| Error::Device(format!("waiting for the GPU: {e}")))
    }

    /// Blocks until all submitted GPU work is done.
    pub fn wait(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

/// Held by a unit test as long as it has a [`Gpu`]: one at a time. The Vulkan loader looks through
/// its instances without a lock where wgpu gives a thing its name (builds with debug assertions
/// do), and crashes when another test makes or drops one meanwhile.
#[cfg(test)]
pub(crate) fn one_device() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}
