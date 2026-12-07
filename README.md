# LongFred

Wireless physical throttle client for BigFred (WiThrottle / Z21).

## Hardware variants

Build-time Cargo features (mutually exclusive). A board feature turns on the
capability features of its hardware (`Cargo.toml` of `firmware-esp32c6`).

| Feature | Description |
|---------|-------------|
| `variant-longfred-v1a-rev1` (default) | LongFred v1a PCB (ESP32-C6 QFN-40): OLED 128×64 SPI/I²C, TCA9555×2, SGM41511 charger, 3-position lever ([plan](docs/plans/v1a/software.md)). Rev1 = first batch with the mirrored J6 joystick footprint |
| `variant-longfred-v1a-rev2` | LongFred v1a rev2: as rev1 with the corrected J6 footprint |
| `variant-markwtech-v1-1` | Keypad + 2.42" OLED on Unexpected Maker TinyC6 (implies `variant-markwtech`) |
| `variant-longfred-v1b` | LongFred v1b: NXP LPC55S69, Wi-Fi as USB dongle, LocoNet port — **in development**, separate workspace `crates/firmware-lpc55` ([plan](docs/plans/v1b/software.md), [stages](docs/plans/v1b/etapy.md)) |

Docs: [ARCHITECTURE.md](ARCHITECTURE.md), [docs/hardware/](docs/hardware/)
([LongFred v1a](docs/hardware/longfred-v1a.md) / [MarkWTech v1.1 TinyC6](docs/hardware/markwtech/v1.1.md)),
provisioning: [docs/provisioning.md](docs/provisioning.md).

```bash
cargo build -p longfred-firmware-esp32c6 --release --bin longfred
make build                          # LongFred v1a rev1, Li-Po (image longfred-v1a-rev1)
make build VARIANT=longfred-v1a-rev2  # LongFred v1a rev2 (corrected J6 joystick)
make build POWER=aaa                # LongFred v1a rev1 on 3×AAA (image longfred-v1a-rev1-aaa)
make flash PACK_MAH=1440            # v1a: pack capacity sets the charge current
make build VARIANT=markwtech-v1-1
make flash VARIANT=markwtech-v1-1 BATTERY_FACTOR=1.72

# LongFred v1b (LPC55S69)
make build-v1b-release
make size-v1b
make flash-bootloader-v1b   # once per board: embassy-boot at 0x0 (SWD)
make flash-v1b              # application at 0x4000, probe-rs over SWD (TC2030)
make dist-v1b               # dist/longfred-v1b.bin (ISP: bootloader + app), .app.bin (OTA)
make dist-v1b V1B_IMAGE=ax  # RTL8852BU image; also dist/longfred-v1b-ax.ovl (driver overlay)
```

The `longfred-v1b-ax` image runs part of its Wi-Fi driver from RAM, loaded from the handset's
external flash (plan v1b D36). After writing it over ISP or SWD, upload `longfred-v1b-ax.ovl` of
the same build with the Web Serial page; an update over Wi-Fi carries the overlay itself.

LongFred v1b has one image per USB Wi-Fi dongle family (plan v1b D33); the release (and the CI
artifact `firmware-longfred-v1b`) carries all of them:

| Dongle | Image | Files |
|---|---|---|
| AIC8800 (e.g. TX1U Nano) | `longfred-v1b` | `longfred-v1b.bin` (ISP), `longfred-v1b.app.bin` (OTA) |
| RTL8811AU / RTL8821AU (e.g. T2U Nano) | `longfred-v1b-rtl` | `longfred-v1b-rtl.bin`, `longfred-v1b-rtl.app.bin` |
| RTL8852BU / RTL8832BU (Wi-Fi 6, 2.4 GHz only) | `longfred-v1b-ax` | `longfred-v1b-ax.bin`, `longfred-v1b-ax.app.bin`, `longfred-v1b-ax.ovl`, `rtw8852b_tables.bin` |

Each image recognises the other dongles and says which image they need. An update over Wi-Fi
only accepts the image that is running, so changing the dongle family means writing the other
image over ISP (USB0) once. `rtw8852b_tables.bin` goes into the Wi-Fi module firmware container
with the RTL8852BU firmware (Web Serial page). Checksums: `SHA256SUMS-v1b`.

v1b settings and the Wi-Fi module firmware go over USB with the Web Serial page `tools/webserial/index.html` (see [docs/provisioning.md](docs/provisioning.md#usb-configuration-longfred-v1b)).

`CHARGE_C` (`LONGFRED_CHARGE_C`) sets the charge rate in C, 0.5 (default) … 0.9; anything else fails the build.

`BATTERY_FACTOR` (or `LONGFRED_BATTERY_FACTOR` when invoking cargo) overrides the variant's pin-map ADC scale (`raw * factor` millivolts). Omit it to keep the stock default (`1.7`).

## Host tests

```bash
make test   # build-support, proto, app, wpa, ui (incl. release-assertions), the emulator
```

## Emulator (Linux)

The handset's firmware logic also runs on a PC, with a clickable picture of
the handset: `make debug-run-linux` (needs `libsdl2-dev`; `passt` for the
network). Keys, mouse, scripts and limits:
[crates/firmware-linux/README.md](crates/firmware-linux/README.md).

## Licence

LongFred is licensed under the GNU GPL v3 ([LICENSE](LICENSE)). Third-party material:

- `crates/rtl8852b/tables/rtw8852b_tables.bin` and the generated sources
  `crates/rtl8852b/src/tables_layout.rs` and `chip_tables.rs` are derived from the Linux
  [`rtw89`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/wireless/realtek/rtw89)
  driver, Copyright (c) Realtek Corporation, licensed GPL-2.0 OR BSD-3-Clause and used here under
  [BSD-3-Clause](https://spdx.org/licenses/BSD-3-Clause.html). `make rtw89-tables` regenerates them.
- `crates/firmware-linux/assets/NotoSans-ascii.ttf` is a subset of Noto Sans under the
  [SIL Open Font License 1.1](crates/firmware-linux/assets/OFL.txt).
