//! Synthetic test media, made at test time with the `ffmpeg` program (never committed).
//!
//! Frame-number-coded sources follow the reference app's `tests/test_render_exactness.py`:
//! each frame carries its own index in luma blocks, so a decoded frame says which frame it is
//! without trusting any timestamp. Here the frame is 256×128 with eight 32-pixel blocks, each a
//! base-4 digit drawn at luma 16 + 60·digit, which survives ProRes, DNxHR and long-GOP coding.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub mod layers;
mod moving;

pub use moving::{Moving, moving};

pub const W: u32 = 256;
pub const H: u32 = 128;
pub const BLOCKS: u32 = 8;
pub const BASE: u32 = 4;
pub const STEP: u32 = 60;
pub const LOW: u32 = 16;

/// The `ffmpeg` program used to make test media (`SPLICE_TEST_FFMPEG`, else `ffmpeg` on PATH).
pub fn ffmpeg_program() -> String {
    std::env::var("SPLICE_TEST_FFMPEG").unwrap_or_else(|_| "ffmpeg".into())
}

pub fn ffprobe_program() -> String {
    std::env::var("SPLICE_TEST_FFPROBE").unwrap_or_else(|_| "ffprobe".into())
}

/// Runs ffmpeg with `args` (after `-nostdin -y -v error`), panicking with its output on failure.
pub fn ffmpeg(args: &[&str]) {
    let out = Command::new(ffmpeg_program())
        .args(["-nostdin", "-y", "-v", "error"])
        .args(args)
        .output()
        .expect("run ffmpeg (set SPLICE_TEST_FFMPEG to its path)");
    assert!(out.status.success(), "ffmpeg {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
}

/// Runs ffmpeg and returns its stdout.
pub fn ffmpeg_output(args: &[&str]) -> Vec<u8> {
    let out = Command::new(ffmpeg_program()).args(["-nostdin", "-v", "error"]).args(args).output().expect("run ffmpeg");
    assert!(out.status.success(), "ffmpeg {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    out.stdout
}

pub fn ffprobe_json(args: &[&str]) -> String {
    let out =
        Command::new(ffprobe_program()).args(["-v", "error", "-of", "json"]).args(args).output().expect("run ffprobe");
    assert!(out.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Whether the test ffmpeg has an encoder (x264 and x265 are not in LGPL builds).
pub fn has_encoder(name: &str) -> bool {
    static LIST: OnceLock<String> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        Command::new(ffmpeg_program())
            .args(["-hide_banner", "-encoders"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    });
    list.lines().any(|l| l.split_whitespace().nth(1) == Some(name))
}

/// A per-test scratch directory under `SPLICE_TEST_TMP` (else the system temp dir).
pub fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("splice-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// The umask most systems have, under which a new file is readable by all, whatever the tests were
/// started with. For this thread and those it starts, so no test that runs meanwhile is touched;
/// where that cannot be, it stays as it is.
pub fn usual_umask() {
    // SAFETY: unshare(2) with CLONE_FS gives this thread a umask (and current folder) of its own,
    // umask(2) sets it.
    #[cfg(target_os = "linux")]
    unsafe {
        if libc::unshare(libc::CLONE_FS) == 0 {
            libc::umask(0o022);
        }
    }
}

#[cfg(target_os = "linux")]
fn c_path(path: &Path) -> std::ffi::CString {
    std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())).expect("a path without NUL")
}

/// Lets another user (65534, `nobody`) read and write the file `path` by its access list (POSIX
/// ACL), and nobody else but the owner; of a folder, every file made in it from now on. False where
/// the file system has no such lists.
#[cfg(target_os = "linux")]
pub fn share(path: &Path) -> bool {
    let (name, rights) =
        if path.is_dir() { (c"system.posix_acl_default", 7u16) } else { (c"system.posix_acl_access", 6) };
    // Version 2, then tag, rights and id: the owner, the user named, the group, the mask, others.
    const NO_ID: u32 = u32::MAX;
    let mut list = 2u32.to_le_bytes().to_vec();
    for (tag, rights, id) in
        [(1u16, rights, NO_ID), (2, rights, 65534), (4, 0, NO_ID), (16, rights, NO_ID), (32, 0, NO_ID)]
    {
        list.extend([tag.to_le_bytes(), rights.to_le_bytes()].concat());
        list.extend(id.to_le_bytes());
    }
    // SAFETY: two C strings and `list.len()` bytes of `list`.
    unsafe { libc::setxattr(c_path(path).as_ptr(), name.as_ptr(), list.as_ptr().cast(), list.len(), 0) == 0 }
}

/// Takes the access list of the file `path` away.
#[cfg(target_os = "linux")]
pub fn clear_access_list(path: &Path) {
    // SAFETY: two C strings.
    unsafe { libc::removexattr(c_path(path).as_ptr(), c"system.posix_acl_access".as_ptr()) };
}

/// The access list of the file `path`, as the system stores it.
#[cfg(target_os = "linux")]
pub fn access_list(path: &Path) -> Option<Vec<u8>> {
    let mut list = vec![0u8; 65536];
    let name = c"system.posix_acl_access".as_ptr();
    // SAFETY: two C strings; at most `list.len()` bytes are written into `list`.
    let len = unsafe { libc::getxattr(c_path(path).as_ptr(), name, list.as_mut_ptr().cast(), list.len()) };
    list.truncate(usize::try_from(len).ok()?);
    Some(list)
}

/// An executable shell script (Unix), standing in for a program. Another process writes it: were
/// this one to, a child being started meanwhile by another test's thread would hold the file open
/// for writing, and starting the script would fail ("Text file busy").
pub fn script(path: &Path, body: &str) {
    use std::io::Write;
    let mut writer = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("run sh");
    write!(writer.stdin.take().expect("its input"), "#!/bin/sh\n{body}\n").expect("write the script");
    assert!(writer.wait().expect("wait for sh").success(), "{} was not written", path.display());
}

/// Frames of [`sound_tools`], at 25 a second.
pub const SOUND_TOOLS_FRAMES: i64 = 75;

/// A project (the reference's JSON) that uses every sound tool, with its media made in `dir`: on
/// clips a boost, EQ, compressor, gate, de-noise, volume keys, a fade, a crossfade and a dip that
/// sounds take from their pictures' transitions; on tracks a boost, a compressor and volume
/// automation; EQ and a compressor on the master. It goes over full scale. The exports of the
/// application and of the command are tested on it.
pub fn sound_tools(dir: &Path) -> String {
    let path = |name: &str| dir.join(name).to_str().expect("a UTF-8 path").replace('\\', "/");
    let (camera, music) = (path("camera.mov"), path("music.wav"));
    let voice = |f: u32| format!("0.5*sin(2*PI*{f}*t)*gt(sin(2*PI*3*t),0)+0.02*(random(0)-0.5)");
    let voices = format!("aevalsrc='{}|{}':s=48000:d=4", voice(220), voice(277));
    let picture = ["-f", "lavfi", "-i", "testsrc2=s=64x36:r=25:d=4", "-f", "lavfi", "-i", &voices];
    let codecs = ["-c:v", "prores_ks", "-profile:v", "0", "-c:a", "pcm_s24le", &camera];
    ffmpeg(&[&picture[..], &codecs].concat());
    let tune = "aevalsrc='0.3*sin(2*PI*330*t)+0.1*sin(2*PI*2500*t)|0.25*sin(2*PI*440*t)+0.1*random(0)':s=48000:d=4";
    ffmpeg(&["-f", "lavfi", "-i", tune, "-c:a", "pcm_s24le", &music]);
    let pair = |id: &str, at: f64, picture: &str, sound: &str| {
        let both = format!(
            r#""mediaId": "camera", "start": {at}, "duration": 1, "in": {}, "embeddedAudio": false, "linkGroup": "{id}""#,
            0.5 + at
        );
        format!(
            r#"{{"id": "{id}-picture", "type": "video", "track": 1, {both}{picture}}},
               {{"id": "{id}-sound", "type": "audio", "track": -1, {both}{sound}}}"#
        )
    };
    let first = pair(
        "a",
        0.0,
        "",
        r#", "audioFx": {"boost": 12, "comp": {"threshold": -20, "ratio": 4},
            "eq": {"bands": [{"type": "peak", "freq": 220, "q": 1, "gain": 6}]}}"#,
    );
    let second = pair(
        "b",
        1.0,
        r#", "transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2"#,
        r#", "audioFx": {"gate": {"threshold": -30, "range": -60}, "denoise": {"amount": 20, "floor": -40}},
            "keyframes": {"volume": [{"time": 0.1, "value": 100}, {"time": 0.7, "value": 40, "ease": true}]}"#,
    );
    let third = pair(
        "c",
        2.0,
        r#", "transition": "fade", "transitionDuration": 0.4, "transitionBefore": 0.2"#,
        r#", "fadeOut": 0.3"#,
    );
    format!(
        r#"{{"name": "Sound tools", "width": 64, "height": 36, "fps": 25,
        "media": [{{"id": "camera", "name": "camera", "src": "{camera}", "type": "video", "duration": 4,
                    "audioChannels": 2}},
                  {{"id": "music", "name": "music", "src": "{music}", "type": "audio", "duration": 4}}],
        "clips": [{first}, {second}, {third},
                  {{"id": "music", "mediaId": "music", "type": "audio", "track": -2, "start": 0, "duration": 3, "in": 0}}],
        "trackMix": {{"-1": {{"gain": 90, "pan": -20}},
                      "-2": {{"fx": {{"boost": 9, "comp": {{"threshold": -24, "ratio": 2}}}},
                              "keyframes": {{"volume": [{{"time": 0, "value": 40}}, {{"time": 1.5, "value": 180}},
                                                        {{"time": 2.5, "value": 60}}]}}}}}},
        "masterFx": {{"eq": {{"bands": [{{"type": "highshelf", "freq": 2000, "gain": 6}}]}},
                      "comp": {{"threshold": -10, "ratio": 2}}}}}}"#
    )
}

