#!/usr/bin/env bash
# Makes the GitHub release for a version tag (.github/workflows/native-release.yml, release job).
#
#   TAG=v0.2.0-alpha.1 VERSION=0.2.0-alpha.1 SHA=<tagged commit> REPO=owner/name \
#   ASSETS=dir SRC=checkout [GH=gh] [GPG_SIGNING=true] native/packaging/publish-release.sh
#
# Refuses, changing nothing, unless all of these hold:
# - the tagged commit is on dev (an ancestor of the remote's dev) and the remote tag still
#   names that commit;
# - the workflow native.yml (the cargo tests, clippy and conformance) has a finished, successful
#   run for exactly that commit. A push to dev cancels the run of the push before it, so being
#   on dev does not mean being tested. A lookup that fails, or runs that are cancelled, failed or
#   still going, are a refusal; the message says to run native.yml by hand for the commit (the
#   tag can be chosen as its ref) and to re-run the release job. The job needs `actions: read`
#   for this lookup. The script does not wait: push the tag after dev's run is green;
# - ASSETS holds exactly the expected files, each by name and not empty: the Windows
#   installer, the .deb, the tarball, both FFmpeg source archives, both build-tools manifests
#   (the packages each build used: provenance), the Rust crates' notices and SHA256SUMS (with
#   SHA256SUMS.asc when signed), and nothing else, each matching SHA256SUMS;
# - no release exists for the tag (draft or published; a lookup that fails for any other reason
#   than "not found" is a refusal too).
# It then makes a draft for the validated commit (target_commitish) with exactly those files,
# checks the draft holds each by name, size and content (SHA-256: GitHub's digest of each
# uploaded file, or the file downloaded back from the draft and hashed), checks the remote tag
# still names the commit, and only then publishes it, by the draft's own id, as a pre-release
# (a version with "-"; any other version stays a draft for a person to publish). Right after
# publishing it checks the tag once more: if it moved meanwhile, the release is turned back into
# a draft and the run fails. After a refusal past the draft, the draft is left for a person to
# inspect and delete. Tags cannot be made immutable from here: see "Decisions left to the
# owner" in native/packaging/README.md for the tag ruleset that does.
#
# GH may name a stand-in for the GitHub CLI: native/packaging/test-publish-release.sh runs this
# very script against one that records what would be published.
set -euo pipefail

: "${TAG:?}" "${VERSION:?}" "${SHA:?}" "${REPO:?}" "${ASSETS:?}" "${SRC:?}"
GH=${GH:-gh}
REMOTE=${REMOTE:-origin}
DEV=${DEV:-dev}

fail() { echo "::error::$*"; exit 1; }

[ "$TAG" = "v$VERSION" ] || fail "tag $TAG does not name version $VERSION"
prerelease=false
[[ $VERSION == *-* ]] && prerelease=true

# 1. Reviewed code only: the tagged commit is on dev, and the tag still names it.
git -C "$SRC" fetch --quiet --no-tags "$REMOTE" "+refs/heads/$DEV:refs/remotes/$REMOTE/$DEV" ||
    fail "could not fetch $DEV to check the tagged commit"
git -C "$SRC" merge-base --is-ancestor "$SHA" "$REMOTE/$DEV" ||
    fail "the tagged commit $SHA is not on $DEV: releases are cut from reviewed dev code"
# The commit the remote tag names now (an annotated tag's commit, else the tag's own).
tag_commit() {
    git -C "$SRC" ls-remote "$REMOTE" "refs/tags/$TAG^{}" "refs/tags/$TAG" | sort -k2 -r | head -1 | cut -f1
}
remote_tag=$(tag_commit)
[ "$remote_tag" = "$SHA" ] || fail "the remote tag $TAG names ${remote_tag:-nothing}, not $SHA: it was moved or deleted"

# 1b. Tested code only: native.yml finished green for this very commit. Each run is listed with
# the commit it ran on (the API is asked for that commit, but the answer is checked too); a
# lookup that fails, or a page that cannot be read, is a refusal like no run at all.
runs=$("$GH" api --paginate "repos/$REPO/actions/workflows/native.yml/runs?head_sha=$SHA&per_page=100" \
    --jq '.workflow_runs[] | [.head_sha, .status, (.conclusion // "-")] | @tsv') ||
    fail "could not look up the runs of native.yml for $SHA: nothing is released (re-run this job to try again)"
green=false
seen=""
while IFS=$'\t' read -r run_sha status conclusion; do
    [ "$run_sha" = "$SHA" ] || continue
    seen+=" $status/$conclusion"
    [ "$status" = completed ] && [ "$conclusion" = success ] && green=true
