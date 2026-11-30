#!/usr/bin/env bash
# Puts the licence texts, source reference and third-party notices for the bundled FFmpeg
# libraries next to a packaged splice-player.
#
#   package_ffmpeg_notices.sh OUT_DIR LGPL_BUILD_DIR GPL_LICENSE_TXT PLATFORM
#
# The pinned FFmpeg-Builds libraries are LGPL *version 3* (--enable-version3), so the package
# carries the LGPLv3 text and the GPLv3 text it incorporates, the exact FFmpeg commit and build
# scripts (the corresponding source), the configure line, and the list of third-party
# libraries compiled into the DLLs with their licences.
set -euo pipefail
out=$1 src=$2 gpl=$3 platform=$4
here=$(cd "$(dirname "$0")" && pwd)
grep -q 'GNU LESSER GENERAL PUBLIC LICENSE' "$src/LICENSE.txt"
grep -q 'Version 3, 29 June 2007' "$src/LICENSE.txt"
grep -q 'GNU GENERAL PUBLIC LICENSE' "$gpl"
grep -q 'Version 3, 29 June 2007' "$gpl"
cp "$src/LICENSE.txt" "$out/FFMPEG-LICENSE-LGPLv3.txt"
cp "$gpl" "$out/FFMPEG-LICENSE-GPLv3.txt"
cp "$here/../ffmpeg/THIRD-PARTY-NOTICES.md" "$out/FFMPEG-THIRD-PARTY-NOTICES.md"
lib=$(find "$src" \( -name 'libavcodec.so.*' -o -name 'avcodec-*.dll' \) -type f | head -1)
py=$(command -v python3 || command -v python)
configure=$("$py" - "$lib" <<'PY'
import re, sys
m = re.search(rb"--prefix=[^\x00]*", open(sys.argv[1], "rb").read())
print(m.group(0).decode() if m else "(not found)")
PY
)
case $platform in
  win64) archive="$FFMPEG_BUILD-win64-lgpl-shared-8.1.zip" ;;
  *) archive="$FFMPEG_BUILD-$platform-lgpl-shared-8.1.tar.xz" ;;
esac
cat > "$out/FFMPEG-SOURCE.txt" <<TXT
FFmpeg $FFMPEG_BUILD: the libav* / libsw* libraries bundled here are FFmpeg-Builds' LGPL shared
build, licensed under the GNU Lesser General Public License version 3 or later
(FFMPEG-LICENSE-LGPLv3.txt, which incorporates the GNU GPL version 3, FFMPEG-LICENSE-GPLv3.txt).
They are linked dynamically; replace them with any ABI-compatible build of the same major
versions.

Binary archive:   $FFMPEG_RELEASE/$archive
FFmpeg source:    $FFMPEG_SOURCE
                  (git://source.ffmpeg.org/ffmpeg.git, commit ${FFMPEG_BUILD##*-g})
Build scripts:    $FFMPEG_BUILD_SCRIPTS
                  (the exact scripts, patches and third-party library versions used)

Third-party libraries compiled into these libraries: FFMPEG-THIRD-PARTY-NOTICES.md.

Configure line:
$configure
TXT
ls -l "$out"
