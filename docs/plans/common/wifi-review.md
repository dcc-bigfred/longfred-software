# Wi-Fi review: connect time, reconnect, WPA2/WPA3, roaming

Date: 2026-12-08. Repository `longfred-software`: crates `longfred-wpa`, `longfred-80211`, `longfred-aic8800`, `longfred-rtl8821a`, `longfred-rtl8852b`, `longfred-app` (`net/wifi.rs`, `net/roam.rs`), `firmware-lpc55` (`board/wifi.rs`, `board/dongle.rs`, `board/trng.rs`), `firmware-esp32c6` (`net/wifi.rs`).

**State:** a review from reading the code; the fixes are in and described below (commit `597e75b` on `main`). Three findings were reproduced by a test before the fix (W2, W3, and the empty GTK of W6). The tree passes `make test` (1102 tests), `make lint`, the three v1b images, `clippy-v1b`, `size-v1b`, `build-all` and `size`. **Nothing was tried on hardware:** the times are arithmetic from the constants or estimates, and the roaming thresholds wait to be tuned on site (§10, §12).

Legend: `[x]` done, `[~]` partly (see "Left"), `[ ]` to do.

**Project rules:** [ARCHITECTURE.md](../../../ARCHITECTURE.md), [CODING-GUIDELINES.md](../../../CODING-GUIDELINES.md).

---

## 1. Environment (from the owner)

