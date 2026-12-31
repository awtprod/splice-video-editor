#!/usr/bin/env bash
# Runs native/packaging/publish-release.sh, the release job's own script, against a stand-in for
# the GitHub CLI that records what would be published, in throwaway git repositories:
#
#   bash native/packaging/test-publish-release.sh
#
# Each case says whether the release is published (a PATCH with draft=false), left as a draft,
# or refused before anything is made. Exits non-zero on the first case that does otherwise.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
script=$here/publish-release.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
V=0.2.0-alpha.1
T=v$V

# The stand-in: state in $STUB (release.json, assets/), calls appended to $STUB/calls.
# STUB_MODE: lookup-error (a lookup fails, not "not found"), drop-one (an upload is lost),
# corrupt (GitHub receives the .deb with one byte changed, same size), no-digest (GitHub gives
# no digest: the files are downloaded back), corrupt-no-digest (both), move-at-create /
# move-at-publish (the remote tag is moved to $STUB_OFF while the draft is made / the release
# is published).
cat > "$work/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "$STUB/calls"
mode=${STUB_MODE:-}
move_tag() { git --git-dir="$STUB_ORIGIN" update-ref "refs/tags/$STUB_TAG" "$STUB_OFF"; }
case "$1 $2" in
    "release view")
        [ "$mode" = lookup-error ] && { echo "HTTP 502: Bad Gateway" >&2; exit 1; }
        [ -f "$STUB/release" ] || { echo "release not found" >&2; exit 1; }
        if [[ " $* " == *" --jq "* ]]; then cat "$STUB/release"; else echo '{"isDraft":true}'; fi
        ;;
    "release create")
        mkdir -p "$STUB/assets"
        echo 4242 > "$STUB/release"
        shift 2
        dropped=0
        skip=0
        for a in "$@"; do
            # Options' values (the title, the notes file, the target) are not assets.
            if [ $skip = 1 ]; then skip=0; continue; fi
            case $a in -R | --title | --notes-file | --target) skip=1; continue ;; esac
            if [ -f "$a" ]; then
                if [ "$mode" = drop-one ] && [ $dropped = 0 ]; then dropped=1; continue; fi
                cp "$a" "$STUB/assets/"
            fi
        done
        if [ "$mode" = corrupt ] || [ "$mode" = corrupt-no-digest ] || [ "$mode" = bare-digest-corrupt ]; then
            # (The digest of what was sent, before the change: a malformed digest may name it.)
            deb=$(ls "$STUB"/assets/*.deb)
            sha256sum "$deb" | cut -d' ' -f1 > "$STUB/sent.sha"
            # One byte changed, the size kept.
            python3 -c 'import sys; p=sys.argv[1]; b=bytearray(open(p,"rb").read()); b[0]^=1; open(p,"wb").write(b)' \
                "$(ls "$STUB"/assets/*.deb)"
        fi
        if [ "$mode" = move-at-create ]; then move_tag; fi
        ;;
    "api "*)
        if [[ " $* " == *"/actions/workflows/native.yml/runs?head_sha=$STUB_SHA"* ]]; then
            [[ " $* " == *" --paginate "* ]] || { echo "the runs must be read page by page" >&2; exit 2; }
            row() { printf '%s\t%s\t%s\n' "$1" "$2" "$3"; }
            case ${STUB_CI:-ok} in
                ok) row "$STUB_SHA" completed success ;;
                none) ;;
                cancelled) row "$STUB_SHA" completed cancelled ;;
                failed) row "$STUB_SHA" completed failure ;;
                running) row "$STUB_SHA" in_progress - ;;
                other-sha) row 0000000000000000000000000000000000000000 completed success ;;
                second-page-ok) row "$STUB_SHA" completed failure; row "$STUB_SHA" completed cancelled; row "$STUB_SHA" completed success ;;
                error) echo "HTTP 502: Bad Gateway" >&2; exit 1 ;;
            esac
            exit 0
        fi
        if [[ " $* " == *" PATCH "* ]]; then
            if [[ " $* " == *" draft=false "* ]]; then
                echo published >> "$STUB/published"
                if [ "$mode" = move-at-publish ]; then move_tag; fi
                # The remote cannot be reached after publishing (git ls-remote exits 128).
                if [ "$mode" = unreachable-after-publish ]; then mv "$STUB_ORIGIN" "$STUB_ORIGIN.away"; fi
            else
                # ROLLBACK: fail-once (one 503, then it works), down (every try fails).
                tries=$(( $(cat "$STUB/rollback-tries" 2>/dev/null || echo 0) + 1 ))
                echo "$tries" > "$STUB/rollback-tries"
                case ${STUB_ROLLBACK:-} in
                    fail-once) [ "$tries" = 1 ] && { echo "HTTP 503: Service Unavailable" >&2; exit 1; } ;;
                    down | patch-down) echo "HTTP 503: Service Unavailable" >&2; exit 1 ;;
                esac
                echo unpublished >> "$STUB/published"
            fi
            exit 0
        fi
        if [[ " $* " == *" DELETE "* ]]; then
            [ "${STUB_ROLLBACK:-}" = down ] && { echo "HTTP 503: Service Unavailable" >&2; exit 1; }
            echo deleted >> "$STUB/published"
            exit 0
        fi
        # The read-back of a rollback: whether the release is a draft again.
        if [[ " $* " == *" --jq .draft "* ]]; then
            if grep -q unpublished "$STUB/published" 2>/dev/null; then echo true; else echo false; fi
            exit 0
        fi
        if [[ " $* " == *"application/octet-stream"* ]]; then
            last=${*: -1}
            cat "$STUB/assets/${last##*/}"
            exit 0
        fi
        for f in "$STUB"/assets/*; do
            [ -e "$f" ] || continue
            n=$(basename "$f")
            digest="sha256:$(sha256sum "$f" | cut -d' ' -f1)"
            case $mode in no-digest | corrupt-no-digest) digest=- ;; esac
            # Malformed: bare hex, no "sha256:" (of the bytes as sent, for the changed .deb).
            if [ "$mode" = bare-digest ]; then digest=${digest#sha256:}; fi
            if [ "$mode" = bare-digest-corrupt ]; then
                digest=${digest#sha256:}
                case $n in *.deb) digest=$(cat "$STUB/sent.sha") ;; esac
            fi
            printf '%s\t%s\tuploaded\t%s\t%s\n' "$n" "$(stat -c %s "$f")" "$digest" "$n"
        done
        ;;
    *) echo "unexpected gh call: $*" >&2; exit 2 ;;
esac
EOF
chmod +x "$work/gh"

# A remote with dev, a commit on dev and one beside it.
git init -q --bare "$work/origin.git"
git init -q "$work/src"
g() { git -C "$work/src" -c user.name=t -c user.email=t@example.invalid "$@"; }
mkdir -p "$work/src/native/packaging/release-notes"
echo "notes" > "$work/src/native/packaging/release-notes/$V.md"
echo "notes" > "$work/src/native/packaging/release-notes/0.2.0.md"
g add -A && g commit -qm base && g branch -M dev
older=$(g rev-parse HEAD)
echo more > "$work/src/more" && g add more && g commit -qm more
g remote add origin "$work/origin.git" && g push -q origin dev
on_dev=$(g rev-parse HEAD)
g checkout -q -b side && echo x > "$work/src/side" && g add side && g commit -qm side && g push -q origin side
off_dev=$(g rev-parse HEAD)
g checkout -q dev

assets() {
    local v=$1 dir
    dir=$(mktemp -d "$work/assets-XXXXXX")
    for f in "Splice-$v-windows-x64-setup.exe" "splice-video-editor_${v}_amd64.deb" \
        "splice-video-editor-$v-linux-x64.tar.xz" "splice-$v-ffmpeg-source-linux.tar.gz" \
        "splice-$v-ffmpeg-source-windows.tar.gz" "splice-$v-THIRD-PARTY-RUST.txt" \
        build-tools-linux.txt build-tools-windows.txt; do
        echo "$f" > "$dir/$f"
    done
    ( cd "$dir" && sha256sum -- * > SHA256SUMS )
    echo "$dir"
}

pass=0
# case NAME EXPECT(published|draft|refused-early|refused-draft) TAG_AT VERSION ASSETS [MODE] [PRE_EXISTING] [ROLLBACK] [CI]
case_() {
    local name=$1 expect=$2 at=$3 v=$4 dir=$5 mode=${6:-} exists=${7:-} rollback=${8:-} ci=${9:-ok}
    # (Not a random number: two cases that drew the same one saw each other's calls.)
    local stub; stub=$(mktemp -d "$work/stub-XXXXXX")
    [ -n "$exists" ] && echo 1 > "$stub/release"
    g tag -f "v$v" "$at" >/dev/null && g push -q -f origin "refs/tags/v$v"
    local rc=0 out
    out=$(TAG="v$v" VERSION=$v SHA=$at REPO=o/r ASSETS=$dir SRC=$work/src GH=$work/gh STUB=$stub STUB_MODE=$mode STUB_ROLLBACK=$rollback STUB_CI=$ci STUB_SHA=$at RETRY_DELAY=0 \
        STUB_ORIGIN=$work/origin.git STUB_TAG="v$v" STUB_OFF=$off_dev bash "$script" 2>&1) || rc=$?
    last_out=$out
    local made=no published=no
    grep -q '^release create' "$stub/calls" 2>/dev/null && made=yes
    [ -f "$stub/published" ] && published=yes
    local got
    if [ $published = yes ] && grep -q deleted "$stub/published"; then got=deleted
    elif [ $published = yes ] && [ $rc != 0 ] && grep -q 'ACT BY HAND NOW' <<<"$out" && ! grep -q unpublished "$stub/published"; then got=manual
    elif [ $published = yes ] && grep -q unpublished "$stub/published"; then got=reverted
    elif [ $published = yes ]; then got=published
    elif [ $made = yes ] && [ $rc = 0 ]; then got=draft
    elif [ $made = yes ]; then got=refused-draft
    else got=refused-early; fi
    # Act by hand only after the deletion was tried too.
    if [ "$got" = manual ] && ! grep -q -- '-X DELETE' "$stub/calls"; then got=manual-without-delete; fi
    if [ "$got" != "$expect" ]; then
        echo "FAIL $name: expected $expect, got $got (exit $rc)"; echo "$out"; cat "$stub/calls" 2>/dev/null || true
        exit 1
    fi
    echo "ok   $name: $got${out:+ ($(grep -o '::[a-z]*::.*' <<<"$out" | head -1))}"
    pass=$((pass + 1))
}

full=$(assets $V)
case_ "complete set on dev" published "$on_dev" $V "$full"
# The release job's own files, as this head's CI made them (testdata/ci-release-assets.txt:
# the Linux and Windows package artifacts, the notices renamed, SHA256SUMS made over all).
real=$work/real; mkdir -p "$real"
while read -r f; do
    [ -n "$f" ] && [ "$f" != SHA256SUMS ] && echo "$f" > "$real/$f"
done < "$here/testdata/ci-release-assets.txt"
( cd "$real" && sha256sum -- * > SHA256SUMS )
case_ "the release job's real files (with the build-tools manifests)" published "$on_dev" $V "$real"
case_ "a tag on dev behind its tip" published "$older" $V "$full"
case_ "the tag moved while the draft was made" refused-draft "$on_dev" $V "$full" move-at-create
case_ "the tag moved during publication" reverted "$on_dev" $V "$full" move-at-publish
case_ "the tag cannot be read after publishing" reverted "$on_dev" $V "$full" unreachable-after-publish
[ -d "$work/origin.git.away" ] && mv "$work/origin.git.away" "$work/origin.git"
case_ "the tag moved; the rollback gets a 503, then succeeds" reverted "$on_dev" $V "$full" move-at-publish "" fail-once
case_ "the tag moved; the rollback keeps failing, the deletion works" deleted "$on_dev" $V "$full" move-at-publish "" patch-down
case_ "the tag moved; the rollback and the deletion keep failing: act by hand" manual "$on_dev" $V "$full" move-at-publish "" down
[ -d "$work/origin.git.away" ] && mv "$work/origin.git.away" "$work/origin.git"
case_ "one byte changed in upload (GitHub's digest)" refused-draft "$on_dev" $V "$full" corrupt
case_ "one byte changed in upload (no digest: downloaded back)" refused-draft "$on_dev" $V "$full" corrupt-no-digest
case_ "no digest, files intact (downloaded back)" published "$on_dev" $V "$full" no-digest
case_ "a malformed digest, files intact (downloaded back)" published "$on_dev" $V "$full" bare-digest
case_ "a malformed digest naming the bytes sent, one byte changed" refused-draft "$on_dev" $V "$full" bare-digest-corrupt
only=$work/only-sums; mkdir -p "$only"; cp "$full/SHA256SUMS" "$only/"
case_ "only SHA256SUMS (the review's dry run)" refused-early "$on_dev" $V "$only"
no_win=$(assets $V); rm "$no_win/Splice-$V-windows-x64-setup.exe"
case_ "no Windows installer" refused-early "$on_dev" $V "$no_win"
no_notices=$(assets $V); rm "$no_notices/splice-$V-THIRD-PARTY-RUST.txt"
case_ "no notices" refused-early "$on_dev" $V "$no_notices"
extra=$(assets $V); echo junk > "$extra/Splice-0.1.0-windows-x64-setup.exe"
case_ "an unexpected file" refused-early "$on_dev" $V "$extra"
empty=$(assets $V); : > "$empty/splice-video-editor_${V}_amd64.deb"; ( cd "$empty" && sha256sum -- $(ls | grep -v SHA256SUMS) > SHA256SUMS )
case_ "an empty .deb" refused-early "$on_dev" $V "$empty"
stale=$(assets $V); echo changed > "$stale/splice-video-editor-$V-linux-x64.tar.xz"
case_ "checksums that do not match" refused-early "$on_dev" $V "$stale"
case_ "a tag on a commit not on dev" refused-early "$off_dev" $V "$full"
# native.yml must have finished green for this very commit (the tests of a commit that dev's next
# push cancelled never ran). Each refusal changes nothing and says what to do.
ci_refused() {
    case_ "$1" refused-early "$on_dev" $V "$full" "" "" "" "$2"
    [ "$2" = error ] && return 0 # (a failed lookup says to try again)
    grep -q 'Run workflow' <<<"$last_out" || { echo "FAIL $1: the message does not say how to run native.yml: $last_out"; exit 1; }
}
ci_refused "native.yml has no run for the commit" none
ci_refused "native.yml's run was cancelled" cancelled
ci_refused "native.yml's run failed" failed
ci_refused "native.yml's run is still going" running
ci_refused "native.yml succeeded, but for another commit" other-sha
ci_refused "the run lookup fails (fail closed)" error
case_ "a success after earlier failed and cancelled runs of the commit" published "$on_dev" $V "$full" "" "" "" second-page-ok
# The tag moved after the run started: the run's commit is on dev, the remote tag names another.
g tag -f "$T" "$off_dev" >/dev/null && g push -q -f origin "refs/tags/$T"
out=$(TAG=$T VERSION=$V SHA=$on_dev REPO=o/r ASSETS=$full SRC=$work/src GH=$work/gh STUB=$work/stub-moved STUB_SHA=$on_dev \
    bash "$script" 2>&1) && { echo "FAIL a moved tag: published"; exit 1; }
grep -q 'was moved or deleted' <<<"$out" || { echo "FAIL a moved tag: $out"; exit 1; }
echo "ok   a tag moved during the run: refused-early"; pass=$((pass + 1))
case_ "a release already there" refused-early "$on_dev" $V "$full" "" yes
case_ "a lookup that fails (not 'not found')" refused-early "$on_dev" $V "$full" lookup-error
case_ "an upload that lost a file" refused-draft "$on_dev" $V "$full" drop-one
final=$(assets 0.2.0)
case_ "a final version" draft "$on_dev" 0.2.0 "$final"
no_notes=$(assets 0.2.0-alpha.2)
case_ "a pre-release without notes" refused-early "$on_dev" 0.2.0-alpha.2 "$no_notes"
echo "publish-release: $pass cases as expected"
