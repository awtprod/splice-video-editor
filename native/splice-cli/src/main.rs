//! `splice`: Splice headless. Validates, probes, renders single frames, exports and converts
//! projects through the same engine the application uses.
//!
//! ```text
//! splice validate <project>                         model checks, then every frame planned as the export would
//! splice probe <media>                              streams, frame index and colour as JSON
//! splice render-frame <project> <out.png|.exr|.rgba16f> --at <time>
//! splice export <project> <out.mov|.mp4|.mxf|.mkv|.png|.tif|.dpx|.exr> [--codec prores_hq] [--range <start>:<end>]
//! splice convert <reference.splice.json> <native.json>
//! splice plan <project> --at <time>                 the frame plan as JSON (tests, debugging)
//! splice codecs                                     export presets and which encoders this build has
//! splice bench <project> [--frames N] [--mode playback|seek]   time per frame, GPU waited for
//! splice stabilize <media> --in S --out S [--store DIR]   motion analysis of a source range
//! splice stabilize --analysis ID [--store DIR]       analyse the range a reference analysis names
//! splice mcp [project] [--pictures] | mcp --window   lets another program edit, over MCP on stdin and
//!                                                   stdout: a project, or in the open window
//! splice mcp --join [INVITATION|NAME] [--as NAME]    the same, as one of those who work in a shared project
//! splice raw probe|develop|decoders|bench ...       camera RAW without a project (see `raw.rs`)
//! splice --version                                  the version (the workspace's) and build
//! ```
//!
//! Common options: `--sequence <main|media id>`, `--media-root <dir>` (where the reference's
//! `/media/...` URLs point; default `$SPLICE_MEDIA_ROOT`, else `$SPLICE_DATA_DIR/media`),
//! `--blend signal|linear`, `--json` (machine-readable report on stdout).
//!
//! Times: seconds (`12.5`, `1001/24000`), a frame (`f:120`) or a timecode (`01:00:10:00`, from
//! the sequence's start timecode).
//!
//! Nothing is written over a file that is read: the project, or any media it names, by any path
//! (exit status 2, before any work), nor are two outputs one file. Any other existing output file
//! is replaced, once the new one is complete.
//!
//! Exit status: 0 done, 1 refused (invalid project, a frame that cannot be drawn), 2 usage or
//! I/O error.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

mod raw;

use splice_engine::encode::VideoCodec;
use splice_engine::guard::{Dest, Guard, publish, same_file};
use splice_engine::{Engine, EngineOptions, ExportOptions, SequenceId, Strictness};
use splice_media::Time;
use splice_model::Project;
use splice_render::{BlendSpace, Encoding, Gpu, GpuOptions};

const USAGE: &str = "usage:
  splice validate <project> [--sequence ID]
  splice probe <media>
  splice render-frame <project> <out.png|out.exr|out.rgba16f> --at <time> [--size WxH]
  splice export <project> <out> [--codec NAME] [--container mov|mp4|mxf|mkv] [--range START:END] [--bitrate BPS] [--quality CRF] [--alpha] [--no-timecode] [--no-audio] [--audio-layout stereo|5.1|5.1-downmix|mono] [--loudness LUFS] [--ceiling DBTP|off] [--audio-bitrate BPS] [--hw-device PATH] [--ffmpeg PATH|off] [--color-space source|rec709|pq|hlg] [--burn-captions] [--separated DIR] [--lost-agreed]
  splice convert <reference.splice.json> <out.json>
  splice plan <project> --at <time>
  splice codecs
  splice bench <project> [--frames N] [--at TIME] [--size WxH] [--mode playback|seek]
  splice stabilize <media> --in SECONDS --out SECONDS [--store DIR]
  splice stabilize --analysis ID [--store DIR]
  splice mcp [project] [--pictures] [--config DIR] | mcp --window [--config DIR]
  splice mcp --join [INVITATION|NAME] [--as NAME] [--pictures] [--config DIR]
  splice raw probe <file> | raw decoders
  splice raw check <braw> [--report FILE]
  splice raw develop <dng> <out.rgb48> [--settings JSON] [--defaults JSON] [--format ID] [--scale 1|2|4|8] [--cpu] [--json]
  splice raw bench <dng> [--frames N] [--scale 1|2|4|8] [--settings JSON]
options: --sequence ID, --media-root DIR, --blend signal|linear, --json, --report FILE
--lost-agreed: export also the frames where a magic mask lost its thing and something hidden may be seen, and clips that stand upright now and lay on their side when the project was saved (without it such an export is refused, and names them)";

struct Fail(u8, String);

impl From<splice_engine::EngineError> for Fail {
    fn from(e: splice_engine::EngineError) -> Self {
        match e {
            splice_engine::EngineError::Plan(m) if m.ends_with(splice_engine::subject::LIKE_THIS) => {
                Fail(1, format!("{m} Then add --lost-agreed."))
            }
            splice_engine::EngineError::Plan(m) => Fail(1, m),
            other => Fail(1, other.to_string()),
        }
    }
}

fn usage(msg: &str) -> Fail {
    Fail(2, format!("{msg}\n{USAGE}"))
}

