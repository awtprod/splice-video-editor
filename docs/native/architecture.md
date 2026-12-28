# Splice native: architecture plan

Status: **proposed** (2026-11-29). Decisions marked *open* are the owner's.

Splice today is a Chromium window (the interface), a local Python server (project logic) and FFmpeg run as a separate program (decode, render, export). This plan replaces all three with one native application written in Rust, for **Windows and Linux**. macOS is paused; nothing here rules it out later.

## Why

The current design cannot fix these, because they come from running the interface in a browser:

| Limit today | Cause | Native answer |
|---|---|---|
| ProRes, HEVC, DNxHR, MXF and 10-bit H.264 need proxies to play | Chromium cannot decode them | Decode every format in-process and play the original |
| Monitor is 8-bit; HDR is shown tone-mapped; scopes read the preview | WebGL canvas | 16-bit float compositor; HDR output where the system supports it; scopes read the real signal |
| Stereo monitoring only; no audio device choice | Web Audio | Native audio engine with multichannel output |
| Monitor and export are two implementations that agree "to rounding" | JS preview vs FFmpeg filter graphs | One renderer draws both |
| A local web server that needed a security model | Interface talks to the engine over `127.0.0.1` | No server; one process |
| Timeline cost grows with page elements | DOM | GPU-drawn timeline |

Export quality is not a reason: FFmpeg already renders the masters at full quality.

## What carries over

The Electron app stays as the **reference implementation**. After the two pull requests in review merge (AAF export, editing ergonomics) it is tagged and gets bug fixes only.

Its value to the rewrite is the test corpus, which says what correct output is:

- 51 Python test modules, 992 tests. About 399 test pure logic on data (interchange, Premiere and Resolve projects, timecode), 372 render media and check pixels, samples or timecodes, and 221 test server and process plumbing that a native app does not have.
- 22 Adobe-authored Premiere projects, Resolve project fixtures, and generators for every kind of synthetic test media.
- Frame-exact render checks, monitor-versus-export parity checks, interchange round trips, and the AAF sample-exact checks.

None of the application code carries over as code: 34,000 lines of Python and 18,000 of JavaScript are rewritten. Several pieces exist twice today (colour maths, effects, bezier and speed-ramp solvers, audio dynamics, validation, timecode); each becomes one Rust implementation.

## Shape

A cargo workspace in this repository, under `native/`:

| Crate | Does | Replaces |
|---|---|---|
| `splice-model` | Typed, versioned project format; rational time; validation; every edit operation; undo | `engine.js`, `nested.js`, `multicam.js`, `bins.js`, the validators in `render_movie.py` |
| `splice-media` | Open, probe, seek and decode any source through FFmpeg's libraries, with hardware decode; frame cache; encode | `media_proxy.py`, `proxy_*`, `raw_decode.py`, the FFmpeg subprocess calls |
| `splice-render` | GPU compositor in 16-bit float: transforms, transitions, titles, colour grade, LUTs, tone mapping, effects, scopes | `gl-preview.js`, `color-grade.*`, `effects.*`, the filter-graph builders in `render_movie.py` |
| `splice-audio` | Mix graph, dynamics, EQ, loudness, time-stretch, resampling, device output | `audio-dsp.*`, `audio_loudness.py`, the audio half of `render_movie.py` |
| `splice-interchange` | FCPXML, FCP 7 XML, EDL, OTIO, AAF, Premiere projects, Resolve projects | `interchange/`, `resolve/`, `premiere.py`, vendored py-premiere |
| `splice-nleprojects` | Premiere and Resolve projects (`.prproj`, `.drp`, Resolve libraries), split out of `splice-interchange` | `resolve/`, `premiere.py`, `premiere_effects.py`, vendored py-premiere |
| `splice-cli` | Headless: validate, render, probe, convert. Used by tests and CI | `server.py` as a test surface |
| `splice-app` | The application: timeline, monitors, inspector, bins, panels | `workspace.js` and every other UI file |

Key design choices:

- **One renderer.** The monitor and the export call the same `splice-render` graph. Export is the monitor's frames at full resolution, sent to an encoder. Preview-versus-export parity stops being something to test for.
- **Rational time.** The project stores time as exact fractions, not floating-point seconds. Projects from the Electron app are converted on open, and the format gets a version number (it has none today).
- **GPU through `wgpu`** (currently 30.x): Direct3D 12 on Windows, Vulkan on Linux. Version 30 added HDR surface colour spaces and importing decoded frames from Direct3D and DMA-BUF without a copy.
- **Decode through FFmpeg's libraries, linked in-process.** Hardware decode by D3D11VA/D3D12VA on Windows and VAAPI, Vulkan Video or NVDEC on Linux. ProRes and DNxHR have no hardware decoders on these systems; they are decoded on the CPU, across threads, and uploaded.
- **Audio through `cpal`** (WASAPI and ASIO on Windows; ALSA, PipeWire and JACK on Linux), `rubato` for resampling, `ebur128` for loudness. The time-stretch and dynamics are ports of the algorithms the reference app already verified.
- **Vendor RAW** (Blackmagic, RED, ARRI) links the vendors' SDKs directly where their licences allow, replacing the command-line tools. Until then (Phase 3d, 2026-12-06) the engine does what the reference does: it runs the vendor's own program in a separate process. For Blackmagic RAW it now starts Splice's own helper, which loads the library the user installed (2026-12-26). What linking each SDK would take is under "Vendor SDKs" in the Phase 3d section.

## Interface toolkit (*open*, decided by a spike)

No Rust toolkit is as mature as the web for a dense professional interface. The candidates, as of this date:

