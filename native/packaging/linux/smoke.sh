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
#   native/packaging/linux/smoke.sh PACKAGE.deb OUT_DIR
set -euo pipefail
deb=$(readlink -f "$1")
out=$(mkdir -p "$2" && cd "$2" && pwd)
name=splice-video-editor
id=io.github.awtprod.Splice
export DEBIAN_FRONTEND=noninteractive SPLICE_GPU=software SPLICE_AUDIO_DEVICE=null
step() { echo; echo "== $*"; }
fail() { echo "smoke: FAILED: $*" >&2; exit 1; }

step "test tools (not Splice's dependencies): Xvfb, lavapipe, MIME and desktop databases, python"
apt-get update -q
apt-get install -y -q --no-install-recommends xvfb xauth mesa-vulkan-drivers shared-mime-info \
    desktop-file-utils xdg-utils libfile-mimeinfo-perl python3 > /dev/null

step "install $(basename "$deb")"
apt-get install -y -q --no-install-recommends "$deb" | tail -3
version=$(dpkg-query -W -f '${Version}' $name)
echo "installed $name $version"
for p in splice-app splice splice-audio splice-aaf splice-interchange splice-nleprojects splice-player; do
    [ -x "/usr/bin/$p" ] || fail "/usr/bin/$p missing"
    if ldd "/usr/lib/$name/$p" | grep -q 'not found'; then
        ldd "/usr/lib/$name/$p" | grep 'not found'
        fail "$p has unresolved libraries"
    fi
done
# The FFmpeg it loads is the private LGPL build, not a system one.
ldd /usr/lib/$name/splice-app | grep -E 'avcodec' | tee /dev/stderr | grep -q "/usr/lib/$name/lib/libavcodec-splice" ||
    fail "splice-app does not load the bundled FFmpeg"
for f in licenses/SPLICE-LICENSE.txt licenses/THIRD-PARTY-RUST.txt licenses/ffmpeg/COPYING.LGPLv2.1 \
    licenses/ffmpeg/REPLACING-FFMPEG.txt licenses/fonts/egui-OFL.txt licenses/fonts/egui-UFL.txt; do
    [ -s "/usr/lib/$name/$f" ] || fail "$f missing"
done
ls /usr/lib/$name/licenses/ffmpeg/source/ffmpeg-*.tar.xz > /dev/null || fail "FFmpeg source missing"
[ -s /usr/share/doc/$name/copyright ] || fail "copyright missing"
splice --version
splice-app --version | tee "$out/version.txt"
grep -q "^splice-app ${version%%+*} " "$out/version.txt" || fail "splice-app --version does not say $version"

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
[ -s "$out/sample-project.png" ] || fail "no screenshot of the sample project"
python3 - "$config/preferences.json" "$project" <<'PY'
import json, sys
recent = json.load(open(sys.argv[1]))["recent"]
assert recent and recent[0] == sys.argv[2], recent
print("opened and remembered:", recent[0])
PY

step "upgrade: a newer version replaces this one"
next=$work/next
dpkg-deb -R "$deb" "$next"
sed -i "s/^Version: .*/Version: $version+smoke1/" "$next/DEBIAN/control"
dpkg-deb --root-owner-group -Zxz -b "$next" "$work/next.deb" > /dev/null
apt-get install -y -q --no-install-recommends "$work/next.deb" | tail -2
[ "$(dpkg-query -W -f '${Version}' $name)" = "$version+smoke1" ] || fail "the upgrade did not replace $version"
[ "$(dpkg-query -W -f '${binary:Package}\n' 'splice*' | wc -l)" = 1 ] || fail "two Splice packages installed"
splice --version

step "remove: programs, menu entry and file type go; settings and projects stay"
apt-get remove -y -q $name | tail -2
for gone in /usr/bin/splice-app /usr/lib/$name /usr/share/applications/$id.desktop /usr/share/mime/packages/$id.xml; do
    [ ! -e "$gone" ] || fail "$gone still there after remove"
done
mime=$(xdg-mime query filetype "$work/probe.splice")
[ "$mime" != application/x-splice-project ] || fail ".splice is still registered"
[ -s "$project" ] || fail "the user's project was removed"
[ -s "$config/preferences.json" ] || fail "the user's settings were removed"
echo "kept: $project and $config"
echo; echo "smoke: all checks passed ($name $version)"
