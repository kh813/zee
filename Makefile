.PHONY: all default local tui cli gui test check install package sweep clean help

SHELL := /bin/bash

# Detect OS and Architecture
UNAME_S := $(shell uname -s 2>/dev/null || echo Windows_NT)
UNAME_M := $(shell uname -m 2>/dev/null || echo x86_64)

ifeq ($(UNAME_S),Darwin)
    OS_TYPE := macos
    EXE_EXT :=
    GUI_TARGET := macos-gui
    ZEE_GUI_BIN := Zee.app
    ZEE_TUI_BIN := zee
else ifeq ($(findstring MINGW,$(UNAME_S)),MINGW)
    OS_TYPE := windows
    EXE_EXT := .exe
    GUI_TARGET := windows-gui
    ZEE_GUI_BIN := Zee.exe
    ZEE_TUI_BIN := zee.exe
else ifeq ($(findstring MSYS,$(UNAME_S)),MSYS)
    OS_TYPE := windows
    EXE_EXT := .exe
    GUI_TARGET := windows-gui
    ZEE_GUI_BIN := Zee.exe
    ZEE_TUI_BIN := zee.exe
else ifeq ($(UNAME_S),Windows_NT)
    OS_TYPE := windows
    EXE_EXT := .exe
    GUI_TARGET := windows-gui
    ZEE_GUI_BIN := Zee.exe
    ZEE_TUI_BIN := zee.exe
else
    OS_TYPE := linux
    EXE_EXT :=
    GUI_TARGET := linux-gui
    ZEE_GUI_BIN := Zee
    ZEE_TUI_BIN := zee
endif

DIST_DIR := dist

# Automatic target/ cleanup settings (override via `make SWEEP=0`, `SWEEP_DAYS=7`, etc.)
SWEEP ?= 1
SWEEP_DAYS ?= 14
SWEEP_INCR_DAYS ?= 7
SWEEP_MAXSIZE_GB ?= 15

# Run sweep at the end of standalone `tui`/`cli`/`gui` calls without duplicating when invoked via `local`
STANDALONE_SUBTARGET := $(if $(and $(MAKECMDGOALS),$(if $(filter local all default install package,$(MAKECMDGOALS)),,1)),1,)

define AUTO_SWEEP
	@if [ "$(SWEEP)" = "1" ] && [ -d target ]; then \
		$(MAKE) --no-print-directory sweep; \
	fi
endef

# Default: build for the current OS
default: local

ifeq ($(OS_TYPE),windows)
local: gui
	$(AUTO_SWEEP)
	@echo ""
	@echo "==> Build complete for $(OS_TYPE) ($(UNAME_M)) in $(DIST_DIR)/"
else
local: tui gui
	$(AUTO_SWEEP)
	@echo ""
	@echo "==> Build complete for $(OS_TYPE) ($(UNAME_M)) in $(DIST_DIR)/"
endif

all: local

tui: cli
cli:
	@mkdir -p $(DIST_DIR)
	@echo "==> Building CLI ($(ZEE_TUI_BIN))..."
	cargo build --release -p zee-tui --bin zee $(CARGO_FLAGS)
	@if [ "$(OS_TYPE)" = "windows" ]; then \
		mkdir -p $(DIST_DIR)/cli; \
		rm -f $(DIST_DIR)/cli/$(ZEE_TUI_BIN); \
		cp target/release/zee.exe $(DIST_DIR)/cli/$(ZEE_TUI_BIN); \
		echo "Built $(DIST_DIR)/cli/$(ZEE_TUI_BIN)"; \
	else \
		rm -f $(DIST_DIR)/$(ZEE_TUI_BIN); \
		cp target/release/zee $(DIST_DIR)/$(ZEE_TUI_BIN); \
		chmod +x $(DIST_DIR)/$(ZEE_TUI_BIN); \
		if [ "$(OS_TYPE)" = "macos" ]; then \
			codesign --force --sign - $(DIST_DIR)/$(ZEE_TUI_BIN) 2>/dev/null || true; \
		fi; \
		echo "Built $(DIST_DIR)/$(ZEE_TUI_BIN)"; \
	fi
ifneq ($(STANDALONE_SUBTARGET),)
	$(AUTO_SWEEP)
endif

gui: $(GUI_TARGET)

