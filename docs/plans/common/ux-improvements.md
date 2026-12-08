# UX improvements

What changed for the person holding the handset, why, and where it is in the code. Applies to every board unless a section says otherwise. Started 2026-12-07.

| # | Change | Date | State |
|---|---|---|---|
| 1 | [Connect behind the splash](#1-connect-behind-the-splash) | 2026-12-07 | on `main`, not measured on hardware |
| 2 | [The last locomotive comes back](#2-the-last-locomotive-comes-back) | 2026-12-07 | on `main`, not tried on hardware |
| 3 | [Shift1 and Shift2 reach F9-F26](#3-shift1-and-shift2-reach-f9-f26) | 2026-12-07 | on `main`, not confirmed on hardware |
| 4 | [Shorter menus](#4-shorter-menus) | 2026-12-08 | on `main`, not tried on hardware |
| 5 | [Speed steps list](#5-speed-steps-list) | 2026-12-08 | on `main`, not tried on hardware |
| 6 | [Lever in the centre pauses the loco](#6-lever-in-the-centre-pauses-the-loco) | 2026-12-08 | on `main`, not tried on hardware |
| 7 | [Many handsets on one BigFred account](#7-many-handsets-on-one-bigfred-account) | 2026-12-08 | on `feat/handset-uuid-report`, not tried on hardware |

## 1. Connect behind the splash

The saved Wi-Fi network and server are joined while the splash is on. The splash ends as soon as the handset is connected: after 1 s at the earliest, so STOP can still be pressed for programming mode, and after 2 s at the latest. Joining then goes on without a restart.

Code: `crates/app/src/domain/boot.rs`. Full plan (Polish): [fast-boot.md](fast-boot.md).

## 2. The last locomotive comes back

The loco of the current throttle is stored once it has stayed selected for 2 s. The first connection after a restart acquires it again, as if it had been picked by hand: the direction follows the lever and no speed is sent. On LocoNet it starts from speed 0. If another operator has the loco, the handset asks before it takes it over.

Code: `crates/app/src/domain/last_loco.rs`. Full plan (Polish): [fast-boot.md](fast-boot.md).

## 3. Shift1 and Shift2 reach F9-F26

LongFred v1a (rev1, rev2) and v1b. F0-F8 alone give F0-F8, with Shift1 F9-F17, with Shift2 F18-F26. The Shift counts at the moment the key goes down; with both held, Shift2 wins.

The key table is in [longfred-v1a.md](../../hardware/longfred-v1a.md#function-keys). Full plan (Polish): [shift-functions.md](shift-functions.md).

## 4. Shorter menus

**Main menu**, from six rows to four:

| Row | Entry |
|---|---|
| 1 | Locos / Change DCC addr |
| 2 | Server |
| 3 | Speed steps |
| 4 | Extras |

On LocoNet with the cable unplugged, "Switch to WiFi" is still added as row 1 and the others move down by one.

**Removed: Function.** The function list screen is gone, with everything that existed only for it:

- "Fnc/Key Tgl" in Extras, which chose between that list and the direct commands. Confirming on the drive screen with a loco now always opens the direct commands (`#` on MarkWTech; on LongFred the joystick push opens the menu).
- Function names from the server. They are no longer parsed or stored.

Functions are switched with the F keys, or the keypad on MarkWTech.

**Removed: Trk Power.** The handset no longer switches track power and has no command for it in WiThrottle, Z21 or LocoNet. Power reports from the command station are ignored, because nothing showed them. EStop and Stop are unchanged.

**Extras**: every row after "Device" moved up by one:

| Key | Before | Now |
|---|---|---|
| 2 | Fnc/Key Tgl | Dead-man |
| 3 | Dead-man | Slot count |
| 4 | Slot count | OFF / Sleep |
| 5 | OFF / Sleep | Language |
| 6 | Language | Roster source |
| 7 | Roster source | Firmware update |
| 8 | Firmware update | Diagnostics |
| 9 | Diagnostics | Battery |
| 0 | Battery | **New AP password** |

"New AP password" is now one key press away, where Battery used to be, so it asks first: "Keep current" (preselected) or "Change". Pressing the same key again changes nothing.

## 5. Speed steps list

"X SpeedStep" is now "Speed steps" (PL "Mnoznik predkosci", DE "Geschw.-Faktor"; the display font has no diacritics). It opens a list instead of stepping through 1x, 2x and 4x. "6 Speed steps" in the direct commands opens the same list.

| Choice | Speed change per encoder step (0-126) | Key |
|---|---|---|
| 0.5x | 2 | F0 / `0` |
| 1x (default) | 4 | F1 / `1` |
| 2x | 8 | F2 / `2` |
| 4x | 16 | F4 / `4` |
| 8x | 32 | F8 / `8` |

The list opens on the value in use. A choice is confirmed on the display and returns to the drive screen. It is stored and comes back after a restart (`TAG_SPEED_MULTIPLIER` in the settings record; older firmware skips it).

Code: `SpeedMultiplier` in `crates/proto/src/action.rs`, `crates/ui/src/screens/speed_multiplier.rs`.

## 6. Lever in the centre pauses the loco

Boards with the three-position direction lever: LongFred v1a and v1b. This replaces decision D25 of the v1b plan, where the centre stopped the loco, forgot the speed and locked the encoder.

| Action | Sent to the server | On the display |
|---|---|---|
| Lever to the centre at speed 40 | speed 0 | 40 and a pause sign instead of the arrow |
| Encoder two steps up in the centre (1x) | nothing | 48 and the pause sign |
| Lever to the other direction | direction, then speed 48 | 48 and the arrow |

Rules:

- **Stops clear the remembered speed**: EStop, Back / Stop on the drive screen, and the encoder push. The lever then sets only the direction.
- **The remembered speed belongs to one loco.** Switching to another throttle slot or picking another loco drops it, so coming back never starts a loco.
- **Only the lever releases it.** It is kept apart from the speed that was sent, so a reconnect, the switch to LocoNet or sleep cannot send it.
- **A quick flip** from one direction to the other, too fast for the centre to be seen, works the same way: speed 0, the new direction, the old speed. At least 200 ms pass between the 0 and the speed.
- **A loco still running after a slot change** with the lever already in the centre is not stopped. The encoder can only slow it down.

The way back from the server is fixed too. A late report of an older speed could overwrite the newer one on the display and stay there; the report of the last command now corrects it.

Code: `held_speed`, `lever_centre` and `lever_direction` in `crates/app/src/domain/state.rs`.

## 7. Many handsets on one BigFred account

A second handset with the same login used to be refused and could not drive. Now every handset pairs on its own, and BigFred lists them all. This needs a BigFred with the handset API (`docs/handsets.md` in the `bigfred` repository).

**Pairing**

| Situation | What the operator sees |
|---|---|
| Login and PIN saved | Nothing to do. "Pairing..." shows for a moment the first time |
| No login | The code screen opens. The code from the web UI is checked at once; before, the handset entered it digit by digit with function keys |
| Server → Pair | The same code screen, also when a login is saved |
| Unpaired in the web UI | The handset stays unpaired until the operator drives or reconnects; then it pairs again with the saved login, or asks for a code. The locos stay stopped until the speed is moved |

**Messages** replace the raw error codes of the server:

| EN | PL | DE |
|---|---|---|
| Wrong login or PIN | Zly login lub PIN | Login/PIN falsch |
| Account disabled | Konto wylaczone | Konto gesperrt |
| Wrong pairing code | Zly kod parowania | Code falsch |
| Update BigFred | Zaktualizuj BigFred | BigFred updaten |
| BigFred: no answer | BigFred milczy | Keine Antwort |
| Connect to BigFred | Polacz z BigFred | Mit BigFred verbinden |

A wrong login or PIN is said once. The handset tries again after the data changed, after a manual connect or after a restart.

**Extras → Device**: the four-digit ID is replaced by a permanent UUID, of which the screen shows the first 8 digits. The ID editor and "New ID" are gone. Erasing the stored settings makes a new UUID; an update keeps it, with Wi-Fi and login.

**In the background** the handset tells BigFred its battery, signal and network once a minute. Nothing shows on the screen, and it does not keep the handset awake.

Code: `crates/app/src/domain/registration.rs`, `crates/app/src/net/handset_http.rs`, `crates/app/src/net/report.rs`.

## Verification

- Unit tests for each rule above, and router tests for the menus, keys and drive screen.
- Emulator tests against a WiThrottle server (`crates/firmware-linux/tests/withrottle.rs`): reconnect with the last loco, STOP on the splash, all 27 function keys, the lever sequence, pairing with a code and the first status report.
- Still to do on a handset: start-up time, the Shift keys, the lever with a real loco, two handsets on one account.
