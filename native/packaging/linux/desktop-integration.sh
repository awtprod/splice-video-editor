#!/usr/bin/env bash
# The portable tarball's menu entry, icon and .splice file type for the current user
# (~/.local/share), pointing at this folder's splice-app. The .deb installs them system-wide.
#
#   ./desktop-integration.sh install | uninstall
#
# The folder may have any name: the Exec line quotes and escapes the path as the Desktop Entry
# Specification requires, and install reads the written entry back to check that it names
# this splice-app.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
id=io.github.awtprod.Splice
entry=$data/applications/$id.desktop

# One Exec argument: inside double quotes, \ " ` $ take a backslash; % is doubled (field codes);
# then the value's own string escaping doubles every backslash.
exec_arg() {
    local s=$1
    s=${s//\\/\\\\}
    s=${s//\"/\\\"}
    s=${s//\`/\\\`}
    s=${s//\$/\\\$}
    s=${s//%/%%}
    s="\"$s\""
    printf '%s' "${s//\\/\\\\}"
}

# The first argument of an Exec value, undoing exec_arg (the spec's rules for a quoted argument).
first_arg() {
    local v=$1 out="" i c
    # String level: \\ \s \n \t \r.
    local u="" n=${#v}
    for ((i = 0; i < n; i++)); do
        c=${v:i:1}
        if [ "$c" = '\' ] && [ $((i + 1)) -lt "$n" ]; then
            i=$((i + 1))
            case ${v:i:1} in s) u+=' ' ;; n) u+=$'\n' ;; t) u+=$'\t' ;; r) u+=$'\r' ;; *) u+=${v:i:1} ;; esac
        else
            u+=$c
        fi
    done
    [ "${u:0:1}" = '"' ] || { printf '%s' "${u%% *}"; return; }
    n=${#u}
    for ((i = 1; i < n; i++)); do
        c=${u:i:1}
        if [ "$c" = '\' ]; then
            i=$((i + 1)); out+=${u:i:1}
        elif [ "$c" = '"' ]; then
            break
        elif [ "$c" = '%' ] && [ "${u:i+1:1}" = '%' ]; then
            i=$((i + 1)); out+='%'
        else
            out+=$c
        fi
    done
    printf '%s' "$out"
}

case ${1:-} in
install)
    case $here in *$'\n'* | *$'\r'*) echo "desktop-integration: the folder name has a line break" >&2; exit 1 ;; esac
    mkdir -p "$data/applications" "$data/mime/packages"
    exec_value="$(exec_arg "$here/splice-app") %f"
    while IFS= read -r line; do
        case $line in
        Exec=*) printf 'Exec=%s\n' "$exec_value" ;;
        *) printf '%s\n' "$line" ;;
        esac
    done < "$here/share/applications/$id.desktop" > "$entry.tmp"
    mv "$entry.tmp" "$entry"
    cp "$here/share/mime/packages/$id.xml" "$data/mime/packages/"
    (cd "$here/share/icons" && find hicolor -type f) | while IFS= read -r f; do
        mkdir -p "$data/icons/$(dirname "$f")"
        cp "$here/share/icons/$f" "$data/icons/$f"
    done
    # Read back what was written: its Exec must name this splice-app, and it must run.
    written=$(sed -n 's/^Exec=//p' "$entry")
    launcher=$(first_arg "$written")
    if [ "$launcher" != "$here/splice-app" ] || [ ! -x "$launcher" ]; then
        echo "desktop-integration: the menu entry would run '$launcher', not $here/splice-app" >&2
        exit 1
    fi
    "$launcher" --version > /dev/null
    if command -v desktop-file-validate > /dev/null; then desktop-file-validate "$entry"; fi
    echo "desktop-integration: menu entry runs $launcher"
    ;;
uninstall)
    rm -f "$entry" "$data/mime/packages/$id.xml"
    find "$data/icons/hicolor" -name "$id.*" -delete 2> /dev/null || true
    ;;
*)
    echo "usage: $0 install|uninstall" >&2
    exit 2
    ;;
esac
if command -v update-mime-database > /dev/null; then update-mime-database "$data/mime" || true; fi
if command -v update-desktop-database > /dev/null; then update-desktop-database "$data/applications" || true; fi
echo "desktop-integration: $1 done (settings and projects are not touched)"
