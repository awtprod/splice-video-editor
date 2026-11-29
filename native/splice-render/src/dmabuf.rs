//! Zero-copy import of VAAPI frames as DMA-BUF textures (the stretch goal of the proof of
//! concept; the copying path stays the default and the fallback).
//!
//! FFmpeg maps a VAAPI surface to DRM PRIME with one layer per plane (`R8` + `GR88` for NV12,
//! `R16` + `GR1616` for P010). wgpu-hal 30 imports single-plane DMA-BUFs, so each layer becomes
//! its own texture, which the converter reads exactly like uploaded planes.
//!
//! Known gaps (see the README): the imported image's initial layout is declared as already
//! readable rather than acquired from the foreign queue family, and the decoder's surface is
//! kept alive only by holding the mapping until the conversion has been waited for.

use splice_media::DmabufFrame;
use wgpu::hal;

use crate::{Error, Gpu, Result};

const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}

/// Imports every layer of a mapped frame as a texture: plane 0 full size, the rest at the
/// frame's chroma resolution (4:2:0).
pub fn import(gpu: &Gpu, frame: &DmabufFrame) -> Result<Vec<wgpu::Texture>> {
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
    Ok(textures)
}
