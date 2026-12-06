# Splice native (proof of concept)

The start of the Rust rewrite planned in [`docs/native/architecture.md`](../docs/native/architecture.md): Phase 0 without the interface-toolkit spike. It shows that decoding inside the process into a GPU window removes the reason the Electron app builds proxies. ProRes, DNxHR, HEVC Main10 and 10-bit 4:2:2 H.264 are decoded and played directly, on **Windows and Linux**.

| Crate | Does |
|---|---|
| `splice-media` | Opens media through FFmpeg's libraries linked in-process (`ffmpeg-next` 9.1). Demux, a frame index (cached on disk, MXF index tables read), **frame-exact seeking**, decoded video as **one frame type** for system-memory pictures (the decoder's reference-counted buffers, never copied) and hardware surfaces, decoded audio read at the device rate (`rubato`) on the picture's timeline. A decoder pool under one thread budget, a RAM-budgeted frame cache and decode-ahead workers (forward, reverse, shuttle). Hardware decode with VAAPI (Linux) or D3D11VA/D3D12VA (Windows), falling back to software. |
| `splice-render` | `wgpu` 30. Uploads decoded planes through a ring of mapped staging buffers into plane textures **in the source's own format**, and a **compositor** draws N layers (transform, opacity, crop) into a 16-bit float target at output resolution, converting Y'CbCr to linear light per layer with a shader generated for each pixel layout and blending in linear light. Presents to a window (or off-screen) or reads back. On Linux, with the off-by-default `zero-copy` feature, VAAPI surfaces are imported as DMA-BUF plane textures without a copy. |
| `splice-player` | The binary: a winit window with sound (`cpal`, audio clock), stats overlay and keys, playing through the engine above. Also headless rendering, playback-scenario benchmarks and `--info`. |
| `splice-model` | The project model: typed versioned format, exact time, validation, edit operations, undo (see its README). |
| `splice-engine` | The render engine (Phase 2): a sequence evaluated at a time (cuts, speed, ramps, transforms, crops, opacity, keyframes, transitions, titles) and drawn through `splice-render` for the monitor and, at full size, for the export. See its README. |
| `splice-cli` | The `splice` command: `validate`, `probe`, `render-frame` (PNG, EXR, raw), `export` (ProRes, DNxHR, FFV1, hardware H.264/HEVC in MOV, MP4, MXF, MKV), `convert`, `bench`. |
| `splice-testmedia` | Test helpers that make synthetic media with the `ffmpeg` program at test time (nothing is committed). |

## Build

Rust 1.100.1, pinned in `rust-toolchain.toml` (rustup installs it on first use; `cargo +stable` works too while stable is the same release), and FFmpeg 6.1–9.1 development libraries.

- **Linux**: either the distribution's packages (`libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev`, plus `clang libclang-dev pkg-config libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev`), or set `FFMPEG_DIR` to an LGPL shared build (as CI does) and give test commands a process-local `LD_LIBRARY_PATH="$FFMPEG_DIR/lib"`. The window needs `libxkbcommon-x11` at run time. The packaged player loads its private libraries from `$ORIGIN/lib`. Even software decoding needs libva2 (libva ≥ 2.9), libva-drm2 and libdrm2. Hardware decoding additionally requires a working driver.
- **Windows**: set `FFMPEG_DIR` to an LGPL shared build (with `include/`, `lib/*.lib`, `bin/*.dll`) and `LIBCLANG_PATH` to LLVM's `bin`, and put the DLLs on `PATH` or next to the exe.

```sh
cd native
cargo build --release -p splice-player
cargo test            # needs `ffmpeg`/`ffprobe` with libx264, libx265 and zimg (SPLICE_TEST_FFMPEG/FFPROBE to point elsewhere)
```

Distribution FFmpeg packages are usually GPL builds. They are fine for development. What CI builds and ships links the pinned LGPL build, and two independent checks enforce that (see "Licences").

Leak check, as CI runs it (Linux; LeakSanitizer fails the run on any leak):

```sh
RUSTC_BOOTSTRAP=1 RUSTFLAGS=-Zsanitizer=address SPLICE_SANITIZER=1 \
  cargo test -p splice-media --target x86_64-unknown-linux-gnu
```

`-Zsanitizer` runs on the pinned stable compiler through `RUSTC_BOOTSTRAP` rather than on a pinned nightly: it is the compiler the shipped binary is built with, and there is no second toolchain to keep in step. `--target` keeps build scripts uninstrumented.

## Run

```sh
splice validate project.splice.json                         # model checks, then every frame planned as the export would
splice render-frame project.json frame.png --at 01:00:10:00 # 16-bit R'G'B'A PNG; .exr / .rgba16f are linear light
splice export project.json out.mov --codec prores_hq --range 10:20
splice export project.json out.mp4 --codec h264 --quality 18  # hardware encoder (VAAPI, NVENC, AMF, Media Foundation)
splice codecs                                               # every export preset
splice bench project.json --frames 200 --size 1920x1080     # monitor playback, time per frame
```

`--media-root DIR` (or `SPLICE_MEDIA_ROOT`, or `$SPLICE_DATA_DIR/media`) resolves the reference application's `/media/...` URLs. Times are seconds, `f:N` (a frame) or a timecode.


```sh
splice-player clip.mov                       # window + sound
splice-player --hw none --gpu software clip.mov
splice-player --headless --frames 0,24,100-110 --out frames/ clip.mov
splice-player --bench clip.mov [--second other.mp4] [--scenarios single,dissolve,scrub,reverse,multicam]
              [--seconds 10] [--fps 59.94] [--seeks-per-second 8] [--cache-mib 1024]
splice-player --bench-breakdown clip.mov     # upload / composite / pipelined cost per frame
splice-player --bench-open clip.mp4          # open time without and with the index cache
splice-player --soak 300 clip.mov            # loop playback, RSS sampled every 10 s
splice-player --bench --zero-copy clip.mp4   # VAAPI DMA-BUF import (--features zero-copy)
splice-player --info clip.mov                # streams, index, hardware attempts, FFmpeg licence
```

Keys: **space** play/pause; **←/→** step a frame; **J/K/L** shuttle (reverse, stop, forward; repeat to double, up to 8×); **Home/End**; **click** to seek to that fraction of the clip; **S** hides the stats; **Q/Esc** quits.

The overlay shows the decoder in use, the GPU, decode/upload/GPU/present milliseconds, frame, rate, dropped and presented frames, and the audio device (or why the wall clock is used).

Headless output, per frame N: `frame_N.png` is a 16-bit RGBA PNG of the R'G'B'A signal. `frame_N.rgba16f` is the linear-light frame as raw little-endian half floats (RGBA, row-major, width × height × 8 bytes). `timings.json` holds seek, upload, GPU and read-back times, the decoder and the colour metadata.

