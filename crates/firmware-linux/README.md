# longfred-emu: the LongFred throttle on Linux

`longfred-emu` runs the real firmware logic of the handset (`longfred-app`:
domain loop, sessions, UI, storage, power state, the drivers for the TCA9555
expanders, the SSD1306 OLED and the SGM41511 charger) on modelled chips, on
your computer. A window shows the handset: the OLED, the knob, and every
button, clickable. Nothing is flashed, and no radio is involved.

It is for working on the UI and the protocol code without a board, and for
tests that drive the whole handset from a script (`--headless --script`).

Boards: `longfred-v1a-rev1` (default), `longfred-v1a-rev2`, `markwtech-v1-1`.

## Requirements

- Linux, x86_64, Rust (the toolchain of `rust-toolchain.toml`).
- SDL2 development files for the window: `libsdl2-dev` (Debian, Ubuntu),
  `sdl2` (Arch). The emulator links SDL2 even when you run it `--headless`.
- [`passt`](https://passt.top/) for the network (any recent version with
  `--one-off`). It is optional: without it the emulator still runs, says so,
  and has no network. Install it from your distribution (`apt install passt`,
  `pacman -S passt`) or point to a binary with `--passt <file>`.
- For the network tests of the crate: user namespaces (`unshare -Urn`) and
  `ip` (iproute2). On Ubuntu 24.04 an AppArmor setting restricts them:
  `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`.

## Run

```bash
make debug-run-linux                                   # LongFred v1a rev1, a window
make debug-run-linux EMU_ARGS="--board longfred-v1a-rev2 --scale 3"
make debug-run-linux EMU_ARGS="--board markwtech-v1-1"
make debug-run-linux EMU_ARGS="--server localhost:12090"   # select a WiThrottle server
make debug-run-linux EMU_ARGS="--server localhost:21105/z21"
make debug-run-linux EMU_ARGS="--ssid home --psk secret123 --battery 15 --usb"
make run VARIANT=linux-amd64                           # the same
cargo run -p longfred-firmware-linux --target x86_64-unknown-linux-gnu -- --help
```

The settings are kept in `$XDG_STATE_HOME/longfred-emu/<board>.bin`
(`~/.local/state/...`); delete the file for a first boot, or give another one
with `--state <file>`. The window shows
`--scale` pixels per unit of the picture (one OLED pixel): 2 by default, which
is 336 x 636; `--scale 3` or `4` is larger, and cut down to what fits the screen.

First boot: pick the language, then the Wi-Fi network. The emulator offers one
network, `test` (`--ssid`), with the passphrase `12345678` (`--psk`). The
passphrase is typed with the knob: on v1a, turn it 28 detents for `1` and move
the cursor with the joystick right; on MarkWTech the same with the Right
button, and `#` or Menu to accept.

### Keys

| Key | LongFred v1a | MarkWTech |
|---|---|---|
| arrows, Enter | joystick, push | Left / Right = Menu left / Menu right |
| `0`-`8` | F0-F8; with Shift1 F9-F17, with Shift2 F18-F26 | keypad digits (`0`-`9`) |
| `-`, `=` | | `*`, `#` |
| Esc | Back | Back |
| Space | EStop | Stop |
| `M` | Menu | Menu |
| Left / Right Shift | Shift1 / Shift2 | |
| PgUp / PgDn, mouse wheel | knob turn | knob turn |
| `E` | knob push | knob push |
| `Z` / `X` / `C` | lever reverse / middle / forward | |
| `U` | USB plugged / unplugged | USB plugged / unplugged |
| `P` | PNG of the OLED to `longfred-emu-<time>.png` | same |

Programming mode by hand: hold Shift1 + Back (v1a) or `*` + Stop (MarkWTech)
for 8 seconds, or press EStop / Stop during the boot splash (1 to 2 seconds; it
ends early once the handset is connected to its server).

### Mouse

- Left button holds a button as long as it is down; letting go outside the
  button releases it too.
- A Shift stays down after a click and is released by the next one, so it can
  be combined with another button (Shift1, then F2). The Shift keys of the
  keyboard work as long as they are held.
