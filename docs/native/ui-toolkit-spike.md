# Interface toolkit spike: egui and GPUI

Status: **spike done** (2026-11-29). It settles the open "Interface toolkit" decision in [architecture.md](architecture.md); the decision itself stays the owner's.

**Recommendation: egui** (0.37, with `egui_dock` for docking). Reasons, risks and what would change it are [at the end](#recommendation).

## What was built

The same small editor shell twice, as two standalone cargo workspaces, plus a shared crate:

| Path | What |
|---|---|
| `native/spikes/ui-common/` | Toolkit-neutral: a seeded timeline (24 tracks, 12 video and 12 audio, linked A/V, trims, markers), all editing (click and rubber-band selection, drag-move and trim with snapping, undo), viewport maths, the keymap, the benchmark driver, process metrics, and the `wgpu` test pattern |
| `native/spikes/ui-egui/` | egui 0.37.0, eframe on `wgpu` 30, `egui_dock` 0.22.0 |
| `native/spikes/ui-gpui/` | GPUI from `gpui-pre` 0.3.14 (a snapshot of Zed at `f126950`), `gpui-component` 0.11.0 |
| `native/spikes/bench/` | The benchmark script, and `merge.py` that adds GPUI's own frame timings to its results |
| `.github/workflows/native-ui-spike.yml` | Builds both on `windows-latest` and `ubuntu-latest`, runs the tests, replays the benchmark on WARP or lavapipe, uploads results and executables |

The editing logic lives once in `ui-common`, so the code each spike adds is what the toolkit costs: drawing, layout, input plumbing and widgets. Each spike has:

1. **Timeline**: N clips (2,000 / 10,000 / 50,000) with name, colour label, trim handles and a fake thumbnail strip (video) or waveform (audio); ruler with timecode, markers, playhead; Ctrl+wheel zoom around the cursor, wheel and Shift+wheel scroll, middle-drag pan, a scrollbar; click, Shift/Ctrl-click and rubber-band selection; drag-move and trim with snapping (to the playhead, markers and clip edges) and undo. Only clips in view are drawn (binary search per track).
2. **Viewer**: an animated 3840×2160 `Rgba16Float` test pattern from its own `wgpu` render pass, playing at 59.94 fps.
3. **Docked panels**: bin (5,000 rows, virtualised, with search), viewer, inspector (sliders, number fields, colour picker, dropdown), notes, keymap, timeline. Resizable, tabbed, movable; the layout is saved and restored.
4. **Text**: a rename field and a multi-line note. Shortcuts are off while a text field has focus.
5. **Keymap**: a text file of `action = keys`, with chords (`ctrl+k ctrl+v`), remappable in the app. Bindings match the key the layout produces, so Ctrl+Z is the key labelled Z on QWERTY and AZERTY; on non-Latin layouts (Russian, Greek) they fall back to the physical key. Unit-tested in `ui-common`.
6. **Second window**: a detached viewer (Ctrl+K Ctrl+V, the Detach button or `--detach-viewer`). In egui it samples the same texture through the same renderer; in GPUI the second window has its own atlas, so each frame is uploaded again there.
7. **Benchmark mode**: `--bench <script> --out results.json [--clips N] [--size WxH]`.

### Screenshots

Software-rendered (Xvfb, lavapipe), default layout, 10,000 clips.

| | egui | GPUI |
|---|---|---|
| 1440×900 | ![egui at 1440×900](img/ui-spike-egui-1440x900.png) | ![GPUI at 1440×900](img/ui-spike-gpui-1440x900.png) |
| 1024×640 | ![egui at 1024×640](img/ui-spike-egui-1024x640.png) | ![GPUI at 1024×640](img/ui-spike-gpui-1024x640.png) |

GPUI's viewer image is cropped at the bottom at 1024×640: `img` with `object_fit(Contain)` inside a flex child overflowed and was not chased. The viewer colours differ because the egui path samples the float texture as-is, while the GPUI readback encodes it to sRGB on the way to 8 bits; a real viewer applies its own display transform in both.

## Versions and sources (checked 2026-11-29)

- **egui**: 0.37.0 (2026-10-15) on `wgpu` 30. `egui_dock` 0.22.0 (2026-11-20), `egui_tiles` 0.18.0 (2026-10-19). The 2026-11-29 research was right.
- **GPUI**: the crates.io `gpui` 0.2.2 is from **2025-10-22** and renders through `blade-graphics` on Linux; it is not what Zed ships. In Zed's repository today GPUI is split into `gpui`, `gpui_platform`, `gpui_linux`, `gpui_windows`, `gpui_wgpu` and more, and Zed pins `wgpu` to a git revision of 30.0. **It renders through `wgpu` on Linux only. On Windows it has its own Direct3D 11 renderer** (`gpui_windows`), not `wgpu`. The research note "now renders through wgpu" needs that qualification.
- **Which GPUI source**: not crates.io `gpui` 0.2.2 (13 months old, different renderer, different API). The real choice is between a pinned Zed git revision and the `gpui-pre-*` crates, which longbridge (the `gpui-component` maintainers) publish weekly as unmodified snapshots of a Zed commit. The spike uses `gpui-pre` =0.3.14 because `gpui-component` 0.11 is built against exactly that snapshot, and because a Zed git dependency makes every build clone a repository of about 550 MB. For a product, a pinned Zed revision is the honest dependency (first-party, auditable); `gpui-pre` is a convenience run by a third party, which is a supply-chain point to weigh.

## Method

- **Host**: one Linux machine (20 threads, Intel UHD 630 and GTX 1080; the GTX was not used), shared with other build jobs; load average 7 to 27 during the runs, so every 10,000-clip configuration was run three times and the tables show medians.
- **Software GPU**: lavapipe (Mesa 26.0.8, LLVM 21) under Xvfb (X11), and under weston 14 as a Wayland compositor. **These are software-rendered numbers**: the GPU's work runs on the CPU, which also inflates "CPU" figures.
- **Real GPU**: the Intel UHD 630 through Mesa's Vulkan driver. It cannot present under Xvfb (no DRI3), so the hardware runs use Wayland: weston (x11 backend, GL renderer) nested in Xvfb, with the spike as a Wayland client rendering on the Intel GPU. The compositor itself composites in software. Frames are paced by the compositor at 60 Hz.
- **Wayland note**: weston's headless backend offers no `wl_seat`. **GPUI panics at startup without one** (`Wayland compositor does not provide wl_seat`); egui runs. Both toolkits were therefore run on the nested weston, which has a seat.
- **Script** (`native/spikes/bench/default.json`), replayed identically in both: warm-up; 3 s idle; zoom sweep (Ctrl+wheel in and out to the limits around a moving cursor); fast scroll; drag a clip across the timeline; rubber-band until 500 clips are selected; type 240 frames of text (with J, K, L and spaces) into the note while the viewer plays; 4 s of playback; 3 s idle. Each interactive step starts from the same view. Input goes through each toolkit's own input path: egui's raw input, GPUI's `Window::dispatch_event` (and, for committed text, the focused element's input handler, as the platform layer does).
- **Measures**:
  - *frame time*: interval between frame starts while the step redraws every frame. GPUI's presenter is always Fifo (vsync). egui ran without vsync (`AutoNoVsync`) but a Wayland compositor still paces it, so the hardware numbers of both are paced at 60 Hz and the useful signal is the tail (p95, p99) and dropped frames.
  - *toolkit CPU per frame*: what each toolkit reports for producing a frame (egui: `Frame::info().cpu_usage`; GPUI: its `ZED_MEASUREMENTS` "frame duration"). Not identical definitions; both exclude vsync waits.
  - *input-to-present*: from handing an event to the toolkit to the start of the next frame after the one that applied it. It includes that frame's work and present, not the compositor or the display.
  - *CPU*: process CPU over wall time, all threads. *Idle CPU* is sampled by a thread from 0.5 s to the end of a step in which nothing changes. *Memory*: resident set at the end. *Startup*: `main` to the first frame.

