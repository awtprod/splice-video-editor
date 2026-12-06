# splice-cli

The `splice` command: Splice without its interface, through the same engine the application
uses. Tests and CI drive it; the reference application's render tests run against it with
`SPLICE_RENDERER=native` (`tests/renderer_under_test.py`).

| Command | Does |
|---|---|
| `splice validate <project>` | Opens a native or reference project (validated as the editor validates), plans every frame as the export would, lists what is not rendered yet; exit 1 when the export would refuse. |
| `splice probe <media>` | Streams, frame index, rate, start offset, colour and sound of a file, as JSON. |
| `splice render-frame <project> <out> --at <time> [--size WxH]` | One frame: `.png` (16-bit R'G'B'A signal), `.exr` (linear half float, through FFmpeg's EXR encoder) or `.rgba16f` (raw linear half floats). `--json` prints the frame report (layers, source frames, notices, timings). |
| `splice export <project> <out> [--codec NAME] [--range START:END] ...` | The sequence (or `--range`, end exclusive) encoded: `splice codecs` lists the presets. `--container` overrides the extension, `--quality` (constant quality, H.264/HEVC), `--bitrate`, `--alpha` (transparent background, ProRes 4444/FFV1), `--no-timecode`, `--no-audio`, `--hw-device`, `--color-space source|rec709|pq|hlg` (the reference's `colorSpace`; default `source`), `--report FILE`. Refuses what the reference export refuses, with its messages. |
| `splice convert <reference.splice.json> <out.json>` | A reference project in the native, versioned format (writes only a file that opens again). |
| `splice plan <project> --at <time>` | The frame plan, for debugging. |
| `splice bench <project> [--frames N] [--at T] [--size WxH] [--mode playback\|seek]` | Monitor rendering timed per frame with the GPU waited for: mean, p95, frames over the slot. |
| `splice stabilize <media> --in S --out S [--store DIR]`, `splice stabilize --analysis ID` | A stabilisation analysis of a source range (or of the range a reference project's analysis names) into the store (`--store`, else `<media root>/.effects/stabilize`); prints the analysis id, frames, offset and shake as JSON, progress on stderr. The id is what a clip's `effects.stabilize.analysis` holds. |

Common options: `--sequence <main|media id>`, `--media-root <dir>` (the reference's `/media/...`
URLs; default `$SPLICE_MEDIA_ROOT`, then `$SPLICE_DATA_DIR/media`), `--blend signal|linear`.
Times are seconds (`12.5`, `1001/24000`), a frame (`f:120`) or a timecode (`01:00:10:00`).

Exit status: 0 done, 1 refused (an invalid project, a frame or export that cannot be made), 2
usage or I/O error.

The model's own command (validate, migrate, reference JSON out, without media or GPU) is
`splice-model` (`cargo run -p splice-model --bin splice-model`); it was called `splice` before
this crate existed.
