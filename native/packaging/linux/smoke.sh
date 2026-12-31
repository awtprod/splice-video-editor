#!/usr/bin/env bash
# Installs the .deb in a clean Debian or Ubuntu container (as root) and uses it the way a person
# would, on the software GPU (lavapipe) under Xvfb with no sound card:
#
#   install (apt resolves Depends) -> every program resolves its libraries -> .splice file type
#   and menu entry registered -> sample project converted and validated -> 1 s ProRes export
#   probed -> editor's first frame -> the sample opened through the menu entry's command and the
#   exported clip decoded in the source monitor -> upgrade to a newer version -> remove, with the
#   user's settings and projects still there.
#
#   native/packaging/linux/smoke.sh PACKAGE.deb OUT_DIR [PORTABLE.tar.xz]
#
# With the tarball, it then runs the portable package from a folder whose name has spaces,
# &, quotes, $ and %, through the menu entry desktop-integration.sh writes.
# (No `| grep -q`: it stops reading at the first match, and what still writes then fails, and the line with it.)
set -euo pipefail
deb=$(readlink -f "$1")
out=$(mkdir -p "$2" && cd "$2" && pwd)
tarball=${3:+$(readlink -f "$3")}
here=$(cd "$(dirname "$0")" && pwd)
# The editor's start-up timings; any wgpu validation error in a log fails the test.
export RUST_LOG=warn,splice_app::startup=info
clean_log() {
    if grep -n 'Validation Error' "$1"; then fail "wgpu reported a validation error ($1)"; fi
    grep -h 'splice_app::startup' "$1" || true
}
name=splice-video-editor
id=io.github.awtprod.Splice
export DEBIAN_FRONTEND=noninteractive SPLICE_GPU=software SPLICE_AUDIO_DEVICE=null
apt_install() { "$here/../../ci/apt_install.sh" "$@"; }
step() { echo; echo "== $*"; }
fail() { echo "smoke: FAILED: $*" >&2; exit 1; }

step "test tools (not Splice's dependencies): Xvfb, lavapipe, MIME and desktop databases, python, xz"
apt_install --no-install-recommends xvfb xauth mesa-vulkan-drivers shared-mime-info \
    desktop-file-utils xdg-utils libfile-mimeinfo-perl python3 xz-utils procps > /dev/null

