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
  enable, markers and nudge.
- `fuzz-<rate>.jsonl.gz`: 40 seeded projects per rate, 60 random operations each (valid and
  invalid arguments, linked selection on and off, locks, undo and redo).

Rates: 25, 23.976 (24000/1001) and 29.97 drop-frame (30000/1001, start 01:00:00;00).

Each file is gzipped JSON lines. A sequence starts with `{"seq", "project"}`; each operation is
`{"seq", "step", "op", "args", "state": {"time", "selected", "linked"}, "outcome"}` with outcome
`{"accepted": <project after>}`, `{"refused": <message>}` or `{"unchanged": true}`, applied to the
header's project or the last accepted one. `edit` operations carry the edited project as
`args.candidate`; JavaScript's NaN and Infinity, which JSON cannot hold, are written as
`{"$nonFinite": "NaN"}`.

## Regenerating

From the repository root, with Chromium or Chrome and Python 3 installed (as for the browser tests):

```sh
node native/conformance/tools/record.cjs        # writes native/conformance/traces/*.jsonl.gz
```

Runs are deterministic: `crypto.randomUUID` is a counter in the recorder's page and nested-preview
renders (server work that arrives later, not an edit) are switched off there, so the same seeds
give byte-identical files. `SPLICE_TRACE_SEEDS` and `SPLICE_TRACE_OPS` change the fuzz size. If
Chrome refuses to start with "Socket path too long", set `SPLICE_TEST_SCRATCH` and `TMPDIR` to a
short directory such as one from `mktemp -d /tmp/s.XXXX`.

## Replaying

```sh
cd native/splice-model && cargo test --test conformance -- --nocapture
```

prints a table of traces, outcomes and passes per operation. Equality is defined in the test's
header comment; places where the reference is wrong and splice-model differs on purpose are listed
in its `KNOWN_DIVERGENCES`.
