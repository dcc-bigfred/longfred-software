# LongFred — Architecture

LongFred is a wireless physical DCC throttle for [BigFred](../bigfred)
command stations (and generic WiThrottle / Z21 servers). It runs on
ESP32-C6 as `no_std` embassy firmware: keypad or expander input, a
host-testable UI crate, and protocol adapters that never open sockets.

This document is the canonical architecture reference.
Hardware details live in [`docs/hardware/`](docs/hardware/); Soft-AP
provisioning in [`docs/provisioning.md`](docs/provisioning.md);
historical designs in [`docs/plans/`](docs/plans/).

---

## 1. Assumptions

1. **No `alloc` in proto and UI.** Those crates are `#![no_std]` with
   `heapless` storage. Firmware may use a bounded embassy-net heap
   (`esp_alloc`, 72 KiB) for the TCP/IP stack only.
2. **Embassy tasks, static channels.** Cross-task communication is
   `embassy_sync` `Channel` / `Watch` / `Signal` with compile-time
   depths. No `std::thread`, no unbounded queues.
3. **Domain is protocol-blind.** `domain::task` speaks `Intent`,
   `ClientCommand`, and `ServerEvent`. It MUST NOT match on `Protocol`
   identity except where pairing HTTP is gated by `caps().supports_pairing()`.
4. **Ask capabilities, not identity.** UI and domain consult
   `ProtocolCaps` (`supports_source`, `supports_pairing`, `transport`,
   `mdns_service`). The sole `match` on `Protocol` variants in proto is
   `Protocol::info()`. Adapter construction in `net/session.rs` is the
   documented firmware identity boundary.
5. **One NVS sector.** Persist is a tagged binary record (`MAGIC` +
   version + tags) in a single flash sector. Older versions decode with
   defaults. Since v6, tags `>= 12` are TLV (`tag, len, payload`): unknown
   ones are skipped, so a downgrade keeps the settings it understands.
6. **Hardware variants are compile-time features, queried as capabilities.**
   `variant-longfred-v1a-rev1` (default) / `variant-longfred-v1a-rev2`
   (each implies the family feature `variant-longfred-v1a`) and
   `variant-markwtech-v1-1` (implies `variant-markwtech`) are mutually
   exclusive. A board revision only names itself and gives what differs
   (`board/variants/longfred_v1a/rev*.rs`); everything else is the family's. Those feature
   names appear only under `crates/firmware-*/src/board/variants/`. A
   board feature enables capability features (`expander-tca9555`,
   `display-autodetect`, `estop-pin`, `power-lipo`, …) and drivers are
   gated by those, never by a board name; build options such as
   `power-aaa` or `wifi-tx-limit` are capability features too.
   The chip crate registers the board at boot
   (`board::platform::register`); shared code in `longfred-app` asks
   `board::platform::variant()` (`has_keypad`, `has_oled()`,
   `encoder_detent_steps`) and never names a variant or a feature
   (`scripts/check-variant-cfgs.sh`). Drivers shared by several boards
   (TCA9555, SGM41511, panel transports, debounced buttons) live in
   `longfred-app`, generic over embedded-hal.
7. **Closed protocol set, enum dispatch.** WiThrottle, Z21, BigFred and
   LocoNet are known at compile time. `Adapter` is an enum; no `dyn`, no `Box`
   ([CODING-GUIDELINES.md](CODING-GUIDELINES.md) §8.2). It holds the protocols of
   the IP session; the LocoNet session owns its `LnAdapter`, so neither session
   keeps room for the other one's state.
8. **Host-testable core.** `longfred-proto`, `longfred-ui` and
   `longfred-build-support` run unit and integration tests on
   `x86_64-unknown-linux-gnu`. `longfred-app` and the chip crates are
   `cargo check` / clippy on the MCU target.

### Reliability (connection and pairing)

The throttle fights to stay driving. Manual pairing is a last resort.

