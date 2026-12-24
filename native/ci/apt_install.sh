#!/usr/bin/env bash
# apt_install.sh PACKAGE_OR_OPTION...: apt-get update and install, for CI (on a runner, or as root
# in a container) without waiting for a mirror that crawls. The runner image's own mirror has sent
# 60 kB/s for 14 and for 30 minutes where a download takes two seconds: never silent, so apt's
# timeout for a silent server (set here too) does not see it.
#
# Fetching gets three tries, each command of $APT_LIMIT seconds (90); each goes on from what the
# last one got, after the first without the runner's own mirror if its list names others. Setting
# the packages up needs no network, has 5 minutes and is not tried again. What went wrong is said on
# standard error: callers throw apt's own output away.
set -euo pipefail
limit=${APT_LIMIT:-90}
mirrors=${APT_MIRRORS:-/etc/apt/apt-mirrors.txt}
sudo=(sudo)
[ "$(id -u)" != 0 ] || sudo=()
get() {
  ${sudo[@]+"${sudo[@]}"} timeout -k 10 "$1" apt-get -q -o Acquire::Retries=3 -o Acquire::http::Timeout=20 \
    -o Acquire::https::Timeout=20 "${@:2}"
}
for try in 1 2 3; do
  if get "$limit" update && get "$limit" install -y --download-only "$@"; then
    get 300 install -y "$@"
    exit
  fi
  echo "::warning::fetching packages failed or took more than $limit s (try $try of 3)" >&2
  if [ -f "$mirrors" ] && grep -qv 'azure\.' "$mirrors"; then
    ${sudo[@]+"${sudo[@]}"} sed -i '/azure\./d' "$mirrors"
  fi
done
echo "::error::the packages could not be fetched: $*" >&2
exit 1
