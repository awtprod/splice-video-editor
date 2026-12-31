# splice-model

Phase 1 of the native rewrite (`docs/native/architecture.md`): Splice's project model as a pure
Rust library. It reads and writes projects, keeps time exactly, validates as the reference
application does, and runs its edit operations with undo. No media I/O, no interface, no `unsafe`.

From `native/` (it is a member of the native workspace and needs neither FFmpeg nor a GPU):

```sh
cargo test -p splice-model                                       # unit, migration, conformance, property, boundary tests
cargo test -p splice-model --test conformance -- --nocapture    # with the per-operation and per-reason tables
cargo test -p splice-model --release --test perf -- --nocapture # edit timings at 1k, 10k and 20k clips, bulk edits at 10k
cargo run -p splice-model --bin splice-model -- validate project.splice.json
cargo run -p splice-model --bin splice-model -- migrate project.splice.json project.native.json
# `splice` (splice-cli) has the same validate and convert, plus render-frame and export
```

CI: the `model` job of `.github/workflows/native.yml` (Linux and Windows, no FFmpeg installed)
runs format, Clippy, every test and the release timing test; the workspace jobs test it too. The
property test runs a fixed seed and case count on every platform; `SPLICE_PROPTEST_SEED` and
`SPLICE_PROPTEST_CASES` make other runs.

## Modules

| Module | What it holds |
|---|---|
| `time` | `Time`: exact ticks of 1/282,240,000 s, checked arithmetic; `FrameRate`: a rational |
| `timecode` | SMPTE DF/NDF labels, typed entry, sequence start, 24-hour wrap |
| `ids` | `ClipId`, `MediaId`, `LinkGroupId`, `MarkerId` |
| `schema` | The typed project, every field documented, unknown fields kept; `TrackRef` |
| `clips` | `Clips`: the timeline as a persistent chunked vector with an id index |
| `valid` | `ValidProject`: the only project the edits take and give |
| `migrate` | Reference `.splice.json` in (with a report), native format in and out (versioned), reference shape out |
| `validate` | `validateProject` and the feature validators, rule for rule, with distinct codes |
| `edit` | The edit gate (`commit`), the operations (`ops`), curves and ramps, the undo session |
| `error` | `ModelError`: a stable `Code`, the reference's message, and where (clip, media, field path) |
| `js` | JavaScript value rules the checks need (`toFixed`, truthiness, `Number.isFinite`) |

## Exact time

Every time is an integer count of ticks, 1/282,240,000 s. 282,240,000 = 2¹⁰·3²·5⁴·7², the least
common multiple of every grid Splice meets:

| Grid | Ticks per unit |
|---|---:|
| 23.976 / 24 / 25 / 29.97 / 30 fps | 11,771,760 / 11,760,000 / 11,289,600 / 9,417,408 / 9,408,000 |
| 47.952 / 48 / 50 / 59.94 / 60 / 100 / 120 fps | 5,885,880 / 5,880,000 / 5,644,800 / 4,708,704 / 4,704,000 / 2,822,400 / 2,352,000 |
| 44.1 / 48 / 88.2 / 96 / 176.4 / 192 kHz samples | 6,400 / 5,880 / 3,200 / 2,940 / 1,600 / 1,470 |
| Stream time bases 1/90,000, 1/15,360, 1/12,800, 1/1,000, 1/600 | 3,136 / 18,375 / 22,050 / 282,240 / 470,400 |

One integer gives exact sums and comparisons, a total order and a fixed size, and cannot grow the
way reduced rationals do when edits combine denominators. `Time` is bounded to ±`i64::MAX / 4`
ticks (about 259 years): `+` and `-` saturate there, `checked_add`/`checked_sub` and
`from_secs_f64` return `None` and `mul_f64`/`div_f64` a `TimeError` instead of wrapping or going
non-finite. Values that are inexact by nature (a source position under a 37 % speed, a ramp
integral) round to the nearest tick (3.5 ns) in those one or two places. The native format writes
times as exact rational seconds (`"1001/24000"`), independent of the tick size.

A project has one rate, `Project.frame_rate` (a rational); there is no float copy of it.

## Migration

The reference stores float seconds and a float `fps`. Reading one (`import_reference`):

