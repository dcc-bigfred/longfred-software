# LongFred

Wireless physical throttle client for BigFred (WiThrottle / Z21).

## Hardware variants

Build-time Cargo features (mutually exclusive):

| Feature | Description |
|---------|-------------|
| `variant-longfred-v1` (default) | Custom PCB (ESP32-C6 QFN-40): OLED 0.91" 128×32, MCP map from hardware 004 |
| `variant-markwtech-v1-1` | Keypad + 2.42" OLED on Unexpected Maker TinyC6 (implies `variant-markwtech`) |
| `variant-longfred-v1b` | LongFred v1b: NXP LPC55S69, Wi-Fi as USB dongle, LocoNet port — **in development**, separate workspace `crates/firmware-lpc55` ([plan](docs/plans/v1b/software.md), [stages](docs/plans/v1b/etapy.md)) |

Docs: [ARCHITECTURE.md](ARCHITECTURE.md), [docs/hardware/](docs/hardware/)
([LongFred v1](docs/hardware/longfred-v1.md) / [MarkWTech v1.1 TinyC6](docs/hardware/markwtech/v1.1.md)),
provisioning: [docs/provisioning.md](docs/provisioning.md).

```bash
cargo build -p longfred-firmware-esp32c6 --release --bin longfred
make build VARIANT=longfred-v1
make build VARIANT=markwtech-v1-1
make flash VARIANT=markwtech-v1-1 BATTERY_FACTOR=1.72

# LongFred v1b (LPC55S69)
make build-v1b-release
make size-v1b
make flash-v1b          # probe-rs over SWD (TC2030)
```

v1b settings and the Wi-Fi module firmware go over USB with the Web Serial page `tools/webserial/index.html` (see [docs/provisioning.md](docs/provisioning.md#usb-configuration-longfred-v1b)).

`CHARGE_C` (`LONGFRED_CHARGE_C`) sets the charge rate in C, 0.5 (default) … 0.9; anything else fails the build.

`BATTERY_FACTOR` (or `LONGFRED_BATTERY_FACTOR` when invoking cargo) overrides the variant's pin-map ADC scale (`raw * factor` millivolts). Omit it to keep the stock default (`1.7`).

## Host tests

```bash
make test   # build-support, proto, app, wpa, ui (incl. release-assertions)
```
