#!/usr/bin/env bash
# apt_install.sh PACKAGE_OR_OPTION...: apt-get install on a CI runner without waiting for a mirror
# that hangs (an installation of ffmpeg once stood still for 30 minutes). Only fetching has a time
# limit, so no package is left half set up: three tries of $APT_LIMIT seconds (180), each going on
# from what the last one got; after the first, without the runner image's own mirror if its list
# names others.
set -euo pipefail
limit=${APT_LIMIT:-180}
mirrors=${APT_MIRRORS:-/etc/apt/apt-mirrors.txt}
get() {
  sudo timeout -k 10 "$limit" apt-get -q -o Acquire::Retries=3 -o Acquire::http::Timeout=20 \
    -o Acquire::https::Timeout=20 "$@"
}
for try in 1 2 3; do
  if get update && get install -y --download-only "$@"; then
    sudo apt-get -q install -y --no-download "$@"
    exit 0
  fi
  echo "::warning::fetching packages failed or took more than $limit s (try $try of 3)"
  if [ -f "$mirrors" ] && grep -qv 'azure\.' "$mirrors"; then
    sudo sed -i '/azure\./d' "$mirrors"
  fi
done
echo "::error::the packages could not be fetched: $*"
exit 1