- The rate: a standard rate (within 0.1 %) becomes its exact rational, so `23.976`, `23.976023…`
  and `24000/1001` are all 24000/1001. A project that stores the literal float `23.976`, `29.97`
  or `59.94` (1 ppm slower than the rate it means, which the reference then uses as is) is read
  at the standard rate by one uniform rescale of its timeline: every timeline coordinate (clip
  starts and lengths, sequence markers, marks, captions, transitions, fades, keyframe and
  automation times) keeps its position in frames, so a linked pair's offset is kept to within a
  tick even at 20 hours. Source coordinates (In points, media and source lengths, clip markers)
  are the files' real seconds and are not rescaled. The report gives the scale (0.999999) and the
  largest shift (`MigrationReport::rescale`).
- Picture and title positions (start, length) are frames: a value within 10⁻⁶ frame of the
  reference's own frame `k` (`k / fps` with its float rate) is frame `k` exactly. The tolerance is
  absolute, so a 20-hour timeline snaps no more than a 1-minute one. A value further off the grid is
  snapped to the nearest frame and reported (`MigrationReport::off_grid`, with the field path);
  nothing is snapped silently.
- Sound clips keep exact sub-frame starts and ends (`duration = end − start`), as do source
  times, markers, marks and caption cues: a frame position if within the tolerance, else the
  nearest tick.
- A picture the reference places within 24 hours (on its unsnapped floats) stays within them: when
  rounding would carry it past the limit it is snapped down instead, and the report says so.
- Refused, with a message naming what and where: a rate above 1,000 fps, a frame side above
  100,000 pixels, a clip track that is not a whole number or beyond ±1,000
  (`MAX_TRACKS_PER_KIND`; the reference opens any finite track, and its own moves can make track
  65), and, on opening for editing (`ValidProject::check`, `open_native`), clips that overlap on a
  track (the message names both and the track). Splice does not repair such files; repairing them
  on import is future work.

The native format carries `schemaVersion` (now 2). `open_native` refuses a missing, zero, negative,
fractional or newer version with a clear message, upgrades older ones step by step
(`upgrade_step`: 1→2 dropped the float `fps`), and then validates the project in full; it never
trusts a file. Nested sequences carry their own version and are checked and upgraded the same way.
`splice-model migrate` (and `splice convert`) writes only a project that opens again (it exits 1 and writes nothing otherwise). Unknown fields at every level survive both formats.

## Types

- `ClipId`, `MediaId`, `LinkGroupId`, `MarkerId`: distinct `Arc<str>` newtypes. They read as
  `&str` and serialize as plain strings; cloning a clip shares its id text.
- `TrackRef { kind, index }`: `TrackKind::Video` or `Audio` and a number 1 to
  `MAX_TRACKS_PER_KIND` (1,000). Files keep the reference's signed number.
- `Clips`: the clips in chunks of 64 behind `Arc`s, each chunk with a compact summary (id and group
  hashes, lane, start, end) that scans read instead of the clips. A new state shares every chunk it
  did not change. Lookups by id or link group go through a hash index, built once and shared by the
  states derived from it while clips keep their positions, ids and groups.
- `ValidProject`: reads as a `Project` but cannot be changed in place; only
  `ValidProject::check` (the full validation) and `edit::commit` make one. Every operation and the
  `Editor` take and give it, so the edit checks, which validate only what an edit changed
  (`validateProject`'s rules and the native ones: tracks that exist, pictures on the frame grid, no
  overlaps), always start from a valid state. Edits that change only marks or track states run the
  header's validation. Debug builds also run the full validation after every edit and require the
  same answer; no check rests on a debug assertion. A clip list's summaries and id index are
  computed inside `Clips` only.
- `ModelError { code, message, context }`: `Code` is `#[non_exhaustive]`, one code per cause
  (`clip.id`, `clip.duplicate-id`, `clip.start`, `clip.track`, `clip.track-range`, ...), and the
  context names the clip, the media item and the field path.
- Keyframes and grade curves are ordered maps: a clip's keyframed properties keep the file's
  order.

## Speed

Edits check only what they changed (the clips in chunks the new state does not share, the header
if it changed, everything if the media pool changed) instead of validating the whole project.
Median of 21 runs, release build, 64 tracks of linked picture and sound (`tests/perf.rs`; "move"
is `move_clips` on a linked picture and its sound):

