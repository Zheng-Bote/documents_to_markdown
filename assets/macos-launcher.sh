#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_NAME="@APP_NAME@"
BUNDLE_NAME="@BUNDLE_NAME@"
VERSION="@VERSION@"
BIN="$DIR/${APP_NAME}-bin"

export PATH="/opt/homebrew/bin:/usr/local/bin:$PATH"

# Filter out legacy macOS LaunchServices process serial number flag (-psn_*)
ARGS=()
for arg in "$@"; do
    case "$arg" in
        -psn_*) ;;
        *) ARGS+=("$arg") ;;
    esac
done

# If files/folders or CLI flags are passed as arguments (CLI or drag-and-drop), forward directly
if [ "${#ARGS[@]}" -gt 0 ]; then
    exec "$BIN" "${ARGS[@]}"
fi

if ! command -v osascript >/dev/null 2>&1; then
    exec "$BIN" --help
fi

show_dialog_text() {
    local title="$1"
    local body="$2"
    osascript \
        -e 'on run argv' \
        -e 'display dialog (item 2 of argv) buttons {"OK"} default button "OK" with title (item 1 of argv)' \
        -e 'end run' \
        -- "$title" "$body" >/dev/null 2>&1 || true
}

# 1. Main menu: Hardware Info vs. Convert
MAIN_CHOICE="$(osascript \
    -e "button returned of (display dialog \"Convert documents to Markdown with ${APP_NAME} v${VERSION}:\" buttons {\"Cancel\", \"Hardware Info\", \"Convert...\"} default button \"Convert...\" cancel button \"Cancel\" with title \"${BUNDLE_NAME}\")" \
    2>/dev/null || true)"

if [ -z "$MAIN_CHOICE" ] || [ "$MAIN_CHOICE" = "Cancel" ]; then
    exit 0
fi

if [ "$MAIN_CHOICE" = "Hardware Info" ]; then
    INFO="$("$BIN" --hw-info 2>&1 || true)"
    show_dialog_text "${BUNDLE_NAME} - Hardware Info" "$INFO"
    exit 0
fi

# 2. Target kind: Folder vs. Single File
TARGET_KIND="$(osascript \
    -e "button returned of (display dialog \"Select what you would like to convert to Markdown:\" buttons {\"Cancel\", \"Single File\", \"Folder\"} default button \"Folder\" cancel button \"Cancel\" with title \"${BUNDLE_NAME}\")" \
    2>/dev/null || true)"

if [ -z "$TARGET_KIND" ] || [ "$TARGET_KIND" = "Cancel" ]; then
    exit 0
fi

if [ "$TARGET_KIND" = "Single File" ]; then
    TARGET_PATH="$(osascript \
        -e 'POSIX path of (choose file with prompt "Select a document to convert to Markdown:")' \
        2>/dev/null || true)"
else
    TARGET_PATH="$(osascript \
        -e 'POSIX path of (choose folder with prompt "Select a folder to convert documents to Markdown:")' \
        2>/dev/null || true)"
fi

if [ -z "$TARGET_PATH" ]; then
    exit 0
fi

# 3. Conversion mode: Skip Existing vs. Preserve Frontmatter
MODE_CHOICE="$(osascript \
    -e "button returned of (display dialog \"How should existing .md files be handled?\" & return & return & \"• Skip Existing: convert only new files (--skip-existing)\" & return & \"• Preserve Frontmatter: update body while keeping curated YAML frontmatter (--preserve-frontmatter)\" buttons {\"Cancel\", \"Preserve Frontmatter\", \"Skip Existing\"} default button \"Skip Existing\" cancel button \"Cancel\" with title \"${BUNDLE_NAME}\")" \
    2>/dev/null || true)"

if [ -z "$MODE_CHOICE" ] || [ "$MODE_CHOICE" = "Cancel" ]; then
    exit 0
fi

CMD_ARGS=("$TARGET_PATH")
if [ "$MODE_CHOICE" = "Preserve Frontmatter" ]; then
    CMD_ARGS+=("--preserve-frontmatter")
else
    CMD_ARGS+=("--skip-existing")
fi

# 4. For folders: offer recursive subfolder scanning (-r)
if [ "$TARGET_KIND" = "Folder" ]; then
    REC_CHOICE="$(osascript \
        -e "button returned of (display dialog \"Include subfolders recursively (-r)?\" buttons {\"Cancel\", \"Top Folder Only\", \"Include Subfolders\"} default button \"Include Subfolders\" cancel button \"Cancel\" with title \"${BUNDLE_NAME}\")" \
        2>/dev/null || true)"

    if [ -z "$REC_CHOICE" ] || [ "$REC_CHOICE" = "Cancel" ]; then
        exit 0
    fi

    if [ "$REC_CHOICE" = "Include Subfolders" ]; then
        CMD_ARGS+=("-r")
    fi
fi

# 5. Execute conversion and present result safely
OUT="$("$BIN" "${CMD_ARGS[@]}" 2>&1 || true)"
osascript \
    -e 'on run argv' \
    -e 'display notification "Conversion finished" with title (item 1 of argv)' \
    -e 'end run' \
    -- "$BUNDLE_NAME" >/dev/null 2>&1 || true
show_dialog_text "${BUNDLE_NAME} - Result" "$OUT"
