# splice-model

Phase 1 of the native rewrite (`docs/native/architecture.md`): Splice's project model as a pure
Rust library. It reads and writes projects, keeps time exactly, validates as the reference
application does, and runs its edit operations with undo. No media I/O, no interface, no `unsafe`.

From `native/` (it is a member of the native workspace and needs neither FFmpeg nor a GPU):

```sh
cargo test -p splice-model                                     # unit, migration, conformance, property tests
cargo test -p splice-model --test conformance -- --nocapture  # with the per-operation coverage table
cargo run -p splice-model --bin splice -- validate project.splice.json
cargo run -p splice-model --bin splice -- migrate project.splice.json project.native.json
```

CI: the `model` job of `.github/workflows/native.yml` (Linux and Windows, no FFmpeg installed);
the workspace jobs test it too. The property test runs a fixed seed and case count on every
platform; `SPLICE_PROPTEST_SEED` and `SPLICE_PROPTEST_CASES` make other runs.

## Modules

| Module | What it holds |
|---|---|
| `time` | `Time`: exact ticks of 1/70,560,000 s; `FrameRate`: a rational |
| `timecode` | SMPTE DF/NDF labels, typed entry, sequence start, 24-hour wrap |
| `schema` | The typed project, every field documented, unknown fields kept |
| `migrate` | Reference `.splice.json` in (float seconds, snapped with a report), native format in and out, reference shape out |
| `validate` | `validateProject` and the feature validators, rule for rule, with stable codes |
| `edit` | The edit gate (`commit`), the operations (`ops`), curves and ramps, the undo session |
| `error` | `ModelError`: a stable `Code` and the reference's message |

## Exact time

Every time is an integer count of ticks, 1/70,560,000 s. 70,560,000 = 2⁸·3²·5⁴·7² is the least
common multiple of every grid Splice uses, so frames at 23.976, 24, 25, 29.97, 30, 47.952, 48, 50,
59.94, 60, 100 and 120 fps and samples at 44.1, 48 and 96 kHz are all whole numbers of ticks. One
integer gives exact sums and comparisons, a total order and a fixed size, and cannot grow the way
reduced rationals do when edits combine denominators. `i64` ticks reach about 4,100 years. Values
that are inexact by nature (a source position under a 37 % speed, a ramp integral) round to the
nearest tick (14 ns) in one place, `Time::mul_f64`. In the native format times are written as
exact rational seconds (`"1001/24000"`), independent of the tick size.

Migration takes the reference's own frame numbers: frame `k` of a project stored at `fps: 23.976`
is `k / 23.976` there and exactly `k × 1001/24000` s here, so nothing drifts over a 24-hour
timeline (the float rate drifts two frames by then).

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
and the refusal of every edit while the engine is stopped.

Not yet ported: multicam angle switching, nest/unnest, subclip creation, bins, speed-ramp
editing (ramps are validated, normalized and honoured by every operation above), reset clip, sync
sound, bring into sync, the audio mixer and master effects operations, and gestures (several edits
as one undo step). Match frame is read-only (`ops::source_at` gives a clip's source time).