1. **Stay connected.** TCP keepalive (`TCP_KEEPALIVE_S`) and a 15 s
   socket timeout detect dead links. WiThrottle reconnect uses bounded
   backoff (`RECONNECT_MIN_MS` … `RECONNECT_MAX_MS`). After a transport
   reconnect the domain reacquires session locos
   (`RESTORE_ACQUIRED_LOCOS`) so speed/functions resume without a roster
   pick.
2. **Pair automatically.** On every connection to BigFred the handset
   registers with its saved login and PIN, or else with the saved pairing
   code. `HMNot paired` is a pairing signal, not an error overlay: it starts
   the same request. The code screen opens by itself only when neither is
   saved. The rules are in `domain/registration.rs` (`Registration`,
   I/O-free): one request at a time, pauses of 5 s to 60 s, and refused
   credentials are not sent again. All handsets of a user share the server's
   count of failed logins.
3. **Long paired sessions.** BigFred keeps each handset session for
   ~3 days of idle time, refreshed on activity. A user may have many
   handsets at once; each is known by its UUID, made on the first start.
   A handset that was unpaired in the web UI pairs again only when its
   operator drives or reconnects. After a new pairing the locos start
   from speed 0, as the server stopped them with the old session.
4. **Sticky credentials.** Login and PIN survive every error; only the
   operator changes them, in provisioning. A pairing code is saved once it
   worked and dropped when the server refuses it.
5. **Minimise drive interruptions.** Auto-pair uses an overlay on the
   current screen (not `PairingWait`). After pairing succeeds, the
   domain retries acquire of the locos already on the throttle.

---

## 2. Coding Rules

How we grow the code. Allocation, errors, and API shape are specified in
[CODING-GUIDELINES.md](CODING-GUIDELINES.md); the points below are the
review filter for structure and dispatch. They complement §1.3–1.4 and
§1.7.

1. **No God-structs.** Do not pile unrelated concerns into one type
   (protocol, UI, persist, HAL, “and the rest”). Split along domain
   boundaries: modules and types that own one job (`caps`, `catalog`,
   `adapter`, a screen, an embassy task). A coordinator struct MAY hold
   the live slice of one domain; it MUST NOT become a dumping ground for
   every field and `match`.

2. **Ask capabilities, not identity.** Avoid `if` / `match` ladders on
   concrete variants (`Protocol`, board id, screen) to choose behaviour.
   Prefer a trait (`ProtocolSpec`, `Screen`, `NavProfile`) with one
   implementation per variant, and a capability query on that
   implementation (`ProtocolCaps::supports_pairing`, `supports_source`,
   `transport`). That is the Rust stand-in for “does this object offer
   this feature?” — not Java `instanceof` and not `dyn Any` downcasts.
   The protocol set is closed and known at compile time: dispatch with
   an enum (`Adapter`), not `dyn Trait` or `Box`
   ([CODING-GUIDELINES.md](CODING-GUIDELINES.md) §8.2). The sole
   identity `match` on `Protocol` in proto remains `Protocol::info()`.

3. **Follow the coding guidelines.** New and changed code MUST follow
   [CODING-GUIDELINES.md](CODING-GUIDELINES.md): heapless / bounded
   storage, typed errors, no `unwrap` on recoverable paths, explicit
   ownership, enum or static dispatch in proto and UI.

---

## 3. High-level architecture

```mermaid
flowchart TB
    subgraph Inputs["board input tasks"]
        Keypad["keypad / GPIO nav"]
        Enc["encoder"]
        Exp["TCA9555 expanders"]
        Extra["extra buttons"]
        Keypad --> Raw["RAW_CHANNEL"]
        Enc --> Raw
        Exp --> Raw
        Extra --> Raw
        Raw --> Map["input::task → INPUT_CHANNEL"]
    end
    subgraph Domain["domain::task"]
        Interp["interpret Intent"]
        State["DomainState"]
        Interp --> State
        State -->|"ClientCommand"| Cmds["PROTO_COMMANDS"]
        State -->|"UiView"| View["UI_VIEW"]
    end
    subgraph Net["network tasks"]
        Wifi["wifi STA"]
        Mdns["mDNS discovery"]
        Sess["session TCP/UDP"]
        Handset["handset HTTP"]
        Prov["Soft-AP / STA HTTP"]
        Wifi --> STATE["STATE / CONN"]
        Mdns --> Found["FOUND_SERVERS"]
        Sess --> Ev["PROTO_EVENTS"]
        Handset --> PairRes["PAIRING_RESULT"]
    end
    subgraph Out["presenters"]
        Oled["OLED display"]
        Led["LED presenter"]
        View --> Oled
        View --> Led
    end
    Map -->|"InputEvent"| Domain
    Ev --> Domain
    PairRes --> Domain
    Found --> Domain
    STATE --> Domain
    Domain -->|"StorageCmd"| Stor["storage::task / NVS"]
    Stor --> Persist["PERSIST_LOADED"]
    Persist --> Domain
    Cmds --> Sess
```

