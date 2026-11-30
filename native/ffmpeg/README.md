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
Linux requires the system libva, libva-drm and libdrm runtime libraries.

## Change a codec

Edit the appropriate component array in build.sh and add or exercise an
engine fixture using the codec. Review the enabled components in both SDKs.
The only protocol is file. The engine uses no filters. VAAPI provides Intel
hardware encoding on Linux and Media Foundation provides platform encoding
on Windows. Vulkan and QSV would require additional SDKs and are omitted.
Hardware execution depends on the device and driver.

Keep FFmpeg shared, autodetection off, and GPL, version3 and nonfree disabled.
Pin any added dependency in sources.lock, archive its exact input, and add its
licence to THIRD-PARTY-NOTICES.md and the SDK. The included release signature
is checked against the pinned FFmpeg release key. Codec patent licensing is
separate from the LGPL, including for H.264, HEVC, AAC, AC-3 and ProRes
decoding as implemented by FFmpeg.