macos-gui:
	@mkdir -p $(DIST_DIR)
	@echo "==> Building macOS GUI (Zee.app)..."
	cargo build --release -p zee-gui --bin zeeg $(CARGO_FLAGS)
	@rm -rf $(DIST_DIR)/Zee.app $(DIST_DIR)/led.app
	@mkdir -p $(DIST_DIR)/Zee.app/Contents/MacOS
	@mkdir -p $(DIST_DIR)/Zee.app/Contents/Resources
	@BIN_PATH=$$(find target -name zeeg -type f | grep release | head -n 1); \
	if [ -z "$$BIN_PATH" ]; then BIN_PATH="target/release/zeeg"; fi; \
	cp "$$BIN_PATH" $(DIST_DIR)/Zee.app/Contents/MacOS/Zee; \
	chmod +x $(DIST_DIR)/Zee.app/Contents/MacOS/Zee
	@if [ -f assets/icons/zee.icns ]; then cp assets/icons/zee.icns $(DIST_DIR)/Zee.app/Contents/Resources/zee.icns; fi
	@APP_VERSION=$$(sed -n 's/^version = "\([^"]*\)"/\1/p' crates/zee-gui/Cargo.toml | head -n 1); \
	if [ -z "$$APP_VERSION" ]; then APP_VERSION="0.0.0"; fi; \
	{ \
		echo '<?xml version="1.0" encoding="UTF-8"?>'; \
		echo '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">'; \
		echo '<plist version="1.0">'; \
		echo '<dict>'; \
		echo '    <key>CFBundleExecutable</key>'; \
		echo '    <string>Zee</string>'; \
		echo '    <key>CFBundleIdentifier</key>'; \
		echo '    <string>dev.hiroshi.zeeg</string>'; \
		echo '    <key>CFBundleName</key>'; \
		echo '    <string>Zee</string>'; \
		echo '    <key>CFBundleDisplayName</key>'; \
		echo '    <string>Zee</string>'; \
		echo '    <key>CFBundlePackageType</key>'; \
		echo '    <string>APPL</string>'; \
		echo '    <key>CFBundleShortVersionString</key>'; \
		echo "    <string>$${APP_VERSION}</string>"; \
		echo '    <key>CFBundleVersion</key>'; \
		echo "    <string>$${APP_VERSION}</string>"; \
		echo '    <key>CFBundleIconFile</key>'; \
		echo '    <string>zee.icns</string>'; \
		echo '    <key>NSHighResolutionCapable</key>'; \
		echo '    <true/>'; \
		echo '    <key>NSSupportsAutomaticGraphicsSwitching</key>'; \
		echo '    <true/>'; \
		echo '    <key>LSMultipleInstancesProhibited</key>'; \
		echo '    <true/>'; \
		echo '    <key>CFBundleDocumentTypes</key>'; \
		echo '    <array>'; \
		echo '        <dict>'; \
		echo '            <key>CFBundleTypeName</key>'; \
		echo '            <string>All Files</string>'; \
		echo '            <key>CFBundleTypeRole</key>'; \
		echo '            <string>Editor</string>'; \
		echo '            <key>LSItemContentTypes</key>'; \
		echo '            <array>'; \
		echo '                <string>public.data</string>'; \
		echo '                <string>public.content</string>'; \
		echo '                <string>public.plain-text</string>'; \
		echo '            </array>'; \
		echo '        </dict>'; \
		echo '    </array>'; \
		echo '    <key>LSMinimumSystemVersion</key>'; \
		echo '    <string>10.15.7</string>'; \
		echo '    <key>CFBundleLocalizations</key>'; \
		echo '    <array>'; \
		echo '        <string>en</string>'; \
		echo '        <string>ja</string>'; \
		echo '        <string>zh-CN</string>'; \
		echo '        <string>zh-TW</string>'; \
		echo '        <string>ko</string>'; \
		echo '        <string>es</string>'; \
		echo '        <string>fr</string>'; \
		echo '        <string>de</string>'; \
		echo '        <string>it</string>'; \
		echo '        <string>pt</string>'; \
		echo '        <string>ru</string>'; \
		echo '    </array>'; \
		echo '</dict>'; \
		echo '</plist>'; \
	} > $(DIST_DIR)/Zee.app/Contents/Info.plist
	@xattr -cr $(DIST_DIR)/Zee.app 2>/dev/null || true
	@codesign --force --deep --sign - $(DIST_DIR)/Zee.app 2>/dev/null || true
	@touch $(DIST_DIR)/Zee.app
	@echo "Built $(DIST_DIR)/Zee.app"
ifneq ($(STANDALONE_SUBTARGET),)
	$(AUTO_SWEEP)