Boot in `crates/firmware-esp32c6/src/bin/main.rs` initializes HAL, optionally
enters Soft-AP programming mode, then spawns wifi, mDNS, session,
handset HTTP, ping, storage, power, input, domain, and display tasks.

Start-up in the domain task is `domain/boot.rs` (`Boot`, I/O-free like
`LinkFsm`): the saved Wi-Fi network is joined behind the splash, and the saved
server is selected from the current state once the Wi-Fi is ready, never before
`SPLASH_MIN_MS` (1 s, the window to press STOP for programming mode). The
splash ends on the first session (or LocoNet) and lasts at most `SPLASH_MS`
(2 s); `domain::task` only carries out the `Boot` actions and tells the link
manager (`LinkCmd::BootDone`) when the splash is over.

The last locomotive is kept in NVS (`StorageCmd::SaveLocos`): the lead loco of
the current throttle slot, stored after it stayed selected for 2 s and only
with a session (`domain/last_loco.rs`). On the first session of a run it is
acquired like a manual pick (no speed command; on LocoNet through
`acquire_current_for_loconet`). A busy restored loco always asks before the
take-over, also on protocols that steal on their own.

Idle: after 5 min without input, if no acquired loco is moving, the
domain sets `DISPLAY_ON` false (OLED `DisplayOff` on variants that have
a panel). A later input wakes the panel without routing the event,
except Stop/EStop which still send track EStop. After 15 min without
input, if no acquired loco is moving, the domain EStops and signals
`SLEEP_CTRL` for deep sleep. A loco with speed > 0 keeps the panel on.

---

## 4. Workspace layout

```
longfred/
├── Cargo.toml                 # workspace
├── rust-toolchain.toml
├── Makefile                   # build / test / lint / size
├── ARCHITECTURE.md            # this file
├── CODING-GUIDELINES.md
├── README.md
├── partitions.csv
├── docs/
│   ├── hardware/              # per-variant board notes
│   ├── provisioning.md
│   └── plans/                 # historical designs
├── .github/workflows/{ci,release}.yml
└── crates/
    ├── proto/                 # wire + persist + catalogues, LocoNet codec (no I/O)
    ├── ui/                    # screens, router, view, OLED framebuffer, QR (no HAL)
    ├── app/                   # shared firmware logic: domain, sessions, storage/power state (no HAL)
    ├── build-support/         # build.rs helpers: validated LONGFRED_* overrides
    ├── wpa/                   # WPA2-PSK handshakes (station + Soft-AP), no_std
    ├── firmware-esp32c6/      # ESP32-C6 boards: HAL, esp-radio Wi-Fi, NVS, drivers
    ├── firmware-linux/        # `longfred-emu`: the handset on Linux (modelled chips, SDL2 window, passt)
    └── firmware-lpc55/        # LongFred v1b (LPC55S69): separate workspace, embassy-nxp from git
```

`crates/firmware-lpc55` is excluded from the root workspace: it patches every
embassy crate to the git revision of `embassy-nxp` (only one
`embassy-time-driver` may exist per build graph), which must not affect the
ESP32-C6 build. Build it with `make build-v1b` / `make size-v1b`. The USB0 device
driver lives in `crates/firmware-lpc55/src/board/usb0.rs`; still to come for v1b:
the USB1 host controller and the dongle driver on top of `longfred-aic8800` — see [docs/plans/v1b/software.md](docs/plans/v1b/software.md).

