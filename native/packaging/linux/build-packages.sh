#!/usr/bin/env bash
# Builds the Linux packages from a staged tree (packaging/stage.py --platform linux):
#
#   splice-video-editor_<version>_amd64.deb        installs to /usr/lib/splice-video-editor
#   splice-video-editor-<version>-linux-x64.tar.xz  portable: run splice-app from the folder
#
#   native/packaging/linux/build-packages.sh STAGE_DIR OUT_DIR [VERSION]
#
# The .deb's Depends come from the programs themselves: every DT_NEEDED library must be one of
# the private FFmpeg libraries in lib/ or have an entry in NEEDED below (an unknown one fails the
# build), the libc6 version is the newest GLIBC symbol version any file uses, and the libraries
# winit, wgpu and the sound device open at run time (dlopen, invisible to DT_NEEDED) are listed
# in DLOPENED.
set -euo pipefail
stage=$(cd "$1" && pwd)
out=$2
here=$(cd "$(dirname "$0")" && pwd)
version=${3:-$(python3 "$here/../version.py")}
name=splice-video-editor
id=io.github.awtprod.Splice
mkdir -p "$out"
out=$(cd "$out" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

declare -A NEEDED=(
    [libc.so.6]=libc6 [libm.so.6]=libc6 [libpthread.so.0]=libc6 [libdl.so.2]=libc6 [librt.so.1]=libc6
    [ld-linux-x86-64.so.2]=libc6 [libgcc_s.so.1]=libgcc-s1 [libstdc++.so.6]=libstdc++6
    [libasound.so.2]='libasound2t64 | libasound2'
    ['libva.so.2']='libva2 (>= 2.9)' ['libva-drm.so.2']=libva-drm2 ['libdrm.so.2']=libdrm2
)
# Opened at run time: the Vulkan loader (wgpu), X11 and Wayland client libraries and xkbcommon
# (winit), so they are not in DT_NEEDED.
DLOPENED=(libvulkan1 libxkbcommon0 libxkbcommon-x11-0 libx11-6 libx11-xcb1 libxcb1 libxcursor1 libxi6
    libxrandr2 libwayland-client0 libwayland-cursor0)

elves=()
while IFS= read -r -d '' f; do
    if head -c4 "$f" | grep -q $'\x7fELF'; then elves+=("$f"); fi
done < <(find "$stage" -maxdepth 2 -type f -print0)
[ ${#elves[@]} -gt 0 ] || { echo "build-packages: no programs in $stage" >&2; exit 1; }

declare -A deps=()
private=$(cd "$stage/lib" && ls)
for f in "${elves[@]}"; do
    for so in $(objdump -p "$f" | awk '$1 == "NEEDED" {print $2}'); do
        if grep -qxF "$so" <<<"$private"; then continue; fi
        pkg=${NEEDED[$so]:-}
        if [ -z "$pkg" ]; then
            echo "build-packages: ${f#"$stage"/} needs $so, which has no package in NEEDED" >&2
            exit 1
        fi
        deps[$pkg]=1
    done
done
glibc=$(for f in "${elves[@]}"; do objdump -T "$f"; done | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
unset 'deps[libc6]'
depends=$(printf '%s\n' "${!deps[@]}" | sort | sed '/^$/d' | { printf 'libc6 (>= %s)' "$glibc"; while IFS= read -r p; do printf ', %s' "$p"; done; })
for pkg in "${DLOPENED[@]}"; do depends+=", $pkg"; done
echo "build-packages: Depends: $depends"

# Shared desktop files (the .deb's /usr/share and the tarball's share/).
share=$work/share
install -Dm644 "$here/$id.desktop" "$share/applications/$id.desktop"
install -Dm644 "$here/$id.xml" "$share/mime/packages/$id.xml"
for s in 16 24 32 48 64 128 256 512; do
    install -Dm644 "$here/../icons/splice-$s.png" "$share/icons/hicolor/${s}x${s}/apps/$id.png"
done
install -Dm644 "$here/../icons/splice.svg" "$share/icons/hicolor/scalable/apps/$id.svg"

normalise() { # TREE PROGRAM_DIR: directories, programs and scripts 755, everything else 644
    find "$1" -type d -exec chmod 755 {} +
    find "$1" -type f -exec chmod 644 {} +
    for f in "${elves[@]}"; do
        rel=${f#"$stage"/}
        case $rel in lib/*) ;; *) chmod 755 "$2/$rel" ;; esac
    done
    find "$1" -name '*.sh' -exec chmod 755 {} +
}

# .deb
root=$work/deb
mkdir -p "$root/usr/lib/$name" "$root/usr/bin" "$root/usr/share/doc/$name" "$root/DEBIAN"
cp -a "$stage/." "$root/usr/lib/$name/"
cp -a "$share/." "$root/usr/share/"
for f in "${elves[@]}"; do
    rel=${f#"$stage"/}
    case $rel in lib/*) ;; *) ln -s "../lib/$name/$rel" "$root/usr/bin/$rel" ;; esac
done
ln -s "../../../lib/$name/licenses" "$root/usr/share/doc/$name/licenses"
cat > "$root/usr/share/doc/$name/copyright" <<EOF
Splice $version

Splice's own code is licensed under the Apache License, Version 2.0: licenses/SPLICE-LICENSE.txt
(also /usr/share/common-licenses/Apache-2.0).
The third-party components' licences and notices (Rust crates, FFmpeg under LGPL 2.1 or later
with its full source, fonts) are in /usr/lib/$name/licenses, linked here as licenses/.
EOF
normalise "$root" "$root/usr/lib/$name"
installed=$(du -sk --apparent-size "$root/usr" | cut -f1)
# Debian sorts a pre-release before its release only with "~" (0.2.0~alpha.1 < 0.2.0); the file
# names keep the workspace version.
deb_version=${version/-/\~}
cat > "$root/DEBIAN/control" <<EOF
Package: $name
Version: $deb_version
Architecture: amd64
Section: video
Priority: optional
Maintainer: Splice maintainers <3433736+awtprod@users.noreply.github.com>
Homepage: https://github.com/awtprod/splice-video-editor
Installed-Size: $installed
Depends: $depends
Recommends: mesa-vulkan-drivers | vulkan-icd, pipewire-alsa | libasound2-plugins
Description: Splice video editor (native)
 A video editor with docked bins, source and program monitors, a timeline and an inspector,
 drawn on the GPU through Vulkan, with the command-line tools to render, export and convert
 projects. FFmpeg's LGPL libraries are bundled privately under /usr/lib/$name/lib.
EOF
chmod 644 "$root/DEBIAN/control"
deb="$out/${name}_${version}_amd64.deb"
dpkg-deb --root-owner-group -Zxz --build "$root" "$deb" >/dev/null
echo "build-packages: $deb"

# Portable tarball
top=$name-$version
tree=$work/tar/$top
mkdir -p "$tree"
cp -a "$stage/." "$tree/"
cp -a "$share" "$tree/share"
install -m755 "$here/desktop-integration.sh" "$tree/desktop-integration.sh"
normalise "$tree" "$tree"
tarball="$out/$name-$version-linux-x64.tar.xz"
tar --sort=name --owner=0 --group=0 --numeric-owner -C "$work/tar" -cJf "$tarball" "$top"
echo "build-packages: $tarball"