done <<<"$runs"
if [ "$green" != true ]; then
    fail "native.yml has no finished, successful run for commit $SHA (runs for it:${seen:- none}). Its tests must pass on exactly this commit before it is released. If dev's run is still going, wait for it. If it was cancelled by a later push, never ran or failed, run Native by hand for this commit (Actions > Native > Run workflow, choosing the tag $TAG as the branch or tag), and when it is green re-run this release job."
fi

# 2. Exactly the expected files, none empty.
expected=(
    "Splice-$VERSION-windows-x64-setup.exe"
    "splice-video-editor_${VERSION}_amd64.deb"
    "splice-video-editor-$VERSION-linux-x64.tar.xz"
    "splice-$VERSION-ffmpeg-source-linux.tar.gz"
    "splice-$VERSION-ffmpeg-source-windows.tar.gz"
    "splice-$VERSION-THIRD-PARTY-RUST.txt"
    "build-tools-linux.txt"
    "build-tools-windows.txt"
    "SHA256SUMS"
)
[ "${GPG_SIGNING:-false}" = true ] && expected+=("SHA256SUMS.asc")
for f in "${expected[@]}"; do
    [ -f "$ASSETS/$f" ] || fail "missing $f: nothing is released"
    [ -s "$ASSETS/$f" ] || fail "$f is empty: nothing is released"