`crates/firmware-linux` is in the workspace `members` but not in
`default-members`, so a plain `cargo build` of the firmware does not need SDL2.
It is not a `variant-*` of the ESP crate: it has its own `main`, boots in the
order of `firmware-esp32c6/src/bin/main.rs` and chooses the board at run time
(`--board`). Run it with `make debug-run-linux`; see
[crates/firmware-linux/README.md](crates/firmware-linux/README.md).

`crates/proto/src` groups protocol code by directory: `withrottle/`,
`z21/`, `bigfred/`, `network/`. Shared types (`command`, `caps`,
`catalog`, `persist`, `adapter`) stay at the crate root.

---

## 5. Crate responsibilities

| Crate | Role | I/O? |
|---|---|---|
| **longfred-proto** | `ClientCommand` / `ServerEvent`, `Protocol` + `ProtocolSpec`, adapters, catalogues, persist codec, mDNS PTR helpers, Soft-AP JSON DTOs, BigFred handset API DTOs, LocoNet codec/adapter, USB Web Serial frames (`webserial`). `#![no_std]`, host-testable. | none |
| **longfred-ui** | Screens, router, `Intent` / `AppEvent`, i18n, nav profiles, OLED `UiView`. `#![no_std]`, `#![forbid(unsafe_code)]`. | none |
| **longfred-app** | Shared firmware logic: domain loop, TCP/UDP session, mDNS, handset HTTP (pairing, status reports), Wi-Fi state machine (`WifiControl`), storage task (`PersistBackend`), battery/sleep state, SGM41511 charger contract, LocoNet session, UI adapter, OLED renderer + SSD13xx driver over `PanelBus`, USB configuration link (`usbcfg`: settings, Wi-Fi blob store), driving lock-out after disturbances, `board::platform` registry, `system::reset`. `#![no_std]`, no HAL. | sockets (embassy-net) |
| **longfred-firmware-esp32c6** | ESP32-C6 boards: HAL init, esp-radio Wi-Fi (`EspWifi`), NVS backend, ADC, deep sleep, GPIO/I²C drivers, Soft-AP provisioning and OTA, variants. | I2C, GPIO, flash, ADC, radio |
| **longfred-firmware-linux** | The emulator `longfred-emu`: the same `longfred-app` on modelled chips instead of a HAL. Fake I²C (TCA9555 ×2, SSD1306, SGM41511) and pins that the real drivers talk to; a fake Wi-Fi (one network); a network through `passt` with an mDNS relay; programming mode's settings page on a loopback port; an SDL2 window with the handset and a script mode with PNG output. No chip-specific code of the ESP or LPC55 images runs in it. | window, files, `passt`, host sockets |
| **longfred-aic8800** | AIC8800 USB dongle host protocol: VID/PID allow-list, command frames, bulk-IN split, `TASK_DBG` boot messages (findings: `docs/plans/v1b/aic8800.md`). `#![no_std]`, host-testable. | none |
| **longfred-wpa** | WPA2-PSK key management: PMK/PTK, EAPOL-Key frames, 4-way and group handshakes for station and Soft-AP (v1b USB dongle). `#![no_std]`, host-testable. | none |
| **longfred-build-support** | `build.rs` helpers (battery factor, pack capacity, charge rate 0.5–0.9 C). | none |

**Dependency direction:** `proto` ← `ui` ← `app` ← `firmware-*`. Proto
depends on `heapless` and `serde`/`serde-json-core` only. Only the chip
crates talk to hardware.

---

## 6. Tasks and channels

Static embassy primitives in firmware. Depths are compile-time constants.

