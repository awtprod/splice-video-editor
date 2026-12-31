//! The largest pictures Splice allows (8192×4352) read back as planes, and a graphics card that
//! cannot hold the read-back buffer says so in plain words (review: the device kept wgpu's
//! 256 MiB buffer limit whatever the adapter offered, so an 8K 4:4:4 16-bit export failed with
//! a validation message).

use std::sync::Mutex;

use splice_media::{Matrix, Range};
use splice_render::{Canvas, Encoding, Error, Gpu, GpuOptions, PlaneFormat};

/// One device at a time (see tests/common/mod.rs).
static SERIAL: Mutex<()> = Mutex::new(());

const W: u32 = 8192;
const H: u32 = 4352;
const FORMAT: PlaneFormat = PlaneFormat { log2_chroma_w: 0, log2_chroma_h: 0, depth: 16, alpha: false, float: false };
/// Bytes of the two planes in one read-back buffer (rows padded to 256).
const NEED: u64 = 2 * (W as u64 * 4).next_multiple_of(256) * H as u64;

fn software() -> Gpu {
    Gpu::new(&GpuOptions { software: true, ..Default::default() }).expect("a software GPU")
}

fn f16(v: f32) -> [u8; 2] {
    half::f16::from_f32(v).to_le_bytes()
}

/// An 8K composite: one flat colour, and a small block of another in the bottom right corner.
fn picture(gpu: &Gpu, flat: [f32; 3], corner: [f32; 3]) -> wgpu::Texture {
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("8K"),
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let [r, g, b] = flat.map(f64::from);
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    }));
    gpu.queue.submit([encoder.finish()]);
    let texel: Vec<u8> = [corner[0], corner[1], corner[2], 1.0].into_iter().flat_map(f16).collect();
    let block: Vec<u8> = texel.iter().copied().cycle().take(64 * 32 * 8).collect();
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d { x: W - 64, y: H - 32, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        &block,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(64 * 8), rows_per_image: None },
        wgpu::Extent3d { width: 64, height: 32, depth_or_array_layers: 1 },
    );
    tex
}

/// Full-range BT.709 Y'CbCr codes of a signal colour at 16 bits.
fn codes([r, g, b]: [f32; 3]) -> [f64; 3] {
    let (r, g, b) = (f64::from(r), f64::from(g), f64::from(b));
    let (kr, kb) = (0.2126, 0.0722);
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    [y * 65535.0, 32768.0 + cb * 65535.0, 32768.0 + cr * 65535.0]
}

#[test]
fn an_8k_444_16_bit_read_back_works_with_the_cards_own_limit() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let gpu = software();
    // What the card itself offers, not what the device was given: the device must have asked.
    let most = gpu.adapter.limits().max_buffer_size;
    if most < NEED {
        eprintln!("SKIP: this adapter's own buffer limit is {most} bytes, below the {NEED} the read-back needs");
        return;
    }
    let (flat, corner) = ([0.25, 0.5, 0.75], [1.0, 0.0, 0.5]);
    let src = picture(&gpu, flat, corner);
    let planes = Canvas::new(&gpu).to_planes(&gpu, &src, Encoding::Signal, Matrix::Bt709, Range::Full, FORMAT).unwrap();
    assert_eq!((planes.width, planes.height), (W, H));
    let at = |x: u32, y: u32| (y * W + x) as usize;
    for (x, y, want) in [
        (0, 0, codes(flat)),
        (W / 2, H / 2, codes(flat)),
        (W - 1, H - 1, codes(corner)),
        (W - 64, H - 32, codes(corner)),
    ] {
        let got = [planes.y[at(x, y)], planes.cb[at(x, y)], planes.cr[at(x, y)]];
        for (g, w) in got.iter().zip(want) {
            assert!((f64::from(*g) - w).abs() <= 8.0, "at ({x}, {y}): got {got:?}, wanted about {want:?}");
        }
    }
    // Just outside the block is still the flat colour.
    let got = planes.y[at(W - 65, H - 1)];
    assert!((f64::from(got) - codes(flat)[0]).abs() <= 8.0, "{got}");
}

#[test]
fn a_card_that_cannot_make_the_read_back_buffer_says_so_in_plain_words() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let full = software();
    let (instance, adapter) = (full.instance.clone(), full.adapter.clone());
    drop(full);
    // A device with wgpu's default limits: buffers up to 256 MiB.
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
        ..Default::default()
    }))
    .unwrap();
    assert_eq!(device.limits().max_buffer_size, 256 << 20);
    let gpu = Gpu::from_device(instance, adapter, device, queue);
    let src = picture(&gpu, [0.5; 3], [0.5; 3]);
    let err = match Canvas::new(&gpu).to_planes(&gpu, &src, Encoding::Signal, Matrix::Bt709, Range::Full, FORMAT) {
        Ok(_) => panic!("a 285 MB buffer on a 256 MiB limit cannot have worked"),
        Err(e) => e,
    };
    let text = err.to_string();
    assert!(matches!(err, Error::TooLarge(_)), "{text}");
    assert!(text.contains("MiB") && !text.contains("Validation"), "{text}");
}
