# Differential conformance: splice-model against the reference editor

The reference application (`engine.js`, `nested.js`, `multicam.js`, the validators) is frozen; the
native `splice-model` must make the same decisions. These traces record what the reference does,
and `native/splice-model/tests/conformance.rs` replays them.

## What is recorded

`tools/record.cjs` (test-only; not part of the app, and it changes no app file) starts Splice the
way the browser tests do (`tests/browser-harness.cjs`: a private `server.py` and headless
Chromium), then drives the real `Editor` object:

- `edit-checks.jsonl.gz`: the timeline and all 57 malformed and valid edits of
  `tests/edit-checks.cjs`, with the recorder asserting the reference still gives that file's
  expected outcome for each.
- `scripted-<rate>.jsonl.gz`: three- and four-point edits (timeline In, back-timing, fit to fill
  and its refusal), insert with sync locks, lift and extract with undo and redo, ripple delete
  across linked sound, J/L trims, roll, slip, slide, link/unlink/separate, speed and reverse,
  enable, rich sequence and clip markers, default transitions and their timing, trim mode by ±1
  and ±10 frames, a trim clamped to the end of the source, edits while the engine is stopped,
  and nudge.
- `fuzz-<rate>.jsonl.gz`: 40 seeded projects per rate, 60 random operations each (valid and
  invalid arguments, linked selection on and off, locks, undo and redo).

Two profiles:

- **base**: 25, 23.976 (24000/1001) and 29.97 drop-frame (30000/1001, start 01:00:00;00), the
  rates as the editor stores them.
- **edge** (files prefixed `edge-`): 59.94 (drop-frame start), the literal floats `23.976` and
  `29.97` (`23.976lit`, `29.97lit`: projects that store the float, not the rational), 24, 29.97
  drop-frame and 50, with a generator weighted towards the edges: shots ending at the last whole
  frame of their source or starting at 0, media lengths off the frame grid, sound offset from its
  picture by whole frames and sub-frame synced sound on A3, more J/L cuts, locks, markers and
  transitions, and an operation mix weighted towards trims to the source end, splits at a clip's
  end and trim mode.

The recorder's corpus is 19 files, 22,311 records, about 1.9 MB.

`independent-*.jsonl.gz` (12 files, 6,924 records, 0.6 MB) is a corpus an independent reviewer
recorded from the same reference with their own edge-weighted generator (not in this repository),
committed whole and unchanged except for the file-name prefix: 59.94 DF, literal 23.976 and 29.97,
24, 29.97 DF and 50, scripted and fuzzed. It exercises cases the recorder's seeds do not (a ripple
trim that moves no edge, a linked pair with a reversed picture). The replay reads both: 31 files,
29,235 records.

Each file is gzipped JSON lines. A sequence starts with `{"seq", "project"}`; each operation is
`{"seq", "step", "op", "args", "state": {"time", "selected", "linked", "block"}, "outcome"}` with
outcome `{"accepted": <project after>}`, `{"refused": <message>}` or `{"unchanged": true}`,
applied to the header's project or the last accepted one. `edit` operations carry the edited
project as `args.candidate`; JavaScript's NaN and Infinity, which JSON cannot hold, are written as
`{"$nonFinite": "NaN"}`.

## Regenerating

From the repository root, with Chromium or Chrome and Python 3 installed (as for the browser tests):

```sh
node native/conformance/tools/record.cjs        # writes native/conformance/traces/*.jsonl.gz
```

It takes about ten minutes. Runs are deterministic: the page's UUIDs (which other parts of the
page also draw, on timers) are renamed in order of first appearance in each sequence, and
nested-preview renders (server work that arrives later, not an edit) are switched off in the
recorder's page, so the same seeds give byte-identical files. Environment variables:

| Variable | Effect |
|---|---|
| `SPLICE_TRACE_PROFILES=base,edge` | which profiles to record (default both) |
| `SPLICE_TRACE_ONLY=edit-checks,scripted,fuzz` | which scenarios to record |
| `SPLICE_TRACE_RATES=25,23.976,29.97df,59.94,23.976lit,29.97lit,24,50` | which rates to record |
| `SPLICE_TRACE_SEEDS`, `SPLICE_TRACE_OPS` | fuzz projects per rate (40) and operations per project (60) |

Each file is written whole. If Chrome refuses to start with "Socket path too long", set
`SPLICE_TEST_SCRATCH` and `TMPDIR` to a short directory such as one from `mktemp -d /tmp/s.XXXX`.

## Replaying

```sh
cd native && cargo test -p splice-model --test conformance -- --nocapture
```

Each record starts from the reference's own before-state, migrated and validated in full. Then:

- **Refusals** must have the same message, and splice-model's `Code` must be the one listed for
  that message (`EXPECTED_CODES`).
- **Accepted edits** must give the reference's after-state, compared field by field in the
  reference shape (top-level `duration` included). Every number must agree within one tick,
  absolutely, with no allowance for keyframe values or markers. The only normalisation is
  renaming the ids the operation created and the link group names.
- **Migration** of the reference's after-state must report no snap, except the listed
  `edit-checks` fixtures, which are named by clip, field and displacement.
- **Frame positions** splice-model writes must be bit-for-bit the floats the reference's `snap`
  writes.

A record that differs passes only for a listed divergence (`splice-model/README.md`). Each is a
predicate that names:

- the operation;
- the fields that may differ, and by how much;
- where the reference's outcome comes from its own rounding, that re-running the operation with
  that rounding (`ops::with_reference_rounding`) reproduces the reference's whole outcome.

Everything outside those fields must still match exactly.

**The gate's self-test.** It runs in the same test, in CI. Each passing record is corrupted and
judged again, and every corruption must fail:

- every accepted state is renamed (on every Add Marker, and on everything else);
- every refusal gets a wrong code;
- a picture is moved off the frame grid in the reference's state, on every excused record and
  every 25th other;
- each excused record gets a corruption next to its reason. For example, a frame added beside a
  rounded edge, a timeline coordinate moved at a literal rate, or a fade's length changed by a
  microsecond on float noise.

The test prints three tables:

- traces and outcomes per operation;
- the records each reason excused, by operation;
- the injected corruptions, caught and tried.

| Reason | Records |
|---|---:|
| literal rate (source coordinates 1 ppm apart, timeline exact) | 1,319 |
| rounding past the source (trims the source limit stopped) | 103 |
| source allowance (the reference's 10 ms past the source) | 44 |
| float noise | 19 |
| minimum length | 4 |
| reversed partner | 4 |
| float tie at an exact boundary | 3 |
| half-frame speed tie | 3 |
| ripple of an unmoved edge | 2 |
| sub-tick keyframe time | 1 |
| nullClip | 1 |

Every other record (27,732 of 29,235) matches exactly. There are no individually listed records:
every excused record meets a named rule whose reason is written beside it in
`tests/conformance.rs` and in `splice-model/README.md`.

Environment variables:

| Variable | Effect |
|---|---|
| `SPLICE_TRACES_DIR=<dir>` | replay another corpus recorded with the same tool |
| `SPLICE_CONFORMANCE_OUT=<file>` | write every failure and every escaped corruption to a file |
| `SPLICE_DEBUG_FAIL=1` | print the clips a failing record touched: before, splice-model, the reference, the re-run |
