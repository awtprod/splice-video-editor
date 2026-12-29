# splice-engine

Phases 2, 3a, 3b and 3c of the native rewrite ("Picture", "Colour", nests and multicam, effects;
`docs/native/architecture.md`): one render graph for
the monitor and the export. The engine evaluates a `splice-model` sequence at a time and draws it
through `splice-render`'s compositor on the caller's `wgpu` device, decoding through
`splice-media`'s decoder pool and decode-ahead workers. The export renders the same frames at
sequence size and hands them to `splice-media`'s encoder.

```sh
cargo test -p splice-engine                    # plan and geometry units; engine tests on lavapipe/WARP
cargo run -p splice-cli -- render-frame project.json frame.png --at 01:00:10:00
cargo run -p splice-cli -- export project.json out.mov --codec prores_hq --range 10:20
```

## API

```rust
use splice_engine::{Engine, EngineOptions, SequenceId, PlaybackSession, ExportOptions};

// One engine per device. `Gpu::new` makes a device; an application that already has one
// (egui's) wraps it with `splice_render::Gpu::from_device(instance, adapter, device, queue)`.
let mut engine = Engine::new(&gpu, EngineOptions { media_root: Some(dir), ..Default::default() });

// A monitor frame: `target` is an Rgba16Float texture the caller made on the same device
// (render attachment + texture binding), any size: the sequence is fitted into it. It receives
// premultiplied linear light, which `splice_render::Presenter` (or the app's own pass) shows.
let report = engine.render(&gpu, &project, &SequenceId::Main, time, &target)?;
// `report.notices`: what could not be drawn as asked (see below); `report.sources`: which
// source frame each clip showed; `report.timings`.

// Playback: decodes ahead of the playhead in the play direction (rate 1, 2, -1, ...).
let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
session.render(&mut engine, &gpu, &project, time, &target)?;   // once per displayed frame
session.set_rate(-2.0);                                         // J twice

// Export: the same frames at sequence size, encoded.
let mut options = ExportOptions::new(VideoCodec::parse("prores_hq").unwrap());
options.range = Some((in_time, out_time));                      // [in, out), out exclusive
let report = splice_engine::export(&mut engine, &gpu, &project, Path::new("out.mov"), options)?;
```

