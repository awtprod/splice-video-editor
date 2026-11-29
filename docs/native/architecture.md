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
| `splice-cli` | Headless: validate, render, probe, convert. Used by tests and CI | `server.py` as a test surface |
| `splice-app` | The application: timeline, monitors, inspector, bins, panels | `workspace.js` and every other UI file |

Key design choices:

- **One renderer.** The monitor and the export call the same `splice-render` graph. Export is the monitor's frames at full resolution, sent to an encoder. Preview-versus-export parity stops being something to test for.
- **Rational time.** The project stores time as exact fractions, not floating-point seconds. Projects from the Electron app are converted on open, and the format gets a version number (it has none today).
- **GPU through `wgpu`** (currently 30.x): Direct3D 12 on Windows, Vulkan on Linux. Version 30 added HDR surface colour spaces and importing decoded frames from Direct3D and DMA-BUF without a copy.
- **Decode through FFmpeg's libraries, linked in-process.** Hardware decode by D3D11VA/D3D12VA on Windows and VAAPI, Vulkan Video or NVDEC on Linux. ProRes and DNxHR have no hardware decoders on these systems; they are decoded on the CPU, across threads, and uploaded.
- **Audio through `cpal`** (WASAPI and ASIO on Windows; ALSA, PipeWire and JACK on Linux), `rubato` for resampling, `ebur128` for loudness. The time-stretch and dynamics are ports of the algorithms the reference app already verified.
- **Vendor RAW** (Blackmagic, RED, ARRI) links the vendors' SDKs directly where their licences allow, replacing the command-line tools.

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

## FFmpeg and licensing (*open*)

Linking FFmpeg changes the licence question that is already open for Splice.

- **Option A (default in this plan):** link an **LGPL** build of FFmpeg's libraries dynamically. That covers all decoding, ProRes, DNxHR, and hardware H.264/HEVC/AV1 encoders. Software x264 and x265, which are GPL, stay in a separate `ffmpeg` program that Splice pipes frames to, as today. Splice's own licence stays the owner's free choice.
- **Option B:** link a GPL build. Simpler, but Splice must then be released under the GPL.

Option A's obligations: ship the FFmpeg libraries as replaceable files, their source and build configuration, and credit FFmpeg in the application.

## Conformance: how we know it is right

1. **Engine tests reuse the reference suite.** The render tests are changed to call "the renderer under test". Set to the Python renderer they run as today; set to `splice-cli` they test the native engine against the same expectations.
2. **Tolerances are stated per test.** Frame identity and sample placement stay exact. Colour is compared against the reference export within 2 codes at 8 bits. Where the reference depends on an FFmpeg quirk, the native engine does the correct thing and the test records the difference.
3. **Logic tests become fixtures.** Interchange, Premiere and Resolve tests are exported as input and expected-output files that both implementations must satisfy.
4. **Interface tests** render off-screen on software GPUs (WARP on Windows, lavapipe on Linux) with scripted input, plus the edit-operation fuzzer run directly against `splice-model`.
5. **CI** builds and tests on Windows and Linux for every pull request. Hardware decode and HDR output cannot be tested on hosted runners; they need a machine with a GPU.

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
| 7. Release | Installers for Windows and Linux, signing, licence files | |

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
