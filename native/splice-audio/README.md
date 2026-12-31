# splice-audio

Phase 4 of the native rewrite (`docs/native/architecture.md`): Splice's sound. It mixes a
`splice-model` sequence sample-exactly at any position, renders it offline for export (the
program, stems, track isolations, loudness analysis) and plays it in real time through an audio
device. It replaces `audio-dsp.*`, `audio_loudness.py` and the audio half of `render_movie.py`.

```sh
cargo test -p splice-audio                       # unit, mix, realtime tests (no FFmpeg needed for these)
cargo build --release -p splice-audio            # the splice-audio command
splice-audio render project.splice.json out.wav --options '{"normalize": -23}' --report report.json
splice-audio render project.splice.json stems/ --options '{"codec": "stems", "isoTracks": true}'
splice-audio render project.splice.json analysis.json --options '{"codec": "loudness"}'
splice-audio measure out.wav                     # BS.1770 measurements
splice-audio devices                             # output devices of every audio host
splice-audio play project.splice.json --device <name> --seconds 10 [--from 30] [--rate -2] [--layout 5.1]
```

`render` takes the reference's project files (float seconds) and native ones, and the reference's
export options: `codec` (`wav`, `stems`, `loudness`), `limiter`, `limiterCeiling`, `normalize`,
`normalizeMode`, `audioLayout` (`stereo`, `5.1`, `5.1-downmix`, `mono`), `range`, `isoTracks`,
`audioCodec` (`pcm16`, `pcm24`, `pcm32f`). Media files are found by a media item's `path`, by
`src` under `--media-root` (or `$SPLICE_DATA_DIR/media`), or by `src` itself.

## What it does

