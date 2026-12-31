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

A focused literal-59.94 sequence records a one-frame slip and trim. The recorder’s corpus contains 20 files and 22,313 records.

`independent-*.jsonl.gz` (12 files, 6,924 records, 0.6 MB) is a corpus an independent reviewer
recorded from the same reference with their own edge-weighted generator (not in this repository),
committed whole and unchanged except for the file-name prefix: 59.94 DF, literal 23.976 and 29.97,
24, 29.97 DF and 50, scripted and fuzzed. It exercises cases the recorder's seeds do not (a ripple
trim that moves no edge, a linked pair with a reversed picture). The replay reads both corpora, totalling 32 files and 29,237 records.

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
cd native && cargo test -p splice-model --test conformance -- --nocapture           # replay
cd native && cargo test --release -p splice-model --test conformance -- --nocapture # with the self-test (CI)
```

Each record, undo and redo included, starts from the reference's own before-state, migrated and
validated in full. Then:

- **Refusals** must have the same message, the one `Code` listed for it (`EXPECTED_CODES`; the
  generic invalid-clip message has a cause per record), and a context naming a clip the
  operation touched (or the clip that cause names).
- **Accepted edits** must give the reference's after-state in the reference shape. Every number
  agrees to one tick, exactly, times and values alike. The only normalisation is renaming the ids
  the operation created and the link group names.
- **Accepted undo and redo** must restore the entire migrated project exactly. The playhead stays
  at its recorded pre-edit position, clamped to the restored timeline.
- **Strict checks** no rule can excuse:
  - migrating the reference's state reports no snap, except the listed `edit-checks` fixtures
    (named by clip, field and displacement);
  - frame positions are bit-for-bit `k / fps`;
  - the project's duration is its clips' end;
  - the result saves and reopens as the same project.

A record that differs passes only when a listed cause (`splice-model/README.md`, "In editing")
**predicts** splice-model's outcome and the outcome equals the prediction to one tick. Each rule's
eligibility comes from the reference's record and the before-state only, never from the outcome
under test. Wherever the reference changed nothing, splice-model must change nothing, except
where the rule's cause itself does. Most predictions run the reference's own logic on a
before-state that removes the cause (a source ending at its last whole frame, 10 ms shorter, or
where a clip reads now).

For literal-rate divergences, the expected outcome comes from a second run of the JavaScript
editor. It receives the migrated project at its rational frame rate and the corresponding edit
arguments and playhead. The Rust replay reads those recorded outcomes from
`rational-oracle-output.jsonl.gz`. To regenerate from the repository root:

```sh
(
  cd native
  SPLICE_LITERAL_EXPORT="$PWD/target/rational-input.jsonl" \
    cargo test --release -p splice-model --test conformance generate_rational_oracle_input -- --ignored
)
node native/conformance/tools/rational-oracle.cjs native/target/rational-input.jsonl native/conformance/rational-oracle-output.jsonl.gz
```

**The gate's self-test** runs in release builds, as CI does. Every passing record, history
included, receives every corruption that applies to it, and every one must fail the record. The
classes:

- an unrelated clip's source In moved by 2 ticks, by 2 ppm and by a frame;
- that clip's start, length, track, label, opacity, pan, volume and transition length;
- a marker's time, note, colour and length;
- the project's name, and its length by 12 hours;
- no change instead, or a change instead;
- a wrong refusal code, or a wrong refusal clip;
- an unlisted migration snap.

The test counts tries and catches per class and per rule, and fails if any is zero, if any
corruption passes, or if any passing record received none.

| Rule | Records |
|---|---:|
| literal rate | 1,295 |
| rounding past the source | 142 |
| a title's start | 49 |
| extract past a linked clip | 30 |
| extract without sync lock | 18 |
| float noise | 13 |
| source allowance | 8 |
| separated sound | 5 |
| minimum length | 4 |
| half-frame speed tie | 3 |
| already past its source | 2 |
| ripple of an unmoved edge | 2 |
| fade at a cut | 1 |
| clip marker at a clip's edge | 1 |
| nullClip | 1 |
| sub-tick keyframe time | 1 |

Every other record (27,662 of 29,237) matches exactly.

Environment variables:

| Variable | Effect |
|---|---|
| `SPLICE_TRACES_DIR=<dir>` | replay another corpus recorded with the same tool |
| `SPLICE_CONFORMANCE_OUT=<file>` | write every failure and every escaped corruption to a file |
| `SPLICE_DEBUG_FAIL=1` | print the clips a failing record touched, before and in the reference's state, and the trim counterfactual |
| `SPLICE_DEBUG_LITERAL=1` | print why a literal-rate record's re-run at the float rate does not reproduce the reference |
| `SPLICE_INJECT=0` / `1` | turn the self-test off or on (default: on in release builds) |
| `SPLICE_DIFFS=<n>` | how many differences a failure lists |
