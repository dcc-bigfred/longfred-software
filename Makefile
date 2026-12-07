# LongFred — common Cargo tasks (run from this directory).
#
#   make build                         # default variant (longfred-v1a-rev1, Li-Po)
#   make build VARIANT=longfred-v1a-rev2  # LongFred v1a rev2 (corrected J6 joystick)
#   make build POWER=aaa               # LongFred v1a on 3xAAA (JP6/JP7 on AAA)
#   make build VARIANT=markwtech-v1-1  # TinyC6 MarkWTech
#   make build-all                     # all images (debug)
#   make build-all-release             # all images (release)
#   make size                          # flash/RAM report for all images
#   make test                          # host tests (proto, ui, app, wpa, build-support)
#   make build-v1b                     # LongFred v1b (LPC55S69, separate workspace)
#   make build VARIANT=linux-amd64     # emulator for Linux (not an ESP image)
#   make run VARIANT=linux-amd64 EMU_ARGS="--board longfred-v1a-rev2 --scale 6"
#   make run VARIANT=linux-amd64 EMU_ARGS="--server localhost:12090"   # network needs passt

CARGO ?= cargo
PACKAGE := longfred-firmware-esp32c6
BIN := longfred

# Hardware variants (Cargo feature = variant-<name>). LongFred v1a has board
# revisions: rev1 = first batch (mirrored J6 joystick), rev2 = corrected.
VARIANTS := longfred-v1a-rev1 longfred-v1a-rev2 markwtech-v1-1
VARIANT ?= longfred-v1a-rev1

ifeq ($(VARIANT),longfred-v1a)
$(error LongFred v1a needs a board revision: VARIANT=longfred-v1a-rev1 (first batch, mirrored J6 joystick) or VARIANT=longfred-v1a-rev2)
endif

# The emulator (crates/firmware-linux) is a variant of the Makefile only: it
# has no Cargo feature and no image, and `--board` picks the emulated board.
EMU_VARIANT := linux-amd64
EMU_ARGS ?=
EMU_PACKAGE := longfred-firmware-linux

ifeq ($(filter $(VARIANT),$(VARIANTS) $(EMU_VARIANT)),)
$(error unknown VARIANT='$(VARIANT)'; choose one of: $(VARIANTS) $(EMU_VARIANT))
endif

# Power source: empty = the board's own (v1a: Li-Po); `aaa` = 3xAAA on
# LongFred v1a (Cargo feature power-aaa, plan v1a D52).
POWER ?=
ifeq ($(filter $(POWER),aaa),)
ifneq ($(POWER),)
$(error unknown POWER='$(POWER)'; leave empty or use POWER=aaa)
endif
endif

# Optional Wi-Fi TX power cap of the board (plan v1a D50): WIFI_TX_LIMIT=1.
WIFI_TX_LIMIT ?=

# Image name: variant plus the power option (`longfred-v1a-rev1-aaa`).
IMAGE := $(VARIANT)$(if $(POWER),-$(POWER),)
# Every image of `make build-all` / `make size`.
IMAGES := longfred-v1a-rev1 longfred-v1a-rev1-aaa longfred-v1a-rev2 longfred-v1a-rev2-aaa \
	markwtech-v1-1

comma := ,
FEATURE_LIST := variant-$(VARIANT)$(if $(POWER),$(comma)power-$(POWER),)$(if $(WIFI_TX_LIMIT),$(comma)wifi-tx-limit,)
FEATURES := --no-default-features --features $(FEATURE_LIST)
# Isolate Cargo artifacts per image so feature switches cannot reuse a stale ELF.
TARGET_DIR := target/$(IMAGE)

# Both remaining boards use native USB Serial/JTAG (ttyACM*).
ESPFLASH_PORT ?= /dev/ttyACM0

# Optional ADC calibration override (full-cell `suggested_factor` from UART).
#   make flash VARIANT=markwtech-v1-1 BATTERY_FACTOR=1.72
ifdef BATTERY_FACTOR
export LONGFRED_BATTERY_FACTOR := $(BATTERY_FACTOR)
endif

# Pack capacity in mAh. Sets charge current. Default 1200 (Akyga LP503759).
#   make flash PACK_MAH=1440
ifdef PACK_MAH
export LONGFRED_PACK_MAH := $(PACK_MAH)
endif