| Module | Does |
|---|---|
| `plan` | The sequence as events, one per audible clip (`render_movie._audio_events`), after multicam clips become the clips of the angles they hear and subclips clips of their root media (`splice_model::editorial`, shared with the picture; the reference's `_expand_editorial_clips`): placement, static level, envelope (clip volume keyframes, track volume automation, fades, retimed fades, crossfade and dip legs, picture dips), pan (static or automated), channel map, mono tracks, speed, clip effects, nested output stages. Track plans (fader, pan, automation, mute, solo, effects, 5.1 route, stem). Split pieces of a speed-changed clip join into one event, so a stretch never restarts at a cut. |
| `follow` | What each sound of a project in the interchange shape comes in with, by `plan`'s rule (its own transition, its linked picture's, its override), for the format writers. A dip no sound on its own track leads up to is the one-sided crossfade it sounds like, marked `lone_dip` for a writer that puts another sound before it. `sounds_out` is what each sound goes out under. `tests/layouts` holds every way two sounds can meet at a cut, for the writers' tests |
| `mixer` | Pulls output samples for any range, block by block: events → track buses (track effects on each track's sum) → master (EQ, compressor) → output layout. Sequential reads continue every state; any other position resets and pre-rolls. |
| `dsp` | `biquad` (RBJ cookbook, direct form I in `f64`), `dynamics` (feed-forward compressor and gate after Giannoulis, Massberg and Reiss 2012, linked peak detection), `denoise` (three complementary bands), `fx` (validation with the reference's bounds and messages; chain order below), `stretch` (the reference's WSOLA with transient heads, and its windowed-sinc varispeed, as streams), `truepeak` (4× oversampled peak), and the effects the reference does not have: `pitch`, `deess`, `delay` (echo), `reverb`, `limiter` (hum removal is `biquad` bells). |
| `loudness` | BS.1770-4 / EBU R128 measurement (integrated, range, momentary and short-term maxima, true peak), normalization to a target (linear, or linear then limiting), and the reference's true-peak limiter (0.25 ms windows, held, lookahead, 1.5 ms attack, 60 ms release; bit-exact where it does not act; verified and retried). |
| `level` | Bringing clips to a loudness or a peak: each measured by itself, and the volume and boost that get it there (Normalise volume). |
| `duck` | Where there is speech on a track, and the volume points that turn another down under it (Duck music under speech). |
| `record` | An input device to a WAV file, and when each sample of it was taken (Record voice-over). |
| `render` | `PcmSource`, the pull API for encoders; WAV export of the finished program, stems, isolations and Analyze program, with the reference's report (`report['audio']`). |
| `realtime` | `Engine`: device playback with a lock-free, allocation-free device callback, a feeder thread that renders ahead, a clock with output-latency compensation, seek, pause, shuttle (J/K/L rates), scrub, meters, a `Device` trait with `cpal` and null implementations. |
| `source` | `SourceProvider`/`SourceReader`: where source samples come from. `MediaProvider` decodes through `splice-media` (`AudioReader`: exact at the source rate, `rubato` at the exact rational ratio otherwise); `MemoryProvider` serves in-memory signals; `WithNested` mixes nested sequences from their own projects. |
| `layout` | Mono, stereo, 5.1 (SMPTE `L R C LFE Ls Rs`); every channel rule (below). |
| `wav` | WAV writer (16/24-bit PCM, 32-bit float, extensible header with channel mask) and reader. |

### Placement and gain, exactly

- An event's first output sample is its timeline start × rate, rounded to nearest, ties to even
  (`round` in the reference), from exact `Time` ticks. Sample `k` of the event reads source
  sample `round(source × rate) + k` (forward) at the output rate. Linked picture and sound at the
  same start land on the same samples.
- Envelope factors are evaluated at event-local `k / rate`, as the reference's `aeval` does:
  fades and incoming transition legs on that sample clock, keyframes and outgoing crossfade legs
  against the unrounded timeline start.
- Clip volume keyframes replace the clip's static volume, track volume automation the track
  fader; the static level is rounded to 6 decimals as the reference's `volume` filter is given it.
- Pan is the Web Audio `StereoPannerNode` law: a mono signal at `(p + 1)·π/4` (−3 dB a side in
  the centre), a stereo signal balanced (unity in the centre). Clip pan plus track pan (or the
  track's pan automation), clamped. Pan keyframes on a clip (a file can carry them) are not played, as
  in the reference, and the plan's notes (the export report's warnings) say so.
- Transitions: dissolve and wipe crossfade (the incoming clip pre-rolled by the part before the
  cut, the outgoing one playing on under it), a dip fades out before the cut and in after it;
  `audioTransition` overrides. Linear (constant gain) or `sin(π·x/2)` (constant power).
- Mute, solo (any solo mutes every unsoloed track), disabled clips, `embeddedAudio: false`,
  `renderOptions.mutedTracks.audio`.

### Effects, and their order

A clip and a track have the same chain; `dsp/fx.rs` has each step's reason.

boost → hum removal → de-noise → gate → pitch → EQ → de-esser → compressor → *(a clip's level,
fades and pan)* → echo → reverb → limiter

- What cleans up comes first, while the noise is still quieter than the words; tone after pitch,
  so that a band acts at the frequency that is heard; the de-esser before the compressor, which
  would bring the esses up again.
- Echo and reverb come after a clip's fades, so what rings is as quiet as the sound it comes from,
  and it rings on past the clip's end (up to 5 s for the largest room). A cut in the middle of a
  clip is not heard in its tail. The limiter is last: its ceiling holds what leaves the clip or
  track. A track's fader comes after its effects, so it moves the ceiling with the rest.
- The master bus has EQ, compressor and limiter. The export's own limiter and normalization
  (`loudness`) come after it, as before.
- The limiter and the pitch shift look ahead. The mixer runs that much ahead of its output and
  delays the tracks without them, so nothing is late, in playback or in an export.
- An effect whose main setting is 0 does not touch the sound. The limiter has no such setting:
  it is there or not, and does nothing to a sound under its ceiling.

### Channels

Stated in `layout.rs`, nowhere else:

- A source to the clip's signal, by speaker (the decoded channel layout, `SourceLayout`): a
  one-channel source stays mono (placed by the pan law); front left/right and left/right of
  centre to their side at 1; centre to both sides at 0.7071; back and side surrounds to their
  side at 0.7071; back centre to both at 0.5; LFE dropped; no normalization. These are FFmpeg's
  default fold coefficients, measured, which the reference relies on (a 3.0 centre at 0.25 gives
  0.176777 a side in both). Any other speaker (top, wide, ...) and channel counts whose speakers
  are unknown are refused with an error, never partly dropped. Channel maps `left`, `right`,
  `mono`, `swap`; a mono track sums `0.5·L + 0.5·R`.
- A track into 5.1: front `L R`; centre and LFE `0.7071·(L + R)`; surround `Ls Rs`.
- 5.1 to stereo (`5.1-downmix`, BS.775 without LFE), stereo to mono `0.7071·(L + R)`.
- A program on a device: in order when the device has the channels; 5.1 folded on a stereo
  device; stereo folded on a mono one; mono on both sides of a stereo one; extra channels silent.

### Separated sound

`parts` (feature `media`) keeps what a net of `splice-models` took a source apart into, a file for each block of the net's grid, 16 bits against the block's own peak and with a checksum; a block that is damaged is thrown away and is missing. `MediaProvider::with_parts` lets the mix read them. An event with levels plays

`own + there × ((rest − 1) × own + Σ (levelᵢ − rest) × partᵢ)`

so "everything else" is the source less its parts, and with every level at 0 dB the clip is its source, to the bit (`tests/separate.rs`). `there` is 1 where the parts are worked out and 0 where not, with 10 ms from one to the other, also in a clip played backwards and before a block that is damaged; a block that comes while the clip plays is heard from the next second on. `parts::heard` says what a mix reads of separated clips, from its own plan, so what is worked out and what counts as missing are what is heard. A block that is there and cannot be used is only found out when it is read: the `Store` notes it, and `parts::not_ready`, asked again after the mix, names it. A file is told from others once, as long as its size and time stay, and for sound that is being heard (`MediaProvider::live`) on another thread. A level that changes while it plays goes there over 10 ms, without a new plan. The parts are added before anything else is done with the source: speed, reversing, channels, effects. Sound of more than two channels is folded to two as the mix does with any, and those two are taken apart: the parts of 5.1 are not 5.1. Parts take about 11.5 MB for a minute of a stereo voice, 32 MB for a minute of separated music.

### Offline render and the engine

`render::PcmSource` is the pull API: `rate()`, `layout()`, `frames()`, `seek(frame)`, and
`read(&mut [Vec<f32>]) -> frames` (planar `f32`, any block size). `MixSource` implements it for a
sample range of a mixer at any rate and layout. To deliver the finished program, measure first
and wrap: `let f = loudness::finish(&mut mix, ceiling, normalization)?;` then read
`loudness::Finished::new(&mut mix, f.runs, f.gain_db)` (it is a `loudness::Program`). `deliver::program` does all of this for an encoder (`splice-media`'s `AudioSource`): both `splice-app`'s export and `splice export` get their sound from it, and what they say about a sound that is silent or clips (`Handed::warnings`). `export_span` gives the sample range of a timeline range
snapped to frames as the reference does.

### Realtime

- **Device callback** (`realtime::Callback::fill`/`fill_as`): pops ready blocks (256 frames, up
  to 8 channels, a fixed-size `Copy` struct) from an `rtrb` ring, drops blocks of a stale
  generation, maps channels, converts to 16-bit, unsigned 16-bit or 32-bit devices through a
  4,096-sample buffer allocated with the callback (whole frames at a time, whatever the
  request), counts underruns, meters (peak via `fetch_max` on `f32` bits, 300 ms RMS) per device
  channel, and publishes the clock. It is the clock's only writer and never reads shared state
  that another thread can hold: no allocation, lock, wait or system call.
- **Feeder** thread: owns the `Mixer`, takes transport commands from a channel and keeps the ring
  full. Play at rate 1 renders sequentially. Shuttle (any rate from −16 to 16, J/K/L) reads the
  timeline at the rate from quarter-second chunks rendered forward (pitch follows the rate, as a
  tape shuttle does). Scrub plays a 60 ms grain with 2 ms ramps; the device stops when it has
  played the grain's last block. A seek bumps the generation; the first block of the new
  position is heard within one block of rendering. A seek while paused reaches the clock
  through two atomics the callback reads.
- **Clock**: each block carries its first frame's timeline position and step; the callback adds
  the device's output latency (cpal's playback minus callback instant), so `Engine::clock()` is
  the sample being heard now, and the picture follows it. It never runs past the last frame
  handed to the device (when callbacks stop, the clock stops within that much), and on pause it
  holds the position being heard at that moment.
- **Realtime trims** (`set_track_trim(key, left, right)`): a gain on a track's sum before its effects, applied to the next blocks without a new plan; what a fader or pan being dragged sets (the app turns a pan into a balance change; the exact pan law comes with the plan when the drag ends). Trims are kept by track key, each with its gains and the plans asked for when it was set, changed whole under a lock the control thread and the feeder share (never the device callback), so a mix never pairs a new stamp with old gains; each mix applies them to its own tracks by key (a trim for a track a mix does not have is ignored by it and picked up by the plan that has the track; by position, muting a track a pending plan adds once muted another one playing). The next `set_plan` resets every trim: each trim is stamped with the plans asked for when it was set, and a new plan's mix takes only those set after its request, however soon after (`set_plan` counts its request before the feeder takes it), so a fader grabbed again at once is never lost; the mix playing keeps its own until its seam. One set while the new mix builds applies from the blocks after the few built ahead with the plan's values. A trim never changes the transport epoch or the clock. A trim changed while playing ramps linearly across the next block (256 frames) instead of stepping at its edge, which clicked (zipper noise); a mixer that takes over at a mix change starts at the trims already heard (`tests/realtime.rs`: on a constant signal no two neighbouring samples differ by more than a ramp's step). A 3-s fader and pan drag while playing: no underrun and no mix change (the app's `tests/sound.rs`; it was 279 underruns before).
- **Mix changes while playing** (`set_plan`: a mute, solo, fader or pan move) are gapless and built off the feeder thread: a builder thread makes the new mixer and renders its first 8 blocks from a little past what the device has been handed (the build's lead, learned from earlier switches, or the time the device takes to make room for them if longer) while the feeder keeps the device fed with the old mix. The swap waits for room in the ring for a device period of the new mix and a block more (never the whole ring, and while building the feeder keeps at least a period of the old mix queued, so rings of two periods and more play on); its blocks are pushed first and the switch announced after (the callback takes a newer generation than announced). Lateness is judged from what the device was handed, not from what is heard (that lags by the output latency and a period). Queued plans coalesce (latest wins). `plan_generations()` says which mix is being heard. The callback keeps the account of each change: `Stats::switches` and `Stats::switch_underruns` (underruns while a new plan was asked for and none of its blocks had played), and `Engine::last_switch()` (from `set_plan` to the callback taking the new mix's first block, with the underruns in between). A mix change whose source takes 20 ms to open is heard 20–40 ms after `set_plan` with no underrun in that window, on a 512-frame null device with the application's 32-block ring, 200 runs out of 200 with every core busy; the old switch (the new mixer made on the feeder and announced at once) leaves the device dry 2–3 times there (`tests/realtime.rs`). A build that finishes late renders on a block at a time until it is ahead of what the device was handed; one still late when the feeder takes it goes back to the builder to render on with a wider margin (up to four times) while the feeder keeps the old mix playing, so the feeder never does a build's work (it starved the device when it did: 5 of 40 fader releases under load in `splice-app`'s drag test, none since). `Stats` also gives the last build's time and lead, the blocks queued at the swap, the late switches and the joins. A switch is sample-continuous. Every block carries its transport epoch (a seek, play, pause, shuttle or scrub starts one; a mix change does not), and each generation's start and epoch are published with it; within one epoch at normal speed the timeline is continuous, so the callback enters any block where the audio it handed out got to, and never takes a block that starts past that while older audio could still bridge to it (`Stats::continuity_gaps` counts any that did: 0). A new mix that starts inside what is queued is entered at a seam: older generations of the epoch play on up to its start, including the intermediate mixes of a burst of changes (each plays until the next one's seam). One that starts at or after the queued end joins after it in the same generation. A new mix's start is put on the queue's block grid, so the old mix reaches it with whole blocks (a shortened block at a join once left a ring of one period less than a period: 2 ms of silence) and every queued block is a whole one (the ring's slots are its frames). A build still late after its retries joins from the queue's end with the blocks it has from there. Nothing is skipped or repeated, on time, after late builds and across bursts, at output latencies of 0 to 80 ms and periods of 128 to 2,048 frames (`tests/realtime.rs`: every captured sample, from before the first request, placed against offline renders of each mix, at every edge). A mix change keeps the clock where it was (its lower bound resets only with a new epoch): it once jumped ahead by the output latency, and the picture with it. A build that lands after the transport moved goes on from what the device has not been handed in the new position (it once undid a seek). **Ring size:** the engine sizes the ring from the device's period (its whole buffer in frames, whatever the sample format: a 16-bit buffer converted a chunk at a time is still one period) once its first callback says what it is (`ring_for_period`, on unless `EngineOptions::fit_period` is off): two periods of the old mix queued, room for a period and a block of a new one, and a period more, at least 32 blocks (`MIN_RING_BLOCKS`) and at most 128. With it a mix change always enters at a seam inside the queue for periods up to 10,240 frames; a smaller ring joins changes at the queue's end, a period later (a 16-block ring at a 2,048-frame period once did: 42.7 ms more). The application and the command line both ask for 32 blocks and let the engine grow it. While the device is stalled (playing, no callback for 250 ms) the feeder fills the whole ring, so a device that comes back asking for a much longer period (512 frames, then 10,240) finds it queued instead of hearing silence after the part sized for the old period; played on, the queue drains back to the period's part. A fixed ring (`fit_period` off) must hold at least two device periods. A smaller one is not a supported configuration, and the engine never makes one: `ring_for_period` grows the ring to at least 32 blocks. A device thread that wakes late catches up with callbacks back to back, and the ring must already hold all of them. One period holds only the first, so a device that wakes more than a period late runs it dry whatever the mix does. A 2-block ring at a 512-frame period did so once on a Windows CI host. With the device waking only on a 15.6 ms tick (`SPLICE_TEST_DEVICE_GRAIN_US=15625`), rings of one and one and a half periods at 512 frames ran dry in every run (53 to 56 underruns), and rings of two, two and a half and three periods never did. Two periods tolerate a device that wakes up to a period late. Mix changes are tested continuous from two periods up (rings of 2 to 32 blocks, periods of 128 to 2,048 frames). The feeder reads the period once per pass, so every decision of a pass agrees however the device changes it, and counts what is queued from the ring itself (a period change during a swap once underflowed that count). While the ring is full the feeder sleeps a fraction of the period between looks for commands rather than waiting on them with a timeout (Windows ends such waits only on its 15.6 ms scheduler tick, longer than a small ring holds). The callback makes progress on every pass (a seam less than half a sample ahead, after a shuttle at 0.7×, once stopped it) and has a loop bound as a backstop (`Stats::fill_bound_hits`). Normal speed after a shuttle plays whole samples from what is heard. The test hook that holds built mixes back (`Engine::hold_pickups`) exists only with the `test-hooks` feature, which is off by default and turned on by this crate's tests. A plan with no effects and no stretched sound (nothing carrying state) needs no pre-roll at a new position, and gets none.
- **Settings changed while they are heard** (`set_live`, `Mixer::retune`): a plan that differs only in levels, pans, automation and effect settings is taken up by the running mix from the next block it renders. Every effect goes on from what it knows (filter memories, detectors, what is in the delay lines), and each stage that changed fades from its old settings to its new ones over 10 ms at its own output. Nothing is built (`Stats::builds`) and nothing gaps; a drag is heard after the ring's lead. A plan that moves, adds or removes sound, or turns on an effect that looks ahead, goes the way of `set_plan`.
- **Track meters**: the feeder takes each track's peak (after its effects) from the mixer with every block it renders (`Mixer::take_track_peaks`, no allocation) and the block carries it; the callback publishes it when it plays that block, so `Engine::track_meters()` shows what is heard, by track key (up to `METER_TRACKS`, 32).
- **Health**: `Engine::health()` reports `Stalled` (playing, no callback for 250 ms),
  `DeviceLost` and `StreamError` (from cpal's error callback, atomics only);
  `Engine::error()` reports why the feeder stopped (a source failed, a position out of range).
  `splice-audio play` exits non-zero on either.
- **Devices**: `CpalDevice` (WASAPI on Windows, ALSA on Linux; PipeWire and JACK through ALSA,
  or cpal's `pipewire`/`jack` features, not enabled; ASIO needs cpal's `asio` feature and the SDK,
  not enabled), `NullDevice` (a paced clock for tests and machines without sound, in `f32`, `i16`
  or `u16`, with controls to stall it or lose it). `realtime::devices()` lists every host's
  outputs with their channel counts and default rates.

### Recording

`record::Recorder` takes an `Input` (`CpalInput`, or a test's own) to a 48 kHz, 24-bit WAV through
a lock-free ring and a writer thread, resampling where the device has another rate. The file's
header is brought up to date every second, so a crash costs at most the last one; what the disk was
too slow for is silence of its length, and is counted. An existing file is never written over
(`new_file` takes the first free number). `Recorder::taken` says how far into the recording this
moment is, the device's own delay taken off; compared with `Engine::clock_seconds`, which has the
output's delay taken off, it gives where on the timeline each sample was spoken.

### Where each algorithm comes from

| Algorithm | Source of the maths |
|---|---|
| EQ (`dsp::biquad`) | R. Bristow-Johnson, *Cookbook formulae for audio EQ biquad filter coefficients* (the RBJ "Audio EQ Cookbook"), as the reference designs its bands; direct form I |
| Compressor and gate (`dsp::dynamics`) | D. Giannoulis, M. Massberg, J. D. Reiss, "Digital Dynamic Range Compressor Design — A Tutorial and Analysis", JAES 60(6), 2012: log-domain gain computer with a quadratic soft knee, smooth branching peak detector; written from the paper, not from FFmpeg's or the reference's code |
| De-noise (`dsp::denoise`) | The reference's own design (`audio_dsp.noise_filter`): complementary one-pole bands with power subtraction |
| Pitch-kept stretch (`dsp::stretch`, WSOLA) | The reference's own algorithm (`effects_engine._stretch_along`), after W. Verhelst and M. Roelands, "An overlap-add technique based on waveform similarity (WSOLA)", ICASSP 1993 |
| Pitch (`dsp::pitch`) | A windowed-sinc reader that jumps back by waveform similarity, after S. Roucos and A. Wilgus, "High quality time-scale modification for speech", ICASSP 1985, and the WSOLA paper above |
| De-esser (`dsp::deess`) | A shelf after A. Simper, "Solving the continuous SVF equations using trapezoidal integration and equivalent currents" (2013), turned down by a Butterworth high-pass's level |
| Reverb (`dsp::reverb`) | A feedback delay network: J.-M. Jot and A. Chaigne, "Digital Delay Networks for Designing Artificial Reverberators", 90th AES Convention, 1991 |
| Limiter (`dsp::limiter`) | Least gain over the look-ahead, one-pole release, moving mean; the true peak of BS.1770-4 annex 2 |
| Hum removal | RBJ bells at the mains frequency and its harmonics |
| Varispeed (`dsp::stretch`) | The reference's own windowed-sinc resampler (`effects_engine._varispeed`; Blackman window, cutoff following the speed), after J. O. Smith's bandlimited interpolation |
| True peak (`dsp::truepeak`) | ITU-R BS.1770-4 annex 2 (4× oversampling); Kaiser-windowed sinc interpolator (J. F. Kaiser, 1974) |
| Loudness (`loudness`) | ITU-R BS.1770-4, EBU Tech 3341 and 3342, through the `ebur128` crate (MIT) |
| True-peak limiter and normalization (`loudness`) | The reference's own algorithm (`audio_loudness.py`) |
| Pan law (`plan`) | The W3C Web Audio API's `StereoPannerNode` equal-power formulas, which the reference uses |
| Fold-downs (`layout`) | ITU-R BS.775 coefficients; FFmpeg's default stereo fold measured as an oracle (not its code) |
| Sample-rate conversion | `rubato` (MIT/Apache) through `splice-media`'s `AudioReader` |

## Verified

To run the reference's sound tests against the native mixer (from the repository root, with
`ffmpeg` on `PATH`):

```sh
cargo build --release --manifest-path native/Cargo.toml -p splice-audio
SPLICE_AUDIO_RENDERER=native/target/release/splice-audio python3 -m unittest tests.test_audio_mixing \
  tests.test_audio_effects tests.test_audio_loudness tests.test_audio_defects tests.test_render_audio_mix \
  tests.test_effects_ramp_sound
```

- **Reference conformance**: the reference's sound tests run against this crate through a
  renderer-under-test switch (`SPLICE_AUDIO_RENDERER`, `tests/audio_renderer.py`), with the same
  expectations and tolerances. Renders go through `splice-audio render`; the algorithm tests
  (EQ design, effect validation, impulse response, stretch, varispeed, memory) through
  `splice-audio dsp` and `render`; the chunking tests read the native mix in blocks of the
  patched size (`pullFrames`). Each test was run on its own with a wrapper that records whether
  it started the Rust binary. In CI (Linux job, "Sound conformance"):

  | Module | Tests | Native: pass (all start Rust) | Native: reference-only skip | Reference: pass |
  |---|---:|---:|---:|---:|
  | `test_audio_mixing` (automation to 2e-6, channel maps, 5.1, downmix, stems, isos, nested balance) | 15 | 15 | 0 | 15 |
  | `test_audio_effects` (EQ design and curves, validation, compressor curve and timing, gate, de-noise, bus, chunk independence) | 10 | 10 | 0 | 10 |
  | `test_audio_loudness` (targets within 0.2 LU, ceilings, limiter incl. the last sample, analysis, silence) | 14 | 13 | 1 | 14 |
  | `test_audio_defects` (speed-changed crossfades, phase continuity, placement, sound under transitions) | 6 | 6 | 0 | 6 |
  | `test_render_audio_mix` (tone levels of speed changes, crossfades, fades, ranges, dips, read sizes) | 7 | 7 | 0 | 7 |
  | `test_effects_ramp_sound` (stretch quality, varispeed aliasing, ramp memory, presets, freezes, split ramps) | 10 | 10 | 0 | 10 |
  | **Total** | **62** | **61** | **1** | **62** |

  Reference-only: `test_limiter_release_ends_at_the_last_program_sample` checks the reference's
  gain-stream generator (`audio_loudness._envelope_bytes`) and skips itself under the switch.
  `test_speed_changed_clips_around_the_events_per_chunk_split` keeps its call-count check of the
  reference's chunker reference-only; its tone-level checks run on both. Some tests also check
  the reference's Python and JavaScript (the EQ coefficient test compares all three). Picture
  containers (`h264`, `prores`): the native WAV is muxed by FFmpeg with the reference's audio
  encoders, so those subtests check the native mix through the same encoders.
- **Nested sequences, multicam clips and subclips** (picture and sound together): 13 reference
  tests run with the picture from `splice` and the sound from this crate
  (`SPLICE_NATIVE_SOUND=1`, `tests/renderer_under_test.py`; the `sound:` entries of
  `native/ci/conformance-picture.txt`, in CI on Linux and Windows). See the architecture
  document's "Phase 3b".
- **Not on the switch**: `test_audio_sync` (waveform sync is not ported), `test_audio_turnover`
  (interchange report text). The AAF tests run against `splice-aaf` (its own switch,
  `SPLICE_AAF_WRITER`), which reads source channels through this crate's `MediaProvider`; their
  fade test compares with this mixer when both switches are set.
- **Delivery reports**: a normalization that cannot converge under its ceiling keeps the last
  gain, envelope and measurement that were verified together (or fails the export if none held
  the ceiling); the report is then measured from the WAV as written, and a file over its
  ceiling is refused with an error before it replaces any earlier file (the limiter aims a hair under
  the ceiling for 16 and 24 bit, so rounding cannot tip a peak over). Tested at reachable and unreachable targets, in both modes,
  with ceilings from 0 to −24 dBTP (`loudness::tests::the_returned_gain_envelope_and_measurement_belong_together`,
  `export::the_report_describes_the_file_written_even_when_the_target_cannot_be_reached`).
- **Loudness by speaker**: channels are weighted by their speakers (BS.1770: LFE not measured,
  surrounds 1.41) from the program's layout or a WAV's channel mask, with FFmpeg's defaults for
  unlabelled files (three channels are 2.1); a labelled 2.1 file measures −35.0 LUFS and the same
  samples as 3.0 −15.0, as FFmpeg. Incomplete WAVs (data shorter than the header, or ending inside
  a frame) are errors.
- **Read sizes**: every native report records the largest read of the mix and how many reads were
  made; the test harness fails a patched render whose reads were not the asked size (1,300,
  2,300, 900 and 1,370 frames against 4,800/8,192 unpatched), and a Rust test checks the mix with
  effects and a stretch is sample-identical at five read patterns.
- **Rust tests**: placement to the sample at a sub-sample start and In point, linked picture and
  sound on the same samples, linear fades, linear and constant-power crossfades, exact reverse,
  routes and fold-downs, the mono pan law, stems summing to the mix (residual < 1e-6), mute and
  solo, seeks equal to playing through, stretch level and length, compressor and gate curves and
  timing, biquad responses, true-peak interpolator response per phase and at off-grid phases,
  loudness of a −18 dBFS sine and of mono (one channel, or dual mono when asked),
  normalize-and-limit, a full-scale last sample held under the ceiling in the delivered file,
  3.0/quad/4.0 files folded as the reference and unknown layouts refused, missing media inside
  a nested sequence failing an export, positions out of range and malformed WAVs as errors,
  bounded source memory over 60 s of 2× pitch-kept sound, WAV round trips.
- **Effects, levels, ducking, recording** (`tests/effects.rs`, `tests/level_duck.rs`,
  `tests/record.rs`): each effect measured with tones, noise and clicks for what it takes, what it
  leaves alone, its times and its limits; settings changed while they sound; clips brought to a
  level and measured there; the depth and the edges of a ducking; a device with another rate, a
  delay, a gap, and one that goes away.
- **Realtime** (`tests/realtime.rs`, a counting global allocator that counts the device thread
  only, on `NullDevice`). Engine, device and test run on one stepped clock (`clock`, feature
  `test-hooks`): it stands still while any of their threads works and goes on once all wait, so a busy
  machine makes nothing late, and a block the feeder hands over too late, loses or stalls on is
  heard as on any machine (one test does each of these). Two play on the system's clock, where the threads run beside each
  other as for a user: silence is allowed there if the engine counts it, a wrong sample is not, steadily
  or while the mix changes, nor a wait that takes much longer than asked.
  0 allocations in the callback, for `f32`, for a 6-channel 16-bit device
  asking 4,096 frames at a time and for unsigned 16-bit; no underrun in 1.5 s of steady play,
  282 callbacks; clock within 15 ms of the time played; meters 0.354 peak / 0.249 RMS for a centred
  0.5 sine; with 120 ms of output latency, pause holds the position heard at that moment (no
  jump) and play resumes from it; a stalled device stops the clock within one period and is
  reported, as is a lost one; a feeder failure is reported; seek, 2× reverse, 4× forward and
  scrub move the clock as expected (a few underruns, at the transport changes); a 5.1 program on
  6 and on 2 device channels. One callback pops at most the ring's capacity plus two blocks: with a
  thread refilling the ring with stale blocks as fast as it can, no callback dropped more than 4
  (the previous code dropped 280 in one call). Devices with more than 64 channels are refused at
  start; a 64-channel 16-bit device plays without allocating.
  Through `cpal` on ALSA's `null` PCM the stream opens and runs; that PCM is not paced (it asks
  for samples as fast as it can), so its underrun count means nothing; the feeder rendered about
  46× real time for one clip there.
- **Speed**: 60 s of an 8-track program with fades, per-track EQ and compressor and master EQ
  and compressor mixes in about 3 s per pass on a loaded 20-thread host (load 14), about 20× real
  time; a program pass of measurement is 0.6 s per minute of stereo; peak memory 31 MB.

## Not done yet, and not verified

- **Not verified on real devices**: no sound hardware on the development host (WASAPI,
  PipeWire, JACK, multichannel interfaces, latency figures on hardware, ASIO). Windows is
  built and its tests run in CI only.
- **Recording from a real microphone**: `CpalInput` is built for Linux and Windows and has
  never met one (none could be used where it was made; it has run only on ALSA's `null` device). The placement is measured in a stand-in room: a loudspeaker heard by
  a microphone, 65 ms of delay between them, 0.02 ms off. macOS asks for leave to use a microphone
  only for a bundle that says why (`NSMicrophoneUsageDescription`), and there is no bundle yet.
- **Clocks of two devices**: a microphone whose clock runs apart from the output's by 50 parts in a
  million is 0.18 s off after an hour; nothing corrects it. A take lies right on average.
- **Multi-stream sources**: `splice-media` opens a file's default audio stream only, so
  `audioStream` selection and the reference's mixing of several streams are not done (a warning is
  logged).
- Nested sequences mix without
  the child limiter the reference applies.
- **Speaker layouts** beyond front, centre, LFE, back, side, back-centre and left/right of centre
  are refused rather than folded.
- **WAV** files over 4 GiB (RF64) are neither written nor read: an export that would pass the
  limit stops with an error naming it.
- **Sync** (waveform and timecode double-system sync, `audio_sync.py`) is not ported.
- **AAC delivery** and its peak-safe re-encode belong to the encoder slice.
- **Seeks inside a stateful event**: effects and stretches restart at the pre-roll point, so a
  seek into a stretched clip or a compressor's release can differ from playing through by the
  state the pre-roll did not rebuild (within the tone-level tolerances; not sample-identical).
- **Performance work**: per-event pan and envelope maths are per sample; decoding is single
  threaded per source.
- **Silence after a seek or play** (follow-ups): the ring's producer cannot take queued blocks back
  out, so a new position waits for room. These cases begin with, or contain, silence:
  - a seek or play from a full ring (the callback after it is silent);
  - a seek while a mix change is at its seam;
  - a seek after a reverse shuttle (the new position keeps the rate);
  - a callback much longer than the last period right after a seek;
  - a seek and trim with no time to refill.
  A second queue for a new position's first blocks was tried and taken out again: it closed some
  of these cases and opened others (silence where the old position used to play on).
