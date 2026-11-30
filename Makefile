# LongFred — common Cargo tasks (run from this directory).
#
#   make build                         # default variant (longfred-v1)
#   make build VARIANT=markwtech-v1-1  # TinyC6 MarkWTech
#   make build-all                     # all variants (debug)
#   make build-all-release             # all variants (release)
#   make size                          # flash/RAM report for all variants
#   make test                          # host tests (proto, ui, app, wpa, build-support)
#   make build-v1b                     # LongFred v1b (LPC55S69, separate workspace)

CARGO ?= cargo
PACKAGE := longfred-firmware-esp32c6
BIN := longfred

# Hardware variants (Cargo feature = variant-<name>).
VARIANTS := longfred-v1 markwtech-v1-1
VARIANT ?= longfred-v1

ifeq ($(filter $(VARIANT),$(VARIANTS)),)
$(error unknown VARIANT='$(VARIANT)'; choose one of: $(VARIANTS))
endif

FEATURES := --no-default-features --features variant-$(VARIANT)
# Isolate Cargo artifacts per variant so feature switches cannot reuse a stale ELF.
TARGET_DIR := target/$(VARIANT)

# Both remaining boards use native USB Serial/JTAG (ttyACM*).
ESPFLASH_PORT ?= /dev/ttyACM0

# Optional ADC calibration override (full-cell `suggested_factor` from UART).
#   make flash VARIANT=markwtech-v1-1 BATTERY_FACTOR=1.72
ifdef BATTERY_FACTOR
export LONGFRED_BATTERY_FACTOR := $(BATTERY_FACTOR)
endif

# Pack capacity in mAh. Sets charge current. Default 1200 (Akyga LP503759).
#   make flash VARIANT=longfred-v1 PACK_MAH=1440
ifdef PACK_MAH
export LONGFRED_PACK_MAH := $(PACK_MAH)
endif

# Charge rate in C (0.5..=0.9, default 0.5). 0.9 only for packs rated >= 1C;
# the charger still caps ICHG at 960 mA (plan v1b D18).
#   make flash VARIANT=longfred-v1 CHARGE_C=0.9
ifdef CHARGE_C
export LONGFRED_CHARGE_C := $(CHARGE_C)
endif

.PHONY: all build build-release build-all build-all-release \
	build-longfred-v1 build-markwtech-v1-1 \
	flash flash-markwtech-v1-1 \
	size check-size check-size-only test lint help \
	build-v1b build-v1b-release flash-v1b size-v1b clippy-v1b

all: build test

help:
	@echo "Targets:"
	@echo "  build [VARIANT=...]     - cargo build -p $(PACKAGE) (debug)"
	@echo "  build-release [VARIANT] - release build for one variant"
	@echo "  build-all               - debug build for every variant"
	@echo "  build-all-release       - release build for every variant"
	@echo "  build-<variant>         - shorthand debug builds:"
	@echo "                            $(VARIANTS)"
	@echo "  size / check-size       - release-build all variants + ESP32-C6 flash/RAM report"
	@echo "  check-size-only         - check existing dist/*.elf (no cargo; used by CI)"
	@echo "  test                    - cargo test -p longfred-proto and longfred-ui (host)"
	@echo "  lint                    - rustfmt --check, clippy longfred-ui, variant-cfg guard"
	@echo "  flash [VARIANT=...]     - cargo run (build + espflash) for VARIANT"
	@echo "  flash-markwtech-v1-1    - flash v1.1 (TinyC6 USB Serial/JTAG, /dev/ttyACM0)"
	@echo "  build-v1b / -release    - LongFred v1b (LPC55S69, crates/firmware-lpc55)"
	@echo "  flash-v1b               - release build + probe-rs over SWD (TC2030)"
	@echo "  size-v1b                - LPC55S69 flash/RAM budget (plan v1b §5.3)"
	@echo "  clippy-v1b              - clippy -D warnings for the v1b workspace"
	@echo "  all                     - build + test (default)"
	@echo ""
	@echo "VARIANT (default: $(VARIANT)): $(VARIANTS)"
	@echo "ESPFLASH_PORT             - override serial device (default: /dev/ttyACM0)"
	@echo "BATTERY_FACTOR            - optional ADC scale override (any variant)"
	@echo "PACK_MAH                  - pack capacity in mAh (default 1200)"

build:
	$(CARGO) build -p $(PACKAGE) --target-dir $(TARGET_DIR) $(FEATURES)

build-release:
	$(CARGO) build -p $(PACKAGE) --release --bin $(BIN) --target-dir $(TARGET_DIR) $(FEATURES)

build-all:
	@for v in $(VARIANTS); do \
		echo "==> build VARIANT=$$v"; \
		$(MAKE) --no-print-directory build VARIANT=$$v || exit 1; \
	done

build-all-release:
	@for v in $(VARIANTS); do \
		echo "==> build-release VARIANT=$$v"; \
		$(MAKE) --no-print-directory build-release VARIANT=$$v || exit 1; \
	done

build-longfred-v1:
	@$(MAKE) --no-print-directory build VARIANT=longfred-v1

build-markwtech-v1-1:
	@$(MAKE) --no-print-directory build VARIANT=markwtech-v1-1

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
	$(CARGO) test -p longfred-ui --target x86_64-unknown-linux-gnu
	$(CARGO) test -p longfred-ui --target x86_64-unknown-linux-gnu --profile release-assertions

lint:
	$(CARGO) fmt --all -- --check
	cd $(V1B_DIR) && $(CARGO) fmt -- --check
	$(CARGO) clippy -p longfred-ui --all-targets --target x86_64-unknown-linux-gnu -- --no-deps -D warnings
	./scripts/check-variant-cfgs.sh

flash:
	ESPFLASH_PORT=$(ESPFLASH_PORT) $(CARGO) run -p $(PACKAGE) \
	  --target-dir $(TARGET_DIR) $(FEATURES)

# --- LongFred v1b (LPC55S69): own workspace, embassy-nxp from git ---
V1B_DIR := crates/firmware-lpc55

build-v1b:
	cd $(V1B_DIR) && $(CARGO) build

build-v1b-release:
	cd $(V1B_DIR) && $(CARGO) build --release

flash-v1b:
	cd $(V1B_DIR) && $(CARGO) run --release

size-v1b:
	./scripts/check-lpc55-size.sh

clippy-v1b:
	cd $(V1B_DIR) && $(CARGO) clippy -- -D warnings

flash-markwtech-v1-1:
	@$(MAKE) --no-print-directory flash VARIANT=markwtech-v1-1