done
for f in "$ASSETS"/*; do
    name=$(basename "$f")
    printf '%s\n' "${expected[@]}" | grep -qxF -- "$name" || fail "unexpected file $name: nothing is released"
done
# The checksums cover every other file.
for f in "${expected[@]}"; do
    case $f in SHA256SUMS*) continue ;; esac
    grep -qE "^[0-9a-f]{64}  \*?$f\$" "$ASSETS/SHA256SUMS" || fail "SHA256SUMS does not cover $f"
done
( cd "$ASSETS" && sha256sum --quiet -c SHA256SUMS ) || fail "SHA256SUMS does not match the files"

# 3. No release yet. Only a confirmed "not found" counts as absence.
if out=$("$GH" release view "$TAG" -R "$REPO" --json isDraft 2>&1); then
    fail "a release for $TAG already exists; its files are never replaced. Delete a draft left by a failed run, or tag a new version."
elif ! grep -qi 'release not found' <<<"$out"; then
    fail "could not tell whether a release for $TAG exists: $out"
fi

# 4. The notes: the download list and the version's own notes (required for a pre-release).
written=$SRC/native/packaging/release-notes/$VERSION.md
if [ "$prerelease" = true ] && [ ! -s "$written" ]; then
    fail "a pre-release is published at once: it needs its notes in native/packaging/release-notes/$VERSION.md"
fi
notes=$(mktemp)
trap 'rm -f "$notes"' EXIT
cat > "$notes" <<EOF
Splice $VERSION (native), built from $SHA.

- Windows 10/11 x64: \`Splice-$VERSION-windows-x64-setup.exe\` (per-user; all users from its first page or \`/ALLUSERS\`)
- Debian 12+ / Ubuntu 24.04+ (amd64): \`splice-video-editor_${VERSION}_amd64.deb\`
- Other Linux x64 (glibc 2.36+): \`splice-video-editor-$VERSION-linux-x64.tar.xz\`

Splice is licensed under the Apache License 2.0. FFmpeg is used under the LGPL 2.1 as replaceable
shared libraries; the \`*-ffmpeg-source-*\` archives are the complete source and build recipe of the
libraries in these packages. \`splice-$VERSION-THIRD-PARTY-RUST.txt\` lists the Rust crates compiled in.
EOF
[ -s "$written" ] && { echo; cat "$written"; } >> "$notes"

# 5. A draft with exactly these files, checked by name and size before anyone can see it.
files=()
for f in "${expected[@]}"; do files+=("$ASSETS/$f"); done
"$GH" release create "$TAG" -R "$REPO" --draft --verify-tag --target "$SHA" --title "Splice $VERSION" \
    --notes-file "$notes" "${files[@]}" >/dev/null
id=$("$GH" release view "$TAG" -R "$REPO" --json databaseId,isDraft --jq 'select(.isDraft) | .databaseId')
[ -n "$id" ] || fail "the draft for $TAG was not found after making it; left for a person to check"
# Each file's SHA-256: SHA256SUMS's own from the file, the others from SHA256SUMS.
sha_of() {
    case $1 in
        SHA256SUMS*) sha256sum "$ASSETS/$1" | cut -d' ' -f1 ;;
        *) grep -E "^[0-9a-f]{64}  \*?$1\$" "$ASSETS/SHA256SUMS" | cut -d' ' -f1 ;;
    esac
}
want=$(for f in "${expected[@]}"; do printf '%s\t%s\t%s\n' "$f" "$(stat -c %s "$ASSETS/$f")" "$(sha_of "$f")"; done | sort)
rows=$("$GH" api "repos/$REPO/releases/$id" --jq '.assets[] | [.name, .size, .state, (.digest // "-"), .id] | @tsv') ||
    fail "could not read the draft's files (release $id); left as a draft"
fetched=$(mktemp -d)
trap 'rm -f "$notes"; rm -rf "$fetched"' EXIT
have=""
while IFS=$'\t' read -r name size state digest aid; do
    [ -n "$name" ] || continue
    [ "$state" = uploaded ] || fail "$name is $state in the draft (release $id); left as a draft"
    # ("-": no digest; an empty field would vanish between tabs.)
    # Only GitHub's documented form counts ("sha256:" and 64 lowercase hex digits); anything
    # else, or none, and the file is hashed as downloaded back.
    if [[ $digest =~ ^sha256:[0-9a-f]{64}$ ]]; then
        sum=${digest#sha256:}
    else
        # No digest from GitHub: the file is downloaded back from the draft and hashed.
        "$GH" api -H "Accept: application/octet-stream" "repos/$REPO/releases/assets/$aid" > "$fetched/$aid" ||
            fail "could not download $name from the draft (release $id); left as a draft"
        sum=$(sha256sum "$fetched/$aid" | cut -d' ' -f1)
        rm -f "$fetched/$aid"
    fi
    have+=$(printf '%s\t%s\t%s' "$name" "$size" "$sum")$'\n'
done <<<"$rows"
have=$(printf '%s' "$have" | sort)
if [ "$want" != "$have" ]; then
    echo "expected:"; echo "$want"; echo "draft:"; echo "$have"
    fail "the draft for $TAG (id $id) does not hold exactly the expected files, byte for byte; left as a draft"
fi

# 6. Published by the draft's id (not looked up by tag again), as a pre-release.
if [ "$prerelease" = true ]; then
    # The tag once more, just before: it may have moved while the draft was made (a lookup
    # that fails is not a confirmation).
    now=$(tag_commit) || fail "could not read the remote tag $TAG before publishing; release $id left as a draft"
    [ "$now" = "$SHA" ] || fail "the remote tag $TAG moved to ${now:-nothing} while the draft was made; release $id left as a draft"
    # Back to a draft, loudly, whenever publication cannot be confirmed.
    # Back to a draft: up to five tries over about a minute (RETRY_DELAY seconds, doubling),
    # each read back by the release's id. If it will not go back to a draft, the release is
    # deleted (two tries); if that fails too, a person must act at once, and the run says so.
    unpublish() {
        local why=$1 wait=${RETRY_DELAY:-4} n
        for n in 1 2 3 4 5; do
            if "$GH" api -X PATCH "repos/$REPO/releases/$id" -F draft=true >/dev/null 2>&1 &&
                [ "$("$GH" api "repos/$REPO/releases/$id" --jq .draft 2>/dev/null)" = true ]; then
                fail "$why: release $id was turned back into a draft"
            fi
            echo "::warning::turning release $id back into a draft failed (try $n of 5)"
            [ $n -lt 5 ] && sleep "$wait" && wait=$((wait * 2))
        done
        for n in 1 2; do
            if "$GH" api -X DELETE "repos/$REPO/releases/$id" >/dev/null 2>&1; then
                fail "$why, and release $id would not go back to a draft: it was deleted (the tag stays; its files are in this run's artifacts)"
            fi
            [ $n -lt 2 ] && sleep "${RETRY_DELAY:-4}"
        done
        echo "::error::ACT BY HAND NOW: release $id ($TAG) is PUBLIC and could not be turned back into a draft or deleted."
        echo "::error::Unpublish or delete it: https://github.com/$REPO/releases/tag/$TAG (gh api -X DELETE repos/$REPO/releases/$id)."
        fail "$why; release $id is still public: act by hand"
    }
    "$GH" api -X PATCH "repos/$REPO/releases/$id" -F draft=false -F prerelease=true -f make_latest=false >/dev/null ||
        unpublish "publishing release $id reported a failure (it may have been published)"
    # And just after: only a lookup that succeeds and names the validated commit confirms the
    # release; a failed lookup, a moved tag or a deleted one turns it back into a draft.
    if ! now=$(tag_commit); then
        unpublish "the remote tag $TAG could not be read after publishing"
    fi
    [ "$now" = "$SHA" ] || unpublish "the remote tag $TAG names ${now:-nothing} after publishing, not $SHA"
    echo "::notice::Published $TAG as a pre-release (release $id)."
else
    echo "::notice::$TAG is a draft (release $id): publishing it stays a person's decision."
fi