/// The sound in a file, as its 24-bit samples.
pub fn samples_24(file: &Path) -> Vec<i32> {
    let file = file.to_str().expect("a UTF-8 path");
    let raw = ffmpeg_output(&["-i", file, "-map", "0:a:0", "-c:a", "pcm_s32le", "-f", "s32le", "-"]);
    raw.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b) >> 8).collect()
}

/// The lavfi luma expression that draws the frame number N.
pub fn index_expression() -> String {
    (0..BLOCKS)
        .map(|b| {
            format!(
                "if(between(X,{lo},{hi}),{LOW}+{STEP}*mod(floor(N/{p}),{BASE}),0)",
                lo = 32 * b,
                hi = 32 * b + 31,
                p = BASE.pow(b)
            )
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// How to encode a numbered source.
#[derive(Clone, Debug)]
pub struct Numbered<'a> {
    /// Frame rate as an ffmpeg rate string ("24", "30000/1001").
    pub rate: &'a str,
    pub seconds: f64,
    /// Encoder arguments (codec, pixel format, GOP...).
    pub codec: &'a [&'a str],
    /// Presentation-time expression in seconds (for VFR), as `setpts='(expr)/TB'`.
    pub pts: Option<&'a str>,
    /// Extra output arguments.
    pub extra: &'a [&'a str],
    /// Alpha expression (for formats with alpha).
    pub alpha: Option<&'a str>,
}