Every local run's JSON is in `native/spikes/bench/results-2026-11-29/`; CI uploads its own runs as artifacts.

## Results

### Frame time, latency, CPU (10,000 clips, 1440×900, median of 3 runs)

| 10,000 clips, 1440×900 | egui · Intel UHD 630 | GPUI · Intel UHD 630 | egui · lavapipe (software) | GPUI · lavapipe (software) |
|---|---|---|---|---|
| Display | Wayland, 60 Hz | Wayland, 60 Hz | X11 (Xvfb), no vsync | X11 (Xvfb), Fifo |
| Zoom sweep: frame ms p50 / p95 / p99 | 16.6 / 20.1 / 25.4 | 16.8 / 25.8 / 33.8 | 10.4 / 25.2 / 34.8 | 16.0 / 16.0 / 16.1 |
| Fast scroll: frame ms p50 / p95 / p99 | 16.8 / 19.3 / 26.9 | 16.6 / 22.7 / 32.8 | 14.4 / 17.1 / 18.8 | 16.0 / 16.0 / 32.0 |
| Drag a clip: frame ms p50 / p95 / p99 | 16.9 / 18.9 / 20.1 | 16.7 / 19.1 / 24.6 | 13.2 / 16.8 / 20.0 | 16.0 / 16.0 / 16.1 |
| Rubber-band 500: frame ms p50 / p95 / p99 | 17.1 / 33.2 / 39.8 | 16.7 / 23.7 / 27.8 | 29.7 / 38.4 / 46.0 | 16.0 / 32.0 / 32.1 |
| Type while the viewer plays: frame ms p50 / p95 / p99 | **17.1** / 32.0 / 44.4 | **32.1** / 49.3 / 60.3 | 47.7 / 68.1 / 78.5 | 48.0 / 48.0 / 64.0 |
| Zoom: toolkit CPU per frame, ms p50 / p95 | 1.7 / 7.5 | 5.0 / 9.9 | 4.5 / 7.5 | 7.3 / 10.2 |
| Drag: toolkit CPU per frame, ms p50 / p95 | 2.1 / 6.7 | 4.5 / 6.4 | 4.3 / 5.5 | 9.2 / 11.8 |
| Typing + playback: toolkit CPU per frame, ms p50 / p95 | 7.6 / 19.7 | 19.8 / 32.1 | 17.2 / 25.2 | 31.9 / 38.2 |
| Input-to-present, drag, ms p50 / p95 | 16.9 / 18.9 | 16.7 / 19.1 | 13.2 / 16.8 | 16.0 / 16.0 |
| **Viewer playback: frames shown per second** (target 59.94) | **56.2** | **23.6** | 20.7 | 16.2 |
| CPU during playback, all threads | 44% | 41% | 612% | 585% |
| Viewer copy per frame, ms p50 | 0 (no copy) | 8.3 | 0 (no copy) | 12.6 |
| Idle CPU: before any input / after typing | 0.0% / 0.0% | 0.0% / 0.0% | 0.0% / 0.0% | 0.3% / **14.0%** |
| Resident memory, MB | 93 | 122 | 240 | 271 |
| Startup to first frame, ms | 115 | 158 | 68 | 169 |