# Charge rate in C (0.5..=0.9, default 0.5). 0.9 only for packs rated >= 1C;
# the charger still caps ICHG at 960 mA (plan v1b D18).
#   make flash CHARGE_C=0.9
ifdef CHARGE_C
export LONGFRED_CHARGE_C := $(CHARGE_C)
endif

.PHONY: all build build-release build-all build-all-release \
	$(addprefix build-,$(IMAGES)) \
	flash flash-markwtech-v1-1 \
	run debug-run-linux size check-size check-size-only test lint help \
	build-v1b build-v1b-release flash-v1b size-v1b clippy-v1b \
	bootloader-v1b flash-bootloader-v1b dist-v1b rtw89-tables

all: build test

help:
	@echo "Targets:"
	@echo "  build [VARIANT=...]     - cargo build -p $(PACKAGE) (debug)"
	@echo "  run VARIANT=$(EMU_VARIANT) [EMU_ARGS=...] - the Linux emulator (longfred-emu --help)"
	@echo "  debug-run-linux [EMU_ARGS=...] - build and run the Linux emulator (any VARIANT)"
	@echo "  build-release [VARIANT] - release build for one variant"
	@echo "  build-all               - debug build for every image"
	@echo "  build-all-release       - release build for every image"
	@echo "  build-<image>           - shorthand debug builds:"
	@echo "                            $(IMAGES)"
	@echo "  size / check-size       - release-build all images + ESP32-C6 flash/RAM report"
	@echo "  check-size-only         - check existing dist/*.elf (no cargo; used by CI)"
	@echo "  test                    - host tests (proto, app, ui, Wi-Fi crates, the emulator)"
	@echo "  lint                    - rustfmt --check, clippy (ui, Wi-Fi crates, emulator), variant-cfg guard"
	@echo "  flash [VARIANT=...]     - cargo run (build + espflash) for VARIANT"
	@echo "  flash-markwtech-v1-1    - flash v1.1 (TinyC6 USB Serial/JTAG, /dev/ttyACM0)"
	@echo "  build-v1b / -release    - LongFred v1b (LPC55S69, crates/firmware-lpc55);"
	@echo "                            V1B_IMAGE=rtl|ax for longfred-v1b-rtl / -ax (D33);"
	@echo "                            V1B_LOG=dev all logs, V1B_PANIC_INFO=1 panic text"
	@echo "  flash-v1b               - release build + probe-rs over SWD (TC2030); the -ax"
	@echo "                            overlay goes to U2 over USB0 (dist/<image>.ovl)"
	@echo "  size-v1b                - LPC55S69 flash/RAM budget of the three images (§5.3)"
	@echo "  clippy-v1b              - clippy -D warnings for the v1b workspace (+ bootloader)"
	@echo "  rtw89-tables RTW89_SRC= - regenerate RTL8852BU tables (crates/rtl8852b/tables) from rtw89"
	@echo "  bootloader-v1b          - embassy-boot bootloader (0x0..0x4000, W9)"
	@echo "  flash-bootloader-v1b    - write the bootloader over SWD (once per board)"
	@echo "  dist-v1b                - dist/<image>.bin (ISP: bootloader + app) and"
	@echo "                            dist/<image>.app.bin (OTA over Wi-Fi); -ax also"
	@echo "                            dist/<image>.ovl (driver overlay for U2, D36)"
	@echo "  all                     - build + test (default)"
	@echo ""
	@echo "VARIANT (default: $(VARIANT)): $(VARIANTS) $(EMU_VARIANT)"
	@echo "POWER                     - empty (board default) or aaa (LongFred v1a on 3xAAA)"
	@echo "WIFI_TX_LIMIT=1           - cap Wi-Fi TX power at the board limit (off by default)"
	@echo "ESPFLASH_PORT             - override serial device (default: /dev/ttyACM0)"
	@echo "BATTERY_FACTOR            - optional ADC scale override (any variant)"
	@echo "PACK_MAH                  - pack capacity in mAh (default 1200)"

ifeq ($(VARIANT),$(EMU_VARIANT))
build:
	$(CARGO) build -p $(EMU_PACKAGE) --target x86_64-unknown-linux-gnu

run: debug-run-linux

build-release:
	$(CARGO) build -p $(EMU_PACKAGE) --release --target x86_64-unknown-linux-gnu
else
build:
	$(CARGO) build -p $(PACKAGE) --target-dir $(TARGET_DIR) $(FEATURES)