/// Parsed arguments: positionals and `--name value` / `--flag` options.
struct Args {
    positional: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

const FLAGS: &[&str] =
    &["--json", "--no-audio", "--alpha", "--no-timecode", "--cpu", "--burn-captions", "--lost-agreed"];

impl Args {
    fn parse(raw: &[String]) -> Result<Args, Fail> {
        let mut positional = Vec::new();
        let mut options = Vec::new();
        let mut it = raw.iter();
        while let Some(a) = it.next() {
            if let Some(name) = a.strip_prefix("--") {
                if FLAGS.contains(&a.as_str()) {
                    options.push((name.to_owned(), None));
                } else if let Some((k, v)) = name.split_once('=') {
                    options.push((k.to_owned(), Some(v.to_owned())));
                } else {
                    let v = it.next().ok_or_else(|| usage(&format!("--{name} needs a value")))?;
                    options.push((name.to_owned(), Some(v.clone())));
                }
            } else if a == "-o" {
                let v = it.next().ok_or_else(|| usage("-o needs a value"))?;
                positional.push(v.clone());
            } else {
                positional.push(a.clone());
            }
        }
        Ok(Args { positional, options })
    }
    fn get(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(k, _)| k == name).and_then(|(_, v)| v.as_deref())
    }
    fn flag(&self, name: &str) -> bool {
        self.options.iter().any(|(k, _)| k == name)
    }
}

fn read(path: &str) -> Result<String, Fail> {
    std::fs::read_to_string(path).map_err(|e| Fail(2, format!("cannot read {path}: {e}")))
}

/// Opens a native or reference project, validated.
/// Opens a native or reference project; a reference project keeps its look (the reference's
/// reading of untagged and 240M/FCC sources, `splice_engine::reference`).
fn open(path: &str, args: &Args) -> Result<splice_model::migrate::Imported, Fail> {
    Ok(open_reporting(path, args)?.imported)
}

fn open_reporting(path: &str, args: &Args) -> Result<splice_engine::reference::Opened, Fail> {
    let text = read(path)?;
    let root = media_root(args);
    let resolve = |m: &splice_model::schema::Media| splice_engine::resolve_media(m, root.as_deref());
    let opened = splice_engine::reference::open_project(&text, &resolve)
        .map_err(|e| Fail(1, format!("invalid: {} [{}]", e.message, e.code.as_str())))?;
    for (id, why) in &opened.colour.unprobed {
        eprintln!(
            "note: media {id} could not be probed for its colour tags ({why}); it is read with the engine's default"
        );
    }
    Ok(opened)
}

fn media_root(args: &Args) -> Option<PathBuf> {
    if let Some(r) = args.get("media-root") {
        return Some(PathBuf::from(r));
    }
    if let Some(r) = std::env::var_os("SPLICE_MEDIA_ROOT") {
        return Some(PathBuf::from(r));
    }
    std::env::var_os("SPLICE_DATA_DIR").map(|d| PathBuf::from(d).join("media"))
}

/// The files `project`, read from `input`, and its media are.
fn guard(args: &Args, input: &str, project: &Project) -> Guard {
    let input = PathBuf::from(input);
    let root = media_root(args);
    let base = input.parent().map(Path::to_path_buf);
    Guard::new(project, base.as_deref(), &[(input, "the project it is made from".into())], &|m| {
        splice_engine::media_paths(m, root.as_deref())
    })
}

/// Where a command writes, checked ([`writable`]).
enum Out {
    /// A file, as the system resolves it.
    File(PathBuf),
    /// A device or a pipe (`/dev/stdout`).
    Direct(PathBuf),
    /// An open stream of this process (`/dev/stdout`, `/dev/fd/3`): written on from where it is,
    /// also when the shell sent it to a file (`>> log`), which keeps what it held.
    Stream(i32),
}

/// The open stream a name stands for, or a link that leads to one.
fn stream_of(out: &Path) -> Option<i32> {
    let mut at = cfg!(unix).then(|| out.to_path_buf())?;
    let open = std::fs::canonicalize("/dev/fd").ok();
    // (As many links as the system follows.)
    for _ in 0..40 {
        match at.to_str() {
            Some("/dev/stdout") => return Some(1),
            Some("/dev/stderr") => return Some(2),
            _ => {}
        }
        let name = at.file_name()?;
        let dir = at.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let dir = std::fs::canonicalize(dir).ok()?;
        if Some(&dir) == open.as_ref() {
            return name.to_str()?.parse().ok().filter(|n| *n >= 0);
        }
        at = dir.join(std::fs::read_link(dir.join(name)).ok()?);
    }
    None
}

#[cfg(unix)]
fn write_stream(fd: i32, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::fd::FromRawFd as _;
    std::io::stdout().flush()?;
    // SAFETY: dup(2) of any number is an error or a new descriptor.
    let own = unsafe { libc::dup(fd) };
    if own < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the new descriptor is this file's alone.
    let mut file = unsafe { std::fs::File::from_raw_fd(own) };
    file.write_all(data)
}

#[cfg(not(unix))]
fn write_stream(_: i32, _: &[u8]) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl Out {
    /// Writes `data`: a file takes its place only when complete (what was there stays whole when
    /// writing fails).
    fn write(&self, data: &[u8]) -> Result<(), Fail> {
        match self {
            Out::File(p) => publish(&Dest::Replaces(p.clone()), data).map(|_| ()),
            Out::Stream(fd) => write_stream(*fd, data).map_err(|e| format!("/dev/fd/{fd}: {e}")),
            Out::Direct(p) => std::fs::write(p, data).map_err(|e| format!("{}: {e}", p.display())),
        }
        .map_err(|e| Fail(2, e))
    }
}

/// Refuses to write `out` over a file that is read, by any name (the application's write rule).
/// Any other file there is replaced, as scripts expect.
fn writable(guard: &Guard, out: &str) -> Result<Out, Fail> {
    let out = Path::new(out);
    if let Some(fd) = stream_of(out) {
        return Ok(Out::Stream(fd));
    }
    // A device or a pipe is nobody's media.
    if std::fs::metadata(out).is_ok_and(|m| !m.is_file() && !m.is_dir()) {
        return Ok(Out::Direct(out.into()));
    }
    match guard.check(out, None).map_err(|e| usage(&e))? {
        Dest::New(p) | Dest::Replaces(p) => Ok(Out::File(p)),
    }
}

