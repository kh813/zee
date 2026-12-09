.PHONY: all default local tui cli gui test check install package sweep clean help

SHELL := /bin/bash

# Detect OS and Architecture
UNAME_S := $(shell uname -s 2>/dev/null || echo Windows_NT)
UNAME_M := $(shell uname -m 2>/dev/null || echo x86_64)

ifeq ($(UNAME_S),Darwin)
    OS_TYPE := macos
    EXE_EXT :=
    GUI_TARGET := macos-gui
    ZEE_GUI_BIN := zeeg
    ZEE_TUI_BIN := zee
else ifeq ($(findstring MINGW,$(UNAME_S)),MINGW)
    OS_TYPE := windows
    EXE_EXT := .exe
    GUI_TARGET := windows-gui
    ZEE_GUI_BIN := zee.exe
    ZEE_TUI_BIN := zee-tui.exe
else ifeq ($(findstring MSYS,$(UNAME_S)),MSYS)
    OS_TYPE := windows
    EXE_EXT := .exe
    GUI_TARGET := windows-gui
    ZEE_GUI_BIN := zee.exe
    ZEE_TUI_BIN := zee-tui.exe
else ifeq ($(UNAME_S),Windows_NT)
    OS_TYPE := windows
    EXE_EXT := .exe
    GUI_TARGET := windows-gui
    ZEE_GUI_BIN := zee.exe
    ZEE_TUI_BIN := zee-tui.exe
else
    OS_TYPE := linux
    EXE_EXT :=
    GUI_TARGET := linux-gui
    ZEE_GUI_BIN := zeeg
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
	@echo "==> Building TUI / CLI (zee and zee-cli)..."
	cargo build --release -p zee-tui --bin zee-cli
	cargo build --release -p zee-tui --bin zee
	@rm -f $(DIST_DIR)/zee-cli $(DIST_DIR)/$(ZEE_TUI_BIN)
	@cp target/release/zee-cli $(DIST_DIR)/zee-cli
	@cp target/release/$(ZEE_TUI_BIN) $(DIST_DIR)/$(ZEE_TUI_BIN)
	@if [ "$(OS_TYPE)" = "macos" ]; then \
		codesign --force --sign - $(DIST_DIR)/zee-cli 2>/dev/null || true; \
		codesign --force --sign - $(DIST_DIR)/$(ZEE_TUI_BIN) 2>/dev/null || true; \
	fi
	@echo "Built $(DIST_DIR)/$(ZEE_TUI_BIN) and $(DIST_DIR)/zee-cli"
ifneq ($(STANDALONE_SUBTARGET),)
	$(AUTO_SWEEP)
endif

gui: $(GUI_TARGET)

macos-gui:
	@mkdir -p $(DIST_DIR)
	@echo "==> Building macOS GUI (Zee.app)..."
	cargo build --release -p zee-gui $(CARGO_FLAGS)
	@rm -rf $(DIST_DIR)/Zee.app $(DIST_DIR)/led.app
	@mkdir -p $(DIST_DIR)/Zee.app/Contents/MacOS
	@mkdir -p $(DIST_DIR)/Zee.app/Contents/Resources
	@BIN_PATH=$$(find target -name zeeg -type f | grep release | head -n 1); \
	if [ -z "$$BIN_PATH" ]; then BIN_PATH="target/release/zeeg"; fi; \
	cp "$$BIN_PATH" $(DIST_DIR)/Zee.app/Contents/MacOS/zeeg; \
	chmod +x $(DIST_DIR)/Zee.app/Contents/MacOS/zeeg
	@if [ -f assets/icons/zee.icns ]; then cp assets/icons/zee.icns $(DIST_DIR)/Zee.app/Contents/Resources/zee.icns; fi
	@echo '<?xml version="1.0" encoding="UTF-8"?>' > $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '<plist version="1.0">' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '<dict>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleExecutable</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>zeeg</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleIdentifier</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>dev.hiroshi.zeeg</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleName</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>zee</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleDisplayName</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>zee</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundlePackageType</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>APPL</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleShortVersionString</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>0.3.15</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleVersion</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>0.3.15</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleIconFile</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>zee.icns</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>NSHighResolutionCapable</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <true/>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>NSSupportsAutomaticGraphicsSwitching</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <true/>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>LSMultipleInstancesProhibited</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <true/>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleDocumentTypes</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <array>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <dict>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '            <key>CFBundleTypeName</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '            <string>All Files</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '            <key>CFBundleTypeRole</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '            <string>Editor</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '            <key>LSItemContentTypes</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '            <array>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '                <string>public.data</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '                <string>public.content</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '                <string>public.plain-text</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '            </array>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        </dict>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    </array>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>LSMinimumSystemVersion</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <string>10.15.7</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <key>CFBundleLocalizations</key>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    <array>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>en</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>ja</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>zh-CN</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>zh-TW</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>ko</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>es</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>fr</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>de</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>it</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>pt</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '        <string>ru</string>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '    </array>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '</dict>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@echo '</plist>' >> $(DIST_DIR)/Zee.app/Contents/Info.plist
	@xattr -cr $(DIST_DIR)/Zee.app 2>/dev/null || true
	@codesign --force --deep --sign - $(DIST_DIR)/Zee.app 2>/dev/null || true
	@touch $(DIST_DIR)/Zee.app
	@echo "Built $(DIST_DIR)/Zee.app"