| Symbol | Kind | Direction | Payload |
|---|---|---|---|
| `INPUT_CHANNEL` | Channel | input map → domain | `InputEvent` |
| `RAW_CHANNEL` | Channel | board tasks → input map | raw key/encoder |
| `PROTO_EVENTS` | Channel | session → domain | `ServerEvent` |
| `PROTO_COMMANDS` | Channel | domain → session | `ClientCommand` |
| `SERVER` | Watch | UI/domain → session | `Option<ServerEndpoint>` |
| `CONN` | Watch | session → domain/UI | `ConnState` |
| `STATE` | Watch | wifi → UI + mDNS | `NetStatus` |
| `DEVICE` | Watch | domain → session | `DeviceIdentity` |
| `FOUND_SERVERS` | Signal | mDNS → domain/UI | `Vec<WitServer>` |
| `MDNS_CTRL` | Channel | domain → mDNS | rescan token |
| `WIFI_CTRL` | Channel | domain → wifi | scan / connect / disable / enable (LocoNet parks the radio) |
| `WIFI_SCAN` | Signal | wifi → UI | `Vec<SsidInfo>` |
| `WIFI_HOSTNAME` | Watch | boot → wifi | hostname |
| `PAIRING_CTRL` | Channel | domain → handset HTTP | `PairingRequest` |
| `PAIRING_RESULT` | Channel | handset HTTP → domain | `PairingResult` |
| `STORAGE_CTRL` | Channel | domain → storage | `StorageCmd` (settings, last loco `SaveLocos`) |
| `STORAGE_ACK` | Signal | storage → domain | persist ok |
| `PERSIST_LOADED` | Watch | storage → domain | `PersistRecord` |
| `UI_VIEW` | Watch | domain → display | `UiView` |
| `DISPLAY_ON` | Watch | domain / sleep → display | OLED panel on/off |
| `DISTURBANCE` | Signal | drivers (I²C errors, later USB/BOD/LocoNet) → domain | time of the last disturbance; 100 ms speed/direction lock-out |
| `BATTERY` | Watch | ADC → UI | sample |
| `SLEEP_CTRL` | Signal | domain → sleep | reason |
| `PING` | Watch | ping → UI | `PingStatus` |
| `PING_ENABLE` | Watch | domain → ping | Diagnostics visible |

---

## 7. Data flows

```mermaid
flowchart LR
    In["InputEvent"] --> Router["ui::Router"]
    Router --> Intent["Intent"]
    Intent --> Dom["domain::interpret"]
    Dom --> Cmd["ClientCommand"]
    Cmd --> Adp["Adapter::encode"]
    Adp --> Wire["TCP or UDP bytes"]
```

```mermaid
flowchart LR
    Bytes["socket bytes"] --> Adp["Adapter::decode"]
    Adp --> Ev["ServerEvent"]
    Ev --> Dom["DomainState::apply_event"]
    Dom --> View["UiView"]
    View --> OLED["display / LEDs"]
```

1. Input tasks publish raw events; `input::task` maps them through the
   board descriptor into `InputEvent`.
2. `domain::task` feeds events into `longfred-ui` `Router`, collects
   `Intent`s, and turns them into `ClientCommand`s (acquire, speed,
   function, power, pair, …).
3. `net/session.rs` waits for `SERVER`, optionally HTTP-probes BigFred,
   builds an `Adapter`, and runs TCP or UDP from `caps().transport`.
4. Decoded `ServerEvent`s update `DomainState` (roster, slots, track
   power, pairing). The domain publishes `UiView` for the OLED task.

---

## 8. Protocol layer

Each protocol module implements `ProtocolSpec` with a `const INFO:
ProtocolInfo` (caps, HTTP probe, display name, glyph). `Protocol` is
only the NVS/wire identity (`as_u8` / `from_u8`). Accessors
`caps()`, `probe()`, `display_name()`, `glyph()` go through
`Protocol::info()`.

| | WiThrottle | Z21 | BigFred |
|---|---|---|---|
| `ServerRoster` | yes | no | yes |
| `StaticRoster` / `AddressOnly` | yes | yes | yes |
| steal / dead-man / fn labels | yes | no | yes |
| pairing | no | no | yes |
| transport | TCP | UDP | TCP |
| default port | 12090 | 21105 | 12090 |
| mDNS | `_withrottle._tcp` | `_z21._udp` | same as WiThrottle |
| probe | none | none | `GET /api/v1/version` expects `"product":"bigfred"` |

