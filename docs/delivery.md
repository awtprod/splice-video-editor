# Delivery and the render queue

Export renders from the original media (never from proxies), with the grade, audio processing and effects applied the same way as in the monitor.

## Export video

Open **↗ Export video**. Choose a preset or set the format yourself, review the frame-size and colour notices, then **Render** now or **add the job to the render queue**. Presets can be saved, imported and exported (up to 200 of your own).

**Range:** the whole sequence, or **In to Out**. In to Out opens on the timeline In and Out marks when they are set. Type **In** and **Out** as sequence timecode; both frames are included, as with the timeline marks. A short entry replaces digits from the right (`1000` is mm:10:00), and `+` or `−` moves from the value. An Out before the In, or past the end of the sequence, is refused with a message, and the duration is shown under the fields. **Use timeline In/Out** puts the marks back.

**When a render fails**, the message says what happened and what to do (a full disk, a missing or damaged source, a format the installed FFmpeg cannot write, …). FFmpeg's own words are behind **Details**; see [Editing](editing.md#error-messages).

### Built-in presets

| Preset | Container and picture | Colour and audio |
|---|---|---|
| YouTube / Vimeo 1080p (SDR) and UHD (SDR) | MP4 (faststart), H.264 High, 8-bit 4:2:0, 1920×1080 or 3840×2160 | Rec. 709, AAC 320 kb/s |
| YouTube UHD HDR10 | MP4, HEVC Main 10, 10-bit 4:2:0, 3840×2160 | Rec. 2100 PQ, P3-D65 mastering display, measured MaxCLL/MaxFALL, AAC 320 kb/s |
| Web AV1 (small file) | MP4, AV1 Main, 10-bit 4:2:0 | Source colour, AAC 192 kb/s |
| Festival / DCP source (ProRes 422 HQ, ProRes 4444, or 16-bit TIFF sequence) | MOV, or numbered 16-bit RGB TIFF files | Source colour, 24-bit PCM in the MOV or a companion WAV |
| Broadcast master (ProRes 422 HQ, or DNxHR HQX MXF) | MOV ProRes 422 HQ, or MXF OP1a DNxHR HQX, 10-bit 4:2:2 | Source colour, 24-bit PCM, sequence timecode |
| Archive master (ProRes 4444 XQ) | MOV, 10-bit 4:4:4 with alpha | Source colour, 24-bit PCM |
| Editorial proxy (ProRes Proxy or DNxHR LB, half size) | MOV ProRes Proxy 10-bit 4:2:2, or MXF DNxHR LB 8-bit 4:2:2 | Source colour where supported, 16-bit PCM, timecode and clip-name burn-ins |
| Social vertical 1080 × 1920 (crop or pad) | MP4, H.264 High, 8-bit 4:2:0 | SDR, AAC 256 kb/s |

The "Festival / DCP source" presets make **source masters for a separate packaging tool**. Splice does not make DCPs or IMF packages.

### Custom formats

