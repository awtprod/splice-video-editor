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
| `plan` | The sequence as events, one per audible clip (`render_movie._audio_events`): placement, static level, envelope (clip volume keyframes, track volume automation, fades, retimed fades, crossfade and dip legs, picture dips), pan (static or automated), channel map, mono tracks, speed, clip effects, nested output stages. Track plans (fader, pan, automation, mute, solo, effects, 5.1 route, stem). Split pieces of a speed-changed clip join into one event, so a stretch never restarts at a cut. |
| `mixer` | Pulls output samples for any range, block by block: events → track buses (track effects on each track's sum) → master (EQ, compressor) → output layout. Sequential reads continue every state; any other position resets and pre-rolls. |
| `dsp` | `biquad` (RBJ cookbook, direct form I in `f64`), `dynamics` (feed-forward compressor and gate after Giannoulis, Massberg and Reiss 2012, linked peak detection), `denoise` (three complementary bands), `fx` (validation with the reference's bounds and messages; chain order de-noise, gate, EQ, compressor), `stretch` (the reference's WSOLA with transient heads, and its windowed-sinc varispeed, as streams), `truepeak` (4× oversampled peak). |
| `loudness` | BS.1770-4 / EBU R128 measurement (integrated, range, momentary and short-term maxima, true peak), normalization to a target (linear, or linear then limiting), and the reference's true-peak limiter (0.25 ms windows, held, lookahead, 1.5 ms attack, 60 ms release; bit-exact where it does not act; verified and retried). |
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
  track's pan automation), clamped.
- Transitions: dissolve and wipe crossfade (the incoming clip pre-rolled by the part before the
  cut, the outgoing one playing on under it), a dip fades out before the cut and in after it;
  `audioTransition` overrides. Linear (constant gain) or `sin(π·x/2)` (constant power).
- Mute, solo (any solo mutes every unsoloed track), disabled clips, `embeddedAudio: false`,
  `renderOptions.mutedTracks.audio`.

### Channels

Stated in `layout.rs`, nowhere else:

- A source to the clip's signal: mono stays mono (placed by the pan law); stereo as is; 5.1
  `Lo = L + 0.7071·C + 0.7071·Ls` (LFE dropped, no normalization), 7.1 with both surround pairs;
  other counts take the first two channels. Channel maps `left`, `right`, `mono`, `swap`; a mono
  track sums `0.5·L + 0.5·R`.
- A track into 5.1: front `L R`; centre and LFE `0.7071·(L + R)`; surround `Ls Rs`.
- 5.1 to stereo (`5.1-downmix`, BS.775 without LFE), stereo to mono `0.7071·(L + R)`.
- A program on a device: in order when the device has the channels; 5.1 folded on a stereo
  device; stereo folded on a mono one; mono on both sides of a stereo one; extra channels silent.

### Offline render and the engine

`render::PcmSource` is the pull API: `rate()`, `layout()`, `frames()`, `seek(frame)`, and
`read(&mut [Vec<f32>]) -> frames` (planar `f32`, any block size). `MixSource` implements it for a
sample range of a mixer at any rate and layout. To deliver the finished program, measure first
and wrap: `let f = loudness::finish(&mut mix, ceiling, normalization)?;` then read
`loudness::Finished::new(&mut mix, f.runs, f.gain_db)` (it is a `loudness::Program`). The
integrator's `AudioSource` (in `splice-engine`, being written in parallel) plugs in by forwarding
its read to `PcmSource::read` and its sample format and layout to `rate()`/`layout()`; the
encoder pulls as fast as it likes. `export_span` gives the sample range of a timeline range
snapped to frames as the reference does.

### Realtime

- **Device callback** (`realtime::Callback::fill`): pops ready blocks (256 frames, up to 8
  channels, a fixed-size `Copy` struct) from an `rtrb` ring, drops blocks of a stale generation,
  maps channels, counts underruns, publishes the clock through a seqlock of atomics and meters
  (peak via `fetch_max` on `f32` bits, 300 ms RMS) per device channel. No allocation, lock or
  system call.
- **Feeder** thread: owns the `Mixer`, takes transport commands from a channel and keeps the ring
  full. Play at rate 1 renders sequentially. Shuttle (any rate from −16 to 16, J/K/L) reads the
  timeline at the rate from quarter-second chunks rendered forward (pitch follows the rate, as a
  tape shuttle does). Scrub plays a 60 ms grain with 2 ms ramps. A seek bumps the generation; the
  first block of the new position is heard within one block of rendering.
- **Clock**: each block carries its first frame's timeline position and step; the callback adds
  the device's output latency (cpal's playback minus callback instant), so `Engine::clock()` is
  the sample being heard now. The picture follows it.