Other configurations (single runs): on Wayland with lavapipe both behave like the X11 software runs (egui zoom p95 42 ms, GPUI 28 ms; GPUI viewer copy 11.6 ms). egui with vsync on (`SPLICE_PRESENT=fifo`) on the Intel GPU: zoom p95 17.9 ms, typing-while-playing p95 22.1 ms, playback 58 fps. GPUI forced to also read back the full 4K float frame (`--viewer-copy full`): copy 13.5 ms p50 on the Intel GPU and 20.3 ms on lavapipe, playback 21 and 14 fps.

### Windows (CI, software)

The workflow's first run on `windows-latest` (no GPU: Direct3D's WARP, "Microsoft Basic Render Driver"; 1024×640; 10,000 clips; one run each) shows that both spikes build and run on Windows, GPUI through its Direct3D 11 renderer and egui through `wgpu` on Direct3D 12. Clean release builds took 210 s (egui) and 478 s (GPUI) on the runner.

| Windows, WARP | Zoom p50 / p95 | Drag p50 / p95 | Rubber-band p50 / p95 | Typing while playing p50 / p95 | Idle CPU | Startup |
|---|---|---|---|---|---|---|
| egui | 19.0 / 34.5 | 21.8 / 29.3 | 33.3 / 50.3 | 81.2 / 85.2 | 0.0% | 220 ms |
| GPUI | 15.9 / 31.1 | 15.9 / 31.3 | 15.9 / 29.8 | 61.0 / 62.8 | 0.0% | 300 ms |