impl Default for Numbered<'_> {
    fn default() -> Self {
        Numbered { rate: "24", seconds: 4.0, codec: &[], pts: None, extra: &[], alpha: None }
    }
}

/// A source whose frame N shows the number N.
pub fn numbered(path: &Path, spec: &Numbered) -> PathBuf {
    let mut graph = match spec.alpha {
        Some(a) => format!("format=yuva444p,geq=lum='{}':cb=128:cr=128:a='{a}'", index_expression()),
        None => format!("format=yuv444p,geq=lum='{}':cb=128:cr=128", index_expression()),
    };
    if let Some(p) = spec.pts {
        graph.push_str(&format!(",setpts='({p})/TB'"));
    }
    let src = format!("color=black:s={W}x{H}:r={}:d={}", spec.rate, spec.seconds);
    let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", &src, "-vf", &graph];
    if spec.pts.is_some() {
        args.extend(["-fps_mode", "passthrough"]);
    }
    args.extend(spec.codec.iter().copied());
    args.extend(spec.extra.iter().copied());
    let p = path.to_string_lossy().into_owned();
    args.push(&p);
    ffmpeg(&args);
    path.to_path_buf()
}

/// Writes into a MOV or MP4 file (its tables behind its media, as FFmpeg writes them) that only
/// `w` × `h` in the middle of its pictures are the picture: a clean aperture. The odd line is below.
pub fn clean_aperture(file: &Path, w: u32, h: u32, of: (u32, u32)) {
    let mut bytes = std::fs::read(file).unwrap();
    let number = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
    // Where the boxes that hold the sample entry begin, down to it.
    let (mut around, mut from, mut to) = (Vec::new(), 0, bytes.len());
    for (kind, skip) in
        [(&b"moov"[..], 8), (b"trak", 8), (b"mdia", 8), (b"minf", 8), (b"stbl", 8), (b"stsd", 16), (b"", 0)]
    {
        let mut at = from;
        while !kind.is_empty() && &bytes[at + 4..at + 8] != kind {
            at += number(&bytes, at) as usize;
            assert!(at < to, "no {}", String::from_utf8_lossy(kind));
        }
        around.push(at);
        (from, to) = (at + skip, at + number(&bytes, at) as usize);
    }
    let mut clap = 40u32.to_be_bytes().to_vec();
    clap.extend(b"clap");
    // Its width and height, and how far its middle is from the picture's: a number over another each.
    for n in [w as i32, 1, h as i32, 1, 0, 1, -(((of.1 - h) % 2) as i32), 2] {
        clap.extend(n.to_be_bytes());
    }
    for at in &around {
        let grown = number(&bytes, *at) + 40;
        bytes[*at..at + 4].copy_from_slice(&grown.to_be_bytes());
    }
    bytes.splice(to..to, clap);
    std::fs::write(file, bytes).unwrap();
}

