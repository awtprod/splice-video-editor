Splice uses FFmpeg 8.1.3 under LGPL-2.1-or-later. The five shared libraries
are replaceable. Their exact upstream source, dependencies and build recipe
are under `source/`. See COPYING.LGPLv2.1 and BUILD-INFO.txt.

| Component | Licence | Use |
|---|---|---|
| zlib 1.4 | Zlib | Statically linked compression for image and container formats |
| dav1d 1.5.3 | BSD-2-Clause | AV1 software decoding |
| nv-codec-headers 13.0.19.0 | MIT | NVIDIA runtime API declarations for NVENC and NVDEC |
| Linux libva 2.17.0 and libdrm 2.4.114 | MIT and permissive notices in the Debian copyright files | System shared libraries for VAAPI and DRM |
| Windows AMF headers 1.4.36 | MIT | AMD runtime API declarations |
| MinGW-w64 CRT and libmingwex | ZPL-2.1, MIT and public-domain components | Windows runtime code statically included in DLLs; see notices/mingw-w64-crt |

This software is based in part on the work of the Independent JPEG Group.
FFmpeg includes jfdctfst.c, jfdctint_template.c and jrevdct.c. Splice
distributes these three files unchanged. See LICENSE.md and CREDITS.

Full dependency notices are under `notices/`. Windows uses the platform
Media Foundation and Direct3D APIs through MinGW-w64 system headers.
Hardware drivers come from the operating system or device vendor.
