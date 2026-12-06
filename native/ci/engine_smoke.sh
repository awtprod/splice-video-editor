#!/usr/bin/env bash
# The `splice` command end to end: a two-clip sequence with a dissolve, a scaled and rotated
# picture and a title is validated, a frame is rendered to PNG, and the sequence is exported to
# ProRes (MOV), DNxHR (MXF) and FFV1 (MKV); each export is probed for its frame count.
#
#   ci/engine_smoke.sh <splice> <ffmpeg> <scratch dir>
set -euo pipefail
splice=$1 ffmpeg=$2 dir=$3
mkdir -p "$dir"
py=$(command -v python3 || command -v python)
# Native paths for the project file (Git Bash on Windows).
native() { if command -v cygpath >/dev/null; then cygpath -m "$1"; else echo "$1"; fi; }
"$ffmpeg" -nostdin -y -v error -f lavfi -i testsrc2=s=1280x720:r=25:d=3 -c:v prores_ks -profile:v 3 "$(native "$dir/a.mov")"
"$ffmpeg" -nostdin -y -v error -f lavfi -i smptebars=s=640x480:r=25:d=3 -c:v ffv1 "$(native "$dir/b.mkv")"
cat > "$dir/project.json" <<JSON
{"name": "smoke", "width": 1280, "height": 720, "fps": 25,
 "media": [{"id": "a", "name": "a", "src": "$(native "$dir/a.mov")", "type": "video", "duration": 3},
           {"id": "b", "name": "b", "src": "$(native "$dir/b.mkv")", "type": "video", "duration": 3}],
 "clips": [
  {"id": "c1", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1.2, "in": 0},
  {"id": "c2", "mediaId": "b", "type": "video", "track": 1, "start": 1.2, "duration": 1.2, "in": 1,
   "transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2},
  {"id": "c3", "mediaId": "a", "type": "video", "track": 2, "start": 0.4, "duration": 1.6, "in": 1, "opacity": 70,
   "transform": {"scale": 40, "x": 20, "y": -15, "rotation": 10}},
  {"id": "t", "mediaId": null, "type": "title", "track": 3, "start": 0, "duration": 2.4, "in": 0,
   "title": "Splice", "titleStyle": {"fontSize": 10, "color": "#ffcc00", "strokeWidth": 2}}]}
JSON
project=$(native "$dir/project.json")
"$splice" validate "$project"
"$splice" render-frame "$project" "$(native "$dir/frame.png")" --at 1.1 --json > "$dir/frame.json"
"$py" - "$dir/frame.json" <<'PY'
import json, sys
r = json.load(open(sys.argv[1]))
assert r["dissolves"] == 1 and len(r["sources"]) == 3, r
PY
for out in "out.mov prores_hq" "out.mxf dnxhr_hqx" "out.mkv ffv1"; do
    set -- $out
    "$splice" export "$project" "$(native "$dir/$1")" --codec "$2" --range 0.4:2 --json > "$dir/$1.json"
    "$splice" probe "$(native "$dir/$1")" > "$dir/$1.probe.json"
    "$py" - "$dir/$1.json" "$dir/$1.probe.json" <<'PY'
import json, sys
report, probe = json.load(open(sys.argv[1])), json.load(open(sys.argv[2]))
assert report["first"] == 10 and report["frames"] == 40, report
assert probe["video"]["frame_count"] == 40 and probe["video"]["width"] == 1280, probe["video"]
print(sys.argv[2], "ok:", report["encode"]["encoder"], probe["video"]["codec"], probe["video"]["pix_fmt"])
PY
done
