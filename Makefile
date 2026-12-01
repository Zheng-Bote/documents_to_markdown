# ==============================================================================
# Makefile for documents_to_md
# Cross-platform extensible build system (macOS & Linux)
# ==============================================================================

APP_NAME        := documents_to_md
BUNDLE_NAME     := DocumentsToMd
BUNDLE_ID       := com.zhengbote.documents-to-md
VERSION         := $(shell awk -F'"' '/^version[[:space:]]*=/ {print $$2; exit}' Cargo.toml)

CARGO           ?= cargo
CARGO_FLAGS     ?= --release
TARGET_DIR      ?= target
RELEASE_BIN     := $(TARGET_DIR)/release/$(APP_NAME)
DIST_DIR        ?= dist

# User-space installation directories (customizable via PREFIX or INSTALL_BIN_DIR)
PREFIX          ?= $(HOME)/.local
INSTALL_BIN_DIR ?= $(PREFIX)/bin
INSTALL_APP_DIR ?= $(HOME)/Applications
INSTALL_SHARE   ?= $(PREFIX)/share

# Detect Host OS & Architecture
UNAME_S         := $(shell uname -s)
UNAME_M         := $(shell uname -m)

ifeq ($(UNAME_S),Darwin)
    OS          := macos
    APP_BUNDLE  := $(DIST_DIR)/$(BUNDLE_NAME).app
    APP_CONTENTS:= $(APP_BUNDLE)/Contents
    APP_MACOS   := $(APP_CONTENTS)/MacOS
    APP_RES     := $(APP_CONTENTS)/Resources
    DMG_NAME    := $(BUNDLE_NAME)-v$(VERSION)-macos-$(UNAME_M).dmg
    DMG_PATH    := $(DIST_DIR)/$(DMG_NAME)
else ifeq ($(UNAME_S),Linux)
    OS          := linux
    LINUX_DIST  := $(DIST_DIR)/$(APP_NAME)-$(VERSION)-linux-$(UNAME_M)
else
    OS          := unknown
endif

.PHONY: all build app macos-app macos-dmg linux-package install uninstall test clean distclean help info

# Default target depending on host OS
ifeq ($(OS),macos)
all: build macos-app
else ifeq ($(OS),linux)
all: build linux-package
else
all: build
endif

## Build the optimized Rust release binary
build:
	@echo "==> Building $(APP_NAME) v$(VERSION) ($(OS)/$(UNAME_M)) in release mode..."
	$(CARGO) build $(CARGO_FLAGS)
	@echo "==> Release binary ready: $(RELEASE_BIN)"

## Alias to build platform-specific application bundle / package
app:
ifeq ($(OS),macos)
	@$(MAKE) macos-app
else ifeq ($(OS),linux)
	@$(MAKE) linux-package
else
	@echo "Error: Unsupported OS '$(UNAME_S)' for app target." && exit 1
endif

# ==============================================================================
# macOS Targets (.app Bundle with Finder / Drag & Drop & Double-Click support)
# ==============================================================================

