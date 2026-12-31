#!/usr/bin/env bash
set -euo pipefail
out=$1 src=$2
cp "$src"/{LICENSE.md,CREDITS,COPYING.LGPLv2.1,BUILD-INFO.txt,THIRD-PARTY-NOTICES.md} "$out/"
cp -r "$src/notices" "$src/source" "$out/"