On WARP, GPUI's Direct3D 11 renderer is faster than egui's Direct3D 12 path for timeline frames. That is a software-rasteriser result and says little about a real GPU; the executables are in the run's artifacts for exactly that test, and it is listed below as something that could change the recommendation.

### Scaling with clip count (Intel UHD 630, Wayland, single runs)

| Clips | egui zoom p95 | GPUI zoom p95 | egui scroll p95 | GPUI scroll p95 | egui zoom CPU/frame p50 / p95 | GPUI zoom CPU/frame p50 / p95 | egui RSS | GPUI RSS |
|---|---|---|---|---|---|---|---|---|
| 2,000 | 17.7 | 18.1 | 17.9 | 17.9 | 1.2 / 3.9 | 4.3 / 7.3 | 103 | 118 |
| 10,000 | 18.6 | 25.8 | 17.6 | 21.3 | 1.7 / 7.5 | 5.4 / 9.9 | 93 | 122 |
| 50,000 | 26.1 | 29.2 | 20.9 | 35.9 | 2.7 / 14.9 | 5.4 / 8.7 | 105 | 123 |

The density of clips on screen does not depend on N; N matters when zoomed out (the sweep reaches the whole timeline: about 25,000 clips on screen at 50,000) and for culling. egui's zoomed-out frames grow (p95 CPU 14.9 ms at 50,000: tessellating every rectangle); GPUI's stay flatter per frame but its scroll tail grows.

### What the numbers say

- **Timeline interaction is a draw** on real hardware: both hold 60 fps at p50 for zoom, scroll, drag and rubber-band at 10,000 clips. egui's tails are shorter for zoom and scroll, GPUI's for rubber-band selection, and egui's per-frame CPU is 2 to 3 times lower.
- **The viewer is not a draw.** GPUI has no way to show a texture it did not create on Windows or Linux (its `surface` element takes only a macOS `CVPixelBuffer`), so every frame is downscaled on the GPU, copied to the CPU and uploaded again into GPUI's image atlas. That copy (8 ms at 707×398 on the Intel GPU, more for bigger panels or the full frame) lands inside GPUI's frame, and the viewer plays at **24 fps against egui's 56**, with typing frames at 32 ms instead of 17 ms. egui registers the `wgpu` texture with its renderer once and samples it in both windows with no copy.
- **Idle is 0% CPU in both**, except one GPUI defect: after typing in a `gpui-component` text area and moving focus away, its caret blink keeps re-rendering the panel about twice a second on X11 (14% CPU under lavapipe). It was not seen on Wayland, where both stayed at 0%. Traced to the `Textarea`'s state notifying while unfocused. GPUI also showed about a second of background CPU after heavy zooming.
- **Startup and memory** favour egui: 1.4 to 2.5 times faster to the first frame, about 30 MB less resident on the real GPU.

### Build, size, dependencies, code

Measured on this host (load average 9 to 27), release profile, `debug = 0`.