| Item | What it is |
|---|---|
| `Engine::render(gpu, project, sequence, time, target)` | The frame shown at `time` (a `splice_model::Time` on the sequence's timeline: frame `floor(time × rate)`) into the caller's texture, linear light. Does not wait for the GPU. |
| `Engine::render_frame(gpu, sequence_project, frame, w, h, strictness)` | Timeline frame `frame` into the engine's working texture, returned with what it holds (`Encoding::Signal` by default). The export and stills use it. |
| `PlaybackSession` | Per-source `ReadAhead` workers started at the frame each clip needs, in the play direction, at the step its speed and the play rate need; clips about to start (`lookahead`, 1 s) are prepared early; workers stop 2 s after their source leaves the playhead. A cut to another part of the same file gets a decoder of its own, opened ahead. The pictures queued and those in the frame cache keep to `EngineOptions::cache_bytes` together (one picture each decoder may always queue); decoders are few, and one that is done goes on to the next clip of its file. With `hold_late` (the monitor; not a render) a frame that is late is stood in for by the newest decoded one before it, never kept in a cache, and a decoder more than 0.4 s behind goes on from a keyframe ahead. `stats()`: frames ready in time, missed, held and jumps. |
| `Engine::set_reduce(n)` | Pictures drawn for the monitor use sources halved `n` times (0–2, never to a longer side under 480 pixels) after decoding. Placement, effects and titles use the whole size, so only sharpness changes. `Strictness::Export` ignores it. `examples/playback_cost.rs` measures what each step costs |
| `Engine::set_waits(false)`, `Walk` | For a monitor: a frame that lacks a pipeline (the graphics processor's programs, compiled when first used) is `EngineError::Preparing` instead of a wait; they are made on threads beside. A `Walk` goes through a project one plan at a time (`follow`, `step`, `play`, `stop`), from the playhead outwards, at every frame where what a clip takes can change (its ends, transitions, keyframes and nested cuts), while playing at every frame of the next 3 s, and has them made ahead; `Engine::know(path, shape)` tells it what a file's pictures are like before one is drawn. An engine waits by default (an export, a tool). |
| `export(engine, gpu, project, path, options)` | Frames `[first, stop)` (whole timeline by default), start timecode = sequence start + `first` (wrapped at midnight), sound from `options.audio` (refused without it unless `picture_only`). The file is written under a temporary name beside `path` and moved over it only when complete: a failure or a cancellation leaves what was at `path` untouched. `options.progress` may return `ExportControl::Stop`; `options.cancel` is a flag any thread can set; it is honoured before each frame and once more just before the finished file is put in place (`Encoder::finish_unless`). With `options.replace`, only the file that leave was given for (`guard::Leave`) is replaced: another at `path` stays and the finished one goes beside it (`report.encode.path`). The caller checks `path` first with `guard::Guard`, the write rule of the application and the command. Read-back is double-buffered (frame N's planes are converted and copied while N + 1 renders). Only clips and transition tails inside the range are checked and opened. |
| `plan::plan_frame(sequence_project, frame, strictness)` | The pure evaluation (no GPU, no decoding): a `FramePlan` of layers and dissolves. `Strictness::Export` adds the reference export's refusals (offline media, missing handles). |
| `SequenceId` | `Main`, or `Nested(media_id)`: the nested sequence a media item holds, rendered on its own. |
| `multicam_at(sequence_project, selected, time)` | The multicam clip under the playhead (the selected one if it covers `time`, else the highest; the reference viewer's choice) as a `MulticamPosition`: clip, media, the multicam's own time there, the angle on screen, the angle count. |
| `Engine::render_multicam(gpu, project, sequence, position, playing, target)` | The multi-angle viewer: every angle at the multicam's time in a 2×2 (up to four) or 3×3 grid, fitted in its tile, the active angle bordered yellow (red while `playing`), an angle that does not cover the time dimmed to 15 %. Same target rules as `render`; call once per displayed frame. `GridReport::tiles` has each tile's rectangle, name, range and source frame for labels and clicks. Choosing an angle is the model's edit `splice_model::edit::multicam::switch_angle` (cut at the playhead, or switch the whole clip). |
| `Engine::nest_cache_stats()` | Nested-sequence frames reused and drawn (`EngineOptions::nest_frames`, default 8, are kept on the GPU). |
| `color_interpretation(media)` | How a media item reads its source's untagged colour (`colorMatrix`, and `colorRange`/`colorPrimaries`/`colorTransfer` when present). A tag in the stream wins, as in the reference. Uploaded frames are cached per interpretation, so two media items on one file can read it differently; decoders and decoded frames are shared per file (decoding does not depend on it). |
| `reference::open_project(text, resolve)`, `reference::apply_reference_colour_rule(&mut project, probe)` | Opening a reference (Electron) project so it keeps its look: every untagged Y'CbCr source without `colorMatrix` is read as BT.601 (`colorMatrix: "bt601"` written into the project) and every 240M- or FCC-tagged source as BT.601 (`colorMatrixOverride`), as the reference does; native projects are left alone. `probe_colour(path)` reads a file's tags from its first picture. `splice convert` and every `splice` command use `open_project`. splice-app (PR #41) applies this rule itself while it probes media; it should call `apply_reference_colour_rule` with its own probe (or `probe_colour`) when it opens a reference project, so there is one rule. |
| `Engine::release()`, `held()` | Closes every source and drops cached frames and working textures. At most `MAX_OPEN_SOURCES` (16) sources stay open (least recently used goes back to the pool) and working textures for `MAX_TARGET_SIZES` (2) output sizes. |
| `EngineOptions::monitor` | How `Engine::render` turns the composite into light for a monitor: `Scene` (the BT.709 camera curve undone, the default) or `Display` (BT.1886, gamma 2.4: what a reference display shows; the editor's monitor uses it so it matches an SDR display conversion of the export). |
| `ExportOptions::color` | The file's colour encoding (`splice_media::encode::OutputColor`: matrix, range, primaries, transfer); `None` is BT.709 limited range. The planes are converted to it, not only labelled. |
| `EngineOptions` | `media_root` (the reference's `/media/...` URLs), `resolver` (any media → file mapping), `originals` (the same for the original files, when `resolver` gives proxies: a stabilisation is looked up by its original), `blend` (`Signal`, default, or `Linear`), decoder pool, RAM cache and GPU frame cache sizes. |
| `Engine::scopes(gpu, texture, encoding, settings)` | Waveform, RGB parade, vectorscope and R/G/B/luma histograms counted on the GPU from a composite's **signal** (what the export writes, 16-bit float, not the display): a monitor target (`Encoding::Linear`) or `render_frame`'s result. `ScopeSettings` (columns 480, levels 256, 128 vector cells, at most 960 × 540 samples, as the reference's `scopes.js`) → `ScopeData` (counts, plus samples above 1 and below 0 per channel). For splice-app to draw. |
| `ExportOptions::color_space` | `ColorSpace::Source` (default: a single HDR source's PQ or HLG when the format carries HDR, else Rec. 709), `Rec709`, `Pq` (SDR conformed with 203 cd/m² as reference white), `Hlg` (HLG sources only). `splice export --color-space`. |
| `Engine::set_matte_view(Some(clip))` | The monitor shows that clip's alpha (crop, masks, key, opacity) as opaque grey (`effects-ui.js`'s "View alpha matte"); exports never draw it. |
| `Engine::stabilizer()`, `stabilize::Stabilizer` | Stabilisation analyses on the engine's store: `start(path, in, out)` returns the analysis id (what `effects.stabilize.analysis` holds), `status(id)` (`Running { progress }`, `Done { frames, source, offset, shake }`, `Failed`, `Cancelled`, `Unknown`), `cancel(id)` (waits until the job has stopped and left nothing behind), `wait(id)`. `stabilize::analyze` runs one in the caller's thread with a progress callback that can stop it. `splice stabilize <media> --in S --out S` on the command line. |
| `EngineOptions::stabilize_store` | Where analyses are kept (default `<media_root>/.effects/stabilize`, the reference's store). |
| `Engine::set_program(Some(Program))`, `colour::*` | The HDR program an export renders (BT.2020 PQ or HLG; the export sets it for its frames). `colour::plan`, `build_chain`, `ChainCache`: a clip's grade as the compositor's tables (see "Colour"). |

## What it draws

Rules are the reference export's (`render_movie.py`); the full list with citations is in the
architecture document's evidence (`docs/native/architecture.md`, "Phase 2").

- **Sequence**: width, height and exact rate from the project; black where nothing is drawn.
  A source's pixel aspect ratio is honoured (anamorphic sources show at their display shape);
  the model has no sequence pixel aspect yet, so sequences are square-pixel.
- **Tracks**: higher tracks on top; titles above the video clips of their track; hidden tracks
  (`trackState`, title tracks falling back to their video track) and disabled clips draw
  nothing; gaps are black.
- **Which source frame**: timeline frame `n` samples the source at `in + (n/rate − start) ×
  speed` and shows the last frame starting at or before that instant plus 1 µs (the frame
  start, not its centre). Reverse: `in + (length − (n/rate − render start)) × speed`, the last
  frame starting more than 1 µs before it. Speed ramps (`keyframes.speed`) use the model's ramp
  integral (`edit::curves::ramp_source`); a 0 % segment is a freeze. Stills (by file extension
  or `still`) show their only frame. Subclips add their parents' `subclipIn`. Source times are
  on the container's clock (the reference's), converted to the decoder's frame numbers with
  `FrameIndex::frame_at_time`.
- **Fit and transform**: contain-fit with both sides rounded down to even and the offset to
  even; scale (of the frame-sized layer, rounded down to even), clockwise rotation about the
  layer's centre, position truncated to whole pixels (`geometry.rs`). One resample from the
  source to the output.
- **Opacity, crop**: opacity multiplies alpha; the crop is a matte on the fitted picture with an
  inward feather (`crop.*` keyframes too); both keyframable. Keyframes use the model's curves
  (linear, hold, ease in/out, bezier, the older smoothstep) evaluated exactly at the frame
  start, clip-local timeline time; values hold before the first and after the last key.
- **Transitions** (on the incoming clip, from `start − transitionBefore` for
  `transitionDuration`, default 0.5 s): *cross dissolve* `A·(1 − p) + B·p` of the two composites
  (below + outgoing, below + incoming), `p` at each frame's start, the outgoing clip continuing
  past its end for the tail; with nothing before it, a fade-in of the clip's alpha. *Wipe*: a
  hard edge moving left to right across the frame (`X < W·p`). *Dip to black* (`fade`): a gain on
  each clip's own picture, the outgoing clip over `transitionBefore`, the incoming over the
  rest; `pictureDip` retimes it. A disabled side dissolves or wipes against what is below.
  `transitionClock` retimes dissolves and wipes. `transitionStyle` beside them says which way a wipe
  goes, how soft its edge is (% of the way), whether it is a *push* (both pictures move) or a *slide*
  (the incoming one moves over the other); where the incoming clip is transparent the track below shows,
  as it does after the transition; and a dip's colour (`sweep.rs`); at both ends the picture is one
  clip's, to the bit. Premiere transitions the editor cannot
  reproduce (`native`) play as dissolves, with a notice.
- **Titles** (`title.rs`, `text.rs`, `fonts.rs`, `glyphs.rs`): any typeface the computer has, by
  family, weight and italic; DM Sans and IBM Plex Mono are bundled. Size in percent of the frame
  height, colour, anchor and alignment, letter and line spacing, outline, shadow (colour,
  strength, offset, softness; the reference's 3-pixel black one when none is set) and a
  background box. The picture is a clip's: position, scale, rotation, crop, masks, blend mode,
  grade, opacity and their keyframes apply as to a video clip. A title is drawn once for each
  look and size and then moved on the GPU: at 4K, three animated titles cost one drawing each
  for the whole clip (`cost_of_three_animated_titles_at_4k` measures it).
  - *Fonts* are listed on a thread of their own (names only), read when a title needs one and kept
    up to 192 MiB. A file that cannot be read is left out. `SPLICE_FONT_DIRS` (a path list)
    replaces the system's font folders. A typeface that is not here is drawn in DM Sans and
    reported ("font "X" is not available; DM Sans is used") by the frame, the inspector and the export;
    the project keeps the name. While the fonts are still being read the monitor draws such a title
    in DM Sans, says so and draws it again when they are there (it waits 5 s at most, once); an
    export waits up to 3 minutes and is refused after that, never written in the stand-in.
  - *Text* is shaped with harfrust (HarfBuzz's rules): ligatures, kerning, marks, Arabic joining,
    and bidirectional lines. A character the typeface lacks is taken from an installed font that
    has it (Noto and the systems' own first), a box is drawn when none has. Colour emoji are
    drawn from COLR shapes (versions 0 and 1, a layer in the text's colour too) and from PNG
    strikes (CBDT, sbix), not from SVG tables. Letter spacing goes between characters as a reader
    sees them, not inside an Indian syllable. Not here: vertical text, variable-font axes other than weight and
    italic, OpenType features by choice.
  - *Bounds*: 500 characters and 20 lines are drawn, a title's picture is at most 8192 pixels a side
    and 4096² in area (drawn smaller and enlarged beyond it), 128 pictures or 384 MiB are kept.
    A glyph is read and drawn once however often it is there; colour ones have at most 640 pixels a
    side and 4096² together. What a font asks for is counted before it is drawn (`glyph_cost.rs`: points,
    CFF programs, layers of layers) and limited for each glyph and for the title, in work, not
    in time, so every computer draws the same. A colour glyph over its share is drawn at a
    quarter of the size, then plain; a typeface over it is replaced by DM Sans; the last two are
    reported. No ordinary font comes near (Noto CJK's heaviest character has a thirtieth of its
    share in a title of 500 different ones). Listing reads each table once, at most 64 MiB of a file
    and 4 GiB of all.
  - *Rolls and crawls* (`roll.rs`): the text goes up, left or right over the clip's length, from off
    the frame to off it, or starting or ending on it (5 % in, or in the middle when it fits), with a
    rest at the end and an ease; with both ends on the frame it slows over its last steps. A clip length within a frame of one that gives whole pixels a
    frame gives them exactly; otherwise the text is placed between pixels, in the monitor and an
    export alike. In a roll a tab makes two columns either side of the anchor and `# ` a heading;
    lines stand on their baselines and are read from the side of their first letter (Arabic and
    Hebrew from the right; a title that stands still from the left, as the reference draws it). At
    most 64 KiB and 2,000 lines (a notice says when a project's text is longer), painted 128 pixels at a time as
    they come into view: a roll of 1,000 lines at 4K keeps under 200 MB and costs a frame no more
    than a title that is moved (`cost_of_a_long_roll_at_4k`). It is a picture the size of the
    frame: cut at the frame's edges when it is scaled or moved.
  - *Line styles* (`lines`): a line can have its own size and weight; such lines stand on their
    baselines, one under the other by their sizes. A line after the last style is as the last.
- **Captions** (`captions.rs`): those on screen are one title over the whole picture in the
  project's caption style, at the top or bottom margin (two, when one says it stands at the other
  edge, as `{\an8}` does), drawn when `Engine::set_captions` asks for
  them (the monitor always, an export with `burn_captions`). A line is broken between words where
  it is wider than 90 % of the frame, or has more characters than the style allows if it says so,
  and is read from the side of its first letter; the letters are smaller where
  the block is too high. SubRip's and WebVTT's tags are read (`caption_marks.rs`): `<i>` and
  `<b>` are drawn (leaning 12 degrees where the typeface has no italics), the rest, `<u>`,
  `<font …>` and `{\…}` codes among it, is left out; an ordinary `<` or `{` is text. 500 characters and 40 lines are drawn; more is reported. The scopes, a
  matte and the "before" picture are without them. Each is drawn once: the first frame of one
  costs some 25 ms more at 4K.
- **Generators**: Premiere's black video.
- **Nested sequences** (`nest.rs`): the reference renders a nest into an intermediate file at
  the nest's own size and rate and cuts that file into the parent. The engine plans the nest's
  frame as part of the parent's plan (`Content::Nested`, the child's own `FramePlan`): the
  parent clip's source time (In point, speed, ramps, freezes, reverse, transition lead) picks
  the child frame on the child's frame grid as it picks a source frame (last frame starting at
  or before the time plus 1 µs), held at the nest's first and last frames; the nest is as long
  as its media duration or its last clip, whichever is later. The child is drawn at its own size
  into its own working textures, turned into a 16-bit premultiplied R'G'B'A frame
  (`Canvas::to_frame`) and placed like a source: fitted (contain), transformed, cropped, faded,
  dipped, dissolved and wiped as a whole. Its background is the export's (black, or transparent
  with alpha), as the reference's intermediate is. Nests may be four levels deep; a fifth, or a
  sequence inside itself (`nestedSequence` id), is refused with the reference's messages (the
  model already refuses both when a project opens). What the child cannot draw is reported on
  the parent clip ("... in nested sequence "Name", clip c3"), in the frame report and the
  export's notices. The child's layers are graded, LUT'd, blended and adjusted exactly as at the
  top level (see "Colour"); in an HDR master the nest is drawn in the programme's PQ or HLG.
  Drawn nest frames are cached by the fingerprint of their plan (every layer, source time,
  transform and transition, each layer's grade values and keyframe mix, LUT content digests,
  blend mode and adjustment layers, nests inside, size, blending, background, the programme and
  the media items' colour reading): a held, slowed or repeated nest frame, or a redraw, is not
  drawn again; any edit inside the nest, a grade or LUT edit included, draws it again. Playback decodes ahead
  for the sources inside nests too. The export checks a nest's own clips (footage, handles) over
  its whole length, as the reference's intermediate render does.
- **Multicam clips**: planned as the plain clips of their angles, as the reference export does
  (`splice_model::editorial::expand_multicam`, shared with `splice-audio`): the clip shows angle
  `multicamAngle` at multicam time `in + (t − start) × speed`, from the angle's `offset` (sync
  by start, timecode, marker or sound all store an offset) and `in`, for its `duration` or its
  media's; where the angle does not cover the clip, black (the timeline keeps the clip's
  length). Keyframes are sliced, retimed fades and dips advanced, and transitions cut, as the
  reference's `angle_clip` does. Speed ramps on a multicam clip, angle indexes out of range and
  multicam angles inside angles are refused with the reference's messages.
- **Blending**: on the gamma-encoded signal by default (`BlendSpace::Signal`, as the reference
  and most editors' Rec.709 timelines do), or in linear light (`BlendSpace::Linear`).

### Colour (phase 3a)

Rules are the reference's (`color_grade.py`, `color-grade.js`, `lut.py`, `render_movie.py`
`_hdr_grade`, `_picture_grade`, `_adjustment_layer`, `effects_engine.blend_channel`); the
differences are in the architecture document ("Phase 3a colour divergences"). Everything runs
in each layer's own draw on the GPU in f32, after the layer is resampled, the same for the
monitor and the export (`splice-render` `colour`).

- **Working space**: Rec. 709 R'G'B', the signal the timeline blends on. Each layer is brought
  into it from its own matrix, range, primaries and transfer. A picture file (PNG, TIFF, JPEG)
  whose transfer is not tagged is read as the reference reads pictures: its code values are the
  signal (`Layer::graphic`); in an HDR master it is sRGB light. An R'G'B' movie of a reference
  project with no transfer tag is read as the Rec. 709 signal too (the import rule writes
  `colorTransfer: "bt709"`). Tagged transfers are read as tagged.
- **Input colour** (`inputColor` of a media item; `splice-media` `camera`, `splice-render`
  `input`): the camera's curve to scene light, the camera's primaries to Rec. 709 without a clamp,
  exposure and white balance as gains in light, then a roll-off (straight to 0.3, then a Möbius
  shoulder that takes the curve's own top to 1.0) and the BT.709 curve; then the rest of the
  grade. So a grade reaches what the camera recorded above white. The values come from the
  makers' documents, named beside each constant. Not covered: DJI D-Log M and D-Log2, LogC3 at an
  index other than EI 800. A media item has an input colour or an input LUT; where a file holds both, the LUT is used.
  Rec. 709, HLG and PQ as an input colour replace the file's own tag. A file that does not tag its
  matrix is read with the input colour's (Rec. 2100's for HLG and PQ, BT.709's for the others), also
  where the project has a `colorMatrix` for it. The reference application keeps
  the field and does not apply it.
- **The grade**, in the reference's order and with its own tables: input LUT (the media's
  `inputLut`, full strength) → brightness and contrast about the pivot (4,096-entry table) →
  saturation about Rec. 709 luma → exposure, temperature/tint, offset, lift, gamma, gain and the
  master and R/G/B curves (Fritsch–Carlson; 4,096-entry tables per channel) → hue vs saturation
  (33³ lattice) → look LUT at its intensity → clamp to 0..1. `grade.bypass` keeps only the input
  LUT. Clips without colour work are not touched (no clamp).
- **Tone and vibrance** (`color.highlights`, `shadows`, `whites`, `blacks`, `vibrance`, -100 to 100;
  `splice-render` `tone`; the reference has none) stand on the exposed and white-balanced picture
  before anything is cut, so what the file holds over white comes back: for a camera's log, PQ or HLG
  in light, after exposure and white balance and before the roll-off, also in an HDR master; for the
  others right after the input LUT, on the signal times the gains of the exposure and white balance,
  which are divided out again because those come later, in a table that cuts. What brightness, contrast and
  the file's end cut off without a tone stays cut; what the tone itself lifts is not. Blacks, shadows,
  highlights and whites are four curves one after the other, the same for each channel. Each rises
  everywhere at every setting (nothing brighter comes out darker) and has no corner in its slope (no
  edge in a ramp); each looks at one pixel only (no halo), and goes on past 0 and 1. Vibrance scales a
  colour about its luma by the square of what it lacks to being pure, and hues of skin by 30 % of
  that. At 0 the stage is not there: the shader is the one it was.
- **The curves over hue, brightness and saturation** (`color.grade.hueHue`, `hueBrightness`,
  `brightnessSat`, `satSat`; `splice-render` `hue_curves`) stand right after hue vs saturation: after
  everything that makes the picture, so the colour picked on the curve is the one seen, and before the
  secondaries and the look. All four read the same pixel, so none moves what another selects. A hue is
  turned at the same luma, brightness is a gain that comes in over the first 0.3 of saturation (greys
  have no hue), and the two saturations multiply. Over a hue a curve goes straight from point to point
  and round from the last to the first, as hue vs saturation does; the other two are smooth, as the
  R/G/B curves are. In an HDR master they are refused as hue vs saturation is.
- **Auto balance and shot match** (`balance`) measure up to 7 pictures over the part of a clip in use,
  drawn small by an engine of their own without what is not the clip's grade, and look for ordinary
  values of the Basic controls (damped least squares, by drawing again). `balance::auto`: black, white
  and the middle of the picture under the clip's wheels, curves, secondaries and look, and a cast by the
  pixels that are nearly grey at several brightnesses: the group of colours that is big and that an
  ordinary light (amber to blue, a way to green) would make of grey, so neither a sky that a lamp's
  light turns grey nor a face is taken for it; without such pixels the colours are left alone.
  `balance::near`: the brightnesses in seven parts and the cast of another clip as it is shown; where
  that comes no nearer, the clip keeps its own values. Always
  from the same start, so the answer does not depend on what the controls stood at. Black pictures and
  bars do not count. The clip is measured by itself, so a window that follows another clip counts where it
  was first put, not where it goes. Refused in words: black, even or offline pictures, titles, adjustment clips,
  keyframes of a control that would be set, a bypassed grade.
- **Secondary corrections** (`color.secondaries`, `secondary`; the reference has none): up to 8, in
  the list's order, after hue vs saturation and before the look LUT, so a look stays the last
  word. `grade.bypass` skips them.
  - *Selection*: the qualifier × the window, then inverted if asked; what is absent selects
    everything. The qualifier reads the clip's working signal (Rec. 709 R'G'B' code values) as the
    corrections above have left it. It is read per output pixel, after the layer was resampled: a
    smaller monitor or a reduced playback quality changes a selection only as far as resampling
    changes the colour of an edge. Saturation is `(max − min) / max`, luma Rec. 709's; a
    pixel without colour has no hue, and a hue counts in full from a difference of 4 of 255 codes.
    A range fades over its softness beyond each end (smoothstep); the clean-up maps the product
    from black–white to 0–1.
  - *Window*: a mask of the effects below, drawn by the same function, so it sits on the
    clip's own picture (before its transform; with stabilisation, on the steadied picture). On an adjustment
    clip it is in frame coordinates. An adjustment clip's masks limit its whole grade; a window
    limits one correction.
  - *Correction*: the primary's formulas and order (contrast about the pivot, saturation with the
    hue turned in Rec. 709 Cb/Cr, exposure and white balance, wheels), mixed in by the selection.
    No curves. One step differs: the primary cuts to 0..1 after the saturation, as the reference
    does, and a correction does not until after the exposure. A colour that the saturation pushed
    over white and the exposure takes down again keeps its shading and hue; the primary makes it flat and brown
    (saturation 200 with exposure −1.2 is the case; without such a pair the two are the same).
  - *What is not selected* is, to the bit, what it is without the corrections, in SDR and in HDR
    programs: codes under black and over white, and colours outside Rec. 709, stay. A soft edge
    goes over from it without a step. In an SDR program the corrected part is cut to 0..1. (A clip
    with a primary grade or a look is cut by those everywhere, with corrections or without. And
    while a clip tagged sRGB, P3, Rec. 2020 or gamma 2.2 dips to black, the dip is done on the
    working signal once the clip has a grade or a correction, on the file's own without.)
  - *HDR programs*: where a grade is allowed (HDR and log sources), the signal is the light encoded
    at 1/2.4 with reference white at 1.0 (below zero for a colour outside Rec. 709), and light over
    white is not cut: below white a selection is the monitor's. The wheels, and a look, cut below
    zero, in the selected part. So do contrast, saturation and hue before they work (a brightness
    worked out with it would be far too low), going into it over the first quarter of their way so
    that a keyframed one does not begin with a jump. A correction's exposure and white balance are
    gains on the signal, as on the monitor; the primary's are, in an HDR master, gains in light. Anywhere else an active correction is refused as any grade is.
  - `secondary.<id>.<field>` keyframes for the window's values and the correction's numbers. The
    reference's form keeps them in `color.secondaryKeyframes`: it opens and keeps such a
    project and exports it without the corrections. (Split or trimmed at its start there, a clip's
    correction keyframes stay where they were in it: the reference does not move what it does not
    know.)
  - A correction can also hide what it selects, by a blur or a mosaic ("Blur, sharpening, grain
    and what is hidden", below).
- **LUTs**: 3D (2–65 points) read trilinearly, 1D files through their full curve (up to 65,536
  entries), each with its `domainMin`/`domainMax` mapped onto the table and the intensity mixed
  after the lookup, so the dry part keeps what lies outside the domain (the reference's custom
  domain fix); trilinear, as the reference (no tetrahedral).
- **Grade keyframes** (`exposure`, `temperature`, `tint`, `brightness`, `contrast`,
  `saturation`): the grade at the keyframe before and after the frame, each at its key's
  values (other properties linear between their own keys), mixed by the segment's easing (the
  model's curve), as the reference mixes the two graded pictures.
- **Adjustment layers** (`adjustment` media, Premiere's adjustment generator): the composite
  below graded with the clip's colour and its media's input LUT, mixed in by its opacity (and
  opacity keyframes).
- **Blend modes** (`effects.blend`): normal, multiply, screen, overlay, add, darken, lighten,
  soft light, hard light, difference, with the reference's formulas, in the blend space (the
  signal by default), at the layer's alpha and opacity over a copy of what is below.
- **HDR sources on a Rec. 709 program**: linear light with 203 cd/m² at 1.0 (HLG through its
  OOTF as zimg applies it), BT.709 primaries, the static brightness, contrast and saturation on
  BT.1886-encoded light and exposure and white balance as linear gains, FFmpeg's Möbius tone map
  (0.78, peak 1000 cd/m²), BT.1886; then the rest of the grade (keyframed primaries, wheels,
  curves, LUTs) in the SDR working space.
- **HDR programs** (exports with `--color-space pq|hlg`, or `source` with one HDR source in a
  10-bit ProRes, DNxHR HQX/444 or HEVC): BT.2020, PQ or HLG; every layer brought in with 203
  cd/m² as reference white (SDR video as BT.1886 light, pictures as sRGB light; into HLG through BT.2100's inverse OOTF on
  luminance, as the reference converts graphics), blended on the PQ or HLG signal; HLG sources
  pass into HLG untouched. An HDR source keeps its static primaries (linear light) and its LUT
  with the headroom kept; exposure, white balance, wheels and their keyframes on an HDR or log
  source, and their tone and vibrance, work without a clip. Still refused, with the reason: curves, those over hue, brightness and saturation, and an
  input LUT on such a source, a grade of an SDR clip, adjustment clips ("Export this timeline as
  Rec. 709"). A log source rolls off to 1000 cd/m², also
  with its exposure turned up; the wheels, which come after, can pass it.
  The monitor stays Rec. 709.

### Effects (phase 3c)

Rules are the reference's (`effects_engine.py` `effects_for`, `picture_alpha`, `fit_effects`,
`adjustment_alpha`, `key_params`, `mask_coverage`; `effects.js` for the monitor); the differences
are in the architecture document ("Phase 3c effects divergences"). They run in each layer's own
draw on the GPU in f32 (`splice-render` `fx`), the same for the monitor and the export, inside
nested sequences and multicam angles too. This is what the reference has: crop, masks,
chroma key, blend modes, stabilisation and speed ramps (no blur, glow or other filters exist in
the reference or come from Premiere: `premiere_effects.py` maps only Lumetri, motion, opacity,
volume and text). Blur, sharpening, grain, glow and the like, which it has not, are the next sections.

- **What draws**: nothing of a clip whose effects are bypassed; a mask, the key or stabilisation
  only when switched on; stabilisation only with an analysis.
- **Masks** (rectangle, ellipse, polygon of 3–16 straight-edged corners; at most 8): a signed
  distance in units of the picture's height from the mask's outline (centre, size, rotation in
  the picture's own coordinates, so a mask moves with the clip's transform), widened by the
  expansion, softened over the feather (half inside, half outside the edge), inverted, scaled by
  its opacity; several masks add up as `1 − Π(1 − coverage)`; the result multiplies the alpha
  after the crop. `mask.N.x/y/width/height/rotation/feather/expansion/opacity` keyframes, N
  counting switched-off masks as the reference's `_maskIndex` does.
- **Chroma key** (colour, similarity, smoothness, spill suppression, choke, matte feather, invert):
  on the sampled Cb/Cr (8-bit video-range codes / 255), the key colour converted with the source's
  own matrix (an R'G'B' source: BT.601 unless its media says BT.709, as the reference converts
  pictures before keying it; a nested sequence: BT.709, its intermediate's); the despilled chroma
  replaces the source's before the grade, the matte multiplies the alpha. Not keyframable (nor in
  the reference).
- **Tracks** (`Mask.track`, on a clip's masks and on its corrections' windows; the reference has
  none and leaves the field alone). What a track is and how it is stored is
  `splice_model::track`'s; `track` finds the frames, follows them in a thread of its own and
  applies the result; `tracker` is the arithmetic, written here (Shi and Tomasi's corners, Lucas and
  Kanade's method on a pyramid there and back, each point held to the picture it had when it was
  chosen, one movement that most points agree on).
  - *Measured* on the original's own pictures, before input colour, grade, stabilisation and
    transform, never on a proxy's. They are made smaller so far that the thing is always worked on
    at about the same size, in HD as in UHD. A frame of interlaced material is read by its first
    field.
  - *Kept* at the source's times: splitting, trimming, reversing, retiming and pasting change
    nothing in it. It names the file it was measured in, and is not drawn on another (a notice says
    so; a relink to the same file keeps it).
  - *Drawn* on top of the mask's own values: it moves, scales and turns the mask those make, taken
    through the frame's stabilisation. Between two tracked parts the mask goes straight from one to
    the other; before the first and after the last it stands still.
  - *Tracked again* (`Track::joined`), only the frames measured are replaced. What is beyond the
    new end goes on from there; where the thing was lost it is taken away (up to the In or Out
    point, when tracking keeps between them; a part with a gap before it stays), and `Found::gone`
    says how much. A mask that was dragged at the first frame has put right what comes after it:
    the frames on its other side stay where they were. Where it was before the drag is kept in the
    track (`track::Moved`), so Undo, copying and saving take it along.
  - *Stops* rather than guesses: a wrong track that nobody notices is worse than one that ends. To
    go on, nearly half of what was to be seen of the thing at the start must still be seen, by
    points that keep to their own first pictures (one with less than a twentieth of its contrast left
    is not there: a fade to black). A new one counts after 0.8 s of going along with the others, and
    none is taken where something hides the thing. Frames in doubt count only when it is sure again
    after them; up to three frames of nothing (a flash, a post) are bridged. A
    pattern that repeats is measured at the start, and the thing never looked for as far off as
    the next repeat. Where the window holds two movements, the one that is not that of the
    surroundings, and nearer the middle, is the thing's.
  - *On real footage* (89 windows on 37 public sequences, 352 to 1920 wide): none was followed
    wrongly without a word; set a little differently, 3 of about 620 runs were. 39 of the 89 ended
    although the thing was still to be seen. A quiet talking head is followed from one start. In a
    conversation with turning heads expect to start again every 1.5 to 3 seconds, in lively shots
    every 0.5 to 1 second. The last 0.2 to 0.4 s before it stops are often off, by up to 40 % of the
    window. Players, runners, turning wheels and water are lost after a few frames. Where exactly it
    stops is chance: a window put a little differently may hold much longer.
  - *On drawn films* (`tests/tracking_films.rs`): 58 with known paths (covered slowly, fast, in
    steps, in part and wholly; railings, squares, windows; loose windows on busy ground; the dark, a
    fade to black; heads that turn; 960 to 3840 wide), each with how far off a frame of its track may
    be and where it may end. A few run with the other tests, all of them in release (in CI too); 430
    more, made by chance, were run once. Pixels of a picture 1280 wide: what covers the thing ends
    the track with 0.7 at most (1.5 in another set, drawn by someone else); a head that turns by 30°
    holds, one that turns by 50° may end early; one of the 430 was followed wrongly.
  - *Not noticed*: a pattern that jumps by nearly one repeat between two frames; a cut to a picture
    that looks alike in the same place; a look-alike elsewhere in the picture when the thing leaves;
    an exactly alike thing that slides over it; a dark thing on bright, busy ground in a window a
    little too large; what hides a thing that is half hidden already where tracking begins.
  - *Size*: one text a run, about 7 bytes a frame (10 minutes at 60 a second: 250 KB). At most
    648,000 samples and 1,000 runs, checked on opening.
- **Adjustment clips**: their crop and masks, in frame coordinates, are a window on the grade
  (mixed in by opacity × window), as the reference's masked adjustment clips are.
- **Stabilisation** (`stabilize.rs`): Splice's own motion analysis (libvidstab, the reference's,
  is GPL), kept on disk per analysis, and a per-frame transform each source frame is drawn
  through (smoothing, largest shift, zoom, automatic zoom 0/1/2, tripod); black outside the
  corrected frame. No intermediate file: every stabilised frame is the source frame the plain clip
  shows. The export refuses a missing analysis ("This clip's stabilization analysis is missing:
  analyze the clip again") and a clip trimmed past the analysed range (the reference's messages);
  the monitor draws such a clip as shot with a warning. A reference project's analysis (the
  reference's `analysis.json`) is analysed again natively from the range it names, the first time
  it is drawn (the export waits; the monitor starts it in the background).
- **Nest cache** and **HDR programme**: a layer's effects plan (every mask value at the frame, the
  key, the stabilisation's analysis and settings) is part of the frame plan the nest cache hashes,
  and whether each analysis was ready; the programme choice counts the sources a clip draws, which
  masks, keys and stabilisation do not change (a stabilised clip reads its own file).

### Noise reduction

The reference has none. A clip's `denoise` (`enabled`, `luma` and `color` in % of what was measured, `frames` before
and after: 0, 1 or 2, absent 1, and `noise`: what was measured) is planned and fed by `denoise` here and drawn by
`splice-render`'s `denoise`, whose head says how it works.

- **Order**: first of all, on the source's own code values: a frame goes in and the same frame with less noise comes
  out, in 16 bits, with the same size, chroma layout and colour tags. The key, the windows, the input colour, the grade, the
  sharpening and the grain work on the clean picture. There the noise is what the camera made: brightness
  and colour apart, much the same in a log, an HDR and an ordinary file. Stabilising and tracking measure the file.
- **Where**: clips, stills, camera RAW and compound clips (these three within the frame only). Not titles, and not
  adjustment clips: what is under one is scaled, graded and mixed, and no camera's noise any more. Paste the
  attributes on the clips instead. The multicam viewer, the bins and the source monitor show the footage as it is.
- **Over time** a frame's neighbours are the *file's*, whatever the clip's ends, speed or direction, so a paused
  frame, an export and a reversed clip get the same bits, whatever was shown before. They end at a cut in the
  file (the brightness of 16 by 9 patches) and where its colour tags change; one that cannot be decoded is left out. Older ones that are missing are decoded
  forwards first; going backwards, twelve at a time.
- **Playing**: within the frame only, up to 1920×1200 as decoded (so UHD on a monitor at half resolution too), and not at
  all on larger pictures or without a graphics card. The paused picture is the exported one.
- **Its shaders** (32 for a file with one frame on each side, 46 with two, of 23 different texts; all but five or so are the
  same for every file) are made ahead like all others, by a `Walk`: for each clip that has some, at each of the monitor's
  sizes, over time and within the frame, for the picture and for the view of what is taken out, so that neither playing
  nor stopping waits; and last of all, at rest, for the clip at the playhead in case it is switched on. A monitor's
  frame that lacks one is `EngineError::Preparing`, and nothing of it is kept. An export waits.
- **The measurement** (`denoise::measure`) looks at sixteen frames of the part of the file the clip shows:
  small windows that hold nothing but noise say how strong it is, how coarse, and how it goes with the
  brightness. Camera RAW and compound clips are not measured; a usual camera's noise is taken. A picture smaller than the
  measured one (a proxy, a reduced monitor) has less noise in its larger pixels, and less is taken out. Where few places
  hold nothing but noise it says so (`unsure`), and the panel with it: a crowd, foliage, a film that is clean already.
- **A clip that is on without a `noise` waits to be measured**: the app measures one after the other, each part of a
  file once for all the clips that show it (the pieces of a split, a paste on several), and until then the usual
  camera's noise is taken. The app's exports wait for the clips they draw (`denoise::unmeasured`); `splice export`
  measures nothing. What an export drew with a usual camera's noise it names in its notices, on one line. What is found is told to every state of the undo history
  (`Editor::clip_noise`), so it is no undo step of its own. Pasted attributes bring the noise only to clips of the
  same media; the others, a replaced clip and one relinked before it was measured are measured themselves. A clip
  measured before its file was relinked keeps its noise (most often the file has only moved): "Measure again".
- **Memory**: working textures of one size at a time (HD 80 MB within the frame, 164 and 224 MB with one and two frames
  on each side; UHD 319, 655 and 896), the last 4 finished frames; all but the shaders let go after two
  frames without it. A clip without noise reduction does not come near any of this.

What it is worth, measured on films whose clean picture is known, with a camera's noise added in linear light and coded by
H.264 as a camera does (`splice-render/tests/denoise_films.rs`; PSNR of the brightness / the colours in dB; the
other two are FFmpeg's, each at the best of many strengths *for that film*, ours at what it measured itself):

| Drawn film, middle noise | As it is | hqdn3d | nlmeans | Within the frame | ±1 frame | ±2 frames |
|---|---|---|---|---|---|---|
| Nothing moves | 34.5 / 38.2 | 39.2 / 46.5 | 38.6 / 46.3 | 38.1 / 46.4 | 40.1 / 47.9 | 40.6 / 48.0 |
| A pan | 34.2 / 39.0 | 35.6 / 43.2 | 37.8 / 46.5 | 37.4 / 46.5 | 38.7 / 48.1 | 39.3 / 48.6 |
| A ball crosses | 34.4 / 38.3 | 38.7 / 45.2 | 38.5 / 46.0 | 38.0 / 46.0 | 39.7 / 47.3 | 40.2 / 47.2 |
| All sways and flickers | 33.9 / 38.9 | 35.3 / 44.4 | 37.0 / 46.2 | 36.7 / 46.2 | 37.7 / 47.6 | 38.0 / 47.9 |
| The ball, in log | 37.5 / 40.6 | 41.0 / 47.3 | 40.7 / 49.1 | 40.8 / 48.5 | 42.3 / 49.8 | 42.7 / 49.8 |

At the edge of the moving ball the error with ±1 frame is not larger than within the frame at any of the three
strengths (±2: the same, or 0.1 dB at the strongest). From one frame to the next a still scene changes by 1.2 codes of 255 instead of 5.9. **Limits**: within the frame alone
`nlmeans` is up to 1 dB better in the brightness of a whole picture and 2 dB in a fine repeated pattern (cloth), and
keeps more of such texture; with frames over time both turn round. Where a codec has
already smeared a crowd's faint noise, nothing is won (−0.2 dB). A steady fine pattern as faint as the noise goes with it.

One frame on the software GPU of a busy 20-core machine (for comparing with each other only; no graphics card
was at hand): HD 190 ms within the frame, about 500 with frames before and after; UHD 550, 1640 and 1760.

### Blur, sharpening, grain and what is hidden

The reference has none of these. `finish` here plans them; `splice-render` `finish` draws them, for
the monitor at every size, nests, multicam, thumbnails of the program and the export alike.

- **Order**: the whole colour chain (input colour to look LUT) → sharpening → what the secondary
  corrections hide, from the top down, each a mosaic first and then a blur → the clip's blur →
  its crop, masks, transform and opacity → grain. Sharpening is before the blur because sharpening a
  blurred picture only brings its edges back. What is hidden is taken from the picture *before* the
  sharpening: sharpened writing survives a blur better. Grain is last, on the output's pixels, so that a scaled
  clip's grain is as fine as the others'.
- **Light**: blur and mosaic mix linear light, as a lens does; a lamp stays bright and two colours
  have no dark seam between them. Sharpening and grain work on the signal at 1/2.4, which is near to
  even steps for the eye: an edge gets as much on its light side as on its dark one, and grain is
  as visible in the shadows as in the middle. Sharpening changes brightness only (the same amount on red, green and
  blue), so an edge has no coloured rim. In an HDR program the same, with reference white at 1.
  Light over white stays, and in an SDR program so do colours outside the program's. A PQ or HLG signal
  has no code for light below zero (nor PQ for light over 10,000 cd/m²): there it is set to the limit,
  as everywhere else in an HDR program.
- **Sizes** are parts of the picture's height (`blur.amount` 1 is a standard deviation of 1 %), so HD, UHD
  and a quarter-size monitor show one picture. Of an ordinary clip it is the clip's own picture's height, before it is scaled; of
  a title and an adjustment clip the program's.
- **Hidden selections** (`secondaries[].correction.mosaic` and `.blur`, % of the height, keyframes
  `secondary.<id>.mosaic|blur`): the selection is read as the correction above left the picture.
  What is outside is the picture without it, to the bit; a soft edge shows part of what is under it (the
  panel says so). A layer that is drawn smaller than half its size is drawn from some of its pixels only, and
  fine writing then makes coarse patterns that a blur does not remove. So what is hidden is made there from
  a picture drawn finer and halved. *A bypassed grade goes on hiding*: the bypass is for judging a
  look, and a face is not hidden for its look. `effects.bypass` does not uncover either.
  *Where the window is made from the picture* (a magic mask, a depth) nothing of what is left out mixes into the
  blur. What is taken is hidden: near its edge the mean is wider, so that it is no easier to read than under the plain
  blur. Only what plainly is a background is blurred for its look, by the mean of its own pixels with the plain blur's
  weights, right up to the thing: all but a subject, a depth that goes on to the far end only, or all but one that goes on
  to the near end only; none with colours picked in it. The rule is `splice_render::maps::Taken::is_ground`, and
  `secondary::blurs_a_ground` asks it for a clip's correction, so that a panel can say so.
  In an HDR master a hidden part is drawn on every clip; hidden by an adjustment clip it is refused in words, not left out.
- **Grain** is a function of the output pixel's place, the stored seed, the clip's id and the frame counted from
  the clip's start (pcg3d on a lattice): the same on every machine and in every export, new on each frame, and
  a clip that is moved keeps its grain. Its spread is that of the setting at every size (100 % is a
  standard deviation of 12 % of the signal in the middle greys; film is at 10 to 30 %); black stays black. A copy of a clip has another id, so
  other grain.
- **Edges**: past the picture's edge the blur continues with the picture's last pixels; what is
  transparent weighs nothing, so no black comes in. A clip's blur ends at the clip's edge; a title's
  goes past its letters.
- **An amount of zero** adds no pass: the picture is the one without the effect, to the bit, and costs what it does.
- **How**: a separable Gaussian. A large one is made on a picture halved until 1.6 to 3.2 pixels
  are left of it, and drawn back with a cubic B-spline (within 0.4 codes of 255 of the exact one at
  every size tested).
- **Limits**: on an adjustment clip there is no finer picture to draw from: the composite below
  it is what it is, so at a strongly reduced monitor size very fine writing may leave a pattern
  where the full picture has none. The multicam viewer, the bins and the source monitor show the footage as it is.
  An older version of Splice and the reference application ignore the fields: *they show what is hidden*.
- **Textures** the passes have done with are kept for the next two frames and then let go: a layer that stands
  still makes none, one that changes size (which needs other sizes at every frame) holds three frames' worth.

One layer, ms a frame on the software GPU of a busy 20-core machine (the least of 8 frames of two runs;
for comparing with each other only; `tests/finish_bench.rs`):

| | 3840×2160 | 960×540 of the same source |
|---|---|---|
| Nothing, before and after this change | 42, 41 | 6, 5 |
| Amounts of zero | 43 | 5 |
| Blur of 0.1 % / 1 % / 25 % | 483 / 255 / 259 | 38 / 118 / 115 |
| Sharpening | 355 | 24 |
| Grain | 53 | 7 |
| All three | 554 | 85 |
| A window hidden by a mosaic / a blur | 186 / 246 | 67 / 131 |

### Flip, lens, luma key, glow, vignette and shadow

Also in `finish`, keyframes and all (`finish.<part>.<field>`); a new one is a part of that list, not of
`effects`, which the reference application checks field by field.

- **Order**: lens correction (where the picture is read) → stabiliser, masks and windows on the picture as it was
  taken → luma key and chroma key → colour → sharpening → hidden selections → the mosaic of the whole clip →
  blur → glow → crop, masks, flip, transform → vignette → grain. The drop shadow is drawn under all of it.
- **What is hidden stays hidden**: masks and windows turn over with a flip and bend with a lens correction, the glow
  is made from the picture that hides it, and the shadow has the shape of the finished picture. `tests/looks.rs`
  looks for writing under a window with each of them, at four sizes, in a nest and with the grade bypassed.
- **Flip** (`flip.horizontal`, `flip.vertical`) mirrors the clip about its own middle, to the pixel. It is
  where the clip is, as its position is: *Bypass effects* leaves it.
- **Lens correction** (`lens.amount`, -100 to 100): over 0 a point at the distance `r` from the middle (half a diagonal
  is 1) is read at `atan(r·t)/t`, under 0 at `tan(r·t)/tan(t)`. It never reads further out than `r`, so no edge
  comes into view.
- **Luma key** (`lumaKey.low`, `.high`, `.softness`, `.invert`): keeps the source's own signal between the two, before
  its grade. The softness is inside the range. 0 and 100 keep everything.
- **Glow** (`glow.amount`, `.size`, `.threshold`): linear light over the threshold (it comes in over a tenth of the
  signal), blurred by `size` % of the height and added. A large one is made on a smaller picture, as a blur is.
  What is transparent does not shine. It ends at the clip's own edge; a title's goes past its letters.
- **Vignette** (`vignette.amount`, `.size`, `.softness`, `.roundness`): on the signal at 1/2.4. The corners are at
  100 %, whatever the proportions. It is on the clip's whole picture, not on what a crop leaves.
- **Drop shadow** (`shadow.opacity`, `.distance`, `.angle`, `.blur`, `.color`): parts of the *program's* height, so
  it does not grow with the clip's scale. The angle is clockwise from up. Clip and shadow are one picture: at half
  opacity what is below shows through both, and the shadow does not show through the clip.
- **Adjustment clips** have the mosaic, the glow and the vignette. The others need a picture of the clip's own and
  do nothing there. Titles have the mosaic, the glow and the shadow.
- **Cost**, as in the table above but on a busier machine, UHD / 960×540, the least of 8 frames in ms: nothing 46 / 4, flip
  81 / 6, lens correction 61 / 4, luma key 51 / 5, vignette 61 / 38, mosaic 136 / 45, glow of 3 % 217 / 43 and of 25 %
  179 / 42, shadow 293 / 58.

### 3D camera, things in the scene, corner pin

**Camera** (`camera`, `camera_points`, `camera_solve` and its parts). Points all over the picture (up to a few hundred at
a time, new ones as they leave) are followed through the clip's frames at 960 wide. Two frames that lie far enough apart
begin (five points at a time with a guessed or given focal length, the pair that most agree on), the others are added
by the points they share, and everything is adjusted together: every frame, every point, the focal length (one, or one a
frame for a zoom) and one number for the lens' bend. What does not fit is left out and does not come back: people, cars.
A camera that only turns is found as such; where turning leaves more than a tenth unexplained, one that moves is tried too
(a slider with something near). One that moves and zooms at once is not taken where one that does not zoom fits more points. One
that stands still, a shot in which too little agrees, one that cannot be followed past a frame (fewer than a third of the points
go on: a cut, or a swing with blur) and one held together by fewer than eight fitting points are refused with the reason. Written from the published methods; no code of others was used.

Measured on 48 to 72 frames of rendered scenes with known cameras (a slide, a half orbit, by hand, with a person
walking through, a long lens, a zoom while moving, a bent lens, heavy grain): direction right to 0.02–0.12°, place to
0.1–1.4 % of the way it went, focal length to 0.03–2.4 %, points 0.11–0.35 pixels off at 960 wide. On a tripod that zooms
only the ratio of the focal lengths can be known. 3 to 10 seconds for such a shot on 20 shared cores. A take may have 3 600 frames
(1 to 3 minutes) where points stay in sight for two seconds, about 1 800 where they do for one; a longer one is refused as too long.

*What it cannot know.* Over flat ground or along a wall a shot does not show the lens: other focal lengths fit as well, with a
tilt of their own (up to 30° in tests). That is measured (`Solved::lens`) and said, and the file's focal length is taken where it has
one. Straight at a bare wall, going nearer is a zoom on a tripod. Something stiff that crosses
a panned tripod shot (15 % of the picture is enough) makes it a camera that moves, with floors that lean: `Solved::tripod` says where that may be
so, and it is asked: where one that only turns explains 40 % or more, or one that turns as the one found but stands in the middle of its way 25 %
(vans and trains 27 % and more, up to three quarters of the picture; of 78 cameras that do move, 13 are asked about as well). A slider before a far view looks the same and is asked about too. Something large that goes its own way
(a bus close by, a car that keeps ahead, a person close to the lens) may be taken for the scene: of 29 such cameras that were
3 % or more off, 11 fit 70 to 91 % and 9 less, and so do 26 and 9 of 126 right ones, so between 70 and 92 % it is said and no more.
Most of them zoom, which the shot did not: that is asked, and a focal length that is typed in sets some of them right. A dissolve
into another shot is not noticed.

**Things in the scene** (`scene`, `splice-render`'s `Through`). A layer is drawn on a sheet the size of the frame and that is
seen through one perspective map, with the footage's lens bend; what is behind the camera is cut off. Sampling and edges
are measured where the pixel lies, so near and far parts are equally sharp; titles are drawn as finely as their largest part is
seen. Where a thing goes comes from the project at the time asked for, never from the frame drawn last. Layers without it are drawn as before, to the
bit. A lens *correction* on the footage is taken as straight around the thing's anchor, so far from it a large thing is a
little off.
Every plan that is drawn goes through `Engine::go_along` first, a nested sequence's too, and `LayerPlan::goes_by` is the one list of the footage that says where a layer is: a nest's kept picture goes by it. What is adrift is a notice of its own kind (`NoticeKind::Adrift`).

**Corner pin** (`pin`, `camera_plane`). The same map from four corners. A surface is followed from frame to frame by the
points on it, and put right by small pictures of it from the first frame, so that nothing adds up. A frame counts only where enough of the surface is seen, about half of it, to say where all four corners are; up
to four frames before each gap are dropped, as something was already coming before it. On the rendered walls and floors 0.08–0.5
pixels off on average at 960 wide, 1.8 at worst (4 under heavy grain); 2 to 5 seconds for 72 frames. It goes with what is on the
surface: a page that scrolls on a screen takes the corners along, and so does whatever covers the surface in the frame it starts from.

## Not rendered yet

Passed through untouched in the project, drawn without, and reported as
`NoticeKind::NotRenderedYet` on every frame they affect (and logged once per clip and feature):

| Feature | Phase |
|---|---|
| Effects a newer build wrote (unknown `effects` fields), keyframes of unknown properties | – |
| Other Premiere generators (bars, mattes) | 3 |
| A subclip whose parent is a multicam clip (the editor never makes one) | 3 |
| Premiere time remapping | 3 |
| Transition kinds the model does not know | as a cut |

## Camera RAW

RAW media render like any other source, before the colour chain (`src/raw.rs`): CinemaDNG
sequences and single DNGs are read and unpacked on decode-ahead threads and developed on the
GPU with each clip's `rawSettings` (`splice-render`'s `Debayer`: Malvar-He-Cutler at full
resolution, superpixels at the preview debayer); Apple ProRes RAW goes through FFmpeg's
`prores_raw` decoder and the same GPU develop; Blackmagic RAW goes through `splice-braw` with the library the user
installed (`splice_raw::bridge`, frames asked ahead in the direction of play, scrub or step); RED,
ARRIRAW, Canon, Nikon, Sony and still RAW go through the vendor's program (`splice_raw::vendor`). The monitor develops
at the clip's debayer quality, the export at full resolution. A missing decoder refuses the
export with the reference's message (an attached proxy plays instead when the media item has
one) and slates the monitor with a warning. A changed setting, a repaired frame or a filled gap
changes the cache key, so nothing stale is shown.

**Proxies of RAW** (`raw_proxy`): `make` develops a clip at half or quarter size through the paths above and hands the pictures to
`splice_media::proxy::make_of` (ProRes 422 Proxy, 10 bits, video range, as ProRes has no codes below 4 and black would come back as 1 of 255; the numbers the decoder gave, not turned; the file's comment says
colour space, curve and look). `EngineOptions::raw_stand_ins` names the file a monitor may show for a clip's look, and says whether it is
the clip's own, an attached one or one in another look. A proxy goes through `reading` as the original does, once. `Reader` gives
the pictures of a clip one by one, for thumbnails too.

**How a developed picture is read** (`camera_raw::reading`, one rule for every path): `spliceTransform`
of the clip's `rawSettings`, else of its file's `rawDefaults`, says whether the picture is turned from the
colour space and curve it was developed into into the sequence's colours, as an input colour is. Where
neither says anything (the reference's projects, alpha.1's) only Blackmagic's library in Film Gen 5 and Wide
Gamut Gen 5 is. Never with an input LUT, which wants the log picture, nor for a pair the decoder refused.
In an HDR sequence linear light is the scene's (`CameraCurve::Scene`), as that of every log; in SDR it is the
display's, which is exact there.
`camera_raw::facts` says what reads a file and what that cannot do; `FrameReport::raw_refused` what
Blackmagic's library did not take for a picture; `camera_raw::neutral` gives the white balance that makes a
place of a CinemaDNG frame grey. When only the settings change on the same frame, that frame alone is made,
and `Engine::set_outdated` ends a maker's program whose settings nobody wants any more.

Not built in the export yet, and not per-clip notices: SDR program colour spaces (a single
BT.601, BT.2020 or P3 source exported in its own colour space: exported as Rec. 709), HDR10 static
metadata (mastering display, MaxCLL/MaxFALL), image sequences as sources. HDR output on the monitor is not
built (the monitor shows Rec. 709).

Sound is not mixed here: `splice-audio`'s `deliver::program` makes the mix as an
[`AudioSource`](../splice-media/src/encode.rs) for the application's export and for `splice export`.
An export asked for sound without one is refused (`ExportOptions::picture` is the picture alone).

## Plugging in the application and the audio engine

Notes for joining this crate with `splice-app` and `splice-audio`. `splice-app` follows them: `splice-app/src/engine.rs` (the program monitor) and `splice-app/src/export.rs` (the export dialog).

**`splice-app`'s `ProgramRenderer`** (`render(&mut self, ctx: &GpuContext, req: &RenderRequest, view: &mut MonitorView) -> Drawn`, plus `stop`, `counted`, `set_resolution`, `forget`). An adapter type holding an `Engine` and an `Option<PlaybackSession>`:

- **Device.** Build the engine once on the app's device: `Gpu::from_device(instance, adapter, device, queue)` from `ctx.gpu` (or pass `&ctx.gpu` directly: it is a `splice_render::Gpu`). Engine and app then share textures without copies.
- **Target.** `view.target` is the `Rgba16Float` linear-light composite the app presents; pass it as `Engine::render`'s (or `PlaybackSession::render`'s) target. The engine fits the sequence into it, so the view may be any size; working textures follow it (at most two sizes are kept).
- **Time and project.** `req.time` is the sequence time (the engine shows frame `floor(time × rate)`); `req.project` derefs to the `Project` the engine takes; `SequenceId::Main` for the open sequence.
- **Media paths.** `req.base` (relative media paths) is not known to the engine: give `EngineOptions::resolver` a closure over the app's `document::resolve_media(item, base)`. The default lookup never takes `src` for an item that names another `originalSrc`: it is a proxy.
- **Playing.** `req.playing = Some(rate)`: keep (or create) a `PlaybackSession` with `set_rate(rate)` and render through it; `None`: drop the session (that stops its decode-ahead workers) and call `Engine::render`. `stop()` drops the session.
- **`Drawn`.** `Ok(report)` with `report.layers > 0` is `Picture`; `layers == 0` is `Black` (a gap). `Err(EngineError::Media(..) | Unresolved(..))` is `Unavailable(message)`; on the monitor an offline file is not an error but a `NoticeKind::Warning` in `report.notices` with nothing drawn for that clip, so map "every layer offline" to `Unavailable` if the app wants that state. `Err(EngineError::Preparing)` (only after `Engine::set_waits(false)`) is `Waiting`: a pipeline is still being made, nothing was drawn that may be shown, and `Engine::can_go_on` says when to ask again. A frame is never late for its files: a frame that is not decoded ahead in time is decoded synchronously (bounded by one slot of waiting first). `PlaybackStats::missed` counts those source frames; it is not the app's displayed-frame drop count, which the app keeps from its own clock.
- **Notices.** `report.notices` (not rendered yet, warnings) are per frame; show them in the status line.
- **`forget(path)`.** The engine has no per-file release yet: call `Engine::release()` (closes every source and drops caches) on a relink.

**Sound.** `splice_audio::deliver::program(sequence, (first, stop), finishing, provider, ..)` gives the encoder's `AudioSource`: its sample 0 is the first exported frame, reads are export-relative and filled completely (silence past the end), channels are in FFmpeg's default order for 2 and 6, and a mixing error fails the export with the destination untouched. The encoder writes the source's rate as is (48 kHz).

## Performance

See `native/README.md`, "Render engine" (per-frame times at 1080p and UHD on the UHD 630 and
lavapipe, real-time playback).