ifneq ($(STANDALONE_SUBTARGET),)
	$(AUTO_SWEEP)
endif

linux-gui:
	@mkdir -p $(DIST_DIR)
	@echo "==> Building Linux GUI (zee dual & zeeg)..."
	cargo build --release -p zee-gui --bin zee $(CARGO_FLAGS)
	cargo build --release -p zee-gui --bin zeeg $(CARGO_FLAGS)
	@cp target/release/zee $(DIST_DIR)/zee
	@cp target/release/zeeg $(DIST_DIR)/zeeg
	@echo "Built $(DIST_DIR)/zee (Dual GUI/CLI) and $(DIST_DIR)/zeeg (GUI only)"
ifneq ($(STANDALONE_SUBTARGET),)
	$(AUTO_SWEEP)
endif

windows-gui:
	@mkdir -p $(DIST_DIR)
	@echo "==> Building Windows GUI (zee.exe)..."
	cargo build --release -p zee-gui $(CARGO_FLAGS)
	@cp target/release/zeeg.exe $(DIST_DIR)/zee.exe
	@echo "Built $(DIST_DIR)/zee.exe"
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
	if [ "$(OS_TYPE)" != "windows" ]; then \
		rm -f $$INSTALL_DIR/$(ZEE_TUI_BIN); \
		cp $(DIST_DIR)/$(ZEE_TUI_BIN) $$INSTALL_DIR/; \
		if [ "$(OS_TYPE)" = "macos" ]; then \
			xattr -cr $$INSTALL_DIR/$(ZEE_TUI_BIN) 2>/dev/null || true; \
			codesign --force --sign - $$INSTALL_DIR/$(ZEE_TUI_BIN) 2>/dev/null || true; \
		fi; \
		echo "Installed $(ZEE_TUI_BIN) to $$INSTALL_DIR/"; \
	fi; \
	if [ -f $(DIST_DIR)/$(ZEE_GUI_BIN) ]; then \
		rm -f $$INSTALL_DIR/$(ZEE_GUI_BIN); \
		cp $(DIST_DIR)/$(ZEE_GUI_BIN) $$INSTALL_DIR/; \
		if [ "$(OS_TYPE)" = "macos" ]; then \
			xattr -cr $$INSTALL_DIR/$(ZEE_GUI_BIN) 2>/dev/null || true; \
			codesign --force --sign - $$INSTALL_DIR/$(ZEE_GUI_BIN) 2>/dev/null || true; \
		fi; \
		echo "Installed $(ZEE_GUI_BIN) to $$INSTALL_DIR/"; \
	fi; \
	if [ "$(OS_TYPE)" = "linux" ]; then \
		mkdir -p $${HOME}/.local/share/applications; \
		if [ -f assets/zeeg.desktop ]; then \
			cp assets/zeeg.desktop $${HOME}/.local/share/applications/; \
			echo "Installed zeeg.desktop to $${HOME}/.local/share/applications/"; \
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
	@echo "==> Packaging release archives..."
	@cd $(DIST_DIR) && \
	if [ "$(OS_TYPE)" = "macos" ]; then \
		tar -czvf zee-$(OS_TYPE)-$(UNAME_M).tar.gz $(ZEE_TUI_BIN); \
		if [ -d Zee.app ]; then zip -r zeeg-$(OS_TYPE)-$(UNAME_M).zip Zee.app; fi; \
	elif [ "$(OS_TYPE)" = "windows" ]; then \
		zip -r zeeg-$(OS_TYPE)-$(UNAME_M).zip $(ZEE_GUI_BIN); \
	else \
		tar -czvf zee-$(OS_TYPE)-$(UNAME_M).tar.gz $(ZEE_TUI_BIN); \
		if [ -f $(ZEE_GUI_BIN) ]; then tar -czvf zeeg-$(OS_TYPE)-$(UNAME_M).tar.gz $(ZEE_GUI_BIN); fi; \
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
	@echo "  make tui          - Build TUI binary (zee) into $(DIST_DIR)/"
	@echo "  make gui          - Build GUI binary (and Zee.app on macOS) into $(DIST_DIR)/"
	@echo "  make test         - Run workspace unit & integration tests"
	@echo "  make check        - Run cargo check across all crates"
	@echo "  make install      - Install binaries to ~/.local/bin (and ~/Applications on macOS)"
	@echo "  make package      - Create release archive (tar.gz / zip) in $(DIST_DIR)/"
	@echo "  make sweep        - Prune stale build artifacts in target/ (keeps recent & sccache)"
	@echo "  make clean        - Remove $(DIST_DIR)/ and target/ build artifacts"
	@echo "  make help         - Show this help message"
	@echo ""
	@echo "Sweep options (auto-runs after build/test/check; set SWEEP=0 to skip):"
	@echo "  SWEEP_DAYS=$(SWEEP_DAYS)       - Delete target/ artifacts older than N days"
	@echo "  SWEEP_INCR_DAYS=$(SWEEP_INCR_DAYS)   - Delete incremental/ dirs older than N days"
	@echo "  SWEEP_MAXSIZE_GB=$(SWEEP_MAXSIZE_GB) - Trim oldest artifacts if target/ exceeds N GB"
