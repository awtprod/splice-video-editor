# Third-party libraries in the bundled FFmpeg build

The CI artifacts of `splice-player` bundle the FFmpeg libraries of
[FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) release `autobuild-2026-10-31-12-59`,
build `ffmpeg-n8.1.3-27-g8dca1586f4`, variant `lgpl-shared-8.1` (win64 and linux64). FFmpeg
itself is under the **GNU LGPL version 3 or later** in this build: the configure line has
`--enable-version3` (forced by `--enable-libopencore-amrnb/amrwb` and `--enable-libaribb24`)
and neither `--enable-gpl` nor `--enable-nonfree`. The licence texts ship as
`FFMPEG-LICENSE-LGPLv3.txt` and `FFMPEG-LICENSE-GPLv3.txt` (the LGPLv3 is a set of additional
permissions on top of the GPLv3), and `FFMPEG-SOURCE.txt` points at the exact FFmpeg commit,
the build scripts and the configure line.

FFmpeg-Builds links the third-party libraries below statically into the FFmpeg DLLs / shared
objects. The list is taken from the build's configure line (`--enable-*` options; the builder's
published list is the `scripts.d/` directory of the build-scripts tag linked from
`FFMPEG-SOURCE.txt`, which also pins each library's version). Licences are the upstream
projects' own; full copyright notices are in each project's source at the version the build
scripts pin.

Splice ships only libavcodec, libavformat, libavutil, libswscale and libswresample. Libraries
marked *(not shipped)* are compiled into libavfilter or libavdevice, which are not part of the
artifact. *(runtime)* marks system libraries the FFmpeg code loads at run time when present;
they are not bundled.

