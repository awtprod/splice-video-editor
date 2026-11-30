//! Zero-copy import of VAAPI frames as DMA-BUF plane textures (Linux, Vulkan), behind the
//! off-by-default `zero-copy` feature. The copying path ([`crate::Uploader`]) stays the default
//! and the fallback.
//!
//! [`import_frame`] takes a decoded frame that is still a VAAPI surface
//! ([`splice_media::Pixels::Hardware`], from `VideoOptions::hardware_frames`), maps it to DRM
//! PRIME (one DMA-BUF layer per plane: `R8` + `GR88` for NV12, `R16` + `GR1616` for P010),
//! imports each layer with `wgpu-hal`'s `texture_from_dmabuf_fd`, and returns a [`GpuFrame`]
//! that the compositor reads exactly like uploaded planes.
//!
//! **Lifetime.** The `GpuFrame` owns the mapping, which holds a reference to the decoder's
//! surface. The compositor records each submission that reads the frame; dropping the frame
//! waits for the last one, releases the images back to the external owner (below), and only
//! then drops the textures and the mapping, so the decoder never reuses a surface the GPU may
//! still read.
//!
//! **Ownership.** Before the first read the images are acquired from `VK_QUEUE_FAMILY_EXTERNAL`
//! with a queue-family ownership transfer (layout `GENERAL` → `SHADER_READ_ONLY_OPTIMAL`, the
//! layout wgpu then tracks them in), and released back after the last read (→ `GENERAL`). Both
//! barriers are recorded with raw Vulkan on wgpu's own queue, from the thread that submits to
//! it. Writes by the decoder are complete before import: `av_hwframe_map` with `READ`
//! synchronises the VAAPI surface (`vaSyncSurface`) on the CPU, so there are no pending implicit
//! fences to wait on.
//!
//! **What is still not by the book**: a VAAPI driver is a *foreign* owner, for which Vulkan has
//! `VK_QUEUE_FAMILY_FOREIGN_EXT` (`VK_EXT_queue_family_foreign`); wgpu-hal 30 does not enable
//! that extension, so the transfer uses the core `EXTERNAL` family. Mesa's ANV treats them
//! alike, and the picture is identical to the copying path's (`splice-player --bench
//! --zero-copy`), but other drivers may differ, which is why the feature stays off by default.

use ash::vk;
use splice_media::{DmabufFrame, VideoFrame};
use wgpu::hal;

use crate::upload::GpuFrame;
use crate::{Error, Gpu, Result};

const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}

/// What an imported frame keeps alive: the textures (clones, so the images outlive the release
/// barrier) and the mapping, released in that order.
struct Imported {
    textures: Vec<wgpu::Texture>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    _frame: DmabufFrame,
}

impl Drop for Imported {
    fn drop(&mut self) {
        // The GpuFrame has waited for the last submission that read the textures. The queue is
        // not used concurrently: `import_frame`'s caller promised to drop the frame on the
        // only thread submitting to it.
        if let Err(e) = transfer(&self.device, &self.queue, &self.textures, Transfer::Release) {
            log::warn!("DMA-BUF release: {e}");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transfer {
    Acquire,
    Release,
}

/// Records and submits a queue-family ownership transfer of every texture's image between
/// `VK_QUEUE_FAMILY_EXTERNAL` and wgpu's queue family, and waits for it.
fn transfer(device: &wgpu::Device, queue: &wgpu::Queue, textures: &[wgpu::Texture], dir: Transfer) -> Result<()> {
    let vkerr = |what: &str, e: vk::Result| Error::Device(format!("{what}: {e}"));
    // SAFETY: the device and queue are Vulkan (checked by `as_hal` returning `Some`); the raw
    // handles are used while the guards are held. Every object created here (pool, command
    // buffer, fence) is destroyed before returning, after the fence has signalled. The images
    // are alive (the caller holds their textures). The submission goes to wgpu's queue from the
    // thread that submits to it, so the queue is not used concurrently, and queue submission
    // order places the barrier after earlier reads and before later ones.
    unsafe {
        let hal_device =
            device.as_hal::<hal::api::Vulkan>().ok_or_else(|| Error::Unsupported("not a Vulkan device".into()))?;
        let hal_queue =
            queue.as_hal::<hal::api::Vulkan>().ok_or_else(|| Error::Unsupported("not a Vulkan queue".into()))?;
        let dev = hal_device.raw_device();
        let family = hal_device.queue_family_index();
        let mut images = Vec::with_capacity(textures.len());
        for t in textures {
            let h = t.as_hal::<hal::api::Vulkan>().ok_or_else(|| Error::Unsupported("not a Vulkan texture".into()))?;
            images.push(h.raw_handle());
        }
        let range =
            vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
        let barriers: Vec<vk::ImageMemoryBarrier<'_>> = images
            .iter()
            .map(|&image| {
                let b = vk::ImageMemoryBarrier::default().image(image).subresource_range(range);
                match dir {
                    Transfer::Acquire => b
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::SHADER_READ)
                        .old_layout(vk::ImageLayout::GENERAL)
                        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                        .dst_queue_family_index(family),
                    Transfer::Release => b
                        .src_access_mask(vk::AccessFlags::SHADER_READ)
                        .dst_access_mask(vk::AccessFlags::empty())
                        .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_queue_family_index(family)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL),
                }
            })
            .collect();
        let (src_stage, dst_stage) = match dir {
            Transfer::Acquire => (vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::FRAGMENT_SHADER),
            Transfer::Release => (vk::PipelineStageFlags::FRAGMENT_SHADER, vk::PipelineStageFlags::BOTTOM_OF_PIPE),
        };
        let pool = dev
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )
            .map_err(|e| vkerr("command pool", e))?;
        let result = (|| {
            let cb = dev
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(|e| vkerr("command buffer", e))?[0];
            dev.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vkerr("begin", e))?;
            dev.cmd_pipeline_barrier(cb, src_stage, dst_stage, vk::DependencyFlags::empty(), &[], &[], &barriers);
            dev.end_command_buffer(cb).map_err(|e| vkerr("end", e))?;
            let fence = dev.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|e| vkerr("fence", e))?;
            let cbs = [cb];
            let submitted = dev
                .queue_submit(hal_queue.as_raw(), &[vk::SubmitInfo::default().command_buffers(&cbs)], fence)
                .map_err(|e| vkerr("submit", e))
                .and_then(|()| dev.wait_for_fences(&[fence], true, u64::MAX).map_err(|e| vkerr("wait", e)));
            dev.destroy_fence(fence, None);
            submitted
        })();
        dev.destroy_command_pool(pool, None);
        result
    }
}

