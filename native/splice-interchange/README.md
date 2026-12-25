# splice-interchange

Phase 6 of the native rewrite (`docs/native/architecture.md`), part 1: timeline exchange. FCPXML,
Final Cut Pro 7 XML (xmeml), CMX 3600 EDL and OpenTimelineIO, export and import, with markers. A
port of the reference application's `interchange/` package (Python): the same input gives the
same files, the same project and the same loss report. Everything a format cannot carry is a line
in the report (export) or a compatibility warning (import); nothing is dropped silently. A face or a number plate that Splice
hides and the other program will show is a warning above everything else in the report.

From `native/` (no FFmpeg, no GPU; `ffprobe` on `PATH` is used only to read metadata a media item
lacks, as the reference does):

```sh
cargo test -p splice-interchange                         # unit, model, round-trip and fuzz tests
cargo run -p splice-interchange -- export project.splice.json --out-dir out --formats fcpxml,edl,otio,xmeml
cargo run -p splice-interchange -- import cut.fcpxml --out project.json          # reference shape
cargo run -p splice-interchange -- import cut.fcpxml --native --out project.native.json
cargo run -p splice-interchange -- convert cut.xml cut.otio
```

`export` reads a reference `.splice.json` or a native project (`schemaVersion`). `import` and
`convert` read a timeline file and print its warnings. `call` reads one JSON request on stdin and
answers on stdout: the surface the reference tests run against (see Conformance).

## Formats

