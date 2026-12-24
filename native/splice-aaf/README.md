# splice-aaf

AAF turnover to sound post (Pro Tools, Fairlight, Nuendo), part of phase 6 (interchange) of the
native rewrite (`docs/native/architecture.md`). A port of the reference's `interchange/aaf`,
plus reading AAF back into a `splice-model` project, which the reference cannot do.

```sh
cargo test -p splice-aaf
cargo build --release -p splice-aaf
splice-aaf export project.splice.json out.aaf --report report.json             # linked AAF
splice-aaf export project.splice.json pkg/out.aaf --consolidate pkg --media-folder "Audio Files" \
    --options '{"aaf": {"handleFrames": 50, "sampleRate": 48000, "fades": "transition"}}'
splice-aaf inspect out.aaf                                                    # the composition as JSON
splice-aaf import out.aaf project.native.json [--reference]                    # a Splice project
```

`export` takes the reference's project files and export options (`range`, `startTimecode`,
`dropFrame`, `pathMap`, `unknownTimecode`, `aaf: {sampleRate, handleFrames, fades}`). Media are
found by a media item's `sourcePath`/`path`, or `src` under `--media-root`. `--report` writes the
loss report (`general`, `byFormat.AAF`), the WAVs written and the turnover report text. Refusals
exit with status 2 and the reference's message. The command logic is `splice_aaf::cli::run`, so
the general `splice` command can take it over.

## What it writes

| Feature | Linked | Consolidated |
|---|---|---|
| Container | MS-CFB version 4 ("AAF 4K" signature), red-black directory trees in MS-CFB order, DIFAT past 109 FAT sectors | same |
| Object model | AAF stored format; MetaDictionary declaring every class, property and type used (AAF v1.1 baseline, generated from the reference's table) | same |
| Mobs | CompositionMob (TopLevel, Edit Protocol pattern), MasterMob per clip name and sound, file SourceMob per channel of each file, physical SourceMob per original with ImportDescriptor, locator and source timecode | MasterMob per region, one file SourceMob per mono BWF |
| Media | The original files (WAVEDescriptor with the file's own Summary for readable WAVs, SoundDescriptor otherwise) | One mono 24-bit BWF per channel per used region, at the session rate, relative URLs into the media folder |
| Handles | — | `handleFrames` (default 2 s, at most 60 s), cut at the source's ends; overlapping regions merged |
| Placement | Sample-exact: frame edge `f` is sample `floor(f·rate/fps + ½)`; sound keeps the exact In point | same, sample-exact source samples |
| Tracks | Mono tracks per source channel (`A1 L`, `A1 R`, 5.1 numbered 1-6 as SMPTE 320M B), sequence timecode track | same |
| Gain | Clip level × clip keyframes × track level × track automation, as Mono Audio Gain (constant or linear varying, within 0.02 dB) | same |
| Fades | Mono Audio Dissolve against Filler (as Media Composer and Premiere write them), or in the gain envelope (`fades: "gain"`), legacy SourceClip fade properties (`"clip"`) | same |
| Crossfades | Mono Audio Dissolve transitions between butted clips. A constant-power crossfade is carried as clip gain under the (linear, AS-01 12.19) dissolve, `sin(πx/2)/x` and `cos(πx/2)/(1−x)`, so the AAF plays at Splice's level (within 0.2 dB of `splice-audio`, `tests/safety.rs`); the report says so, and that a DAW rebuilding crossfades with its own curve plays it up to 3 dB lower at the middle. A linked sound comes in as the mix plays it (`splice_audio::follow`, nested sequences included): with its picture's transition or its override. A sound that dips out and in again is a cut, listed in the report (the reference writes its own dip as a crossfade); with no sound before it, a dip is a fade in. A camera sound that fades out under a next picture without sound is a cut, and a transition on a nested clip is not carried; both are listed. Two nested sequences in a row do not cross. `tests/layouts.rs` reads back every way two sounds can meet at a cut, also nested, and compares it with the mix or the report | same |
| Pan | Mono Audio Pan on the track when shared by its clips, else on each clip (mono sources) | same |
| Metadata | Master clip comments (original file, source timecode), source timecode on physical mobs, product identification | plus BWF `bext` (description, originator, TimeReference = original source time) |
| Picture guide | — | `--picture` adds a V1 track referencing a reference movie (CDCIDescriptor, External container) |
| Report | The reference's loss report, clip by clip, and its turnover report text (AAF section) | plus the consolidation line |

iXML: the reference writes none, and neither does this crate.

## Reading and import

`reader::Aaf::read` reads any AAF's objects through the file's own MetaDictionary (dynamic pids
of other writers included); `inspect::composition` reads the top-level composition the way the
reference's tests read it with pyaaf2: tracks, clips at their record positions, gain, pan, fades,
transitions, and each clip's mob chain (master, file and physical mobs, descriptors, locators,
source timecode). `import::project` turns that into a reference-shaped project, validated by
`splice_model::migrate::import_reference`: one audio clip per AAF clip, of the file its chain ends
in (the consolidated WAV, or the original of a linked AAF), with In point, clip gain (volume or
volume keyframes), fades, crossfades (dissolves at the AAF cut point), clip and track pan; mono
tracks that carry the channels of one clip side by side are joined back into one clip. Picture
tracks, effects other than gain and pan, and nested compositions are listed in
`compatibilityWarnings`. Tested on this crate's own files (`tests/roundtrip.rs`); no file from
another application was available here.

Untrusted input: the container reader bounds every chain by the file's sector count and refuses a
sector or directory entry visited twice (loops), refuses streams larger than the file, caps the
bytes it hands out at twice the file size, walks storages and objects with explicit stacks (no
recursion depth from the file) and caps objects and properties. `tests/untrusted.rs` reads
hundreds of bit-flipped, truncated and random files, a FAT loop, a directory cycle and a stream
claiming 1 TB: errors, no panics.

## Consolidation: staged, then published

A consolidated turnover is written into a staging folder inside the destination (same file
system), new files only, and published as one step: each WAV and then the AAF are moved into place;
an earlier turnover's file in the way is first moved aside, and if any move fails, everything
published so far is taken back out and every earlier file restored (`src/staging.rs`). A failure at
any point leaves the destination as it was (`tests/safety.rs` checks the hashes of an earlier
turnover after failures decoding, publishing a WAV, publishing the AAF, and an AAF path that is in
the way). A file replaced keeps its permissions (with `media`), and the staging folder is its owner's
alone. A region larger than a RIFF WAV can hold (4 GB: about 8.2 hours of mono 24-bit at
48 kHz) is refused before any file is written; RF64 is not written.

## Consolidation through splice-audio

Each region's channel is read with `splice_audio::source::MediaProvider` (the offline source
reader the mixer uses): `splice-media` decoding, exact at the source rate, `rubato`'s FFT resampler
at the exact rational ratio otherwise. 24-bit sources at the session rate come through bit-exact
(the tests check every sample's counter value). A failure part way removes every file of the run.

## Verified

- **Reference conformance.** The reference's AAF tests (`tests/test_aaf_export.py`,
  `tests/test_aaf_container.py`) run against the binary through a writer-under-test switch
  (`SPLICE_AAF_WRITER`, `tests/aaf_under_test.py`), with the same expectations, read back by the
  same independent tools. `tools/conformance.py` runs them one at a time and counts the binary's
  runs per test. It fails when pyaaf2 or olefile is missing, when the tests found are not exactly its
  list of 29, on any failure, on any skip but the opt-in 470 MB test, and on a pass that did not start
  the binary (`--self-test` checks those rules; CI runs it first). In CI (Linux job, "AAF conformance"):

  | Module | Tests | Native: pass, binary started (CI) | Native: opt-in, run once here | Reference: pass |
  |---|---:|---:|---:|---:|
  | `test_aaf_export` (all rates incl. 29.97 DF and 59.94 at 48/96 kHz, handles, BWF TimeReference, source timecode, linked chains, 220 clips, Unicode, overruns, overlaps, crossfades, nested and multicam, fades vs the mix, pan, cleanup, queue turnovers) | 22 | 22 | — | 22 |
  | `test_aaf_container` (CFB trees of every shape, broken chains, names, stored format, BWF layout, DIFAT) | 7 | 6 | 1 | 6 (+1 opt-in) |
  | **Total** | **29** | **28** | **1** | **28 (+1)** |

  No test is skipped under the switch and none was changed in what it expects; the only edits to
  the test files route their calls through `aaf_under_test`.

  The opt-in test (`SPLICE_SLOW_TESTS=1`, a 470 MB file past 109 FAT sectors) passed against the
  binary once on the development host (2.7 s, 2.4 GB peak in the test process); CI skips it, as
  it does for the reference. The fade test compares the AAF's levels with Splice's own mix; CI runs
  it with `SPLICE_AUDIO_RENDERER` set, so the mix is `splice-audio`'s (0.2 dB tolerance holds).