/// Calls `stop` on Ctrl-C, SIGTERM and SIGHUP; a second Ctrl-C (or signal), more than a second
/// after the first, exits at once (`timeout` and a closing terminal send theirs twice).
fn on_interrupt(stop: impl Fn() + Send + 'static) {
    // SAFETY: signal(2) with one of the two standard dispositions: no code of ours runs in it.
    #[cfg(unix)]
    let nohup = unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) } == libc::SIG_IGN;
    let first = std::sync::OnceLock::new();
    let _ = ctrlc::set_handler(move || {
        if first.get_or_init(Instant::now).elapsed() > Duration::from_secs(1) {
            std::process::exit(130);
        }
        stop();
    });
    #[cfg(unix)]
    if nohup {
        // SAFETY: as above. Under `nohup` the export goes on when the terminal closes.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    }
}

fn engine_options(args: &Args) -> Result<EngineOptions, Fail> {
    let blend = match args.get("blend") {
        None | Some("signal") => BlendSpace::Signal,
        Some("linear") => BlendSpace::Linear,
        Some(other) => return Err(usage(&format!("--blend {other}: signal or linear"))),
    };
    Ok(EngineOptions { media_root: media_root(args), blend, lost_too: args.flag("lost-agreed"), ..Default::default() })
}

fn gpu() -> Result<Gpu, Fail> {
    Gpu::new(&GpuOptions::default()).map_err(|e| Fail(2, e.to_string()))
}

/// A time on the sequence: seconds, `f:N`, or a timecode label.
fn parse_time(text: &str, seq: &Project) -> Result<Time, Fail> {
    if let Some(n) = text.strip_prefix("f:") {
        let n: i64 = n.parse().map_err(|_| usage(&format!("bad frame {text}")))?;
        return Ok(seq.frame_rate.frames(n));
    }
    if text.matches(':').count() >= 2 || text.contains(';') {
        let tc = seq.timecode();
        let frames = splice_model::timecode::parse_smpte(text, seq.frame_rate, Some(tc.drop_frame))
            .map_err(|e| usage(&format!("bad timecode {text}: {e:?}")))?;
        return Ok(seq.frame_rate.frames(frames - tc.start));
    }
    if let Some((n, d)) = text.split_once('/') {
        let (n, d): (i64, i64) =
            (n.trim().parse().map_err(|_| usage(text))?, d.trim().parse().map_err(|_| usage(text))?);
        return Time::from_ratio_round(n as i128, d as i128).ok_or_else(|| usage(&format!("bad time {text}")));
    }
    let s: f64 = text.parse().map_err(|_| usage(&format!("bad time {text}")))?;
    Time::from_secs_f64(s).ok_or_else(|| usage(&format!("bad time {text}")))
}

/// `START:END` (seconds), `HH:MM:SS:FF-HH:MM:SS:FF` (timecodes), `f:N-f:M` or `f:N:f:M`
/// (frames): the two ends of a `--range`.
fn split_range(r: &str) -> Result<(&str, &str), Fail> {
    if let Some(pair) = r.split_once('-') {
        return Ok(pair);
    }
    if let Some(i) = r.find(":f:") {
        return Ok((&r[..i], &r[i + 1..]));
    }
    if r.matches(':').count() == 1 {
        return Ok(r.split_once(':').expect("one colon"));
    }
    Err(usage(&format!("--range {r}: START:END in seconds, or START-END for timecodes and f:N frames")))
}

fn sequence_of(args: &Args) -> SequenceId {
    args.get("sequence").map(SequenceId::parse).unwrap_or(SequenceId::Main)
}

fn print_json(value: &impl serde::Serialize) {
    println!("{}", serde_json::to_string_pretty(value).unwrap_or_default());
}

fn validate(args: &Args) -> Result<ExitCode, Fail> {
    let [_, path] = args.positional.as_slice() else { return Err(usage("validate <project>")) };
    let imported = open(path, args)?;
    let p = &imported.project;
    for off in &imported.report.off_grid {
        println!("off-grid: {} was {} s, now {} s", off.path, off.seconds, off.snapped);
    }
    for note in &imported.report.notes {
        println!("note: {note}");
    }
    let seq = splice_engine::plan::sequence(p, &sequence_of(args))?;
    let frames = splice_engine::plan::timeline_frames(seq);
    let mut notices = std::collections::BTreeSet::new();
    let mut refusal = None;
    for f in 0..frames {
        match splice_engine::plan_frame(seq, f, Strictness::Export) {
            Ok(plan) => notices.extend(plan.notices),
            Err(e) => {
                refusal = Some(format!("frame {f}: {e}"));
                break;
            }
        }
    }
    println!(
        "valid: {:?}, {}x{} at {} fps, {} clips, {} media, {} frames",
        seq.name,
        seq.width,
        seq.height,
        seq.frame_rate,
        seq.clips.len(),
        seq.media.len(),
        frames
    );
    for n in &notices {
        println!("notice: {n}");
    }
    if let Err(e) = splice_model::validate::export_limits(&splice_model::migrate::export_reference(p)) {
        println!("export: {} [{}]", e.message, e.code.as_str());
        return Ok(ExitCode::from(1));
    }
    if let Some(r) = refusal {
        println!("export: {r}");
        return Ok(ExitCode::from(1));
    }
    // What `splice export` checks before it renders: the range (an empty sequence, the frame
    // size, the 12-hour limit), every picture file it would read (present and decodable), and
    // the footage each clip and transition needs.
    let refusal = (|| -> Result<(), splice_engine::EngineError> {
        let (first, stop) = splice_engine::export::export_range(seq, None)?;
        let root = media_root(args);
        let resolve = |m: &splice_model::schema::Media| splice_engine::resolve_media(m, root.as_deref());
        let mut lengths = std::collections::HashMap::new();
        let mut length =
            |m: &splice_model::schema::Media, path: &Path| -> Result<(u64, Time), splice_engine::EngineError> {
                if let Some(l) = lengths.get(path) {
                    return Ok(*l);
                }
                let l = splice_engine::export::probe_media_length(m, path)?;
                lengths.insert(path.to_path_buf(), l);
                Ok(l)
            };
        for clip in seq.clips.iter().filter(|c| c.kind == splice_model::schema::ClipKind::Video) {
            let Some(m) = clip.media_id.as_deref().and_then(|id| seq.media_by_id(id)) else { continue };
            let (m, _) = splice_engine::plan::root_media(seq, m)?;
            if m.native_generator.is_some() || m.nested_project.is_some() || m.multicam.is_some() {
                continue;
            }
            match resolve(m) {
                Some(path) => {
                    length(m, &path)?;
                }
                None => return Err(splice_engine::export::unavailable(m)),
            }
        }
        splice_engine::export::check_footage_with(seq, first, stop, &resolve, &mut length)
    })();
    if let Err(e) = refusal {
        println!("export: {e}");
        return Ok(ExitCode::from(1));
    }
    Ok(ExitCode::SUCCESS)
}

