# FFmpeg for Splice

## Now: FFmpeg-Builds LGPL **v3** shared libraries (CI artifacts)

CI links and bundles FFmpeg-Builds' `lgpl-shared-8.1` libraries (pinned release, checksums in
`.github/workflows/native.yml`). They are **LGPL version 3 or later**, not 2.1: the builder
configures with `--enable-version3` because it includes opencore-amr (Apache-2.0) and aribb24
(LGPLv3). The artifacts are a distribution, so each one carries:

* `FFMPEG-LICENSE-LGPLv3.txt` and `FFMPEG-LICENSE-GPLv3.txt` (the LGPLv3 incorporates the GPLv3);
* `FFMPEG-THIRD-PARTY-NOTICES.md` ([THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)): the
  third-party libraries compiled into the DLLs, from the configure line, with their licences;
* `FFMPEG-SOURCE.txt`: the exact FFmpeg commit, the build-scripts tag (scripts, patches and
  pinned third-party versions), the binary archive URL and the configure line.

Two independent checks keep GPL code out: `splice-media` refuses a loaded set where any of
libavcodec / libavformat / libavutil / libswscale / libswresample is GPL, non-free or from a
different build (`tests/licence.rs`, `splice-player --info`), and `ci/check_ffmpeg_licence.py`
reads the library files themselves (licence string, configure line, one build) in CI, including
the libraries the shipped Linux binary resolves through `ldd`.

## Release target: our own minimal LGPL **v2.1** build (decision, not built yet)

Recorded in `docs/native/architecture.md`, "Decisions and deliberate divergences from the
reference". The release build is Splice's own FFmpeg, built in CI from a pinned FFmpeg release
tarball with its source archived next to every release:

* no `--enable-version3`, no `--enable-gpl`, no `--enable-nonfree`: plain LGPL-2.1-or-later;
* only the decoders, demuxers, encoders, muxers and protocols Splice uses; no network protocols;
* no autodetection, so nothing from the build machine leaks in;
* third-party code limited to zlib (Zlib) and dav1d (BSD-2-Clause), plus the platforms'
  hardware-decode headers (libva / libdrm, MIT; Direct3D from the Windows SDK).

Proposed configure line (FFmpeg 8.1; Windows adds the `d3d11va`/`d3d12va`/`dxva2` lines,
Linux the `vaapi`/`libdrm` ones):

```sh
./configure \
  --prefix="$PREFIX" --enable-shared --disable-static \
  --disable-autodetect --disable-programs --disable-doc --disable-debug \
  --disable-network --disable-avdevice --disable-avfilter --disable-postproc \
  --disable-everything \
  --enable-protocol=file \
  --enable-demuxer=mov,matroska,mxf,mpegts,mpegps,avi,wav,aiff,w64,flac,mp3,ogg,dv,image2,h264,hevc,m4v,mpegvideo,rawvideo \
  --enable-decoder=prores,dnxhd,h264,hevc,libdav1d,vp8,vp9,mpeg2video,mpeg1video,mpeg4,mjpeg,png,tiff,dpx,exr,ffv1,cfhd,qtrle,rawvideo,v210,v210x,v410,r210,r10k,dvvideo,aac,aac_latm,ac3,eac3,mp3float,mp2float,alac,flac,opus,vorbis,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,pcm_f64le,pcm_alaw,pcm_mulaw \
  --enable-parser=h264,hevc,av1,vp8,vp9,mpegvideo,mpeg4video,mjpeg,png,dnxhd,aac,ac3,mpegaudio,flac,opus,vorbis \
  --enable-bsf=h264_mp4toannexb,hevc_mp4toannexb,extract_extradata \
  --enable-encoder=prores_ks,dnxhd,ffv1,png,aac,flac,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le \
  --enable-muxer=mov,mp4,matroska,mxf,mxf_opatom,wav \
  --enable-zlib --enable-libdav1d \
  --enable-vaapi --enable-libdrm \
  --enable-hwaccel=h264_vaapi,hevc_vaapi,av1_vaapi,vp9_vaapi,mpeg2_vaapi \
  --enable-encoder=h264_vaapi,hevc_vaapi
# Windows instead of the two VAAPI lines:
#  --enable-d3d11va --enable-d3d12va --enable-dxva2 \
#  --enable-hwaccel=h264_d3d11va,hevc_d3d11va,av1_d3d11va,vp9_d3d11va,h264_d3d12va,hevc_d3d12va,av1_d3d12va,vp9_d3d12va \
#  --enable-mediafoundation --enable-encoder=h264_mf,hevc_mf
```

H.264/HEVC export uses the platform's hardware encoders (VAAPI, Media Foundation; NVENC and
AMF via their MIT headers can be added) because x264/x265 are GPL. The check script above
must pass on the result, and `avcodec_license()` must read "LGPL version 2.1 or later".