## Build executable macOS Application Bundle (dist/DocumentsToMd.app)
macos-app: build
	@echo "==> Creating macOS application bundle: $(APP_BUNDLE)..."
	@mkdir -p "$(APP_MACOS)" "$(APP_RES)/templates"
	@cp "$(RELEASE_BIN)" "$(APP_MACOS)/$(APP_NAME)-bin"
	@chmod +x "$(APP_MACOS)/$(APP_NAME)-bin"
	@cp templates/entity.md "$(APP_RES)/templates/entity.md" 2>/dev/null || true
	@printf '%s\n' \
		'#!/usr/bin/env bash' \
		'set -euo pipefail' \
		'DIR="$$(cd "$$(dirname "$${BASH_SOURCE[0]}")" && pwd)"' \
		'BIN="$$DIR/$(APP_NAME)-bin"' \
		'export PATH="/opt/homebrew/bin:/usr/local/bin:$$PATH"' \
		'' \
		'# If files/folders are passed as arguments (e.g. CLI or drag-and-drop), convert them directly' \
		'if [ "$$#" -gt 0 ]; then' \
		'    exec "$$BIN" "$$@"' \
		'fi' \
		'' \
		'# If double-clicked in Finder without arguments, ask user to select a folder or file via macOS dialog' \
		'if command -v osascript >/dev/null 2>&1; then' \
		'    CHOICE=$$(osascript -e '\''display dialog "Convert documents to Markdown with $(APP_NAME) v$(VERSION):" buttons {"Cancel", "Hardware Info", "Select Folder / File"} default button "Select Folder / File" with title "$(BUNDLE_NAME)"'\'' 2>/dev/null || true)' \
		'    if [[ "$$CHOICE" == *"Hardware Info"* ]]; then' \
		'        INFO=$$("$$BIN" --hw-info 2>&1)' \
		'        osascript -e "display dialog \"$$INFO\" buttons {\"OK\"} default button \"OK\" with title \"$(BUNDLE_NAME) - Hardware Info\"" >/dev/null 2>&1 || true' \
		'        exit 0' \
		'    elif [[ "$$CHOICE" == *"Select Folder / File"* ]]; then' \
		'        TARGET_PATH=$$(osascript -e '\''POSIX path of (choose folder with prompt "Select a folder to convert documents to Markdown:")'\'' 2>/dev/null || true)' \
		'        if [ -n "$$TARGET_PATH" ]; then' \
		'            OUT=$$("$$BIN" "$$TARGET_PATH" --skip-existing 2>&1 || true)' \
		'            osascript -e "display notification \"Conversion finished\" with title \"$(BUNDLE_NAME)\"" >/dev/null 2>&1 || true' \
		'            osascript -e "display dialog \"$$OUT\" buttons {\"OK\"} default button \"OK\" with title \"$(BUNDLE_NAME) - Result\"" >/dev/null 2>&1 || true' \
		'        fi' \
		'        exit 0' \
		'    fi' \
		'fi' \
		> "$(APP_MACOS)/$(BUNDLE_NAME)"
	@chmod +x "$(APP_MACOS)/$(BUNDLE_NAME)"
	@printf '%s\n' \
		'<?xml version="1.0" encoding="UTF-8"?>' \
		'<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
		'<plist version="1.0">' \
		'<dict>' \
		'    <key>CFBundleName</key>' \
		'    <string>$(BUNDLE_NAME)</string>' \
		'    <key>CFBundleDisplayName</key>' \
		'    <string>Documents to Markdown</string>' \
		'    <key>CFBundleIdentifier</key>' \
		'    <string>$(BUNDLE_ID)</string>' \
		'    <key>CFBundleVersion</key>' \
		'    <string>$(VERSION)</string>' \
		'    <key>CFBundleShortVersionString</key>' \
		'    <string>$(VERSION)</string>' \
		'    <key>CFBundlePackageType</key>' \
		'    <string>APPL</string>' \
		'    <key>CFBundleExecutable</key>' \
		'    <string>$(BUNDLE_NAME)</string>' \
		'    <key>LSMinimumSystemVersion</key>' \
		'    <string>12.0</string>' \
		'    <key>NSHighResolutionCapable</key>' \
		'    <true/>' \
		'</dict>' \
		'</plist>' \
		> "$(APP_CONTENTS)/Info.plist"
	@if command -v codesign >/dev/null 2>&1; then \
		codesign --force --deep --sign - "$(APP_BUNDLE)" >/dev/null 2>&1 || true; \
	fi
	@echo "==> macOS App Bundle created at: $(APP_BUNDLE)"
	@echo "    - Run via Finder (double-click)"
	@echo "    - Or CLI: $(APP_MACOS)/$(APP_NAME)-bin --help"