`BigFredAdapter` wraps a `WtAdapter` and recognises the "Pair with BigFred"
roster and the `Paired as …` message. Drive traffic is WiThrottle; pairing
goes over HTTP, port 8080, in a task of its own (`net/handset_http.rs`) so the
session loop stays live:

| `/handsets-api/v1/remotes/…` | When | Sends |
|---|---|---|
| `register` | connected or not paired, login and PIN saved | UUID, port, login, PIN |
| `pair-with-code` | the same without an account, or a code was typed | UUID, port, code |
| `report` | right after either, then every `HANDSET_REPORT_PERIOD_S` (60 s, `config/network.rs`) | battery, charger, Wi-Fi link, IP settings, roaming; never a password |

Reports use the token from the registration. They run in the same task, hence
one socket; a pairing request interrupts a report. They stop when the server
refuses one, when the connection ends and on LocoNet. BigFred without this API
is too old: the handset says "Update BigFred". The API is documented in the
`bigfred` repository, `docs/handsets.md`.

**Locomotive catalogues.** `LocoSource` is `ServerRoster`,
`StaticRoster`, or `AddressOnly`. `RosterMode` (`Auto` / `Static` /
`AddressOnly`) is the persisted preference. `catalog::resolve_effective`
picks a source the live protocol can honour; fallback is always
`AddressOnly`. After connect, WiThrottle/BigFred wait
`ROSTER_BURST_TIMEOUT_MS` (3 s) for a live roster before treating
`ServerRoster` as unavailable. HUD Menu Left/Right walk the effective
catalogue (`neighbour_index`). LongFred drives a single loco per throttle
slot — every acquire releases the slot first, so `*` on the wire always
means that one loco. Consists (MU) are BigFred's responsibility, not the
handset's.

Invariant, enforced by a host test: every protocol’s mask includes
`StaticRoster | AddressOnly`.

---

## 9. Persistence

One flash sector, codec in `crates/proto/src/persist.rs`.

- `MAGIC = 0x4C46_5031` (`LFP1`), `VERSION = 5`.
- Tagged fields: credentials, static roster, network (DHCP/static IP),
  device name, UUID (tag 17), hostname, language, programming-mode flag, BigFred
  login/PIN/pairing code, roster mode, last server.
- Older versions decode; missing tags get defaults (pairing code empty,
  `RosterMode::Auto`).
- Soft-AP JSON (`network/provisioning.rs`) maps the same fields so NVS,
  the programming page, and OLED extras stay aligned.

See [docs/provisioning.md](docs/provisioning.md) for the Soft-AP
workflow.

---

## 10. Board variants

| Feature | Display | Input |
|---|---|---|
| `variant-longfred-v1a-rev1` (default) | J10 / J9 OLED 128×64, SPI or I²C (autodetected) | TCA9555×2 + encoder + EStop pin + 3-position lever; J6 joystick mirrored (common on U6.P11, read as a switch common) |
| `variant-longfred-v1a-rev2` | as rev1 | as rev1, corrected J6 footprint |
| `variant-markwtech-v1-1` | 2.42" OLED | 3×4 keypad + extra tact cluster + encoder (TinyC6; implies `variant-markwtech`) |

Capability features of `firmware-esp32c6` (enabled by the board feature):

| Feature | Driver | Boards |
|---|---|---|
| `expander-tca9555` | `input/expanders.rs` → `longfred_app::input::tca9555` | v1a |
| `estop-pin` | `input/estop.rs` → `longfred_app::input::buttons` | v1a |
| `display-autodetect` | SPI2 / I²C probe in `ui/display.rs` → `longfred_app::ui::panel::AutoPanel` | v1a |
| `keypad-matrix`, `gpio-buttons` | `input/keypad.rs`, `input/extra_buttons.rs` | MarkWTech |
| `power-lipo` | `power/lipo.rs`: SGM41511 + USB-C CC | v1a |
| `power-vbus-pin` | `power/vbus_pin.rs`: USB presence on a GPIO | MarkWTech |
| `power-aaa` (build option) | `power/aaa.rs`: replaces the board's source | v1a (`POWER=aaa`) |
| `wifi-tx-limit` (build option) | TX power cap in `net/wifi.rs` | any (`WIFI_TX_LIMIT=1`) |