step "install $(basename "$deb")"
apt_install --no-install-recommends "$deb" | tail -3
version=$(dpkg-query -W -f '${Version}' $name)
# The programs' version: the package's without the smoke suffix, "~" back to "-" (0.2.0~alpha.1).
app_version=${version%%+*}
app_version=${app_version//\~/-}
echo "installed $name $version"
for p in splice-app splice splice-audio splice-aaf splice-interchange splice-nleprojects splice-player splice-braw; do
    [ -x "/usr/bin/$p" ] || fail "/usr/bin/$p missing"
    if ldd "/usr/lib/$name/$p" | grep 'not found' > /dev/null; then
        ldd "/usr/lib/$name/$p" | grep 'not found'
        fail "$p has unresolved libraries"
    fi
done
# The FFmpeg it loads is the private LGPL build, not a system one.
ldd /usr/lib/$name/splice-app | grep -E 'avcodec' | tee /dev/stderr | grep "/usr/lib/$name/lib/libavcodec-splice" > /dev/null ||
    fail "splice-app does not load the bundled FFmpeg"
for f in licenses/SPLICE-LICENSE.txt licenses/NOTICE licenses/THIRD-PARTY-RUST.txt licenses/ffmpeg/COPYING.LGPLv2.1 \
    licenses/ffmpeg/REPLACING-FFMPEG.txt licenses/fonts/egui-OFL.txt licenses/fonts/egui-UFL.txt \
    licenses/embedded/py-premiere-LICENSE.txt licenses/embedded/whisper.cpp-LICENSE.txt; do
    [ -s "/usr/lib/$name/$f" ] || fail "$f missing"
done
ls /usr/lib/$name/licenses/ffmpeg/source/ffmpeg-*.tar.xz > /dev/null || fail "FFmpeg source missing"
# Splice's licence, its NOTICE and FFmpeg's LGPL, each the real text.
licences_ok() {
    grep -q 'Apache License' "$1/licenses/SPLICE-LICENSE.txt" || fail "$1: SPLICE-LICENSE.txt is not the Apache License"
    grep -q 'Copyright 2026 the Splice contributors' "$1/licenses/NOTICE" || fail "$1: NOTICE missing or incomplete"
    grep -q 'GNU Lesser General Public License' "$1/licenses/NOTICE" || fail "$1: NOTICE does not name FFmpeg's licence"
    grep -q 'GNU LESSER GENERAL PUBLIC LICENSE' "$1/licenses/ffmpeg/COPYING.LGPLv2.1" || fail "$1: FFmpeg's LGPL text missing"
}
licences_ok "/usr/lib/$name"
grep -q 'Permission is hereby granted' /usr/lib/$name/licenses/embedded/py-premiere-LICENSE.txt || fail "py-premiere notice incomplete"
# The notice's agreed statements, each a whole line (packaging/stage.py renders them).
notice=/usr/lib/$name/licenses/ffmpeg/REPLACING-FFMPEG.txt
ffmpeg_version=$(basename /usr/lib/$name/licenses/ffmpeg/source/ffmpeg-*.tar.xz .tar.xz)
for line in "The source archive contains GPL-licensed components that this build does not enable." \
    "The Linux libraries are built from the unmodified FFmpeg ${ffmpeg_version#ffmpeg-} release." \
    "This package: Linux; its libraries are the unmodified release (windows-time.patch is not applied)."; do
    grep -qFx "$line" "$notice" || fail "the FFmpeg notice lacks the line: $line"
done
[ -s /usr/share/doc/$name/copyright ] || fail "copyright missing"
splice --version
splice-app --version | tee "$out/version.txt"
grep -q "^splice-app $app_version " "$out/version.txt" || fail "splice-app --version does not say $app_version"

# Its own Blackmagic RAW helper runs from the package, and asks for the library the user has to install.
splice-braw --version
splice raw decoders | grep 'Install Blackmagic RAW' > /dev/null || fail "splice raw decoders does not say what to install for Blackmagic RAW"
if find "/usr/lib/$name" \( -iname '*standin*' -o -iname '*BlackmagicRawAPI*' \) | grep .; then
    fail "the package holds a library that must not be in it"
fi

step "file type and menu entry"
desktop-file-validate /usr/share/applications/$id.desktop
work=$(mktemp -d)
echo '{}' > "$work/probe.splice"
mime=$(xdg-mime query filetype "$work/probe.splice")
[ "$mime" = application/x-splice-project ] || fail ".splice is $mime"
default=$(xdg-mime query default application/x-splice-project)
[ "$default" = "$id.desktop" ] || fail "application/x-splice-project opens with '$default'"
echo ".splice -> $mime -> $default"

step "sample project: a title, converted to the native format and validated"
cat > "$work/title.splice.json" <<'JSON'
{"name": "smoke", "width": 640, "height": 360, "fps": 25, "media": [],
 "clips": [{"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 2, "in": 0,
            "title": "Splice", "titleStyle": {"fontSize": 12, "color": "#c6ed77"}}]}
JSON
splice convert "$work/title.splice.json" "$work/title.splice"
splice validate "$work/title.splice"

step "export 1 s to ProRes and probe it"
splice export "$work/title.splice" "$work/one-second.mov" --codec prores_hq --range 0:1 --json > "$out/export.json"
splice probe "$work/one-second.mov" > "$out/probe.json"
python3 - "$out/export.json" "$out/probe.json" <<'PY'
import json, sys
report, probe = json.load(open(sys.argv[1])), json.load(open(sys.argv[2]))
v = probe["video"]
assert report["frames"] == 25, report
assert v["frame_count"] == 25 and v["codec"] == "prores" and v["width"] == 640, v
print("export ok:", report["encode"]["encoder"], v["codec"], v["pix_fmt"], v["frame_count"], "frames")
PY

step "editor: first frame on lavapipe"
config=${XDG_CONFIG_HOME:-$HOME/.config}/splice
xvfb-run -a -s '-screen 0 1280x800x24' timeout 120 splice-app --no-recovery --size 1280x800 \
    --screenshot "$out/first-frame.png" --screenshot-after 20 2> "$out/first-frame.log" || { cat "$out/first-frame.log"; fail "splice-app"; }
cat "$out/first-frame.log"
clean_log "$out/first-frame.log"
[ -s "$out/first-frame.png" ] || fail "no first frame"
[ -d "$config" ] || fail "no settings folder at $config"

step "open a project through the menu entry's command (the exported clip as media)"
cat > "$work/clip.splice.json" <<JSON
{"name": "clip", "width": 640, "height": 360, "fps": 25,
 "media": [{"id": "m", "name": "one-second", "src": "$work/one-second.mov", "type": "video", "duration": 1}],
 "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}
JSON
mkdir -p "$HOME/Projects"
project=$HOME/Projects/sample.splice
splice convert "$work/clip.splice.json" "$project"
exec_line=$(sed -n 's/^Exec=//p' /usr/share/applications/$id.desktop)
cmd=${exec_line/\%f/$project}
echo "menu entry runs: $cmd"
# shellcheck disable=SC2086 # the desktop entry's command, split as a launcher would
xvfb-run -a -s '-screen 0 1280x800x24' timeout 120 $cmd --no-recovery --size 1280x800 --open-source one-second \
    --screenshot "$out/sample-project.png" --screenshot-after 40 2> "$out/sample-project.log" || { cat "$out/sample-project.log"; fail "opening the sample"; }
cat "$out/sample-project.log"
clean_log "$out/sample-project.log"
[ -s "$out/sample-project.png" ] || fail "no screenshot of the sample project"
python3 - "$config/preferences.json" "$project" <<'PY'
import json, sys
recent = json.load(open(sys.argv[1]))["recent"]
assert recent and recent[0] == sys.argv[2], recent
print("opened and remembered:", recent[0])
PY
step "resize stress: 20 window resizes while the program monitor plays (no wgpu validation error allowed)"
xvfb-run -a -s '-screen 0 1600x960x24' timeout 180 splice-app "$project" --no-recovery --config "$work/stress-config" \
    --size 1280x800 --resize-stress 20 > "$out/resize-stress.out" 2> "$out/resize-stress.log" ||
    { cat "$out/resize-stress.log"; fail "the resize stress"; }
clean_log "$out/resize-stress.log"
grep -E '^resize stress: 20 resizes, [1-9][0-9]* program frames presented$' "$out/resize-stress.out" ||
    fail "resize stress did not finish 20 resizes with program frames: $(cat "$out/resize-stress.out")"

# A crash-recovery file stands in for one left by a crash: removing Splice must keep it, byte
# for byte, with the settings and the project.
mkdir -p "$config/autosave"
cp "$project" "$config/autosave/smoke-recovery.splice"
kept_sums=$(sha256sum "$project" "$config/preferences.json" "$config/autosave/smoke-recovery.splice")

step "upgrade with the editor running: it keeps working on the old files, the next launch is the new version"
# dpkg unpacks each new file beside the old one and renames it over it: a running program keeps
# the old file it has open and mapped, so it carries on, and nothing is left half-installed.
next=$work/next
dpkg-deb -R "$deb" "$next"
sed -i "s/^Version: .*/Version: $version+smoke1/" "$next/DEBIAN/control"
dpkg-deb --root-owner-group -Zxz -b "$next" "$work/next.deb" > /dev/null
xvfb-run -a -s '-screen 0 1280x800x24' splice-app "$project" --no-recovery --config "$work/running-config" \
    --size 1024x700 > "$out/running.out" 2> "$out/running.log" &
runner=$!
app_pid=
for _ in $(seq 60); do
    app_pid=$(pgrep -x splice-app | head -1 || true)
    [ -n "$app_pid" ] && break
    sleep 0.5
done
[ -n "$app_pid" ] || { cat "$out/running.log"; fail "the editor did not start"; }
sleep 5
kill -0 "$app_pid" 2> /dev/null || { cat "$out/running.log"; fail "the editor exited before the upgrade"; }
before=$(readlink "/proc/$app_pid/exe")
apt_install --no-install-recommends "$work/next.deb" | tail -2
sleep 3
kill -0 "$app_pid" 2> /dev/null || { cat "$out/running.log"; fail "the running editor died during the upgrade"; }
after=$(readlink "/proc/$app_pid/exe")
echo "running editor's program: $before -> $after"
case $after in *' (deleted)') ;; *) fail "dpkg did not replace the running editor's program file ($after)" ;; esac
echo "running editor still maps $(grep -c ' (deleted)$' "/proc/$app_pid/maps") replaced file mappings (its old program and libraries)"
kill -TERM "$app_pid"
wait "$runner" || true
for _ in $(seq 20); do kill -0 "$app_pid" 2> /dev/null || break; sleep 0.5; done
! kill -0 "$app_pid" 2> /dev/null || fail "the editor did not stop after the upgrade"
clean_log "$out/running.log"
dpkg --audit | tee "$out/dpkg-audit.txt"
[ ! -s "$out/dpkg-audit.txt" ] || fail "dpkg reports half-installed or unconfigured packages"
ls /usr/lib/$name/*.dpkg-new /usr/lib/$name/lib/*.dpkg-new 2> /dev/null && fail "dpkg left .dpkg-new files" || true
xvfb-run -a -s '-screen 0 1280x800x24' timeout 120 splice-app --no-recovery --config "$work/after-upgrade-config" \
    --size 1280x800 --screenshot "$out/after-upgrade.png" --screenshot-after 20 2> "$out/after-upgrade.log" ||
    { cat "$out/after-upgrade.log"; fail "the upgraded editor"; }
clean_log "$out/after-upgrade.log"
[ -s "$out/after-upgrade.png" ] || fail "no first frame from the upgraded editor"
[ "$(dpkg-query -W -f '${Version}' $name)" = "$version+smoke1" ] || fail "the upgrade did not replace $version"
[ "$(dpkg-query -W -f '${binary:Package}\n' 'splice*' | wc -l)" = 1 ] || fail "two Splice packages installed"
splice --version

step "remove: programs, menu entry and file type go; settings and projects stay"
timeout -k 10 120 apt-get remove -y -q $name | tail -2
for gone in /usr/bin/splice-app /usr/lib/$name /usr/share/applications/$id.desktop /usr/share/mime/packages/$id.xml; do
    [ ! -e "$gone" ] || fail "$gone still there after remove"
done
mime=$(xdg-mime query filetype "$work/probe.splice")
[ "$mime" != application/x-splice-project ] || fail ".splice is still registered"
echo "$kept_sums" | sha256sum -c - || fail "the user's project, settings or recovery file changed"
echo "kept: $project and $config"

if [ -n "$tarball" ]; then
    step "portable tarball from a folder named with spaces, &, quotes, \$ and %"
    dir="$work/portable & test \$HOME \"q\" 100%"
    mkdir -p "$dir"
    tar -xJf "$tarball" -C "$dir"
    top="$dir/$name-$app_version"
    [ -x "$top/splice-app" ] || fail "no splice-app in the tarball's $name-$app_version folder"
    licences_ok "$top"
    xdg=$work/portable-data
    XDG_DATA_HOME="$xdg" "$top/desktop-integration.sh" install
    entry=$xdg/applications/$id.desktop
    desktop-file-validate "$entry"
    grep '^Exec=' "$entry"
    # The entry as a launcher reads it (an independent parser of the specification's rules).
    mapfile -t argv < <(python3 "$here/desktop_exec.py" "$entry" "$project")
    [ "${argv[0]}" = "$top/splice-app" ] || fail "the menu entry runs '${argv[0]}'"
    [ "${argv[1]}" = "$project" ] || fail "the menu entry passes '${argv[1]}' for the file"
    if ldd "$top/splice-app" | grep 'not found' > /dev/null; then fail "the portable splice-app has unresolved libraries"; fi
    ldd "$top/splice-app" | grep "$top/lib/libavcodec-splice" > /dev/null || fail "the portable splice-app does not load its bundled FFmpeg"
    xvfb-run -a -s '-screen 0 1280x800x24' timeout 120 "${argv[@]}" --no-recovery --config "$work/portable-config" \
        --size 1280x800 --screenshot "$out/portable.png" --screenshot-after 40 2> "$out/portable.log" || { cat "$out/portable.log"; fail "the portable editor"; }
    cat "$out/portable.log"
    clean_log "$out/portable.log"
    [ -s "$out/portable.png" ] || fail "no screenshot from the portable editor"
    XDG_DATA_HOME="$xdg" "$top/desktop-integration.sh" uninstall
    [ ! -e "$entry" ] || fail "the portable menu entry is still there"
fi
echo; echo "smoke: all checks passed ($name $version)"