| | egui spike | GPUI spike |
|---|---|---|
| Clean release build (wall / CPU) | 57 s / 827 s | 171 s / 1,811 s |
| Incremental, spike file touched / shared crate touched | 1.9 s / 2.9 s | 6.2 s / 6.0 s |
| Binary (debuginfo stripped / fully stripped) | 26 MB / 19 MB | 64 MB / 46 MB |
| Shared libraries linked | libc, libm, libgcc_s only (X11 and Wayland are loaded at run time) | adds libxcb, libxkbcommon, libxkbcommon-x11 |
| Crates (normal + build), Linux / Windows | 232 / 155 | 522 / 429 |
| System packages to build on Ubuntu | none beyond a C toolchain | `libfontconfig-dev`, `libxkbcommon-x11-dev` |
| `cargo deny check licenses`, MIT/Apache/BSD/ISC/Zlib allowlist | 3 rejected: `epaint_default_fonts` (OFL-1.1 and Ubuntu Font Licence, the bundled fonts), `unicode-ident` and `unicode-properties` (Unicode-3.0) | 30 rejected: the ICU4X family and others under Unicode-3.0 (permissive data licence), **`dwrote` and `option-ext` under MPL-2.0** (file-level copyleft; `dwrote` is DirectWrite on Windows), `enum-iterator` under 0BSD, `notify` and `tiny-keccak` under CC0-1.0 |
| Lines of code, spike only (rustfmt, no comments or blanks) | 983 (`lib.rs` 672, `timeline.rs` 268, `main.rs` 43) | 1,492 (`lib.rs` 1,082, `timeline.rs` 361, `main.rs` 49) |
| UI tests | 244 lines, 6 tests | 203 lines, 4 tests |
| Shared crate (both) | 2,587 lines | |

The licence findings are about the allowlist, not blockers: Unicode-3.0, 0BSD and CC0 are permissive and would normally be added to it; egui's three go away if the app ships its own fonts. MPL-2.0 in GPUI's Windows text stack is the one that needs a decision (it is compatible with shipping, but modified MPL files must stay open).

**Boilerplate.** GPUI's extra 500 lines are mostly structure, not features: every dock panel needs four trait implementations (a macro here, about 20 lines covering 6 panels), each widget's state is a separate entity with subscriptions to copy its value back to the model (about 60 lines in the inspector alone), the timeline builds a display list in prepaint and paints it in a second pass because text painting needs `&mut App` while the model is borrowed (about 60 lines), drag handling has to register window-level mouse listeners during paint because element listeners only fire while hovered, and the layout loader needs a panel registry with builder closures reading a global. egui's boilerplate is the `TabViewer` implementation (about 30 lines) and focus bookkeeping.

## Per-toolkit findings

### API stability and release cadence