run:
	@echo "run: only for VARIANT=$(EMU_VARIANT) (the ESP images are flashed: make flash; or make debug-run-linux)" >&2; exit 1

build-release:
	$(CARGO) build -p $(PACKAGE) --release --bin $(BIN) --target-dir $(TARGET_DIR) $(FEATURES)
endif

# The emulator, whatever VARIANT is: builds if needed and passes EMU_ARGS on.
debug-run-linux:
	$(CARGO) run -p $(EMU_PACKAGE) --target x86_64-unknown-linux-gnu -- $(EMU_ARGS)

# Shell snippet: image name in $$i → make arguments (`<variant>-aaa` = POWER=aaa).
IMAGE_ARGS = case $$i in *-aaa) echo "VARIANT=$${i%-aaa} POWER=aaa";; *) echo "VARIANT=$$i";; esac

build-all:
	@for i in $(IMAGES); do \
		echo "==> build $$i"; \
		$(MAKE) --no-print-directory build $$($(IMAGE_ARGS)) || exit 1; \
	done

build-all-release:
	@for i in $(IMAGES); do \
		echo "==> build-release $$i"; \
		$(MAKE) --no-print-directory build-release $$($(IMAGE_ARGS)) || exit 1; \
	done

# build-<image>: debug build of one image (variant and power from its name).
define build_image_rule
build-$(1):
	@echo "==> build $(1)"
	@i=$(1); $$(MAKE) --no-print-directory build $$$$($$(IMAGE_ARGS))
endef
$(foreach img,$(IMAGES),$(eval $(call build_image_rule,$(img))))

# Release-build every variant and verify it fits ESP32-C6 flash partition + on-chip RAM.
size check-size:
	./scripts/check-esp32c6-size.sh

# Verify prebuilt dist/longfred-<variant>-esp32c6.elf files (CI after artifact download).
check-size-only:
	./scripts/check-esp32c6-size.sh --check-only

test:
	$(CARGO) test -p longfred-build-support --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-proto --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-app --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-wpa --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-aic8800 --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-80211 --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-rtl8821a --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-rtl8852b --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-ui --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-image-tool --target x86_64-unknown-linux-gnu
	# The emulator: needs libsdl2-dev; its network tests need passt and user namespaces
	# (they say so and pass without; LONGFRED_REQUIRE_NET_TESTS=1 makes that a failure).
	$(CARGO) test -p $(EMU_PACKAGE) --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-ui --target x86_64-unknown-linux-gnu --profile release-assertions

lint:
	$(CARGO) fmt --all -- --check
	cd $(V1B_DIR) && $(CARGO) fmt -- --check
	cd $(V1B_BOOT_DIR) && $(CARGO) fmt -- --check
	$(CARGO) clippy -p longfred-ui --all-targets --target x86_64-unknown-linux-gnu -- --no-deps -D warnings
	# Wi-Fi driver crates of v1b (pedantic as errors; tests excluded like elsewhere).
	$(CARGO) clippy -p longfred-wpa -p longfred-80211 -p longfred-aic8800 -p longfred-rtl8821a -p longfred-rtl8852b --target x86_64-unknown-linux-gnu -- -D warnings
	$(CARGO) clippy -p longfred-image-tool --target x86_64-unknown-linux-gnu -- --no-deps -D warnings
	$(CARGO) clippy -p $(EMU_PACKAGE) --all-targets --target x86_64-unknown-linux-gnu -- --no-deps -D warnings
	./scripts/check-variant-cfgs.sh

flash:
ifeq ($(VARIANT),$(EMU_VARIANT))
	@echo "flash: VARIANT=$(EMU_VARIANT) is the emulator, there is nothing to flash (make run)" >&2; exit 1
else
	ESPFLASH_PORT=$(ESPFLASH_PORT) $(CARGO) run -p $(PACKAGE) \
	  --target-dir $(TARGET_DIR) $(FEATURES)
endif

# --- LongFred v1b (LPC55S69): own workspace, embassy-nxp from git ---
V1B_DIR := crates/firmware-lpc55
V1B_BOOT_DIR := crates/bootloader-lpc55
V1B_NAME := longfred-v1b$(if $(V1B_IMAGE),-$(V1B_IMAGE),)
V1B_VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' $(V1B_DIR)/Cargo.toml | head -1)
V1B_APP_ELF := $(V1B_DIR)/target/$(if $(V1B_IMAGE),longfred-v1b-$(V1B_IMAGE)/,)thumbv8m.main-none-eabihf/release/longfred-v1b
V1B_BOOT_ELF := $(V1B_BOOT_DIR)/target/thumbv8m.main-none-eabihf/release/longfred-v1b-boot

