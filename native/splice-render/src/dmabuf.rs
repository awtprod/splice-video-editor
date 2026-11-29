//! Zero-copy import of VAAPI frames as DMA-BUF textures (the stretch goal of the proof of
//! concept; the copying path stays the default and the fallback).
//!
//! FFmpeg maps a VAAPI surface to DRM PRIME with one layer per plane (`R8` + `GR88` for NV12,
//! `R16` + `GR1616` for P010). wgpu-hal 30 imports single-plane DMA-BUFs, so each layer becomes
//! its own texture, which the converter reads exactly like uploaded planes.
//!
//! **Lifetime.** [`import`] takes the mapped frame and returns an [`ImportedFrame`] that owns
//! both the textures and the mapping (which holds a reference to the decoder's surface). The
//! converter records the submission that reads the textures, and dropping the
//! `ImportedFrame` waits for that submission before the textures and then the mapping are
//! released, so the decoder cannot reuse a surface the GPU is still reading.
//!
//! **Not sound yet, hence the off-by-default `zero-copy` feature:** the imported image is
//! declared to be in a readable layout already, instead of being acquired from
//! `VK_QUEUE_FAMILY_FOREIGN_EXT` with a queue-family ownership transfer and an implicit-sync
//! wait on the DMA-BUF's fences. wgpu-hal 30 offers no hook for that acquire barrier. It works
//! on Mesa's ANV (bit-identical to the copy path in the bench), but the Vulkan specification
//! does not promise it. Ship builds leave the feature off and use the copying path.

use splice_media::DmabufFrame;
use wgpu::hal;

use crate::{Error, Gpu, Result};

/// A mapped hardware frame imported as textures. Owns the mapping; see the module docs.
pub struct ImportedFrame {
    // Field order is drop order: textures before the mapping that backs them.
    textures: Vec<wgpu::Texture>,
    device: wgpu::Device,
    last_use: Option<wgpu::SubmissionIndex>,
    frame: DmabufFrame,
}

impl ImportedFrame {
    pub fn textures(&self) -> Vec<&wgpu::Texture> {
        self.textures.iter().collect()
    }

    pub fn frame(&self) -> &DmabufFrame {
        &self.frame
    }

    /// Records a submission that reads the textures; dropping waits for it.
    pub fn used_by(&mut self, submission: wgpu::SubmissionIndex) {
        self.last_use = Some(submission);
    }
}

impl Drop for ImportedFrame {
    fn drop(&mut self) {
        if let Some(index) = self.last_use.take() {
            let _ = self.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        }
    }
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}

/// Imports every layer of a mapped frame as a texture: plane 0 full size, the rest at the
/// frame's chroma resolution (4:2:0). The returned frame owns the mapping.
pub fn import(gpu: &Gpu, frame: DmabufFrame) -> Result<ImportedFrame> {
    crate::convert::check_size(gpu, frame.width, frame.height)?;
    if !gpu.summary.dmabuf_import {
        return Err(Error::Unsupported("the device has no DMA-BUF import (VK_EXT_external_memory_dma_buf)".into()));
    }
    let mut textures = Vec::new();
    for (i, plane) in frame.planes.iter().enumerate() {
        let (format, divisor) = match plane.drm_format {
            f if f == fourcc(b"R8  ") => (wgpu::TextureFormat::R8Uint, if i == 0 { 1 } else { 2 }),
            f if f == fourcc(b"GR88") => (wgpu::TextureFormat::Rg8Uint, 2),
            f if f == fourcc(b"R16 ") => (wgpu::TextureFormat::R16Uint, if i == 0 { 1 } else { 2 }),
            f if f == fourcc(b"GR32") => (wgpu::TextureFormat::Rg16Uint, 2),
            other => return Err(Error::Unsupported(format!("DRM format {:?}", other.to_le_bytes()))),
        };
        let size = wgpu::Extent3d {
            width: frame.width.div_ceil(divisor),
            height: frame.height.div_ceil(divisor),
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
        let fd = plane.fd.try_clone().map_err(|e| Error::Unsupported(format!("dup DMA-BUF fd: {e}")))?;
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
                .texture_from_dmabuf_fd(fd, &hal_desc, plane.modifier, plane.pitch, plane.offset)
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
        // descriptor. The decoder finished writing it (av_hwframe_map synchronises the surface),
        // so it is declared initialised and readable (`RESOURCE`) rather than to be cleared.
        let texture = unsafe {
            gpu.device.create_texture_from_hal::<hal::api::Vulkan>(hal_texture, &desc, wgpu::TextureUses::RESOURCE)
        };
        textures.push(texture);
    }
    Ok(ImportedFrame { textures, device: gpu.device.clone(), last_use: None, frame })
}
