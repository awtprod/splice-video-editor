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

The corpus is 19 files, 22,311 records, about 1.9 MB.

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

Each record starts from the reference's own before-state, migrated and validated in full. A
refusal must have the same message (and each message one `Code` across the corpus); an accepted
edit must give the reference's after-state, compared field by field in the reference shape
(top-level `duration` included) within one tick, absolutely, after renaming only the ids the
operation created and the link group names. Migrating the reference's after-state must report no
snap, and every frame position splice-model writes must be bit-for-bit the float the reference's
`snap` writes.

A record that differs passes only for a listed divergence (`splice-model/README.md`), reproduced
narrowly: re-running the operation with the reference's rounding, or at the literal float rate,
must give exactly the reference's outcome. The test prints the table of traces and outcomes per
operation and the number of records each reason excused:

| Reason | Records |
|---|---:|
| rounding past the source (trims and speed changes stopped by the source) | 83 |
| literal rate (`23.976lit`, `29.97lit`) | 199 |
| float noise | 14 |
| off-grid test data (`edit-checks`' own off-grid clips) | 8 |
| float tie at an exact boundary | 2 |
| half-frame speed tie | 2 |
| nullClip (`edit-checks`' null clip crashes the reference) | 1 |

Everything else (22,002 records) matches exactly.