# Images (plan v1b D33): longfred-v1b (AIC8800), -rtl (RTL8811AU), -ax (RTL8852BU).
# V1B_IMAGE=rtl|ax selects a non-default image for build/flash.
# V1B_LOG=dev: development image with all logs (release images log warn/error
# only, mem-optimizations.md A3); V1B_PANIC_INFO=1: panic message with file
# and line (feature panic-info, ~60-70 KiB flash).
V1B_IMAGE ?=
V1B_LOG ?=
V1B_PANIC_INFO ?=
V1B_FEATURE_LIST := image-$(if $(V1B_IMAGE),$(V1B_IMAGE),aic)$(if $(filter dev,$(V1B_LOG)),-dev,)$(if $(V1B_PANIC_INFO),$(comma)panic-info,)
V1B_FEATURES := --no-default-features --features $(V1B_FEATURE_LIST) $(if $(V1B_IMAGE),--target-dir target/longfred-v1b-$(V1B_IMAGE),)

build-v1b:
	cd $(V1B_DIR) && $(CARGO) build $(V1B_FEATURES)

build-v1b-release:
	cd $(V1B_DIR) && $(CARGO) build --release $(V1B_FEATURES)

# Images with a driver overlay (D36) are sealed after linking; probe-rs gets
# a copy without the overlay segments (they are loaded from U2).
IMAGE_TOOL := $(CARGO) run -q -p longfred-image-tool --target x86_64-unknown-linux-gnu --
V1B_PROBE_ELF := $(V1B_APP_ELF).probe

flash-v1b: build-v1b-release
	$(IMAGE_TOOL) seal $(V1B_APP_ELF)
	$(IMAGE_TOOL) probe-elf $(V1B_APP_ELF) $(V1B_PROBE_ELF)
	probe-rs run --chip LPC55S69JBD100 $(V1B_PROBE_ELF)

size-v1b:
	./scripts/check-lpc55-size.sh

bootloader-v1b:
	cd $(V1B_BOOT_DIR) && $(CARGO) build --release

flash-bootloader-v1b:
	cd $(V1B_BOOT_DIR) && $(CARGO) run --release

# ISP / SWD image (bootloader + application) and the OTA file with its footer.
dist-v1b: bootloader-v1b build-v1b-release
	mkdir -p dist
	$(IMAGE_TOOL) seal $(V1B_APP_ELF)
	$(IMAGE_TOOL) merge $(V1B_BOOT_ELF) $(V1B_APP_ELF) dist/$(V1B_NAME).bin
	$(IMAGE_TOOL) app $(V1B_APP_ELF) $(V1B_NAME) $(V1B_VERSION) dist/$(V1B_NAME).app.bin
	$(if $(filter ax,$(V1B_IMAGE)),$(IMAGE_TOOL) overlay $(V1B_APP_ELF) dist/$(V1B_NAME).ovl)

# RTL8852BU tables for U2 (D34) from a Linux rtw89 tree:
#   make rtw89-tables RTW89_SRC=<linux>/drivers/net/wireless/realtek/rtw89
rtw89-tables:
	@test -n "$(RTW89_SRC)" || { echo "RTW89_SRC=<rtw89 dir> required" >&2; exit 1; }
	python3 -I tools/rtw89-tables/gen.py $(RTW89_SRC) crates/rtl8852b/tables
	mv crates/rtl8852b/tables/tables_layout.rs crates/rtl8852b/src/tables_layout.rs
	mv crates/rtl8852b/tables/chip_tables.rs crates/rtl8852b/src/chip_tables.rs

clippy-v1b:
	cd $(V1B_BOOT_DIR) && $(CARGO) clippy --release -- -D warnings
	cd $(V1B_DIR) && $(CARGO) clippy -- -D warnings
	cd $(V1B_DIR) && $(CARGO) clippy --no-default-features --features image-rtl -- -D warnings
	cd $(V1B_DIR) && $(CARGO) clippy --no-default-features --features image-ax -- -D warnings
	cd $(V1B_DIR) && $(CARGO) clippy --no-default-features --features image-ax-dev,panic-info -- -D warnings

flash-markwtech-v1-1:
	@$(MAKE) --no-print-directory flash VARIANT=markwtech-v1-1
