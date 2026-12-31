# Splice FFmpeg SDK

Splice dynamically links avcodec, avformat, avutil, swresample and swscale.
The configure command and platform-specific component lists live in
[build.sh](build.sh). BUILD-INFO.txt records the expanded command, tool
versions and actual enabled components, including FFmpeg-selected dependencies.

Both native CI and the standalone SDK workflow call [action.yml](action.yml).
Each job restores an archive keyed by platform and the recipe or builds it
locally on a miss. Fork PRs can run the native tests without publishing
artifacts or obtaining release credentials. A manual FFmpeg SDK run builds
both downloadable archives. Preserve the archive with each release.

## Rebuild

Use x86-64 Debian bookworm (glibc 2.36) or Windows x64 with the MSYS2
UCRT64 shell. Install the respective package list from action.yml. On
Debian run in a disposable container as root so the script can install the
pinned VA and DRM development packages. From an empty working directory run
`bash /path/to/native/ffmpeg/build.sh linux` or
`bash /path/to/native/ffmpeg/build.sh windows`. The SDK is under `sdk/`.
Use `python /path/to/native/ci/check_ffmpeg_licence.py sdk` to check it.
To rebuild a packaged version, use the script under its `source/` directory
in place of the checkout script. It verifies and uses the archived inputs.
Windows links Rust/MSVC via lib/*.lib and loads bin/*.dll. The archived
windows-time.patch disables MinGW’s optional winpthreads clock and sleep functions,
selecting FFmpeg’s built-in timing fallbacks. The build checks the resulting
DLL imports against the packaged libraries and Windows system runtime.
Linux needs libva2 (libva ≥ 2.9), libva-drm2 and libdrm2 even for software
decoding. The player finds its private `*-splice.so.N` libraries in
`$ORIGIN/lib`. Unversioned SDK linker aliases support ffmpeg-sys-next's
stock `-lavcodec` names. The shipped runtime directory contains only private
sonames. FFmpeg symbol versions stay upstream-compatible for library replacement;
an application loading two FFmpeg builds into one global ELF symbol namespace
can still interpose symbols. Give development test commands their own library search path;
keep the system FFmpeg CLI on its normal runtime path.

The Linux image digest is in action.yml. Its apt sources use the timestamp in
debian.sources (../ci/apt_install.sh is apt-get with a time limit). Windows starts from setup-msys2's pinned MSYS2 base installer and
installs exact package files from msys2-packages.lock, each checked by SHA-256 (no
rolling repository); regenerate the lock with msys2-lock.py to change the toolchain.
FFmpeg's source is unmodified except on Windows, where windows-time.patch changes
configure to disable clock_gettime and nanosleep (dated in the patch). BUILD-INFO
records the tool versions and Windows package versions. Each cache restore
checks the source inputs against the checkout's lock, library licences and
Windows DLL imports.

## Change a codec

Edit the appropriate component array in build.sh and add or exercise an
engine fixture using the codec. Review the enabled components in both SDKs.
Regenerate tests/fixtures.zip with tests/generate.py and a full FFmpeg CLI.
Update tests/expected.txt when intentionally changing the runtime registry.
The only protocol is file. The engine uses no filters. VAAPI provides Intel
hardware encoding on Linux and Media Foundation provides platform encoding
on Windows. Vulkan and QSV would require additional SDKs and are omitted.
VAAPI, NVENC, AMF and Media Foundation encoders are compiled in. The VAAPI H.264 and HEVC encoders have been run on an Intel UHD 630 (`splice-media/tests/encode.rs`); NVENC, AMF and Media Foundation have not been run on physical hardware. The software encoders are ProRes (`prores_ks`), DNxHR (`dnxhd`), FFV1 and the image and PCM encoders; there is no software H.264 or HEVC encoder (x264 and x265 are GPL).

Keep FFmpeg shared, autodetection off, and GPL, version3 and nonfree disabled.
Pin any added dependency in sources.lock, archive its exact input, and add its
licence to THIRD-PARTY-NOTICES.md and the SDK. The included release signature
is checked against the pinned ffmpeg-devel.asc key, fingerprint
`FCF9 86EA 15E6 E293 A564 4F10 B432 2F04 D676 58D8`. Codec patent licensing is
separate from the LGPL, including for H.264, HEVC, AAC, AC-3 and ProRes
decoding as implemented by FFmpeg.
