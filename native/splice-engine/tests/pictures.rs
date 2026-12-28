//! Exports to image sequences: what the files hold, how they are named, and that nothing there is
//! replaced.

mod common;

use std::path::{Path, PathBuf};

use splice_engine::encode::VideoCodec;
use splice_engine::export::ExportControl;
use splice_engine::{Engine, EngineOptions, ExportOptions, ExportReport};
use splice_model::Project;
use splice_render::Gpu;
use splice_testmedia as tm;

const W: usize = 96;
const H: usize = 64;

/// Three frames of one still, `size` large in a 96×64 frame.
fn project(dir: &Path, size: &str) -> (Project, PathBuf) {
    let still = dir.join("still.png");
    let name = still.to_str().unwrap();
    let source = format!("testsrc2=size={size}:rate=1");
    tm::ffmpeg(&["-f", "lavfi", "-i", &source, "-frames:v", "1", "-pix_fmt", "rgb24", name]);
    let v = serde_json::json!({
        "name": "p", "width": W, "height": H, "fps": 24,
        "media": [{"id": "s", "name": "still", "src": name, "type": "video", "still": true, "duration": 1}],
        "clips": [{"id": "c", "mediaId": "s", "type": "video", "track": 1, "start": 0, "duration": 0.125, "in": 0}]
    });
    (splice_model::migrate::open_any(&v.to_string()).expect("opens").project, still)
}

fn options(preset: &str) -> ExportOptions {
    ExportOptions::picture(VideoCodec::parse(preset).unwrap())
}

fn export(gpu: &Gpu, p: &Project, to: &Path, o: ExportOptions) -> splice_engine::Result<ExportReport> {
    let mut engine = Engine::new(gpu, EngineOptions::default());
    splice_engine::export(&mut engine, gpu, p, to, o)
}

/// A picture's samples, as FFmpeg reads them.
fn samples(file: &Path, format: &str) -> Vec<u8> {
    tm::ffmpeg_output(&["-i", file.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", format, "-"])
}

fn names(folder: &Path) -> Vec<String> {
    let mut all: Vec<String> =
        std::fs::read_dir(folder).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    all.sort();
    all
}

fn words(bytes: &[u8]) -> Vec<f64> {
    bytes.as_chunks::<2>().0.iter().map(|b| f64::from(u16::from_le_bytes(*b))).collect()
}

/// Every kind holds the picture that is in the timeline, in every frame's own file.
#[test]
fn each_kind_holds_the_picture() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("pictures-kinds");
    let (p, still) = project(&dir, "96x64");
    let want: Vec<f64> = samples(&still, "rgb24").iter().map(|v| f64::from(*v)).collect();
    let near = |got: &[f64], most: f64, what: &str| {
        assert_eq!(got.len(), want.len(), "{what}");
        let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(worst <= most, "{what}: {worst} codes off");
    };
    for (preset, extension) in [("png", "png"), ("tiff", "tif"), ("dpx", "dpx"), ("exr", "exr")] {
        let report = export(&gpu, &p, &dir.join(format!("{preset}.{extension}")), options(preset)).unwrap();
        let folder = dir.join(preset);
        assert_eq!(report.encode.path, folder);
        let files = names(&folder);
        assert_eq!(files, [1, 2, 3].map(|n| format!("{preset}_{n:06}.{extension}")));
        assert_eq!(report.frames, 3);
        let size = |f: &String| folder.join(f).metadata().unwrap().len();
        assert_eq!(report.encode.bytes, files.iter().map(size).sum::<u64>());
        for f in &files {
            let file = folder.join(f);
            match preset {
                "png" => near(&samples(&file, "rgb24").iter().map(|v| f64::from(*v)).collect::<Vec<_>>(), 1.0, f),
                "exr" => {
                    // Planes G, B, R of light, 1.0 = white.
                    let light: Vec<f64> = samples(&file, "gbrpf32le")
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f64::from(f32::from_le_bytes(*b)))
                        .collect();
                    let code = |v: f64| if v < 0.018 { v * 4.5 } else { 1.099 * v.powf(0.45) - 0.099 } * 255.0;
                    let n = W * H;
                    let got: Vec<f64> = (0..n * 3).map(|i| code(light[[2 * n, 0, n][i % 3] + i / 3])).collect();
                    near(&got, 1.0, f);
                }
                _ => near(&words(&samples(&file, "rgb48le")).iter().map(|v| v / 257.0).collect::<Vec<_>>(), 1.0, f),
            }
        }
    }
    // Deeper than eight bits: a fade to black has codes between those of eight.
    let mut faded = serde_json::to_value(&p).unwrap();
    faded["clips"][0]["opacity"] = 0.37.into();
    let faded = splice_model::migrate::open_any(&faded.to_string()).unwrap().project;
    for (preset, extension, step) in [("tiff", "tif", 257.0), ("dpx", "dpx", 257.0)] {
        export(&gpu, &faded, &dir.join(format!("deep-{preset}.{extension}")), options(preset)).unwrap();
        let file = dir.join(format!("deep-{preset}")).join(format!("deep-{preset}_000002.{extension}"));
        let between = words(&samples(&file, "rgb48le")).iter().filter(|v| (*v / step).fract() > 0.05).count();
        assert!(between > W * H / 4, "{preset}: {between}");
    }
}

/// With transparency asked for, what no clip covers is clear, and what one covers is not.
#[test]
fn a_png_can_be_transparent() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("pictures-alpha");
    let (p, _) = project(&dir, "32x64");
    export(&gpu, &p, &dir.join("title.png"), ExportOptions { alpha: true, ..options("png_alpha") }).unwrap();
    let got = samples(&dir.join("title").join("title_000001.png"), "rgba");
    let alpha = |x: usize, y: usize| got[(y * W + x) * 4 + 3];
    assert_eq!((alpha(4, 32), alpha(48, 32), alpha(90, 32)), (0, 255, 0));
}

/// A folder that is there already stays as it is, whatever is in it, and names may have dots and
/// per cent signs. A cancelled export leaves nothing.
#[test]
fn nothing_is_replaced_and_nothing_is_left_behind() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("pictures-names");
    let (p, _) = project(&dir, "96x64");
    let out = dir.join("100% v1.2.png");
    for (n, folder) in ["100% v1.2", "100% v1.2 2", "100% v1.2 3"].iter().enumerate() {
        if n == 1 {
            std::fs::write(dir.join("100% v1.2").join("mine.txt"), "mine").unwrap();
        }
        assert_eq!(export(&gpu, &p, &out, options("png")).unwrap().encode.path, dir.join(folder));
        assert_eq!(names(&dir.join(folder)), [1, 2, 3].map(|n| format!("100% v1.2_{n:06}.png")));
    }
    assert_eq!(std::fs::read(dir.join("100% v1.2").join("mine.txt")).unwrap(), b"mine");
    let before = names(&dir);
    let stopped = export(
        &gpu,
        &p,
        &dir.join("stopped.png"),
        ExportOptions { progress: Some(Box::new(|_, _| ExportControl::Stop)), ..options("png") },
    );
    assert!(matches!(stopped, Err(splice_engine::EngineError::Cancelled)));
    assert_eq!(names(&dir), before);
}