- **Independent readers.** pyaaf2 1.7.1 (the AAF object model and every mob chain) and olefile
  0.47 (the container: no parsing issue but the AAF signature CLSID) read every file the tests
  write; the tests' own strict MS-CFB reader checks every chain, sector use and tree; Python's
  `wave` module reads every BWF.
- **What stays reference code under the switch**: the render queue's job and zip packaging, the
  header of a queued turnover's report (the AAF lines are the binary's), and other timeline
  formats exported alongside an AAF. The test that patches the reference's decoder asks the binary
  to fail at the same file (`--fail-at`).

## Not done, not verified

- **Not opened in Pro Tools, Fairlight, Nuendo or Media Composer** (none available here).
- **Multi-stream sources**: consolidation reads the audio stream `splice-media` decodes (FFmpeg's
  best, normally the file's default, which need not be the first). A clip on any other stream is
  refused before any file is written (linked AAFs are fine); `tests/safety.rs` covers both
  directions with the default on the first and on the second stream.
- **Linked multichannel files**: each channel is its own file mob of the whole file, told apart by
  `PhysicalTrackNumber`, without AS-01 ChannelIDs. A DAW could pick the wrong channel; not checked in
  a DAW. Consolidated mono WAVs do not have this ambiguity.
- **Linked-in-place media** (`/media/linked/...` through the server's registry) are named by their
  `sourcePath`/`path`, not resolved through the registry.
- **Cut notes not ported**: camera RAW decode settings and named Splice effects (the reference's
  `effects_engine.describe`); eased keyframes inside a trimmed nested clip are windowed linearly.
- **Import** has been tested on this crate's files only.
