//! Masks that were worked out of a layer's own picture ([`crate::fx::MaskShape::Map`]): how much of
//! each place of the *source's* picture they take, as a small picture that is sampled between its
//! points. Whoever draws has made it from what was analysed; feather, expansion and what belongs to
//! a depth are in it already, so here it is one number a pixel.
//!
//! It lies on the source, not on what is drawn: a pixel of the output is taken through the
//! transform, the lens correction and the stabilisation to where it comes from, in every stage that
//! reads masks (the layer's own draw, the corrections' windows, what is hidden, and the composite
//! of what [`crate::finish`] made). A layer without one has the shader it always had.

use std::sync::atomic::{AtomicU64, Ordering};

use half::f16;
use half::slice::HalfFloatSliceExt as _;

use crate::fx::{Mask, MaskShape};
use crate::{Error, Gpu, Result};

/// The widest and highest a map is.
pub const LARGEST: u32 = 4096;
/// Layers' maps kept on the GPU.
const KEPT: usize = 16;

/// What a map takes of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// A person or a thing.
    Subject,
    /// What lies between two distances; an open end goes on to whatever is nearer, or farther.
    Depth { near_open: bool, far_open: bool },
}

impl Taken {
    /// **The one rule of what a blur is for.** Only what plainly is a background is blurred for its look:
    /// all but a subject, what is farther than something, or all but what is nearer than something. All else is
    /// hidden ([`crate::finish`]): a depth between two distances both ways round (outside it lies what is in
    /// front, too), one with both ends open, and whatever has colours picked in it.
    ///
    /// `turned`: all but that is selected (the window's invert or the correction's, not both);
    /// `colours`: some colours of it only, or all but those.
    pub fn is_ground(self, turned: bool, colours: bool) -> bool {
        let plainly = match self {
            Taken::Subject => turned,
            Taken::Depth { near_open: false, far_open: true } => !turned,
            Taken::Depth { near_open: true, far_open: false } => turned,
            Taken::Depth { .. } => false,
        };
        plainly && !colours
    }
}

/// How much of each place of a picture a mask takes, 0..1. The samples lie at the middles of equal
/// parts of the picture, whatever its size.
#[derive(Debug)]
pub struct Coverage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    data: Vec<f16>,
    /// What it takes, as far as that was said ([`Coverage::taking`]).
    pub(crate) taken: Option<Taken>,
    id: u64,
}

impl PartialEq for Coverage {
    fn eq(&self, o: &Coverage) -> bool {
        self.id == o.id || (self.width, self.taken, &self.data) == (o.width, o.taken, &o.data)
    }
}

impl Coverage {
    /// `data` by rows (each 0..1).
    pub fn new(width: u32, height: u32, data: &[f32]) -> Result<Coverage> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let fair = |n: u32| (1..=LARGEST).contains(&n);
        if !fair(width) || !fair(height) || data.len() != width as usize * height as usize {
            return Err(Error::Unsupported(format!("a map of {width}×{height} with {} values", data.len())));
        }
        let data = data.iter().map(|v| f16::from_f32(v.clamp(0.0, 1.0))).collect();
        Ok(Coverage { width, height, data, taken: None, id: NEXT.fetch_add(1, Ordering::Relaxed) })
    }

    /// Says what it takes: by that a blur of it is made for its look or to hide it ([`Taken::is_ground`]).
    pub fn taking(self, taken: Taken) -> Coverage {
        Coverage { taken: Some(taken), ..self }
    }

    /// Its samples across and down.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// How much is taken at `u, v` (0..1) of the picture, as the shader reads it.
    pub fn at(&self, u: f64, v: f64) -> f64 {
        let place = |p: f64, n: u32| {
            let q = (p * f64::from(n) - 0.5).clamp(0.0, f64::from(n - 1));
            (q as usize, (q as usize + 1).min(n as usize - 1), q.fract())
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (place(u, self.width), place(v, self.height));
        let of = |x: usize, y: usize| self.data[y * self.width as usize + x].to_f64();
        let row = |y: usize| of(x0, y) + (of(x1, y) - of(x0, y)) * fx;
        row(y0) + (row(y1) - row(y0)) * fy
    }
}

pub(crate) fn is(m: &Mask) -> bool {
    matches!(m.shape, MaskShape::Map(_))
}

pub(crate) fn in_windows(c: &crate::LayerColour) -> bool {
    c.secondaries.iter().flat_map(|s| &s.list).filter_map(|s| s.window.as_ref()).any(is)
}

/// The maps a layer's masks and windows read, each once: their places in its texture.
pub(crate) fn of<'a>(layer: &'a crate::Layer<'_>) -> Vec<&'a Coverage> {
    let own = layer.fx.iter().flat_map(|f| &f.masks);
    let colour = layer.colour.iter().filter_map(|c| c.secondaries.as_ref());
    let mut out: Vec<&Coverage> = Vec::new();
    for m in own.chain(colour.flat_map(|s| &s.list).filter_map(|s| s.window.as_ref())) {
        if let MaskShape::Map(Some(c)) = &m.shape
            && !out.iter().any(|o| std::ptr::eq(*o, &**c))
        {
            out.push(c);
        }
    }
    out
}