| configure option | library | licence | platforms |
|---|---|---|---|
| `--enable-zlib` | zlib | Zlib | win, linux |
| `--enable-lzma` | liblzma (XZ Utils) | 0BSD | win, linux |
| `--enable-iconv` | GNU libiconv | LGPL-2.1-or-later | win, linux |
| `--enable-libxml2` | libxml2 | MIT | win, linux |
| `--enable-libsoxr` | libsoxr (in libswresample) | LGPL-2.1-or-later | win, linux |
| `--enable-openssl` | OpenSSL 3 (TLS in libavformat) | Apache-2.0 | linux |
| `--enable-schannel` | Windows Schannel (system TLS API, no bundled code) | — | win |
| `--enable-gmp` | GNU MP (RTMP crypto) | LGPL-3.0-or-later / GPL-2.0-or-later (dual; used under LGPLv3) | win, linux |
| `--enable-libdav1d` | dav1d (AV1 decoder) | BSD-2-Clause | win, linux |
| `--enable-libaom` | libaom (AV1) | BSD-2-Clause + AOMedia Patent License 1.0 | win, linux |
| `--enable-librav1e` | rav1e (AV1 encoder) | BSD-2-Clause + AOMedia Patent License 1.0 | win, linux |
| `--enable-libsvtav1` | SVT-AV1 | BSD-3-Clause-Clear + AOMedia Patent License 1.0 | win, linux |
| `--enable-libvpx` | libvpx (VP8/VP9) | BSD-3-Clause | win, linux |
| `--enable-libwebp` | libwebp | BSD-3-Clause | win, linux |
| `--enable-libjxl` | libjxl (+ highway, brotli) | BSD-3-Clause (highway Apache-2.0 / BSD-3-Clause, brotli MIT) | win, linux |
| `--enable-libopenjpeg` | OpenJPEG | BSD-2-Clause | win, linux |
| `--enable-libopenh264` | OpenH264 (built from source; Cisco's patent licence covers only Cisco's binaries) | BSD-2-Clause | win, linux |
| `--enable-libkvazaar` | Kvazaar (HEVC encoder) | BSD-3-Clause | win, linux |
| `--enable-libvvenc` | VVenC (VVC encoder) | BSD-3-Clause-Clear | win, linux |
| `--enable-liboapv` | OpenAPV | BSD-3-Clause | win, linux |
| `--enable-libuavs3d` | uavs3d (AVS3 decoder) | BSD-style (see upstream `COPYING`) | win, linux |
| `--enable-liblcevc-dec` | LCEVC decoder SDK | BSD-3-Clause-Clear | win, linux |
| `--enable-libtheora` | libtheora | BSD-3-Clause | win, linux |
| `--enable-libvorbis` | libvorbis + libogg | BSD-3-Clause | win, linux |
| `--enable-libopus` | libopus | BSD-3-Clause | win, linux |
| `--enable-libmp3lame` | LAME | LGPL-2.0-or-later | win, linux |
| `--enable-libtwolame` | TwoLAME | LGPL-2.1-or-later | win, linux |
| `--enable-libopencore-amrnb`, `-amrwb` | opencore-amr | Apache-2.0 (forces `--enable-version3`) | win, linux |
| `--enable-libaribb24` | aribb24 | LGPL-3.0-or-later (forces `--enable-version3`) | win, linux |
| `--enable-libaribcaption` | libaribcaption | MIT | win, linux |
| `--enable-libzvbi` | ZVBI (teletext) | LGPL-2.0-or-later | win, linux |
| `--enable-librsvg` | librsvg (+ cairo, pango, glib, gdk-pixbuf, pixman, Rust crates) | LGPL-2.1-or-later (cairo LGPL-2.1 / MPL-1.1, pixman MIT, crates MIT / Apache-2.0) | win, linux |
| `--enable-lcms2` | Little CMS | MIT | win, linux |
| `--enable-libsnappy` | Snappy (HAP) | BSD-3-Clause | win, linux |
| `--enable-libbluray` | libbluray (+ libudfread) | LGPL-2.1-or-later | win, linux |
| `--enable-libopenmpt` | libopenmpt | BSD-3-Clause | win, linux |
| `--enable-libgme` | Game Music Emu | LGPL-2.1-or-later | win, linux |
| `--enable-chromaprint` | Chromaprint | MIT | win, linux |
| `--enable-libssh` | libssh (SFTP) | LGPL-2.1-or-later | win, linux |
| `--enable-librist` | librist (+ mbedTLS, cJSON) | BSD-2-Clause (mbedTLS Apache-2.0, cJSON MIT) | win, linux |
| `--enable-libsrt` | SRT | MPL-2.0 | win, linux |
| `--enable-libzmq` | ZeroMQ | MPL-2.0 | win, linux |
| `--enable-vapoursynth` | VapourSynth (headers; the library is loaded at run time) | LGPL-2.1-or-later | win, linux |
| `--enable-libvpl` | oneVPL dispatcher (Intel QSV) | MIT | win, linux |
| `--enable-amf` | AMD AMF headers | MIT | win, linux |
| `--enable-ffnvcodec` | nv-codec-headers (NVENC/NVDEC/CUDA loader) | MIT | win, linux |
| `--enable-cuda-llvm` | (CUDA kernels compiled with clang; no third-party code) | — | win, linux |
| `--enable-vulkan` | Vulkan headers *(loader: runtime)* | Apache-2.0 | win, linux |
| `--enable-libshaderc` | shaderc (+ glslang, SPIRV-Tools) | Apache-2.0 (glslang BSD-3-Clause and others) | win, linux |
| `--enable-opencl` | OpenCL headers / ICD loader | Apache-2.0 | win, linux |
| `--enable-vaapi` | libva *(runtime)* | MIT | win, linux |
| `--enable-libdrm` | libdrm | MIT | linux |
| `--enable-pthreads` | winpthreads (mingw-w64) | MIT and BSD-3-Clause | win |
| (toolchain) | GCC runtime (libgcc, libstdc++), mingw-w64 CRT on Windows | GPL-3.0 with the GCC Runtime Library Exception; mingw-w64 CRT ZPL-2.1 / public domain | win, linux |
| `--enable-libvmaf` | libvmaf *(not shipped: libavfilter)* | BSD-2-Clause-Patent | win, linux |
| `--enable-libzimg` | zimg *(not shipped: libavfilter)* | WTFPL | win, linux |
| `--enable-libplacebo` | libplacebo *(not shipped: libavfilter)* | LGPL-2.1-or-later | win, linux |
| `--enable-libass` | libass *(not shipped: libavfilter)* | ISC | win, linux |
| `--enable-libfreetype` | FreeType *(not shipped: libavfilter)* | FTL (FreeType License) | win, linux |
| `--enable-libharfbuzz` | HarfBuzz *(not shipped: libavfilter)* | MIT | win, linux |
| `--enable-libfribidi` | GNU FriBidi *(not shipped: libavfilter)* | LGPL-2.1-or-later | win, linux |
| `--enable-fontconfig` | Fontconfig *(not shipped: libavfilter)* | MIT-style (HPND) | win, linux |
| `--enable-lv2` | LV2 / lilv / serd / sord / sratom / zix *(not shipped: libavfilter)* | ISC | win, linux |
| `--enable-sdl2` | SDL2 *(not shipped: libavdevice)* | Zlib | win, linux |
| `--enable-openal` | OpenAL Soft *(not shipped: libavdevice)* | LGPL-2.0-or-later | win, linux |
| `--enable-libxcb`, `--enable-xlib` | libxcb / libX11 *(not shipped: libavdevice; runtime)* | MIT | linux |
| `--enable-libpulse` | PulseAudio client *(not shipped: libavdevice; runtime)* | LGPL-2.1-or-later | linux |

None of these is GPL-only or non-free. The release build will not bundle any of them except
what `native/ffmpeg/README.md` lists (zlib, dav1d and the platform hardware-decode headers).
