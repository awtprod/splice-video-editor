# Splice

Splice is a video editor for Windows and Linux. It cuts, grades, mixes and delivers on your own machine, plays most camera originals directly, without building proxies first, and exchanges work with Premiere Pro, DaVinci Resolve and other editors.

This is the **native editor**: one Rust program that decodes with FFmpeg's libraries and draws on the graphics card. Its newest public version is **[0.2.0-alpha.5](https://github.com/awtprod/splice-video-editor/releases/tag/v0.2.0-alpha.5)**. The older Electron and Python application it is being built from is still in this repository, as [the reference application](#the-reference-application).

> **Status: alpha.** It is for testers. Work on copies of Premiere and Resolve projects, keep copies of what matters, and read [what it lacks](#what-it-lacks) before relying on it for paid work.

## Contents

- [Install 0.2.0-alpha.5](#install-020-alpha5) · [What it does](#what-it-does) · [What it lacks](#what-it-lacks)
- [H.264 and HEVC](#h264-and-hevc)
- [Can it replace commercial software?](#can-it-replace-commercial-software)
- [The reference application](#the-reference-application)
- [License](#license) · [Included materials](#included-materials)
- [Documentation](#documentation) · [Contributing and tests](#contributing-and-tests)

## Install 0.2.0-alpha.5

Download from the [release page](https://github.com/awtprod/splice-video-editor/releases/tag/v0.2.0-alpha.5). FFmpeg's libraries come with every package. A graphics card with a Vulkan or DirectX 12 driver is expected.

| System | File | How |
|---|---|---|
| Windows 10 (1809 or later) and 11, x64 | `Splice-0.2.0-alpha.5-windows-x64-setup.exe` | Run it. It installs for you alone, without administrator rights, unless you choose all users |
| Ubuntu 24.04+, Debian 12+ (amd64) | `splice-video-editor_0.2.0-alpha.5_amd64.deb` | Open it in your software installer, or `sudo apt install ./splice-video-editor_0.2.0-alpha.5_amd64.deb` |
| Other Linux, x64 (glibc 2.36+) | `splice-video-editor-0.2.0-alpha.5-linux-x64.tar.xz` | Unpack it and run `./splice-app`; `./desktop-integration.sh install` adds it to your menu |

- **The Windows installer is not code-signed**, so SmartScreen says "Windows protected your PC": choose **More info**, check the file name, then **Run anyway**. `SHA256SUMS` on the release page lets you check what you downloaded.
- There is no macOS build.
- Uninstalling keeps your projects and settings.

To build it from source (Rust 1.100.1 and FFmpeg development libraries): [native/README.md](native/README.md#build).

## What it does

This describes 0.2.0-alpha.5. What changed since 0.2.0-alpha.3 is in the [release notes](native/packaging/release-notes/0.2.0-alpha.5.md).

| Area | What you get |
|---|---|
| Editing | Insert, overwrite and append from a source monitor; ripple, roll, slip and slide, by mouse, key or trim mode; razor; lift and extract; linked picture and sound; locks and sync locks; snapping; match frame; markers; speed changes and ramps; undo for everything; shortcuts you can change. Cut, copy, paste, paste insert and duplicate, also between projects; paste attributes; right-click menus; freeze frames, reverse and replace; dissolves, wipes, pushes, slides and dips you can drag, retime and change; irises, a clock, a whip pan, a zoom, a light leak and a wipe by your own picture, and subclips; sequence settings (size, rate, start timecode) you can change later |
| Playback | Media decoded in the program and drawn on the graphics card; a count of dropped frames. Full, half or quarter resolution, or chosen automatically; a full-screen picture; proxies made in the background, with one switch between them and the originals |
| Organising | Bins with a list or thumbnails, search, relinking of offline media from a folder, nested sequences, multicam with 2 to 9 angles synced by In points, timecode, markers or sound. Files and folders dropped from the file manager |
| Picture | Position, scale, rotation, opacity and crop with keyframes and easing; up to 8 masks, also by distance (depth mask) or by a click on a person or a thing that is then followed (magic mask); chroma key; blend modes; adjustment clips; stabilisation. Blur, sharpening, film grain, mosaic, glow and vignette, on clips and adjustment clips; noise reduction, flip, lens correction, luma key and drop shadow on clips. 3D camera tracking, so that titles, pictures and clips stand in a shot while its camera moves, and a corner pin that goes along with a screen or a sign |
| Titles and captions | Text titles; captions from SubRip or from what is said, and out as SubRip or WebVTT. Any typeface on the computer, with outline, shadow and box; titles moved, scaled and faded like any clip; credit rolls and crawls, also from a text file or a spreadsheet; saved looks with fields to fill in; captions burned into an export |
| Colour | Exposure, temperature, contrast, saturation, vibrance, highlights and shadows; lift, gamma, gain and offset wheels; curves, five of them by hue, brightness or saturation; auto balance and matching one shot to another; `.cube` looks, saved looks, and a grade written as a `.cube`; grade keyframes; waveform, parade, vectorscope and histogram. Input colour for camera log, HLG and PQ footage, before the grade; secondary corrections: up to 8 a clip, each on a colour range, a window or both, with an eyedropper and a view of what is selected; tracking: a correction's window or a mask follows what it is on, by choice in size and rotation too; a correction can also hide what it selects, a face or a number plate, by a blur or a mosaic |
| Sound | A mixer with fader, pan, mute, solo and meters per track; clip volume with keyframes; playback with the sound card as the clock. Fades by handle; boost, de-noise, gate, EQ and compressor on clips and tracks, EQ, compressor and limiter on the master; hum removal, de-esser, pitch, echo, reverb and limiter, heard while you drag; clips brought to one loudness, music turned down under speech, voice-over recording; a voice isolated from what is behind it, or music taken apart into voice, drums, bass and other, with a level for each; volume and pan automation on tracks; loudness and true peak while you listen |
| Text | Speech turned into text on your computer, with a speech model that is fetched once: click a word to go there, select words and delete them to cut them out; lists of hesitations, repeats and long pauses to take out; quotes put together; captions. [How good it is, and what is kept](docs/transcripts.md) |
| Assistant | A chat that does what you describe on your timeline, in a column of its own beside it, for everything from importing to export and handover, also by what is said, and with your chats kept. One undo step per request, each change shown before it is made; with Claude, OpenAI, Gemini or a model on your own computer, on your own key. Claude Code, Claude Desktop and other programs that speak MCP can use the same tools in the open window, or edit a project without one (`splice mcp`). [What it can do and what it sends](docs/assistant.md) |
| Delivery | ProRes, DNxHR and FFV1 on every machine; H.264 and HEVC ([see below](#h264-and-hevc)), and AV1; PNG, TIFF, DPX and OpenEXR sequences, in Rec. 709; SDR, or HDR masters in PQ and HLG; stereo, 5.1 or mono, normalised to a loudness target and held under a true-peak ceiling; timecode; caption files. A render queue that works while you edit, and that is kept over a quit, a crash or a failure; presets for YouTube and Vimeo, review copies and a ProRes master; picture quality or bit rate with the size to expect |
| Premiere and Resolve | Opens `.prproj`, and saves back into the project it came from (keeping a copy of the original); opens Resolve `.drp` files and library projects read-only, with their Color page grades, Fairlight mixer and Text+ titles [as far as Splice has them](docs/interchange.md#color-page-fairlight-and-fusion); adds new projects to a Resolve disk library, where the original grades stay; lists what did not carry over |
| Other exchange | FCPXML, Final Cut Pro 7 XML, EDL and OpenTimelineIO in and out, with a loss report; AAF for sound post, linked or with consolidated Broadcast WAVs |
| Camera RAW | CinemaDNG built in. Other makes need the maker's own tool, and no real file of theirs has been tried yet. Blackmagic RAW plays, scrubs and exports with the library you have from DaVinci Resolve or the free Blackmagic RAW installer, which Splice finds by itself; [tried with real clips of one camera](docs/camera-raw.md) on Windows |
| Safety | Autosave and crash recovery; a saved project or an export takes its place only when complete, and neither the application nor the `splice` command writes over a file the project reads |

The `splice` command does the same work without a window (`splice export`, `render-frame`, `validate`, `probe`, `convert`).

## What it lacks

- **Playback:** 4K at 60 frames a second does not play in full on the test machine, which has only integrated graphics; a reduced playback resolution or proxies help.
- **Sound:** voice-over recording has not been tried with a real microphone; the order of the effects is fixed. Sound is the least tested area: it is checked by measurement, not yet by ear.
- **Colour and effects:** a mask's tracking follows one flat thing's place, size and rotation, not its perspective or its outline. Titles, pictures and masks of other clips can follow it too. A corner pin follows a flat surface in perspective, but what passes in front of it, or of a title standing in the scene, is drawn behind it unless you mask it. Depth and magic masks and the separating of music run on the processor only and take minutes, not seconds; watch a mask through the whole shot. Noise reduction leaves out the frames before and after while playing. HDR is previewed tone-mapped on an SDR display.
- **Speech to text:** a help, not a record. In a small English test it had 92 % of a fluent speaker's words right and 74 % of a halting one's, and found 13 of 20 and 39 of 102 “um”s. Other languages have not been measured. [How good it is](docs/transcripts.md#how-good-it-is)
- **Assistant:** it makes mistakes: look at what it did. It was tried live with Claude only.
- **Delivery:** no DCP, IMF, Dolby Vision or embedded broadcast captions; HDR goes out as video only, not as pictures.
- **Also missing:** plug-ins, control surfaces, output to a reference monitor, shared projects (the next version has them: [Working together](docs/working-together.md)), macOS.
- **Not proven:** more than one real Windows desktop (one has been tried, with an NVIDIA card, where nobody could judge the sound; the automated tests run on a software one); AMD and Intel cards on Windows; Splice's AAF files in Pro Tools, Fairlight or Nuendo; a Premiere project saved back by the native editor, in Premiere; grades opened from Resolve, side by side with Resolve; vendor camera RAW with real files.

Known problems and what to do about them: [docs/known-issues.md](docs/known-issues.md).

## H.264 and HEVC

The best software encoders for these, x264 and x265, are under the GPL, so Splice does not include them. It uses the first of these that opens, and the Export dialog says which one it will be:

1. **Your graphics hardware's encoder**: NVENC, AMF or Media Foundation on Windows, VAAPI or NVENC on Linux.
2. **On Windows, Microsoft's own H.264 encoder**, which comes with Windows and needs no graphics hardware. (The "N" editions need Microsoft's Media Feature Pack.) There is no such encoder for HEVC.
3. **Your own FFmpeg**, if it has libx264 or libx265: the one on your `PATH`, or the one named in **File > Preferences**. On Ubuntu and Debian, `sudo apt install ffmpeg` is enough. It runs as a separate program; Splice still does the sound, timecode, colour tags and file handling.

AV1 goes the same way: newer graphics hardware (not tried yet on a real card), or your own FFmpeg with SVT-AV1 or libaom.

If none is there, ProRes, DNxHR and FFV1 always work. So do the image sequences.

## Can it replace commercial software?

Not yet, and not on a deadline. The candid comparison: [docs/can-it-replace-commercial-nles.md](docs/can-it-replace-commercial-nles.md).

## The reference application

The repository's root holds the application the native editor is being built from: a Chromium window (Electron in its installers, Chrome, Chromium or Edge from source) talking to a Python server on `127.0.0.1` that uses FFmpeg for decoding and rendering. It is **frozen**: it serves as the reference the native editor is tested against, and is not in the native editor's releases. It does some things the native editor does not yet (HDR10 metadata, image sequences as footage, turnover packages). It opens with **Alpine Passage**, a 32-second sample sequence.

**Everything from here to [License](#license) is about the reference application only.**

### Installing the reference application

#### Windows: the installer (`Splice-Setup-x64.exe`)

A single per-user EXE that bundles Python, FFmpeg and Electron, so nothing else needs installing. It installs to `%LOCALAPPDATA%\Programs\Splice\Application` without administrator rights and adds Splice to the Start menu.

- **It is not code-signed, so Windows SmartScreen will warn** before it runs.
- **No published release has this installer**: the 0.2.0 alphas are the native editor. Build it with `python desktop/windows/build.py artifacts/installer` on Windows, or take the `Splice-Windows-x64` artifact from the repository's *Windows installer* workflow.
- It has been verified only through GitHub's `windows-latest` CI runner.
- Your data lives in `%LOCALAPPDATA%\Splice` and is kept when you uninstall.

Full instructions and troubleshooting: [docs/windows.md](docs/windows.md).

#### Linux x86-64: the Debian package (`Splice-Linux-amd64.deb`)

Open the package in your software installer and click **Install**, then start **Splice** from your app menu. The package targets Ubuntu 24.04 or newer and Debian 13 or newer. It bundles Electron, and the package manager installs Python and FFmpeg from your distribution. On desktops without a graphical package installer, use `sudo apt install ./Splice-Linux-amd64.deb`.

Download the `Splice-Linux-amd64` artifact from the repository's *Linux installer* workflow. To build it locally, use `npm ci --prefix desktop/windows` followed by `python3 desktop/linux/build.py artifacts/installer`. Uninstalling the package keeps your projects, media, and desktop profile.

#### Linux and macOS: run from source

1. Install Python 3.10 or newer, FFmpeg with ffprobe (see [Requirements](#requirements)), and Chrome, Chromium or Microsoft Edge.
2. Clone this repository and check out `dev`.
3. Start Splice:
   - **In its own window:** `./splice` on Linux, or `python3 splice_app.py`. It opens a dedicated browser window and stops the server when the window closes.
   - **In a browser tab:** `python3 server.py`, then open the one-time link it prints (`http://127.0.0.1:8765/?launch=…`). The plain address is refused and the link works once. Lost the session? Press Enter in the server's terminal, or run `kill -USR1 <pid>`, for a new link.

No Python packages are needed. On macOS, `python3 package_desktop.py artifacts` builds an unsigned portable `Splice.app` that finds Homebrew's Python and FFmpeg in `/opt/homebrew/bin` or `/usr/local/bin`. **macOS has no CI and the features on `dev` have not been tested there.**

The v0.1.0 release (portable ZIPs for Windows, macOS and Linux) is an early version of this application and predates almost everything below.

### Requirements

- **Python 3.10 or newer** (development and the Windows build use 3.14; older versions are not covered by CI). Standard library only.
- **A Chromium-based browser**: Chrome, Chromium or Edge. The monitor uses WebGL2 when available, with a Canvas fallback.
- **FFmpeg and ffprobe** with the features Splice builds its filter graphs from. Check yours with:

  ```sh
  python3 runtime_check.py           # required features
  python3 runtime_check.py --strict  # also the optional ones
  ```

  `runtime_check.py` is the authoritative list. In summary:
  - **Encoders:** libx264 / libx264rgb, libx265 (8-, 10- and 12-bit), prores_ks, dnxhd, ffv1, libvpx-vp9, PNG, TIFF, DPX, EXR, AAC, PCM and mov_text.
  - **Filters:** among others zscale and tonemap (colour and HDR conversion), drawtext, lut1d and lut3d, geq, signalstats, ebur128, astats, acompressor, agate, biquad, atempo and join.
  - **Bitstream filters:** `h264_metadata`, `prores_metadata`. **Muxers and demuxers:** MP4, MOV, MXF, WAV, WebM, `ipod` (.m4a), Matroska, image2, lavfi, concat and the raw formats.
  - **Optional:** `vidstabdetect` / `vidstabtransform` (stabilization), `libsvtav1` (AV1 export), and the `prores_raw` decoder (Apple ProRes RAW; FFmpeg 8 or later).

  Ubuntu's packaged FFmpeg 8.0.1 passes the strict check. Other builds may lack zscale (libzimg) or vid.stab; run the check.
- **The Windows installer bundles** gyan.dev's FFmpeg 9.1 "full_build-shared" (GPL v3, with vid.stab, Rubber Band, zimg, x264, x265, SVT-AV1 and the `prores_raw` decoder), embeddable Python 3.14.10 and Electron 45.5.0, each pinned by SHA-256. The app uses only its bundled FFmpeg and refuses to start, with a message, if that FFmpeg lacks a required feature. Versions and licences: [`desktop/windows/Third-party.txt`](desktop/windows/Third-party.txt).

### Quick start

1. **File → New project…**: name, frame size and frame rate.
2. **File → Link media in place…** to link camera originals where they are (nothing is copied), or **Import media** to copy files in.
3. Open a clip in the source monitor, mark **I** and **O**, then **,** to insert or **.** to overwrite at the playhead. Trim on the timeline by dragging edges; **Q** / **W** ripple trim to the playhead.
4. Grade in the **Color** workspace and mix in the **Audio** workspace.
5. **▣ Save** (Ctrl/Cmd+S) writes a Premiere project. **File → Save working project…** (Ctrl/Cmd+Shift+S) keeps everything Splice-specific. Edits are also checkpointed locally; **File → Recent projects & recovery** brings back earlier versions.
6. **↗ Export video**: pick a preset, then render or add to the **render queue**. **File → Export timeline…** hands the cut to another application.

**File → Keyboard and mouse** lists every shortcut.

### Features

| Area | What you get | Docs |
|---|---|---|
| Editing | Three- and four-point editing, ripple, roll, slip, slide, J/L cuts on linked picture and sound, clip enable (Shift+E), lift and extract, inclusive In/Out, drop-frame timecode, titles, SRT captions, markers | [Editing](docs/editing.md) |
| Organising | Nested sequences, multicam (up to 9 angles, live multi-angle monitor), subclips, bins and sub-bins, editorial metadata and colour labels | [Multicam, nesting, subclips and bins](docs/multicam-nesting-bins.md) |
| Colour | Lift/gamma/gain/offset, curves, hue vs saturation, input and look LUTs (up to 65-point 3D, 65,536-entry 1D), adjustment clips, grade keyframes, waveform/parade/vectorscope/histogram, WebGL2 monitor measured against the export | [Colour finishing](docs/color.md) |
| Audio | EQ, compressor, gate, de-noise; volume and pan automation; waveform and timecode sync; BS.1770 loudness targets; 4× oversampled true-peak limiter; 5.1; stems and isos | [Audio finishing](docs/audio.md) |
| Delivery | Presets for web, HDR10, festival and broadcast masters, archive and proxies; ProRes, DNxHR, H.264, HEVC, AV1, image sequences; render queue; feature-length timelines | [Delivery and the render queue](docs/delivery.md) |
| Camera RAW | CinemaDNG and ProRes RAW built in; BRAW, R3D, ARRIRAW and others through vendor decoders (**verified only with mock decoders**) | [Camera RAW](docs/camera-raw.md) |
| Effects | Speed ramps, bezier easing, crop and masks, chroma key, blend modes, stabilization | [Effects](docs/effects.md) |
| Interchange | Premiere, FCPXML, FCP 7 XML, EDL, OTIO, Resolve read and write, with loss reports | [Interchange and Resolve round-trip](docs/interchange.md) |
| Windows | Installer, data locations, troubleshooting | [Windows](docs/windows.md) |

### Interchange and round-trip

| Route | Read | Write |
|---|---|---|
| Premiere Pro `.prproj` | ✅ | ✅ keeps native objects Splice cannot edit |
| FCPXML | 1.9–1.11 | 1.10 (Resolve, Final Cut Pro) |
| Final Cut Pro 7 XML | ✅ | ✅ (the route into Premiere, also Resolve and Avid) |
| CMX3600 EDL | ✅ | ✅ one per picture track, plus sound EDLs |
| OpenTimelineIO | ✅ | ✅ |
| DaVinci Resolve | `.drp` files and disk libraries (read-only, from a private copy) | New projects in a disk library; no `.drp` export |
| AAF for sound post (Pro Tools, Fairlight, Nuendo) | — | ✅ linked to the originals, or consolidated as Broadcast WAVs with handles; verified with an independent reader (pyaaf2), **not yet opened in Pro Tools** |

- **Nothing is dropped silently.** Every route reports, clip by clip, what it could not carry. A **turnover package** zips the exports with that report and, optionally, a burned-in reference movie.
- Grades, LUTs, effects, nested sequences and unflattened multicam clips do not travel through FCPXML, FCP 7 XML, EDL or OTIO. Flatten and unnest first, and read the report.
- **Resolve write** never modifies or replaces an existing project, builds the new project in a staging folder, checks it with Splice's own reader before moving it in, and leaves nothing behind if anything fails. Projects written by the current writer **had not yet been confirmed in Resolve** when it merged.
- Network (PostgreSQL) Resolve libraries and Blackmagic Cloud are not supported.

Details, per-format tables and what was checked in real Premiere and Resolve: [docs/interchange.md](docs/interchange.md).

### Limitations and known issues

**Release and platforms**

- Its only published release, v0.1.0, predates these features. The Windows installer and `Splice.exe` are unsigned, so SmartScreen warns.
- Windows is verified only by the GitHub `windows-latest` CI job. macOS has no CI and the current features are untested there. Day-to-day development and the test suites run on Linux.
- Splice is single-user and local: the UI is a Chromium page talking to a server on `127.0.0.1`. Browsers send a cookie for `127.0.0.1` to every server on that address, whatever its port, so another local web server the same browser visits receives Splice's session cookie. That cookie alone gets only the static app page: every API request, reads included, also needs the per-launch page secret in an `X-Splice-Token` header, and media files and export downloads need a URL signed with that secret (an HMAC of the path with an expiry). Only the one-time launch link's response hands the secret out, into the sessionStorage of the tab that opened it: a reload of that tab keeps it, but another tab, window or frame (including a page on another local port that frames Splice) starts without it, and it is never written to localStorage, which every page of the origin shares. No request the cookie can make returns it. A new tab therefore needs a new launch link (press Enter in the `python3 server.py` terminal). The server also checks `Host`, `Origin` and `Sec-Fetch-Site`, serves the app page only at `/` and `/index.html` spelled exactly so (not percent-encoded, not after `//`, not in absolute form), serves only the app's own static files under their canonical paths (no HTML besides the app page; percent-encoding a file's name reaches the same file with the same headers), and sends `X-Frame-Options: DENY`, a `Content-Security-Policy` with `frame-ancestors 'none'` that allows only the app's own scripts, `Referrer-Policy: no-referrer` and `X-Content-Type-Options: nosniff` on every response. Anyone who can read your browser profile or attach a debugger to it as you can still act as you.

**Verified only partly**

- **Vendor camera RAW** (BRAW, R3D, ARRIRAW, Canon, Nikon, Sony): tested only with mock decoders and header fixtures. No real camera file and no real vendor tool (`REDline`, `art-cmd`, `dcraw_emu`, `braw-decode`) has been run. No real ProRes RAW or lossless-JPEG DNG sample either. [Camera RAW](docs/camera-raw.md)
- **Resolve library write:** checked by Splice's reader and a row-by-row comparison with real Resolve projects; projects from the current writer had not yet been opened in Resolve when it merged.
- **AAF:** every export is read back by pyaaf2 and olefile in the tests (mob structure, clip timing to the sample, source timecode, handles, gain and fades). No AAF from Splice has been opened in Pro Tools, Fairlight or Nuendo yet. [Interchange](docs/interchange.md#aaf-for-sound-post)
- **Interchange in the receiving apps:** Premiere and Resolve imports were checked on earlier rounds of the interchange work; later position/scale changes, mixed-rate FCPXML in Resolve, and OTIO in Resolve have not been rechecked.
- **Hardware encoders** (NVENC, Quick Sync, VAAPI, VideoToolbox, AMF): detected and offered, but no successful hardware encode has been verified.
- **Audio** tests use generated media; they do not certify compliance with a broadcast delivery specification.

**Missing or limited**

- Colour: no secondaries or qualifiers, tracking, video noise reduction or ACES; HDR is previewed tone-mapped on an SDR display; scopes read the 8-bit preview.
- HDR to SDR: deliveries that cannot carry HDR tone-map PQ and HLG sources, but not identically. An image sequence and an 8-bit H.264 of the same HDR timeline differ by up to 26–38 8-bit codes at isolated pixels (mean 1.8–3.4); with a crop, mask or key on a 4:2:0 or 4:2:2 HDR source, an image sequence can differ from the same clip without it by up to 23 codes on smooth pictures and by a full swing next to saturated hard edges. See [Delivery](docs/delivery.md#hdr) and [Effects](docs/effects.md#known-issues).
- DPX is delivered as SDR: its header has no PQ or HLG code.
- Audio: live monitoring is stereo only; stems are taken before master dynamics and may not null against a limited mix.
- Delivery: no DCP, IMF, Dolby Vision or embedded CEA-608/708 captions. MP4 AAC can overshoot the true-peak ceiling after encoding by default (reported; opt-in protection available).
- Speed and scale: on the test machine, edits on a 4,040-item (2 h 36 min) timeline reach the screen in about 40–140 ms and playback with a clip selected holds 45–60 fps; a 10,040-item timeline edits in about 70–160 ms ([Editing](docs/editing.md#feature-length-timelines)). The 20,000-item, 12-hour figure is the export limit, not a measured editing size. A graded 1080p export runs at about real time or slower (a graded 10-minute cut: about 12½ minutes as H.264, 10¾ as ProRes 422 HQ), with no GPU acceleration.
- The built-in CinemaDNG developer is pure Python: about 0.6 s per 1080p frame at half debayer, 2.4 s at full.
- Lift and extract act on every unlocked track; four-point edits always fit to fill.
- Minimum window size is 1024 × 640.
- `%LOCALAPPDATA%\Splice\Exports`, the Windows default output folder, is hidden from most users.

Each page in [docs](#documentation) ends with its own known limits.

## License

**Splice is licensed under the [Apache License 2.0](LICENSE)**: the whole repository, this reference application and the native editor in [`native/`](native/) alike. See also [`NOTICE`](NOTICE), which lists the third-party components that keep their own licences. The native editor's packages ship FFmpeg's libraries under the GNU LGPL 2.1, listed with every other third-party component in the package's notices.

Third-party components keep their own licences:

- The Windows installer bundles FFmpeg under the **GNU GPL v3**, Python under the PSF License and Electron under the MIT License. Splice runs FFmpeg and Python as separate programs and does not link to them. [`desktop/windows/Third-party.txt`](desktop/windows/Third-party.txt) gives the versions, checksums, licences and how to obtain FFmpeg's corresponding source (including `python desktop/windows/build.py OUT --source-archive`, and its known gap: the build's library sources are not published as archives).
- See also [Included materials](#included-materials).

## Included materials

The Premiere bridge vendors the MIT-licensed py-premiere library at commit ce75c9935cbf75f8b7492eb7c92ffed66d32677a. The bundled Adobe-authored test projects and isolated native effect templates come from the same MIT-licensed upstream corpus; they are attributed in `tests/test_adobe_corpus.py`. Splice adds standard timecode-format mappings. [py-premiere](https://github.com/Pouf/py-premiere) · [Adobe time display constants](https://github.com/Adobe-CEP/Samples/blob/master/PProPanel/jsx/PPRO/Premiere.jsx)

DM Sans and IBM Plex Mono are distributed under the SIL Open Font License; their licences accompany the fonts. Install the bundled DM Sans on a Premiere workstation for the sample title's original appearance. The sample footage animates four landscape photographs from Unsplash, used under the [Unsplash License](https://unsplash.com/license) (listed in `NOTICE`), and the score was synthesized for this project. [Ridge](https://images.unsplash.com/photo-1464822759023-fed622ff2c3b) · [Valley](https://images.unsplash.com/photo-1472396961693-142e6e269027) · [Forest](https://images.unsplash.com/photo-1441974231531-c6227db76b6e) · [Lake](https://images.unsplash.com/photo-1476514525535-07fb3b4ae5f1)

## Documentation

The native editor:

- [The editor, panel by panel](native/splice-app/README.md), [the workspace and how to build it](native/README.md), [packaging](native/packaging/README.md)
- [Transcripts](docs/transcripts.md): editing by what is said, how good it is, what is kept and how to delete it
- [The assistant](docs/assistant.md): setting it up, what it does, what is sent
- [Working together](docs/working-together.md): sharing a project with people and AI agents, what happens when two change the same thing
- [Known issues](docs/known-issues.md)
- [Can it replace Premiere, Resolve or Final Cut Pro?](docs/can-it-replace-commercial-nles.md)
- [Architecture and plan](docs/native/architecture.md)

The reference application:

- [Editing](docs/editing.md): timeline, trims, ripple, linked sound, clip enable, timecode
- [Multicam, nested sequences, subclips and bins](docs/multicam-nesting-bins.md)
- [Colour finishing](docs/color.md): grading, LUTs, HDR, scopes, WebGL2 preview
- [Audio finishing](docs/audio.md): effects, automation, sync, LUFS, true peak, 5.1, stems
- [Delivery and the render queue](docs/delivery.md): formats, presets, cancel behaviour, limits
- [Camera RAW](docs/camera-raw.md): built-in formats, vendor decoders, what is verified
- [Effects](docs/effects.md)
- [Interchange and the Resolve round-trip](docs/interchange.md), including the loss reports
- [Windows: install and troubleshooting](docs/windows.md)
- [Contributing: running from source and testing](docs/contributing.md)

## Contributing and tests

The native editor's tests: `cd native && cargo test` ([what they need](native/README.md#build)).

The reference application: run the Python suite in batches and the browser suites with Chrome or Chromium; use a dedicated `TMPDIR`. Instructions, environment variables and build commands: [docs/contributing.md](docs/contributing.md).