fn probe(args: &Args) -> Result<ExitCode, Fail> {
    let [_, path] = args.positional.as_slice() else { return Err(usage("probe <media>")) };
    splice_media::init();
    let decoder = splice_media::VideoDecoder::open(path, &splice_media::VideoOptions::default())
        .map_err(|e| Fail(1, format!("{path}: {e}")))?;
    let info = decoder.info();
    let audio = splice_media::AudioDecoder::open(path, Some(info.start)).ok().map(|a| a.info().clone());
    print_json(&serde_json::json!({
        "path": path,
        "video": info,
        "frameRate": info.model_frame_rate().map(|r| r.to_string()),
        "startOffset": info.model_start_offset().ok().map(|t| t.to_string()),
        "audio": audio,
    }));
    Ok(ExitCode::SUCCESS)
}

fn signal_rgba(
    engine: &Engine,
    gpu: &Gpu,
    tex: &splice_render::wgpu::Texture,
    enc: Encoding,
) -> Result<Vec<f32>, Fail> {
    // Signal values, straight alpha.
    let (_, _, mut px) = splice_render::read_texture(gpu, tex).map_err(|e| Fail(1, e.to_string()))?;
    let _ = engine;
    for p in px.as_chunks_mut::<4>().0.iter_mut() {
        let a = p[3];
        for c in &mut p[..3] {
            let v = if a > 0.0 { *c / a } else { 0.0 };
            *c = match enc {
                Encoding::Signal | Encoding::SignalDisplay => v,
                Encoding::Linear => {
                    if v < 0.018 {
                        v * 4.5
                    } else {
                        1.099 * v.powf(0.45) - 0.099
                    }
                }
            };
        }
    }
    Ok(px)
}

/// A picture, drawn again once the computer's fonts have been read when its titles were too
/// `early` for them: one in a file does not change afterwards, as a monitor's does.
fn in_its_fonts<T>(
    mut draw: impl FnMut() -> Result<T, Fail>,
    early: impl Fn(&T) -> bool,
    wait: impl FnOnce() -> bool,
) -> Result<T, Fail> {
    let drawn = draw()?;
    if !early(&drawn) {
        return Ok(drawn);
    }
    if !wait() {
        return Err(Fail(1, "This computer's fonts could not be read in time to draw the titles.".into()));
    }
    draw()
}

