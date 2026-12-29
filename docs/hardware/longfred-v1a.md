# LongFred v1a (custom PCB)

ESP32-C6 QFN-40 handheld throttle. Schematic and PCB:
`longfred-hardware/boards/longfred-v1a/`. Plan: [docs/plans/v1a/software.md](../plans/v1a/software.md).
20 boards, free samples (not for sale).

## Features

| Item | Value |
|------|-------|
| MCU | ESP32-C6 QFN-40, GD25Q64E 8 MB flash, 40 MHz crystal, u.FL antenna (N2420, 3.3 dBi) |
| Display | J10 ZIF: SSD1306 128×64 glass, **4-wire SPI** as delivered or I²C (`0x3C`) after moving JP1–JP4. J9: Waveshare SSD1315 SPI module. One display at a time. The firmware finds SPI or I²C at start. |
| Inputs | 2× TCA9555 (U5 `0x20`, U6 `0x21`), shared INT; EStop on GPIO15 and U5.P04 |
| Speed | EC11 encoder A/B/SW (30 detents, 15 pulses: 2 Gray steps per detent) |
| Direction | MTS-103 lever, 3 positions (centre = Stop, speed locked until a direction is chosen) |
| Charger | SGM41511 (`0x6B`): ICHG from `PACK_MAH` × `CHARGE_C` (≤ 960 mA), VREG 4.112 V, input limit from USB-C CC |
| Battery | Li-Po 1S on J2 (default) or 3×AAA on J13 (JP6 / JP7 on AAA, image `longfred-v1a-rev1-aaa` / `-rev2-aaa`) |
| Board revision | **rev1**: first JLC batch (Nov 2026), J6 joystick footprint mirrored, so its common sits on U6.P11 (firmware reads it as a switch common). **rev2**: corrected J6 footprint. Flash the image of your revision: on the wrong one only some joystick directions work. |
| Cargo features | `variant-longfred-v1a-rev1` (default) or `variant-longfred-v1a-rev2`, both enabling `variant-longfred-v1a` (+ `power-aaa` for the AAA image, + `wifi-tx-limit` optionally) |
| Programming chord | **Shift1 + Back** held 8 s |

## Pin map

| Function | GPIO |
|----------|------|
| I²C SDA / SCL | 6 / 7 |
| Encoder A / B / SW (deep-sleep wake) | 1 / 2 / 0 |
| VBAT ADC (R7 442 k / R8 160 k, JP7 picks Li-Po or AAA) | 4 |
| USB-C CC1 / CC2 ADC | 3 / 5 |
| Charger nINT (`/CHG_INT`) | 10 (polled over I²C every second instead) |
| TCA9555 INT (`/MCP_INTA`) | 11 |
| USB D− / D+ (USB Serial/JTAG) | 12 / 13 |
| EStop | 15 |
| UART0 TX / RX (TP1 / TP2) | 16 / 17 |
| Display MOSI / SCK / CS / DC / RST / BUSY | 18 / 19 / 20 / 21 / 22 / 23 |

TCA9555 map (`longfred_app::board::surfaces::LONGFRED_TCA9555`; v1b is wired differently, see `LONGFRED_V1B_TCA9555`):

| Chip | Port 0 | Port 1 |
|---|---|---|
| U5 `0x20` | P00 F7, P01 F8, P02 Shift1, P03 Shift2, P04 EStop, P05 Menu, P06 Back | P10–P16 F0–F6 |
| U6 `0x21` | — | P10 up, P11 down, P12 left, P13 right, P14 OK, P15 reverse, P16 forward |

## Function keys

F0–F8 switch DCC functions F0–F26 through the two Shift keys (each press
toggles the function; a release does nothing):

| Key | alone | + Shift1 | + Shift2 |
|---|---|---|---|
| F0 | F0 | F9 | F18 |
| F1 | F1 | F10 | F19 |
| F2 | F2 | F11 | F20 |
| F3 | F3 | F12 | F21 |
| F4 | F4 | F13 | F22 |
| F5 | F5 | F14 | F23 |
| F6 | F6 | F15 | F24 |
| F7 | F7 | F16 | F25 |
| F8 | F8 | F17 | F26 |

The Shift counts at the moment the key goes down; with both Shifts down,
Shift2 wins. Letting a Shift go or pressing one while a key is held changes
nothing. On lists and text fields the keys keep their own meaning (the row
with that number, a digit); Shift1 there switches the letter case.

## Display detection

At start CS, D/C and SCK are held low, RST is pulsed and `0x3C` is probed on
I²C. An ACK means the JP1–JP4 jumpers route the panel to I²C (CS and D/C stay
low, D/C = SA0). No ACK: SPI2, mode 0, 8 MHz. The panel uses the internal
charge-pump settings of `v1a/oled.md` (`81 CF`, `D9 F1`). The panel is
switched off before deep sleep. **Rotate 180°** on the provisioning page
(J9 mounted the other way) applies after a restart.

## Build and first flash (USB Serial/JTAG)

```bash
make flash PACK_MAH=1200            # rev1, Li-Po (Akyga 1200 mAh); innCraft: PACK_MAH=1440
make flash VARIANT=longfred-v1a-rev2  # rev2 board (corrected J6)
make flash POWER=aaa                # 3×AAA, jumpers JP6 / JP7 on AAA
make flash CHARGE_C=0.9             # only for packs rated ≥ 1C (charger caps 960 mA)
make flash BATTERY_FACTOR=1.72      # ADC scale from the `suggested_factor` log line
make flash WIFI_TX_LIMIT=1          # cap Wi-Fi TX power at 16 dBm (off by default)
```

The AAA image has no charger driver and shows no charging state; with the
jumpers on AAA the charger is not powered from the cells. Do not flash the
Li-Po image with the jumpers on AAA or the other way round: the percent curve
would be wrong (and the Li-Po image reports I²C errors from the unpowered
charger).

Fallback for a board that does not enumerate: TP3 (`/BOOT`, GPIO9) to GND
during reset. Later updates: Soft-AP `longfred_prog_XXXXXX` or Extras →
Firmware update ([provisioning.md](../provisioning.md)).

## Bring-up checklist

Plan v1a §5, stages V0–V9. In short:

1. `espflash board-info` (ESP32-C6, 8 MB); log `board variant: longfred-v1a-rev1` (or `-rev2`).
2. I²C devices answer: `0x20`, `0x21`, `0x6B` (and `0x3C` with J10 in I²C mode).
3. All keys, joystick directions, lever forward / centre / reverse; EStop from
   GPIO15 and from U5 (a spike shorter than 10 ms does not trigger).
4. One encoder detent = one speed step.
5. J10 in SPI and in I²C, J9 with rotation.
6. Charger first on a bench supply instead of the cell: contract registers,
   VREG 4.112 V, ICHG for `PACK_MAH`; CC: 500 mA / 1.5 A ports.
7. ADC at 3.35 / 3.70 / 4.10 V; set `BATTERY_FACTOR`.
8. Deep sleep: panel dark, no spurious wake in 1 h, sleep current.
