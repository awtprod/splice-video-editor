# splice-engine

Phase 2 of the native rewrite ("Picture", `docs/native/architecture.md`): one render graph for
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
| `PlaybackSession` | Per-source `ReadAhead` workers started at the frame each clip needs, in the play direction, at the step its speed and the play rate need; clips about to start (`lookahead`, 1 s) are prepared early; workers stop 2 s after their source leaves the playhead. `stats()`: frames ready in time and missed. |
| `export(engine, gpu, project, path, options)` | Frames `[first, stop)` (whole timeline by default), start timecode = sequence start + `first`, sound from `options.audio` (silence until the audio slice supplies it). |
| `plan::plan_frame(sequence_project, frame, strictness)` | The pure evaluation (no GPU, no decoding): a `FramePlan` of layers and dissolves. `Strictness::Export` adds the reference export's refusals (offline media, missing handles). |
| `SequenceId` | `Main`, or `Nested(media_id)`: the nested sequence a media item holds, rendered on its own. |
| `EngineOptions` | `media_root` (the reference's `/media/...` URLs), `resolver` (any media → file mapping), `blend` (`Signal`, default, or `Linear`), decoder pool, RAM cache and GPU frame cache sizes. |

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
  `transitionClock` retimes dissolves and wipes. Premiere transitions the editor cannot
  reproduce (`native`) play as dissolves, with a notice.
- **Titles**: DM Sans or IBM Plex Mono (bundled), size in percent of the frame height, colour,
  anchor and alignment, 1.2 line pitch, stroke, the reference's 3-pixel black shadow,
  keyframable opacity.
- **Generators**: Premiere's black video.
- **Blending**: on the gamma-encoded signal by default (`BlendSpace::Signal`, as the reference
  and most editors' Rec.709 timelines do), or in linear light (`BlendSpace::Linear`).

## Not rendered yet

Passed through untouched in the project, drawn without, and reported as
`NoticeKind::NotRenderedYet` on every frame they affect (and logged once per clip and feature):

| Feature | Phase |
|---|---|
| Colour controls, primary grade, LUTs (`color`), input LUTs, grade keyframes | 3 |
| Masks, chroma key, blend modes, stabilization, other effects, mask keyframes | 3 |
| Adjustment layers, other Premiere generators (bars, mattes) | 3 |
| Nested sequences used as clips, multicam clips | 3 (a nested sequence renders on its own through `SequenceId::Nested`) |
| Camera RAW decoding and settings, Premiere time remapping | 3 |
| Transition kinds the model does not know | as a cut |

Sound is not mixed here (the `splice-audio` slice): exports carry silence from an
[`AudioSource`](../splice-media/src/encode.rs) until the mix is plugged in.

## Performance

See `native/README.md`, "Render engine" (per-frame times at 1080p and UHD on the UHD 630 and
lavapipe, real-time playback).