| Toolkit | For | Against |
|---|---|---|
| **egui** 0.37 | On `wgpu` 30 now; custom GPU views are routine; docking crates exist; two Rust editors use it | Immediate mode: text editing, input methods and accessibility are weaker; polish takes work |
| **GPUI** (Zed's) | Fast, retained, proven in a large shipping app; renders through `wgpu` on Linux (its own Direct3D 11 renderer on Windows) | No stable API or release cadence outside Zed; thin documentation; cannot show an external GPU texture on Windows or Linux |
| Qt through `cxx-qt` | The most complete desktop toolkit: docking, text, accessibility | C++ build chain; LGPL obligations; the interface is not really Rust |
| Slint | Designed for desktop; imports `wgpu` textures; AccessKit | Own markup language; no docking widget. Licence: GPL, royalty-free with attribution, or commercial |
| iced | Clean architecture | Last release (0.14, December 2025) is on `wgpu` 27; main is on `wgpu` 30 but unreleased |

The spike builds the same thing in **egui and GPUI**: a timeline of 10,000 clips with scroll, zoom, drag and selection, a video viewer showing a decoded frame without a CPU copy, a text field, and docked panels, on Windows, X11 and Wayland. Measured frame time, input latency and the amount of code decide it.

Result (2026-11-29): [ui-toolkit-spike.md](ui-toolkit-spike.md) recommends **egui**. GPUI forces a CPU copy of every viewer frame, which more than halved the viewer's frame rate on an integrated GPU; on everything else egui measured equal or better.

## FFmpeg and licensing

The native player dynamically links Splice’s LGPL-2.1-or-later FFmpeg build. CI packages the replaceable shared libraries with their sources, recipe and notices. The GPL command with x264 and x265 only generates test fixtures. The project licence remains the owner's decision. Codec patent licensing is separate, including for H.264, HEVC, AAC, AC-3 and FFmpeg's ProRes decoder.

## Decisions and deliberate divergences from the reference

Recorded so that a test that differs from the reference app is read as intended, not as a bug.

### Untagged colour: industry convention, not the reference's BT.601 (decided 2026-11-29)

- **Native engine:** a source without a matrix tag is BT.709 from 720 lines up and BT.601 below (mpv, Resolve, most players and NLEs), limited range for Y'CbCr, the BT.709 curve. Every guessed value is marked as a guess on the frame (`ColorInfo::guessed`).
- **Reference app:** every untagged source is BT.601 unless `media.colorMatrix` overrides it (`color_grade.py:316` `source_matrix`, `color-grade.js:322`), whatever its size. It also maps sources tagged SMPTE 240M or FCC to BT.601; the native engine uses those matrices' own H.273 coefficients (240M: Kr 0.212, Kb 0.087; FCC: Kr 0.30, Kb 0.11).
- **Size of the difference:** up to 232 10-bit codes on saturated patches of untagged HD material (validation of PR #32).
- **Mechanism:** `VideoOptions::color` (`ColorOverride`) overrides matrix, range, primaries and transfer per source, replacing tag and guess alike (`ColorInfo::overridden` records it).
- **Importing a reference-app project must keep its look:** R'G'B' movies whose stream tags no transfer get `colorTransfer: "bt709"` (phase 3a); for every source with no matrix tag and no `media.colorMatrix`, set the override to `Matrix::Bt601`; for every source with a `media.colorMatrix`, set that matrix; for sources tagged 240M or FCC, set `Matrix::Bt601`. New projects use the engine's defaults. Done (2026-12-06) in `splice_engine::reference::apply_reference_colour_rule`, which `splice convert` and every `splice` command opening a reference project run: an untagged Y'CbCr source without `colorMatrix` gets `colorMatrix: "bt601"`, a 240M- or FCC-tagged one gets `colorMatrixOverride: "bt601"` (which replaces the tag); explicit settings and other tags are kept. On untagged 720p (Y'CbCr 110/90/180) the reference exports 192/81/31 opaque and 94/39/16 at half opacity, and so does the engine now (it gave 201/88/27 and 100/44/12 before).
- **Tests:** `splice-media` `color::tests` (the height rule at 576/719/720/1080 lines, tags beat guesses, the override, 240M/FCC coefficients), `tests/robustness.rs` `untagged_colour_follows_the_height_rule_and_the_override` (decoded FFV1 at 720×576, 1280×536, 1280×720), `splice-render/tests/siting_and_limits.rs` (240M and FCC converted on the GPU with their coefficients).

### FFmpeg for releases: Splice's own minimal LGPL v2.1 build (decided 2026-11-29)

The Windows and Linux builds use a checksum-pinned, signed release with autodetection disabled and file-only I/O. See the [build recipe and component policy](../../native/ffmpeg/README.md).

### Timelines blend on the signal by default (*open*, Phase 2, 2026-12-06)

- **Native engine:** `splice-engine` composites with `BlendSpace::Signal`: each layer is decoded, scaled and linearised as before, then re-encoded with the curve it was linearised with (BT.709 OETF) before opacity, "over" and dissolves are applied, so a 50 % dissolve of black and white is code 50 %, not 50 % light. `BlendSpace::Linear` (the compositor's own default, used by the player) blends light; a sequence-level choice is a later decision. The monitor's texture is converted to linear light for presentation either way.
- **Reference app:** blends gamma-encoded Y'CbCr in the export (`render_movie.py`, `blend`, `overlay`) and gamma-encoded R'G'B' in the monitor (`gl-preview.js`).
- **Why:** colour within 2 codes of the reference export, and it is what Premiere and Resolve do on a Rec.709 timeline by default. Linear-light mixing differs by up to ~45 8-bit codes at mid-dissolve.

### Primaries a stream does not tag are not converted (Phase 2, 2026-12-06)

- **Native engine:** a layer whose primaries were guessed (`ColorInfo::guessed.primaries`, e.g. BT.601 for untagged SD) is treated as being in the target's primaries; tagged primaries (BT.2020, P3, a tagged BT.601 source) are converted in linear light as before (`splice-render` `composite::params`).
- **Reference app:** never converts primaries.
- **Why:** converting a guess changed every untagged SD source (pure red read back as (245, 18, 0)), which neither the reference nor other editors do.

### Phase 2 picture divergences (2026-12-06)

Each is intended; the conformance list names the reference tests they affect.

| Case | Reference export | Native engine |
|---|---|---|
| Source pixel aspect | ignored: every source square | honoured (720×576 16:15 shows 4:3); sequences are square (the model has no sequence pixel aspect yet) |
| Keyframe curves | time quantised to frames; eased, hold and bezier segments sampled into 10 ms straight lines | the model's exact curve at each frame's start |
| Resampling | fit with bicubic, then the frame-sized layer scaled (bicubic) and rotated (bilinear) | one bilinear resample from source to output; the reference's integer sizes and offsets kept, so edges land on the same pixels |
| Picture clips off the frame grid | rendered at their float start (`test_fractional_clip_start_samples_from_the_clip_clock`) | snapped onto the grid on import, and reported (`MigrationReport::off_grid`, splice-model) |
| Literal 23.976 / 29.97 / 59.94 rates | 1 ppm slow | the exact rational rate (splice-model) |
| Premiere transitions it cannot edit (`native`) | export refused | played as a cross dissolve, with a notice |
| Missing handles | export refused (kept: `splice export` refuses with the reference's messages) | the monitor holds the edge frame and reports it |
| Titles | FreeType (`drawtext`) | `ab_glyph`, the same bundled fonts: same layout, anti-aliased edges differ |
| 4:2:2 / 4:2:0 output chroma | swscale's default | [1 2 1]/4 across at the co-sited (left) column; two-row mean for 4:2:0 |
| Sound clips on positive tracks | rendered | refused on import (splice-model's track rule) |
| H.264 / HEVC | x264 / x265 (GPL), CRF 20 / 22 by default | hardware encoders only (VAAPI, NVENC, AMF, Media Foundation); constant quality maps the reference's `crf`, with the same defaults when no bit rate is asked for |
| Source colour interpretation | `media.colorMatrix` reads an untagged source (a tag wins); without one an untagged source is read as BT.601, and 240M/FCC tags as BT.601 | `media.colorMatrix` (and `colorRange`, `colorPrimaries`, `colorTransfer` when present) reads what the stream leaves untagged; a tag wins. A reference project gets the import rule above when it is opened or converted (`splice_engine::reference::apply_reference_colour_rule`), so it keeps the reference's look; a new native project uses the industry convention (BT.709 from 720 lines, BT.601 below) |

### Phase 3a colour divergences (2026-12-06)

Each is intended; the conformance list names the reference tests they affect.

| Case | Reference | Native engine |
|---|---|---|
| Where the grade is computed | FFmpeg filters on float R'G'B' after its bicubic fit, with the tables `color_grade.py` writes | the same tables (4,096-entry 1D, 33³ hue vs saturation, the LUT itself) read in f32 in each layer's draw after its one bilinear resample; GPU against the CPU chain within 0.5 10-bit codes (`splice-engine/tests/colour.rs`), tables against the reference's within 2·10⁻⁶ (`colour_tables.rs`) |
| Brightness, contrast, saturation, exposure, white balance without wheels or curves | `lutrgb` and `colorchannelmixer` on 8- or 10-bit R'G'B': each stage rounds to an integer | the grade's tables in float (the monitor's maths), no rounding between stages |
| Grade keyframe easing | eased mix sampled at 201 knots into straight lines | the model's exact curve (as Phase 2's keyframes) |
| A clip whose only colour setting is its media's `colorMatrix` | routed through the grade, so clamped to 0..1 | not clamped (super-whites kept); the import rule writes `colorMatrix` for every untagged reference source, and clamping them all would change pictures the reference leaves alone |
| HLG to linear light | zimg: the OOTF per channel (γ 1.2 at 1,000 cd/m²) | the same, so tone-mapped and HDR-master HLG match the reference to the code; BT.2100's luminance OOTF would desaturate (189, 125, 60 became 182, 129, 72) |
| SDR material in HDR | zimg, display-referred: BT.1886 (γ 2.4), 203 cd/m² white; into HLG through the luminance inverse OOTF (graphics) | the same |
| Picture files (PNG, TIFF, JPEG) | their code values are the Rec. 709 signal on an SDR programme; sRGB light (203 cd/m² white) in an HDR master (`_hdr_still_filter`) | the same for a picture whose file tags no transfer, in every project (a 128 grey stays 128; grey 64 in a PQ master is 10-bit luma 327 against the reference's 329); a tagged transfer is read as tagged. Phase 3a's first round wrote a transfer override for every R'G'B' source of a reference project, which also rewrote tagged R'G'B' PQ video; that rule is gone |
| R'G'B' movies with no transfer tag (QuickTime Animation, R'G'B' screen recordings) | their code values are the Rec. 709 signal, at any size | a reference project's R'G'B' movies get `colorTransfer: "bt709"` on import (`apply_reference_colour_rule`), applied only where the stream tags no transfer, and match (grey 128 at 640×480: 10-bit luma 504 in Rec. 709, 429 in PQ, as the reference). In a native project the engine's guess applies: sRGB below 720 lines (504 becomes 460) |
| Blend modes over a transparent backdrop | the monitor's `b + (mixed − b)·α` (not normalised by the result's alpha) | W3C compositing with premultiplied alpha; identical over an opaque backdrop, which is what the reference's tests use |
| Blend modes with `BlendSpace::Linear` | – | the formulas on linear light (an option; signal blending is the default) |
| `colorMatrix` on an SDR clip in an HDR master | refused | refused when the source tags its matrix (where the setting is the user's); not when the import rule wrote it for an untagged source |
| H.264 / HEVC stand-in (`SPLICE_NATIVE_H264=prores_hq`) | H.264 never carries HDR; HEVC does at Main 10, its default profile | the test adapter decides the programme for the requested format and profile (`requested_hdr_capable`, from the reference's own codec table) before ProRes is substituted: `source` becomes `rec709` for a format that cannot carry HDR, and an explicit PQ or HLG request for one (which the reference refuses) is not run (`NotImplementedError`); `tests/test_renderer_under_test.py` |
| Colour tags only in the container | FFmpeg 8.0 gives frames the container's tags | FFmpeg 8.1's ProRes decoder tags frames from the frame header only, so `splice-media` fills each tag a frame leaves unspecified from the stream (`colr` atom, codec parameters) |

### Sound: what `splice-audio` does differently from the reference (2026-12-06)

The reference's sound tests run against `splice-audio` through a renderer-under-test switch (`SPLICE_AUDIO_RENDERER`; see `native/splice-audio/README.md`) and pass with their own tolerances. Where the native mixer still differs, on purpose:

| Case | Reference | splice-audio | Why |
|---|---|---|---|
| Constant speed | FFmpeg `atempo` | The reference's own WSOLA (`effects_engine._stretch_along`, the ramp stretch), at a constant speed | One stretch for constant speeds and ramps; `atempo` is FFmpeg's LGPL code, not an algorithm the reference verified |
| Sample-rate conversion of a source | FFmpeg's default resampler | `rubato` FFT resampler at the exact rational ratio, positions exact (`AudioReader`) | No FFmpeg filter graph; tone levels from 44.1 kHz sources pass the reference's tolerance |
| True peak (measurement and limiter) | Measured with FFmpeg's resampler (64 taps) and `astats`; the limiter detects on the same | One detector for both: 4× polyphase, 32 Kaiser-windowed taps per phase, flat within 0.0005 dB to 18 kHz; the end of a program counts as silence after it | A limiter detecting with the `ebur128` crate's interpolator (about 0.03 dB low on a 12 kHz tone) let that tone through a −1 dBTP ceiling (−0.92 dBTP measured independently) |
| Compressor and gate | FFmpeg `acompressor` and `agate` (the linear level smoothed, then a Hermite knee) | Feed-forward designs after Giannoulis, Massberg and Reiss (JAES 2012): log-domain gain computer with a quadratic soft knee, smooth branching peak detector on the gain reduction; attack and release are 99 % times | A clean implementation from published design, not FFmpeg's (LGPL) code. Static curves equal outside the knee; the reference's static-curve (0.05 dB), timing (90 % in 2–20 ms: native 10.0 ms, reference 9.4 ms), gate-range (0.2 dB) and bus tests pass |
| Loudness (integrated, range, momentary, short-term) | FFmpeg `ebur128` | The `ebur128` crate (libebur128) | Both implement BS.1770-4 / Tech 3342; agree within the tests' 0.06 LU / 0.11 LU |
| Eased and bezier keyframes (clip volume, track automation with `interp`) | Linearized: knots every 10 ms | Evaluated exactly per sample (`splice_model::edit::curves`) | No chord error; the curve the picture side uses |
| Track effects | EQ-only tracks: per clip; tracks with dynamics: on the track's sum, after its 5.1 route | Always on the track's sum, before the 5.1 route | EQ is linear (same result to rounding); a compressor on a centre/LFE-routed track detects the stereo sum instead of the routed one |
| Range export | Track and master dynamics start at the range's first sample | The mix pre-rolls 2 s before the range | The range sounds like the same span of the full export |
| Nested sequence | Rendered with its own limiter at −1 dBTP | Mixed live from its project, no limiter | Streaming source; the parent's limiter still applies |
| Sound clips on picture track numbers (tests do this) | Played, keyed by the positive number | Moved to spare sound tracks (−501…) on import, with their mixer settings | `splice-model` refuses sound on picture tracks |
| Mono programs and devices | None | Stereo folds to mono as `0.7071·(L + R)` | New; a centred mono source comes back at unity |
| Source layouts other than mono, stereo and FFmpeg's named surround layouts | Any layout FFmpeg's resampler can fold | Front, centre, LFE, back, side, back-centre and left/right-of-centre speakers, folded with FFmpeg's default coefficients (measured); any other speaker is refused with an error | Refusing beats a silent wrong fold; top and wide speakers are rare in editing sources |
| A WAV whose data size is the streaming sentinel (0xFFFFFFFF) | FFmpeg reads samples to the end of the file, a chunk after them (`LIST`, `JUNK`) included | The same: to the end of the file, the last partial frame left out | Same as FFmpeg and the reference; a streamed file says nothing about where its samples end. Test: `wav::tests::a_zero_length_data_chunk_is_empty_and_a_streamed_one_runs_to_the_end` |
| A WAV whose data chunk declares 0 bytes | FFmpeg reads to the end of the file | Empty, unless the RIFF size is also unknown (0xFFFFFFFF or 0): then streamed, read to the end | Zero means zero: a valid empty chunk followed by `JUNK` must not become sound. Same test |

Not ported yet: selecting or mixing several audio streams of one file (`splice-media` opens the default stream), waveform/timecode sync, AAC delivery (encoder slice). AAF consolidation is `splice-aaf`'s, through `splice-audio`'s source readers (below).

### AAF turnover: what `splice-aaf` does differently from the reference (2026-12-06)

The reference's AAF tests run against `splice-aaf` through a writer-under-test switch (`SPLICE_AAF_WRITER`, `tests/aaf_under_test.py`; see `native/splice-aaf/README.md`): 28 of 29 in CI, the 29th (a 470 MB file, opt-in for the reference too) run once by hand, all starting the binary, expectations unchanged. Where the native writer still differs, on purpose:

| Case | Reference | splice-aaf | Why |
|---|---|---|---|
| Probing a source for missing fields | `ffprobe` | FFmpeg's libraries in-process (the same container duration in microseconds, stream layout, timecode and `time_reference` tags) | No subprocess; the same values |
| Consolidating a source at another sample rate | FFmpeg `aresample` (soxr when built in) | `splice-audio`'s source reader: `rubato` FFT resampler at the exact ratio | One resampler for mix and turnover; equal rates are bit-exact in both |
| A clip on an audio stream other than the one FFmpeg decodes by default, consolidated | Extracted from that stream | Refused before any file is written (linked AAF unaffected) | `splice-media` decodes the file's best (default) audio stream only |
| Constant-power crossfade | A linear dissolve, 3 dB low at the middle, not reported | The linear dissolve plus compensating clip gain under it (Splice's level within 0.2 dB), and a report line | AS-01 dissolves are linear; a DAW that rebuilds crossfades with its own curve plays it linear |
| Consolidating into a folder that holds an earlier turnover | Writes over its files; a failure part way removes what this run wrote, which can be the earlier turnover's | Stages everything and publishes all or nothing, restoring the earlier files on failure | An existing AAF must never lose its media |
| `bext` origination date and time | Local time | UTC | The writer does not know the host's zone |
| Product version in the Identification | `1.0` | The crate version | |
| Media linked in place (`/media/linked/...`) | Resolved through the server's link registry | Named by the item's `sourcePath`/`path`; `src` resolved under `--media-root` | No server |
| Cut notes for picture (camera RAW decode overrides, named Splice effects) | In the report | Not written | Not sound; the shared cut builder is `splice-interchange`'s to port |
| Eased volume keys inside a trimmed nested clip | Windowed keeping the ease | Windowed linearly | Rare; the clip-gain envelope is linear anyway |
| Two exports into one folder at the same time | (no locking) | Serialised on one machine: each holds an OS lock (`flock`, `LockFileEx`) on a file in the user's lock folder (`$XDG_RUNTIME_DIR/splice/locks`, else the cache folder, on Linux; `%LOCALAPPDATA%\Splice\locks` on Windows), named by a hash of the folder's canonical path, from its first move to the end of any rollback; nothing but the deliverables lands in the turnover folder. Two machines exporting into one network folder at once are not serialised: the locks are each machine's own | A known limit: export into a shared folder from one machine at a time |
| Reading AAF | None (writer only) | `inspect` and `import` into a `splice-model` project | New |
| A mono sound before a stereo (or 5.1) one on one audio track | `IndexError`: the export fails | Exported: the track's lanes each hold the clips that have that channel | A routine edit must not fail the export |
| Crossfades and fades that together outgrow a clip (two crossfades into and out of a short clip; a crossfade at one end and a fade at the other) | Written as transitions whose lengths add up to more than the clip (AAF 1.1, 6.6) | A crossfade the clip before cannot hold beside its own is written as a cut (and the report says so); a fade that would not fit beside a crossfade is written into the clip gain | Strict readers refuse such a Sequence; `inspect` showed the clips overlapping |
| A consolidated export over an earlier AAF on another file system than the staging folder | Not applicable (no staging) | The earlier file is moved aside beside its destination (a hidden `.<name>.*.splice-aaf-previous`), put back on a failure, removed after success, and named by the next export if a crash left it | A move into the staging folder cannot cross file systems |
| Volume keys of a clip inside a nested sequence whose own clip has a level | The keys are kept as they are: the nested clip's level is lost | The keys are multiplied by the level, as the clip's own volume is | The AAF plays at the level Splice plays |
| A WAV with `WAVE_FORMAT_EXTENSIBLE` whose sub-format is not PCM (32-bit float) | Accepted as PCM | Refused ("is not PCM"), as a compressed WAV is | A DAW expecting PCM linked audio misplays it |
| Media of a project's `/media/...` URL, read under `--media-root` | (the server resolves it) | Percent-encoding is decoded before the checks; the file's real location must lie inside the media folder (a link out of it is refused) | Nothing outside the folder is turned over |

The AAF plan builds its own copy of the reference's cut (`splice-aaf/src/cut.rs`, the subset the AAF reads). When `splice-interchange` lands its cut builder, the AAF plan should take that one instead.

### Interchange: what `splice-interchange` does differently from the reference (2026-12-06)

The reference's interchange suites run against `splice-interchange` through a switch (`SPLICE_INTERCHANGE_RENDERER`; see `native/splice-interchange/README.md`), and a differential fuzz (`tests/interchange_native_diff.py`) runs the same exports and the same damaged imports through both and requires the same files, projects and messages. Where the port differs, on purpose:

| Case | Reference | splice-interchange | Why |
|---|---|---|---|
| A document that is not well-formed XML | expat's message, with line and column | the same first part ("The timeline file is not well-formed XML:"), then `quick-xml`'s wording, with a byte position | A different parser; the decision (refuse) and its first sentence are the same, and the differential check compares only that |
| An XML declaration whose `version` is not `1.` and digits (`version="1e308"`, `version=""`) | depends on the expat build: some refuse it ("XML declaration not well-formed"), some read on | refused, as the XML specification's `VersionNum` says | One rule on every platform; CI's reference refuses it too |
| XML names | expat's (XML 1.0 fourth edition) | the same rule, approximated with Unicode letter and digit classes | Rejects what expat rejects in the fuzz corpus (a U+FFFD in a name) without carrying expat's tables |
| A declared encoding other than UTF-8, US-ASCII and ISO-8859-1 | any single-byte Python codec (`cp437`, `koi8-r`, `mac-roman`, `iso-8859-15`, ...) | Latin-1 aliases, Windows-1252 and the escape codecs (read as Latin-1, as the reference does); other single-byte codecs refused with the reference's "declares a character encoding Splice cannot read" message; multi-byte and UTF-16 names refused with expat's messages | No codec tables; timeline files are UTF-8 in practice |
| `encoding="idna"` | fails inside Python's codecs ("Unsupported error handling: replace") | refused as an unreadable encoding | The reference's message is an internal error |
| JSON (OTIO) nested deeper than Python's C stack allows (about 40,000 levels in the fuzz) | `RecursionError`: "Stack overflow (used N kB) while decoding a JSON object" | parsed without recursion (an arena), then refused for the file's next fault or read; nesting is bounded only by the 30 MB limit, and nothing deeper than the reader needs is ever converted | The reference's limit is its interpreter's stack, not a rule |
| A JSON string with a lone surrogate (`"\ud800"`) | kept | U+FFFD | Rust text cannot hold a lone surrogate; never seen in the fuzz |
| Media of a camera RAW file with no metadata on record | probed with the RAW tooling (`raw_decode.probe_raw`) | probed through the `Prober` given (`ffprobe` in the command-line tool) | The RAW decoders are not part of this crate; RAW media normally carries its metadata on the item |
| Proxy detection for `/media/...` folders | folder markers, then a content hash for unmarked folders from earlier versions | folder markers only (`.splice-derived`, `.splice-import`) | Unmarked folders predate the markers; the native app writes them |
| `options.linkMedia` (the server's import) | links media found on this machine in place through `media_links` | not done here: imported media arrives offline with its recorded path; the application links it | The link registry is the application's, not the format library's |
| Turnover package | deflated ZIP | stored (uncompressed) ZIP | No compression dependency; the same files |
| `formats` with `aaf` | writes the AAF | refuses with a message naming `splice-aaf` | AAF is its own crate; refusing beats a turnover missing its AAF |
| Frame counts past ±2^62 | Python integers, unbounded | saturate at ±2^62 | Only timelines over a billion years long differ |
| A picture track hidden in Splice (`trackState["video:N"].hidden`) | ignored: the track is turned over as visible | the picture is exported disabled (FCPXML `enabled="0"`, FCP 7 XML and OTIO `enabled` on clip and track; an EDL leaves it out) and a clip's own camera sound, which a hidden track still plays in Splice, is written as its own enabled clip on a spare sound track, linked to the picture; the report names the track and the sound track | Hiding is picture only: the receiving app, and Splice reopening the file, show no picture and play the sound |
| An EDL asked for with other formats when no clip is left to list (every picture hidden or disabled) | the whole export is refused ("The timeline has no clips an EDL can list") | the other formats are written and the report says no EDL was; an EDL asked for alone is still refused | One empty format should not cost the others |
| A dip to black on a hidden picture track, its clip playing its own camera sound | (no sound copies: the hidden track is turned over as visible) | the sound copy carries the clip's transition as a crossfade; reopened (any format) the sound crossfades through the cut, where Splice dips it | An audio clip carries crossfades only, here and in the reference: its import reads every audio dip as a dissolve. The picture keeps its dip in OTIO (FCP 7 XML and FCPXML write every dip as a cross dissolve, as the reference does) |
| An EDL holding only locators (a timeline with markers and no clip on the listed track) | written as an EDL of `* LOC:` lines; refused on import ("The EDL contains no events") | the same: written, and refused on import with the same words | Not a divergence: recorded because the round trip fails in both. The differential fuzz requires the same refusals |
| The frame of a clip marker | the marker's time on its source's frame grid, less the clip's In, over the constant speed, rounded down (mirrored on a reversed clip): on a neighbouring frame, or "outside" and left out, on reversed and ramped clips and on clips at another rate or speed. A marker on a title is left out without a word. FCP 7 XML's `<in>` is counted from the start of the media, not backwards on a reversed clip | the frame the editor lists it at and jumps to (`ops::marker_frame`), in all four formats; `<in>` is counted from the clip's own `<in>`, on export and on import; a marker the clip does not show, or on a title, is named in the report. A comment at the head of the file says so: without it, a file in the form the reference and earlier versions wrote is read by their count, to the frame as far as their rounding lets it be told, and another application's by this one, then by theirs where that puts the marker outside the clip; a marker the clip still does not show is named in the import's warnings. The reference and earlier versions misread the new files' reversed clips. A marker with a length starts at its frame, on a reversed clip too. On a clip at the sequence's rate, 100 % and forward, nothing differs | A marker names a frame; the differential check compares such exports again with the clip markers that must agree alone, and counts the rest as recorded |
| A sequence start of `0` (or `0.0`) | falsy, so 01:00:00:00 | 00:00:00:00, the same as the label `"00:00:00:00"`; a whole float is a frame count like an integer; a fractional one is refused; only an absent, null or empty value means 01:00:00:00 | One start, whatever its spelling |
| A source reel the EDL must shorten (`LONG_REEL_NAME` → `LONG_REE`) | the `* REEL` comment names only the file | the comment also names the whole reel (`* REEL LONG_REE = Source.mov (reel LONG_REEL_NAME)`) and the report lists each shortened reel | A conform by reel needs the original identifier |
| More than 2,000 keys on one property | the rest dropped silently (on export and in every reader) | the same 2,000 kept; the rest reported with their count and times, on export and on import (the readers pass every key to the project builder, which reports) | Nothing is dropped silently |
| A byte the declared encoding cannot hold, after a fault the parser refuses for safety | depends on the order expat meets them | the earlier fault in the document is reported, as expat streams | Same refusal as the reference |
| A reader's own `ValueError` | `ValueError` | `InterchangeError` (a `ValueError` subclass in the test switch) | One error type; every test that expects a `ValueError` still gets one |
| An EDL with `FCM: DROP FRAME` at a rate that does not drop frames (24, 25, 30, 50) | Starts the sequence at the hour less 108 frames per hour counted as dropped (`00:59:56:10` at 25 fps), every clip 3.6 s late | Plain counting: the hour, the clips where the EDL puts them | Only 23.976, 29.97, 59.94 drop frame numbers |
| A position keyframe in FCPXML that cannot be read (no usable time, one number, a Y that is not a number or not finite) | Y values are paired by position with the keys that were kept, so every later key gets another key's Y; a missing or bad Y ends the import | The key is skipped for X and Y together, and the import's warnings say how many | The keys stay in step |
| A Windows drive path (`C:\...`) as a project media path or an EDL `SOURCE FILE` | Never resolved (`':'` in its first three characters), so on Windows no media is found in Splice's folders and no EDL source is probed | On Windows resolved as any local path (either slash, any letter case, the verbatim `\\?\C:\` form), and inside Splice's folders only by its real location as before; shares (`\\server\share`) are still refused; elsewhere a drive path is still refused | The reference's rule is for POSIX hosts |
| A blank line inside a caption, in an SRT file | Written as it is: the cue ends there and what follows is read as a cue without times | Left out, as both do in WebVTT | A file that no player reads whole, nor Splice's own import |
| A centred transition of odd length in FCP 7 XML without `cutPointTicks`, or an `alignment` of `start-black` on the outgoing side | The incoming clip starts at the half frame, the outgoing clip ends at the lower frame (a half-frame gap); `start-black` is a centred cut for the outgoing clip only | Both sides cut at the lower middle frame (start-black at the start) | The two clips of one cut meet |

### Premiere and Resolve projects: `splice-nleprojects` (2026-12-06)

The reference's Premiere and Resolve tests run against `splice-nleprojects` through a switch
(`SPLICE_NLE_PROJECTS`; `tests/nle_projects.py`, run by `tests/nle_conformance.py`). Of
`test_premiere.py`, `test_resolve.py` and `test_resolve_write.py` (199 tests), 109 call the binary
(75 open tests, 34 save tests); 184 pass and 15 skip as reference internals: a patched `os.stat`
in the snapshot copy, the standard-library zstd backend, and 13 save tests that inject a fault or
a race by patching the reference writer's own functions (`Writer.apply`, `_transitions`,
`first_overlap`, `items.media_view`, `place.move_no_replace`, `shutil.copyfile`), which a
subprocess cannot see; each has a native counterpart that injects the same fault at the same
production step (`tests/resolve_save.rs`, mapping in its header). None fail. The other 75 (90 do not reach the binary, 15 of
them the skips) test the reference's Python internals directly (its blob codecs, snapshot reaping, media probing, server routes, path
mapping, staging clean-up, item and media rules) and do not reach the binary; their passing is
not evidence for the native code. `tests/nle_premiere_parity.py`: every opening of the 22 Adobe
projects (45 sequences) gives the reference's project exactly, values and JSON number types;
saving each sequence unedited and with 16 kinds of edit (765 saves) gives the reference's XML byte
for byte in 613 and the same reopened project in 148 (new objects' random identifiers), 4 refused
by both; 11 new projects (rates, drop-frame, titles, transitions, linked and split camera sound,
states and markers) reopen as the reference's do. `tests/nle_resolve_write_parity.py`: 12 saves
of the synthetic seed library (untouched; trims, reorders, a linked insert, a new WAV and track
switches; effects and unwritten edits; the same without the opt-in; a crossfade's length, kind and
an out-of-evidence length; a deletion keeping a graded clip; a check; a template; a `.drp` seed
with and without the opt-in) give the reference's report and the same rows in every table of the
written project, random ids masked.

| Case | Reference | splice-nleprojects | Why |
|---|---|---|---|
| Project size limits | Premiere: 50 MiB on disk, 250 MiB expanded, 70 MiB of base64 for a project to save over (`premiere.py`). Resolve: a `.drp` up to 256 MiB, 20,000 members, 128 MiB per XML member, 384 MiB of XML in all, 3,000,000 elements; a library database up to 512 MiB, 600,000 rows (`resolve/source.py`) | The same limits, byte for byte; a larger file is refused by its size on disk before it is read | Same as reference |

Resolve saving never writes a `.drp` and never changes an existing project, in the reference and
here alike: a save adds a new project folder to the library, built from a copy of the seed in the
library's staging folder, verified, and moved in with one no-replace rename. Resolve may have the
library open meanwhile; nothing it holds is touched.

| Case | Reference | splice-nleprojects | Why |
|---|---|---|---|
| Edits not ported yet: new captions, caption text and style, title colours, relinks and bin moves, media other than MP4/MOV, one stream of a multi-stream file, retimed fades, subclips | Writes them | Refuses with a message naming the edit | Never dropped silently |
| zstd | Standard library, `zstandard`, `pyzstd` or its own pure-Python decoder | `ruzstd` behind the reference's frame checks (one frame, no dictionary, block walk, declared size, checksum) and a 64 MB window bound | One decoder (`ruzstd` ≥ 0.9.1, which bounds each block's output at 128 KiB: RUSTSEC-2026-0344); refusals use the reference's words where the cause is the one it names |
| Fields the writer does not write (a clip's new media, unknown clip settings, colour/transform/title/keyframe settings Premiere is not given, media renames and bin moves, track counts, extra mixer and caption settings) | Saved, and silently dropped | Refused, naming the field | No edit is lost without a message |
| Malformed project JSON (`clips` missing, null or not a list of objects; lists and maps of the wrong kind) | Fails or saves an empty timeline depending on the field | Refused: "Invalid project: ..." | Malformed input is never an empty timeline |
| Text XML 1.0 cannot carry (control characters) in a saved name | Refused by its serializer | Refused naming the character; every saved project is parsed again before it is handed out | |
| A `.drp`'s XML nesting | No depth limit | 512 levels (Premiere: 256) | Bounded recursion |
| Premiere bins that form a cycle | Recursion error | Refused: "Premiere bins form a cycle" | |
| Resolve media linking (`link_media`) | A Python callback probing files | The binary reports the paths and takes the callback's results | Probing is `splice-media`'s; the format logic stays here |
| Resolve save callbacks (`originals`, `resolve_media`, `remember`) | Python callbacks | Their answers are passed in the request (the kept original's path, each media URL's local file); remembering the library is the caller's | The server keeps the originals and the media folders |
| Local time of a new media file's modification (Resolve's `Clip` field 3) | `time.localtime` | The system's zone data (`TZ`, `/etc/localtime`, its POSIX rule past the last transition); on Windows `SystemTimeToTzSpecificLocalTimeEx` with the dynamic zone | No libc time zone in safe Rust |
| A new clip whose file cannot be measured (unknown time zone, no `ffprobe`, unlinked) | Reported, and the project is saved without it | A confirmed save is refused naming the clips; a check reports them | A placed project never lacks a clip the request holds |
| A `.drp` seed when the caller says nothing about a converter | Refused (no converter) | Refused unless `drpSeed` is JSON `true` | |
| The final move where `RENAME_NOREPLACE` is not available | A rename right after a fresh check | The name is claimed with an exclusive `mkdir` first | An empty folder appearing in between is never replaced |
| Name folding for "a project of this name exists" | `casefold` after NFD | Unicode lower case (`ς` as `σ`) after NFD | Folds the same names for every case the tests and Windows' rules exercise |

`test_original_stays_out_of_the_model` is timing-dependent in both: the fixture builds the `.drp`
twice and the zip records the time, so a run that crosses a two-second boundary differs.

### Sanitizers on the pinned stable compiler

CI's leak check uses `-Zsanitizer=address` on the pinned stable toolchain via `RUSTC_BOOTSTRAP=1` rather than a pinned nightly: the same compiler as the shipped build, no second toolchain to keep in step. If a future stable drops the flag, switch the one CI step to a nightly pinned by date.

## Next steps after the proof of concept: performance

Deliberately not in PR #32's fixes. The validation measured on the Intel UHD 630 (iGPU, shared DRAM; load average 6–12 on 20 threads), UHD ProRes 422 HQ unless noted:

| Per UHD frame | ms |
|---|---|
| FFmpeg decode + `copy_planes` (the copy alone: 2.7) | 13.0 |
| `write_texture`, CPU side | 3.1 |
| Upload only (write_texture + GPU copy, waited) | 7.9 (HEVC Main10 7.4) |
| **Conversion shader only** | **19.6–20.3** (HEVC Main10 25.8; 1080p 5–6.6) |

Shader variants on the same frames: as shipped 19.6; without the transfer function 17.7; nearest-neighbour chroma 13.8; both 11.6; luma load + store 5.75; **store only (writing the full-resolution `Rgba16Float` intermediate) 4.3**. So of the ~20 ms: about 6 ms chroma bilinear, about 2 ms transfer function, about 6 ms generic per-component indirection (dynamic plane/channel/shift lookups and the switch), and a **4.3 ms floor just to write the 66 MB float intermediate**. Every frame is copied three times (AVFrame → `Vec` → wgpu staging → texture), and the float intermediate doubles memory traffic and a frame cache's size against keeping Y'CbCr planes. Result: UHD 59.94 ProRes shows 0 of 90 frames in real time on this iGPU; 1080p 59.94 and UHD 23.976 play.

Discrete GPUs: the validation's report text with its view on discrete GPUs was not in the evidence copy this summary was written from (`val-32/findings.log` and the perf logs), so it is not restated here. What the numbers themselves say: the store-only floor is 66 MB in 4.3 ms, about 15 GB/s effective on shared DDR4; a discrete card's memory bandwidth is an order of magnitude higher and would shrink the bandwidth-bound part (the intermediate and the upload over PCIe aside), but the per-component indirection and the three CPU-side copies do not go away on faster hardware. Measuring on a discrete GPU is listed under the README's next steps.

Planned, in order of expected gain:

1. **One frame type for hardware and CPU frames**, so the player and compositor do not branch on where pixels live.
2. **Pooled, reference-counted frame buffers with no CPU plane copy**: upload straight from FFmpeg's buffers (or map them), removing `copy_planes` and one staging copy.
3. **Convert at composite time, with per-layout shaders**: keep decoded Y'CbCr planes as the cached form, generate one shader per pixel layout (no dynamic plane/channel/shift lookups), and convert only the pixels a composite reads, at the output resolution. Removes the 4.3 ms intermediate floor and halves frame-cache memory.
4. **A decoder pool with an index cache**: shared decode threads under one budget (today each decoder gets up to 8 threads; see `VideoOptions::threads_for`), indexes cached on disk keyed by file identity.
5. **D3D11 zero-copy** on Windows (shared textures from D3D11VA), and the DMA-BUF path made sound (queue-family acquire, implicit-sync fences) so the `zero-copy` feature can default on.
6. **Decode-ahead threads** that fill the pool in playback direction.

### Status after the media and render foundations (2026-11-30)

Items 1–4 and 6 are built, and the Linux half of 5; numbers, tests and what is not verified are in `native/README.md` ("Media and render foundations").

- **Frames.** `VideoFrame::pixels` is `Pixels::Cpu` (the decoder's reference-counted `AVFrame` planes, read in place) or `Pixels::Hardware` (VAAPI surface, D3D11 texture). Conversions and downloads use buffer pools. No `Vec` copy of a picture anywhere.
- **Upload.** One CPU copy, `AVFrame` rows → a ring of four mapped staging buffers (several threads for large frames) → plane textures in the source format, packed two or four samples per 4-byte texel because 2-byte texels copy four times slower on the UHD 630. Uploads are submitted ahead of the composite.
- **Compositor.** Per layer, a fragment shader generated for the pixel layout converts at output resolution into a premultiplied linear `Rgba16Float` target; chroma via `textureGather`, exact weights in f32. No full-size intermediate. UHD ProRes into a 1080p monitor: 2.6 ms GPU (was 20 ms), upload + composite pipelined 6.5 ms per frame (was 26.5 ms).
- **Pool and index.** `DecoderPool` (LRU, one thread budget, shared indexes), `IndexCache` keyed by file identity (size, mtime, change time, the file's number on its volume, head/tail hashes; Unix ctime and inode, Windows `ChangeTime` and volume serial with file index, so a same-size overwrite with its time put back is a new file on both), MXF index tables for intra-only essence. Seeks go by the keyframe's PTS (from the DTS they decoded an extra GOP on B-frame MP4s). Slice threads for intra codecs up to about 1080p.
- **Decode-ahead.** `ReadAhead` + `FrameCache`: forward, reverse by GOP/chunk through the cache with prefetch, shuttle steps, generations so no stale or out-of-order frame is handed out.
- **Audio.** `AudioReader`: exact pass-through at the source rate, `rubato` at the exact ratio otherwise, each stream placed by its own start time.
- **Zero-copy.** Linux: DMA-BUF import into `GpuFrame` with acquire/release ownership transfers through `VK_QUEUE_FAMILY_EXTERNAL` (wgpu-hal 30 does not enable `VK_EXT_queue_family_foreign`); identical to the copy path on ANV; still off by default. Windows D3D11 → DX12: not built.
- **Divergence worth knowing.** FFmpeg's MP4 muxer rounds empty edits to a 1 ms movie timescale, and a stream-copy cut between frames starts video and audio at different instants; Splice plays such files as their timestamps say (as FFmpeg does), so the A/V tests make their files exact.

### Where `splice-media` time meets `splice-model`

`splice-media::time::{Rational, Timestamp}` is a deliberately small local type (reduced `i64` fraction, `i128` intermediates, nearest-rounding rescale). When `splice-model`'s exact `Time` lands, `Rational` should become that type (or convert losslessly into it) and `Timestamp` should be `(pts, time_base)` over it; the conversion points are `VideoFrame::{time, timestamp(), duration_time()}`, `VideoInfo::{start, start_offset, frame_rate}`, `FrameIndex::{time_of, frame_at}`, `VideoDecoder::seek_time` and `AudioDecoder::{open, seek_sample}`.

Done in Phase 2 (2026-12-06), as `splice-model/README.md` ("Unifying with `splice-media`'s time") planned: `splice-media` depends on `splice-model` and re-exports `Time` and `FrameRate`. `Timestamp` stays the decoder's truth. `Rational::to_time` / `Timestamp::to_time` are lossless (an `InexactTime` error carries the exact value and its nearest tick when the tick does not divide it, so nothing rounds unnamed); `to_time_nearest`, `Timestamp::from_time_floor` (seeks) and `from_time_nearest` (display) name their rounding; `Rational::{to_frame_rate, from_frame_rate}` are exact. Each conversion point has a `Time` form: `VideoFrame::{model_time, model_duration}`, `VideoInfo::{model_frame_rate, model_start, model_start_offset}`, `FrameIndex::{time_of_model, frame_at_time}`, `VideoDecoder::seek_model_time`, `AudioDecoder::seek_time`. `Rational`'s halving of numerator and denominator on overflow is gone: `checked_add/sub/mul` return `None`, and the operators round an overflowing result to the nearest tick with a logged warning.

## Conformance: how we know it is right

1. **Engine tests reuse the reference suite.** The render tests are changed to call "the renderer under test". Set to the Python renderer they run as today; set to `splice-cli` they test the native engine against the same expectations.
2. **Tolerances are stated per test.** Frame identity and sample placement stay exact. Colour is compared against the reference export within 2 codes at 8 bits. Where the reference depends on an FFmpeg quirk, the native engine does the correct thing and the test records the difference.
3. **Logic tests become fixtures.** Interchange, Premiere and Resolve tests are exported as input and expected-output files that both implementations must satisfy.
4. **Interface tests** render off-screen on software GPUs (WARP on Windows, lavapipe on Linux) with scripted input, plus the edit-operation fuzzer run directly against `splice-model`.
5. **CI** builds and tests on Windows and Linux for every pull request. Hardware decode and HDR output cannot be tested on hosted runners; they need a machine with a GPU.

### Phase 2 conformance (2026-12-06)

The reference's render tests import `render_to_file` from `tests/renderer_under_test.py`. By default that is the reference export and nothing changes; with `SPLICE_RENDERER=native` the project is written as JSON (filled to the shape the editor saves: a name, clip ids, media names, types and durations, clip tracks), the export options become `splice export` flags (`crf` → `--quality` for hardware H.264, `range`, `alpha`, `container`; `SPLICE_NATIVE_H264=prores_hq` stands in for H.264 where no hardware encoder exists), and a refusal is raised as `ValueError` with the engine's message. Options the native export does not have yet (audio-only `wav`, image sequences, AV1, burn-ins, output resizing, subtitle languages) raise `NotImplementedError`, so no test passes by skipping its point. `native/ci/conformance.py` runs the passing picture tests (`native/ci/conformance-picture.txt`, 40) in CI on lavapipe.

`SPLICE_PARITY=1` adds a second check: every native render is also rendered by the reference and the decoded pictures must agree (same frame count, mean difference per frame at most 2 8-bit codes). The reference's window-seam tests only compare two renders of one renderer with each other, which a native renderer passes whatever it draws; they count here only when they pass in parity mode.

Results (2026-12-06, after review; `splice` release build, UHD 630 with VAAPI H.264; logs and a per-test table in the project's evidence folder, `native/engine/conformance`). The inventory's PICTURE class has **59 tests**: the 58 in the modules below and one in `test_render_jobs`. **34 pass** natively with an independent expectation (frame identity exact; five of them through parity). CI runs those 34 plus 6 outside the picture class (frame-size and handle refusals, bypassed effects, the no-timecode export, the start timecode at every broadcast rate, opacity over transparency in ProRes 4444): 40 entries in `native/ci/conformance-picture.txt`, on Linux (lavapipe) and Windows (WARP), with ProRes standing in for H.264 and HEVC.

| Module | Picture tests | Pass | Not yet, and why |
|---|---:|---:|---|
| test_render_exactness | 15 | 12 | `test_fractional_clip_start_samples_from_the_clip_clock`: picture clips are snapped to the frame grid on import (divergence). In parity mode the wipe sub-cases of `test_animated_scale_with_opacity_wipe_or_dip` and `test_rotation_keyframes_with_a_lead_in_on_a_seam` miss by 2.07 and 2.04 codes on one frame each: the wipe's edge on a scaled or rotated layer is not where the reference puts it (open) |
| test_render_correctness | 5 | 4 | `test_hidden_tracks_contribute_no_picture_but_keep_their_audio`: its picture checks pass; it also checks the hidden clip's sound (audio slice) |
| test_render_enabled | 10 | 5 | three check sound (an audio-only `wav` export, or the mix); `test_disabled_picture_with_embedded_sound_next_to_its_enabled_linked_sound` puts a sound clip on track +2, which the model refuses on import (sound tracks are negative; the editor never writes such a clip, the reference export draws it); `test_disabled_clips_inside_nested_material` needs nested sequences (phase 3) |
| test_render_scale | 3 | 1 | 8192×4320 H.264: no software H.264 encoder, and the UHD 630's VAAPI encoder stops at 4096; the feature-length test is skipped unless `SPLICE_SLOW_TESTS=1` (unmeasured) |
| test_delivery | 12 | 8 | two need a colour grade (phase 3); `test_250_cuts_frame_count_and_selectable_subtitles` needs subtitle tracks; `test_fractional_video_origin_and_delayed_audio` checks the sound |
| test_multicam_nested | 9 | 0 | `test_subclip_export_uses_parent_at_exact_offset` passes its parent-offset picture checks and fails on sound; the eight nested and multicam tests need phase 3 (their fixtures are also refused on import: `media.invalid`). All pass since phase 3b (below) |
| test_disabled_render | 1 | 0 | colour grade (phase 3) |
| test_stream_seek, test_effects, test_effects_regressions, test_render_jobs | 4 | 4 | |

So the 25 not passing are: phase 3 features 12, sound 6, the model's sound-track rule 1, the frame-grid divergence 1, wipes on transformed layers in parity 2, features not built (subtitles, 8K H.264) 2, skipped 1.

Frame 596 of `test_25p_clip_in_23976_sequence_uses_the_frame_a_player_shows` (it uses 24000/1001, so the model's rate rule has nothing to do with it): the engine picked source frame 653, as the arithmetic says, and FFV1 and ProRes exports decode it as 653 (code 141). The H.264 export read 140 because the VAAPI encoder, in its bit-rate mode at this 64×32 size, quantised the burned-in blocks coarsely enough to move them a level (low digit ±1 on 13 of 40 frames, the high digit on 4); in constant quality every frame decodes exactly. H.264 and HEVC exports now default to constant quality at the reference's own defaults (CRF 20 and 22) when no bit rate is asked for, and the test passes.

Other classes, run the same way: the **colour and effects** tests (grades, LUTs, keys, masks, blend modes, HDR, stabilization) fail as expected until phase 3, and the **audio** assertions until the audio slice supplies the mix (exports carry silence). Of the **encode** tests: colour tags (BT.709, limited), the start timecode at every broadcast rate (wrapped at midnight), and a file without a timecode track pass; not built yet are the reference's program colour profile (an SD 601, BT.2020 or P3 source exported in its own colour space instead of BT.709: all of `test_color_signaling`'s per-delivery cases), HDR passthrough and HDR10 metadata, image sequences (TIFF, DPX, EXR, PNG), AV1, burn-ins, subtitle tracks and the reference's software fallback for a failing hardware encoder. `test_delivery_formats` (18) goes through the reference's job runner, not `render_to_file`, and is not switched. Validation tests whose messages differ from the reference's wording (clip, media and caption counts) fail on the message, not on the refusal.

Colour: where both draw the same thing, values match within the stated tolerance (opacity over a transparent background in ProRes 4444 within 1 code at 8 bits; dissolves, dips and wipes in the engine's own tests within 1.5 10-bit codes of `A·(1 − p) + B·p`).

### Phase 3d: camera RAW (2026-12-06)

`splice-raw` (parsing, unpacking, colour science, sequences, vendor programs), `splice-render`'s `Debayer` and `splice-engine/src/raw.rs` play and export camera RAW natively. Nothing from a vendor is linked or vendored; no new dependency (cargo-deny unchanged).

| Format | Decode | Settings | Engine (monitor and export) |
|---|---|---|---|
| CinemaDNG and single DNG, uncompressed 8/10/12/14/16-bit, strips or tiles, either byte order | Native (`splice-raw`), bounded parser | All the reference's, live, per clip | GPU develop with decode-ahead; monitor at the clip's debayer, export at full |
| CinemaDNG, lossless JPEG (compression 7) | Native lossless JPEG decoder (the reference uses FFmpeg's TIFF decoder) | All | As above |
| DNG, other compressions (lossy JPEG 34892, …) | LibRaw `dcraw_emu`, one frame per run, as the reference | Those `dcraw_emu` takes; the others are named in a warning | Through the vendor path; without it, the reference's refusal |
| Apple ProRes RAW | FFmpeg `prores_raw` (in Splice's LGPL build) to a Bayer plane | Exposure, ISO, white balance relative to 5600 K, curve (`linear`, `cinemadng_log`, else Rec.709); no camera matrix, as the reference | GPU develop (Malvar-He-Cutler) |
| Blackmagic RAW (after alpha.1) | Splice's own `splice-braw`, one process per open clip, with the `BlackmagicRawAPI` library the user installed ("Blackmagic RAW through the user's library" below); a program or path the user named, and `braw-decode` on `PATH`, come first | ISO, exposure, Kelvin, tint, colour space, gamma, highlight recovery; the rest named | Several frames asked ahead per clip, at the scale shown |
| RED R3D, ARRIRAW (`.ari`/`.arx`, MXF), Canon CRM, Nikon N-RAW, Sony X-OCN, still RAW | The vendor's program in a separate process: REDline, `art-cmd`, `dcraw_emu` with their documented options, anything else through the Splice RAW decoder contract (`rgb48le` on standard output); the reference's discovery (saved path, `SPLICE_*` variables, `PATH`, install folders) and validation | Those the tool takes (the reference's capability lists); the rest named in "can't apply … — exported with camera values" | Windows of 12 (monitor) or 24 (export) frames per run; a tool that writes the whole clip is trimmed; an export cancel kills the tool and what it started. No decoder: export refused with the reference's message, an attached proxy plays instead, the monitor shows the dark slate and says why |

**Blackmagic RAW through the user's library** (2026-12-26). Three parts. `splice-braw` is a small program beside the application; it alone loads the vendor's library, so a crash or a hang in it costs one process. All `unsafe` code is in its `library.rs`: Rust declarations written from published facts (interface ids, method order, string types of both systems), no header or text of Blackmagic's. The id under which the library's codec answers says which generation it is: 3.0 to 5.x and 6.0 are known, 1.x and 2.x are refused by name, anything else is refused as unknown. The callback's id did not change when its table did (6.0), so a release Splice has not heard of that names a known codec first has to send a token back through the right slot of the callback table (`PreparePipeline`, which passes nothing else) before it is given a clip. `splice_raw::bridge` is the other end: a versioned, framed protocol over standard input and output (sizes, counts and lengths bounded on both sides, pictures checked against the size asked for), one process per open clip, up to four frames in flight, a bounded number of processes, idle ones ended after a minute. A crash is retried once; five in a minute make a pause of ten seconds; silence for 15 s (60 s in an export) counts as a hang and ends the process. The clips at work share 384 MB (`HELD_BYTES`), and no more is asked for ahead than is kept, so that a picture is developed once: 1.07 pictures for each one shown with nine 6K clips. Closing a project ends every process, and nothing begun for that project (an import, a monitor, a clip opened ahead of the playhead) starts one again (`Pool::until_ended`). The bridge's question to a release Splice has not heard of may stay unanswered: that costs a second, once per library. Several libraries are asked side by side, and one that does not answer holds up one that works for two seconds. On Windows a kill-on-close job object, on Linux the supervisor of the vendor programs and a parent-death signal see to it that nothing outlives Splice, even when it is killed. `splice-braw-standin` is a test-only library with the same tables (`publish = false`; `packaging/stage.py` refuses to ship it) that draws frame-numbered pictures and misbehaves on command. The library is looked for only where the user said, or in the vendor's documented install folders, by full path: never in the current folder or beside the media; on Windows its process looks for DLLs in the library's own folder and the system folder only. **Default look:** the frame is developed as Blackmagic Film Gen 5 in Wide Gamut Gen 5 and read through Splice's own `blackmagic-film5` input transform, so it looks right with nothing chosen; with an input LUT the log picture goes to the LUT. What only a real library can show is on the hand test list (`splice raw check` does it in one go).

**Develop.** Per sample: black level per CFA position, white − black span, white balance × exposure gains (2^(EV + BaselineExposure) × ISO/800), clamp; demosaic; highlight recovery; the camera → working-gamut matrix (ColorMatrix1/2 interpolated in mireds by CalibrationIlluminant, AsShotNeutral or Kelvin/tint, Bradford to D65, rows normalised so neutral stays neutral); the output curve through the reference's 65,536-entry table. **Demosaic: Malvar-He-Cutler (2004) 5×5 gradient-corrected filters at full resolution, bilinear on the two-pixel border; one 2×2 superpixel per output pixel at half, quarter and eighth** — the reference's own algorithms, so "at least as good" is "the same". On the GPU it is two fragment passes at full resolution (linearise into `R32Float`, then the 13-tap filter, highlights, matrix and curve) and one below it, in 32-bit float, into `Rgba16Uint` tagged full-range BT.709 R'G'B' (what the reference's developer hands its encoder). The CPU port in `splice-raw` matches `raw_bayer.decode_dng_frame` within 1 16-bit code on four sensor layouts × eight settings families × three scales (`splice-raw/tests/dng.rs`, run against the Python reference); the GPU matches the CPU port within 2 codes (`splice-render/tests/debayer.rs`, tolerance 4).

**Colour.** RAW develops before the colour chain: the developed frame is the clip's source, and its grade, LUTs and blend mode apply after it as for any source (flat, inside nests at either level, on multicam angles; `splice-engine/tests/raw.rs`). For the export's programme (`range_profiles`), a developed RAW source counts as tagged BT.709 SDR, as the reference counts the BT.709 intermediate it develops RAW into before choosing; a clip with no decoder counts as its attached proxy. So a `source` export of RAW is Rec. 709, a PQ master conforms it as SDR, and an HLG master refuses it.

**Nests and multicam.** A nested sequence draws its child plan through the same RAW path, with the child clip's settings, and a RAW multicam angle is an ordinary clip of the angle's media after the expansion; the nest cache key includes every RAW layer's settings, its sequence fingerprint (re-checked for the frame shown) and the debayer scale, so a nest drawn for the monitor at half resolution is never reused by the export, and a changed setting or repaired frame inside a nest shows at once.

**Sequences and caches.** Frame `n` of a sequence is at `n / rate` (FrameRate tag, else the media item's rate, else 24). Missing frame numbers hold the previous picture, so later frames keep their time against the sound, and every member's name, size and time is in the sequence's fingerprint — the two fixes of reference commit 00554de (on `fix/reference-sync-and-dng`, not yet on `dev`), which are this slice's conformance cases (`splice-raw` sequence tests, `splice-engine/tests/raw.rs`: a deleted frame holds, a repaired middle frame shows at once in the same engine). The developed frame's GPU cache key is the fingerprint, the settings and the debayer scale; each frame file is checked (one `stat`) before its cached picture is used, the folder before a source is reused.

**Source identity.** A sequence's fingerprint starts with the folder's real path and covers each member's name, size, modification time and the file system's own identity of it (device, inode and change time on Unix; volume serial number, 64-bit file index and change time on Windows, read from the open file); a vendor clip or ProRes RAW file is identified by its real path and the same stamp. A folder's stamp (on Windows opened with backup semantics) shows a missing frame copied back or a frame appended, and a stamp that cannot be read counts as changed. Two cards' same-named `shot.dng` of the same size and time are two sources (`splice-engine/tests/raw.rs`), and a clip repaired in place — its time kept — reopens: every decoded and developed cache (Bayer planes, vendor frames, ProRes RAW pictures, GPU frames, nests) is keyed on that identity.

**Untrusted files.** The reference's limits (256 MiB files read through one handle at most limit + 1 bytes, 16384-pixel sides, 64 Mpixel images and tiles, 1024 entries per IFD, 64 IFDs, each IFD read once — a next-IFD chain that loops ends there and the image already read is the frame, as in the reference — per-tag count caps, one million decoded values per file, strips ≤ rows, tiles ≤ the grid, every offset checked) and lossless JPEG streams bounded by their tile (a marker inside a scan is an error, never decoded as the zeros read past it). Truncations at every 37th byte and 800 seeded mutations of plain and lossless-JPEG DNGs, IFD loops, 100 000-pixel sides and million-value tags fail cleanly in `splice-raw/tests/dng.rs`; the reference's header-bomb, fuzz-repro and 1 028-mutation tests pass against `splice raw` (below).

#### Phase 3d conformance

The reference's RAW tests import `tests/raw_under_test.py`: with `SPLICE_RAW_DECODER=native`, `raw_bayer.decode_dng_frame`/`decode_dng_bytes` run `splice raw develop` (the GPU) and `parse_dng`/`parse_dng_bytes` run `splice raw meta`, so the ingest probe, the preview proxies and the reference's own developer all use Rust; with `SPLICE_RENDERER=native` exports are `splice export` (`renderer_under_test.py`, which now also passes the cancel event as Ctrl-C and resolves an attached proxy's `/media/` URL). `native/ci/conformance_raw.py` counts, per test, the native calls it made; a listed test that passes without calling Rust fails the job.

Results (2026-12-06, lavapipe; logs in the evidence folder, `native/raw/conformance`). The four RAW modules hold **52 tests**. With both switches on, **42 pass; 27 of those call the native command**, and **23** are in CI (`native/ci/conformance-raw.txt`, Linux and Windows; 7 are Unix-only: 6 drive mock decoders that are Python scripts run as programs, and `test_interchange_preserves_raw_paths_reel_tc_and_discloses_overrides`, whose FCP 7 XML part is the reference's own Python writer: on Windows it writes a drive as `file://localhost/C%3a/...` while the test expects `C:`, so the reference fails it there too; native `splice-interchange` writes the reference's forms, pinned in `splice-interchange/tests/media.rs`). The four passing-with-Rust tests left out: `test_a_sequence_with_a_missing_frame_number_says_so` (asserts the Python detector's pre-00554de count), `test_cancel_during_a_long_decode_stops_every_child_process` (the reference's own contract runner), `test_compressed_dng_routes_to_ffmpeg_and_unknown_compression_explains_itself` (mocks the Python parser), `test_1024_tags_of_a_million_doubles_sharing_one_blob_stay_small_and_fast` (measures a Python child's memory). **15 pass without reaching Rust** (decoder discovery and path validation, the server's endpoints, interchange and Resolve reports, the ProRes RAW chain on its `input_args` stand-in) and are not counted. **10 fail** (after merging nests and multicam, #46):

| Test | Why |
|---|---|
| `test_sequence_detection_preview_export_parity_and_frame_accuracy` | Preview (the reference's proxy) against native export: 2.72 codes on the clipped-red patch against a limit of 2. Two causes, measured on that patch. (1) About 1 code: FFmpeg's swscale converts 16-bit RGB to limited-range Y'CbCr with a gain of 65535/65280 (0.39 %; a grey of 26805/65535 becomes Y16 27117 where BT.709 gives 27027, with or without `accurate_rnd`), which every reference RAW picture passes through (the proxy writes the patch at Y8 208), plus the proxy's 8-bit rounding: converted exactly, the preview's red is 255.83 and the native export's (Y10 827) 254.82. (2) The rest: the test decodes both with FFmpeg's default 8-bit Y'CbCr → RGB conversion, which brings the 10-bit export down to 252 and the preview to 255 (3 codes on that pixel, 2.72 over the patch). Also, the native export's luma is 0.6 of a code below the exact value there (827 for 827.6), not explained yet. Not copied (an FFmpeg quirk, per the rule above); the tolerance is kept |
| `test_export_decodes_only_the_frames_the_cut_reads_and_stays_frame_accurate`, `test_h264_raw_export_is_not_conformed_twice`, `test_subclip_of_raw_media_exports_from_its_original_with_its_raw_settings`, `test_raw_clip_inside_a_nested_sequence_exports_with_its_raw_settings`, `test_raw_multicam_angle_exports_with_its_raw_settings` | Spy on the reference's `decode_to_intermediate`, which the native export does not have (it develops each frame as it is drawn); the nested and multicam exports themselves now run natively (RAW inside nests and as angles is tested in `splice-engine/tests/raw.rs`) |
| `test_dcraw_emu_develops_each_frame_of_a_compressed_dng_window` | Mocks the Python parser to call an uncompressed file compressed; the native parser reads the real file and develops it itself |
| `test_free_space_is_checked_before_tiff_staging_and_intermediates` | Its first assertion expects the refusal for a full-resolution 16-bit intermediate, which the native export never writes, and the free space is mocked in Python (`shutil.disk_usage`), which the native process cannot see. The native check the reference makes where native does write — before staging a vendor tool's TIFFs, with the reference's wording and margin — is tested in `splice-raw/tests/vendor_process.rs` |
| `test_settings_the_decoder_cannot_take_are_named_in_the_export_warnings` | Goes through the server's export job (`nested_prefix`), which `renderer_under_test` does not map |
| `test_key_masks_and_blend_composite_over_the_developed_frame` | Masks, keys and blend modes (phase 3, colour and effects) |

#### Phase 3d divergences

| Case | Reference | Native |
|---|---|---|
| Missing DNG frame numbers | `dev`: skipped (later frames play early); 00554de: previous picture held | Held (00554de); the export reports "missing frames N (previous picture held)" |
| Sequence fingerprint | `dev`: count, first and last file; 00554de: every member | Every member (00554de) |
| Linearisation table | Ignored for uncompressed DNG (FFmpeg applies it to lossless JPEG) | Applied to both |
| Lossless-JPEG DNG | FFmpeg's TIFF decoder, plane scaled to 16 bits | Own decoder on the file's levels: within 14 16-bit codes (0.05 of an 8-bit code) of the reference's route; the reference's own route-vs-builtin test allows 257 |
| A developed picture's Y'CbCr | swscale's 16-bit RGB conversion, 65535/65280 too bright (grey 422.3 written as 424 in 10 bits) in the proxy and the intermediate | BT.709 without that gain (grey 422; the clipped-red patch 827 for 827.6, 0.6 low, cause not found yet) |
| Opcode lists (defective pixels, lens corrections) | Not applied | Not applied; reported in `splice raw probe` (`opcodeListsIgnored`) |
| Preview | A proxy (H.264 4:2:0) developed at the debayer quality | The GPU develops the original at the debayer quality; no proxy |
| Export | Develops the cut's window into a 16-bit FFV1 intermediate first, after a free-space check | Develops each frame as it is drawn (full resolution), no intermediate, no free-space check |
| ProRes RAW demosaic | swscale's Bayer conversion, then the gains | The gains, then Malvar-He-Cutler (sharper edges; flat fields equal) |
| Vendor metadata at import | ffprobe, R3D header, `.RMD`, `.sidecar` | The engine reads the media record the reference's ingest wrote; `splice raw probe` reads DNG and the ARRIRAW header only (the app's ingest is `native/app-integrate`'s) |
| Vendor tool processes | `killpg`; stderr to a temporary file | Unix: its own process group, and on Linux the whole tree followed through `/proc/<pid>/task/*/children` (each parent stopped, and seen in the stopped state, before its children are read, a last pass over everything stopped, each process pinned with a pidfd, killed, and waited for up to 2 s; the tree is killed before the frame reader lets go of the pipe), so a helper that left the group or session is ended too — one orphaned before the cancel (a daemon's double fork) is not reachable this way; Windows: a job object that kills every process in it when closed (a descendant holding the output pipe cannot keep an export waiting); helper threads joined with a deadline; standard error drained into a 4 KiB tail; the staging folder measured while the tool runs and the tool stopped past its frames' size; the reference's free-space check before staging; a new private staging folder per decode. Windows decoders must be `.exe` programs (a `.bat`/`.cmd` would run through `cmd.exe`) |
| Saving decoder paths | `raw-decoders.json`, written by the server | Read (same file, same variables); writing it is the application's |
| A RAW multicam angle with no sound file | Refused: "… ends before this clip's out point" (its sound-only stand-in has no length; a quirk of the expansion, not a rule) | Exported: the angle's picture is the developed RAW, and an angle without sound is silence, as for any angle |
| Decoder path checks | `os.path.isabs` and `Path.parts` of the running system | Absolute per platform (Windows: a drive or UNC path, never `\x` or `C:x`); `..` refused as a parent component and between either separator; Windows device and verbatim forms (`\\?\`, `\\.\`, `\??\`, either slash) refused on every platform before anything else; interpreter names read with either separator; `canonicalize`'s verbatim answer on Windows turned back into the ordinary path |

#### Performance (UHD 630, Linux, Vulkan; 4096×2160 12-bit uncompressed sequence, 48 frames read from the page cache)

| | Full resolution | Half (the monitor's default) |
|---|---|---|
| Read (one file) | 7.4 ms | 6.2 ms |
| Unpack (one thread; each decode-ahead worker does this) | 9.9 ms | 7.0 ms |
| GPU debayer, upload included (`splice raw bench`) | 23.7 ms (83.5 ms in one pass before the split) | 9.1 ms |
| Engine playback into a 1920×1080 monitor (`splice bench --mode playback`), fresh release build, three runs at host load 12.7–14.5 on 20 threads | **24.3, 23.7, 16.0 fps**; mean 36.5–48.0 ms, p95 93–105 ms, 7 of 48 frames over the 41.7 ms slot each run | **46.1, 43.5, 28.4 fps**; mean 19.0–21.1 ms, p95 21–41 ms, 1–2 over the slot |

Decode-ahead keeps read and unpack off the frame (the engine's own decode time per frame is under 0.05 ms), so playback is GPU-bound and shares the iGPU and CPU with whatever else runs: on a loaded host half-resolution 4K 12-bit plays in real time (28–46 fps for a 24 fps sequence), full resolution averages about 24 fps without margin and drops to 16 under more load (the export always develops at full resolution). An earlier figure of 65.9 fps at half resolution was measured on a quieter host with its load not recorded; it was not reproduced (an independent review measured 36–46 fps on a fresh build) and is withdrawn. Not measured: reading from disk rather than the page cache, and the synthetic frames compress well on this file system.

#### Vendor SDKs: what linking them would need (researched 2026-12-06; not legal advice)

| SDK | How it is obtained | Linking it into Splice |
|---|---|---|
| Blackmagic RAW SDK | Free download after registration; Windows, Linux, macOS | The Developer License Agreement appears to allow redistributing the API libraries with an application (clause 1.3, "Permitted Use"); whether its headers may sit in a public repository is unconfirmed. C++ COM-style interfaces: hand-written Rust bindings. Needs the current agreement read in full. *Since 2026-12-26 Splice uses the library the user installed, through its own declarations, and ships nothing of it* |
| RED R3D SDK (also Nikon N-RAW since Nikon bought RED) | Click-through download; Windows, macOS, Linux | Libraries redistributable only unmodified, in a private folder, as part of your program, which must ship under an end-user licence with RED's required terms; source, samples and **headers may not be redistributed**. Hard to reconcile with an open repository: a separately distributed plug-in is the likely shape |
| ARRI Image SDK; ARRI Reference Tool (ART) and its command line, ART CMD | The SDK through the ARRI Partner Program (application); ART and ART CMD are published by ARRI with a command-line manual (arri.com, ARRI Reference Tool) | The SDK's partner terms were not established; ART CMD is what `art-cmd` drives today |
| Apple ProRes RAW | No SDK for Windows or Linux found | FFmpeg's `prores_raw` (LGPL, since FFmpeg 8.0) is what Splice uses |
| Canon Cinema RAW Light | Canon lists a Cinema RAW Movie SDK in its developer catalogue (developercommunity.usa.canon.com) | Its terms were not established; being listed does not by itself grant redistribution. Keep the bridge contract until they are read |
| Sony X-OCN | No third-party SDK found (RAW Viewer is a desktop app) | Keep the bridge contract |
| LibRaw | Open source, LGPL-2.1 or CDDL-1.0 | Linking dynamically is allowed under LGPL-2.1 (as with FFmpeg); it would replace `dcraw_emu` for compressed DNG and still RAW |

Sources: blackmagicdesign.com developer pages, red.com R3D SDK licence agreement, arri.com partner programme, ffmpeg.org (8.0 release, `prores_raw.c`), github.com/LibRaw. Nothing here was downloaded.

#### Not verified

No real camera file was run (none may be used in this public repository): CinemaDNG and lossless JPEG were tested on synthetic frames whose lossless JPEG FFmpeg's TIFF decoder reads identically; ProRes RAW on a Bayer `rawvideo` stand-in (NUT; Splice's minimal FFmpeg build has no NUT demuxer, so that engine test runs where FFmpeg has one); vendor tools on mock programs only, as the reference's. The Windows vendor-tool path (no process group) and Windows WARP results come from CI only.

### Phase 3a conformance: colour (2026-12-06)

Routed through `splice` the same way: `test_color_grade`, `test_effects_color_tags` and
`test_h264_color_conform` now import `render_to_file` from `tests/renderer_under_test.py` (they
imported the reference export directly), the adapter maps `colorSpace` to `--color-space` (it
was ignored as tuning), refuses `hdr` (HDR10 metadata) with `NotImplementedError`, and fills two
fields the editor always writes (a picture file's media `type: "video"` with `still`, where a
test wrote `"image"`, which the editor's validator refuses; `src: ""` for a generator).

The colour class (render tests whose point is a grade, LUT, HDR conversion, blend mode or
adjustment layer, in the modules below): **37 tests, 18 pass natively** with independent
expectations (review round 1, 2026-12-06). 17 are in `native/ci/conformance-picture.txt` (CI on Linux and Windows,
software GPUs), 9 of them in parity mode (each native render also matched against the reference export: mean difference per frame
at most 2 codes); the list has 58 entries in all, with `test_renderer_under_test` (the adapter's
own decisions, no render). The 18th, `test_sdr_program_in_hevc_main10_has_no_hdr10_metadata`,
checks HEVC Main 10 output and is not in CI, where ProRes stands in for HEVC: it passes against
the real VAAPI HEVC encoder on the UHD 630. Of the CI entries, five ask for H.264 and run as
ProRes on CI (`test_untagged_and_rec601_sources`, `test_graded_over_ungraded_untagged_stack`,
`test_hdr_animated_primaries_in_rec709_export`, `test_ordinary_tv_and_pc_ranges_and_internal_key_stripping`,
`test_hdr_mp4_tone_maps_and_sets_rec709_signaling`): their native H.264 output is verified only
on the UHD 630 with VAAPI, where all five pass without the stand-in. Logs: the evidence folder,
`native/colour/conf` (`ci-list-gpl81.log`: the CI list with CI's FFmpeg; `vaapi.log`).

**FFmpeg 8.1 and parity.** CI makes fixtures and runs the reference export with FFmpeg 8.1.3.
There the reference fails two of these tests' own expectations: every blend mode except normal
(`test_every_blend_mode_matches_the_shared_formula`: screen 148.9 for the formula's 176.5) and
a half-transparent still in an HDR master (446 for 318.5). With FFmpeg 8.0.1 the reference
passes both. Both run plain in CI (their expectations, the shared blend formula and BT.2408
codes, do not depend on the reference) and pass in parity with FFmpeg 8.0.

| Module | Colour tests | Pass | Not yet, and why |
|---|---:|---:|---|
| test_color_grade (render) | 6 | 6 | |
| test_h264_color_conform | 3 | 2 | `test_sdr_composite_stays_untagged_until_the_delivery_conform` inspects the reference's filter graph |
| test_effects, test_effects_regressions | 4 | 2 | `test_crop_masks_and_a_masked_adjustment_clip` needs masks (effects slice); `test_grade_and_effects_keep_sixteen_bits` writes TIFF |
| test_effects_color_tags | 4 | 0 | each has TIFF or PNG deliveries (image sequences not built); one needs masks. Their ProRes and H.264 subcases pass, except the masked ProRes and ProRes 4444 subcases of `test_a_graded_clips_crop_and_mask_still_cut_the_picture` (masks) |
| test_delivery | 6 | 5 | `test_hdr_master_title_matches_graphics_reference_white_and_red`: white and red titles land on the reference's codes, but its red-pixel count reads 4:2:2 chroma at glyph edges, where the native output filter and the title rasteriser differ (Phase 2 divergences); 0 pixels reach the threshold |
| test_delivery_hdr_timecode (HDR) | 8 | 3 | HDR10 metadata and light-level measurement (`report['lightLevels']`, mastering display): 3; burn-ins 1; AV1 1 |
| test_color_signaling | 5 | 0 | SDR program colour spaces (a BT.601, BT.2020 or P3 source exported in its own colour space) and image sequences are not built; the HDR tone-map test also writes DPX, PNG and EXR |
| test_disabled_render | 1 | 0 | its grade now renders; it fails on the disabled clip's sound (audio slice) |

Parity is not used where ProRes stands in for H.264 and the reference's lossy encode alone moves
a 64×36 frame by 2.4–2.6 codes (`test_hdr_animated_primaries_in_rec709_export`,
`test_hdr_mp4_tone_maps_and_sets_rec709_signaling`). `test_ordinary_tv_and_pc_ranges_and_internal_key_stripping`
only checks that the picture is bright enough, a weak check of range scaling.
`tests/test_lut.py` runs the reference's own filter builders, not a renderer; the native LUT
maths is covered by `splice-render` unit tests, `tests/colour.rs` (3D and 1D LUTs, custom
domains, partial intensity, against the CPU chain) and the parity tests above.

**Colour inside nested sequences and multicam clips** (merge with phase 3b). A nest's child
layers go through the same colour chain as top-level layers (the child is drawn with its own
clips: grades, grade keyframes, input and look LUTs, blend modes, adjustment layers); a multicam
clip's grade reaches the program through its angle clips, which carry the clip's colour. Each
layer's colour plan holds its own clip (angle clips are made by the planner and are not in the
project). The nest cache key covers every colour parameter that changes the nest's pixels: the
control values and keyframe mix at that frame, which controls are keyframed, each LUT's content
digest (shape, domain, samples; LUTs are embedded in the project, so a re-imported `.cube`
file with new samples changes the key), the intensity, the blend mode, adjustment layers, each
source's colour reading, and the programme (an HDR master draws its nests in PQ or HLG; the nest
frame is tagged so and passes through). Natively a graded, LUT'd, blended and adjusted sequence
draws the same nested as flat within a 16-bit step (`tests/colour.rs`), also in a PQ master. The
export's programme counts what nests and multicam clips draw, as the reference does: a multicam
clip as its angles' media, a nest as its intermediate would be tagged (the programme its own
contents get for the child frames it shows in the range, chosen recursively with the same
colour space; Rec. 709 for an SDR child; a child that cannot be one programme refuses the
export). So PQ inside a nest or as an angle stays a PQ master, HLG inside a nest an HLG master,
and a PQ clip beside an SDR nest is refused under `source`. On
the way: `Canvas::to_frame` rounds codes above black strictly up, so a graded white (exactly
1.0) comes back as 1.0, not one half-float step below.

### Phase 3b: nested sequences and multicam, picture and sound (2026-12-06)

What is built (details in `native/splice-engine/README.md`, "What it draws"):

| Feature | Where | How |
|---|---|---|
| Nested sequence as a clip | `splice-engine` `nest.rs`, `render.rs` | The child's own frame plan at the child frame the clip's source time picks (child rate, In point, speed, ramps, reverse); drawn at the child's size, turned into a 16-bit frame (`splice_render::Canvas::to_frame`) and placed like a source (fit, transform, crop, opacity, dips, dissolves, wipes). Four levels at most; cycles refused; child notices reported on the parent clip; drawn frames cached by plan fingerprint (`EngineOptions::nest_frames`); decode-ahead follows sources inside nests; the export checks a nest's own footage over its whole length |
| Multicam clip | `splice-model` `editorial.rs` (shared), engine and mixer | The reference's `_expand_editorial_clips`: angle on screen and angles heard as plain clips of the angles' media, cut to what each angle covers (offset, `in`, duration), keyframes sliced, retimed fades and dips advanced, transitions cut; the reference's refusals and messages |
| Angle switch | `splice-model` `edit/multicam.rs` | `switch_angle`: cut at the playhead (with linked sound, which follows the angle when the multicam's sound follows the picture) or switch the whole clip, `multicam.js` `switchAngle` |
| Multi-angle viewer | `splice-engine` `multicam.rs` | `multicam_at` + `Engine::render_multicam` (2×2 or 3×3 grid, live, active angle bordered); `PlaybackSession::render_multicam` decodes every angle ahead |
| Multicam sound | `splice-audio` `plan.rs` | The same expansion: `camera1`, `follow`, `fixed`, `all`, a clip's `multicamAudioAngle`; camera sound on sound track 64 as the reference; an angle without sound is silence; angle switches land on the sample the cut lands on (adjacent clips, one placement rule) |
| Subclip sound | `splice-audio` `plan.rs` | Clips of subclips play their root media from `in` + every generation's `subclipIn` (`editorial::subclip_root`); the picture already did |

Conformance (lavapipe, `splice` and `splice-audio` release builds; every test run on its own through wrappers that log which binaries it started; logs in the project's evidence folder, `native/multicam/conformance`, `count-summary.tsv`). The reference tests that render nested, multicam or subclip material run with `SPLICE_NATIVE_SOUND=1` (`tests/renderer_under_test.py`): `splice export` writes the picture, `splice-audio render` mixes the same project, and FFmpeg puts the mix in place of the export's silent track with the reference's encoders; an audio-only `wav` delivery is the mix itself. In `native/ci/conformance-picture.txt` they are the `sound:` entries.

| Module | Tests touching nests, multicam or subclips | Start Rust and pass | Do not start a native binary | Fail |
|---|---:|---:|---:|---:|
| test_multicam_nested | 18 | 11 | 7 | 0 |
| test_render_enabled | 1 | 1 | 0 | 0 |
| test_effects | 3 | 1 | 1 | 1 |
| **Total** | **22** | **13** | **8** | **1** |

- The 13 are in CI on Linux and Windows. The 8 that start no native binary test the reference's Premiere and Resolve writers, `_expand_editorial_clips` itself (`test_angle_window_advances_existing_effect_clocks`; the same expectations run in Rust as `editorial::tests::a_window_advances_the_clocks_and_slices_keyframes`) and the effects validator; they pass under the switch but count for nothing.
- `test_effects.EffectRenders.test_nested_sequences_apply_outer_effects_to_the_composite` fails on its outer mask (masks are the colour and effects slice); its nest itself renders.
- `test_effects_regressions.ExportRefusals.test_refusals_match_the_editor` (stabilizing a multicam clip) now gets the model's message as the reference words it (the harness unwraps the command's `invalid: <message> [<code>]`); it still fails on a mask-keyframe message, which is the effects slice's.
- `test_render_enabled.test_disabled_clips_inside_nested_material` counts calls to the reference's `_render_prepared` to show a disabled nest is not rendered; that count is now reference-only (the native engine has no intermediate renders and never plans a disabled clip), as the audio slice did for its chunker count. Its picture and sound checks run on both.
- Nothing else in the CI list regressed: 35 plain, 5 parity and 13 `sound:` entries pass locally.

Divergences and changes found on the way:

- **No intermediate.** The reference renders each nest into a ProRes or H.264 file (FFV1 for deep deliveries) and decodes it again; the engine draws the child into a 16-bit frame, so a nest costs no generation loss. Natively a plainly cut nest draws exactly the values its clips draw flat (asserted to the 16-bit float in `tests/nest_multicam.rs`); the reference's own nest-versus-flat tests pass on both.
- **Super-white and below-black survive a nest** (to −7 % and +109 %, the 16-bit limited scale) as they do drawn flat; the reference's intermediate keeps what its codec keeps.
- **The nest cache** keys a drawn nest frame on its whole resolved plan: every layer, source time, transform and transition, nests inside, size and rate, blending, background, and for each source the file it resolves to with its whole media item. Two nests with the same ids for different files, or a relink that keeps the ids, draw their own files (review of the first revision: the key held ids only and served one child's frames for another's). A cached frame replays its draw-time notices (an offline file) on every frame that reuses it. With colour (phase 3a) the plan also carries each layer's grade, keyframe mix, LUT content digests, blend mode and adjustment layers, and the key the programme (Rec. 709, PQ or HLG).
- **A nest past its end holds its last frame**; the export refuses a clip reading more than 50 ms past the nest's length (its media duration or last clip, whichever is later), as for files.
- **Refused on opening.** The model refuses a fifth level of nesting and a sequence inside itself when a project opens, even in a nest no enabled clip uses; the reference refuses only nests it renders. Same messages' meaning ("more than four levels", "Circular nested sequence reference"); the engine keeps its own checks with the reference's exact words for projects made in code.
- **Retimed dips without a dip transition** (`pictureDip` alone, as cuts, trims, multicam windows and the Premiere importer leave them) were ignored by the phase 2 engine; they now apply, as in the reference.
- **Signal blending skips an identity.** On the gamma-encoded signal (`BlendSpace::Signal`, the default), a BT.709 layer already in the target's primaries is no longer linearised and encoded again (two `pow`s that are the identity in exact arithmetic). The old pair moved values by about one 16-bit float step in general and by up to four near the BT.709 curve's knee (about 0.081, where the shader's piecewise thresholds are rounded): input 0.08111572265625 came back as 0.08087158203125 (a formula check, not a GPU measurement). Every engine, render and conformance test passes unchanged.
- **Sound of an angle with no sound stream** is silence, as the reference's optional angle sound; the mixer already silences any clip whose file has no sound, which the reference refuses for ordinary clips (unchanged, phase 4).
- **Viewer decode-ahead** covers file angles; an angle that is itself a nested sequence is drawn but its sources are not decoded ahead, and angles reading one file at different times share one decode-ahead worker.
- **Viewer look**: grid, gaps and border widths from `multicam.css` at a 540-line monitor, scaled; the 14 % white border is drawn as its colour over the tile; labels are the application's to draw (`GridTile::name`, `rect`).

Performance, multi-angle viewer plus program monitor (`splice-engine` example `multicam_grid`, 1920×1080 monitor targets, playback paced at the sequence rate through `PlaybackSession`, GPU waited each frame; Intel UHD 630, Mesa 26.0.8 ANV; host load average 4–7 on 20 threads; JSON in the evidence folder's `perf`):

| 4 angles | ms per displayed frame (mean / p95) | Budget | Late frames |
|---|---:|---:|---:|
| H.264 1080p 23.976 | 15.6 / 16.6 | 41.7 | 0 of 96 |
| ProRes 422 HQ 1080p 59.94 | 17.5 / 18.0 | 16.7 | 138 of 140 |

H.264 plays live with room to spare; four ProRes 422 HQ 1080p59.94 angles miss real time by about 5 % on this iGPU: decoding is off the render thread, and the time is uploads (about 6.8 ms for the grid's four 10-bit 4:2:2 frames) and composites. Without decode-ahead (stepping), the same sets take 15.3 and 22.6 ms. lavapipe (CPU): 32 ms per frame for the H.264 set, unpaced.

### Phase 3c: effects (2026-12-06)

What the reference renders as clip effects is crop, masks, chroma key, blend modes, stabilisation
and speed ramps (`effects_engine.py`, `effects.js`); it has no blur, sharpen, glow, noise,
vignette or distortion filters, and `premiere_effects.py` brings in only Lumetri, motion,
opacity, volume and text, which earlier phases draw. Crop, blend modes and ramps were drawn
before; this phase draws the rest (details in `native/splice-engine/README.md`, "Effects").

| Feature | Where | How |
|---|---|---|
| Masks | `splice-render` `fx`, `splice-engine` `effects.rs` | Rectangle, ellipse, polygon (3–16 corners, straight edges: the reference has no bezier masks); feather, expansion, opacity, invert; up to 8, added as `1 − Π(1 − coverage)`; `mask.N.*` keyframes with the reference's mask numbering, evaluated as the export does (`linear_knots`: eased segments sampled at the frame grid from each segment's start, every knot clamped to the property's bounds, so an overshooting bezier rotation holds at 360°); in the picture's own coordinates, after the crop, in the layer's pass |
| Chroma key | the same | Similarity, smoothness, spill suppression, choke, matte feather, invert; on the sampled Cb/Cr in the reference's units, the key colour through the source's matrix; despilled chroma before the grade |
| Matte view | `Engine::set_matte_view` | The layer's alpha as opaque grey over the whole picture (what a crop removes is black, not the track below), monitor only (`effects-ui.js`); the nest cache keys monitor-only drawing apart from the export's, and the export never reuses a cached stabilised nest |
| Adjustment-clip windows | `Compositor::adjust_in` | Crop and masks in frame coordinates scale the grade's mix (`adjustment_alpha`) |
| Stabilisation | `splice-engine` `stabilize.rs`, `splice stabilize` | Splice's own analysis (below), kept per analysis id under the media root's `.effects/stabilize` with the identity of the file it was made from (real path, size, modification time, and the file system's identity of the file with its change time: device, inode and ctime on Unix; volume serial number, 64-bit file index and `ChangeTime` on Windows, camera RAW's `splice_raw::sequence::stamp`; a stamp that cannot be read counts as a changed file) and its range; drawn only for a clip whose file is that file (the disk record and the engine's cache both check the file the clip resolves to: a relinked clip is refused on export and shown as shot on the monitor, a file replaced at its path is analysed again or refused); a damaged record (no frames, mismatched lengths) counts as missing; a per-frame transform drawn in the layer's pass; background jobs with progress and cancel for the app, every waiter seeing the same outcome |
| Nests, multicam | unchanged paths | Effects inside a nest draw as flat; the nest cache key holds every effect value at the frame, whether each analysis was ready and each source file's stamp; a multicam clip's effects reach its angle clips |
| Files changed on disk | `splice-engine` `render.rs`, `playback.rs` | An open source is re-stamped once per engine frame (one stamp per file however many layers, nests or playback workers read it): a file overwritten in place (even with its size and time put back), or whose stamp cannot be read, is opened again, its playback worker restarted, its decoder closed rather than pooled, its index forgotten, and its decoded, prefetched and uploaded frames dropped, so a long-lived engine draws the new pictures in a still frame and during playback; a nest reading a file whose stamp cannot be read is not cached |

**Stabilisation is not libvidstab.** The reference analyses with libvidstab (`vidstabdetect`, then
`vidstabtransform` into an intermediate file). libvidstab is GPL and Splice's FFmpeg build is
LGPL, so the engine has its own analysis with the reference's settings and contract:

- Each frame's luma (pictures under 480 pixels across enlarged twice, over 960 reduced) is
  matched with the previous one: the whole-pixel shift coarse to fine over a fixed central region,
  then a 14 × 9 grid of blocks around it. A block whose match is unique in both directions votes
  with its motion; a block on a straight edge (a vertical bar) votes only across the edge. The
  motion most blocks agree with within a pixel is the camera's (objects moving on their own lose
  the vote), refitted as translation plus rotation about the centre to the blocks that agree.
- A second measurement compares every frame with the first analysed frame (vidstab's tripod pass),
  started from where the steps put it, from the frame before, and from scratch; the best-supported
  start wins. Tripod mode uses it, so errors do not add up along the clip.
- The transform: the summed path smoothed with a Gaussian over `smoothing` frames each side (σ =
  smoothing / 2), or held at the first frame (tripod); the correction's shift limited to
  `maxShift`; zoom `autoZoom` 1: one zoom, the 90th percentile of what the frames need to show no
  black (vidstab's static zoom also lets the strongest movements show borders), 2: each frame's
  own need (largest in its neighbourhood, smoothed), 0: none; `zoom` as vidstab applies it,
  percent added to the automatic zoom's and the source read at 1 − zoom/100 of its size about the
  centre (+50 % magnifies twice: a stationary stripe at 180–195 shows at 200–231, as the
  reference renders it; at −50 % at 173–183 against the reference's 174–183, a quarter-pixel edge
  under vidstab's bicubic); black outside. Settings are quantised as the reference passes them to
  vidstab (whole frames and pixels, zoom to 0.001 %), so one settings key is one transform.
- No intermediate file: every stabilised frame is the plain clip's frame at that time (the
  reference needed its frame-exactness fixes for variable frame rate, long-GOP MPEG-TS and MXF;
  here they follow from drawing the source frame the plain clip shows). Bilinear resampling, the
  engine's one resample, where vidstab uses bicubic.
- On the reference's test (`test_stabilization_reduces_shake_and_honours_the_trim`, its own
  measure, pixels per frame at 160 across): shake 9.84 becomes 2.49 smoothed (30 frames) and
  2.49 tripod; the reference's vidstab gives 9.86, 4.57 and 5.98. On a still pattern shaken at
  random (`splice-engine/tests/effects.rs`): 20.9 becomes 0.05 and 0.00 on lavapipe, 0.00 and 0.00
  on the UHD 630.
- Speed: about 100 ms per frame for a 320 × 192 clip (analysed at twice its size) and 207 ms per
  frame for UHD ProRes 422 HQ (decode included; analysed at 960 across), on one CPU thread: an
  analysis is several times slower than real time, as vidstab's is. It runs in the background
  (`Stabilizer`), once per range.
- **Known limit**: a large textured object moving on its own across most of a small picture can
  win the vote. testsrc2's diagonal band scrolls 6 pixels a frame; from 0.4 s into a 320 × 192
  crop of it the steps follow the band in y for about 16 frames, and tripod mode then follows it
  too (shake 21.4 plain, 2.9 smoothed, 18.5 tripod); from 1.0 s, the reference test's range,
  every step is right. At 160 × 96 the band dominates more often.
- A transform that leaves less than half of a frame showing the source (its exact area: the
  source rectangle taken through the transform and clipped to the picture) is reported on that
  frame ("moves this clip's picture mostly out of the frame"), on the monitor and in the export
  (`a_frame_moved_mostly_out_of_the_picture_is_reported`: 159 of 320 columns is reported).
- **Known limits of the estimation** (the estimation is the code of phase 3c; stricter rules for
  still pictures, a step limit and a whole-picture fit robust to changes of light were tried in
  PR #55 and removed, because on ordinary shots some came out worse: a person walking past a
  locked-off camera moved the picture by hundreds of pixels in tripod mode, and slow pans over
  grainy walls were stored as no motion). A still picture with little texture (a lone stripe, a
  ramp, a sky) or whose light changes can read as motion, and an object crossing a plain wall is
  followed; vidstab does better on those (its tripod pass holds a box on a plain wall for a while
  and then lets go, and its picture stays on screen). Tested against regressions:
  `a_person_walking_past_a_locked_off_camera_is_not_motion` (the review's plaster wall and
  person; tripod within 1 px) and `a_slow_pan_over_grainy_plaster_is_measured` (a quarter pixel
  a frame, every tripod position within 1 px).
- Reference projects: an analysis made by the reference (its `analysis.json`, the file and range)
  is analysed again natively from that range the first time it is drawn (the export waits; the
  monitor shows the clip as shot with a notice meanwhile) and kept beside it. Its `.trf` files are
  not read.

Divergences (each intended):

| Case | Reference | Native engine |
|---|---|---|
| Key on 4:2:0 / 4:2:2 sources | keys the chroma after swscale's upsampling (bicubic) | keys the bilinear-interpolated chroma at the layer's sample position; interiors match to the code, matte edges differ (the key test's frames differ from the reference by 2.27 codes on average, over the parity limit, so it runs plain) |
| Key on full-range chroma | keys the stored codes as video-range codes / 255 | keys the chroma value (normalised by its range), so a full-range and a limited-range copy of a picture key alike |
| Key on R'G'B' pictures | swscale converts to Y'CbCr with BT.601, the key colour with the source matrix rule | the same matrix rule (BT.601 unless the media says BT.709) applied in the shader |
| Key on a nested sequence | keys the nest's intermediate (Y'CbCr, BT.709) | keys the nest's frame with BT.709, its straight colour (the frame is premultiplied) |
| Mask and key maths | FFmpeg `geq` in double precision on the fitted picture | the same formulas in f32 per output pixel at the picture's coordinates (GPU against the CPU formulas within f16 precision, `splice-render/tests/fx.rs`) |
| Stabilisation | libvidstab, rendered into an FFV1 intermediate, bicubic | Splice's analysis and transform (above), no intermediate, bilinear |
| A premultiplied source with a soft crop or wipe edge | – | its colour is divided by its own alpha (before this phase it was divided by the edge's coverage too, which brightened a nest's soft-cropped edge) |
| Refusal wording | the export raises the validator's message | the model refuses on opening, with the editor's wording around it ("This project file has invalid effects: ..."); the test adapter unwraps it |

Conformance (lavapipe, release `splice` and `splice-audio`; every test run on its own through a
wrapper that logs each native call; logs in the project's evidence folder, `native/effects/conf`:
`modules/summary.tsv` for the three modules, `full1/summary.tsv` for the whole CI list,
`final2/summary.tsv` for the new entries with the final build). The three effects modules
(`test_effects`, `test_effects_regressions`, `test_effects_color_tags`; camera RAW's
`test_effects_raw` is the RAW slice's):

| | Tests | Start Rust and pass | Start Rust, fail | Start no native binary, pass | Start no native binary, fail |
|---|---:|---:|---:|---:|---:|
| test_effects | 19 | 9 | 0 | 9 | 1 |
| test_effects_regressions | 19 | 13 | 0 | 4 | 2 |
| test_effects_color_tags | 5 | 0 | 3 | 1 | 1 |
| **Total** | **43** | **22** | **3** | **14** | **4** |

- Of the 22, 15 are new to this phase (masks, keys, refusal wording, stabilisation, the stabilised
  clip's sound, and a ramp's sound in `sound:` mode); 7 passed before (ramps, blend modes, disabled
  clips, opacity, a multicam crop). All 22 are in `native/ci/conformance-picture.txt` (Linux and
  Windows, software GPUs): 4 of the new ones in parity with the reference export, 3 with the sound
  mixed by `splice-audio`. The chroma-key test and the nested one run plain (divergence above; the
  reference renders a nest's intermediate through the switched module, which parity cannot run).
- The 3 that start Rust and fail do so on their TIFF image-sequence subcases (not built yet); every
  ProRes subcase in them passes, the masked ones included. Their H.264 subcases pass as run here,
  which is ProRes HQ written in their place by the stand-in (`SPLICE_NATIVE_H264=prores_hq`, as
  on CI): no real H.264 output of these tests was checked. The PNG test fails before any native
  call.
- The 14 that start no native binary test the reference's shared maths, validator, interchange
  disclosure, stabilize server routes and analysis jobs, and its own stabilised render.
- The 4 that start none and fail: the render queue (`test_render_queue_deliveries_carry_effects`:
  its job runner starts a process that re-imports the test runner, which conformance.py cannot be,
  and the child would run the reference anyway, as `test_delivery_formats` does), a 16-bit TIFF
  delivery and a PNG one (image sequences, refused before a native call), and
  `test_renders_leave_no_partial_files_and_may_run_together` (the reference's stabilised renders
  with its private nest arguments).
- The stabilisation tests make their analysis with the reference's analyser (vidstab); they skip
  where FFmpeg has no libvidstab. Natively the range it names is analysed again.
- The whole CI list (86 entries: 52 plain, 18 parity, 16 `sound:`) passes locally.

Performance on the Intel UHD 630 (Mesa 26.0.8 ANV; `splice bench`, 1920 × 1080 monitor target,
GPU waited each frame, 90 frames; host load average 6–10; JSON in the evidence folder's
`native/effects/perf`): a UHD ProRes 422 HQ 29.97 layer of green screen with a moving subject,
with an eight-corner polygon mask (feather 10 %, rotated) and the chroma key (spill, choke, matte
feather). The reference has no blur, so none is measured.

| ms per frame, mean of three runs (mean of each run's mean) | Plain | Mask + key |
|---|---:|---:|
| Stepping (`--mode seek`, the clip at speed 0) | 15.1 | 16.3 |
| Playback (decode ahead) | 14.1 | 14.5 |

The effects add about 1–2 ms a frame; playback stays inside the 33.4 ms slot (2 late frames of 85
with effects, the first after start). Before the shader read its parameters in place, the same
frame took 2.6 s on this driver (a WGSL function that returned the whole effects block by value).

## Phases

| Phase | Delivers | Proves |
|---|---|---|
| 0. Foundations | Toolchain and CI; a player that decodes ProRes, HEVC 10-bit, DNxHR and H.264 4:2:2 through `splice-media` into a `wgpu` window with sound; the toolkit spike | Proxy-free playback is real on both systems; which toolkit |
| 1. Model | `splice-model`: format, rational time, validation, edit operations, undo; opens reference projects | The 57 malformed-edit cases and the edit fuzzer pass |
| 2. Picture | Cuts, transforms, opacity, transitions, titles, speed; export to ProRes and H.264 through `splice-cli` | Frame-exact render tests pass |
| 3. Colour and effects | Grade, LUTs, HDR, masks, keys, blend modes, ramps, stabilization, multicam, nesting, RAW | Colour and effects tests pass within tolerance |
| 4. Sound | Mix, dynamics, loudness, sync, 5.1 monitoring, stems | Loudness and sample-exact audio tests pass |
| 5. Application | Timeline, monitors, inspector, bins, markers, trim mode, export and turnover dialogs | An editor can cut a short end to end. Starts once phase 1 and the toolkit decision are done, alongside 2–4 |
| 6. Interchange | Rust ports of every format. Until then the application calls the existing Python interchange as a bundled helper, not a server | Round-trip and corpus tests pass |
| 7. Release | Installers for Windows and Linux, signing, licence files | Each package installs, opens a project, exports and uninstalls on a clean machine in CI |

Phase 7 status (2026-12-07): the Windows installer (Inno Setup; per-user or all users, Start menu, `.splice` file type, in-place upgrades, an uninstaller that keeps settings, recovery files and projects, a static MSVC runtime, the LGPL FFmpeg DLLs beside the programs) and the Linux `.deb` and tarball (built on Debian 12; private FFmpeg under `$ORIGIN/lib`; desktop file, icons, MIME type), each with the Rust crates' licence texts (cargo-about under `deny.toml`'s allow list), FFmpeg's notices and full source, and the fonts' licences. Help → About shows the version, build, FFmpeg libraries and the settings and recovery folders; Help → Licences shows the files. `.github/workflows/native-release.yml` builds both, installs and uses each on a clean machine, and on a version tag cut from dev makes the release (a pre-release version, such as 0.2.0-alpha.1, is published as a pre-release, unsigned; `native/packaging/publish-release.sh`). Signing is wired to secrets and skipped without them. The native editor is licensed under the Apache License 2.0 (the repository's `LICENSE` and `NOTICE`, both in every package). See `native/packaging/README.md`.

Phase 3c status (2026-12-06): effects in `splice-render` (`fx`) and `splice-engine` (`effects.rs`, `stabilize.rs`): masks (every shape, feather, expansion, opacity, invert, keyframes, on adjustment clips), the chroma key with every control, the monitor's matte view, and stabilisation (Splice's own analysis, cached on disk, background jobs with progress and cancel); in nests and multicam angles too. Not built: image-sequence deliveries. Results: "Phase 3c" above.

Phase 3b status (2026-12-06): nested sequences, multicam clips (picture, sound, angle switching, the multi-angle viewer) and subclip sound; see "Phase 3b" above.

Phase 2 status (2026-12-06): `splice-engine` (one render graph for the monitor and the export: cuts, track stacking, enable/disable, source In/Out, fit, scale, rotation, position, crop, opacity, keyframes, cross dissolves, dips, wipes, titles, constant speed, reverse, ramps and freezes, sequence size and rate), the export encoders in `splice-media` (ProRes, DNxHR, FFV1, hardware H.264/HEVC; MOV, MP4, MXF, MKV) and the `splice` command (`splice-cli`). Results, performance and what is not rendered yet: "Phase 2 conformance" above, `native/README.md` and `native/splice-engine/README.md`.

Phase 3d status (2026-12-06): camera RAW (above, "Phase 3d").

Phase 3a status (2026-12-06): colour in `splice-render` and `splice-engine`: the grade (every control, keyframes), input and look LUTs, adjustment layers, blend modes, HDR tone mapping, HDR masters (PQ, HLG; SDR conformed to PQ) and their refusals, GPU scopes for the app. Not built: SDR program colour spaces, HDR10 metadata, HDR on the monitor. Results: "Phase 3a conformance" above.

Phases 0 to 4 are well defined because the tests say what is right. Phase 5 is the long one. Reaching what the reference app does today is months of work.

## Not in this plan

- macOS (the design keeps it possible: `wgpu` has a Metal backend and FFmpeg has VideoToolbox).
- Plug-in hosting (CLAP, VST3, OpenFX) and SDI output through a capture card. The audio and video output layers are designed so these can be added.
- New editing features beyond the reference app, until the native app matches it.

## Risks

- **Interface toolkit maturity.** The spike exists to find the problems before committing.
- **HDR on Linux.** Wayland colour management is recent and uneven across desktops. Windows HDR is the first target.
- **Copy-free hardware frames** use low-level `wgpu` interfaces that change between versions. A copying path is always kept as the fallback.
- **Testing on real GPUs** needs hardware that hosted CI does not have.
- **A recent open-source Rust editor, FilmCraft** (egui and `wgpu`, Apache/MIT), overlaps this plan. Phase 0 includes reading its decode and compositor design to see what can be learned or reused.
