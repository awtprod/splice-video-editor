# splice-app

The Splice editor (phase 5a of [`docs/native/architecture.md`](../../docs/native/architecture.md)): egui 0.37 with `egui_dock` on the `wgpu` 30 device that `splice-render` composites with, so a monitor's picture is sampled by the interface without a copy.

```sh
cargo run --release -p splice-app -- [project.splice | reference.splice.json]
SPLICE_GPU=software splice-app …            # lavapipe / WARP
SPLICE_GPU_ADAPTER=Intel splice-app …       # pick an adapter by name
splice-app --bench-timeline 10000 --bench-out t.json   # frame times, scripted session
splice-app --screenshot out.png --screenshot-after 30 project.splice
```

## What is there

| Area | State |
|---|---|
| Workspace | Docked, resizable, tabbed panels (bins, source, program, timeline, inspector); the layout is saved (`layout.ron`) and can be reset; menus; preferences (`preferences.json`); the reference app's dark palette; icons drawn by the painter (the bundled fonts have no transport symbols) |
| Projects | New (size, rate), open, save, save as (an existing file is replaced only after confirming; the reference project a document was migrated from is never written), recent projects, unsaved-changes prompt on new/open/quit ("Don't save" discards nothing until the replacement or quit happens); saves and autosaves (default every 60 s) go through one writer thread for the whole process (two windows saving one file are ordered too): every snapshot carries a generation from one process-wide counter, each write uses its own temporary file that is synced and renamed into place, and an older state is never published over a newer one; recovery file names carry the run that wrote them, so a run's autosave, save clean-up and discard only ever touch its own files (a successful save removes its own recovery files that are not newer); a recovery file left by another run is deleted only when the user recovers it and the recovered work is saved, when the user chooses Discard, or at startup when it is byte-identical to its saved project; otherwise it is offered (labelled when it is older than a later save), and "Decide later" keeps it for the next start and for File > Recover unsaved work…; a failed Save As changes nothing in the open document; Save before Quit, New or Open blocks edits behind a "Saving…" dialog, and a failed save on Quit exits with status 1 and keeps the recovery file, or stays open with an error when no recovery copy could be written either; the reference original a document was migrated from stays protected after crash recovery; Save As into another folder rewrites relative media paths so they name the same files (never re-resolved by file name); crash recovery at the next start; reference `.splice.json` opens through `splice-model`'s migration and saves as native under a new name. Its look is kept by the colour rule: once probed, a source with no matrix tag (or a 240M/FCC tag) and no `colorMatrix` gets `colorMatrix: bt601` |
| Bins | Import files or a folder (the folder listed and the files probed on worker threads, each job tied to its document so work for a closed project is dropped: kind, length, rate, size, codec, colour tag, thumbnail, waveform for sound files); list view with sortable metadata columns that drop when the panel is narrow; thumbnail view; bins and nested bins; search across bins; rename, move to bin, remove; offline media shown and relinked one at a time or from a folder (matched by file name and the most trailing folders in common; ties are offered for a choice, never guessed); originals are preferred over the reference app's proxies (`originalSrc` before `src`), relative paths resolve against the project's folder, and a proxy played in place of a missing original is marked |
| Source monitor | Plays the original file (no proxies) through `splice-media`'s decode-ahead; J/K/L shuttle (repeat doubles to 4×, as the reference), frame steps that follow the file's own timestamps (variable frame rate media included), Shift+arrows step five, In/Out stored on the media item as the reference does (one undo step; loaded when the item is opened again), timecode, scrub bar with the marked range; insert, overwrite, append with the reference's targeting (picture → Vn or none; sound with the picture's number, a chosen An, or left in the picture clip), and dragging the picture onto a timeline track (overwrite there; Ctrl inserts) |
| Timeline | Drawn with egui's painter; only clips in view (binary search per track), sub-pixel clips merged; zoom around the pointer, scroll, snapping to edits, marks, markers and the playhead; click/Shift/Ctrl selection, marquee; drag to move (across tracks), edge trim (Alt: one side of a linked pair), Shift+edge roll, Alt+drag slip, Alt+Shift+drag slide, razor tool; track headers with lock, sync lock, hide (video), mute and solo (audio), resizable heights, add/remove tracks; ruler with timecode, In/Out range, markers, transitions, waveforms |
| Edits | Every `splice-model` operation through one command layer (`commands::Command`) and the model's session: move, nudge, trim, ripple trim, roll, slip, slide, split/add edit (one or all tracks), lift, extract, delete, ripple delete, link/unlink, enable/disable, track lock/sync/hide/mute/solo/count, marks, markers, default transition, speed, inspector writes; undo/redo; a refused edit says why in the status bar and changes nothing |
| Program monitor | Behind `program::ProgramRenderer`. `TopmostRenderer` (until `splice-engine` lands): the topmost enabled clip on a visible picture track, decoded through `splice-media` and composited by `splice-render` with its opacity, scale, position and rotation. Sound behind `program::AudioMonitor`, a transport contract: `play` (every frame while playing), `seek` (scrubbing), `stop`, `set_enabled` (the Sound preference) and `clock`, the sequence time the device is sounding; when an engine reports a clock the program's playhead follows it instead of the wall clock. `PlayerAudio` (until `splice-audio` lands) plays the topmost audible sound clip through `splice-player`'s output, one source at a time, at 1× only, and reports no clock |
| Inspector | Name, source range, track, start, length, enabled, speed, opacity, scale, position, rotation; each change is one model edit (`project_ops::set_clip_look`, `set_clip_speed`, `toggle_enabled`) |
| Keyboard | The reference keymap (`keymap::DEFAULT_KEYMAP`) plus V/C tools; remappable in File → Keyboard shortcuts (saved as `keymap.txt`); off while a text field has focus |