| Clips | move | trim | split | slip | roll | add marker |
|---:|---:|---:|---:|---:|---:|---:|
| 1,000 | 0.09 ms | 0.09 ms | 0.12 ms | 0.10 ms | 0.10 ms | 0.01 ms |
| 10,000 | 0.27 ms | 0.26 ms | 0.50 ms | 0.32 ms | 0.28 ms | 0.06 ms |
| 20,000 | 0.47 ms | 0.49 ms | 0.96 ms | 0.61 ms | 0.54 ms | 0.12 ms |

The CI test fails when a median exceeds 2 ms at 1,000 or 10,000 clips or 4 ms at 20,000.

## Operations

Ported and traced against the reference (see `native/conformance`): split, add edit on all tracks,
delete (lift) and ripple delete, lift and extract of the In/Out range, insert, overwrite and append
with three- and four-point rules (timeline In/Out, back-timing from either Out, fit to fill and its
speed limit), add to timeline, move and move with track change, move several, nudge, trim in and
out, ripple trim, J/L trims with linking off, roll, slip, slide, enable/disable, link, unlink and
separating a camera clip's sound, track lock, sync lock and hide, timeline marks, mark clip,
sequence and clip markers with colour, note and duration (add, update, remove), adding, resizing
and aligning a transition, the default transition (Ctrl+D) with its fallbacks, trim mode's roll,
ripple and trim by ±1 and ±10 frames, constant speed and reverse with their refusals, undo/redo,
and the refusal of every edit while the engine is stopped. Match frame is read-only
(`ops::source_at` gives a clip's source time).

Every edit keeps one source rule: no clip it touches, linked partners included, reads past its
source if it was inside it, or further past than before if it already read past (the reference
allows 10 ms, and checks a speed change's own clip only). Trims never move an edge against the
drag: where the one-frame minimum would, the trim is refused (`edit.minimum-length`).

Not ported (the project model reads, validates and writes everything these produce):

- Media: `addMedia`, `addTitle`, `replaceMedia`, `relinkMedia`, `relinkMediaItem`, `relinkFolder`,
  `refreshMedia`, `setSourceSettings`, source-monitor bin assignment.
- Project and sequence: `newProject`, `renameProject`, `setTimecodeSettings`, `swapSequence`'s
  nested write-back, `goToDepth`'s write-back, nest and unnest.
- Clips: `deleteSelected`, `detachAudio` as its own operation (only reached here through
  unlink), `setClipColorLabel`, `toggleSubclipLimits`, subclip creation, reset clip, sync sound,
  bring into sync.
- Multicam: `createMulticam`, `computeAngles` (angle switching is `edit::multicam::switch_angle`; the
  expansion of multicam clips into the clips they play is `editorial`).
- Captions: add, import, edit and remove.
- Inspector edits: effects, grade, keyframes, transform and RAW settings (the 8 inspector
  `editProject` paths); speed-ramp editing (ramps are validated, normalized and honoured by every
  operation above).
- The audio mixer and master effects operations; bins; gestures (several edits as one undo step).
- Read helpers: `audioGains`, `editPoints`, `syncOffset`, `rulerTicks`.

## Listed divergences

Where splice-model decides differently from the reference on purpose.

### In editing (the replay's rules)

Each row is one rule of the conformance replay (`REASONS` in `tests/conformance.rs`), in the same
order. A rule PREDICTS splice-model's outcome from the reference's record and the cause, and the
outcome must equal the prediction to one tick. Most predictions run the reference's own logic on a
before-state that removes the cause.

| Rule | Reference | splice-model | Prediction |
|---|---|---|---|
| nullClip | crashes on `edit-checks`' null clip | refuses: invalid clip (`clip.id`) | that refusal |
| float noise | rewrites a time it did not change by float noise (at an exact rate) | no change | no change |
| rounding past the source | a trim the source stops between frames rounds to the nearest frame, reading up to half a frame past the source, partners up to 10 ms past theirs (then may collide, or meet the stopped engine) | stops at the last whole frame inside; refuses a partner that would read past | the reference's logic with the trimmed clip's source ending at that last whole frame, each partner's 10 ms sooner (start edge: the In at a whole frame, given back) |
| minimum length | lengthens a clip shorter than a frame dragged inward, or calls a partner left under a frame "beyond its source" | refuses: `edit.minimum-length`, naming the clip | that refusal |
| already past its source | clamps an end trim of a clip already past its source to the source, moving the edge by less than a frame its snapped length follows | moves no edge it cannot | the reference's logic with that clip's source ending where it reads now |
| source allowance | lets an edit leave a clip up to 10 ms past its source; refuses edits to a clip already past it | lets no clip read past its source, or further past than before | the reference's logic with those sources 10 ms shorter, or long enough |
| half-frame speed tie | a speed whose exact length is a whole number and a half of frames: float noise picks a frame | rounds the half up | the reference's state, the clip (and partners) a frame longer |
| literal rate | a project storing a literal 23.976 / 29.97 / 59.94 measures with its float frame, 1 ppm off | reads the rational rate, the timeline rescaled (frames kept) | the recorded JavaScript edit on the migrated rational-rate project |
| fade at a cut | a cut exactly at a fade's end bakes the fade into volume keys (its offset a hair short) | keeps the fade | the reference's state with the fade kept |
| separated sound | a picture's own sound separated from it (Ctrl/Cmd+L) is switched on though the clip is disabled, and loses the crossfade or dip it came in with | the sound stays off, and comes in as it did | the reference's state with the picture's switch and transition on the sound |
| clip marker at a clip's edge | a playhead exactly on a clip's edge: its float decides which clip is under it | picks by the exact time | the reference's marker on the clip splice-model picks, at that clip's source time |
| ripple of an unmoved edge | a ripple trim that moves no edge still ripples by the clamped sliver, snapping synced sound onto the frame grid | no change | no change |
| sub-tick keyframe time | interpolates with a key time that is not a whole tick (9/26 s) | keeps the key at its nearest tick | the same interpolation with the key at that tick |
| extract without sync lock | an extract cuts and closes up every unlocked track, also one whose sync lock is off | leaves that track as it is, as every other ripple does | the reference's logic without the clips of those tracks, which are then put back as they were |
| extract past a linked clip | an extract that cuts or moves a clip and leaves its linked partner (locked, or without sync lock) pulls the two apart, and mostly ends their link | refuses: `edit.link-aligned`, naming the track and what to do | that refusal |
| a title's start | a title begins no earlier (played backwards: ends no later) than what it was cut from, though it has no footage | it begins where it is dragged to | the reference's logic with an hour before each such title, given back |

### In importing, opening and validating

| Case | Reference | splice-model |
|---|---|---|
| A literal 23.976 / 29.97 / 59.94 float rate | uses the float | the standard rational, the timeline rescaled uniformly (frames kept), source coordinates in file seconds; reported |
| A rate above 1,000 fps, a frame side above 100,000 px, a fractional track or one beyond ±1,000 | opens it | refuses, naming what and where |
| Clips overlapping on a track by more than 1 ms (the reference's own edit tolerance) | opens the file | refuses to open it, naming both clips and the track |
| A non-number `volume` (`{}`, NaN, `"3"`, `true`) | accepts it, then fails in Web Audio | refuses: invalid clip volume |
| A picture within 24 hours whose snapped start would end past them | keeps floats | snaps it down and reports it |
| Drop-frame start timecodes near the 24-hour wrap | wraps at `24·3600·ceil(fps)` frames | wraps at the exact drop-frame day |

## Unifying with `splice-media`'s time

`splice-media` (the decoder) has its own `Timestamp { pts, time_base: Rational }` and `Rational`.
They stay separate for now; the plan for joining them:

- `Timestamp` stays as it is: a stream's presentation time, exact in the stream's own time base.
  It is the decoder's truth and not a timeline time.
- `splice-media`'s `Rational` frame rates become `splice_model::FrameRate`; its other uses (time
  bases) stay `Rational`.
- The conversion between them is one explicit function per direction: `Timestamp` to `Time` is
  exact for every time base the tick divides (all of the above) and otherwise rounds to the
  nearest tick, said in its name and documented; `Time` to a stream `pts` rounds to the nearest
  `pts` with the rounding named at the call (seek: floor; display: nearest).
- `Rational::reduce`'s halving of numerator and denominator on overflow (an approximation that
  can drift silently) is replaced by a checked result, as `Time`'s arithmetic is.
