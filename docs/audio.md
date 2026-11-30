# Audio finishing

Splice can take dialogue from cut to a delivered mix: clip and track effects, volume and pan automation, double-system sync, loudness measurement and normalization, a true-peak limiter, 5.1, and stems. It is an editor's mixing toolset, not a DAW. Live preview is stereo only, even when you deliver 5.1.

## The Audio workspace

The Audio workspace works on the selected clip (a selected picture with linked sound hands over to its sound; a camera clip with its own sound stays selected), or with nothing selected, on the sound under the playhead.

- Clip fades and crossfades, clip level and pan, track level, mute, solo and pan, and metering of the preview bus.
- Per track: a **Stem** name (Dialogue, Music, Effects or your own), **Channels** (stereo or mono), its **5.1** placement (L/R, Centre, LFE, Ls/Rs), **Effects** and **Automation**.
- **Analyze program** measures the program through the export path: integrated loudness, loudness range, maximum momentary and short-term loudness, and true peak (4× oversampled, BS.1770).

Embedded audio uses the container clock. If a camera starts recording sound after picture, the corresponding interval is silent in the master, edit proxy, audition, waveform and consolidated sound. FCPXML and XMEML refer to the original A/V asset. A source offset therefore includes its leading silence. FCPXML preserves audio edits as rational times and XMEML carries their sample position in Premiere ticks.

## Effects

Clip effects are set in the Inspector. Track and master effects are set in the Audio workspace. The same processing runs in the browser preview and in the export; the test suite compares them sample by sample.

- **EQ:** parametric bands (high-pass, low-pass, low shelf, high shelf, bell) with a response curve. Presets: *Dialogue clean-up*, *De-ess band cut*, *Music under dialogue* (presets replace the bands).
- **Compressor:** threshold, ratio, attack, release, knee, make-up.
- **Gate / expander:** threshold, range, ratio, attack, release.
- **De-noise:** reduction and noise floor.

## Automation

Track volume and pan can be automated. Each track's **Automation** button shows its lanes.

## Syncing double-system sound

**Edit → Sync picture to sound…** lines up separately recorded sound with camera clips, by waveform or by timecode.

- Waveform sync compares the camera's scratch track with the recorder file. You can sync a batch; files with no match are reported as unmatched.
- Long takes are checked for clock drift. A take whose devices drift apart is refused rather than synced wrongly, and a take whose shared passage is too short to measure is left for you to confirm.
- A very repetitive signal (a steady tone, for example) can have several equally good offsets. Splice then refuses rather than guess.

## Delivery: loudness, limiter, channels and stems

In **Export video**, the **Audio** section has:

- **Loudness:** Off (the default; normalization is opt-in), −14 LUFS (streaming), −16 LUFS (podcast, mobile), −23 LUFS (EBU R128 broadcast), −24 LUFS (ATSC A/85 broadcast), −27 LUFS (cinema, dialogue-led), or a custom target from −36 to −8 LUFS. Loudness is measured in two passes.
- **Method:** *Gain only* (no change to dynamics; stops at the true-peak ceiling and reports any shortfall) or *Gain, then true-peak limiting* (reaches the target).
- **Limiter** with a **Ceiling** from −24 to 0 dBTP, on by default at −1 dBTP. It measures peaks on a 4× oversampled copy of the program.
- **AAC in MP4.** AAC encoding can push the decoded peak above the ceiling (up to about 2 dB on the test programs). By default Splice keeps the program's loudness, reports the decoded peak, and warns when it is over. **Keep decoded AAC under the ceiling** lowers the whole program in 0.5 dB steps until the decoded peak fits, and reports how much. A range export can land on a different step from the full export.
- **Channels:** Stereo, 5.1 (L R C LFE Ls Rs, SMPTE order), or a 5.1 mix delivered as a stereo downmix.
- **Deliver:** the program with the picture, or **stems and mix as WAV files** (ZIP, no picture). Stems, and optional per-track iso WAVs, are full-length, sample-aligned 32-bit float WAVs taken before the master compressor and limiter. The finished mix is a 24-bit WAV.

Because stems are taken before master dynamics, the stems may not sum exactly to the finished mix when the master compressor or limiter is working. The report says so.

## Turnover

The turnover report lists audio settings that another application will have to rebuild (effects, automation, routing). Deliver it alongside the interchange files. See [Interchange](interchange.md).

### AAF for the mixer

For Pro Tools, Fairlight or Nuendo, add an **AAF** to the render queue's **Turnover package…** (or, linked only, tick AAF in **File → Export timeline…**). See [AAF for sound post](interchange.md#aaf-for-sound-post) for every option and what is verified.

- **Consolidated with handles** (what most mixers ask for): one mono 24-bit Broadcast WAV per source channel for every used stretch of each source, with handles (default 2 s) wherever the source has them. Each WAV's `bext` TimeReference holds its original source time, so the DAW shows original timecode.
- **Linked**: the AAF points at the original files. Pro Tools links WAV and AIFF only, so use this for double-system recorder files.
- What travels from the mix: clip level and volume keyframes, multiplied by the track level and track volume automation into each clip's gain (AAF clip-gain breakpoints; the DAW faders stay at 0 dB); fades as fade transitions (a dissolve to silence, as Media Composer and Premiere write them), or in the gain envelope; crossfades as AAF transitions; clip and track pan on mono sources (on the track when the whole track shares one pan).
- What does not travel: clip, track and master effects (EQ, compressor, gate, de-noise), stems, 5.1 routing, mute and solo, speed changes and reverse (such clips are written forward at normal speed and listed). Deliver stems for reference when the mix matters.
- Stereo sources arrive as two mono tracks (`A1 L`, `A1 R`), 5.1 sources as six (L R C LFE Ls Rs).

## How it was verified

From the audio-finishing PR (#14), on generated test media in Chromium:

- All five presets and a custom −20.5 LUFS target landed within 0.001 LU of the target.
- At a −2 dBTP ceiling, an independent 4× SoX measurement read −2.05 dBTP for WAV and ProRes MOV.
- Browser EQ differed from the rendered impulse response by at most 0.000005 dB; compressor, gate and de-noise matched the export to within about 6e−8.
- Waveform sync was within 2 samples over offsets from −9.6 s to +9.95 s at 48 kHz.
- Three stem groups summed to the mix with a residual about 117 dB below peak.

These tests do not establish compliance with a broadcast delivery specification, listening-panel quality, or compatibility with a particular recorder, surround monitor controller or other NLE.

## Known limits

- AAF export has been verified with an independent reader (pyaaf2), not yet in Pro Tools, Fairlight or Nuendo. Stereo balance on stereo sources and all audio effects are not in the AAF.
- Live preview is stereo. 5.1 can be exported and measured, not monitored.
- Stems are pre-master-dynamics, so they may not null against a limited mix (reported).
- Default AAC can overshoot the ceiling after encoding (measured, reported and warned about).
- Waveform sync refuses repetitive signals with ambiguous offsets.