## Build macOS drag-and-drop disk image (dist/DocumentsToMd-v<VERSION>-macos-<ARCH>.dmg)
macos-dmg: macos-app
	@echo "==> Creating macOS DMG: $(DMG_PATH)..."
	@rm -rf "$(DIST_DIR)/dmg-staging" "$(DMG_PATH)"
	@mkdir -p "$(DIST_DIR)/dmg-staging"
	@cp -R "$(APP_BUNDLE)" "$(DIST_DIR)/dmg-staging/"
	@ln -s /Applications "$(DIST_DIR)/dmg-staging/Applications"
	@cp templates/entity.md "$(DIST_DIR)/dmg-staging/entity.md" 2>/dev/null || true
	@if diskutil image create from --help >/dev/null 2>&1; then \
		diskutil image create from --volumeName "$(BUNDLE_NAME) v$(VERSION)" --format UDZO "$(DIST_DIR)/dmg-staging" "$(DMG_PATH)"; \
	else \
		hdiutil create -volname "$(BUNDLE_NAME) v$(VERSION)" -srcfolder "$(DIST_DIR)/dmg-staging" -ov -format UDZO "$(DMG_PATH)"; \
	fi
	@rm -rf "$(DIST_DIR)/dmg-staging"
	@echo "==> macOS DMG created at: $(DMG_PATH)"

# ==============================================================================
# Linux Targets (Extensible skeleton for Linux binary / Desktop / AppDir bundle)
# ==============================================================================

## Build Linux distribution bundle (extensible for AppImage / .deb / .rpm)
linux-package: build
	@echo "==> Creating Linux distribution package in $(LINUX_DIST)..."
	@mkdir -p "$(LINUX_DIST)/bin" "$(LINUX_DIST)/share/applications" "$(LINUX_DIST)/share/doc/$(APP_NAME)"
	@cp "$(RELEASE_BIN)" "$(LINUX_DIST)/bin/$(APP_NAME)"
	@chmod +x "$(LINUX_DIST)/bin/$(APP_NAME)"
	@cp README.md README_de.md CHANGELOG.md NOTICE "$(LINUX_DIST)/share/doc/$(APP_NAME)/" 2>/dev/null || true
	@mkdir -p "$(LINUX_DIST)/share/doc/$(APP_NAME)/templates"
	@cp templates/entity.md "$(LINUX_DIST)/share/doc/$(APP_NAME)/templates/" 2>/dev/null || true
	@printf '%s\n' \
		'[Desktop Entry]' \
		'Type=Application' \
		'Name=Documents to Markdown' \
		'Comment=Convert documents (DOCX, ODT, XLSX, PPTX, EPUB, PDF + PP-OCRv6) to Markdown' \
		'Exec=$(APP_NAME) %F' \
		'Terminal=true' \
		'Categories=Utility;Office;ConsoleOnly;' \
		> "$(LINUX_DIST)/share/applications/$(APP_NAME).desktop"
	@echo "==> Linux package created at: $(LINUX_DIST)"

# ==============================================================================
# User-Space Installation Targets (macOS & Linux without sudo)
# ==============================================================================

## Install binary and application bundle into user space (~/.local/bin & ~/Applications)
install: all
	@echo "==> Installing $(APP_NAME) v$(VERSION) into user space..."
	@mkdir -p "$(INSTALL_BIN_DIR)"
	@cp "$(RELEASE_BIN)" "$(INSTALL_BIN_DIR)/$(APP_NAME)"
	@chmod +x "$(INSTALL_BIN_DIR)/$(APP_NAME)"
	@echo "    - Installed CLI binary: $(INSTALL_BIN_DIR)/$(APP_NAME)"
ifeq ($(OS),macos)
	@mkdir -p "$(INSTALL_APP_DIR)"
	@rm -rf "$(INSTALL_APP_DIR)/$(BUNDLE_NAME).app"
	@cp -R "$(APP_BUNDLE)" "$(INSTALL_APP_DIR)/$(BUNDLE_NAME).app"
	@echo "    - Installed macOS App:  $(INSTALL_APP_DIR)/$(BUNDLE_NAME).app"
