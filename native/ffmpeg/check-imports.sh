#!/usr/bin/env bash
set -euo pipefail
sdk=$1
dump=$(command -v llvm-objdump || command -v objdump)
imports=$("$dump" -p "$sdk"/bin/*.dll | awk '/DLL Name:/ {print tolower($3)}' | tr -d '\r' | sort -u)
test -n "$imports"
while read -r dll; do
    case "$dll" in
        api-ms-win-*.dll|kernel32.dll|ole32.dll|user32.dll|bcrypt.dll) continue ;;
    esac
    [[ -f "$sdk/bin/$dll" ]] || { echo "Unpackaged Windows import: $dll" >&2; exit 1; }
done <<< "$imports"
printf '%s\n' "$imports"