/// Imports a VAAPI frame's surface as plane textures without copying. Fails (and the caller
/// uploads instead) when the frame is not a hardware surface, the device cannot import
/// DMA-BUFs, or a layer has a format this does not handle.
///
/// # Safety
///
/// The ownership transfers are raw `vkQueueSubmit` calls on wgpu's queue, which Vulkan requires
/// to be externally synchronised, and wgpu offers no lock to take for it. The caller must make
/// sure that **no other thread submits to `gpu.queue` (or polls `gpu.device` in a way that
/// submits) while this function runs, and while the returned frame is dropped** (its drop
/// submits the release barrier). In practice: import, composite and drop frames on the one
/// thread that renders. The feature stays off by default until wgpu-hal offers a way to do this
/// soundly.
pub unsafe fn import_frame(gpu: &Gpu, frame: &VideoFrame) -> Result<GpuFrame> {
    crate::convert::check_size(gpu, frame.width, frame.height)?;
    if !gpu.summary.dmabuf_import {
        return Err(Error::Unsupported("the device has no DMA-BUF import (VK_EXT_external_memory_dma_buf)".into()));
    }
    let surface = frame.hardware().ok_or_else(|| Error::Unsupported("not a hardware frame".into()))?;
    let mapped = surface.map_dmabuf().map_err(|e| Error::Unsupported(format!("DRM PRIME map: {e}")))?;
    let mut textures = Vec::new();
    for (i, plane) in mapped.planes().iter().enumerate() {
        let (format, divisor) = match plane.drm_format() {
            f if f == fourcc(b"R8  ") => (wgpu::TextureFormat::R8Uint, if i == 0 { 1 } else { 2 }),
            f if f == fourcc(b"GR88") => (wgpu::TextureFormat::Rg8Uint, 2),
            f if f == fourcc(b"R16 ") => (wgpu::TextureFormat::R16Uint, if i == 0 { 1 } else { 2 }),
            f if f == fourcc(b"GR32") => (wgpu::TextureFormat::Rg16Uint, 2),
            other => return Err(Error::Unsupported(format!("DRM format {:?}", other.to_le_bytes()))),
        };
        let size = wgpu::Extent3d {
            width: mapped.width().div_ceil(divisor),
            height: mapped.height().div_ceil(divisor),
            depth_or_array_layers: 1,
        };
        let hal_desc = hal::TextureDescriptor {
            label: Some("dmabuf plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUses::RESOURCE,
            memory_flags: hal::MemoryFlags::empty(),
            view_formats: vec![],
        };
        let fd = plane.fd().try_clone_to_owned().map_err(|e| Error::Unsupported(format!("dup DMA-BUF fd: {e}")))?;
        // SAFETY: the device was created with VULKAN_EXTERNAL_MEMORY_DMA_BUF (checked above via
        // the summary). `fd` is a DMA-BUF of the decoded surface; `hal_desc`, the modifier, pitch
        // and offset come from FFmpeg's DRM PRIME descriptor of that same layer, as
        // texture_from_dmabuf_fd requires. wgpu-hal takes ownership of `fd`.
        let hal_texture = unsafe {
            let device = gpu
                .device
                .as_hal::<hal::api::Vulkan>()
                .ok_or_else(|| Error::Unsupported("not a Vulkan device".into()))?;
            device
                .texture_from_dmabuf_fd(fd, &hal_desc, plane.modifier(), plane.pitch(), plane.offset())
                .map_err(|e| Error::Device(format!("DMA-BUF import: {e:?}")))?
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("dmabuf plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY: `hal_texture` was just created on this device's Vulkan backend with a matching
        // descriptor. It is declared to be in the `RESOURCE` state (SHADER_READ_ONLY_OPTIMAL),
        // which the acquire barrier below puts it in before any wgpu submission reads it.
        let texture = unsafe {
            gpu.device.create_texture_from_hal::<hal::api::Vulkan>(hal_texture, &desc, wgpu::TextureUses::RESOURCE)
        };
        textures.push(texture);
    }
    transfer(&gpu.device, &gpu.queue, &textures, Transfer::Acquire)?;
    let keep =
        Imported { textures: textures.clone(), device: gpu.device.clone(), queue: gpu.queue.clone(), _frame: mapped };
    let mut g = GpuFrame::from_textures(
        gpu,
        textures,
        frame.layout.clone(),
        frame.color,
        frame.width,
        frame.height,
        frame.frame_number,
        Some(Box::new(keep)),
    )?;
    g.alpha = frame.alpha;
    g.sample_aspect_ratio = frame.sample_aspect_ratio;
    Ok(g)
}