else ifeq ($(OS),linux)
	@mkdir -p "$(INSTALL_SHARE)/applications" "$(INSTALL_SHARE)/doc/$(APP_NAME)"
	@cp "$(LINUX_DIST)/share/applications/$(APP_NAME).desktop" "$(INSTALL_SHARE)/applications/$(APP_NAME).desktop"
	@sed -i "s|^Exec=.*|Exec=$(INSTALL_BIN_DIR)/$(APP_NAME) %F|" "$(INSTALL_SHARE)/applications/$(APP_NAME).desktop" 2>/dev/null || true
	@cp -R "$(LINUX_DIST)/share/doc/$(APP_NAME)/"* "$(INSTALL_SHARE)/doc/$(APP_NAME)/" 2>/dev/null || true
	@echo "    - Installed Desktop Entry: $(INSTALL_SHARE)/applications/$(APP_NAME).desktop"
endif
	@case ":$$PATH:" in \
		*":$(INSTALL_BIN_DIR):"*) ;; \
		*) echo "    [Tip] Ensure $(INSTALL_BIN_DIR) is in your PATH: export PATH=\"$(INSTALL_BIN_DIR):\$$PATH\"" ;; \
	esac
	@echo "==> User-space installation complete."

## Remove user-space installation
uninstall:
	@echo "==> Uninstalling $(APP_NAME) from user space..."
	@rm -f "$(INSTALL_BIN_DIR)/$(APP_NAME)"
ifeq ($(OS),macos)
	@rm -rf "$(INSTALL_APP_DIR)/$(BUNDLE_NAME).app"
else ifeq ($(OS),linux)
	@rm -f "$(INSTALL_SHARE)/applications/$(APP_NAME).desktop"
	@rm -rf "$(INSTALL_SHARE)/doc/$(APP_NAME)"
endif
	@echo "==> Uninstallation complete."

# ==============================================================================
# Quality, Info & Cleanup Targets
# ==============================================================================

## Run unit test suite
test:
	$(CARGO) test

## Display build environment info
info:
	@echo "App Name:        $(APP_NAME)"
	@echo "Version:         $(VERSION)"
	@echo "Detected OS:     $(OS) ($(UNAME_S) / $(UNAME_M))"
	@echo "Release Bin:     $(RELEASE_BIN)"
	@echo "Dist Dir:        $(DIST_DIR)"
	@echo "Install Bin Dir: $(INSTALL_BIN_DIR)"
ifeq ($(OS),macos)
	@echo "Install App Dir: $(INSTALL_APP_DIR)"
else ifeq ($(OS),linux)
	@echo "Install Share:   $(INSTALL_SHARE)"
endif

## Remove distribution artifacts (dist/)
clean:
	@echo "==> Cleaning $(DIST_DIR)..."
	@rm -rf "$(DIST_DIR)"

## Remove both distribution artifacts and Cargo target/ cache
distclean: clean
	$(CARGO) clean

## Show available Makefile targets
help:
	@echo "Usage: make [target]"
	@echo ""
	@echo "Targets:"
	@echo "  all            Build release binary and OS-native app bundle (default)"
	@echo "  build          Run 'cargo build --release'"
	@echo "  app            Build OS-native application bundle (macOS .app or Linux package)"
	@echo "  macos-app      Create executable macOS app bundle ($(DIST_DIR)/$(BUNDLE_NAME).app)"
	@echo "  macos-dmg      Create macOS drag-and-drop disk image ($(DIST_DIR)/$(BUNDLE_NAME)-v$(VERSION)-macos-$(UNAME_M).dmg)"
	@echo "  linux-package  Create Linux distribution directory with .desktop entry"
	@echo "  install        Install CLI binary & App into user space ($(INSTALL_BIN_DIR) & $(INSTALL_APP_DIR))"
	@echo "  uninstall      Remove installed CLI binary & App from user space"
	@echo "  test           Run cargo unit tests"
	@echo "  info           Show detected OS, architecture, and build/install paths"
	@echo "  clean          Remove $(DIST_DIR)/ directory"
	@echo "  distclean      Remove $(DIST_DIR)/ and cargo target/ directory"
	@echo "  help           Show this help message"
