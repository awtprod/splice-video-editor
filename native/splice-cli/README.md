# splice-cli

The `splice` command: Splice without its interface, through the same engine the application
uses. Tests and CI drive it; the reference application's render tests run against it with
`SPLICE_RENDERER=native` (`tests/renderer_under_test.py`).

| Command | Does |
|---|---|
| `splice validate <project>` | Opens a native or reference project (validated as the editor validates), plans every frame as the export would, lists what is not rendered yet; exit 1 when the export would refuse. |
| `splice probe <media>` | Streams, frame index, rate, start offset, colour and sound of a file, as JSON. |
| `splice render-frame <project> <out> --at <time> [--size WxH]` | One frame: `.png` (16-bit R'G'B'A signal), `.exr` (linear half float, through FFmpeg's EXR encoder) or `.rgba16f` (raw linear half floats). Where a magic mask lost its thing in it and something hidden may be seen, a warning on stderr says so. A title waits for the computer's fonts, at most 3 minutes; the command fails when they are not read by then. `--json` prints the frame report (layers, source frames, notices, timings). |
| `splice export <project> <out> [--codec NAME] [--range START:END] ...` | The sequence (or `--range`, end exclusive) encoded: `splice codecs` lists the presets. `--container` overrides the extension, `.png`, `.tif`, `.dpx` and `.exr` make a new folder with a file for each frame (no sound, Rec. 709: `--color-space pq` or `hlg` is refused; a DPX says its timecode and rate, the others have no place for them), `--quality` (constant quality, H.264/HEVC/AV1), `--bitrate`, `--alpha` (transparent background, `png_alpha`, ProRes 4444/FFV1), `--no-timecode`, `--no-audio`, `--audio-layout stereo|5.1|5.1-downmix|mono`, `--loudness LUFS`, `--ceiling DBTP|off` (true-peak limit, -1 unless set), `--audio-bitrate BPS` (AAC), `--hw-device`, `--ffmpeg PATH|off` (H.264 and HEVC when no other encoder opens: your own FFmpeg's libx264 or libx265, found on `PATH` unless named; presets `h264_ffmpeg` and `hevc_ffmpeg` ask for it), `--color-space source|rec709|pq|hlg` (the reference's `colorSpace`; default `source`), `--burn-captions` (the captions are part of the picture, in the project's caption style), `--separated DIR` (the parts of clips' separated sound: `separated` in Splice's settings folder; without it, or where parts are missing, such a clip is heard as it was recorded, with a warning), `--lost-agreed` (where a magic mask lost its thing and something hidden may be seen, the export is refused and names the clips and frames; with this it is made), `--report FILE`. The file carries the sequence's mix, as the application's export does; an offline sound file refuses the export, and a track that is silent, or that clips with the ceiling off, is warned about (on stderr, and as `warnings` in the report and `--json`). Refuses what the reference export refuses, with its messages. |
| `splice convert <reference.splice.json> <out.json>` | A reference project in the native, versioned format (writes only a file that opens again). |
| `splice plan <project> --at <time>` | The frame plan, for debugging. |
| `splice bench <project> [--frames N] [--at T] [--size WxH] [--mode playback\|seek]` | Monitor rendering timed per frame with the GPU waited for: mean, p95, frames over the slot. |
| `splice stabilize <media> --in S --out S [--store DIR]`, `splice stabilize --analysis ID` | A stabilisation analysis of a source range (or of the range a reference project's analysis names) into the store (`--store`, else `<media root>/.effects/stabilize`); prints the analysis id, frames, offset and shake as JSON, progress on stderr. The id is what a clip's `effects.stabilize.analysis` holds. |
| `splice raw probe <file>` | What a camera RAW file records (size, rate, frames, timecode, reel, camera, look, what Splice had to estimate) and its decoder, as JSON. |
| `splice raw meta <dng>` | One DNG frame's metadata in the shape of the reference's `parse_dng` (the RAW conformance shim reads it). |
| `splice raw develop <dng> <out.rgb48> [--settings JSON] [--defaults JSON] [--format ID] [--scale 1\|2\|4\|8] [--cpu]` | One frame developed (GPU, or the CPU oracle with `--cpu`) as little-endian 16-bit RGB; `--json` prints the size. |
| `splice raw decoders` | Where each vendor decoder is (saved path, environment, `PATH`, install folders), as JSON. |
| `splice raw bench <dng> [--frames N] [--scale N]` | A sequence's read, unpack and GPU debayer time per frame. |

Common options: `--sequence <main|media id>`, `--media-root <dir>` (the reference's `/media/...`
URLs; default `$SPLICE_MEDIA_ROOT`, then `$SPLICE_DATA_DIR/media`), `--blend signal|linear`.
Times are seconds (`12.5`, `1001/24000`), a frame (`f:120`) or a timecode (`01:00:10:00`).

Nothing is written over a file that is read: `export` (its `--report` too), `render-frame` and
`convert` refuse an output that is the project file or any media it names (nested sequences,
relative and `--media-root` paths, the frames of a RAW sequence), and `raw develop` its source's
frames, by any name (a link, `..`, letter case): exit status 2, before any work. Any other existing
file is replaced, once the new one is complete, and keeps its permissions, while it is written too
(its access list, POSIX ACL, too on Linux; where its group cannot be given to the new file, the group may do only what others may,
and where its access list cannot, only the owner may do anything; a device or a pipe is written directly, and `/dev/stdout` (or a link to it) is written on from where it is, so `>> log` keeps what the log held). `--report`
cannot name the exported file; a report that cannot be written ends with status 2 and says where the finished movie is. Ctrl-C, SIGTERM or a closed terminal stops an export and leaves its destination
as it was (on Windows Ctrl-C and Ctrl-Break; closing the console window ends the program at once
and can leave its temporary file).

Exit status: 0 done, 1 refused (an invalid project, a frame or export that cannot be made), 2
usage or I/O error.

The model's own command (validate, migrate, reference JSON out, without media or GPU) is
`splice-model` (`cargo run -p splice-model --bin splice-model`); it was called `splice` before
this crate existed.