endif

linux-gui:
	@mkdir -p $(DIST_DIR)
	@echo "==> Building Linux GUI (Zee)..."
	cargo build --release -p zee-gui --bin zeeg $(CARGO_FLAGS)
	@rm -f $(DIST_DIR)/Zee
	@cp target/release/zeeg $(DIST_DIR)/Zee
	@chmod +x $(DIST_DIR)/Zee
	@echo "Built $(DIST_DIR)/Zee"
ifneq ($(STANDALONE_SUBTARGET),)
	$(AUTO_SWEEP)
endif

windows-gui:
	@mkdir -p $(DIST_DIR)
	@echo "==> Building Windows GUI (Zee.exe)..."
	cargo build --release -p zee-gui --bin zeeg $(CARGO_FLAGS)
	@rm -f $(DIST_DIR)/Zee.exe
	@cp target/release/zeeg.exe $(DIST_DIR)/Zee.exe
	@echo "Built $(DIST_DIR)/Zee.exe"
ifneq ($(STANDALONE_SUBTARGET),)
	$(AUTO_SWEEP)
endif

test:
	@echo "==> Running workspace tests..."
	cargo test --workspace
	$(AUTO_SWEEP)

check:
	@echo "==> Checking workspace..."
	cargo check --workspace --all-targets
	$(AUTO_SWEEP)

install: local
	@echo "==> Installing binaries..."
	@INSTALL_DIR=$${HOME}/.local/bin; \
	mkdir -p $$INSTALL_DIR; \
	if [ "$(OS_TYPE)" != "windows" ] && [ -f $(DIST_DIR)/$(ZEE_TUI_BIN) ]; then \
		rm -f $$INSTALL_DIR/$(ZEE_TUI_BIN); \
		cp $(DIST_DIR)/$(ZEE_TUI_BIN) $$INSTALL_DIR/; \
		if [ "$(OS_TYPE)" = "macos" ]; then \
			xattr -cr $$INSTALL_DIR/$(ZEE_TUI_BIN) 2>/dev/null || true; \
			codesign --force --sign - $$INSTALL_DIR/$(ZEE_TUI_BIN) 2>/dev/null || true; \
		fi; \
		echo "Installed $(ZEE_TUI_BIN) to $$INSTALL_DIR/"; \
	fi; \
	if [ "$(OS_TYPE)" != "macos" ] && [ -f $(DIST_DIR)/$(ZEE_GUI_BIN) ]; then \
		rm -f $$INSTALL_DIR/$(ZEE_GUI_BIN); \
		cp $(DIST_DIR)/$(ZEE_GUI_BIN) $$INSTALL_DIR/; \
		echo "Installed $(ZEE_GUI_BIN) to $$INSTALL_DIR/"; \
	fi; \
	if [ "$(OS_TYPE)" = "linux" ]; then \
		mkdir -p $${HOME}/.local/share/applications; \
		if [ -f assets/Zee.desktop ]; then \
			cp assets/Zee.desktop $${HOME}/.local/share/applications/; \
			echo "Installed Zee.desktop to $${HOME}/.local/share/applications/"; \
		fi; \
		mkdir -p $${HOME}/.local/share/icons/hicolor/scalable/apps; \
		if [ -f assets/icons/zee.svg ]; then \
			cp assets/icons/zee.svg $${HOME}/.local/share/icons/hicolor/scalable/apps/zee.svg; \
			echo "Installed icon to $${HOME}/.local/share/icons/hicolor/scalable/apps/"; \
		fi; \
	fi; \
	if [ "$(OS_TYPE)" = "macos" ] && [ -d $(DIST_DIR)/Zee.app ]; then \
		mkdir -p $${HOME}/Applications; \
		rm -rf $${HOME}/Applications/Zee.app; \
		cp -r $(DIST_DIR)/Zee.app $${HOME}/Applications/; \
		xattr -cr $${HOME}/Applications/Zee.app 2>/dev/null || true; \
		codesign --force --deep --sign - $${HOME}/Applications/Zee.app 2>/dev/null || true; \
		echo "Installed Zee.app to $${HOME}/Applications/"; \
	fi