/// Where the video packets of `file` are, and their lengths, in the order they are decoded.
pub fn packets(file: &Path) -> Vec<std::ops::Range<usize>> {
    let probe = ["-select_streams", "v:0", "-show_entries", "packet=pos,size", "-of", "json"];
    let probe = ffprobe_json(&[&probe[..], &[&file.to_string_lossy()]].concat());
    // One packet's lines: "size": "123", "pos": "456"
    let field = |p: &str, name: &str| -> usize {
        let at = p.split(&format!("\"{name}\": \"")).nth(1).unwrap_or_else(|| panic!("no {name}: {p}"));
        at.split('"').next().unwrap().parse().unwrap()
    };
    let place = |p| field(p, "pos")..field(p, "pos") + field(p, "size");
    probe.split('{').filter(|p| p.contains("\"pos\"")).map(place).collect()
}

/// `file` (its index at the front) with the bytes of some of its [`packets`] zeroed: their numbers
/// differ from the pictures' by a few.
pub fn zero_packets(file: &Path, to: &Path, damage: std::ops::Range<usize>) {
    let mut bytes = std::fs::read(file).unwrap();
    packets(file).drain(damage).for_each(|p| bytes[p].fill(0));
    std::fs::write(to, bytes).unwrap();
}

/// Reads the frame number from a decoded frame, given its luma at (x, y) scaled to 8 bits.
pub fn read_index(luma8: impl Fn(u32, u32) -> f64) -> u64 {
    let mut value = 0u64;
    for b in 0..BLOCKS {
        let mut total = 0.0;
        let mut count = 0.0;
        for y in (24..H - 24).step_by(4) {
            for x in (32 * b + 8..32 * b + 24).step_by(2) {
                total += luma8(x, y);
                count += 1.0;
            }
        }
        let digit = ((total / count - LOW as f64) / STEP as f64).round().clamp(0.0, (BASE - 1) as f64) as u64;
        value += digit * (BASE as u64).pow(b);
    }
    value
}

