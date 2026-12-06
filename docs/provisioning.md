# LongFred programming / pairing mode

All hardware variants share the same Soft-AP provisioning API. Firmware can also be uploaded over HTTP while the throttle is already on the layout Wi‑Fi (STA), from the Extras menu.

## Entering Soft-AP mode

On OLED variants, **Stop during the 2 s boot splash** also enters programming mode (in addition to the 8 s chord).

| Variant | Chord (hold 8 s) | Boot splash Stop | Auto if no Wi‑Fi creds |
|---------|------------------|------------------|------------------------|
| longfred-v1a | Shift1 + Back (Back maps to Stop) | yes | no |
| markwtech-v1.1 | `*` + Stop | yes | no |

Firmware sets `programming_mode` in NVS and soft-resets (except auto-pair at boot, which skips STA bring-up).

On OLED variants the Soft-AP UI has these steps:

1. SSID (`longfred_prog_XXXXXX`), the Wi-Fi password and “connected?” — **left** cancels (clears the flag and reboots to normal boot), **right** continues.
2. *(128×64 only)* QR code to join the Soft-AP (`WIFI:T:WPA;S:<ssid>;P:<password>;;`, phone camera) with the password next to it.
3. `http://192.168.4.1/` — 128×64 shows a QR code with the URL under it; 128×32 shows the URL only.

**Left** returns to the previous step. **Stop** / **E-Stop** exits from any step.

## Network (Soft-AP)

| Setting | Value |
|---------|-------|
| SSID | `longfred_prog_XXXXXX` (6-char MAC suffix) |
| Security | WPA2-PSK. Password: 8 characters `[a-z0-9]`, generated on first boot and stored in NVS (`TAG_AP_PSK`); shown on the OLED. **Extras → New AP password** generates a new one. If NVS holds no valid password the AP starts open (logged as a warning). |
| AP IP | `192.168.4.1/24` (ESP-IDF Soft-AP default, same as WiFred) |
| DHCP | pool `192.168.4.50`–`192.168.4.200`, lease ~1 h, gateway/DNS `192.168.4.1` |

`192.168.4.2` is **outside** the DHCP pool so `wireless-programmer` can keep using that static address.

### Phone / laptop

1. Join `longfred_prog_XXXXXX` with the password from the OLED (or scan the QR code on step 2)
2. Wait for DHCP (or set a static IPv4 in `192.168.4.0/24`, not `.1` / `.2`)
3. Open `http://192.168.4.1/`

### wireless-programmer

Assigns `192.168.4.2/24`, talks HTTP to `192.168.4.1:80` (driver id `longfred`). **Since the Soft-AP uses WPA2 it needs the password shown on the OLED**; versions that associate open no longer connect.

## Firmware update over HTTP

Use the **app image** (`*.app.bin` from CI — `espflash save-image` **without** `--merge`). Merged flash dumps are rejected.

The first install of the dual-slot partition table (`partitions.csv`) must be done over **USB** (`espflash flash`, or `wireless-programmer update-firmware --mode usb`). Later updates can use HTTP OTA or USB.

```bash
# First install (ELF + partition table), or a merged `.bin` from CI:
wireless-programmer update-firmware --mode usb --port /dev/ttyACM0 \
  --file dist/longfred-markwtech-v1-1-esp32c6.elf --partition-table partitions.csv
```

```bash
curl -T dist/longfred-markwtech-v1-1-esp32c6.app.bin \
  http://192.168.4.1/api/v1/firmware
```

### Soft-AP path

Upload from the pairing page or `POST /api/v1/firmware`. After a successful write the device reboots **back into Soft-AP** (`programming_mode` stays set) so you can confirm the new version.

### STA / LAN path

**Extras → Firmware update** (encoder; digits 0–9 stay on the other extras items). OK toggles HTTP on the layout IPv4, port 80. The device announces `_longfred-ota._tcp.local`. Open `http://<sta-ip>/` and upload `.app.bin`. **Back** (and sleep) turn HTTP and mDNS off. After STA OTA the device reboots onto layout Wi‑Fi (`programming_mode` stays false).

## HTTP API

### `GET /`

Static HTML configuration page (inline CSS/JS), including firmware file upload.

On STA this page is served only while Firmware update HTTP is enabled. `PUT` settings and `POST …/programming-mode/off` are Soft-AP only.

### `GET /api/v1/settings`

Returns device info (including `device.variant` and `firmware.version`), Wi‑Fi SSIDs plus the last-used `wifi.password`, BigFred login and PIN (`bigfred.pin`, `pin_set` remains for compatibility), roster, roster mode, `display_rotate_180` (panel mounted upside down).

### `PUT /api/v1/settings`

Soft-AP only. Partial JSON body:

```json
{
  "wifi": { "ssid": "layout", "password": "secret" },
  "bigfred": { "login": "user", "pin": "1234" },
  "rosterMode": "static",
  "roster": [{ "addr": "3", "name": "SHUNT" }],
  "display_rotate_180": true
}
```

All top-level fields optional. Persisted to NVS. `display_rotate_180` takes
effect after the next restart.

> **Note:** the server requires a `Content-Length` header and does **not**
> support `Transfer-Encoding: chunked`. Settings bodies are limited to 1536 bytes
> (`400 body too large`). Firmware upload streams the body and is not subject to
> that cap (timeout ~120 s; image must fit the inactive OTA slot, 0x3C0000 bytes).

### `POST /api/v1/firmware`

Raw `application/octet-stream` ESP32-C6 **app** image (`Content-Length` required). Validates header magic `0xE9` and chip id `0x000D`, writes the inactive OTA slot, responds 200, then soft-resets.

### `POST /api/v1/programming-mode/off`

Soft-AP only. Clears the programming flag, responds 200, soft-resets after ~500 ms.

## Cancel on device

On OLED variants, **left** on the first Soft-AP screen (or **Stop** / **E-Stop** on any screen) clears the flag and reboots into normal operation. **Right** steps through the join QR (128×64) and the URL / QR.

## USB configuration (LongFred v1b)

v1b also exposes a USB CDC-ACM serial port on its USB-C connector (USB0). The page
[`tools/webserial/index.html`](../tools/webserial/index.html) (Chrome / Edge, served over
`https://` or `http://localhost`) talks to it with Web Serial. It does not need programming
mode, and it can:

- read and change the same settings as `GET` / `PUT /api/v1/settings`;
- generate a new Soft-AP password and set the display rotation;
- upload the firmware of the USB Wi-Fi module (AIC8800, RTL8811AU, RTL8852BU), checked with SHA-256 before it is accepted;
- upload the driver overlay of the `longfred-v1b-ax` image (`longfred-v1b-ax.ovl`, needed after
  flashing that image over ISP or SWD; `BlobBegin` with `chip` 0x40, stored in a U2 slot that the
  running image does not use);
- restart the handset into the NXP ROM bootloader for a firmware update (`blhost` / SPSDK).

Wire format: `crates/proto/src/webserial.rs` (COBS frames with a CRC-16; a request/response pair per
`seq`).
