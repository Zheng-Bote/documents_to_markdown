#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

if ! command -v d2 >/dev/null 2>&1; then
    echo "Fehler: d2 ist nicht installiert (https://d2lang.com)." >&2
    exit 1
fi

for source in *.d2; do
    target="${source%.d2}.svg"
    echo "Rendering ${source} -> ${target}"
    d2 --layout=tala "${source}" "${target}"
done