/// `map_at(size, n)`: map `n` of the layer, `size` samples large, at the place in the source's
/// picture in `map_uv` (set it first).
pub(crate) const FNS: &str = r#"
@group(3) @binding(1) var maps: texture_2d_array<f32>;
var<private> map_uv: vec2<f32>;
fn map_at(size: vec2<f32>, n: i32) -> f32 {
    let q = clamp(map_uv * size - vec2<f32>(0.5), vec2<f32>(0.0), size - vec2<f32>(1.0));
    let a = vec2<i32>(q);
    let b = min(a + vec2<i32>(1), vec2<i32>(size) - vec2<i32>(1));
    let f = q - floor(q);
    let above = mix(textureLoad(maps, a, n, 0).x, textureLoad(maps, vec2<i32>(b.x, a.y), n, 0).x, f.x);
    let below = mix(textureLoad(maps, vec2<i32>(a.x, b.y), n, 0).x, textureLoad(maps, b, n, 0).x, f.x);
    return mix(above, below, f.y);
}
"#;

/// What `fx_mask` does with one (`A`, `B` and `C` as [`crate::fx::write_masks`] writes them).
pub(crate) const BRANCH: &str = r#"    if (C.x > 2.5) {
        var m = map_at(A.xy, i32(C.w));
        if (C.y > 0.5) { m = 1.0 - m; }
        return m * B.w;
    }
"#;

/// The maps on the GPU, one texture (an array) for each layer's.
pub(crate) struct Textures {
    none: wgpu::TextureView,
    /// By which maps they are, the one used last at the end.
    held: Vec<(Vec<u64>, wgpu::TextureView)>,
}

impl Textures {
    pub(crate) fn new(gpu: &Gpu) -> Textures {
        Textures { none: Self::texture(gpu, 1, 1, 1).1, held: Vec::new() }
    }

    /// For a layer that reads none.
    pub(crate) fn none(&self) -> &wgpu::TextureView {
        &self.none
    }

    fn texture(gpu: &Gpu, width: u32, height: u32, layers: u32) -> (wgpu::Texture, wgpu::TextureView) {
        let t = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("maps"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: layers },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = t.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        (t, view)
    }

    /// The texture of `maps` (at least one), in their order.
    pub(crate) fn get(&mut self, gpu: &Gpu, maps: &[&Coverage]) -> wgpu::TextureView {
        let ids: Vec<u64> = maps.iter().map(|m| m.id).collect();
        if let Some(at) = self.held.iter().position(|(i, _)| *i == ids) {
            let entry = self.held.remove(at);
            self.held.push(entry);
        } else {
            let side = |f: fn(&Coverage) -> u32| maps.iter().map(|m| f(m)).max().unwrap_or(1);
            let (texture, view) = Self::texture(gpu, side(|m| m.width), side(|m| m.height), maps.len() as u32);
            for (z, m) in maps.iter().enumerate() {
                gpu.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x: 0, y: 0, z: z as u32 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    bytemuck::cast_slice(m.data.reinterpret_cast()),
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(2 * m.width),
                        rows_per_image: Some(m.height),
                    },
                    wgpu::Extent3d { width: m.width, height: m.height, depth_or_array_layers: 1 },
                );
            }
            if self.held.len() >= KEPT {
                self.held.remove(0);
            }
            self.held.push((ids, view));
        }
        self.held.last().expect("put there").1.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_read_between_its_samples_and_goes_on_past_its_edge() {
        let c = Coverage::new(2, 1, &[0.0, 1.0]).unwrap();
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a} {b}");
        near(c.at(0.25, 0.5), 0.0);
        near(c.at(0.5, 0.0), 0.5);
        near(c.at(0.75, 1.0), 1.0);
        near(c.at(7.0, 0.5), 1.0);
        near(c.at(-7.0, 0.5), 0.0);
        assert!(Coverage::new(2, 2, &[0.0; 3]).is_err());
        assert!(Coverage::new(LARGEST + 1, 1, &[0.0; LARGEST as usize + 1]).is_err());
    }

    #[test]
    fn a_mask_whose_map_is_not_there_selects_nothing_inverted_or_not() {
        let m = |map, invert| Mask {
            shape: MaskShape::Map(map),
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            angle: 0.0,
            feather: 0.0,
            expansion: 0.0,
            opacity: 0.5,
            invert,
        };
        assert_eq!((m(None, false).coverage(0.5, 0.5, 1.0), m(None, true).coverage(0.5, 0.5, 1.0)), (0.0, 0.0));
        let all = Some(std::sync::Arc::new(Coverage::new(1, 1, &[1.0]).unwrap()));
        assert_eq!((m(all.clone(), false).coverage(0.5, 0.5, 1.0), m(all, true).coverage(0.5, 0.5, 1.0)), (0.5, 0.0));
    }
}