- Right button latches a button down (an orange ring), and the next right
  click lets it go. Latches survive losing the window focus, everything else
  held is released then.
- The knob: the mouse wheel anywhere in the window, or drag round the knob.
  One detent per 12 degrees, 30 per turn. A click without a drag is the knob
  push. The pointer line follows every turn, from the keyboard or a script too.
- v1a: click the left, middle or right part of the lever; the joystick has
  four directions and a centre.
- A button held by a key and by the mouse is released only when both let go.

A blue ring marks a button that is down. The LED D3 ("Charge") follows the
charger model: red while charging, green when full
(with USB), off without USB.

## Script

`--script <file>` (or `-` for standard input) runs commands, one per line
(`#` starts a comment). The whole file is checked first: an unknown command or
button, or one the board does not have, is an error with a line number.

```text
tap <button> [ms]     press, hold (default 120 ms), release
press <button>        hold down
release <button>
latch <button>        flip the right-click latch
enc <+-n>             turn the knob n detents
lever <fwd|mid|rev>   (v1a only)
usb <on|off>
wait <ms>
shot <file.png>       the OLED only
panel <file.png>      the whole handset, as the window shows it
quit
```

Buttons: `up down left right push menu back estop` (alias `stop`) `shift1
shift2 encoder f0`-`f8` on v1a; `0`-`9 star hash left right stop back menu
encoder` on MarkWTech. `--headless` runs without a window and exits after the
script (or at `quit`). Example, from the first boot to a screenshot:

```bash
printf 'wait 3000\ntap f0\nwait 2500\nshot /tmp/ssids.png\nquit\n' > /tmp/first.script
cargo run -p longfred-firmware-linux --target x86_64-unknown-linux-gnu -- \
  --headless --script /tmp/first.script --state /tmp/first-boot.bin --no-net
```

Wait about 3 seconds before the first press: during the boot splash a press of
EStop / Stop starts programming mode.

## Network

With `passt` the handset gets `10.0.2.15/24`; the gateway `10.0.2.2` is this
computer (a server on `localhost` is reached there; `--server localhost:...`
does the translation). mDNS questions of the handset are relayed to your local
network and the answers come back, so servers on the LAN are listed as on the
real handset. `--no-net` starts no `passt` at all.

### Programming mode and its port

In programming mode the handset serves its settings page. There is no
Soft-AP here; instead the page is on this computer: `passt` forwards a
loopback port to port 80 of the handset. The address is logged and shown in
the window title:

```
programming mode: http://127.0.0.1:8080/
```

The port is 8080, or the next free one; `--prog-port <port>` asks for one
(and fails when it is taken). Only `127.0.0.1` is bound, because the page
shows and accepts Wi-Fi passphrases. Without `passt`, or with `--no-net`, the
wizard on the OLED runs and a warning says the page is not available. Leave
programming mode with the page, or with Back / EStop on the OLED.

## What the emulator does not do

- No radio: one fake Wi-Fi network; no Soft-AP, no DHCP server for it.
- No timing of the buses, no memory or stack use of the MCU, no chip-specific
  drivers (`firmware-esp32c6`, `firmware-lpc55`): what the ESP image's own pin,
  ADC and flash code does is not run. LocoNet and USB are not emulated.
- No firmware upload through the settings page and no OTA: the page refuses it,
  and OTA is only logged.
- The OLED is on I²C only (no SPI panel); no speed potentiometer.
- ICMP ping through `passt` works only where the host allows unprivileged ping
  (`net.ipv4.ping_group_range`).
- Deep sleep stops the emulator until the knob push, then it restarts.

## Tests

```bash
cargo test -p longfred-firmware-linux --target x86_64-unknown-linux-gnu
```

The network tests (`tests/withrottle.rs`, and the mDNS one) run in a network
namespace of their own and never touch your network. Without `passt` or
namespaces a test says so and passes; with `LONGFRED_REQUIRE_NET_TESTS=1` (CI
sets it) that is a failure.