| Format | Export | Import | Carried | Reported as lost |
|---|---|---|---|---|
| FCPXML 1.10 (reads 1.9-1.11) | yes | yes | exact rational times on the sequence and source grids; V1 as the primary storyline with gaps, other tracks anchored by lane, secondary storylines for tracks with transitions; linked picture and sound as one A/V clip with `audioStart`/`audioDuration` (J/L cuts); speed and reverse (`timeMap`); dissolves; titles (Basic Title: text, typeface with weight and italic, size, colour, alignment, and the place, scale and rotation of an unanimated one; a place outside the frame comes back as the clip's position); opacity, position, scale, rotation and their keyframes; volume, fades and volume keyframes (dB); sequence and clip markers (name, note, duration); start timecode, drop frame, asset start timecode, reel; compound clips (`ref-clip`, `clip`, `sync-clip`) flattened on import within an 8-level, 250,000-visit budget | marker colours, wipes and dips (written as dissolves), title outline, shadow, box, letter and line spacing and animated movement, grades and LUTs, pan, track mixer, effects; on import: a title's scale beyond 10 to 400 % or not the same both ways (limited, with a warning), multicam, captions, drawings, crops, stabilization, variable speed ramps (their average) |
| Final Cut Pro 7 XML (xmeml 5) | yes | yes | record and source frames in the sequence timebase with exact `pproTicks`; transitions with alignment and cut point; files defined once with rate, timecode, reel and media characteristics; stereo as two mono tracks; picture/sound links; Time Remap speed and reverse; Audio Levels (gain, fades, keyframes); Basic Motion; Opacity; Text generators for titles (typeface, bold and italic, and a moved title's Basic Motion and opacity, read back too); sequence markers and clip markers; start timecode | marker colours, a title's anchor (the report says its position may differ), weights other than bold, letter and line spacing, outline, shadow and box, grades, effects, pan, track mixer; on import: unsupported filters and generators (warned per clip) |
| CMX 3600 EDL | yes, one list per picture track, optional sound lists | yes (frame rate given by the user) | reels (8 characters, `* REEL` mapping comments), `* FROM CLIP NAME` and `* SOURCE FILE` comments, drop and non-drop record and source timecode with `FCM` switching, dissolves (the CMX pair), speed and reverse (`M2`), sequence and clip markers as `* LOC:` locators with colour | everything beyond one track per list: titles, transforms, opacity, volume, fades, keyframes, links |
| OpenTimelineIO (`.otio`, 0.17/0.18 JSON) | yes | yes | `Timeline`/`Stack`/`Track` with clips, gaps and transitions; exact NTSC rates; `ExternalReference` with available range from the source timecode; `LinearTimeWarp` speed and reverse; markers with colour, note and duration; sound played from a picture clip written again on an Audio track; everything else Splice knows under `metadata.splice` (a credit roll whole, its text and movement, and a title's line sizes, weights and field names; the other formats have the text standing still and all lines alike, and name both). No format has the look of the captions: every report says so where a project has one | what other applications ignore in `metadata.splice` (listed per clip) |
| Markers | through each format above | through each format above | see each row: name and position everywhere, a clip's on the frame the editor lists it at; note and duration in FCPXML, xmeml and OTIO; colour in OTIO and EDL locators | colour in FCPXML and xmeml |
| AAF | refused here | | | `splice-aaf` |

An FCP 7 XML file of Splice's that another program saved again without its comment (`<!-- Splice: clip
markers count … -->`) and otherwise as it was is taken for an older one: its clip markers can come out a
frame or two off, and those on reversed clips off the clip, which the import's warnings then name.

A sound that follows its linked picture's transition is written with that crossfade as its own, in
every format and the sound EDL (`splice_audio::follow`, the mix's rule). A sound that dips out and in
again, by its own transition, its picture's or its override, has no equivalent: it is written as a cut
and listed in the report (the reference writes its own dip as a crossfade and does not say so; the
difference is meant). A dip with no sound before it only fades in, and is written as the crossfade from
nothing it sounds like. A sound that cuts under its picture's transition stays a cut: FCPXML writes such
a pair as two clips, since a transition on an A/V clip is the sound's too, and every import marks such a
sound "Cut" so that it does not follow its picture again. A camera clip's sound is written with its
picture: one that dips with it is a crossfade in the file, and one that fades out under a next picture
without sound is a cut; the report names both. `tests/layouts.rs` exports every way two sounds can meet
at a cut (`splice-audio/tests/layouts`), imports each format and compares it with the mix: the same, or
named in the report.

Untrusted input: the XML parser (`quick-xml`) never reads a DTD and expands only the five
predefined entities and character references; a document with a DTD subset, an external
identifier or an entity declaration is refused, as are documents over 20 MB, 200,000 elements or
64 levels. Imports are bounded at 30 MB, 20,000 clips, 64 tracks per kind, 20 seconds and 250,000
visited items (cancellable by job id). Times are exact rationals (`num-rational`), as the
reference's `Fraction`s; frame counts beyond ±2^62 saturate.

## Projects

`api` works on the reference project shape (JSON, float seconds), which is what the conformance
tests exercise. `model` wraps it for `splice-model`: `export_project` exports a native project
through `splice_model::migrate::export_reference` (so a native project and the reference project
it came from export the same files, tested), and `import_project` builds the reference-shaped
project and opens it with `import_reference`, adding what the migration snapped to the warnings.

Media metadata comes from the item (`rate`, `timecode`, `audioStreamDetails`, ...) or, when it is
missing and the file is on this machine, from a `Prober` (`Ffprobe`, or `NoProbe`), within a
shared budget of 500 files and 60 seconds. `MediaRoots` names Splice's managed media folder and
application folder so `/media/...`, `/assets/...` and `/media/linked/<id>/<name>` URLs resolve to
the files they name.

## Conformance

The reference's interchange suites run against this crate through a switch, as `splice-audio`'s
sound tests do:

```sh
SPLICE_INTERCHANGE_RENDERER=native/target/release/splice-interchange python3 -m unittest tests.test_interchange
python3 tests/interchange_conformance.py native/target/release/splice-interchange   # all seven suites, counted
python3 tests/interchange_native_diff.py native/target/release/splice-interchange 300 1   # differential fuzz
```

`tests/interchange_renderer.py` sends each call to `splice-interchange call` when the switch is
set; `tests/interchange_conformance.py` records every call that reaches the binary and counts the
tests that ran Rust, passed, failed, were skipped as reference internals or touched only the
reference. `tests/interchange_native_diff.py` runs exports (writer text and loss reports, per
format) and imports (each format's exported file and its fuzz mutants) through both
implementations and lists every difference; exports that differ only by clip markers where the two
may disagree, a recorded divergence, are counted apart. CI runs all three on Linux and Windows.

Status (2026-12-06, Linux): of the 152 tests in the seven suites, 121 call the binary and pass,
13 touch only the reference (the HTTP server routes, the desktop package, and the linked-media
tests driven through the server; `tests/media.rs` covers the native resolver instead), and 18
are skipped (15 that patch the reference's internals or its link registry, 1 that writes AAF, and 2
that need the `opentimelineio` package); none fail. The differential check finds no difference in 1,336
comparisons each for seeds 1-3 (300 mutants per format) and in 4,136 for seed 4 (1,000).

On Windows (CI), where the reference's interchange suites had never run, four tests fail on the
reference itself (POSIX path assumptions in the tests); the runner's `--baseline` mode fails only
for tests the reference passes and the port does not.

Intended differences from the reference are listed in `docs/native/architecture.md` (Interchange).

## Tests

- `tests/fuzz.rs`: the reference's mutation fuzzer as a proptest (fixed seed; `SPLICE_FUZZ_CASES`,
  `SPLICE_FUZZ_SEED`): every damaged file imports or is refused, with no panic, no non-finite
  number and within 10 s; a hostile-XML test (entity expansion, external DTD, parameter entities,
  100,000 levels).
- `tests/roundtrip.rs`: random projects exported and imported back compare equal as cut lists,
  up to the fields each format states it does not carry (the table in the file;
  `SPLICE_ROUNDTRIP_CASES`, `SPLICE_ROUNDTRIP_FORMATS`).
- `tests/clip_markers.rs`: clip markers in every format's file, read back and compared with the frames
  the editor lists them at: five sequence rates by five source rates, twelve kinds of clip (speeds,
  reversed, ramps, holds), five In points; between frames, on subclips, sound and in a range. FCP 7 XML files of the reference and of an
  earlier version (`tests/older_xmeml`) are read back against the frames those listed.
- `tests/model.rs`: the `splice-model` adapters.
- `tests/media.rs`: `MediaRoots` (linked originals through the registry, managed and bundled
  media, proxies never turned over, escapes refused) and path mapping.
