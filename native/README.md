# Splice native (proof of concept)

The start of the Rust rewrite planned in [`docs/native/architecture.md`](../docs/native/architecture.md): Phase 0 without the interface-toolkit spike. It shows that decoding inside the process into a GPU window removes the reason the Electron app builds proxies. ProRes, DNxHR, HEVC Main10 and 10-bit 4:2:2 H.264 are decoded and played directly, on **Windows and Linux**.

| Crate | Does |
|---|---|
| `splice-media` | Opens media through FFmpeg's libraries linked in-process (`ffmpeg-next` 9.1). Demux, a frame index, **frame-exact seeking**, decoded video with its colour metadata, decoded audio as f32 on the same timeline. Hardware decode with VAAPI (Linux) or D3D11VA/D3D12VA (Windows), falling back to software. |
| `splice-render` | `wgpu` 30. Uploads decoded planes as integer textures and converts them in a compute shader to **16-bit float linear light** (and the R'G'B'A signal) with the frame's matrix, range and transfer. Presents to a window or reads back. On Linux, with the off-by-default `zero-copy` feature, it can import VAAPI frames as DMA-BUF textures without a copy. |
| `splice-player` | The binary: a winit window with sound (`cpal`, audio clock), stats overlay and keys. Also headless rendering, benchmarks and `--info`. |
| `splice-testmedia` | Test helpers that make synthetic media with the `ffmpeg` program at test time (nothing is committed). |

## Build

Rust 1.100.1, pinned in `rust-toolchain.toml` (rustup installs it on first use; `cargo +stable` works too while stable is the same release), and FFmpeg 6.1–9.1 development libraries.

- **Linux**: either the distribution's packages (`libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev`, plus `clang libclang-dev pkg-config libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev`), or set `FFMPEG_DIR` to an LGPL shared build (as CI does) and run with its `lib/` on `LD_LIBRARY_PATH`. The window needs `libxkbcommon-x11` at run time. VAAPI needs `libva` and a driver. Without them the player decodes in software (see "Hardware decode").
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
splice-player clip.mov                       # window + sound
splice-player --hw none --gpu software clip.mov
splice-player --headless --frames 0,24,100-110 --out frames/ clip.mov
splice-player --bench clip.mov [--fps 23.976] [--playback-only]
splice-player --bench --zero-copy clip.mp4    # only when built with --features zero-copy
splice-player --info clip.mov                # streams, index, hardware attempts, FFmpeg licence
```

Keys: **space** play/pause; **←/→** step a frame; **J/K/L** shuttle (reverse, stop, forward; repeat to double, up to 8×); **Home/End**; **click** to seek to that fraction of the clip; **S** hides the stats; **Q/Esc** quits.

The overlay shows the decoder in use, the GPU, decode/upload/GPU/present milliseconds, frame, rate, dropped and presented frames, and the audio device (or why the wall clock is used).

Headless output, per frame N: `frame_N.png` is a 16-bit RGBA PNG of the R'G'B'A signal. `frame_N.rgba16f` is the linear-light frame as raw little-endian half floats (RGBA, row-major, width × height × 8 bytes). `timings.json` holds seek, upload, GPU and read-back times, the decoder and the colour metadata.

Environment: `SPLICE_GPU=software` (lavapipe/WARP), `SPLICE_GPU_ADAPTER=<part of a name>` (for example `Intel`), `SPLICE_VAAPI_DEVICE=/dev/dri/renderD…`, `WGPU_BACKEND`, `SPLICE_FFMPEG_LOG=warning|info|debug`.

## How it works

**Bindings.** `ffmpeg-next` 9.1 with `ffmpeg-sys-next` 9.1.1. Both were released in November 2026, support FFmpeg 4.x to 9.1 (so Ubuntu's 6.1 and 8.0 and the pinned 8.1 all work), have about 9.4 million downloads, are WTFPL, and expose the raw API for hardware contexts. `ffmpeg-the-third` 6.0 (August 2026) is an active fork with a smaller user base and an API that changes more. `rsmpeg` 0.18 has not been released since August 2025. All `unsafe` is in `splice-media/src/ffi.rs` and `splice-render/src/dmabuf.rs`, and each block states its invariant (`clippy::undocumented_unsafe_blocks` is denied).

**Time.** No `f64` seconds in the public API. A frame carries its `pts` in the stream `time_base` (both exact), `time` as a reduced fraction of seconds from frame 0, its frame number and its `duration`. Audio positions are integer samples, placed by exact rational arithmetic and one rounding to the nearest sample. Seeks take a frame number or a rational time. Only the player's clock and overlay convert to `f64`. `splice-media::time::Rational` is a small local type until `splice-model`'s exact `Time` lands; the two should then unify (see the architecture doc).

**Frame numbers and seeking.** Frame N is the Nth shown frame in presentation order, counting from the first picture that can be decoded. A stream that starts mid-GOP (a transport stream cut at a byte offset, a broadcast recording) begins with packets that reference missing pictures: the index drops everything before the first keyframe, and a short decode at open drops leading pictures the decoder will not output (open-GOP pictures before a recovery point). The timeline origin passed to the audio decoder is that first decodable picture. The index of every shown frame's timestamp comes from the container's sample table when the codec is intra-only (ProRes and DNxHR in MOV: nothing is read, so opening is instant). Otherwise it comes from one demux pass over the packets, skipping packets the demuxer marks as discard (edit lists). A seek goes to the last keyframe at or before the target and decodes forward until the frame whose timestamp is exactly the target's. If the first frame out is already past the target, or the target never appears, it backs off by twice as many keyframes and tries again. The reference app learned the hard way that this happens: MPEG-TS lands on the *next* keyframe (`render_movie.stream_seek`), and open-GOP HEVC drops leading pictures. Transport streams seek by byte position instead of timestamp. When every packet's pts equals its dts but the codec reorders pictures (FFmpeg's own MXF writer does this with long-GOP H.264), frames are numbered in decoder output order from each keyframe, which is exact for closed GOPs.

**Colour.** Each frame carries its matrix (BT.601, 709, 2020 NCL, 240M, FCC; a Y'CbCr layout tagged with the identity matrix is read as G, B, R), range, primaries, transfer and chroma siting. Values the stream leaves unspecified are guessed with the industry convention (mpv, Resolve): 709 from 720 lines up, 601 below; limited range for Y'CbCr; and marked as guesses. **This deliberately differs from the reference app**, which reads every untagged source as 601 and maps 240M and FCC tags to 601. `VideoOptions::color` overrides matrix, range, primaries and transfer per source; importing a reference-app project must set `matrix: Bt601` for untagged sources without a `media.colorMatrix` (and for 240M/FCC-tagged ones) to keep their look. See "Decisions and deliberate divergences from the reference" in the architecture doc. The shader reads integer samples, normalises them per H.273 (limited range scales by a bit shift, not 1023/255), upsamples chroma bilinearly at its siting, applies the matrix in f32, and stores `Rgba16Float`:
- *Scene-referred* (default): the inverse of the camera curve. That is BT.709 OETF⁻¹ for SDR (601/709/2020), sRGB, linear, γ2.2/2.8 and 240M, and HLG OETF⁻¹ giving scene light 0–1. PQ is display light by definition: cd/m² ÷ 100.
- *Display-referred* (the monitor uses this): BT.1886 (γ 2.4) for SDR, PQ as above, and HLG with the BT.2100 OOTF for a 1000 cd/m² display. 1.0 = 100 cd/m².
- Primaries are carried through, not converted (the working-space choice belongs to `splice-render` proper). Alpha is straight, not premultiplied, and frames say so (`VideoFrame::alpha`).
- Frames also carry the sample aspect ratio, the display-matrix rotation and flip, the scan type (progressive; interlaced with field order, e.g. H.264 MBAFF; or a single field, for field-coded HEVC, which FFmpeg outputs as half-height pictures at the field rate: `VideoInfo::field_coded` says so), HDR10 mastering-display and content-light metadata, and the duration. `VideoInfo` adds the start timecode (MOV tmcd, stream or container metadata) and follows mid-stream size and format changes.
- The converter refuses frames whose sides exceed the device's `max_texture_dimension_2d` or that have more than `MAX_PIXELS` (8192 × 4352) pixels, with `Error::TooLarge`, before allocating. Upload and dispatch run inside wgpu error scopes, the device's uncaptured-error handler logs instead of panicking, and the player catches panics at the render boundary, so a hostile file cannot take the process down.
- Presentation encodes for an sRGB surface. HDR surfaces (`wgpu` 30 colour spaces) are not used yet.

**Hardware decode.** VAAPI (H.264, HEVC) on Linux, D3D11VA then D3D12VA on Windows, through FFmpeg's `hw_device_ctx`. If the device, the driver, the profile or libva itself is missing, the decoder falls back to software, and `--info` and the overlay say why. Hardware decoders run single-threaded: with frame threads, Intel VAAPI returned abandoned surfaces after a flush. A hardware decode error during a seek (the UHD 630 still reports "Failed to sync surface" now and then on long-GOP HEVC Main10) is retried from an earlier keyframe, and then completed by a software decoder, which serves the following frames until the next seek. A seek never fails because of the hardware path. libva is checked with `dlopen` first, because the FFmpeg-Builds LGPL libraries load it through stubs that **abort the process** when it is missing (CI found this).

**Zero-copy (Linux, `--features zero-copy`, off by default).** A VAAPI surface is mapped to DRM PRIME (`av_hwframe_map`). Each layer (`R8`+`GR88` for NV12, `R16`+`GR1616` for P010) is imported with `wgpu-hal` 30's `texture_from_dmabuf_fd` and converted like uploaded planes. On the UHD 630 (Mesa ANV) it works for H.264 and HEVC Main10 at 1080p and UHD. Import takes 0.04 ms, and the converted picture is identical to the copying path's (maximum difference 0.0). `dmabuf::import` takes ownership of the mapping and returns an `ImportedFrame` holding the textures and the mapping (which references the decoder's surface); the converter records the submission that reads it, and dropping it waits for that submission before releasing the textures and then the mapping, so the decoder cannot reuse a surface the GPU is reading. What is still not sound, and why the feature is off: the imported image is declared already readable instead of being acquired from `VK_QUEUE_FAMILY_FOREIGN_EXT` with an ownership transfer and a wait on the DMA-BUF's implicit fences; `wgpu-hal` 30 has no hook for that barrier. Layers with more than one plane (composed exports) are refused. The copying path is the default.

**Inputs.** Media opens through the `file` protocol only (`protocol_whitelist=file`, inherited by every nested open, so a playlist or `concat` script cannot reach `http:`), only for regular files (a FIFO would block in `open(2)` forever), and under an `AVIOInterruptCB` deadline (`InputOptions::io_timeout`, 20 s per open/read/seek) so FFmpeg's retry loops cannot hang. A read the kernel itself blocks in (a dead hard-mounted share) cannot be interrupted; the player decodes on its own thread.

**Errors.** Open and seek failures, an expired deadline and 64 failed frames in a row are fatal (`Error::is_fatal`). A corrupt packet or frame is a per-frame `Error::Decode`: `next_frame` returns it once and the next call continues with the next frame, correctly numbered. The player logs it and keeps playing; headless rendering reports the frame and continues.

**Threads.** `VideoOptions::threads` defaults to the core count capped at 8 (it was FFmpeg's automatic count: one frame thread per core for every decoder). Several decoders at once should share the machine: `VideoOptions::threads_for(n)` gives cores ÷ n, at least 1. Measured: 24 decoders of 720p H.264 peaked at 1.97 GB with automatic threads and 0.55 GB with 2 each.

**Audio.** `AudioDecoder` places samples by timestamp on the video's timeline (sample 0 = first shown frame), so A/V offsets in the container are kept. The player decodes ahead into a queue at the device rate, and the clock is the next sample the device will play. Resampling is linear in this proof of concept (`rubato` is the plan). With no device the player runs on the wall clock.

## Tests

`cargo test` makes its own media with `ffmpeg` and checks:

- **Exact frames** (`splice-media/tests/exact_frames.rs`). Each source burns its frame number into eight luma blocks (the reference test's idea, sized to survive lossy codecs). Codecs and containers: ProRes 422 HQ (MOV, MXF), ProRes 4444 with alpha, DNxHR HQ (MXF), DNxHR HQX 10-bit (MOV), H.264 8-bit long GOP with B-frames, H.264 High 4:2:2 10-bit (MOV, MXF), HEVC Main10 open GOP, MPEG-TS short GOP and a long open GOP starting at 3600.5 s, VFR on a 600-tick time base, a container starting on the audio (reference cases), and intra-only MOV with edit lists. For each: every frame decoded in order is the frame it claims to be and has ffprobe's timestamp, and 50–100 seeks (random, both ends, and either side of keyframes) return exactly the requested frame, checked by picture and by number. The container index is compared with a packet scan. With `SPLICE_TEST_HW=vaapi` the same checks run on the hardware decoder (they pass here on the UHD 630). Missing hardware falls back to software.
- **Colour** (`splice-render/tests/color.rs`, on lavapipe/WARP). Y'CbCr patches at 8, 10 and 12 bits, 4:2:0, 4:2:2 and 4:4:4, BT.601/709/2020, limited and full range (48 cases), decoded and converted, against zimg (`zscale` to `gbrpf32le`) and against exact f64 maths: worst 0.499 codes at 10 bits. The linear output round-trips through each curve (BT.709 scene/display, sRGB, linear, PQ, HLG with and without the OOTF) within 0.5 codes. NV12/P010 convert identically to planar. ProRes 4444 alpha matches FFmpeg's decode within 0.5 codes over 256 levels.
- **Audio** (`splice-media/tests/audio.rs`). 24-bit PCM in MOV, WAV and MXF is sample-exact, including seeks to a sample. A click is found at the right timeline sample with the audio 0.5 s late, the picture 0.25 s late and the picture 1 s late. AAC equals FFmpeg's decode, with priming removed.
- **Robustness** (`splice-media/tests/robustness.rs`). 40 passes of audio decode over a ProRes + PCM file and video decode with seeks over the same file keep RSS and open descriptors flat (each leaked pass would be about 3 MB), and LeakSanitizer runs every `splice-media` test in CI. A transport stream cut at a 188-byte boundary a third of the way in: frame 0 is the first decodable picture, every frame is reachable by seeking, and audio is placed against that picture. A corrupt ProRes frame is one per-frame error and decoding continues. Directories, FIFOs, missing files, HLS playlists and concat scripts pointing at `http:` are refused quickly; a zero I/O deadline aborts the open. A transport stream that changes size and pixel format mid-way is decoded with per-frame formats and `info()` follows. MBAFF reports interlaced frames with their field order, field-coded HEVC reports fields. SAR, rotation, timecode, durations and HDR10 metadata are read. Untagged sources follow the height rule and the override. With VAAPI (`sudo -g render` here, `SPLICE_TEST_HW=vaapi` to require it), 124 seeks on long-GOP HEVC Main10 are exact and forced hardware failures are completed in software.
- **Siting and limits** (`splice-render/tests/siting_and_limits.rs`). Random chroma fields (every chroma sample an edge) at 4:2:0 and 4:2:2, sited left, centre and top-left, at even and odd sizes, against an f64 reference built from the H.273 siting definitions: within one f16 step. Identity-matrix 4:4:4 reads as G, B, R; 240M and FCC use their own coefficients. 17000 × 64 and 16384 × 16384 frames are refused with an error, not a panic.
- **Licence**: every loaded FFmpeg library (libavcodec, libavformat, libavutil, libswscale, libswresample) is LGPL, not configured with `--enable-gpl` or `--enable-nonfree`, and from one build (enforced in CI; a unit test feeds it a mixed set). `ci/check_ffmpeg_licence.py` checks the library files independently.

## Results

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

## Licences

Splice's own code has **no licence yet**: the project's licence is the owner's open decision (see the repository README), so the crates here declare none. `cargo-deny` runs on Linux and Windows CI with **advisories**, licences, bans and sources: only MIT, Apache-2.0 (with the LLVM exception), BSD-2/3, ISC, Zlib, WTFPL and Unicode-3.0, only crates.io, and no crate with a RustSec advisory or a yanked version.

FFmpeg is linked as shared libraries (Option A in the plan). **The artifacts are a distribution** (the repository is public), so:

- The bundled libraries are FFmpeg-Builds' `n8.1.3` LGPL shared build from the end of October 2026 (kept for two years), checked by SHA-256. They are **LGPL version 3 or later**: the builder configures with `--enable-version3`. Each artifact carries `FFMPEG-LICENSE-LGPLv3.txt` **and** `FFMPEG-LICENSE-GPLv3.txt` (the LGPLv3 incorporates the GPLv3), `FFMPEG-THIRD-PARTY-NOTICES.md` listing the roughly 60 third-party libraries compiled into those DLLs with their licences ([`ffmpeg/THIRD-PARTY-NOTICES.md`](ffmpeg/THIRD-PARTY-NOTICES.md), from the build's configure line and the builder's `scripts.d`), and `FFMPEG-SOURCE.txt` with the exact FFmpeg commit (`8dca1586f4`), the build-scripts tag, the archive URL and the configure line. The libraries stay replaceable files next to the binary.
- Two independent guards keep GPL code out: `splice-media` checks the licence and configuration of every loaded library and that they are one build (`tests/licence.rs`, `--info`), and `ci/check_ffmpeg_licence.py` reads the library files themselves, including the ones the shipped Linux binary resolves with `ldd`.
- CI also downloads the GPL static `ffmpeg` program of the same build, only to make test media (x264, x265, zimg). It is never linked or shipped.
- **Release target (decided):** Splice's own minimal **LGPL v2.1** FFmpeg build, without `--enable-version3`, with only the codecs, formats and protocols Splice needs and no network protocols, built in CI with its source archived per release. Not built yet; the proposed configure line is in [`ffmpeg/README.md`](ffmpeg/README.md).

## Next steps

The performance redesign (one hardware/CPU frame type, pooled buffers without a CPU plane copy, conversion at composite time with per-layout shaders, a decoder pool with an index cache, D3D11 zero-copy, decode-ahead threads) is planned in the architecture doc under "Next steps after the proof of concept", with the validation's measurements.

- Measure on a discrete GPU and a real Windows machine.
- Zero-copy: queue-family acquire and implicit-sync fences for DMA-BUF (then the `zero-copy` feature can be on by default).
- Read MXF index tables, and container indexes for long-GOP MOV/MP4 (ctts), so no file is scanned. Cache the index.
- Slice threads for intra codecs, and a frame cache for scrubbing and reverse play (J currently seeks per frame).
- Resample audio with `rubato`, add audio device choice, multichannel output, and compensate for output latency in the clock.
- HDR surfaces (`wgpu` 30 colour spaces), gamut conversion to a working space, and tone mapping for SDR monitors.
- The interface-toolkit spike (separate job).
