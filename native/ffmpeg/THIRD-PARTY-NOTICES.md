Splice uses FFmpeg 8.1.3 under LGPL-2.1-or-later. The five shared libraries
are replaceable. Their exact upstream source, dependencies and build recipe
are under `source/`. See COPYING.LGPLv2.1 and BUILD-INFO.txt.

| Component | Licence | Use |
|---|---|---|
| zlib 1.3.1 | Zlib | Statically linked compression for image and container formats |
| dav1d 1.5.3 | BSD-2-Clause | AV1 software decoding |
| nv-codec-headers 13.0.19.0 | MIT | NVIDIA runtime API declarations for NVENC and NVDEC |
| Linux libva 2.17.0 and libdrm 2.4.114 | MIT and permissive notices in the Debian copyright files | System shared libraries for VAAPI and DRM |
| Windows AMF headers 1.4.36 | MIT | AMD runtime API declarations |

Full dependency notices are under `notices/`. Windows uses the platform
Media Foundation and Direct3D APIs through MinGW-w64 system headers.
Hardware drivers come from the operating system or device vendor.