/// The side of a [`chart`]'s patches, pixels.
pub const PATCH: u32 = 32;

/// A chart of flat patches side by side holding the given R'G'B' signal values (0 black, 1
/// white; the head and foot room of video range too), as `frames` identical pictures at 24 fps:
/// lossless 10-bit 4:4:4 with a BT.709 matrix, in video or full range, no transfer tagged unless
/// `tags` (`setparams` options such as `color_trc=arib-std-b67`; they also overrule the matrix's
/// tag, `colorspace=unknown`) say so. Returns the values as they were stored, in whole codes.
pub fn chart(path: &Path, patches: &[[f64; 3]], full: bool, frames: usize, tags: &str) -> Vec<[f32; 3]> {
    let (kr, kb) = (0.2126, 0.0722);
    let kg = 1.0 - kr - kb;
    let (width, height) = (PATCH as usize * patches.len(), PATCH as usize);
    let code = |v: f64| v.round().clamp(0.0, 1023.0);
    let mut planes = [Vec::new(), Vec::new(), Vec::new()];
    let mut stored = Vec::new();
    for [r, g, b] in patches {
        let y = kr * r + kg * g + kb * b;
        let c = [(b - y) / (2.0 * (1.0 - kb)), (r - y) / (2.0 * (1.0 - kr))];
        let (y, cb, cr) = if full {
            (code(y * 1023.0), code(c[0] * 1023.0 + 512.0), code(c[1] * 1023.0 + 512.0))
        } else {
            (code(y * 876.0 + 64.0), code(c[0] * 896.0 + 512.0), code(c[1] * 896.0 + 512.0))
        };
        for (plane, v) in planes.iter_mut().zip([y, cb, cr]) {
            plane.extend(std::iter::repeat_n(v as u16, PATCH as usize));
        }
        let (y, cb, cr) = if full {
            (y / 1023.0, (cb - 512.0) / 1023.0, (cr - 512.0) / 1023.0)
        } else {
            ((y - 64.0) / 876.0, (cb - 512.0) / 896.0, (cr - 512.0) / 896.0)
        };
        let (r, b) = (y + 2.0 * (1.0 - kr) * cr, y + 2.0 * (1.0 - kb) * cb);
        stored.push([r, (y - kr * r - kb * b) / kg, b].map(|v| v as f32));
    }
    let picture: Vec<u8> = planes
        .iter()
        .flat_map(|row| std::iter::repeat_n(row, height).flatten())
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let raw = path.with_extension("raw");
    std::fs::write(&raw, picture.repeat(frames)).expect("write the raw chart");
    let (raw_name, name, size) = (raw.to_string_lossy(), path.to_string_lossy(), format!("{width}x{height}"));
    let range = if full { "pc" } else { "tv" };
    let input = ["-f", "rawvideo", "-pix_fmt", "yuv444p10le", "-s", &size, "-r", "24", "-color_range", range, "-i"];
    let mut filter = format!("setparams=range={range}:colorspace=bt709");
    if !tags.is_empty() {
        filter = format!("{filter}:{tags}");
    }
    ffmpeg(&[&input[..], &[&raw_name, "-vf", &filter, "-c:v", "ffv1", "-color_range", range, &name]].concat());
    let _ = std::fs::remove_file(raw);
    stored
}

