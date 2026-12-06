#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

if ! command -v structurizr >/dev/null 2>&1; then
    echo "Fehler: structurizr ist nicht installiert." >&2
    echo "Installation z. B. mit: brew install structurizr" >&2
    exit 1
fi

structurizr validate -w workspace.dsl
structurizr export -w workspace.dsl -f svg -o .