Options: `--threads N`, `--thread-kind auto|frame|slice`, `--cache-mib N` (frame cache budget).

Environment: `SPLICE_INDEX_CACHE=<dir>` (default `$XDG_CACHE_HOME/splice/index`, `~/.cache/splice/index`, or `%LOCALAPPDATA%\Splice\index`), `SPLICE_GPU=software` (lavapipe/WARP), `SPLICE_GPU_ADAPTER=<part of a name>` (for example `Intel`), `SPLICE_VAAPI_DEVICE=/dev/dri/renderD…`, `WGPU_BACKEND`, `SPLICE_FFMPEG_LOG=warning|info|debug`.

## How it works

**Bindings.** `ffmpeg-next` 9.1 with `ffmpeg-sys-next` 9.1.1. Both were released in November 2026, support FFmpeg 4.x to 9.1 (so Ubuntu's 6.1 and 8.0 and the pinned 8.1 all work), have about 9.4 million downloads, are WTFPL, and expose the raw API for hardware contexts. `ffmpeg-the-third` 6.0 (August 2026) is an active fork with a smaller user base and an API that changes more. `rsmpeg` 0.18 has not been released since August 2025. All `unsafe` is in `splice-media/src/ffi.rs`, `splice-render/src/dmabuf.rs`, one `Send` impl in `splice-render/src/upload.rs` (write-only staging bands handed to copy threads) and the benchmark's counting allocator (`splice-player/src/alloc_count.rs`); each block states its invariant (`clippy::undocumented_unsafe_blocks` is denied).

**Time.** No `f64` seconds in the public API. A frame carries its `pts` in the stream `time_base` (both exact), `time` as a reduced fraction of seconds from frame 0, its frame number and its `duration`. Audio positions are integer samples, placed by exact rational arithmetic and one rounding to the nearest sample. Seeks take a frame number or a rational time. Only the player's clock and overlay convert to `f64`. `splice-media::time::Rational` is a small local type until `splice-model`'s exact `Time` lands; the two should then unify (see the architecture doc).

**Frame numbers and seeking.** Frame N is the Nth shown frame in presentation order, counting from the first picture that can be decoded. A stream that starts mid-GOP (a transport stream cut at a byte offset, a broadcast recording) begins with packets that reference missing pictures: the index drops everything before the first keyframe, and a short decode at open drops leading pictures the decoder will not output (open-GOP pictures before a recovery point). The timeline origin passed to the audio decoder is that first decodable picture. The index of every shown frame's timestamp comes from the container's sample table when the codec is intra-only (ProRes and DNxHR in MOV: nothing is read, so opening is instant). Otherwise it comes from one demux pass over the packets, skipping packets the demuxer marks as discard (edit lists). A seek goes to the last keyframe at or before the target and decodes forward until the frame whose timestamp is exactly the target's. If the first frame out is already past the target, or the target never appears, it backs off by twice as many keyframes and tries again. The reference app learned the hard way that this happens: MPEG-TS lands on the *next* keyframe (`render_movie.stream_seek`), and open-GOP HEVC drops leading pictures. Transport streams seek by byte position instead of timestamp. Seeks go to the keyframe by its presentation timestamp (from the decode timestamp they landed one keyframe early on B-frame MP4s and decoded a whole extra GOP). When every packet's pts equals its dts but the codec reorders pictures (FFmpeg's own MXF writer does this with long-GOP H.264), frames are numbered in decoder output order from each keyframe, which is exact for closed GOPs. When the packets of a program or transport stream do not give every picture its own timestamp (MPEG-2 and H.264 in a program stream put a PTS on some packets only), the index comes from one decode pass instead (`IndexSource::DecodePass`, `Numbering::Packets`): FFmpeg's decoder tags each output picture with the packet it came from, so the index knows how many pictures every packet yields and each packet's decode timestamp. A seek then starts one keyframe before the target's GOP (pictures decoded straight after a byte seek can be skewed by the decoder's start-up), recognises packets by decode timestamp (after a byte seek the parser can split the stream into packets differently), and counts pictures to the target. FFmpeg's own sequential decode is the ground truth (`tests/ground_truth.rs`).

**Index cache and MXF.** With `VideoOptions::index_cache` (the player uses the default location), an index is built once per version of a file and stored as one small binary entry keyed by the file's identity: size, modification time, change time (Unix `ctime`, which no program can set back; creation time on Windows), inode, and hashes of the first and last 64 KiB. An entry is only used for exactly the identity it was stored with, so a file replaced in place (same path and size, old modification time restored) is scanned again; damaged entries are rebuilt. The size is read before the entry, and the identity is taken before and after the file is opened (retried if they differ), so a file being replaced while it opens is not paired with its old index. Known limit: on Windows (no change time; the creation time does not change on an in-place write) and on filesystems that report no inode, a same-size edit in the middle of a file, outside the hashed first and last 64 KiB, with its modification time set back is not noticed. A 1-hour long-GOP file (215,785 frames) opens in 33–35 ms from the cache against 0.46–0.50 s for the scan. Intra-only MXF (DNxHR, ProRes) opens from the file's index table segments, CBR or VBR, without demuxing (it was a packet scan: 1.7 s for UHD DNxHR). Long-GOP MXF is still scanned, then cached.

**Colour.** Each frame carries its matrix (BT.601, 709, 2020 NCL, 240M, FCC; a Y'CbCr layout tagged with the identity matrix is read as G, B, R), range, primaries, transfer and chroma siting. Values the stream leaves unspecified are guessed with the industry convention (mpv, Resolve): 709 from 720 lines up, 601 below; limited range for Y'CbCr; and marked as guesses. **This deliberately differs from the reference app**, which reads every untagged source as 601 and maps 240M and FCC tags to 601. `VideoOptions::color` overrides matrix, range, primaries and transfer per source; importing a reference-app project must set `matrix: Bt601` for untagged sources without a `media.colorMatrix` (and for 240M/FCC-tagged ones) to keep their look. See "Decisions and deliberate divergences from the reference" in the architecture doc. Each layer's shader reads integer samples, normalises them per H.273 (limited range scales by a bit shift, not 1023/255), upsamples chroma bilinearly at its siting, applies the matrix in f32, and writes `Rgba16Float` (see "Frames, upload and compositing"):
- *Scene-referred* (default): the inverse of the camera curve. That is BT.709 OETF⁻¹ for SDR (601/709/2020), sRGB, linear, γ2.2/2.8 and 240M, and HLG OETF⁻¹ giving scene light 0–1. PQ is display light by definition: cd/m² ÷ 100.
- *Display-referred* (the monitor uses this): BT.1886 (γ 2.4) for SDR, PQ as above, and HLG with the BT.2100 OOTF for a 1000 cd/m² display. 1.0 = 100 cd/m².
- **Where scaling and blending happen** (one place in code: `splice_render::composite::WORKING_SPACE`). Scaling resamples a layer's own samples in its signal domain (Y'CbCr or R'G'B' before the transfer function), premultiplied by alpha, so transparent pixels carry no colour into their neighbours. Blending (opacity, "over", dissolves) happens in linear light in the target's primaries (`ComposeSettings::target_primaries`, BT.709 by default): each layer is linearised with its own transfer function and converted from its own primaries with a 3×3 matrix (Bradford-adapted when the white points differ), so a BT.2020 layer composited with a BT.709 one is converted, not reinterpreted. `Converter` (one frame on its own) keeps the frame's primaries. Frame alpha is straight (`VideoFrame::alpha`); premultiplied sources are unpremultiplied before filtering.
- Frames also carry the sample aspect ratio, the display-matrix rotation and flip, the scan type (progressive; interlaced with field order, e.g. H.264 MBAFF; or a single field, for field-coded HEVC, which FFmpeg outputs as half-height pictures at the field rate: `VideoInfo::field_coded` says so), HDR10 mastering-display and content-light metadata, and the duration. `VideoInfo` adds the start timecode (MOV tmcd, stream or container metadata) and follows mid-stream size and format changes.
- The converter refuses frames whose sides exceed the device's `max_texture_dimension_2d` or that have more than `MAX_PIXELS` (8192 × 4352) pixels, with `Error::TooLarge`, before allocating. Upload and dispatch run inside wgpu error scopes, the device's uncaptured-error handler logs instead of panicking, and the player catches panics at the render boundary, so a hostile file cannot take the process down.
- Presentation encodes for an sRGB surface. HDR surfaces (`wgpu` 30 colour spaces) are not used yet.

**Hardware decode.** VAAPI (H.264, HEVC) on Linux, D3D11VA then D3D12VA on Windows, through FFmpeg's `hw_device_ctx`. If the device, driver or profile is missing, the decoder falls back to software, and `--info` and the overlay say why. Hardware decoders run single-threaded: with frame threads, Intel VAAPI returned abandoned surfaces after a flush. A hardware decode error during a seek (the UHD 630 still reports "Failed to sync surface" now and then on long-GOP HEVC Main10) is retried from an earlier keyframe, and then completed by a software decoder, which serves the following frames until the next seek. A seek never fails because of the hardware path. The Linux SDK dynamically links the system libva and libdrm runtimes, which must be installed even for software decoding.

**Frames, upload and compositing.** A `VideoFrame` is `Pixels::Cpu` (planes that reference the decoder's `AVFrame`, reference counted; cloning a frame clones a reference, and rows are read in place, negative line sizes included) or `Pixels::Hardware` (a VAAPI surface or a D3D11 texture kept alive by the frame; `VideoOptions::hardware_frames`). FFmpeg's decoders allocate pictures from their own pools, and the crate's swscale conversions and hardware downloads use pools of their own (`picture_allocations()`), so steady-state playback makes no picture allocation. `Uploader` copies rows from the `AVFrame` straight into one of four mapped staging buffers (several threads for large frames) and records the buffer-to-texture copies at once, so uploads run ahead of the composites that read them; textures come from a pool. Samples narrower than four bytes are packed two or four to a texel (`Rg16Uint`, `Rgba8Uint`): on the UHD 630 a buffer-to-texture copy into 2-byte texels took four times as long as the same bytes into 4-byte ones. The planes stay in the source's format (8/10/12/16-bit, subsampled); `GpuFrame` is what a GPU frame cache keeps. `Compositor` draws layers into an `Rgba16Float` target at output resolution, premultiplied "over" in linear light; each layer converts in its own draw with a fragment shader generated for its layout (plane, channel, shift, mask, packing and subsampling are constants; no per-pixel lookups or `switch`), 1:1 (`textureLoad`) or bilinear when scaled or rotated (`textureGather`: four samples per fetch, alpha-weighted, in f32). Bilinear is a 2×2 footprint, not an area filter: below half size it skips source pixels (see "Known gaps"). `Affine::fit_frame` applies the frame's sample aspect ratio (720×576 with 16:15 pixels fits as 4:3). A `GpuFrame`'s textures are only reachable inside `splice-render`, and a retained frame is never written again: the uploader only reuses textures whose frames have been dropped. There is no full-size float intermediate: a UHD source in a 1080p monitor converts the 2 million pixels it covers. `Converter` (tests, headless) is the single-layer 1:1 case.

**Decode-ahead, frame cache, decoder pool.** `ReadAhead` runs one worker per playing stream that fills a bounded queue through the `FrameCache` (RAM budget, keyed by source identity and frame number, holding the decoder's buffers by reference): forward in decode order, in reverse by chunks of at least 12 frames (a whole GOP for long-GOP media) decoded once into the cache, the next chunk prefetched while the queue is full, and at J/K/L shuttle steps. Every request starts a generation; the consumer only ever receives frames of its generation, at the number it asks for or the newest one due, never behind one already handed out. A new request wakes a consumer waiting for an old one; a worker that cannot be spawned is an error from `ReadAhead::new`, not a panic; and dropping a read-ahead interrupts a decoder still blocked in FFmpeg (after 100 ms) instead of waiting for it. `DecoderPool` keeps an LRU of open decoders keyed by file identity (a replaced file gets a new decoder, an interrupted decoder is not reused), shares each file's index between them (at most 64 indexes, dropped with idle decoders), and keeps the sum of their decode threads within one budget (closing idle decoders to make room).

**Zero-copy (Linux, `--features zero-copy`, off by default).** Frames decoded as VAAPI surfaces are mapped to DRM PRIME (`av_hwframe_map`); each layer (`R8`+`GR88` for NV12, `R16`+`GR1616` for P010) is imported with `wgpu-hal` 30's `texture_from_dmabuf_fd` into a `GpuFrame` that owns the mapping (`dmabuf::import_frame`). The images are acquired from `VK_QUEUE_FAMILY_EXTERNAL` (layout `GENERAL` → `SHADER_READ_ONLY_OPTIMAL`) before the first read and released after the last, with raw Vulkan barriers on wgpu's queue; dropping the frame waits for its last composite before the surface goes back to the decoder. `av_hwframe_map` with `READ` has already synchronised the surface, so there are no pending implicit fences. On the UHD 630 (ANV) HEVC Main10 at 1080p and UHD composites identically to the copying path (maximum difference 0, 120 frames each with 4 surfaces held). Not by the book yet, so still off by default: VAAPI is a *foreign* owner, for which Vulkan has `VK_QUEUE_FAMILY_FOREIGN_EXT`, and wgpu-hal 30 does not enable that extension; the Vulkan validation layer is not installed here, so the barriers are unvalidated. Layers with more than one plane (composed exports) are refused. `dmabuf::import_frame` is an `unsafe fn`: it submits raw Vulkan barriers on wgpu's queue, so the caller must guarantee nothing else submits to that queue meanwhile. `--bench --zero-copy` exits non-zero when an import fails, nothing was imported, or no frame was compared with the copying path (a run that picked another GPU than the VAAPI device used to report success with nothing compared). Windows (D3D11VA → shared texture → DX12) is not implemented: `--bench --zero-copy` fails saying so.

**Inputs.** Media opens through the `file` protocol only (`protocol_whitelist=file`, inherited by every nested open, so a playlist or `concat` script cannot reach `http:`), only for regular files (a FIFO would block in `open(2)` forever), and under an `AVIOInterruptCB` deadline (`InputOptions::io_timeout`, 20 s per open/read/seek) so FFmpeg's retry loops cannot hang. A read the kernel itself blocks in (a dead hard-mounted share) cannot be interrupted; the player decodes on its own thread.

**Errors.** Open and seek failures, an expired deadline and 64 failed frames in a row are fatal (`Error::is_fatal`). A corrupt packet or frame is a per-frame `Error::Decode`: `next_frame` returns it once and the next call continues with the next frame, correctly numbered. The player logs it and keeps playing; headless rendering reports the frame and continues.

**Threads.** `VideoOptions::threads` defaults to the core count capped at 8 (it was FFmpeg's automatic count: one frame thread per core for every decoder). Several decoders at once share the machine through `DecoderPool` (or `VideoOptions::threads_for(n)`). Measured: 24 decoders of 720p H.264 peaked at 1.97 GB with automatic threads and 0.55 GB with 2 each. Intra-only codecs up to about 1080p use slice threads (`ThreadKind::Auto`): a picture comes out as soon as it is decoded, so a seek costs one picture (ProRes 422 HQ 1080p: 6.8 ms instead of 21 ms with frame threads). At UHD frame threads keep their throughput (ProRes 422 HQ UHD: 13 ms per picture with 8 frame threads, 23 ms with 8 slice threads).

**Audio.** `AudioDecoder` places samples by timestamp on the video's timeline (sample 0 = first shown frame), so A/V offsets in the container are kept. `AudioReader` reads that as a continuous signal at the output rate: each stream's own start time places it (silence before it starts, in gaps and after it ends); at the source rate the samples pass through exactly; otherwise `rubato`'s synchronous FFT resampler runs at the exact rational ratio, seeks start on a period of the ratio early enough to fill the filter, and the filter's delay is removed, so every output sample sits at its exact timeline position. Splice applies ordered, non-overlapping rate-1 MOV/MP4 audio edits to the sample: FFmpeg's MOV demuxer applies them per packet (1024 PCM samples), so a two-entry edit list was off by up to a packet (128 samples early through Splice, 448 late through FFmpeg's command line); Splice opens such audio with `ignore_editlist` and maps media time to presentation time from the edit list itself (`splice-media/src/mov.rs`). Containers with coarse timestamps (Matroska's 1 ms) are kept contiguous instead of following the rounded stamps. A gap before the audio starts is silence that is produced as it is read, never materialised. The player reads ahead into a queue at the device rate, and the clock is the next sample the device will play. With no device the player runs on the wall clock.

## Tests

`cargo test` makes its own media with `ffmpeg` and checks:

- **Exact frames** (`splice-media/tests/exact_frames.rs`). Each source burns its frame number into eight luma blocks (the reference test's idea, sized to survive lossy codecs). Codecs and containers: ProRes 422 HQ (MOV, MXF), ProRes 4444 with alpha, DNxHR HQ (MXF), DNxHR HQX 10-bit (MOV), H.264 8-bit long GOP with B-frames, H.264 High 4:2:2 10-bit (MOV, MXF), HEVC Main10 open GOP, MPEG-TS short GOP and a long open GOP starting at 3600.5 s, VFR on a 600-tick time base, a container starting on the audio (reference cases), and intra-only MOV with edit lists. For each: every frame decoded in order is the frame it claims to be and has ffprobe's timestamp, and 50–100 seeks (random, both ends, and either side of keyframes) return exactly the requested frame, checked by picture and by number. The container index is compared with a packet scan. With `SPLICE_TEST_HW=vaapi` the same checks run on the hardware decoder (they pass here on the UHD 630). Missing hardware falls back to software.
- **Colour** (`splice-render/tests/color.rs`, on lavapipe/WARP). Y'CbCr patches at 8, 10 and 12 bits, 4:2:0, 4:2:2 and 4:4:4, BT.601/709/2020, limited and full range (48 cases), decoded and converted, against zimg (`zscale` to `gbrpf32le`) and against exact f64 maths: worst 0.499 codes at 10 bits. The linear output round-trips through each curve (BT.709 scene/display, sRGB, linear, PQ, HLG with and without the OOTF) within 0.5 codes. NV12/P010 convert identically to planar. ProRes 4444 alpha matches FFmpeg's decode within 0.5 codes over 256 levels.
- **Audio** (`splice-media/tests/audio.rs`). 24-bit PCM in MOV, WAV and MXF is sample-exact, including seeks to a sample. A click is found at the right timeline sample with the audio 0.5 s late, the picture 0.25 s late and the picture 1 s late. AAC equals FFmpeg's decode, with priming removed.
- **Robustness** (`splice-media/tests/robustness.rs`). 40 passes of audio decode over a ProRes + PCM file and video decode with seeks over the same file keep RSS and open descriptors flat (each leaked pass would be about 3 MB), and LeakSanitizer runs every `splice-media` test in CI. A transport stream cut at a 188-byte boundary a third of the way in: frame 0 is the first decodable picture, every frame is reachable by seeking, and audio is placed against that picture. A corrupt ProRes frame is one per-frame error and decoding continues. Directories, FIFOs, missing files, HLS playlists and concat scripts pointing at `http:` are refused quickly; a zero I/O deadline aborts the open. A transport stream that changes size and pixel format mid-way is decoded with per-frame formats and `info()` follows. MBAFF reports interlaced frames with their field order, field-coded HEVC reports fields. SAR, rotation, timecode, durations and HDR10 metadata are read. Untagged sources follow the height rule and the override. With VAAPI (`sudo -g render` here, `SPLICE_TEST_HW=vaapi` to require it), 124 seeks on long-GOP HEVC Main10 are exact and forced hardware failures are completed in software. An H.264 program stream with a timestamp on the first packet only indexes and seeks every picture.
- **A/V start offsets** (`splice-media/tests/av_offsets.rs`). An MPEG-TS with the audio 579 ms after the picture, MP4 and MOV with a delayed audio track (AAC, PCM), and a MOV cut by stream copy with edit lists: a click at a known sample of the original is heard exactly `(click time − time of the first shown frame) × rate` samples after the first shown frame (whose burned-in number says which instant it is), at 48 kHz (source rate) and resampled to 44.1 and 96 kHz. Reading after a seek equals reading straight through (exactly at the source rate, within 6·10⁻⁸ resampled). Both test files are made exact: FFmpeg's MP4 muxer rounds an empty edit to its 1 ms movie timescale (32 samples off in the file itself), and a stream-copy cut between frames starts the video at the next frame but the audio at the cut (20 ms off in the file); the engine plays such files as their timestamps say, as FFmpeg does.
- **Index cache and MXF** (`splice-media/tests/index_cache.rs`). A cached index equals a fresh scan and seeks exactly; a file replaced in place with the same size and its old modification time restored is scanned again (on Unix also a change in the middle only); a damaged entry is rebuilt; DNxHR and ProRes MXF open from their index tables, equal to a packet scan, in order and by seeking.
- **Playback** (`splice-media/tests/playback.rs`). Forward play hands out every frame in order with one seek; reverse play decodes each GOP once; a J/K/L script (forward and reverse at 1, 2, 4 and 8 steps, pauses, seeks) never hands out a stale or out-of-order frame, and a stale generation never yields anything; the newest due frame is handed out and late ones are counted; the cache keeps to its budget and holds the decoder's buffers by reference; the pool keeps to its thread budget and open-decoder limit, reuses decoders and drives a read-ahead.
- **Compositor** (`splice-render/tests/composite.rs`). A cross-dissolve of a 4:4:4 and a 4:2:0 layer at five opacities, opacity over a background, scale and translation, a whole-pixel offset with a crop, a quarter turn, and a UHD-shaped 4:2:2 layer downscaled 4× into a quarter of the output, all against f64 maths per pixel; one pipeline per layout; uploads reuse staging buffers and textures. Transparent colour does not bleed into scaled output; premultiplied sources are unpremultiplied; 720×576 with 16:15 pixels shows 4:3; a BT.2020 red composited into a BT.709 target is converted (BT.2087 matrix), not reinterpreted.
- **Siting and limits** (`splice-render/tests/siting_and_limits.rs`). Random chroma fields (every chroma sample an edge) at 4:2:0 and 4:2:2, sited left, centre and top-left, at even and odd sizes, against an f64 reference built from the H.273 siting definitions: within one f16 step. Identity-matrix 4:4:4 reads as G, B, R; 240M and FCC use their own coefficients. 17000 × 64 and 16384 × 16384 frames are refused with an error, not a panic.
- **Ground truth** (`splice-media/tests/ground_truth.rs`). FFmpeg's own sequential decode of MPEG-2 in a program stream with B-pictures, H.264 in a program stream, a transport stream cut mid-GOP, open-GOP H.264, VFR and a MOV with edit lists: every frame by number, decoded in order and by seeking forwards and backwards through the file, and through the pool and read-ahead forward, in reverse and scrubbing, is byte-identical to FFmpeg's; the program-stream index round-trips through the disk cache.
- **Every pixel layout** (`splice-render/tests/layouts.rs`). Every FFmpeg format the GPU path reads directly (105 in this build, listed from FFmpeg's descriptor table, so a new layout cannot ship untested) is written with FFmpeg's generic `av_write_image_line2` and compared with an f64 H.273 oracle at 1:1 and at half size. It found that 32-bit integer formats (gray32, gbrap32) read as black; they now go through the swscale fallback.
- **Edit lists and offsets, more**: two-entry edit lists on PCM audio (sample-exact) and on H.264 video (the edited frames, in order and by seeking), a gap before the audio, coarse Matroska timestamps.
- **Lifetimes and pools**: a replaced read-ahead request wakes its waiting consumer; an interrupted decoder fails fast and is not reused; the pool notices a replaced file; a retained GPU frame never changes under its consumer; a cropped VAAPI frame downloads from a surface-sized buffer; frame pools are kept and recycled; reading a frame's rows allocates nothing (`tests/allocations.rs`).
- **Licence**: every loaded FFmpeg library (libavcodec, libavformat, libavutil, libswscale, libswresample) is LGPL, not configured with `--enable-gpl` or `--enable-nonfree`, and from one build (enforced in CI; a unit test feeds it a mixed set). `ci/check_ffmpeg_licence.py` checks the library files independently.

## Results

### Media and render foundations (this change)

Same host and synthetic media as below (UHD 630, i9-10850K), the host shared with other jobs at a load average of 5–11 of 20 threads (recorded with each run; logs in the project's evidence folder). Before = the PoC as validated (`val-32` review, load 6–12). GPU stage times are GPU timestamps of eight passes back to back (a lone pass after an idle wait runs at a lowered iGPU clock). Upload + conversion is given two ways: **pipelined** is the wall time per frame with the next upload overlapping the GPU, as playback runs it (throughput); **waited** is one frame uploaded and composited and waited for, alone (latency). The 8 ms target for UHD into a 1080p monitor is met as **throughput** (6.8–7.0 ms ProRes, 5.7–5.9 ms HEVC pipelined), **not as single-frame latency** (10.0–10.5 ms ProRes, 7.8–8.0 ms HEVC waited). Review round 1 numbers: 2 runs each at a load average of 7–11; the reviewer measured 6.6–7.7 / 9.5–10.1 ms (ProRes) and 5.5–6.2 / 7.4–8.3 ms (HEVC).

| Per frame, UHD 630 | Before (PoC) | After |
|---|---:|---:|
| UHD ProRes 422 HQ: conversion (shader) | 19.6–20.3 ms | composite into 1080p **2.6–2.9 ms**; at UHD 8.3 ms |
| UHD HEVC Main10: conversion | 25.8 ms | into 1080p 2.6 ms; at UHD 8.3–8.4 ms |
| UHD ProRes 422 HQ: upload (waited) | 7.9 ms, 3 CPU copies | 8.7–9.0 ms, **1 CPU copy** (3.4–3.7 ms on 4 threads) |
| UHD ProRes 422 HQ: upload + conversion into 1080p | 26.4–26.7 ms (waited) | pipelined **6.8–7.0 ms**; waited 10.0–10.5 ms |
| UHD ProRes 422 HQ: upload + conversion at UHD | – | pipelined 12.1–12.3 ms; waited 18.9–19.4 ms |
| UHD HEVC Main10: upload + conversion into 1080p | 30.9 ms (waited) | pipelined **5.7–5.9 ms**; waited 7.8–8.0 ms |
| UHD HEVC Main10: upload + conversion at UHD | – | pipelined 12.2 ms; waited 14.7–14.9 ms |
| 1080p ProRes 422 HQ: upload + conversion | 8.6 ms (waited) | pipelined 4.0 ms; waited 5.8–5.9 ms (composite 2.1 ms) |
| 1080p HEVC Main10: upload + conversion | – | pipelined 2.7–2.8 ms; waited 6.4–6.9 ms |
| Full-size float intermediate per frame | 66 MB at UHD | none |

| Scenario (real time, 1080p output) | Before (PoC) | After |
|---|---:|---:|
| ProRes 422 HQ 1080p59.94, single stream | 120/120, 1/360 dropped | **359/359, 0 dropped** (3 runs of 3) |
| Two-stream dissolve 1080p59.94 (ProRes + HEVC Main10) | – | **358/358, 0 dropped** (3 runs of 3) |
| 4-up multicam 1080p59.94 | – | 178/179 |
| Reverse 1080p59.94 (ProRes) / HEVC Main10, 120-frame GOP | seek per frame | 343/359 (93 % cache hits) / 288/299 |
| Scrub 1080p ProRes, 8 random seeks/s | 33 ms mean seek | 80/80 within the interval, p95 16.7–17.5 ms request → presented (before review round 1, which now counts from when each seek was due and counts upload failures as dropped) |
| UHD ProRes 422 HQ 59.94, single | 0/90 | 174–175/179; review round 1: 119/119 (2 s) |
| UHD HEVC Main10 59.94, single | 0/240 | **239/239**; review round 1: 119/119 (2 s) |
| UHD dissolve (ProRes + HEVC) | – | 29.97: 172/178; 59.94: no (two UHD decodes do not fit this CPU) |
| UHD reverse, ProRes / HEVC (120-frame GOP, 25 MB pictures) | – | 29.97: 172/179 / 23.976: 106/143 (a GOP is 3 GB: more than the 1.5 GB cache) |
| Windowed under Xvfb, lavapipe, 1080p59.94 | 36–46 fps | 57.5 fps (ProRes), 53 fps (HEVC) |
| Open a seen 1-hour long-GOP H.264 file | 0.46–0.50 s scan | **33–35 ms** (cache) |

Dropped slots are reported by cause (frame not decoded in time, CPU late with this slot's and the next slot's uploads, GPU late, skipped after a stall), and the warm-up time includes the 400 ms queue pre-roll. Memory: a 5-minute 1080p59.94 loop showed 16,870 frames with 3 dropped and RSS 605.6 → 606.6 MiB (flat; most of it is the 512 MiB frame cache), no allocation of 1 MiB or more, no new pooled picture buffer, 65 distinct FFmpeg picture buffers recycled, 2 staging buffers and 6 textures in all. About 170–300 small allocations per frame remain (command encoders, bind groups, per-frame metadata), none picture-sized. LeakSanitizer is clean over every `splice-media` test. The reviewer's scripts were re-run: `seekcheck.py` exact on all 15 sources in software (324 seeks each) and 9 with VAAPI; `color.py` 70/70 cases, worst in-range 0.5 ten-bit codes on lavapipe and the UHD 630 (as before); `fuzz.py` 2,400 mutations of 8 seeds under ASan: no crash, sanitizer report, panic, hang or allocation over 1 GB.

### Proof of concept


Measured on this project's Linux build host: Intel Core i9-10850K (10 cores, 20 threads), 64 GB, Intel UHD 630 (Mesa 26 ANV for wgpu, iHD 26.1 for VAAPI), Ubuntu 26.04, FFmpeg 8.1.3 LGPL shared libraries. The host is shared and other jobs kept its load average at 12–15 of 20 threads during the runs, so treat the numbers as indicative (about ±30 %). The media is synthetic (`testsrc2` with temporal noise, so the encoders see real detail), 59.94 fps, 6 s at 1080p and 4 s at UHD, tagged BT.709. The noise makes ProRes 4444 a worst case (7.4 Gb/s at UHD). Long-GOP files use a 120-frame (2 s) GOP.

- *Decode fps*: decoding in order into system-memory planes, as fast as possible, FFmpeg choosing the threads (21 here). VAAPI figures include the download to system memory ("download"), or the DRM PRIME mapping only ("zero-copy").
- *Upload + convert*: handing the planes to wgpu, plus the GPU finishing the upload and the conversion, waited for every frame.
- *Playback*: off-screen and real time. A decode thread feeds a queue, the wall clock decides which frame is due, and a frame not decoded, uploaded and converted before its slot ends is dropped. Upload and convert are not pipelined with the next frame's decode. Present is excluded; it is measured in the window below.
- *Seek*: random seeks to an exact frame, from the request to the frame decoded (not converted).
- *Proxy build*: the reference app's edit-proxy command exactly as `media_proxy.proxy_plan` builds it (1280×720 x264 veryfast CRF 19, 2 threads, AAC), timed on the same files with the system `ffmpeg` 8.0.1. The reference app needs this file before it can play the clip at all, and then plays an 8-bit 4:2:0 720p copy, not the original.

| Clip | Mb/s | Decode fps, software | Decode fps, VAAPI (download / zero-copy) | Upload + convert ms, UHD 630 | Upload + convert ms, lavapipe |
|---|---:|---:|---:|---:|---:|
| ProRes 422 HQ 1080p | 468 | 285 | – | 9.5 | 24.3 |
| ProRes 422 HQ UHD | 1858 | 70 | – | 26.7 | – |
| ProRes 4444 1080p | 1863 | 132 | – | 19.1 | 24.1 |
| ProRes 4444 UHD | 7364 | 28 | – | 32.9 | – |
| DNxHR HQ (MXF) 1080p | 442 | 481 | – | 15.4 | 64.8 |
| DNxHR HQ (MXF) UHD | 1748 | 164 | – | 31.4 | – |
| HEVC Main10 1080p | 16 | 325 | 62 / 544 | 16.4 (zero-copy 9.6) | 56.2 |
| HEVC Main10 UHD | 55 | 117 | 28 / 200 | 34.7 (zero-copy 25.8) | – |
| H.264 High 4:2:2 10-bit 1080p | 35 | 238 | – | 16.0 | 57.3 |
| H.264 High 4:2:2 10-bit UHD | 132 | 68 | – | 29.1 | – |
| H.264 8-bit 1080p | 24 | 913 | 169 / 605 | 12.9 (zero-copy 9.4) | 95.2 |
| H.264 8-bit UHD | 88 | 196 | 58 / 215 | 30.8 (zero-copy 25.4) | – |

| Clip | Playback 23.976: fps / dropped of 240 | Playback 59.94: fps / dropped | Exact seek ms, mean / p95 | Peak RSS MiB | Reference app: proxy build |
|---|---:|---:|---:|---:|---:|
| ProRes 422 HQ 1080p | 24.1 / 0 | 59.9 / 1 of 360 | 33 / 37 | 444 | 4.3 s for 6 s (1.40× real time) |
| ProRes 422 HQ UHD | 24.0 / 0 | 0 / 240 of 240 | 142 / 164 | 1588 | 11.8 s for 4 s (0.34×) |
| ProRes 4444 1080p | 24.0 / 0 | 59.7 / 2 of 360 | 120 / 139 | 968 | 13.3 s for 6 s (0.45×) |
| ProRes 4444 UHD | 10.6 / 134 | 0 / 240 of 240 | 489 / 558 | 3055 | 35.2 s for 4 s (0.11×) |
| DNxHR HQ (MXF) 1080p | 24.1 / 0 | 60.0 / 0 of 360 | 35 / 42 | 273 | 3.1 s for 6 s (1.93×) |
| DNxHR HQ (MXF) UHD | 24.0 / 0 | 0 / 240 of 240 | 115 / 134 | 903 | 7.7 s for 4 s (0.52×) |
| HEVC Main10 1080p | 24.1 / 0 (VAAPI 24.1 / 0) | 59.8 / 1 (VAAPI 60.0 / 0) | 612 / 1282 (VAAPI 215 / 320) | 539 (VAAPI 190) | 1.9 s for 6 s (3.21×) |
| HEVC Main10 UHD | 24.0 / 0 (VAAPI 16.3 / 77) | 0 / 240 (VAAPI 0 / 240) | 1287 / 2688 (VAAPI 722 / 1130) | 1948 (VAAPI 469) | 4.5 s for 4 s (0.88×) |
| H.264 High 4:2:2 10-bit 1080p | 24.0 / 0 | 59.8 / 1 | 251 / 372 | 600 | 3.4 s for 6 s (1.78×) |
| H.264 High 4:2:2 10-bit UHD | 20.8 / 32 | 0 / 240 | 1188 / 1624 | 2127 | 7.6 s for 4 s (0.53×) |
| H.264 8-bit 1080p | 24.1 / 0 (VAAPI 24.1 / 0) | 59.9 / 1 (VAAPI 60.0 / 0) | 170 / 271 (VAAPI 160 / 263) | 339 (VAAPI 145) | 2.3 s for 6 s (2.57×) |
| H.264 8-bit UHD | 17.7 / 63 (VAAPI 24.0 / 0) | 0 / 240 (VAAPI 0 / 240) | 668 / 1111 (VAAPI 640 / 1016) | 1099 (VAAPI 331) | 3.8 s for 4 s (1.05×) |

Opening a file, including the index: ProRes MOV 13–40 ms (container index). DNxHR in MXF 0.4 s at 1080p and 1.7 s at UHD (packet scan; MXF index tables are a next step). H.264 and HEVC 18–146 ms, except 10-bit 4:2:2 H.264 UHD at 0.6 s. Every benchmark seek (about 1,400) returned the exact frame.

Windowed under Xvfb (1280×720 window, lavapipe, so the GPU work runs on the CPU too): ProRes 422 HQ 1080p played and presented at 36–46 fps against 59.94 (decode 3.8 ms, upload 1.0 ms, convert 12 ms, present 1.6 ms per frame). H.264 1080p with VAAPI decode ran at 50 fps. There is no audio device on this host: the player reported it and ran on the wall clock.

What the numbers say:
- **At 1080p every format plays from the original in real time** at 23.976 without drops, and at 59.94 with 0–2 drops out of 360, on an integrated GPU from 2020 (UHD 630). The reference app first spends 0.3–3× the clip's length building a proxy, then shows a 720p 8-bit stand-in.
- **UHD at 23.976**: ProRes 422 HQ, DNxHR HQ and software HEVC Main10 play without drops. UHD H.264 (8-bit software, 4:2:2 10-bit) and HEVC through VAAPI drop some frames. Worst-case UHD ProRes 4444 (7.4 Gb/s) decodes at 28 fps but drops frames once upload and conversion are added.
- **UHD at 59.94 does not play on this machine.** Upload plus conversion on the UHD 630 takes 25–35 ms against a 16.7 ms slot, and every frame misses. Optimising the shader halved its cost on this GPU (50 to 28 ms for UHD ProRes 422 HQ). Next: pipeline upload and conversion with the next decode, generate a shader per pixel layout, and test on a discrete GPU. The GTX 1080 here only has nouveau/NVK at boot clocks: 21 ms.
- **VAAPI is slower than software decode here** (20 CPU threads), because copying the surface to system memory dominates: HEVC Main10 1080p is 62 fps with the copy and 544 without it. VAAPI's value is the zero-copy path and much lower memory (190 vs 539 MiB).
- **Long-GOP seeks cost a GOP**. A 120-frame GOP means up to 2 s of decode at UHD, which is why editors cache. Intra-only codecs seek in 33–490 ms.
- **Memory** is mostly FFmpeg's frame-thread pool: 21 threads, each holding a frame, and two decoders are open during the benchmark (measured before the default was capped at 8 threads per decoder).

What ran where: decode, tests and benchmarks on real hardware (the CPU and the UHD 630, through VAAPI and ANV). Colour and alpha tests ran on lavapipe locally and in CI, and on WARP on Windows CI. The windowed runs used lavapipe under Xvfb, because Xvfb has no DRI3 and Mesa cannot present a hardware Vulkan device to it. **Not verified:** a real Windows GPU, D3D11VA/D3D12VA decoding (CI has no GPU, so only the fallback is tested), NVDEC, HDR display output, Wayland, a physical display and an audio device.

### Render engine (Phase 2)

`splice-engine` and `splice-cli`; rules, API and what is not rendered yet are in `splice-engine/README.md`, and every deliberate difference from the reference in the architecture document. Measured on the same host (i9-10850K, UHD 630 through ANV and VAAPI, or lavapipe), release build, with the host shared: load averages are given per run. Media: ProRes 422 HQ, `testsrc2` with temporal noise, 29.97 fps. "Playback" is a `PlaybackSession` (decode-ahead workers) rendering into a monitor texture, the GPU waited for every frame (`splice bench`); the slot is 33.4 ms.

| Timeline, per frame | UHD 630 | lavapipe |
|---|---:|---:|
| 3 layers 1080p (full frame, a 60 % picture, a 40 % rotated picture at 80 % opacity), playback into 1080p | **23.1 ms** mean, p95 28.0, **0 of 195 over the slot** (load 24) | 26.4 ms, p95 29.7, 0 of 75 over (load 17) |
| Dissolve of two UHD layers + a title, playback into a 1080p monitor | 32.3 ms, p95 38.9, 8 of 55 over (load 23); 16 ms of it is the CPU upload of two UHD frames | 50.8 ms |
| The same at UHD output | 55.5 ms (load 23) | 123.5 ms |
| Export, 3 layers 1080p → ProRes 422 HQ (240 frames) | **12.7 s** (18.9 fps): render 28 ms, GPU conversion and read-back 20 ms, encode 1.4 ms (load 7) | 34.3 s (7.0 fps) |
| Export, UHD dissolve + title → ProRes 422 HQ (60 frames) | 12.8 s (4.7 fps): render 41 ms, GPU and read-back 82 ms, encode 43 ms | 30 frames in 10.2 s (2.9 fps) |
| Export, 3 layers 1080p → H.264 (`h264_vaapi`, 240 frames) | 14.3 s, encode 2.9 ms per frame (before the encoder-thread fix, load 15) | – |
| Export with double-buffered read-back, 3 layers 1080p (45 frames) → ProRes 422 HQ, same fixture before and after, four alternating runs | before (one frame at a time) median **17.7 fps** (render 22 ms, waiting for read-back 21 ms, encode 1.5 ms); after **21.6 fps** (render 26 ms, waiting 5 ms, encode 2 ms); load 32–36 | – |

So real-time 1080p playback of a three-layer timeline is met on the UHD 630 at 29.97 (and on lavapipe); 59.94 is not (23 ms per frame). The UHD dissolve plays in a 1080p monitor at about 30 fps, limited by uploading two UHD frames per frame on a loaded CPU. Exports double-buffer the read-back: frame N's planes are converted and copied on the GPU while frame N + 1 is decoded, uploaded and composited, and N is encoded after that; the CPU's render (decode and upload) is now the limit. Before encoder threads were turned on, `prores_ks` ran on one thread (550 ms per 1080p frame); FFmpeg's encoders default to one thread when the caller does not ask. Evidence: the project's evidence folder, `native/engine/perf`.

Tests (`splice-engine/tests/engine.rs`, lavapipe/WARP): every timeline frame of cuts with In points, 2× and 37 % speed, reverse, a ramp through a freeze, and a 25p source in a 24p sequence shows the reference rule's source frame; the export writes exactly the frames the monitor shows (FFV1, ProRes MOV, DNxHR MXF, with range and start timecode); fit, scale, offset, pillarbox and crop edges land on the reference's pixels; dissolve, dip, wipe and fade-in values per frame within 1.5 10-bit codes; transitions to and from disabled clips; track order, hidden tracks, disabled clips, gaps; titles; later-phase features reported, not dropped; playback decodes ahead. `splice-media/tests/encode.rs`: all 15 software presets written and read back (codec, pixel format, size, rate, colour tags, timecode, PCM sound; FFV1 exact, ProRes HQ within 0.25 codes), and VAAPI H.264 High, HEVC Main and Main 10 (`hvc1`) where a device opens (`SPLICE_TEST_HW_ENCODE=1` requires one; they pass on the UHD 630). H.264 and HEVC default to constant quality (the reference's CRF 20 and 22) when no bit rate is asked for: VAAPI's bit-rate mode quantised small pictures coarsely enough to change burned-in frame codes. `splice-engine/tests/review.rs`: a failed or cancelled export leaves the destination untouched and no partial file; each media item reads its untagged source with its own `colorMatrix` (a tag wins); the start timecode wraps at midnight at every broadcast rate; a subclip reports its parent's RAW; a broken file outside the range does not stop the export; caches stay bounded and are released; the background setting is restored; playback waits only for the frame on screen. `splice-cli/tests/cli.rs`: ranges as timecodes, frames and seconds; `validate` refuses what `export` refuses; Ctrl-C cancels cleanly. The reference application's render tests run against `splice` through `tests/renderer_under_test.py` (`SPLICE_RENDERER=native`); CI runs the ones that pass (`ci/conformance.py`), and the architecture document lists the rest with reasons.

## Licences

Splice's own code has **no licence yet**: the project's licence is the owner's open decision (see the repository README), so the crates here declare none. `cargo-deny` runs on Linux and Windows CI with **advisories**, licences, bans and sources: only MIT, Apache-2.0 (with the LLVM exception), BSD-2/3, ISC, Zlib, WTFPL and Unicode-3.0, only crates.io, and no crate with a RustSec advisory or a yanked version.

Splice builds its own LGPL-2.1-or-later shared FFmpeg libraries for Linux and Windows. Each player artifact includes the exact source inputs, build script, notices and licence. The GPL command used to generate test media is separate. Codec patent licensing is a separate consideration for H.264, HEVC, AAC, AC-3 and ProRes, among others. See the [SDK build instructions](ffmpeg/README.md).

## Known gaps

- **Scaling below half size** uses the 2×2 bilinear footprint, not an area filter: a UHD source in a 960×540 window skips source pixels (aliasing on fine detail). A mipmap or box prefilter is the fix.
- **4:2:0 with alpha**: chroma is filtered alpha-weighted with the alpha at its own (luma) positions only when chroma is not subsampled; subsampled chroma with alpha is filtered without alpha weights.
- **Repeated, overlapping or reordered audio edits**, and edits with a rate other than 1 (dwell or speed edits), use FFmpeg’s packet-level edit handling. This preserves presentation order when the demuxer must seek back in the source. Video edit lists are FFmpeg's (exact to the picture).
- **Index cache**: the same-size middle edit with a restored modification time on Windows and inode-less filesystems (see "Index cache and MXF").
- **Zero-copy**: `VK_QUEUE_FAMILY_EXTERNAL`, not `FOREIGN` (unvalidated); D3D11 not built.
- **Engine**: decoding and upload for an export run on the calling thread (only the GPU read-back overlaps); a wipe on a scaled or rotated layer differs from the reference's edge by a column or two; playback decode-ahead keys workers by source file, so two clips of one file play from one worker; no GPU frame cache across scrubs beyond the last 24 uploads; nested sequences render only on their own (`SequenceId::Nested`), not as clips.
- **Allocations**: about 170–300 small allocations per frame remain (command encoders, bind groups, per-frame metadata), none picture-sized; FFmpeg's and libc's own allocations are not counted by the benchmark.

## Next steps

Done in the media and render foundations (see the architecture doc): one frame type, pooled buffers without plane copies, deferred per-layout conversion in a compositor, a decoder pool with an index cache and MXF index tables, decode-ahead with a frame cache, `rubato` audio, slice threads for intra codecs, the DMA-BUF ownership transfers.

- Measure on a discrete GPU and a real Windows machine (and NVDEC, HDR output).
- D3D11VA → shared texture → wgpu DX12 zero-copy on Windows: the frame side exists (`HwSurface::d3d11_texture`); FFmpeg's frame pool must create shareable textures (`D3D11_RESOURCE_MISC_SHARED_NTHANDLE`), opened in D3D12 and wrapped with wgpu-hal's DX12 `texture_from_raw` per plane. To measure on a Windows GPU: `splice-player --bench --zero-copy clip.mp4` (it reports that the import is missing today), then the same with `--hw d3d11va` against `--bench`.
- DMA-BUF: enable `VK_EXT_queue_family_foreign` (needs device creation outside `wgpu`'s default) and run under the validation layer, then turn `zero-copy` on by default.
- Container indexes for long-GOP MOV/MP4 (ctts) and MXF long-GOP index entries, so no file is scanned even once.
- A GPU frame cache of `GpuFrame`s for scrubbing what is already uploaded; two decoders per stream for UHD reverse play; fewer small allocations per frame (cache bind groups per pooled texture set).
- Audio device choice, multichannel output, and output-latency compensation in the clock.
- HDR surfaces (`wgpu` 30 colour spaces), a wide-gamut working space by default, and tone mapping for SDR monitors.