- **Devices**: `CpalDevice` (WASAPI on Windows, ALSA on Linux; PipeWire and JACK through ALSA,
  or cpal's `pipewire`/`jack` features, not enabled; ASIO needs cpal's `asio` feature and the SDK,
  not enabled), `NullDevice` (a paced clock for tests and machines without sound).
  `realtime::devices()` lists every host's outputs with their channel counts and default rates.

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
  expectations and tolerances. In CI (Linux job, "Sound conformance"):

  | Module | Native | Reference |
  |---|---|---|
  | `test_audio_mixing` (automation to 2e-6, channel maps, 5.1, downmix, stems sum to the mix, isos, nested balance) | 15/15 | 15/15 |
  | `test_audio_effects` (EQ curves to 0.3 %, compressor static curve and timing, gate range, de-noise, track bus) | 10/10 | 10/10 |
  | `test_audio_loudness` (every target within 0.2 LU, ceilings, limiter, analysis, silence) | 12/12, 1 skipped | 13/13 |
  | `test_audio_defects` (speed-changed crossfades, phase continuity, placement independent of other clips, sound under picture transitions) | 6/6 | 6/6 |
  | `test_render_audio_mix` (tone levels of speed changes, crossfades, fades, ranges, dips) | 6/6, 1 skipped | 7/7 |
  | `test_effects_ramp_sound` (ramp presets with clicks on the curve, freezes silent, a split ramp sounding as whole, varispeed pre-roll) | 10/10 | 10/10 |

  Skipped under the switch, because they test the reference's internals: the chunk-split count
  (`_render_audio_chunk`) and the limiter's gain-stream length (`_envelope_bytes`). Picture
  containers (`h264`, `prores`): the native WAV is muxed by FFmpeg with the reference's audio
  encoders, so those subtests check the native mix through the same encoders.
- **Not on the switch**: `test_audio_sync` (waveform sync is not ported), `test_audio_turnover`
  (interchange report text), the AAF tests (`aaf.consolidated` is interchange, phase 6:
  extraction of source channels to BWF is not a mix).
- **Rust tests**: placement to the sample at a sub-sample start and In point, linked picture and
  sound on the same samples, linear fades, linear and constant-power crossfades, exact reverse,
  routes and fold-downs, the mono pan law, stems summing to the mix (residual < 1e-6), mute and
  solo, seeks equal to playing through, stretch level and length, compressor and gate statics,
  biquad responses, true peak of a 45° quarter-rate tone, loudness of a −18 dBFS sine,
  normalize-and-limit, WAV round trips.
- **Realtime** (`tests/realtime.rs`, a counting global allocator that counts the device thread
  only, on `NullDevice`): 0 allocations in the callback; 0 underruns in 1.5 s of steady play,
  282 callbacks; clock within 15 ms of the wall clock; meters 0.354 peak / 0.249 RMS for a centred
  0.5 sine; seek, pause (clock holds), 2× reverse, 4× forward and scrub move the clock as
  expected (3 underruns, at the transport changes); a 5.1 program on 6 and on 2 device channels.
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
- **Multi-stream sources**: `splice-media` opens a file's default audio stream only, so
  `audioStream` selection and the reference's mixing of several streams are not done (a warning is
  logged).
- **Multicam** sound is not mixed (reported in the plan's notes). Nested sequences mix without
  the child limiter the reference applies.
- **Sync** (waveform and timecode double-system sync, `audio_sync.py`) is not ported.
- **AAC delivery** and its peak-safe re-encode belong to the encoder slice.
- **Seeks inside a stateful event**: effects and stretches restart at the pre-roll point, so a
  seek into a stretched clip or a compressor's release can differ from playing through by the
  state the pre-roll did not rebuild (within the tone-level tolerances; not sample-identical).
- **Performance work**: per-event pan and envelope maths are per sample; decoding is single
  threaded per source.