/// Presentation times (seconds from the first frame) that ffprobe reports, in order.
pub fn ffprobe_frame_times(path: &Path) -> Vec<f64> {
    let json = ffprobe_json(&[
        "-select_streams",
        "v:0",
        "-show_entries",
        "frame=best_effort_timestamp_time",
        &path.to_string_lossy(),
    ]);
    let mut times: Vec<f64> = json
        .split("\"best_effort_timestamp_time\": \"")
        .skip(1)
        .filter_map(|s| s.split('"').next()?.parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    if let Some(&first) = times.first() {
        for t in &mut times {
            *t -= first;
        }
    }
    times
}

/// A small deterministic random generator (xorshift64*), so tests need no extra crates.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    /// Uniform in `0..n`.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }
}

/// `path` as a value inside an FFmpeg filter graph, such as `drawtext`'s `fontfile=` or
/// `textfile=` (`render_movie.py` `_filter_path`). FFmpeg reads a graph's option values twice:
/// the graph parser unescapes `\ ' [ ] , ;`, then the option parser unescapes `\ ' :`. So the
/// path is escaped for the option level first, then for the graph. On Windows its separators
/// become forward slashes first (the drive colon is then escaped like any other).
pub fn filter_path(path: &Path) -> String {
    filter_path_text(&path.to_string_lossy(), cfg!(windows))
}

/// [`filter_path`] for a path's text, written as on Windows (`windows`) or not.
pub fn filter_path_text(path: &str, windows: bool) -> String {
    let posix = if windows { path.replace('\\', "/") } else { path.to_string() };
    let escape = |text: &str, special: &str| {
        let mut out = String::with_capacity(text.len() * 2);
        for c in text.chars() {
            if special.contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    };
    escape(&escape(&posix, "\\':"), "\\'[],;")
}

/// How much stack a Windows program asks for its main thread, as its header says.
pub fn main_stack(program: &Path) -> u64 {
    let b = std::fs::read(program).expect("the program");
    let at = u32::from_le_bytes(b[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!((&b[at..at + 4], &b[at + 24..at + 26]), (&b"PE\0\0"[..], &[0x0b, 0x02][..]), "a 64-bit program");
    u64::from_le_bytes(b[at + 96..at + 104].try_into().unwrap())
}

#[cfg(test)]
mod filter_path_tests {
    use super::*;

    #[test]
    fn windows_paths_are_escaped_as_the_reference_escapes_them() {
        // The values `render_movie.py` `_filter_path` gives for these paths (`PureWindowsPath`).
        assert_eq!(filter_path_text(r"C:\fonts\dm-sans.ttf", true), r"C\\:/fonts/dm-sans.ttf");
        assert_eq!(filter_path_text(r"D:\a\_temp\x [1],y;z\'q.txt", true), r"D\\:/a/_temp/x \[1\]\,y\;z/\\\'q.txt");
        // Not Windows: a backslash is part of a file name, kept (escaped).
        assert_eq!(filter_path_text("/tmp/a\\b:c", false), r"/tmp/a\\\\b\\:c");
    }

    #[test]
    fn ffmpeg_reads_an_escaped_path_back() {
        let has_drawtext = Command::new(ffmpeg_program())
            .args(["-hide_banner", "-filters"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("drawtext"))
            .unwrap_or(false);
        if !has_drawtext {
            eprintln!("this FFmpeg has no drawtext: skipped");
            return;
        }
        // A folder named with every character the graph and option levels treat specially
        // (a colon only where file names may have one).
        let name = if cfg!(windows) { "odd [1],a;b'c" } else { "odd [1],a;b'c:d" };
        let dir = scratch("filter-path").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let text = dir.join("line.txt");
        std::fs::write(&text, "Splice").unwrap();
        let font = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("fonts")
            .join("dm-sans.ttf");
        let graph = format!(
            "drawtext=fontfile={}:textfile={}:expansion=none:fontsize=40:fontcolor=white:x=10:y=10",
            filter_path(&font),
            filter_path(&text)
        );
        let px = ffmpeg_output(&[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=160x60:d=1",
            "-vf",
            &graph,
            "-frames:v",
            "1",
            "-pix_fmt",
            "gray",
            "-f",
            "rawvideo",
            "-",
        ]);
        assert!(px.iter().any(|v| *v > 128), "the text from the escaped path was drawn");
    }
}