package: local
	@echo "==> Packaging release archives (.zip)..."
	@cd $(DIST_DIR) && \
	if [ "$(OS_TYPE)" = "macos" ]; then \
		if [ -f $(ZEE_TUI_BIN) ]; then rm -f zee-cli-$(OS_TYPE)-$(UNAME_M).zip && zip -r zee-cli-$(OS_TYPE)-$(UNAME_M).zip $(ZEE_TUI_BIN); fi; \
		if [ -d Zee.app ]; then rm -f zee-$(OS_TYPE)-$(UNAME_M).zip && zip -r zee-$(OS_TYPE)-$(UNAME_M).zip Zee.app; fi; \
	elif [ "$(OS_TYPE)" = "windows" ]; then \
		if [ -f $(ZEE_GUI_BIN) ]; then rm -f zee-$(OS_TYPE)-$(UNAME_M).zip && zip -r zee-$(OS_TYPE)-$(UNAME_M).zip $(ZEE_GUI_BIN); fi; \
	else \
		if [ -f $(ZEE_TUI_BIN) ]; then rm -f zee-cli-$(OS_TYPE)-$(UNAME_M).zip && zip -r zee-cli-$(OS_TYPE)-$(UNAME_M).zip $(ZEE_TUI_BIN); fi; \
		if [ -f $(ZEE_GUI_BIN) ]; then rm -f zee-$(OS_TYPE)-$(UNAME_M).zip && zip -r zee-$(OS_TYPE)-$(UNAME_M).zip $(ZEE_GUI_BIN); fi; \
	fi
	@echo "Created package archives in $(DIST_DIR)/"

sweep:
	@if [ ! -d target ]; then \
		echo "==> target/ does not exist; nothing to sweep."; \
	else \
		echo "==> Sweeping stale build artifacts in target/ (days=$(SWEEP_DAYS), incr_days=$(SWEEP_INCR_DAYS), max=$(SWEEP_MAXSIZE_GB)GB)..."; \
		for inc_dir in target/*/incremental target/*/*/incremental; do \
			if [ -d "$$inc_dir" ]; then \
				find "$$inc_dir" -mindepth 1 -maxdepth 1 -type d -mtime +$(SWEEP_INCR_DAYS) -exec rm -rf {} + 2>/dev/null || true; \
			fi; \
		done; \
		if cargo sweep --version >/dev/null 2>&1; then \
			cargo sweep --time $(SWEEP_DAYS); \
			TARGET_KB=$$(du -sk target 2>/dev/null | awk '{print $$1}'); \
			MAX_KB=$$(( $(SWEEP_MAXSIZE_GB) * 1024 * 1024 )); \
			if [ -n "$$TARGET_KB" ] && [ "$$TARGET_KB" -gt "$$MAX_KB" ]; then \
				echo "==> target/ exceeds $(SWEEP_MAXSIZE_GB)GB; trimming oldest artifacts..."; \
				cargo sweep --maxsize $(SWEEP_MAXSIZE_GB)GB; \
			fi; \
		else \
			echo "Note: cargo-sweep not installed (install with: cargo install cargo-sweep --locked)"; \
		fi; \
		echo "==> target/ size: $$(du -sh target 2>/dev/null | awk '{print $$1}')"; \
	fi

clean:
	rm -rf $(DIST_DIR)
	cargo clean

help:
	@echo "zee build targets:"
	@echo "  make              - Build for host OS into $(DIST_DIR)/"
	@echo "  make cli          - Build CLI binary (zee / cli/zee.exe) into $(DIST_DIR)/"
	@echo "  make gui          - Build GUI binary (Zee.app / Zee.exe / Zee) into $(DIST_DIR)/"
	@echo "  make test         - Run workspace unit & integration tests"
	@echo "  make check        - Run cargo check across all crates"
	@echo "  make install      - Install binaries to ~/.local/bin (and ~/Applications on macOS)"
	@echo "  make package      - Create release archive (.zip) in $(DIST_DIR)/"
	@echo "  make sweep        - Prune stale build artifacts in target/ (keeps recent & sccache)"
	@echo "  make clean        - Remove $(DIST_DIR)/ and target/ build artifacts"
	@echo "  make help         - Show this help message"
	@echo ""
	@echo "Sweep options (auto-runs after build/test/check; set SWEEP=0 to skip):"
	@echo "  SWEEP_DAYS=$(SWEEP_DAYS)       - Delete target/ artifacts older than N days"
	@echo "  SWEEP_INCR_DAYS=$(SWEEP_INCR_DAYS)   - Delete incremental/ dirs older than N days"
	@echo "  SWEEP_MAXSIZE_GB=$(SWEEP_MAXSIZE_GB) - Trim oldest artifacts if target/ exceeds N GB"
