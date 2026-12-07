#!/usr/bin/env bash
# The portable tarball's menu entry, icon and .splice file type for the current user
# (~/.local/share), pointing at this folder's splice-app. The .deb installs them system-wide.
#
#   ./desktop-integration.sh install | uninstall
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
id=io.github.awtprod.Splice
case ${1:-} in
install)
    mkdir -p "$data/applications" "$data/mime/packages"
    sed "s|^Exec=splice-app |Exec=\"$here/splice-app\" |" "$here/share/applications/$id.desktop" > "$data/applications/$id.desktop"
    cp "$here/share/mime/packages/$id.xml" "$data/mime/packages/"
    (cd "$here/share/icons" && find hicolor -type f) | while read -r f; do
        mkdir -p "$data/icons/$(dirname "$f")"; cp "$here/share/icons/$f" "$data/icons/$f"
    done
    ;;
uninstall)
    rm -f "$data/applications/$id.desktop" "$data/mime/packages/$id.xml"
    find "$data/icons/hicolor" -name "$id.*" -delete 2>/dev/null || true
    ;;
*) echo "usage: $0 install|uninstall" >&2; exit 2 ;;
esac
command -v update-mime-database >/dev/null && update-mime-database "$data/mime" || true
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true
echo "desktop-integration: $1 done (settings and projects are not touched)"