- **Video:** H.264 (CRF, bitrate or two-pass), HEVC Main or Main 10, AV1 (needs an FFmpeg with `libsvtav1`), all six ProRes profiles, all five DNxHR profiles, in MP4, MOV or MXF as each codec allows.
- **Image sequences:** PNG (8- or 16-bit), TIFF 16-bit, DPX 10-bit, OpenEXR half float.
- **Audio only:** WAV. **Stems:** see [Audio finishing](audio.md#delivery-loudness-limiter-channels-and-stems).
- **Captions:** an embedded subtitle stream (MP4/MOV; its language comes from **Subtitle language**, ISO 639-2, default `und`) or SRT/WebVTT sidecar files.
- **Metadata and overlays:** start timecode, reel, title and comment metadata, timecode and clip-name burn-ins, a watermark and safe-margin guides.
- **Hardware encoders:** NVIDIA NVENC, Intel Quick Sync, VAAPI, Apple VideoToolbox and AMD AMF for H.264 and HEVC, offered only when FFmpeg reports them. **Successful hardware encodes have not been verified**: no test machine had a working device and driver. Only the refusal and the fall-back to software were tested.

### HDR

- Choose **PQ** and a compatible 10-bit encoder for HDR10. Splice uses libx265 for PQ HEVC so that HDR10 static metadata (mastering display, MaxCLL/MaxFALL) is written.
- HLG export keeps HLG source material as HLG.
- Every delivery that cannot carry HDR tone-maps a PQ or HLG source to Rec. 709 SDR: 8-bit video, H.264 (including High 10 and High 4:2:2), and every image sequence (TIFF, PNG, DPX, OpenEXR). Before this, a 10-bit H.264 or a DPX kept the PQ or HLG code values under Rec. 709 tags (about 200 codes off).
- The tone maps of these deliveries are not identical. Measured on PQ and HLG test pictures (4:4:4, 4:2:2 and 4:2:0 sources, plain clip):
  - image sequence vs ProRes 4444 exported as Rec. 709: up to 3 8-bit codes, mean under 0.7;
  - image sequence vs H.264 High 10: up to 18–26 codes at isolated pixels, mean 0.6–0.8;
  - image sequence vs 8-bit H.264: up to 26–38 codes at isolated pixels, mean 2.8–3.4. The 8-bit, 4:2:0 delivery accounts for most of it: on another test picture, a reviewer measured 27–33 codes, mean 1.8–2.2.
- Dolby Vision is not supported.

### Colour signalling

- Every video delivery carries the program's primaries, transfer and matrix in the container. ProRes repeats them in each frame header, which has codes only for Rec. 709, Rec. 601, Rec. 2020, DCI-P3 and Display P3 primaries; the Rec. 709, PQ and HLG transfers; and the Rec. 709, Rec. 601 and Rec. 2020 matrices. Rec. 601 and SDR Rec. 2020 programs say *Rec. 709* for the transfer there: it is the same curve, and it is what Apple's encoders write. Other values are left unspecified in the frame header; the container keeps the exact tags.
- Fully tagged Rec. 601 (SMPTE 170M or BT.470 BG, as SD, DV and many broadcast transcodes are), SDR Rec. 2020 and Display P3 sources export to every encoder. Before this, ProRes refused Rec. 601's and SDR Rec. 2020's transfer, every encoder refused the BT.470 BG transfer, and image sequences refused BT.470 BG primaries.
- DNxHR's own frames carry no colour description, and FFmpeg reads every DNxHR frame as Rec. 709. The MXF or MOV descriptor carries the program's tags. A tool that trusts the frames over the descriptor reads a Rec. 601 DNxHR with the wrong matrix.
- **DPX:** the DPX 2.0 header (SMPTE 268M) has transfer and colorimetric codes for Rec. 709 and the two Rec. 601 systems (525 and 625 lines), *unspecified video*, and film codes (printing density, logarithmic, linear). It has no code for PQ or HLG. So Splice delivers DPX as SDR, tone-mapped like TIFF, PNG and OpenEXR, and writes the header codes for what the frames hold: 6 (Rec. 709), 7 (Rec. 601, 625-line) or 8 (Rec. 601, 525-line), or 4 (unspecified video) for other primaries or transfers. FFmpeg's DPX encoder alone writes *linear* (2) whatever the frames hold, so a DPX-aware tool such as Nuke would read Rec. 709 video as scene-linear. For an HDR master, deliver ProRes, HEVC or AV1.

### Turnover

The turnover package can include a rendered reference movie with sequence timecode and clip name burned in. See [Interchange](interchange.md).

## The render queue

**File → Render queue…** renders jobs one at a time against a snapshot of the timeline taken when you queued them, so you can keep editing.

- Pause the whole queue; hold, release, move up or down, cancel, retry or remove a job; reveal a finished file.
- The queue survives a page reload and a restart. Jobs that had not started stay queued. A job that was rendering when Splice stopped is marked *interrupted* and can be retried.
- The default output folder is `Exports` inside Splice's data folder (on Windows, `%LOCALAPPDATA%\Splice\Exports`, which most users never see). Choose another folder in the export dialog, or set `SPLICE_EXPORT_DIR`.
- Existing files are not replaced without confirmation.

### Cancelling

- Cancelling stops the render's processes and removes its scratch files.
- **A job only shows as cancelled (or finished) once nothing of it is left**: every FFmpeg process it started has exited (Splice waits up to 10 seconds, then reports a warning) and its scratch folder, including any nested-sequence or RAW intermediates, has been removed. The next job cannot start before that.
- If Splice crashes mid-export, the leftovers are removed the next time it starts.

## Limits and scratch space

- Up to 20,000 timeline items, 5,000 distinct media files used by the timeline, 12-hour timelines, and frame sizes up to 8192 × 4320 (even width and height). Each limit has an error that names it. These are export limits; for what has been measured in the editor, see [Editing](editing.md#feature-length-timelines).
- Range exports read only the media inside the range.
- **Exports have no time limit.** An export stops only when you cancel it, or when FFmpeg makes no progress for 5 minutes. Change that with `SPLICE_EXPORT_STALL_SECONDS` (1 to 86400).
- Scratch files go to `SPLICE_TEMP_DIR`, or by default to a `render-work` folder in Splice's data folder. Allow about the size of the finished file, plus 384 KB per second of program for the audio mix (twice that if a speed-changed clip runs the whole program). Splice checks free space before it starts.

## Correctness

- Export pictures match the monitor, including variable-frame-rate, mixed-frame-rate and reversed footage, sources with coarse time bases (phones, MKV, AVCHD/MPEG-TS), and MPEG-TS/AVCHD files with long GOPs (FFmpeg starts a seek in those at the next keyframe; Splice checks and seeks earlier).
- Image sequences read an untagged source as Rec. 601, as the monitor and the video deliveries do.
- Disabled clips are left out, picture and sound. Hidden video and title tracks are left out; a hidden video track's camera sound still plays.
- SDR exports keep a single tagged source's colour space (Rec. 709, Rec. 601, SDR Rec. 2020, P3) and are tagged with it. Untagged and mixed SDR sources, and the Rec. 709 colour-space choice, are delivered as tagged Rec. 709.
- Long H.264 timelines are rendered in bounded windows. On the delivery PR's test machine a 10-minute, 150-cut 1080p24 H.264 timeline took about 150 s with about 1.3 GiB peak memory, and a 100-minute timeline about 30 minutes. These are single measurements on one shared Linux machine.

## Known limits

- No DCP, IMF, Dolby Vision, or embedded CEA-608/708 closed captions.
- Hardware encoders are unverified (see above). Native Windows and macOS encodes are verified only by the Windows CI job (see [Windows](windows.md)); macOS is not tested.
- The export dialog can overflow horizontally by a few pixels, and a long queue list does not keep its footer in view.
- MP4 audio: see the AAC note in [Audio finishing](audio.md#delivery-loudness-limiter-channels-and-stems).
- On Windows, a process started by FFmpeg that outlives FFmpeg itself cannot be stopped by cancel. FFmpeg starts no such processes itself.