## Tests

`cargo test -p splice-app` (media is made with the `ffmpeg` program at test time):

- `tests/ui.rs`: off-screen frames of the whole application (egui_kittest) rendered on the software GPU: open a project through the File menu and the file browser, import two files with Ctrl+I, open one in the source monitor from its context menu, mark with the keys, overwrite with `.`, click and delete a clip, undo, drag it, undo, save with Ctrl+S, reopen equal; mouse trims, slips, razor, zoom; J/K/L; typing in a field does not fire shortcuts; remapping; every panel renders and the program monitor shows the decoded picture; a 10,000-clip timeline's frame cost. Screenshots go to `SPLICE_SCREENS`.
- `tests/session.rs`: the same flows through the command layer without a window, plus the reference colour rule, autosave and recovery, relinking from a folder.
- `tests/fuzz.rs`: 1,500 random commands (seeded) on a generated sequence: the project always validates, a refused command changes nothing, every accepted edit is one undo step (undo gives the state before, redo the identical state after), the native file round-trips, and every kind of edit changes the project at least once.
- `tests/review.rs` and the review tests in `tests/ui.rs`: regressions from the first review (saving over the reference original, discard-then-cancel, autosave after redo, imports landing in the next project, folder relink, stored source marks, placement selection, VFR frame steps, originals over proxies, shuttle and patching, the audio clock, an idle window settling, the 1400×900 layout, dropping the source on a track).
- `tests/saving.rs` and `tests/quit_failure.rs`: the save path under controlled delays (an injectable write hook holds a write before writing or before renaming): overlapping saves, an autosave racing a save, recovery of a migrated project, Save As with relative media, Save and Quit with an edit during the save, and a failed save on Quit.
- `tests/recovery.rs`: another run's recovery file survives a clean quit, a save of the same project, opening another project and a new one; it is offered again after "Decide later" (at start and from the File menu); it goes only after Recover and a successful save, or Discard.
- GPU tests skip without a software adapter locally; with `SPLICE_TEST_REQUIRE_GPU=1` (set in CI) they fail instead.

## Frame times, 10,000 clips, 1600×960

Scripted in the real window (`--bench-timeline 10000`: idle, zoom out to the whole sequence and back around a moving pointer, scroll, drag a clip and drop it (an accepted move), scrub the ruler, play), release build, three runs each, host shared with other jobs (load average 9–20).

| | lavapipe, X11 (Xvfb), no vsync | Intel UHD 630, Wayland (headless weston), compositor-paced |
|---|---|---|
| Frame ms p50 / p95, idle | 13.8–21.1 / 16.9–27.9 | 25.1 / 25.8–29.4 (paced) |
| Zoom out to the whole sequence (3,263 merged clips drawn) | 18.5–28.6 / 27.4–55.6 | 25.1 / 25.2–32.8 (paced) |
| Scroll / drag / scrub | 12.2–40.9 / 14.0–72.3 | 25.1 / 26.0–28.3 (paced) |
| Interface CPU per frame p50 / p95, zoom out | 5.5–7.7 / 7.4–14.6 | 2.9–7.0 / 10.7–23.8 |
| Interface CPU per frame p50 / p95, drag | 4.8–7.2 / 5.8–10.0 | 2.6–2.7 / 4.8–5.8 |

The headless weston paces frames at about 40 per second, so on the UHD 630 the CPU column is the signal. The third lavapipe run coincided with a load average of 20. Results (JSON) are in the project's evidence folder.

## Idle

An idle window asks for no frames: nothing repaints without input, playback, decoding or background work. Measured over 5 s after loading the four-clip test project (release, 1600×960), with and without a paused source monitor: 0.0% process CPU on lavapipe (Xvfb) and on the UHD 630 (Wayland), three runs each.

## Not verified

A real Windows GPU (CI runs WARP), a physical display, Wayland with a desktop compositor, an audio device (none on the build host: sound is exercised only up to opening the device), HDR output, IME with a real input method, screen readers.
