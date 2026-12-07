#!/usr/bin/env bash
# Makes the GitHub release for a version tag (.github/workflows/native-release.yml, release job).
#
#   TAG=v0.2.0-alpha.1 VERSION=0.2.0-alpha.1 SHA=<tagged commit> REPO=owner/name \
#   ASSETS=dir SRC=checkout [GH=gh] [GPG_SIGNING=true] native/packaging/publish-release.sh
#
# Refuses, changing nothing, unless all of these hold:
# - the tagged commit is on dev (an ancestor of the remote's dev) and the remote tag still
#   names that commit;
# - ASSETS holds exactly the expected files, each by name and not empty: the Windows
#   installer, the .deb, the tarball, both FFmpeg source archives, the Rust crates' notices and
#   SHA256SUMS (with SHA256SUMS.asc when signed), and nothing else;
# - no release exists for the tag (draft or published; a lookup that fails for any other reason
#   than "not found" is a refusal too).
# It then makes a draft with exactly those files, checks the draft holds each by name and size,
# and only then publishes it, by the draft's own id, as a pre-release (a version with "-"; any
# other version stays a draft for a person to publish). After a refusal past the draft, the
# draft is left for a person to inspect and delete.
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
remote_tag=$(git -C "$SRC" ls-remote "$REMOTE" "refs/tags/$TAG^{}" "refs/tags/$TAG" | sort -k2 -r | head -1 | cut -f1)
[ "$remote_tag" = "$SHA" ] || fail "the remote tag $TAG names ${remote_tag:-nothing}, not $SHA: it was moved or deleted"

# 2. Exactly the expected files, none empty.
expected=(
    "Splice-$VERSION-windows-x64-setup.exe"
    "splice-video-editor_${VERSION}_amd64.deb"
    "splice-video-editor-$VERSION-linux-x64.tar.xz"
    "splice-$VERSION-ffmpeg-source-linux.tar.gz"
    "splice-$VERSION-ffmpeg-source-windows.tar.gz"
    "splice-$VERSION-THIRD-PARTY-RUST.txt"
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
"$GH" release create "$TAG" -R "$REPO" --draft --verify-tag --title "Splice $VERSION" --notes-file "$notes" "${files[@]}" >/dev/null
id=$("$GH" release view "$TAG" -R "$REPO" --json databaseId,isDraft --jq 'select(.isDraft) | .databaseId')
[ -n "$id" ] || fail "the draft for $TAG was not found after making it; left for a person to check"
want=$(for f in "${expected[@]}"; do printf '%s\t%s\n' "$f" "$(stat -c %s "$ASSETS/$f")"; done | sort)
have=$("$GH" api "repos/$REPO/releases/$id" --jq '.assets[] | [.name, .size, .state] | @tsv' |
    awk -F'\t' '$3 == "uploaded" { print $1 "\t" $2 }' | sort)
if [ "$want" != "$have" ]; then
    echo "expected:"; echo "$want"; echo "draft:"; echo "$have"
    fail "the draft for $TAG (id $id) does not hold exactly the expected files; left as a draft"
fi

# 6. Published by the draft's id (not looked up by tag again), as a pre-release.
if [ "$prerelease" = true ]; then
    "$GH" api -X PATCH "repos/$REPO/releases/$id" -F draft=false -F prerelease=true -f make_latest=false >/dev/null
    echo "::notice::Published $TAG as a pre-release (release $id)."
else
    echo "::notice::$TAG is a draft (release $id): publishing it stays a person's decision."
fi