The power source is a `longfred_app::power::source::PowerSource`
(curve + USB flag); each image links one. The board constants the drivers
need (GPIO numbers, ADC pin types, maps, panel profile) are re-exported by
`board::pins` from the active variant module.

The chip-independent part of the MarkWTech board (`MarkwtechSurface`, its
descriptor and the keypad / extra-button maps) is
`longfred_app::board::surfaces::markwtech`; the ESP variant module re-exports
it and keeps the pins and drivers. The Linux emulator uses the same surface
and the LongFred one, so a button reaches `InputEvent` through the code that
runs on the handset (`--board longfred-v1a-rev1|longfred-v1a-rev2|markwtech-v1-1`;
MarkWTech has no expanders and no charger chip on the emulated bus).

Nav profiles (`LONGFRED` / `MARKWTECH`) live in `longfred-ui` so host
tests can drive both layouts. Firmware picks one from `has_keypad`
(`HintSet`), not from the Cargo feature name.

`cfg(feature = "variant-…")` is confined to `board/variants/`.
`scripts/check-variant-cfgs.sh` fails the build if a `variant-` name
shows up anywhere else under `crates/firmware-*/src`, or if
`crates/app` uses a Cargo feature other than `brief-log`.

---

## 11. Tests and CI

Local:

```bash
make lint          # rustfmt --check + clippy (ui, Wi-Fi crates, image tool, emulator) + variant-cfg guard
make test          # host tests of every crate, incl. the emulator and ui release-assertions
make build VARIANT=markwtech-v1-1
make debug-run-linux EMU_ARGS="--board markwtech-v1-1"   # the emulator (needs libsdl2-dev)
```

CI (`.github/workflows/ci.yml`): host tests for proto, build-support, app and
the Wi-Fi crates; the emulator's tests (`libsdl2-dev` and `passt` installed,
user namespaces allowed, `LONGFRED_REQUIRE_NET_TESTS=1` so a skipped network
test fails) and its release build; rustfmt; clippy for proto and for the
emulator (`-D warnings`); a check that `variant-` feature names stay inside
`board/variants/` (`scripts/check-variant-cfgs.sh`); then clippy +
release build per image (`longfred-v1a-rev1`, `longfred-v1a-rev1-aaa`,
`longfred-v1a-rev2`, `longfred-v1a-rev2-aaa`, `markwtech-v1-1`; clippy
also `longfred-v1a-rev1` with `wifi-tx-limit`), then
ESP32-C6 flash/RAM budget (`scripts/check-esp32c6-size.sh`).

The emulator's tests drive the real `longfred-app` drivers against the
modelled chips, and run whole scenarios from scripts (first boot, joining a
network through `passt`, a WiThrottle handshake, programming mode's settings
page). They cannot show radio, bus timing or MCU memory use; that stays with
the boards.

---

## 12. Limitations / future

- Handset HTTP is a dedicated embassy-net task; the stack
  socket budget (`NET_SOCKETS`) must cover session + HTTP + Soft-AP/OTA
  together.
- BigFred is tagged from mDNS TXT (`layoutId` + `commandStationId`); an
  HTTP probe on remaining WiThrottle hits is the fallback. There is no
  `_bigfred._tcp` service. The OLED list sorts BigFred first and shows
  `{layoutName}/BigFred` when TXT `layoutName=` is present.
- Historical loco-source and pairing design:
  [docs/plans/loco_sources_and_bigfred_pairing_55b0060a.md](docs/plans/loco_sources_and_bigfred_pairing_55b0060a.md).
  Z21 adapter introduction:
  [docs/plans/z21_protocol_abstraction_17b86eaa.md](docs/plans/z21_protocol_abstraction_17b86eaa.md).