- A hall runs a mesh, e.g. 3 APs with one SSID, their own BSSIDs, on different channels.
- 802.11r and 802.11k/v are there at some events and not at others. The handset has to work well either way, without settings: it reads from the beacon what the AP can do.
- Client steering may come as BTM (802.11v) or as a deauthentication. Both have to work.
- The handset holds no personal data and is used for play at home and at exhibitions. Connecting predictably matters more than protection against a rogue AP (owner's decision, 2026-12-08, see W5). Protocol correctness (MIC, replay, key handling) stays strict.

So roaming is the main path, not an edge case. The decision has three stages, each with its own fallback:

| Stage | Best option | Fallback |
|---|---|---|
| When to roam | BTM from the AP, our own averaged RSSI | a deauthentication from the AP read as "move" |
| Where to look | 802.11k neighbor report | the remembered channel list of the network, then a full scan |
| How to switch | FT inside the mobility domain | PMKSA (WPA3) or a 4-way with the cached PMK (WPA2) |

## 2. Hardware paths

| Board | Radio | Who runs the SME and WPA |
|---|---|---|
| v1b + RTL8811AU / RTL8852BU | `SoftMAC` | ours: `ieee80211/sme.rs` + `wpa` |
| v1b + AIC8800 | `FullMAC` | the dongle's firmware associates, the host runs the 4-way and SAE (`aic8800/station.rs`) |
| v1a (ESP32-C6) | esp-radio 1.0.0-beta.0 | the IDF blob, configured in `firmware-esp32c6/src/net/wifi.rs` |

## 3. Changes and estimated gain

One table per variant. **Every number is an estimate** from the constants in the code (channel counts × dwell times, timeouts, frame counts), not a measurement: nothing ran on hardware. "Correctness" means the change removes a failure rather than saving time; the failure it removes is named. The scenario behind the scan numbers is the hall mesh of §1: one SSID on three 2.4 GHz channels.

### 3.1 v1b with RTL8811AU (`image-rtl`) and RTL8852BU (`image-ax`) — our own SME

| Change | What happens now | Estimated gain |
|---|---|---|
| S1 channel list | connect scans the remembered channels first, full scan only when the best AP there is weak | RTL8811AU: 3 × 40 ms instead of 17 × 40 + 15 × 110 ms ⇒ **≈ 2.2 s per connect**; RTL8852BU (2.4 GHz only): instead of 13 × 40 ms ⇒ **≈ 0.4 s** |
| S2 wait for the dongle | `connect` waits up to 4 s for the dongle instead of failing at once | **0.5–5 s on a cold start** (one backoff step that is no longer waited out) |
| S3 no pause before the first rejoin | a link that lasted ≥ 10 s is rejoined immediately | **0.5 s per reconnect** (`RECONNECT_MIN_MS`) |
| S4 PMKSA / PT / PWE (WPA3) | a reconnect or a roam to a known AP skips SAE | **≈ 0.15–0.4 s per WPA3 reconnect**: 2 fewer round trips, 3 P-256 scalar multiplications and the password element saved |
| S6 timeouts | a deauthentication ends the handshake at once; SAE commit gets 1 s | **up to 6 s** faster "wrong password"; a slow AP's SAE no longer needs a full retry |
| S7 PBKDF2 | runs during the scan; 64 hex digits are the PSK | first connect with new credentials only: PBKDF2 (~16k SHA-1 compressions, seconds) hidden behind the scan, or skipped entirely for a hex PSK |
| R2 next candidate | up to 3 APs per connect while the failure points at the AP | **1–5 s** when the strongest AP refuses (a whole failed attempt plus its backoff) |
| R4 kick blocklist | the AP that kicked us is skipped for 15 s while another is visible | removes the kick loop; **≈ 1–2 s per kick** not spent rejoining the same AP |
| R3 SA Query | an unprotected deauthentication under PMF is checked with a protected query | correctness: a dead association is found in ≤ 1 s instead of looking "connected" for as long as the beacons keep coming |
| F1 uninterrupted reactions | a rekey, SA Query, ADDBA or BTM answer always finishes | correctness: no lost GTK on a group rekey (an AP rekeys every 10–60 min), so no dropped link and no lost throttle session |
| F2 averaged RSSI | the threshold acts on a moving average with hysteresis | fewer needless roam scans at the threshold, each ~0.5 s of off-channel time |
| F3 roam scan in portions | 3 channels away, then 120 ms back on the AP's channel | absence per portion **120 ms instead of one block of ≈ 0.5 s** (the old scan covered the 2.4 GHz band in one go); APs on the other band and on DFS channels become findable at all |
| F4 FT checks | FT against a real AP has a chance to work, and a failure is visible in the log | **≈ 0.1–0.3 s per roam** when FT works (2 round trips, no 4-way) instead of a full reassociation |
| F7 BTM without candidates | "imminent" with an empty list scans like an ordinary roam | correctness: no dropped link when the AP steers without naming a target |
| W2 forged message 1 | only a MIC-verified message 3 replaces the PTK; plaintext EAPOL is dropped once keyed | correctness: closes the injection that cost the group traffic and ended in a deauthentication (≈ one reconnect) |
| W4 replay per TID | the packet number is checked after Block Ack reordering | correctness: retransmitted A-MPDU subframes are no longer dropped as replays (packet loss ⇒ latency spikes while driving) |
| W1, W3, W5, W6, W7, W8 | see §6 | correctness only (open twin, lost FT-SAE, RSNXE downgrade, group keys, PTK rekey, degraded TRNG) |

### 3.2 v1b with AIC8800 (`image-aic`)

The dongle's firmware associates and scans, so only part of this path is ours.

| Change | What happens now | Estimated gain |
|---|---|---|
| R1 scan table freshness | a table older than 10 s, a failed attempt or a lost link forces a new scan | correctness, and the largest single win here: without it the handset retried a stale BSS **forever** (until a manual scan) after the mesh moved it from one AP to another |
| S1 channel list | `SCANU_START_REQ` carries the channel list, with the same weak-AP rule | the firmware owns the dwell times, so this is not calculable here; a scan of 3 of the 14 channels it sweeps, so expect **a few hundred ms** |
| S6 timeouts | association 5 s, handshake 2 s, explicit `SM_DISCONNECT` after giving up | correctness: the app no longer drops a connect mid-flight and leaves the firmware associating |
| R2 next candidate | an association refusal is `StationError::Rejected` and the next AP is tried | **1–5 s** when an AP refuses; within one connect the 5 s limit leaves little room, so mostly it is the next attempt that starts elsewhere |
| R4 kick blocklist | any disconnect blocks that BSSID for 15 s (a deauthentication cannot be told from beacon loss here) | removes the kick loop |
| S4 PT / PWE (WPA3) | the password element is cached per AP | **≈ 0.1–0.2 s per WPA3 reconnect**; no PMKSA (see §4, S4) |
| S7 hex PSK | 64 hex digits are the PSK | skips PBKDF2 (seconds) on the first connect |
| W1, W5, W8 | see §6 | correctness (open twin, RSNXE of message 3, SAE refused without a healthy TRNG) |
| W7 | a PTK rekey is still ignored on this path | — |

### 3.3 v1a (ESP32-C6)

| Change | What happens now | Estimated gain |
|---|---|---|
| F6 strongest AP | `ScanMethod::AllChannels` instead of the default `Fast` | the handset stops taking the first AP found from channel 1: in the hall mesh that was often the weakest one it could hear. Costs **≈ 0.1–0.3 s** of extra scan at connect (11–13 channels × 10–20 ms of active dwell) |
| F6 roaming | averaged RSSI, a scan, then a reconnect pinned to a better BSSID | the handset no longer holds a weak AP until the beacons are lost (6 s). A roam here is a full reconnect (**≈ 1–3 s** with DHCP and a new server session), hence the cautious thresholds of §10 |
| F6 interrupted scan | a scan of ours that was cut short is waited out before the radio is touched again | correctness: esp-radio panics on an IDF error code it does not map, so a busy radio could have killed the firmware |
| W9 open networks | `AuthenticationMethod::None` with an empty passphrase | an open network becomes joinable at all (the default `Wpa2Personal` threshold refused it) |
| W1 open twin | with a passphrase the threshold stays `Wpa2Personal` | correctness |
| S3 no pause before the first rejoin | shared app state machine | **0.5 s per reconnect** |
| F1 `Enable` does not cancel the period | shared app state machine | correctness |

Not on this variant: S1 (no channel memory), S4, S7 (esp-radio refuses a 64-character passphrase), and everything that needs our own SME (S2, S6, R1–R4, F2–F4, F7, W2–W8).

## 4. Connect speed and reconnect

### S1. A full scan on every connect — `[~]`

`crates/firmware-lpc55/src/board/wifi.rs` (`SmeWifi::connect`) scanned every channel of `D::CHANNELS`. For the RTL8811AU that is 32 channels: 17 active × 40 ms + 15 passive DFS × 110 ms = at least 2.33 s plus tuning. The scan table was then thrown away. The AIC8800 always scanned all of 2.4 GHz (`crates/aic8800/src/sta.rs`, `scanu_start`). ESP32-C6: `StationConfig` has `channel` and `bssid` fields that `configure_station` never set.

**Change:** the **channel list of the network** is remembered, not one BSSID (in a mesh the handset may come up next to another AP).

- `crates/ieee80211/src/policy.rs` (new): `KnownChannels` — up to `KNOWN_CHANNELS` (8) channels in ascending order, `learn(seen, replace)` reports whether the list changed, `within(all)` keeps only the channels the radio tunes to.
- Stored as `TAG_NET_CHANNELS` (15) in `crates/proto/src/persist.rs`: `NetChannels { key: net_channels_key(ssid), channels }`, `MAX_NET_CHANNELS` = 8. Records without the tag still load. Flash is written only when the list changed (`crates/app/src/storage/state.rs`).
- `SmeWifi::find`: the known channels first. `policy::known_channels_enough(best, roam_threshold)` decides whether that is enough — it is, only when the strongest AP of the network found there is at least as strong as the radio's roam threshold (−70 dBm). Weaker, or none, means a full scan and the list is rebuilt from it (`replace`). Otherwise the handset would settle on a weak AP, because a roam scan only widens to the current band.
- AIC8800: `sta::scanu_start_on` sends `SCANU_START_REQ` with a channel list, and `Station::connect` applies the same rule.
- Tests: `known_channels_merge_replace_and_report_changes`, `known_channels_enough_only_with_a_strong_ap` (policy), `net_channels_roundtrip_and_old_records` (proto), `known_channels_first_then_all`, `weak_ap_on_a_known_channel_scans_all_channels` (AIC).

**Left:** the ESP32-C6 does not remember channels (it connects with `ScanMethod::AllChannels`, F6); none of this ran on hardware.

### S2. v1b start: `NoDongle` and the backoff — `[x]`

`SmeWifi::connect` (and the dispatch in `DongleWifi::connect`) returned `NoDongle` at once, and `crates/app/src/net/wifi.rs` (`backoff_or_cmd`) then waited 0.5 → 1 → 2 → 4 → 5 s. The dongle takes seconds to come up, so one that came up just after a failed attempt was left waiting.

**Change:** `crates/firmware-lpc55/src/board/dongle.rs` has a `CHIP_UP` signal and `wait_for_chip(limit)`; `DongleWifi::connect` waits for the dongle for up to `DONGLE_WAIT` (`SSID_CONNECTION_TIMEOUT_MS` − 1 s, i.e. 4 s) before returning `NoDongle`. A dongle that comes up inside that window is used in the same attempt. Not host-testable.

### S3. A 500 ms pause before the first attempt after a drop — `[x]`

`crates/app/src/net/wifi.rs`, `stay_connected`: a lost link went through `backoff_or_cmd` before the first attempt.

**Change:** a link that lasted at least `WIFI_LINK_STABLE_MS` (10 s, `crates/app/src/config/network.rs`) is rejoined at once and resets the failure count. A link that dropped sooner (an AP kicking us in a loop) backs off like a failed attempt. Test: `rejoin_at_once_after_a_lasting_link_backoff_after_short_ones`.

### S4. No PMKSA for WPA3 — `[~]`

The PMKID of SAE was thrown away (`sme.rs`, `connect_auth`: `let (pmk, _) = ...`). Every reconnect and every roam without FT was a full SAE (the password element, three scalar multiplications, four frames).

**Change:** `SaeCache` in `crates/ieee80211/src/sme.rs`, RAM only, bound to the credentials and our own MAC (others empty it):

- a PMKSA per AP (`PMKSA_ENTRIES` = 4): the next association with that BSSID uses Open System authentication with the PMKID in the RSNE and goes straight to the 4-way handshake. A refusal (`STATUS_INVALID_PMKID` = 53, or any other status) drops the entry and falls back to a full SAE.
- the H2E point PT (SSID and password only) — one entry.
- the password element per BSSID (`PWE_ENTRIES` = 4), for H2E and for hunting-and-pecking.
- Tests: `wpa3_pmksa_caching_skips_sae_and_falls_back`, `sae_cache_password_elements`.

**Left:** the AIC8800 keeps only PT and the password element, no PMKSA — whether its firmware accepts `SM_CONNECT_REQ` with `AUTH_OPEN`, the SAE AKM and a PMKID is unknown. None of this ran on hardware.

### S5. Dongle bring-up on every start — `[~]` (instrumented, not measured)

The eFuse is 512 bytes read one at a time, at least 3 control transfers per byte (`crates/rtl8821a/src/efuse.rs`, `read_physical`), then the firmware and the BB/RF tables. The container (patch, firmware, tables) comes from U2 over a bit-banged SPI, which `crates/firmware-lpc55/src/board/flash.rs` puts at the order of 0.5 Mbit/s — about 60 KB/s, so the arithmetic alone spans seconds and differs per chip: roughly 2–4 s for the AIC8800 (~70 KB read), 1.5–3 s for the RTL8811AU (about 3000 control transfers), and 10–15 s for the RTL8852BU (240 KB of tables plus the firmware). All of that is arithmetic, never a measurement.

**Change (timestamps only, no behaviour):** `longfred_80211::stages::Stages` is a stopwatch, and `LfabFiles::io` counts the bytes read from U2 and the time spent on them. Each bring-up logs one summary line:

| Line | Where | What it breaks down |
|---|---|---|
| `dongle: <chip> up N ms after power-on` | `board/dongle.rs`, `run` | enumeration and bring-up together — the headline number |
| `rtl: bring-up N ms (...)` | `board/rtl_dongle.rs` | container, version and power-on, eFuse, firmware, BB/RF and channel, TX power, and the U2 bytes with their time |
| `ax: bring-up N ms (...)` and `ax: start N ms (...)` | `board/ax_dongle.rs` | overlay phase, probe, start; then firmware and tables, overlay, channel and station role |
| `aic: bring-up N ms (...)` and `aic: dw steps N ms (...)` | `board/aic_dongle.rs`, `aic8800/src/dw.rs` | container and the DW steps; then USB config, system config, patch, tables, calibration, user config, start, init |

The release images keep only `warn` and `error`, so a development image is needed to see them: `make flash-v1b V1B_LOG=dev` (add `V1B_IMAGE=rtl` or `V1B_IMAGE=ax`). The hot paths do not log per operation, so the dev image's timing is representative.

**Left:** the measurement itself. Only then is it worth deciding between caching the eFuse map in NVS (verified against a prefix of the physical bytes) and the bigger win, hardware `HS_SPI` with DMA instead of the bit-banged bus (`flash.rs` TODO B4), which would cut the U2 part 20–50×. A measurement that comes out the way the arithmetic suggests also makes `DONGLE_WAIT` (4 s, S2) too short for the RTL8852BU, which would then join only on the second or third attempt.

### S6. Timeouts — `[x]`

Before: an SAE answer had 200 ms (`RESPONSE_TIMEOUT`) where mac80211 gives SAE 2 s; `handshake()` read only EAPOL and ignored a deauthentication, so a wrong password cost the full 6 s; the AIC had 10 + 10 s against the app's budget of 5 + 3 s, so the app dropped the connect mid-flight.

**Change:**
- `SAE_COMMIT_TIMEOUT` = 1 s for the AP's commit (less than mac80211's, to fit the caller's limit); the confirm keeps `RESPONSE_TIMEOUT` = 200 ms, so a wrong password still shows up quickly.
- `handshake()` also reads management frames: a deauthentication or disassociation from the AP ends it at once through `ConnectError::Kicked(reason)`. Side effect: an ADDBA arriving during the handshake is consumed and lost.
- AIC: `ASSOC_TIMEOUT` 5 s, `HANDSHAKE_TIMEOUT` 2 s, and a timeout or an abandoned attempt sends an explicit `SM_DISCONNECT` (the `connecting` flag), so the firmware is not left associated.
- Test: `deauth_during_the_handshake_ends_it_at_once`.

### S7. PBKDF2 — `[~]`

The `TAG_PMK_CACHE` cache existed and worked on v1b, but the PMK was derived only after the scan (`secure_join`), and 64 hex digits were treated as a passphrase for PBKDF2.

**Change:** `crypto::psk_from_hex` in `longfred-wpa` recognises 64 hex digits and returns the PSK itself (used by `derive_pmk` and by the SME path). In `SmeWifi::find` PBKDF2 runs alongside the scan (`select`), and its result is kept only when some AP of the network needs WPA2. Tests: `hex_credential_is_the_psk`, `hex_psk_joins_without_pbkdf2`.

**Left:** on the AIC8800 PBKDF2 still runs after the scan; the ESP32-C6 is unchanged (esp-radio refuses a 64-character passphrase in `StationConfig::validate`, and the IDF derives PBKDF2 on every start: `nvs_enable: 0`).

### S8. DHCP — out of scope

A full DISCOVER/OFFER/REQUEST/ACK on every connect. A static address is already in the settings. Caching the lease only after a measurement.

## 5. Reconnect failures

### R1. AIC: a stale scan table — `[x]`

`crates/aic8800/src/station.rs`, `connect`: the scan was skipped whenever the SSID was in `self.bss`, and a failed connect did not clear the table. After an AP changed channel, or once out of its range, the handset retried the old BSS forever, until a manual scan. In a mesh that is the normal case (walking from AP1 to AP3 and losing the link).

**Change:** `scanned: Option<Instant>` — the table is used only when it is younger than `SCAN_FRESH` (10 s) and holds a candidate; a failed attempt and a lost link clear the mark, so the next connect scans again. Test: `failed_attempt_and_lost_link_scan_again`.

### R2. No next candidate — `[x]`

`SmeWifi::connect` took the strongest BSS and gave up when it failed. The AIC took the first match.

**Change:** `policy::ranked` returns the candidates by RSSI (the blocked ones left out, `CONNECT_CANDIDATES` = 3). `SmeWifi::connect` tries the next one only when the failure points at the AP (`other_ap_may_work()`: an association refusal or no answer — not a wrong password) and `CONNECT_RETRY_BUDGET` (3 s from the start of the connect) is not spent. An AP that refused goes on the blocklist, so the next attempt starts elsewhere. On the AIC an association refusal is the new `StationError::Rejected(status)`, told apart from `AuthFailed`. Tests: `refused_by_the_strongest_ap_the_next_one_is_tried`, `wrong_password_is_not_tried_on_other_aps`, `ranked_skips_the_blocked_ap_while_another_fits`.

### R3. PMF without SA Query — `[x]`

`sme.rs`, `mgmt_event`: under PMF an unprotected deauthentication or disassociation was ignored (correctly), but nothing checked whether the AP still knew the association. After an AP restart, with beacons back before `BEACON_LOSS`, the handset stayed "connected" to an AP that did not know it.

**Change:** `Event::UnprotectedLeave` starts an SA Query procedure (`SaQuery` in `LinkState`): a protected SA Query Request every `SA_QUERY_RETRY` (201 ms), and no answer within `SA_QUERY_TIMEOUT` (1 s) ends the link through `LinkLoss::SaQueryTimeout(reason)`. At most one procedure per `SA_QUERY_INTERVAL` (10 s), so an attacker cannot make us flood the AP. The AP's answer (`Event::SaQueryResponse`) with the same identifier closes the procedure. The identifier comes from the tick counter — the answer is protected, so it need not be secret. Tests: `pmf_sa_query_answered_keeps_the_link`, `pmf_sa_query_unanswered_ends_the_link`.

### R4. A deauthentication is steering — `[x]`

A deauthentication from the AP ended in a dropped link, a pause (S3), a full scan (S1) and the strongest AP — which could be the one that had just kicked us (a loop).

**Change:** `policy::Blocklist` (4 entries, `KICK_BLOCK` = 15 s) — the BSSID that kicked us is no candidate, **as long as** `ranked` sees another fitting AP of the network; otherwise the block has no effect and the handset returns to the same AP. The retry is immediate (S3) and goes over the known channels (S1). A wrong password neither blocks nor is retried on other APs, so it still ends in a visible failure. Test: `disconnect_by_the_ap_prefers_another_ap_at_the_rejoin`. The AIC cannot tell a deauthentication from beacon loss, so it blocks after any disconnect.

## 6. WPA2/WPA3 correctness

### W1. The open twin — `[x]`

With a stored passphrase the handset would join an open network of the same SSID when it was the strongest: `SmeWifi::connect` + `sme::connect_auth` (the `bss.rsne.is_empty()` branch), AIC `Station::connect` + `security`.

**Change:** one candidate rule for connects, roams and BTM targets: `Bss::security_fits(with_password)` and `sme::Candidates { ssid, with_password }`. A non-empty passphrase rules out a BSS without RSN, an empty one rules out a BSS with RSN. `connect_auth` joins an open network only for `Auth::Psk(None)`. The AIC has the same rule (`Station::candidate`). Tests: `credentials_never_go_to_an_open_bss`, `candidates_follow_the_credentials_wpa2_and_wpa3_alike` (SME), `open_twin_is_never_joined_with_a_passphrase` (AIC).

### W2. A forged message 1 — `[x]` (reproduced by a test)

`crates/wpa/src/fourway.rs`, `on_msg1`: it overwrote `self.ptk`, `self.anonce` and `last_replay` from a frame with no MIC. The Realtek drivers passed plaintext EAPOL to the SME even after the keys were installed. One injected frame with a high replay counter, and the genuine group rekey returned `Replay`, then `Mic`; the handset lost its group traffic and the AP eventually threw it out.

**Change:**
- `Supplicant` has `tptk` (the tentative PTK of message 1, as `wpa_supplicant` does). The PTK in use, its `ANonce` and the replay counter move only on a MIC-verified message 3. A message 3 that verifies under the current PTK (a retransmission) gets message 4 back and nothing is installed (`SuppEvent::Reply`).
- `rtl8821a/src/runtime.rs` and `rtl8852b/src/runtime.rs`: once the pairwise key is in, plaintext EAPOL is dropped (as `wpa_supplicant` ≥ 2.11). During the first handshake (no key yet), after an FT roam and after a fresh association (keys cleared on `Associated` / `Join`) plaintext EAPOL still passes.
- Tests: `forged_message_1_does_not_block_the_group_rekey`, `forged_message_1_cannot_replace_the_ptk_and_rekey_still_works`, `retransmissions_of_the_real_ap_keep_working` (wpa), `keyed_eapol_must_be_encrypted_and_ba_replay_check_after_reordering` (both drivers).
- Worth remembering: if message 4 is lost after the keys are in, the AP's retransmitted plaintext message 3 is dropped and the handshake has to be repeated — the same as `wpa_supplicant` 2.11. A forged message 1 injected **between** the real message 1 and 3 still breaks the first handshake (also as in `wpa_supplicant`).

### W3. The RSNE parser kept 4 AKMs — `[x]` (reproduced by a test)

`crates/wpa/src/rsn.rs`, `RsnInfo::akms: Vec<[u8; 4], 4>`; `read_list` silently dropped the rest. For PSK, FT-PSK, PSK-SHA256, SAE, FT-SAE it lost FT-SAE (no FT), and in another order it would lose SAE.

**Change:** the lists keep 8 selectors each; once a list is full, a known AKM or CCMP replaces an unknown selector (never the other way round). An RSNE or RSNXE too long for the `Bss` buffers is left empty rather than as a bare element header (such a BSS, with the privacy bit, is then neither open nor a candidate). `expect_ap_rsne` and `set_rsnxe` fail message 3 when a value cannot be kept, instead of skipping the check. Test: `long_akm_lists_keep_the_known_suites`.

### W4. The CCMP replay check ran before the reorder buffer — `[x]`

`crates/ieee80211/src/keys.rs`: one `rx_pn` counter for every TID, and `unprotect` was called in the receive path before `rq.push`. Retransmitted A-MPDU subframes arrived with a lower PN than frames already accepted and were dropped as replays: packet loss and latency spikes with an active Block Ack session.

**Change (as mac80211 does it):**
- `RxPn` (`Mgmt`, `Group(kid)`, `Data(Option<tid>)`), `DATA_COUNTERS` = 9 (8 TIDs plus non-`QoS` frames), `StaKeys::accept(class, pn)`; TIDs 8–15 count with 0–7, the way the reorder buffer keys them.
- `open` (decrypt and PN) and `StaKeys::accept` (replay) are separate. `sta_rx_key` returns the counter class; `sta_key` + `unprotect` still do both at once for frames that never go through the buffer.
- `rxq::Released { tid, pn, eth }` — the reorder buffer hands out a frame with its PN, and the check happens there (`deliver_checked` in both drivers).
- Checked immediately: EAPOL, non-`QoS` frames, A-MSDU (once per MPDU) and frames outside a Block Ack session.
- Tests: `data_counters_are_per_tid`, `replay_check_after_reordering_keeps_retransmissions`, plus the driver tests.

### W5. Downgrade — `[x]`

- The WPA3 / WPA2 choice is made from the scan alone (`secure_join`, `bss.wpa3()`), so a rogue "WPA2-only" AP gets message 2 and can attack the password offline. **Owner's decision (2026-12-08): no memory of "WPA3 seen"** — mixed WPA2/WPA3 networks under one SSID are normal (an extender without WPA3, per-band settings, 6 GHz next to 2.4 GHz), and the handset has to connect predictably. Every AP of the network is a candidate and each is joined with the best security that AP offers. Removed with it: `wpa3_seen`, `Candidates::wpa3_only`, `Rsn::wpa3_required` and the Transition Disable parsing in `longfred-wpa` (nothing read it any more). Test: `wpa2_only_ap_joinable_after_a_wpa3_ap_of_the_ssid` (SME and AIC).
- The RSNXE of message 3 was checked only with H2E (`set_rsnxe` under `sae && bss.h2e`), so cutting the RSNXE out of the beacon went unnoticed. **Change:** the RSNXE of message 3 is always compared with the beacon's, "none" against "none" included (`set_rsnxe(own, &bss.rsnxe)` with an empty `own`; on the AIC `WpaStation::expect_ap_rsnxe`). Test: `rsnxe_of_message_3_must_match_the_beacon`.

### W6. Group keys — `[x]`

**Change:**
- `find_gtk` and `unwrap_gtk` (FT) accept only a 16-byte CCMP key. Test: `gtk_kde_must_carry_a_ccmp_key`.
- The RSC of message 3, of group message 1 and of the FT GTK subelement is carried through (`KeyFrame::rsc`, `Gtk::rsc`, `eapol::set_rsc`, `Key::Group { rsc }`) and sets the group counter, so frames up to the RSC are replays. Test: `group_key_rsc_of_message_3_is_kept`.
- `StaKeys::install` with an identical key (TK, GTK, IGTK) does not reset the counters: neither the transmit PN (no repeated nonce) nor the receive ones (no replay let in). Test: `reinstalling_a_key_keeps_its_counters`.

### W7. PTK rekey — `[x]`

`sme.rs`, `rekey`: after `Completed` (a PTK rekey started by the AP) it sent message 4 but did not install the new TK.

**Change:** `rekey` installs the new TK (counters from zero), then the GTK and the IGTK; the IGTK only when the key changed. Test: `ptk_rekey_installs_the_new_tk`. **Note:** `on_rekey` on the AIC8800 still handles only `Step::GroupRekey`, so a PTK rekey is ignored on that path (a separate matter: there the firmware associates by itself).

### W8. TRNG — `[x]`

`crates/firmware-lpc55/src/board/trng.rs`: in degraded mode its words still fed the SAE scalars, and a predictable `rand` reveals the password element.

**Change:** `Trng::seed()` returns `None` when the on-line test did not settle or a word came without fresh entropy (never the degraded words of `next_u32`). The SME path then refuses SAE (`SmeError::NoEntropy`, logged as an error), and the AIC calls `Station::forget_sae_seed()` and stays on WPA2. The SAE scalars come from `sme::sae_random(seed)` (an `HMAC-SHA256` DRBG). Not host-testable.

### W9. ESP: open networks — `[~]`

The default `AuthenticationMethod::Wpa2Personal` (the IDF's `threshold.authmode`) refuses open networks — confirmed in the esp-radio source.

**Change:** `configure_station` sets `AuthenticationMethod::None` for an empty passphrase and `Wpa2Personal` otherwise (which also covers W1 on this board).

**Left:** joining an open network was not tried on hardware.

### What was already right (and stayed)

The RFC 4493 / RFC 3394 / Annex J vectors; the MIC compared in constant time; SAE commit validation (scalar range, point on the curve, reflection, the anti-clogging token, 40 hunting-and-pecking rounds); the RSNE comparison in message 3; BIP with its IPN; message 4 sent before the keys; a retransmitted message 3 not reinstalling the TK.

## 7. Roaming

### F1. `supervise` cut short mid-reaction — `[x]`

`SmeWifi::serve_link` raced `sme::supervise` against a 1 s tick, and `rekey` waits on USB (`tx_eapol`, `set_key`). A tick inside that window sent group message 2 without installing the GTK; the same held for ADDBA, SA Query and the BTM answer.

**Change:** `sme::supervise_until(radio, bss, link, rsn, stop)` — `stop` only races the wait for the next frame, and a frame that arrived is handled to the end (`react`). `supervise()` is a loop over `supervise_until` with `pending`, so it behaves as before. In the app, `serve_period` (`crates/app/src/net/wifi.rs`) no longer lets a command without effect (`Enable`) cancel the period; Scan, Connect and Disable still do. Tests: `supervise_until_finishes_a_rekey_in_progress`, `enable_does_not_cancel_the_link_period`.

### F2. Triggering on a single RSSI sample — `[x]`

`LinkState::rssi` was the last beacon's RSSI, and `maybe_roam` compared it with the threshold.

**Change:** `crates/app/src/net/roam.rs` (new, host-tested, shared by v1b and the ESP):

- `RoamConfig { threshold, hysteresis, delta, scan_interval, min_samples, shift }` and two sets: `SME_ROAM`, `ESP_ROAM` (§10).
- `Roaming::sample(rssi, now)` keeps an exponential average (weight `1/2^shift`, internally in 1/16 dBm), the hysteresis and the interval between scans, and says whether a roam scan is due. `Roaming::worth(rssi)` and `Roaming::pick(current, seen)` choose a candidate `delta` stronger than the average.
- `LinkState::take_mean()` gives the mean of one period's beacons (about ten per second), so one sample per period is already an average.
- Tests: `beacon_signal_mean_per_period`, `average_threshold_hysteresis_interval`, `pick_the_strongest_other_ap_with_margin`, `worth_needs_the_margin_over_the_average`.

### F3. Roaming candidates — `[x]`

Without an 802.11k report `roam_channels` gave only the current band without DFS (an AP on the other band or on 52–140 was never found), and the scan went in one block (up to about 520 ms off channel).

**Change:**
- `policy::roam_channels(neighbors, known, cur, all, widen)`: the neighbor report first, then the network's known channels (S1), and the band of the current channel without DFS only when there is neither, or when `widen` — every other unsuccessful roam scan widens to the band (`roam_misses % 2`). At most `ROAM_CHANNELS` (24) channels.
- `sme::roam_scan` scans `ROAM_SCAN_PORTION` (3) channels at a time and returns to the AP's channel for `ROAM_HOME_DWELL` (120 ms), serving the link there; a `LinkLoss::Steered` from that scan does not drop the association. The user's scan while connected takes the same route (slower, but the link survives).
- Candidates are filtered by the W1 rule, with the blocked ones left out (R4).
- Tests: `roam_channels_prefer_neighbors_and_known_then_the_band`, `roam_scan_returns_home_between_portions`.

### F4. The FT MIC — `[~]`

`crates/wpa/src/ft.rs`, `mic` and `on_reassoc_response`: hard-coded RSNE + MDE + FTE. The FTE element count, a RIC and the RSNXE were ignored; the reassociation request never carried an RSNXE or the "RSNXE Used" bit. PMKR1Name, R0KH-ID and R1KH-ID were not checked, and the MIC compare was not constant time.

**Change:**
- `mic_with` covers RSNE + MDE + FTE + RSNXE, and the FTE's element count has to match the elements present (`FtError::ElementCount`).
- `Transition::with_rsnxe(own, ap)`: with FT-SAE and H2E the reassociation request carries our RSNXE and the "RSNXE Used" bit. An RSNXE present in the response must match the beacon (`FtError::Rsnxe`); a missing one is tolerated when we sent none ourselves (as hostapd does — it leaves the RSNXE out when the request had none).
- New checks: PMKR0Name in the authentication response, and PMKR1Name, R0KH-ID and R1KH-ID in the reassociation response (`FtError::PmkName`, `FtError::KeyHolder`).
- MIC and name compares go through `crypto::ct_eq` (constant time). The `FtError` variants are split, so the log shows why FT failed.
- Tests: `transition_with_rsnxe`, `missing_rsnxe_tolerated_when_ours_was_not_sent`.

**Left:** a RIC in the response is rejected rather than covered by the MIC (we never request resources). Compatibility with a real AP is unverified: the tests use our own authenticator. An FT failure falls back to a full connect, so on hardware the log is what tells whether FT works at all.

### F5. The AIC has no FT — unchanged

A firmware limitation. Every roam is a full association; the gain comes from S4 (PT/PWE, possibly PMKSA).

### F6. ESP32-C6: no AP choice and no roaming — `[~]`

- The default `ScanMethod::Fast` stopped at the first matching AP, starting from channel 1: with APs on 1/6/11 the handset took the one on channel 1 if it could hear it at all.
- esp-radio zeroes the bitfields of the station config, so 802.11k/v/r are off and the handset held an AP until the beacons were lost (6 s).

**Change** (`crates/firmware-esp32c6/src/net/wifi.rs`):
- `ScanMethod::AllChannels` on connect (the IDF sorts by signal itself).
- `serve_link` feeds one RSSI sample per period into `Roaming` with the `ESP_ROAM` set; when a scan is due it looks for APs of the network and picks a clearly stronger BSSID. The target goes into `roam_to` (BSSID and channel) and reaches the next connect's `StationConfig` **once**, while the handset disconnects and reports the link down. The switch therefore goes through the app's protected `connect` — doing the reconnect inside `serve_link` could have been cancelled halfway. Consequence: a roam here is a full reconnect, so DHCP and the server session go with it; hence the cautious thresholds of §10.
- An interrupted scan no longer breaks the radio: esp-radio does not stop the scan in the radio when the future is dropped, and any IDF error code it does not map hits `panic!("Unknown error code")` (confirmed in the 1.0.0-beta.0 source). So `begin_scan` / `settle_scan` remember our own unfinished scan and wait for `ScanDone` or for `SCAN_SETTLE` (1.5 s; the default active scan is at most 20 ms per channel) before a scan, a connect or a disconnect. `configure_station` is not async, so it stores the settings and `connect` applies them after waiting. The user's scan retries errors for up to `SCAN_RETRY` (2 s).
- Logic tests: `pick_the_strongest_other_ap_with_margin`, `worth_needs_the_margin_over_the_average` (the ESP crate itself is not host-testable).

**Left:** the roaming logic, its thresholds and the interrupted-scan handling were not tried on hardware; the ESP does not remember channels (S1).

### F7. BTM "imminent" without candidates — `[x]`

`SmeWifi::serve_link`, the `Steered` branch: an empty candidate list gave an empty scan and a dropped link.

**Change:** `LinkLoss::Steered` does not drop the association (the radio is not left), and "imminent" without candidates becomes an ordinary roam scan over the F3 plan. Test: `btm_imminent_without_candidates_keeps_the_link`.

## 8. Implementation status

Order of work: security and stability (W1, W2, F1, R1, W3, W4), mesh (S1, F2, F3, R2, R4, F6, F7), time (S2, S3, S6), WPA3 (S4, W5, F4), the rest (W6, W7, W8, W9, R3, S7).

| Finding | State | Note |
|---|---|---|
| W1–W8, F1, F2, F3, F7, R1–R4, S2, S3, S6 | `[x]` | host tests, nothing on hardware |
| S1 | `[~]` | not on the ESP |
| S4 | `[~]` | no PMKSA on the AIC |
| S7 | `[~]` | the AIC derives after the scan, the ESP unchanged |
| W9 | `[~]` | to be tried on hardware |
| F4 | `[~]` | a RIC is rejected, compatibility with a real AP unverified |
| F6 | `[~]` | thresholds and the interrupted scan unverified |
| S5 | `[~]` | the timestamps are in, the measurement is not |
| S8 | `[ ]` | only after a measurement on hardware |
| F5 | — | an AIC8800 firmware limitation |

## 9. New modules and shared rules

| Where | What |
|---|---|
| `crates/ieee80211/src/policy.rs` (new) | `KnownChannels` (S1), `known_channels_enough` (S1), `roam_channels` (F3), `Blocklist` (R4), `ranked` (R2) and their constants — rules shared by both stations, no I/O |
| `crates/app/src/net/roam.rs` (new) | `RoamConfig`, `SME_ROAM`, `ESP_ROAM`, `Roaming` (average, hysteresis, interval), `Seen` — the roaming decision for v1b and the ESP (F2, F6) |
| `crates/ieee80211/src/stages.rs` (new) | `Stages`, the stopwatch of a bring-up; with `LfabFiles::io` in `board/dongle.rs` it gives the stage times and the U2 traffic of each dongle (S5) |
| `crates/ieee80211/src/sme.rs` | `Candidates` (W1), `supervise_until` (F1), `roam_scan` (F3), `SaeCache` (S4), `sae_random` (W8), SA Query (R3), `LinkLoss::SaQueryTimeout`, `ConnectError::Kicked` (S6) |
| `crates/ieee80211/src/keys.rs`, `rxq.rs` | `RxPn`, `StaKeys::accept`, `open`, `sta_rx_key`, `data_tid`, `rxq::Released` (W4), the RSC in `Key::Group` (W6) |
| `crates/wpa/` | the TPTK in `fourway.rs` (W2), 8 selectors in `rsn.rs` (W3), the RSC and the GTK length (W6), `crypto::psk_from_hex` (S7), `crypto::ct_eq`, `eapol::set_rsc`, the FT checks in `ft.rs` (F4) |
| `crates/proto/src/persist.rs` | `TAG_NET_CHANNELS` (15), `NetChannels`, `net_channels_key`, `MAX_NET_CHANNELS` (S1) |
| `crates/firmware-lpc55/src/board/` | `dongle.rs`: `CHIP_UP`, `wait_for_chip` (S2); `wifi.rs`: `SmeWifi::find` / `targets` / `roam_plan` / `roam_search`; `trng.rs`: `Trng::seed` (W8) |

## 10. Constants to tune (on site)

| Constant | Value | Where |
|---|---|---|
| Channels kept per network | 8 (a roam scan at most 24) | `policy::KNOWN_CHANNELS`, `ROAM_CHANNELS` |
| Roam scan portion / time back on the AP's channel | 3 channels / 120 ms | `policy::ROAM_SCAN_PORTION`, `ROAM_HOME_DWELL` |
| Block on an AP that kicked us | 15 s, 4 entries | `policy::KICK_BLOCK` |
| Candidates per connect / budget | 3 / 3 s | `policy::CONNECT_CANDIDATES`, `CONNECT_RETRY_BUDGET` |
| Wait for the dongle | 4 s (connect limit − 1 s) | `board/wifi.rs::DONGLE_WAIT` |
| Link counted as lasting | 10 s | `config::network::WIFI_LINK_STABLE_MS` |
| Roaming, v1b (`SoftMAC`) | threshold −70 dBm, hysteresis 5 dB, margin 8 dB, a scan every 10 s, 2 samples, weight 1/2 | `roam::SME_ROAM` |
| Roaming, v1a (ESP) | threshold −75 dBm, hysteresis 5 dB, margin 10 dB, a scan every 30 s, 5 samples, weight 1/4 | `roam::ESP_ROAM` |
| WPA3 caches | 4 PMKSAs, 4 password elements, 1 PT | `sme::PMKSA_ENTRIES`, `PWE_ENTRIES` |
| SA Query | retry 201 ms, limit 1 s, at most one per 10 s | `sme::SA_QUERY_*` |
| SAE commit / confirm | 1 s / 200 ms | `sme::SAE_COMMIT_TIMEOUT`, `RESPONSE_TIMEOUT` |
| AIC association / handshake / scan freshness | 5 s / 2 s / 10 s | `station.rs::ASSOC_TIMEOUT`, `HANDSHAKE_TIMEOUT`, `SCAN_FRESH` |
| AIC roaming | −70 dBm (the firmware's monitor), hysteresis 5, margin 8, every 10 s | `station.rs::ROAM_*` |
| ESP settle after an interrupted scan / retries | 1.5 s / 2 s | `net/wifi.rs::SCAN_SETTLE`, `SCAN_RETRY` |

## 11. Tests

- New and changed host tests: `wpa`, `ieee80211` (`tests/sme.rs`, `tests/roam.rs`, `policy`), `aic8800` (`tests/station.rs`), `rtl8821a` and `rtl8852b` (`tests/runtime*.rs`), `proto` (`persist`), `app` (`net/wifi.rs`, `net/roam.rs`). 1102 tests in `make test` altogether.
- Old tests changed on purpose: `fourway::tampered_message_3_and_replays_are_rejected` (a repeated message 1 is now answered instead of returning `Replay`), `sme::pmf_rejects_forged_deauth_and_answers_sa_query` (our own SA Query is added), `aic8800::refused_association` and `failed_attempt_and_lost_link_scan_again` (the new `StationError::Rejected`), and the `Gtk` / `Key::Group` literals after `rsc` was added.
- Commands: `make test`, `make lint`, `make build-all`, `make build-v1b` (three images), `make clippy-v1b`, `make size`, `make size-v1b` — all pass.
- v1b sizes on `main` with these changes (2026-12-09, S5 timestamps included): AIC 429.5 KiB flash / 176.4 KiB RAM / stack 28.0 of 79.2 KiB; RTL 482.9 / 176.4 / 38.9 of 79.3; AX 503.6 / 186.4 / 38.9 of 69.3 KiB (overlay 87.9 of 124 KiB).

## 12. What to check on hardware

Two OpenWrt APs, four configurations (802.11r on/off × 802.11k/v on/off) plus a forced deauthentication.

- **v1b:** time from power-on to a connection, before and after; whether FT works (the log says `FT roam ... in N ms` or `FT roam failed`); behaviour after a deauthentication (an immediate retry, another AP chosen); the roam scan in portions (whether the link and the server session survive); PMKSA on WPA3 (a reconnect without SAE); AIC8800 — whether `SM_CONNECT_REQ` accepts a PMKID (S4).
- **v1a:** joining an open network (W9); the strongest AP chosen; roaming (DHCP and the session go down — whether the thresholds are too eager); opening the network list during a roam scan (F6).
- **Measurements for S5 and S8:** the bring-up lines of S5 from a development image (one power-on per dongle is enough), and the DHCP time.