fn render_frame(args: &Args) -> Result<ExitCode, Fail> {
    let [_, path, out] = args.positional.as_slice() else { return Err(usage("render-frame <project> <out>")) };
    let imported = open(path, args)?;
    let file = writable(&guard(args, path, &imported.project), out)?;
    let seq = splice_engine::plan::sequence(&imported.project, &sequence_of(args))?;
    let at = parse_time(args.get("at").ok_or_else(|| usage("render-frame needs --at"))?, seq)?;
    let frame = seq.frame_rate.frame_floor(at);
    let (w, h) = match args.get("size") {
        Some(s) => {
            let (a, b) = s.split_once('x').ok_or_else(|| usage("--size WxH"))?;
            (a.parse().map_err(|_| usage("--size WxH"))?, b.parse().map_err(|_| usage("--size WxH"))?)
        }
        None => (seq.width, seq.height),
    };
    let gpu = gpu()?;
    let mut engine = Engine::new(&gpu, engine_options(args)?);
    let (tex, enc, report) = in_its_fonts(
        || Ok(engine.render_frame(&gpu, seq, frame, w, h, Strictness::Monitor)?),
        |drawn| splice_engine::title::waiting(&drawn.2.notices),
        || splice_engine::fonts::fonts().wait(splice_engine::title::EXPORT_WAIT).is_some(),
    )?;
    if let Some(maps) = engine.maps() {
        let lost = splice_engine::subject::uncovered(seq, maps, (frame, frame + 1));
        if !lost.is_empty() {
            eprintln!("warning: {}", splice_engine::subject::told(&lost));
        }
    }
    let root = media_root(args);
    let find = |m: &splice_model::schema::Media| splice_engine::resolve_media(m, root.as_deref());
    let stands = splice_engine::upright::told_now(seq, None, (frame, frame + 1), &find);
    stands.unwrap_or_else(|unread| vec![unread]).iter().for_each(|l| eprintln!("warning: {l}"));
    let out = Path::new(out);
    let ext = out.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => {
            let px = signal_rgba(&engine, &gpu, &tex, enc)?;
            let mut data = Vec::with_capacity(px.len() * 2);
            for v in px {
                data.extend_from_slice(&((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_be_bytes());
            }
            let mut bytes = Vec::new();
            let mut enc = png::Encoder::new(&mut bytes, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Sixteen);
            let mut writer = enc.write_header().map_err(|e| Fail(2, e.to_string()))?;
            writer.write_image_data(&data).map_err(|e| Fail(2, e.to_string()))?;
            writer.finish().map_err(|e| Fail(2, e.to_string()))?;
            file.write(&bytes)?;
        }
        "exr" | "rgba16f" | "raw" => {
            let lin = splice_render::Compositor::target(&gpu, w, h).map_err(|e| Fail(1, e.to_string()))?;
            engine.to_linear(&gpu, &tex, &lin, enc)?;
            let (_, _, px) = splice_render::read_texture(&gpu, &lin).map_err(|e| Fail(1, e.to_string()))?;
            let bytes = if ext == "exr" {
                splice_media::encode::exr(w, h, &px).map_err(|e| Fail(2, e.to_string()))?
            } else {
                px.iter().flat_map(|v| half::f16::from_f32(*v).to_le_bytes()).collect()
            };
            file.write(&bytes)?;
        }
        _ => return Err(usage("render-frame writes .png (16-bit R'G'B'A), .exr or .rgba16f (linear light)")),
    }
    if args.flag("json") {
        print_json(&report);
    } else {
        for n in &report.notices {
            eprintln!("notice: {n}");
        }
        println!("wrote {} (frame {frame}, {} layers)", out.display(), report.layers);
    }
    Ok(ExitCode::SUCCESS)
}

/// How `splice export` delivers the sound: stereo under -1 dBTP unless asked otherwise, as the
/// application's dialog starts.
fn finishing(args: &Args) -> Result<splice_audio::deliver::Finishing, Fail> {
    let mut f = splice_audio::deliver::Finishing::default();
    if let Some(l) = args.get("audio-layout") {
        f.delivery =
            splice_audio::render::Delivery::parse(l).map_err(|e| usage(&format!("--audio-layout {l}: {e}")))?;
    }
    let number = |name: &str, range: std::ops::RangeInclusive<f64>| -> Result<Option<f64>, Fail> {
        let Some(text) = args.get(name) else { return Ok(None) };
        let v = text.parse().ok().filter(|v| range.contains(v));
        v.map(Some)
            .ok_or_else(|| usage(&format!("--{name} {text}: a number from {} to {}", range.start(), range.end())))
    };
    f.loudness = number("loudness", -36.0..=-8.0)?;
    f.ceiling = if args.get("ceiling") == Some("off") { None } else { number("ceiling", -24.0..=0.0)?.or(f.ceiling) };
    Ok(f)
}

/// The user's own FFmpeg for H.264, HEVC and AV1, should no other encoder open: `--ffmpeg PATH`, else
/// the one on PATH.
fn external(args: &Args, codec: VideoCodec) -> Result<Option<splice_media::external::ExternalFfmpeg>, Fail> {
    use splice_media::external::{ExternalFfmpeg, PROBE_TIMEOUT, find_on_path};
    if !codec.is_long_gop() {
        return Ok(None);
    }
    match args.get("ffmpeg") {
        Some("off") => Ok(None),
        Some(path) => ExternalFfmpeg::probe(Path::new(path), PROBE_TIMEOUT).map(Some).map_err(|e| Fail(2, e)),
        None => Ok(find_on_path().and_then(|p| ExternalFfmpeg::probe(&p, PROBE_TIMEOUT).ok())),
    }
}

fn export(args: &Args) -> Result<ExitCode, Fail> {
    let [_, path, out] = args.positional.as_slice() else { return Err(usage("export <project> <out>")) };
    let imported = open(path, args)?;
    let project = &imported.project;
    let guard = guard(args, path, project);
    let file = writable(&guard, out)?;
    let report_to = args.get("report").map(|r| writable(&guard, r)).transpose()?;
    if let (Out::File(movie), Some(Out::File(report))) = (&file, &report_to)
        && same_file(movie, report)
    {
        return Err(usage(&format!("--report {} is the exported file: choose another file.", report.display())));
    }
    let sequence = sequence_of(args);
    // The reference export's limits: frame size and length with its messages, then the
    // model's (clip, media and track counts).
    splice_engine::export::check_sequence(splice_engine::plan::sequence(project, &sequence)?)?;
    splice_model::validate::export_limits(&splice_model::migrate::export_reference(project))
        .map_err(|e| Fail(1, e.message.clone()))?;
    let seq = splice_engine::plan::sequence(project, &sequence)?;
    let finishing = finishing(args)?;
    // (The name of a picture is an image sequence's.)
    let own = Path::new(out).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    let own = if own == "tif" { "tiff" } else { own.as_str() };
    let picture = splice_media::pictures::Picture::parse(own).map(|_| own);
    let codec_name = args.get("codec").or(picture).unwrap_or("prores_hq");
    let codec = VideoCodec::parse(codec_name).ok_or_else(|| usage(&format!("unknown codec {codec_name}")))?;
    let mut options = ExportOptions::new(codec);
    options.sequence = sequence;
    if let Some(r) = args.get("range") {
        let (a, b) = split_range(r)?;
        options.range = Some((parse_time(a, seq)?, parse_time(b, seq)?));
    }
    options.bitrate = args.get("bitrate").map(|b| b.parse()).transpose().map_err(|_| usage("--bitrate BPS"))?;
    options.hw_device = args.get("hw-device").map(str::to_owned);
    options.quality = args.get("quality").map(|q| q.parse()).transpose().map_err(|_| usage("--quality N"))?;
    options.audio_bitrate = args
        .get("audio-bitrate")
        .map(|b| b.parse().ok().filter(|b| (32_000..=512_000).contains(b)))
        .map(|b| b.ok_or_else(|| usage("--audio-bitrate: 32000 to 512000")))
        .transpose()?;
    options.external = external(args, codec)?;
    options.picture_only = args.flag("no-audio") || codec.picture_color().is_some();
    options.alpha = args.flag("alpha");
    options.burn_captions = args.flag("burn-captions");
    options.timecode = !args.flag("no-timecode");
    if let Some(c) = args.get("color-space") {
        options.color_space = splice_engine::ColorSpace::parse(c)
            .ok_or_else(|| usage(&format!("--color-space {c}: source, rec709, pq or hlg")))?;
    }
    if let Some(c) = args.get("container") {
        options.container =
            Some(splice_media::encode::Container::of_path(Path::new(&format!("x.{c}"))).ok_or_else(|| {
                usage(&format!("--container {c}: mov, mp4, mxf, mkv, or a picture's (png, tif, dpx, exr)"))
            })?);
    }
    // Ctrl-C cancels: the export stops before its next frame, removes its partial file and
    // leaves the destination as it was.
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    on_interrupt(move || flag.store(true, Ordering::SeqCst));
    options.cancel = Some(cancel.clone());
    let cancelled = || Fail(130, "export cancelled; nothing was written".into());
    let gpu = gpu()?;
    let mut engine = Engine::new(&gpu, engine_options(args)?);
    let mut handed = None;
    let root = media_root(args);
    // Clips whose sound is separated: from the parts Splice worked out, else as they are.
    let parts = splice_audio::parts::Store::new(args.get("separated").unwrap_or_default());
    let (sound, range) = (!options.picture_only, options.range);
    let find = |m: &splice_model::schema::Media| splice_engine::resolve_media(m, root.as_deref());
    let stand = if args.flag("lost-agreed") {
        Vec::new()
    } else {
        let span = splice_engine::export::export_range(seq, options.range)?;
        match splice_engine::upright::told_now(seq, None, span, &find) {
            Ok(stand) => stand,
            Err(unread) => {
                // (What is missing is said in the words for that.)
                match splice_engine::export::check_footage(&mut engine, seq, span, Some(&cancel)) {
                    Err(splice_engine::EngineError::Cancelled) => return Err(cancelled()),
                    other => other?,
                }
                return Err(splice_engine::EngineError::Plan(unread).into());
            }
        }
    };
    if !stand.is_empty() {
        let asks = format!("{}\n{}", stand.join("\n"), splice_engine::subject::LIKE_THIS);
        return Err(splice_engine::EngineError::Plan(asks).into());
    }
    let lacks = || if sound { splice_audio::parts::not_ready(&parts, seq, range, &find) } else { Vec::new() };
    let mut as_it_is = lacks();
    // (Now: the sound can still be separated first.)
    let told = splice_audio::parts::said_not_ready(&as_it_is);
    told.iter().for_each(|w| eprintln!("warning: {w}"));
    if sound {
        let root = root.clone();
        let provider =
            splice_audio::source::MediaProvider::new(move |m| splice_engine::resolve_media(m, root.as_deref()))
                .with_parts(parts.clone());
        let span = splice_engine::export::export_range(seq, options.range)?;
        // Footage that is missing or too short is said as the picture's, before the sound is mixed.
        match splice_engine::export::check_footage(&mut engine, seq, span, Some(&cancel)) {
            Err(splice_engine::EngineError::Cancelled) => return Err(cancelled()),
            other => other?,
        }
        let sound = splice_audio::deliver::program(seq, span, finishing, Arc::new(provider), &cancel, || {})
            .map_err(|e| if cancel.load(Ordering::SeqCst) { cancelled() } else { Fail(1, format!("sound: {e}")) })?;
        options.audio = Some(sound.source);
        handed = Some(sound.handed);
    }
    let report = match splice_engine::export(&mut engine, &gpu, project, Path::new(out), options) {
        Err(splice_engine::EngineError::Cancelled) => return Err(cancelled()),
        other => other?,
    };
    let mut warnings: Vec<String> = handed.iter().flat_map(|h| h.warnings()).collect();
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    // (And what turned out to be damaged when it was read.)
    as_it_is.extend(lacks());
    let as_it_is = splice_audio::parts::said_not_ready(&as_it_is);
    as_it_is.iter().filter(|_| as_it_is != told).for_each(|w| eprintln!("warning: {w}"));
    warnings.extend(as_it_is);
    let mut full = serde_json::to_value(&report).unwrap_or_default();
    full["warnings"] = warnings.into();
    if let Some(file) = report_to {
        let movie = report.encode.path.display();
        file.write(serde_json::to_string_pretty(&full).unwrap_or_default().as_bytes()).map_err(|Fail(code, e)| {
            Fail(code, format!("The movie is finished: {movie}. Its report could not be written: {e}"))
        })?;
    }
    if args.flag("json") {
        print_json(&full);
    } else {
        for n in &report.notices {
            eprintln!("notice: {n}");
        }
        println!(
            "wrote {}: {} frames from frame {}, {} ({}), {:.1} s; per frame: render {:.1} ms, planes {:.1} ms, encode {:.1} ms",
            report.encode.path.display(),
            report.frames,
            report.first,
            report.encode.encoder,
            report.timecode.as_ref().map_or("no timecode".into(), |tc| format!("starts at {tc}")),
            report.seconds,
            report.render_ms,
            report.planes_ms,
            report.encode_ms
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn convert(args: &Args) -> Result<ExitCode, Fail> {
    let [_, input, output] = args.positional.as_slice() else { return Err(usage("convert <in> <out>")) };
    let opened = open_reporting(input, args)?;
    let file = writable(&guard(args, input, &opened.imported.project), output)?;
    for id in &opened.colour.untagged_bt601 {
        println!(
            "colour: media {id} has no matrix tag and no colorMatrix: colorMatrix bt601, as the reference reads it"
        );
    }
    for id in &opened.colour.forced_bt601 {
        println!("colour: media {id} is tagged SMPTE 240M or FCC: read as BT.601, as the reference does");
    }
    let imported = opened.imported;
    for note in &imported.report.notes {
        println!("note: {note}");
    }
    splice_model::migrate::validate_native(&imported.project)
        .map_err(|e| Fail(1, format!("not written: the converted project would not open: {}", e.message)))?;
    file.write(splice_model::migrate::save_native(&imported.project).as_bytes())?;
    println!("wrote {output} (format {})", splice_model::schema::SCHEMA_VERSION);
    Ok(ExitCode::SUCCESS)
}

fn plan(args: &Args) -> Result<ExitCode, Fail> {
    let [_, path] = args.positional.as_slice() else { return Err(usage("plan <project> --at <time>")) };
    let imported = open(path, args)?;
    let seq = splice_engine::plan::sequence(&imported.project, &sequence_of(args))?;
    let at = parse_time(args.get("at").ok_or_else(|| usage("plan needs --at"))?, seq)?;
    let plan = splice_engine::plan_frame(seq, seq.frame_rate.frame_floor(at), Strictness::Monitor)?;
    println!("{plan:#?}");
    Ok(ExitCode::SUCCESS)
}

/// Renders frames as the monitor does and reports the time per frame (GPU work waited for).
fn bench(args: &Args) -> Result<ExitCode, Fail> {
    let [_, path] = args.positional.as_slice() else { return Err(usage("bench <project>")) };
    let imported = open(path, args)?;
    let seq = splice_engine::plan::sequence(&imported.project, &sequence_of(args))?;
    let from = match args.get("at") {
        Some(t) => seq.frame_rate.frame_floor(parse_time(t, seq)?),
        None => 0,
    };
    let frames: i64 =
        args.get("frames").map(|f| f.parse()).transpose().map_err(|_| usage("--frames N"))?.unwrap_or(120);
    let (w, h) = match args.get("size") {
        Some(s) => {
            let (a, b) = s.split_once('x').ok_or_else(|| usage("--size WxH"))?;
            (a.parse().map_err(|_| usage("--size WxH"))?, b.parse().map_err(|_| usage("--size WxH"))?)
        }
        None => (seq.width, seq.height),
    };
    let mode = args.get("mode").unwrap_or("playback");
    let gpu = gpu()?;
    let mut engine = Engine::new(&gpu, engine_options(args)?);
    let target = splice_render::Compositor::target(&gpu, w, h).map_err(|e| Fail(1, e.to_string()))?;
    let mut session = splice_engine::PlaybackSession::new(sequence_of(args), 1.0);
    let mut times = Vec::new();
    let mut decode = Vec::new();
    let mut upload = Vec::new();
    let mut composite = Vec::new();
    let slot = 1000.0 / seq.frame_rate.as_f64();
    let started = std::time::Instant::now();
    for i in 0..frames {
        let t0 = std::time::Instant::now();
        let time = seq.frame_rate.frames(from + i);
        let report = match mode {
            "playback" => session.render(&mut engine, &gpu, &imported.project, time, &target)?,
            "seek" => engine.render(&gpu, &imported.project, &sequence_of(args), time, &target)?,
            other => return Err(usage(&format!("--mode {other}: playback or seek"))),
        };
        gpu.wait();
        times.push(t0.elapsed().as_secs_f64() * 1e3);
        decode.push(report.timings.decode_ms);
        upload.push(report.timings.upload_ms);
        composite.push(report.timings.composite_ms);
    }
    let wall = started.elapsed().as_secs_f64();
    let warm: Vec<f64> = times.iter().copied().skip(5).collect();
    let mut sorted = warm.clone();
    sorted.sort_by(f64::total_cmp);
    let mean = warm.iter().sum::<f64>() / warm.len().max(1) as f64;
    let p95 = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(0.0);
    let late = warm.iter().filter(|t| **t > slot).count();
    let summary = serde_json::json!({
        "adapter": gpu.summary.name,
        "mode": mode,
        "size": format!("{w}x{h}"),
        "frames": frames,
        "rate": seq.frame_rate.to_string(),
        "slotMs": slot,
        "meanMs": mean,
        "p95Ms": p95,
        "maxMs": sorted.last().copied().unwrap_or(0.0),
        "framesOverSlot": late,
        "meanDecodeMs": decode.iter().skip(5).sum::<f64>() / warm.len().max(1) as f64,
        "meanUploadMs": upload.iter().skip(5).sum::<f64>() / warm.len().max(1) as f64,
        "meanCompositeSubmitMs": composite.iter().skip(5).sum::<f64>() / warm.len().max(1) as f64,
        "wallSeconds": wall,
        "fps": frames as f64 / wall,
        "playback": session.stats(),
    });
    print_json(&summary);
    Ok(ExitCode::SUCCESS)
}

fn codecs() -> Result<ExitCode, Fail> {
    splice_media::init();
    for name in VideoCodec::PRESETS {
        let codec = VideoCodec::parse(name).expect("preset");
        let p = codec.planar();
        println!(
            "{name:14} {}, {}-bit {} {}",
            codec.name(),
            p.depth,
            match (p.log2_chroma_w, p.log2_chroma_h) {
                (0, 0) => "4:4:4",
                (1, 0) => "4:2:2",
                _ => "4:2:0",
            },
            if p.alpha { "with alpha" } else { "" }
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// A stabilisation analysis into the store (`--store`, else `<media root>/.effects/stabilize`):
/// prints the analysis id and what it found as JSON; progress on stderr.
fn stabilize(args: &Args) -> Result<ExitCode, Fail> {
    use splice_engine::stabilize::{Status, Store};
    let store = match (args.get("store"), media_root(args)) {
        (Some(dir), _) => Store::new(dir),
        (None, Some(root)) => Store::under_media_root(&root),
        _ => return Err(usage("stabilize needs --store DIR or --media-root DIR")),
    };
    let stabilizer = splice_engine::stabilize::Stabilizer::new(store);
    let id = match (args.positional.get(1), args.get("analysis")) {
        (None, Some(id)) => {
            stabilizer.start_reference(id).map_err(|e| Fail(1, e))?;
            id.to_owned()
        }
        (Some(media), None) => {
            let seconds = |name: &str| -> Result<f64, Fail> {
                args.get(name)
                    .ok_or_else(|| usage(&format!("stabilize needs --{name}")))?
                    .parse()
                    .map_err(|_| usage(&format!("--{name}: seconds")))
            };
            stabilizer.start(Path::new(media), seconds("in")?, seconds("out")?).map_err(|e| Fail(1, e))?
        }
        _ => return Err(usage("stabilize <media> --in S --out S, or stabilize --analysis ID")),
    };
    let mut last = -1.0;
    let status = loop {
        match stabilizer.status(&id) {
            Status::Running { progress } => {
                if progress - last >= 0.1 {
                    eprintln!("stabilize {id}: {:.0} %", progress * 100.0);
                    last = progress;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            other => break other,
        }
    };
    match status {
        Status::Done { frames, source, offset, shake } => {
            print_json(&serde_json::json!({
                "analysis": id, "state": "done", "frames": frames, "source": source, "offset": offset,
                "shake": {"before": shake},
            }));
            Ok(ExitCode::SUCCESS)
        }
        Status::Failed(e) => Err(Fail(1, e)),
        other => Err(Fail(1, format!("{other:?}"))),
    }
}

fn run(raw: &[String]) -> Result<ExitCode, Fail> {
    let args = Args::parse(raw)?;
    match args.positional.first().map(String::as_str) {
        Some("validate") => validate(&args),
        Some("probe") => probe(&args),
        Some("render-frame") => render_frame(&args),
        Some("export") => export(&args),
        Some("convert") => convert(&args),
        Some("plan") => plan(&args),
        Some("codecs") => codecs(),
        Some("bench") => bench(&args),
        Some("stabilize") => stabilize(&args),
        Some("raw") => raw::run(&args),
        _ => Err(usage("")),
    }
}

/// `splice mcp`: the editor itself does it, which is installed beside this program.
fn mcp(args: &[String]) -> Result<ExitCode, Fail> {
    let here = std::env::current_exe().map_err(|e| Fail(2, e.to_string()))?;
    let editor = here.with_file_name(format!("splice-app{}", std::env::consts::EXE_SUFFIX));
    let window = args.iter().any(|a| a == "--window");
    let mut c = std::process::Command::new(&editor);
    c.arg(if window { "--mcp-window" } else { "--mcp" });
    for a in args {
        match a.as_str() {
            "--window" => {}
            "--pictures" => _ = c.arg("--mcp-pictures"),
            "--join" => _ = c.arg("--mcp-join"),
            a => _ = c.arg(a),
        }
    }
    #[cfg(unix)]
    {
        // (In this program's place, so that a signal to stop reaches it.)
        let e = std::os::unix::process::CommandExt::exec(&mut c);
        Err(Fail(2, format!("{}: {e}", editor.display())))
    }
    #[cfg(not(unix))]
    {
        let status = c.status().map_err(|e| Fail(2, format!("{}: {e}", editor.display())))?;
        Ok(ExitCode::from(status.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1)))
    }
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,wgpu_hal=error,wgpu_core=error,naga=error"),
    )
    .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.as_slice(), [a] if a == "--version" || a == "-V") {
        let commit = option_env!("SPLICE_BUILD_COMMIT").filter(|c| !c.is_empty());
        let commit = commit.map(|c| format!("commit {}", &c[..c.len().min(12)])).unwrap_or("local build".into());
        println!("splice {} ({commit})", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let done = match args.split_first() {
        Some((first, rest)) if first == "mcp" => mcp(rest),
        _ => run(&args),
    };
    match done {
        Ok(code) => code,
        Err(Fail(code, msg)) => {
            eprintln!("splice: {msg}");
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_too_early_for_the_fonts_waits_for_them_and_is_drawn_again() {
        let read = std::cell::Cell::new(false);
        let mut drawn = 0;
        let mut draw = || {
            drawn += 1;
            Ok(read.get())
        };
        let made = in_its_fonts(&mut draw, |right| !right, || !read.replace(true));
        assert!(matches!(made, Ok(true)), "in its own font");
        // Nothing to wait for.
        assert!(matches!(in_its_fonts(&mut draw, |right| !right, || unreachable!()), Ok(true)));
        assert_eq!(drawn, 3);
        // They are not read in time.
        let late = in_its_fonts(|| Ok(()), |_| true, || false);
        assert!(matches!(late, Err(Fail(1, why)) if why.contains("fonts could not be read in time")));
    }
}