- **egui** releases a breaking 0.x every 6 to 10 weeks: 0.35 (2026-06-25), 0.36 (2026-08-05), 0.37 (2026-10-15), with patch releases between ([emilk/egui](https://github.com/emilk/egui)). Its README: "New releases will have breaking changes." Writing against 0.37, this spike met `App::ui` in place of the older `App::update`, `Id::new` deprecated for `Id::unique`, and `CentralPanel::show` deprecated. Churn is real but versioned, changelogged and on crates.io. `egui_dock` ([anhosh/egui_dock](https://github.com/anhosh/egui_dock)) follows each egui release within weeks.
- **GPUI** has no release process for outside users: crates.io `gpui` stopped at 0.2.2 (2025-10-22) while Zed's main branch changes daily ([zed-industries/zed](https://github.com/zed-industries/zed), `crates/gpui*`). Its README: "still pre-1.0. There will often be breaking changes between versions." Outside users follow `gpui-pre` weekly snapshots; `gpui-component` ([longbridge/gpui-kit](https://github.com/longbridge/gpui-kit)) went from 0.8 to 0.11 in five weeks, each a breaking minor, and pins one exact snapshot.

### Accessibility (AccessKit)

- **egui**: `eframe`'s `accesskit` feature exposes the widget tree to UI Automation on Windows and AT-SPI on Linux (`accesskit_winit`, `accesskit_unix`). Built-in widgets have roles and names; widgets in a grid need `labelled_by` to get their label's name. `egui_kittest` queries the same tree and fails a test for any unnamed widget: it caught the spike's own sliders and combo box (fixed) and `egui_dock`'s three splitters (not fixable from the app). The custom-painted timeline exposes nothing until the app adds nodes for it (egui has an API for custom AccessKit nodes).
- **GPUI**: Zed's GPUI now depends on AccessKit, with `accesskit_windows` in `gpui_windows` and `accesskit_unix` in `gpui_linux`, and `gpui-component` documents roles and names for its controls. The custom canvas timeline has the same gap. Neither was tried with a screen reader (NVDA, Orca) here; that is a required next check for whichever is chosen.

### High DPI and fractional scaling

Both handle per-monitor DPI on Windows and Wayland's `wp_fractional_scale_v1`, and read `Xft.dpi` on X11. Both were run on X11 at a 1.5 scale factor (`WINIT_X11_SCALE_FACTOR` / `GPUI_X11_SCALE_FACTOR`): text and layout stayed crisp in both. Not tested: moving a window between monitors of different scale (no second monitor).

### Headless testing

- **egui**: `egui_kittest` runs real frames without a window, finds widgets through AccessKit, sends input events, and with its `wgpu` feature renders the whole UI to an image (lavapipe or WARP), which is the basis for screenshot tests. Six tests in `ui-egui/tests/ui.rs`: a click selects a linked clip pair; J/K/L/space typed into the note go to the field and not the transport, Ctrl+Z undoes inside the field, and space plays once focus leaves; paste, IME composition (preedit then commit) and copy in the note; the dock layout survives a save and a restart; the inspector is reachable through AccessKit and only the dock splitters are unnamed; the whole shell renders headlessly to a PNG.
- **GPUI**: `#[gpui::test]` with `TestAppContext`/`VisualTestContext` runs the real views on a fake platform with a deterministic executor, with `simulate_click`, `simulate_keystrokes` and `simulate_input` going through key bindings and the input handler, and a fake clipboard. Four tests in `ui-gpui/tests/ui.rs`: click selection; typing does not fire shortcuts, undo, space plays after focus leaves; paste and copy through the field's key bindings, and IME composition driven through the input handler (marked text, then commit); the layout survives a dump, a load and a restart from the saved file. They passed almost first time. The test platform draws nothing, so pixel tests would need GPUI's separate headless renderer (not tried).

## What fought back

### egui

- **Focus in a hidden tab.** A text field in a tab that is not in front cannot take focus; the driver has to bring the tab forward first. (GPUI the same.)
- **Ctrl+wheel** never reaches the app as a wheel event: egui turns it into `zoom_delta`, and plain wheel input arrives smoothed over several frames. Fine for a timeline once known; the smoothing can be turned off.
- **Accessible names** for grid-laid-out widgets are opt-in (`labelled_by`); `egui_dock` splitters have none.
- **Text**: `TextEdit` has per-field undo, clipboard, and handles IME preedit and commit events (tested), but has no rich text, and the bundled fonts have no CJK glyphs: Chinese, Japanese and Korean show as boxes until the app loads fonts (kittest refuses to render them at all unless told to allow missing glyphs). IME composition was **not** tested with a real input method (no IME server on the test host); the tests inject the events winit would send.
- **Layout persistence**: `egui_dock`'s state contains NaN rectangles, which `serde_json` writes as `null` and then cannot read: the saved layout silently fell back to the default until the restore test caught it. Saved as RON (what eframe itself uses) it round-trips.
- **API churn** every release (see above).
- A docked layout is `egui_dock`'s, not egui's: it is a separate crate with its own release timing.

### GPUI

- **No external texture on Windows or Linux** (see results). Fixing it means patching `gpui_wgpu` (Linux) *and* `gpui_windows`, whose renderer is Direct3D 11, so a `wgpu` frame would have to cross from D3D12 or Vulkan to D3D11 through shared handles. That is a fork of the toolkit's renderers to maintain.
- **Present mode is fixed** to Fifo on X11 and Wayland (not configurable), so uncapped frame cost cannot be measured through presentation; the toolkit's own timing was used instead.
- **Panics without a `wl_seat`** on Wayland instead of running without input.
- **Caret blink after blur** keeps redrawing (see results).
- **No "is the focused element a text field" query**: the spike checks for the `Input` key context on the focus path, which works for `gpui-component` inputs only.
- **Dock sizes are pixels**, not fractions, so the default layout is computed from the window size; restoring a layout needs every panel registered by name with a builder that can find the app's state (a global here). Split sizes drift in the last float digit through a dump and load (harmless).
- **Two-phase painting**: text painting needs `&mut App`, so the timeline reads the model in prepaint, builds a display list, and paints it after.
- **Drag outside the element**: element mouse listeners fire only while hovered; drags register window-level listeners during paint.
- **Synthetic text** for the benchmark had to call the input handler directly (the platform layer is what turns a key into text).
- **Distribution**: links `libxkbcommon`, `libxkbcommon-x11` and `libxcb` at load time and needs `libfontconfig-dev` and `libxkbcommon-x11-dev` to build; the Windows build compiles a resource file with `embed-resource` (needs a Windows resource compiler, so `cargo check --target x86_64-pc-windows-msvc` fails on Linux).
- **Source**: the official crate is a year old; the usable one is a third party's weekly snapshot or a 550 MB git dependency.

GPUI's strengths were real: retained views with fine-grained invalidation, a native keymap system with key contexts and chords (Zed's), `gpui-component`'s polished widgets (inputs with IME support, colour picker, virtual lists, a full dock), and the best test harness of the two.

## Why Qt, Slint and iced were not spiked (checked 2026-11-29)

**Qt through `cxx-qt`** (KDAB, 0.10.0, 2026-08-24). Qt is still the most complete desktop toolkit (docking via `QDockWidget` or the LGPL Qt Advanced Docking System; mature text, IME and accessibility). It was not spiked because the interface would be written in QML or C++, not Rust, with Rust behind a generated bridge; the build needs a C++ compiler, CMake and a Qt installation on every developer machine and CI runner; and Qt's LGPL-3.0 terms mean shipping Qt as replaceable shared libraries with its source offer (the same shape as the FFmpeg Option A, but a much larger set of libraries). Showing a `wgpu` texture would go through Qt's own RHI with native-handle interop. All of that still holds.

**Slint** (1.19.1, 2026-11-24). The architecture table gave the licence as the reason, and that is **weaker than it said**: Slint is GPL-3.0, *or* a royalty-free licence for desktop, mobile and web applications (not embedded devices) whose main condition is attribution, *or* commercial, so a closed or open Splice could use it without paying. Two facts also count *for* it and were missed: Slint 1.19 has `unstable-wgpu-29` and `unstable-wgpu-30` features for importing `wgpu` textures into its scene (a zero-copy viewer, which GPUI lacks), and it has AccessKit accessibility. The real reasons it was not spiked: the interface is written in Slint's own markup language rather than Rust, it has no docking widget (the dock would be built by hand), and a dense custom-drawn timeline goes through its path and rendering APIs, which are less direct than egui's painter. **If egui is rejected, Slint, not GPUI, should be the next spike.**

**iced**. The architecture table said "three `wgpu` versions behind; no release in 11 months". For the **release** that is right: iced 0.14.0 (2025-12-07, almost 12 months ago) is on `wgpu` 27. But iced's main branch (0.15.0-dev, last commit 2026-11-19) is on `wgpu` 30 and active, so "behind" describes the release, not the project. It was not spiked because depending on an unreleased branch for a year-long build is the same problem as GPUI's, its Elm-style architecture makes a 50,000-clip interactive canvas and docking more work than either spiked toolkit (no docking crate at the level of `egui_dock`).

## Recommendation

**Use egui 0.37 with `egui_dock`** for the native Splice interface.

**Why.**

1. The viewer is the product. egui shows a `wgpu` texture from the compositor with no copy, in any window, on Windows and Linux, through a public API. GPUI cannot, and the copy it forces costs more than half the viewer's frame rate on an integrated GPU. Fixing that in GPUI means forking two renderers, one of them Direct3D 11.
2. Almost everything else measured is equal or better: timeline frame times are equal at p50 (tails shorter for zoom and scroll, longer for rubber-band selection), per-frame CPU is 2 to 3 times lower, idle is truly 0%, startup is 1.4 to 2.5 times faster, the binary is 2.4 times smaller with less than half the dependencies, the clean build is 3 times faster, and the code is about a third shorter (983 lines against 1,492).
3. It is a normal dependency: versioned releases on crates.io, a changelog, a dock crate that tracks it. GPUI has no public release process.
4. Its test harness reaches the accessibility tree and renders to images headlessly, so interface tests can run in CI on WARP and lavapipe as the architecture plan asks.

**Risks and mitigations.**

- **Text and input methods** are egui's weakest area: no rich text, CJK fonts must be supplied, and IME composition is untested here. *Mitigation*: before phase 5 starts, test Japanese and Chinese input with Microsoft IME on Windows and ibus/fcitx on Linux in the rename and note fields; ship Noto CJK (or use system fonts) from the start.
- **Accessibility of custom widgets** is manual: the timeline and viewer must publish their own AccessKit nodes. *Mitigation*: make that part of the timeline's definition of done, and test with NVDA and Orca.
- **Breaking releases every couple of months.** *Mitigation*: pin exact versions and upgrade on a schedule, keeping toolkit code behind the `splice-app` boundary; the timeline already keeps its logic in a toolkit-free crate (as `ui-common` does here).
- **Docking depends on one third-party crate** (`egui_dock`). *Mitigation*: it is small enough to vendor and maintain if it stalls; `egui_tiles` (rerun.io) is a second option.
- **Polish**: egui's default look is plain; a professional theme is design work, not toolkit work.
- **Zoomed-out cost at 50,000 clips** (p95 CPU 15 ms on the UHD 630): *mitigation*: level of detail in the timeline (merge sub-pixel clips per track) before release.

**What would change this recommendation.**

- GPUI gaining a public way to show an external GPU texture on Windows and Linux, *and* Zed publishing GPUI releases on a schedule.
- egui failing real IME testing on Windows or Linux, or a screen-reader test that cannot be fixed by adding AccessKit nodes.
- The Windows runs (CI artifacts, run on a real GPU) showing egui frame-time spikes that the Linux runs did not.
- A Slint spike showing that its `wgpu` texture import works and that a dock and the timeline are practical in it: Slint would then compete on text, accessibility and licence clarity.

## Reproducing

```sh
cd native/spikes/ui-egui && cargo build --release && cargo test --release
cd native/spikes/ui-gpui && cargo build --release && cargo test --release
# Benchmark (any display; Xvfb or a Wayland compositor works):
target/release/splice-ui-egui --bench ../bench/default.json --clips 10000 --out egui.json
ZED_MEASUREMENTS=1 target/release/splice-ui-gpui --bench ../bench/default.json --clips 10000 --out gpui.json 2> gpui.err
python3 ../bench/merge.py gpui.json gpui.err
# Licences:
cargo deny --manifest-path native/spikes/ui-egui/Cargo.toml --config native/spikes/deny.toml --exclude-dev check licenses
```

Options: `--size WxH`, `--state-dir DIR` (layout and keymap), `--detach-viewer` (open the second window at start), `--viewer-copy full|none` (GPUI), `SPLICE_PRESENT=fifo` (egui with vsync). On Windows the CI artifact `ui-spike-executables-Windows` has both programs and the script.
