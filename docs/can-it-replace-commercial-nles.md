# Can Splice replace Premiere, Resolve or Final Cut Pro?

A short, candid answer for independent filmmakers, based on what has been built and tested so far. It is about the **native editor**, whose newest public version is [0.2.0-alpha.2](https://github.com/awtprod/splice-video-editor/releases/tag/v0.2.0-alpha.2). The older Electron and Python application has [its own section](#the-reference-application) below.

## The short answer

**Not yet as your only tool, and not on a deadline.** The native editor is an alpha. With 0.2.0-alpha.2 you can take a short film from camera files to a master: cut it, bring log footage into the sequence's colours, grade it with primaries and with corrections that follow a face or a window, balance and clean up the sound, set titles and a credit roll, and deliver ProRes, DNxHR, H.264 or HEVC. Heavy 4K has a reduced playback resolution and proxies.

What keeps it from being the one tool you rely on is mostly **proof**: it has been tried on one real Windows desktop, and hardly by anyone but its tests otherwise, nobody has judged its sound by ear, and few of its files have been opened in the programs they are made for. Then there are things you would miss: plug-ins and, until the next version, transcription.

A realistic way to use it today: **try it on a copy of a project, cut in it, and finish or check in Resolve or Premiere** through the interchange routes.

## Where it is ready (with stated limits)

- **Cutting.** Source monitor with marks, insert, overwrite and append; ripple, roll, slip, slide and a trim mode; linked sound, locks, sync locks, snapping, markers, match frame; nested sequences and multicam with up to 9 angles.
- **Everyday edits.** Copy, paste, duplicate and paste attributes, also between projects; right-click menus; freeze, reverse and replace; dissolves, wipes, pushes, slides and dips edited on the timeline; sequence settings that can change later; files dropped from the file manager.
- **Dialogue and mix.** Fades, boost, de-noise, gate, EQ, compressor, hum removal, de-esser, pitch, echo, reverb and limiter on clips and tracks, volume and pan automation, a loudness meter; clips brought to one loudness, music turned down under speech, voice-over recording. **Isolate voice** takes noise, music and room out from behind a voice, and **Separate music** gives voice, drums, bass and the other instruments a level each. Both run on your computer's processor with a model you fetch once (9 and 304 MB): in tests a voice as loud as what was around it came out 14 dB above what was left of room noise and 12 dB above what was left of music, 17 dB with the larger model. A minute of sound took one to three seconds for the voice and 40 to 90 seconds for the music. Nobody has judged them by ear on a film. Playback and export share the same processing.
- **Speed.** Media are decoded in the program and drawn on the graphics card, so most footage plays from the originals. On the test machine three layers of graded 1080p ProRes played with about 9 frames in 10 shown; the limit was decoding on a shared processor. [Measurements](../native/README.md)
- **Heavy footage.** For 4K from phones and mirrorless cameras: playback at full, half or quarter resolution, or chosen automatically; and proxies made in the background, in half or quarter size, with one switch between them and the originals. Exports always use the originals.
- **Picture.** Keyframes with easing, masks, chroma key, blend modes, speed ramps, stabilisation, titles, captions, adjustment clips. Also blur, sharpening, film grain, mosaic, glow and vignette on clips and adjustment clips; flip, lens correction, luma key and drop shadow on clips; and noise reduction on clips: it measures the clip, works within the frame and over the frames next to it, and beat FFmpeg's two denoisers on nearly all test films ([how much](../native/splice-engine/README.md#noise-reduction)).
- **Titles and captions.** Any typeface on the computer, with outline, shadow and box; titles move, scale and fade with keyframes like any clip; credit rolls and crawls, in two columns, from a text file or a spreadsheet; looks to save and use again, with fields to fill in; captions burned into an export in a look of your own.
- **Colour.** Wheels, highlights, shadows and vibrance, curves, five of them by hue, brightness or saturation, auto balance, matching one shot to another, `.cube` and saved looks, and four scopes. Also an input colour for log footage (Sony, Panasonic, Canon, ARRI, Apple, Blackmagic, Fujifilm, Nikon and DJI), HLG and PQ, applied before the grade; secondary corrections on a colour range, a window or both, which can also hide what they select (a face, a number plate) by a blur or a mosaic, and tracking for their windows and for masks. The program monitor and the export are drawn by the same engine.
- **Delivery.** ProRes, DNxHR and FFV1 on any machine. H.264 and HEVC (and, after 0.2.0-alpha.2, AV1) through the graphics hardware, Windows' own H.264 encoder, or an FFmpeg you installed ([how](../README.md#h264-and-hevc)). After 0.2.0-alpha.2, image sequences in Rec. 709: PNG (also transparent), 16-bit TIFF, 10-bit DPX with timecode, and OpenEXR. Quality or bit rate, ready-made presets, a render queue that works while you edit (and, after 0.2.0-alpha.2, is still there after a crash), HDR masters in PQ and HLG, loudness targets with a true-peak ceiling.
- **3D camera and corner pin.** After 0.2.0-alpha.2. Splice finds out how a shot's camera moved; you click points on the floor, and titles, pictures and clips then stand or lie in the shot and stay there. On rendered scenes with a known camera its path was right to 0.1–1.4 % of its length and its direction to 0.12°; four real shots of 2.6 to 8 s were solved, two of them only roughly, and none of them showed which lens it was taken with; Splice says both. A picture's four corners can be pinned to a screen, a sign or a road, by hand or going along with it: within 0.5 pixels on average and 1.8 at worst in a 960-wide picture (4 under heavy grain), on rendered walls and floors. [How to use it](../native/splice-app/README.md)
- **Blackmagic RAW.** `.braw` files play and export with the library you have from DaVinci Resolve or the free Blackmagic RAW installer; Splice finds it by itself. Tried with real clips of one camera, a Blackmagic Cinema Camera 6K, on one Windows computer: 4K played at half size without a dropped frame there, and exports had every frame and the sound. [Camera RAW](camera-raw.md)
- **RAW settings.** ISO, exposure, white balance, tint, colour space, gamma and highlight recovery of a RAW clip, as far as its decoder takes them; a white balance picker for CinemaDNG; proxies made with a clip's own settings, and the camera's own proxies. Every setting is taken by real Blackmagic RAW clips, but none has been compared with Resolve's; the other formats were tested with synthetic files only. [Camera RAW](camera-raw.md#raw-settings-in-the-native-editor)
- **An assistant.** A chat that does what you describe, from importing to export and handover, also by what is said, on your own key or a model on your computer; Claude Code and other programs can use the same tools. [The assistant](assistant.md)
- **Transcripts.** Speech to text on your computer, and cutting by it: words, hesitations, repeats and pauses, quotes, captions. It is wrong now and then: 92 % of a fluent speaker's words were right in a small English test, 74 % of a halting one's, and it misses a third of the “um”s of the one and six in ten of the other's. It does not tell speakers apart. [Transcripts](transcripts.md)
- **Exchange.** Premiere projects open and save back into the original; Resolve projects open read-only and new ones can be added to a disk library; FCPXML, Final Cut Pro 7 XML, EDL and OTIO go both ways; AAF goes to sound post. Each lists what it could not carry.
- **Your media stays put**, and every write is refused over a file the project reads.

## Where it is behind

- **Verification.** This is the largest gap. Windows is tested by CI on a software graphics card, and was tried on one real desktop with a real card, where nobody could judge the sound. No Splice AAF has been opened in Pro Tools, Fairlight or Nuendo, no Premiere project saved back by the native editor has been checked in Premiere, and of all RAW formats only Blackmagic's has been tried with files from a real camera.
- **4K without proxies on a modest computer** drops frames at full resolution, and 4K at 60 frames a second does not play in full on the test machine, which has only integrated graphics. Use a reduced playback resolution or proxies.
- **Sound.** No plug-ins, and voice-over recording has not been tried with a real microphone. This is the least tested area: it is checked by measurement, not yet by ear.
- **Tracking is young.** It follows place, size and rotation, stops and says so when it loses the thing, and is corrected by hand from the frame where it went wrong. A quiet talking head is followed from one start. In a conversation with turning heads expect to start again every 1.5 to 3 seconds, in lively shots every 0.5 to 1 second; the last 0.2 to 0.4 seconds before it stops are often off, by up to 40 % of the window. Players, runners, turning wheels and water are lost after a few frames. On 89 windows in real footage none was followed wrongly without a word, but it can happen: with a look-alike, or a pattern that jumps by one repeat. Check a cover that follows a face to its last frame. A mask is not bent in perspective, and a person is not outlined. No ACES. HDR is previewed on an SDR display.
- **3D camera tracking** needs a camera that goes past things that stand still. Where most of the picture moves by itself (a crowd, water, leaves) it refuses or says the result is only roughly right: choose a range, or put a mask over what moves. A take can have up to 3,600 frames, fewer when what is seen changes fast. A second shot in the range is refused, but a dissolve into one is not noticed. Over flat ground or along a wall a shot does not show the lens, and the floor can be tilted; Splice says so: type in the focal length. Going straight at a bare wall is taken for a zoom. Corners that follow a screen go with a page that scrolls on it. Nothing in the shot passes in front of what you put there unless you mask it. There are no shadows and no 3D models. Other programs do not get any of it: the exchange report says so for each clip.
- **Transitions.** After 0.2.0-alpha.2, fifteen kinds (dissolves, wipes, irises, a clock, a whip pan, a zoom, a light leak, a wipe by a picture of yours, dips to a colour) and no plug-ins for more. Exchange files carry the nearest plain one.
- **Stabilisation** can go wrong on plain walls with people passing, on long pans and under changing light: check the result.
- **Packages are unsigned** on Windows, so SmartScreen warns. There is no macOS build.

## What is missing

- Motion graphics beyond moving titles.
- Image sequences as footage (they can be exported), DCP, IMF, Dolby Vision and embedded CEA-608/708 captions.
- Transcripts that name who speaks.
- Plug-ins (OpenFX, VST), output to a reference monitor, control surfaces.
- Shared projects, Resolve network libraries, Blackmagic Cloud, writing `.drp` files.

## The reference application

The Electron and Python application at the root of the repository, which the native editor is built from and tested against. It is frozen, and not in the native editor's releases. What follows was written for it. Details are on the other pages in [docs](../README.md#documentation).

### The short answer for the reference application

**Not yet as your only tool, and not on a deadline.** Splice can already cut a short, a documentary or a feature-length timeline, finish primary colour and dialogue, and deliver ProRes, DNxHR, H.264 and HDR10 masters. Its strongest point is that it hands work to and from Premiere, Resolve and other NLEs without dropping things silently. But no release contains its current version, several important paths have been verified only by its own tests rather than in the other applications, and some tools that commercial NLEs take for granted are missing.

A realistic way to use it today: **cut in Splice, and finish or check in Resolve or Premiere**, using the interchange routes, with your camera originals kept where they are.

### Where Splice is ready (with stated limits)

- **Editorial.** Three- and four-point editing, ripple and roll, slip and slide, J/L cuts on linked picture and sound, clip enable/disable, lift and extract, inclusive In/Out marks, drop-frame timecode. Marks, splits, ripple trims, nudge, slip, slide, deletes, markers and navigation have keys; roll edits and transitions still need the mouse, and there is no match frame. [Editing](editing.md)
- **Feature-length timelines, as measured.** On a 4,040-item cut (2,000 linked shots, 2 h 36 min) at a working zoom, a ripple trim, slip, slide or ripple delete reaches the screen in about 40–140 ms, a nudge or split in 20–70 ms, a clip drag in about 15–45 ms per pointer move, and playback with a clip selected runs at 45–60 fps. At 10,040 items (6 h 20 min) a ripple trim takes about 70–140 ms and a drag 25 ms per move. Saving to Premiere takes about 1.6 s at 4,040 items and 3.5 s at 10,040 (about 4.3 s from Ctrl+S to the file). These were measured in headless Chromium with software rendering on a shared 20-core Linux machine; a desktop with a GPU will differ. The 20,000-item, 12-hour figure is the export limit ([Delivery](delivery.md#limits-and-scratch-space)), not a measured editing size. [Editing](editing.md#feature-length-timelines)
- **Organising.** Bins and sub-bins, subclips, scene/shot/take/reel/camera metadata, colour labels, nested sequences, multicam with up to 9 angles and a live multi-angle monitor. [Multicam, nesting, subclips and bins](multicam-nesting-bins.md)
- **Premiere round trip.** Splice opens and saves `.prproj` files and keeps the native objects it cannot edit. Its tests compare timing with Adobe-authored reference projects. [Interchange](interchange.md)
- **Turnover.** FCPXML, FCP 7 XML, EDL and OTIO export and import, with a report of everything each format cannot carry and a turnover package. Premiere imported Splice's FCP 7 XML and OTIO, and Resolve imported its FCPXML, with the cuts frame-exact in the files checked.
- **AAF for sound post.** An AAF linked to the original files, or consolidated as mono Broadcast WAVs with handles and the original source time, with clip gain, fades, crossfades, clip pan and source timecode, and a report of what AAF cannot carry. Verified with an independent AAF reader (pyaaf2) and container parser (olefile), to the sample; **not yet opened in Pro Tools, Fairlight or Nuendo**. [Interchange](interchange.md#aaf-for-sound-post)
- **Opening Resolve projects.** `.drp` files and disk libraries open read-only, with a per-clip list of what was left out.
- **Primary colour.** Lift/gamma/gain/offset, curves, hue vs saturation, LUTs up to 65-point, adjustment clips, four scopes, and a monitor measured to stay within about 2 codes of a ProRes export on the test patches. [Colour finishing](color.md)
- **Dialogue finishing and delivery loudness.** EQ, compressor, gate and de-noise that match between preview and export; BS.1770 loudness targets; a 4× oversampled true-peak limiter; 5.1; stems. [Audio finishing](audio.md)
- **Masters.** ProRes (all profiles, including 4444 XQ with alpha), DNxHR in MXF, H.264, HEVC Main 10 with HDR10 metadata, AV1, image sequences, a render queue that survives restarts, and cancels that clean up after themselves. [Delivery](delivery.md)
- **Your media stays put.** Link camera originals in place; Splice copies nothing unless you ask it to.

### Where Splice is behind

- **No current release.** Its Windows installer exists and passes CI, but the only release of this application, v0.1.0, predates most of the features described here (the 0.2.0 alphas are the native editor). Builds are unsigned, so Windows SmartScreen warns. macOS gets an unsigned portable build and has no CI. [Windows](windows.md)
- **Verification in the other applications is incomplete.** Projects written by the current Resolve library writer had not yet been opened in Resolve when it merged. No AAF from Splice has been opened in Pro Tools yet; a sample package is waiting for that check. The latest FCP 7 XML position and scale changes have not been re-checked in Premiere. Resolve has not been tried with mixed-frame-rate FCPXML, and an early OTIO file failed in Resolve. [Interchange](interchange.md#known-limits)
- **Camera RAW beyond CinemaDNG is unproven.** BRAW, R3D, ARRIRAW, Canon, Nikon and Sony RAW import with sound and metadata, but their pictures need the vendor's decoder, and that path has been tested only with mock decoders and header fixtures, never with a real camera file. The built-in CinemaDNG developer is pure Python and slow (about 0.6–2.4 s per 1080p frame). [Camera RAW](camera-raw.md)
- **Colour is primaries only.** No secondaries or qualifiers, no tracking, no video noise reduction, no ACES, no HDR display path (HDR is previewed tone-mapped on SDR). Scopes read the 8-bit preview, not the export.
- **Audio monitoring is stereo only**, even when you deliver 5.1.
- **Speed.** It is a browser-based editor with a Python and FFmpeg render engine, with no GPU acceleration. Hardware encoders are detected but no successful hardware encode has been verified. Expect a graded export to run at about real time or slower: on a 20-core machine, a 10-minute 1080p cut (120 linked shots from 20 Mbit/s H.264, a grade on every third shot, a LUT on every sixth, 18 dissolves and 3 titles) took about 12½ minutes with the YouTube 1080p preset (x264 medium, CRF 18) and about 10¾ minutes as ProRes 422 HQ (both projected from partial runs). That is roughly 3× (H.264) and 1.8× (ProRes) the time FFmpeg alone takes to encode the same footage. Plain cuts of fast-decoding sources are quicker: 10 minutes of H.264 in about 2¾ minutes (`tests/delivery_bench.py`).
- **Runs as a local web app.** The editor UI is a Chromium window talking to a local server. It is designed for one person on one machine; there is no shared-project or multi-user workflow.

### What is missing

- Titling beyond basic text titles; motion graphics; compositing beyond keys, masks and blend modes.
- Motion tracking (masks are positioned by hand and keyframed).
- DCP and IMF packaging (Splice makes source masters for a separate packaging tool), Dolby Vision, embedded CEA-608/708 closed captions.
- Automatic transcription or other AI-assisted tools (the native editor has [transcripts](transcripts.md) and an [assistant](assistant.md)).
- Third-party plug-ins (OpenFX, VST and the like), external video output to a reference monitor, and control surfaces.
- Collaboration: shared projects, bin locking, cloud libraries. Resolve network (PostgreSQL) libraries and Blackmagic Cloud are not supported.
- Writing `.drp` files (Splice writes Resolve projects into a disk library instead).

## The licence

Splice, this reference application and the native editor alike, is licensed under the Apache License 2.0; third-party components keep their own licences. See [License](../README.md#license) and `NOTICE`.
