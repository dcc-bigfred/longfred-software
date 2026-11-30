# LongFred v1b — etapy realizacji

Rozpisanie [software.md](software.md) §13 na kolejne, zamykane osobno kroki. Każdy etap kończy się zielonym `make lint test` oraz buildem wariantów ESP (`make build VARIANT=longfred-v1`, `make build VARIANT=markwtech-v1-1`); od E10 dochodzi build `longfred-v1b`.

Kolejność: najpierw wszystko, co da się w pełni sprawdzić na hoście i nie psuje wariantów ESP (E1–E6). Refaktor workspace (E7–E8) przed pierwszym kodem LPC55. Od E10 praca na płytce v1b w trzech torach: B (płytka), L (LocoNet), W (Wi-Fi USB).

Legenda: `[x]` zrobione, `[~]` w toku, `[ ]` do zrobienia. Odwołania `§n` i `Dn` dotyczą [software.md](software.md).

**2026-11-30:** naprawione stare błędy clippy `longfred-ui` (toolchain 1.97): `chart.rs`, `helpers.rs`, `slot_count.rs`, `doc-valid-idents` w `clippy.toml` (WiThrottle, LocoNet, BigFred, WiFi), zwolnienie `panic`/`expect`/`unwrap` w `tests/router.rs`. `make lint` przechodzi.

---

## Faza 1 — host, bez sprzętu

### E1. Persist v6 (`crates/proto/src/persist.rs`) — §6.9

- [x] `VERSION = 6`; dekoder przyjmuje wersje ≥ 1 (wyższe niż bieżąca: znane tagi czytane, rozszerzone pomijane).
- [x] Tagi rozszerzone (`tag >= TAG_EXT_FIRST = 12`) zapisywane jako TLV `tag, len u8, dane` — nieznany tag rozszerzony jest pomijany po długości.
- [x] `TAG_AP_PSK = 12` (hasło Soft-AP, 8 znaków `[a-z0-9]`, D23) + `ap_psk_from_entropy()`.
- [x] `TAG_PMK_CACHE = 13` (klucz cache: CRC32 z SSID i hasła + PMK 32 B).
- [x] `TAG_DISPLAY = 14` (`rotate_180`).
- [x] Nieznany bajt protokołu w `TAG_SERVER` → `last_server = None` zamiast odrzucenia rekordu.
- [x] Testy: round-trip nowych pól, zgodność v5, pomijanie nieznanego tagu rozszerzonego, rekord z przyszłej wersji.

### E2. LocoNet — kodek (`crates/proto/src/loconet/`) — §8.1

- [x] `msg.rs`: kody, długości, suma kontrolna, `LnMsg` (encode/decode) dla używanych wiadomości.
- [x] `framer.rs`: strumień bajtów → wiadomości, resynchronizacja, odrzucanie błędnych sum, bez paniki na dowolnym wejściu.
- [x] `slot.rs`: dane slotu (`OPC_SL_RD_DATA`), status, kroki prędkości, mapowanie prędkości 0..126 ↔ LocoNet, funkcje F0–F8, pakiety DCC dla F9–F28 (`OPC_IMM_PACKET`).
- [x] Testy z wektorami (np. `BF 00 03 43`), resync, test „losowe bajty nie panikują”.
- [ ] [DO WERYFIKACJI na sprzęcie] bajt DHI w `OPC_IMM_PACKET` (`0x20 | bity`, wg LocoNet PE) — porównać z monitorem JMRI.

### E3. LocoNet — adapter i protokół — §8.1–§8.3

- [x] `Protocol::LocoNet` (`as_u8 = 3`), `ProtocolSpec` (`glyph 'L'`, caps `SHARED`, `steal`, `steal_confirm`), `Transport::LocoNetBus` (+ `is_ip()`), pole `ProtocolCaps::steal_confirm` (WiThrottle/BigFred/Z21: `false`).
- [x] `LnAdapter` (przejęcie slotu, steal po potwierdzeniu, prędkość, kierunek, funkcje F0–F28, EStop = 1, GPON/GPOFF, release → COMMON, odświeżanie 100 s, LACK, ponowienia, ponowne wpięcie z przyjęciem stanu) + `split_messages`.
- [x] `Adapter::LocoNet`.
- [x] Domknięcie dopasowań: `make_adapter` (LocoNet → `LnAdapter::new(device id)`), sesja IP odrzuca `LocoNetBus`, `layout_protocol_mark` → `LN`.
- [x] Testy z symulatorem centrali (`crates/proto/tests/loconet.rs`, 15 testów).
- [ ] Do E5: domena nadal przejmuje automatycznie przy `StealNeeded` — `steal_confirm` obsłuży dialog z E4/E5 (LocoNet nie jest jeszcze podłączony w firmware, więc bez skutków).
- [ ] Do E8: sesja LocoNet musi wołać `Adapter::poll` po każdym zdekodowanym komunikacie (odpowiedzi na `SL_RD_DATA`) i nie może używać watchdoga „brak danych przychodzących” z sesji IP (cichy bus jest normalny).

### E4. UI — łącze, menu, steal, dźwignia — §7.6, §8.3, §8.4, §12

- [x] `NetInfo.link: LinkView { mode: LinkMode, cable_present }` (+ `offers_switch_to_wifi()`); firmware ESP podaje `LinkView::default()`.
- [x] Menu główne z dynamicznymi pozycjami: „Przejdź na WiFi” na pozycji 1 przy `LocoNet ∧ ¬cable` (D21), skróty cyfrowe przesunięte o 1, `Intent::SwitchToWifi` (firmware ESP: log + ignoruj; właściwa obsługa w E8).
- [x] Nakładka „Niedostępne: LocoNet” dla menu Serwer (Parowanie i Wi-Fi są pod nim); „LocoNet: jeden pojazd” przy `LocoSlot` w trybie LocoNet.
- [ ] Ta sama blokada dla `NextThrottle` w `DirectCommands` (tylko MarkWTech, bez LocoNet — niski priorytet).
- [x] `ScreenId::StealConfirm`, `AppEvent::StealRequested { throttle, loco }`, `Intent::Steal` / `Intent::StealDecline`, `UiSession::pending_steal`; Back i Stop odmawiają.
- [x] `InputEvent::DirectionNeutral` → `Action::SpeedStop` (router), także w firmware (`InputEvent`, `map_input`, `RawEvent::Switch(Direction, DIRECTION_NEUTRAL = 2)`).
- [x] i18n EN/PL/DE: `menu_switch_to_wifi`, `overlay_ln_not_available`, `overlay_ln_one_loco`, `steal_title`, `steal_question`, `hint_steal`.
- [x] Testy routera (8 nowych, w tym `LAYOUT_128X64` + profil `LONGFRED`).

### E5. Firmware ESP — domena pod nowe zdarzenia (bez zmiany zachowania ESP)

- [x] `steal_confirm` w domenie: `StealNeeded` → `AppEvent::StealRequested` (WiThrottle/BigFred: auto-steal bez zmian); `DomainState::steal` / `decline_steal`.
- [x] `lever_neutral`: dźwignia w środku blokuje `SpeedUp`/`SpeedUpFast`/`SpeedSet(>0)`, przycisk enkodera tylko zatrzymuje.
- [x] `DISTURBANCE` (100 ms) — zrobione w etapie B (zob. B1).
- [x] `ACTIVE_PROTOCOL` zamiast `SERVER.protocol`; `persist_last_server` tylko przy Wi-Fi — zrobione w E8.
- [x] `PROTO_EVENTS`: etykiety funkcji w paczkach po 4 (`RosterFunctionLabels { first, labels: [_; LABEL_CHUNK] }`), test `size_of::<ServerEvent>() <= 192`. Zmierzone na longfred-v1 release: **111 008 B → 14 624 B**, `.bss` 332 KB → 233 KB.
- [ ] `SYSTEM_CTRL` zamiast bezpośrednich `software_reset()` — razem z E7 (wydzielenie `longfred-app`).

### E6. Soft-AP WPA2 + QR (wszystkie warianty) — D23, §11.1

- [x] Hasło z NVS (`TAG_AP_PSK`), generowane przy pierwszym starcie (`storage::ensure_identity`), regeneracja `StorageCmd::RegenerateApPsk`.
- [x] esp-radio `AccessPointConfig` z `Wpa2Personal`; przy braku poprawnego hasła AP otwarty z ostrzeżeniem w logu.
- [x] Dynamiczny QR `WIFI:T:WPA;S:…;P:…;;` (`longfred_ui::qr`, `qrcodegen-no-heap`, wersja 3 = 29×29), nowy `UiView::Qr`; kreator: hasło na 1. stronie, QR dołączenia (128×64), potem URL. Na 128×32 sam tekst.
- [x] Pozycja Extras „Nowe hasło AP” (ostatnia, skróty bez zmian); `docs/provisioning.md`.
- [ ] Test na sprzęcie v1 / markwtech (telefon skanuje QR, laptop łączy się hasłem).
- [ ] **`wireless-programmer`** łączy się dziś z AP jako z siecią otwartą — wymaga podania hasła (osobne repo).

### E7. Refaktor workspace: `longfred-app` — §3.1, D20

- [x] E7a: `crates/build-support` (parsowanie `LONGFRED_*`, `LONGFRED_CHARGE_C` 0,5–0,9 z błędem builda poza zakresem, D18); Makefile `CHARGE_C`; testy w `make test` i CI.
- [x] E7b: nowy crate `crates/app` (`longfred-app`, bez HAL): domena, net (session, mdns, ping, probe, pairing_http, statyki), input (zdarzenia, quadrature), board (descriptor, raw, bridge `run(surface)`, chord, shift_layers, **`platform`** — rejestr płytki zamiast `active_variant()`), config (bez mapy MCP i stałych z `build.rs`), storage (`StorageCmd`, kanały, `apply_cmd`, `run` nad **`PersistBackend`** + `Entropy`), power (`BatterySample`, `report_sample` z `BatteryCurve`, sen), ui (adapter, i18n, view), **`system::reset`** (hak rejestrowany przez czip zamiast `software_reset()` — prostsze niż kanał `SYSTEM_CTRL` z planu, działa też w kodzie startowym). Firmware ESP: moduły-nakładki `pub use longfred_app::…::*` + sterowniki. MCP23017 (`expander.rs`, `config/board.rs`) zostaje w ESP — to dane płytki v1.
- [x] E7c: `app::net::wifi` — trait **`WifiControl`** + `run_connection` (maszyna stanów z auto-rejoin), **`WifiCmd::Disable` / `Enable`** (park radia dla LocoNet, powrót do ostatniej sieci), `status_task` / `config_task` w app; ESP: `EspWifi`. `StartAp`/`StopAp` przesunięte do W6 (Soft-AP na ESP startuje osobną ścieżką przy boot).
- [x] E7d: `longfred_ui::panel::Framebuffer` (DrawTarget, śledzenie brudnego okna) + `ssd13xx::init_sequence` (bajt w bajt jak crate `ssd1306` 0.10, test) + `app::ui::panel::Ssd13xx<PanelBus>`; ESP: `I2cPanel`; crate `ssd1306` usunięty.
- [x] E7e: `crates/firmware` → `crates/firmware-esp32c6` (pakiet `longfred-firmware-esp32c6`); Makefile, CI, README, ARCHITECTURE, `check-variant-cfgs.sh` (sprawdza `crates/firmware*/src` i zabrania `variant-` w `crates/app`); clippy `longfred-app` w CI.
- [x] Rozmiar (pełny `check-esp32c6-size.sh`): longfred-v1 1,01 MiB flash, **RAM statyczny 309 KB (70 %)** — przed v1b markwtech miał 403 KB (91 %).
- [ ] Regresja ESP na sprzęcie (§14.3): wygląd OLED (nowy sterownik), jazda, provisioning WPA2, OTA, sen, bateria.

### E8. Logika łącza i LocoNet w `app` (host) — §6.11, §7

- [x] Testy `longfred-app` na hoście (dev-dependencies: `embassy-time/std`, `critical-section/std`) — w `make test` i CI. Przy okazji ruszyło 10 starszych testów domeny, których CI nie uruchamiał.
- [x] FSM łącza `app::link::LinkFsm` (7 testów): start z kablem → LocoNet bez Wi-Fi (D7), start bez kabla → Wi-Fi po oknie splash; wpięcie w Wi-Fi → `HANDOVER_REQUEST` (bezpieczny stop) → `HandoverDone` lub timeout 500 ms → `WifiCmd::Disable` + LocoNet (D5, D6); przepinanie w LocoNet tylko aktualizuje widok (D12); „Przejdź na WiFi” tylko bez kabla → `WifiCmd::Enable` (D21). Zadanie `link::run`, statyki `LINK`, `LN_CABLE`, `LINK_CTRL`, `HANDOVER_REQUEST`.
- [x] Magistrala `app::loconet::bus` (4 testy): `BusTiming` (CD 20 + master 6 + priorytet 20→0 bitów), `EchoCheck` (kolizja = różnica echa), `CableDetector` (MARK 250 ms / SPACE 100 ms).
- [x] Sesja `app::loconet::run(impl LnUart)`: wykrywanie kabla, sesja aktywna przy `LINK = LocoNet ∧ kabel`, kolejka z licznikiem prób (BREAK + ponowienie, maks. 25, `Alert` „LocoNet: bus busy”), timeout echa 5 ms, `poll` po każdym bajcie i co 250 ms, keep-alive co 100 s, komendy przy odpiętym kablu odrzucane, `ACTIVE_PROTOCOL = LocoNet`, `CONN`. **Bez testu na hoście** (asynchroniczna pętla) — do sprawdzenia na płytce (L1–L3).
- [x] Adapter: prędkość/kierunek wysłane w trakcie przejmowania slotu są zapisywane do slotu po aktywacji (start od 0 przy przekazaniu, D5); przy cichym wznowieniu po ponownym wpięciu kasowane (D12). Test.
- [x] Sesja IP: czeka, gdy łącze to LocoNet; kończy się przy przełączeniu (komenda złapana w wyścigu wraca do kanału); nie nadpisuje `CONN` w trybie LocoNet; ustawia `ACTIVE_PROTOCOL`.
- [x] Domena: `safe_stop_all` (prędkość 0 + zwolnienie, loki zostają w slotach), `acquire_current_for_loconet` (tylko bieżący slot, prędkość 0, kierunek z dźwigni) przy pierwszym połączeniu LocoNet; powrót na Wi-Fi = istniejący reacquire (bieżący lok z ostatnią prędkością, D22); `persist_last_server` tylko dla protokołów IP; start z kablem i wpięcie w trakcie kreatora Wi-Fi → od razu HUD; `Intent::SwitchToWifi` → `LINK_CTRL`. UI widzi prawdziwe `LINK`.
- [x] `DISTURBANCE` (100 ms blokady jazdy) — zob. B1.

### E9. Suplikant `crates/wpa` (host) — §9.4

- [x] Crate `longfred-wpa` (`no_std`, bez alloc, RustCrypto: sha1, hmac, pbkdf2, aes, aes-kw), w `make test` i CI.
- [x] Kryptografia: PMK (PBKDF2-HMAC-SHA1, 4096) — wektory IEEE 802.11 Annex J.4; PRF-SHA1 — wektor Annex J.3; AES key wrap — wektor RFC 3394; PTK (KCK/KEK/TK) dla AKM 2 + CCMP; MIC HMAC-SHA1-128.
- [x] Ramki EAPOL-Key (RSN): budowa, parsowanie, podpis i weryfikacja MIC (porównanie w stałym czasie).
- [x] RSNE WPA2-PSK/CCMP, KDE GTK, dopełnienie key data.
- [x] 4-way + group handshake: `Supplicant` (STA) i `Authenticator` (Soft-AP, D23); test end-to-end STA ↔ AP (zgodny TK i GTK), złe hasło (MIC przy wiadomości 2), powtórzenia (replay), zmanipulowana wiadomość 3, wymuszona zmiana RSNE (downgrade).
- [ ] Cache PMK w NVS (`TAG_PMK_CACHE`) po stronie sterownika (W5).
- [ ] PSK-SHA256 (AKM 6) + PMF (IGTK, AES-CMAC), FT-PSK (AKM 4: PMK-R0/R1, MDIE/FTIE), 802.11k/v (Neighbor Report, BTM) — W7.
- [ ] WPA3-SAE / FT-SAE (P-256, H2E), tryb mieszany — W8. Wymaga sprawdzenia możliwości fmacfw (O2).

## Faza 2 — płytka v1b

### E10. Szkielet `crates/firmware-lpc55` (B0) — §5

- [x] **Osobny workspace** `crates/firmware-lpc55` (wykluczony z głównego): `embassy-nxp` z gita, wszystkie crate'y embassy załatane `[patch.crates-io]` na tę samą rewizję — w jednym grafie może być tylko jeden `embassy-time-driver`, a ESP32-C6 zostaje przy wersjach z crates.io.
- [x] Rewizja embassy **`08923a1a` (2026-11-13)** — ostatnia zgodna z Rust 1.97 (HEAD wymaga 1.100: stabilny typ `!`), ma już `invert_tx` w USART LPC55. `rust-toolchain.toml`: target `thumbv8m.main-none-eabihf`.
- [x] `memory.x`: FLASH 0x0 / 0x9D000 (do czasu bootloadera W9), RAM SRAM0–3 256 KiB (SRAM4 i USB RAM zostawione na bufory USB1).
- [x] `main`: RTT + `log` (`rtt-target`), hak resetu (`SCB::sys_reset`), panic → log + reset, rejestracja platformy (`DESCRIPTOR` v1b, dzielnik baterii 3,7625 z `build-support`), zadania: storage, domena + watchdog, `link::run`, `loconet::run`.
- [x] `LpcLnUart` (`LnUart`): FC2 TX z inwersją, FC7 RX odpytywany z FIFO co 100 µs (odporny na anulowanie), BREAK przez `TXBRKEN`, poziom linii z rejestru GPIO PIN. **Obejście:** metadane `nxp-pac` nie znają `PIO1_25` jako FC2_TXD — USART wstaje na wolnym `PIO0_27`, potem IOCON przełącza FC2_TXD na `PIO1_25`, a `PIO0_27` wraca na GPIO z pull-down. [DO WERYFIKACJI oscyloskopem, L1.]
- [x] Tymczasowo: `VolatileStore` (ustawienia w RAM, gdy U2 nie odpowiada).
- [x] **TRNG** (`board::trng`, blok RNG `0x4003_A000`) zamiast `WeakEntropy`: zasilenie oscylatorów (`PDRUNCFG0.PDEN_RNG`), zegar, test χ² on-line i podnoszenie `SHIFT4X` aż max χ² ≤ 4 (jak `fsl_rng` NXP), odczyt dopiero przy `REFRESH_CNT = 31`; wszystkie pętle oczekiwania ograniczone. Przy nieudanym teście błąd w logu i słowa RNG mieszane z licznikiem. [DO WERYFIKACJI na płytce: czas akumulacji, wartości χ².]
- [x] Makefile: `build-v1b`, `build-v1b-release`, `flash-v1b` (probe-rs), `size-v1b`, `clippy-v1b`; `lint` sprawdza też format v1b. `scripts/check-lpc55-size.sh`. CI: zadanie `v1b` (fmt, clippy `-D warnings`, budżet, artefakt ELF). Strażnik cech wariantów obejmuje `crates/firmware-lpc55`.
- [x] **Rozmiar (release, domena + UI + proto + LocoNet): 205,6 KiB flash (36 % budżetu 560 KiB), 63,1 KiB RAM statycznego (28 % z 224 KiB).**
- [ ] **Zegary:** `embassy-nxp` nie konfiguruje zegara rdzenia — po resecie FRO 12 MHz. Do zrobienia na płytce: FRO_HF 96 MHz + napięcie DC-DC dla tej częstotliwości (O5), kondensatory kwarcu 16 MHz dla PLL PHY USB1, WWDT, BOD, odczyt rewizji krzemu.
- [ ] Na sprzęcie: start, log RTT przez TC2030, ROM ISP przez USB0.

### Tor B — płytka

- [~] B1 (kod gotowy, bez sprzętu):
  - [x] `LongFredSurface` przeniesiony do `longfred-app` (wspólny dla v1 i v1b); v1 bez zmian zachowania.
  - [x] `app::input::tca9555`: dekoder (debounce 2 odczyty, przyciski aktywne niskim, dźwignia 3-pozycyjna przód/środek/tył, oba styki = środek) — 4 testy; pętla nad `embedded-hal-async` I²C z rekonfiguracją co 1 s i resetem stanu po błędzie I²C.
  - [x] v1b: mapa pinów U5/U6 (`board/inputs.rs`, Back → `ButtonId::Stop` jak w v1), I²C FC1 400 kHz (`PIO0_13`/`PIO0_14`) jako współdzielona magistrala (`embassy-embedded-hal`), most `LongFredSurface`.
  - [x] Enkoder na PINT (oba zbocza A/B + `QuadratureDecoder`), przycisk enkodera `PIO0_28` (debounce 50 ms), `EStop` `PIO1_4` (stabilny 10 ms) — wewnętrzne pull-upy.
  - [x] `DISTURBANCE` (§8.5): `app::domain::disturbance` — `report()` z dowolnego zadania, `Gate` w domenie: przez 100 ms od ostatniego zgłoszenia odrzucane są zmiany prędkości i kierunku (Stop, `SpeedSet(0)`, EStop przechodzą; „stop + zmiana kierunku” → tylko stop). Ruch dźwigni w oknie jest odkładany (dźwignia traktowana jak środek = blokada jazdy) i wykonywany po oknie. Źródła dziś: błędy I²C ekspanderów i ładowarki. 3 testy.
  - [ ] Kolejne źródła `DISTURBANCE`: utrata USB1 (W1), BOD, seria błędów ramek LocoNet (L1).
  - [x] Odczyt ekspanderów po `/MCP_INTA` (`PIO1_28`, PINT, poziom niski) + odczyt zapasowy co 50 ms; co 10 ms tylko w trakcie potwierdzania zmiany (debounce), minimalny odstęp odczytów 10 ms (zablokowany INT nie zrobi pętli). Test `settling`.
  - [x] `board::i2c_bus::RecoveringI2c` — wspólna magistrala FC1 z limitem 50 ms na transakcję; po timeoucie lub błędzie magistrali (nie po zwykłym NACK) przejęcie linii jako GPIO, do 9 impulsów SCL przy SDA trzymanym nisko, STOP, przywrócenie IOCON. Używają jej ekspandery, ładowarka i OLED. [DO WERYFIKACJI na płytce: czy FC1 wraca do pracy bez resetu Flexcommu.]
  - [ ] Na sprzęcie: skan I²C (0x20, 0x21, 0x6B), wszystkie przyciski, joystick, dźwignia, enkoder, szpilka < 10 ms na EStop.
- [~] B2 (kod gotowy, bez sprzętu):
  - [x] Rysowanie (`UiView` → `Framebuffer`), fonty i splash przeniesione do `app::ui::render` (`run(Ssd13xx<impl PanelBus>)`); ESP zostawia tylko `I2cPanel` i opakowanie zadania.
  - [x] v1b `board::display`: CS/DC/SCK = 0, impuls RST 10 ms, sonda I²C `0x3C` → ACK: I²C (FC1, CS/DC trzymane nisko), brak ACK: SPI mode 0 8 MHz na FC3 (CS/DC jako GPIO); `/EPD_BUSY` z wewnętrznym pull-down; `rotate_180` z NVS (`PERSIST_LOADED`, czekanie ≤ 1 s).
  - [x] FC3 SCK: metadane `nxp-pac` znają SCK tylko na `PIO0_0` — FC3 startuje na wolnym `PIO0_0`, potem IOCON przenosi SCK na `PIO0_6` (funkcja 1) [DO WERYFIKACJI na płytce].
  - [ ] SPI z DMA — dziś blokujące porcje po 128 B z `yield_now` (~1,1 ms na klatkę przy 8 MHz).
  - [x] Pełna ponowna inicjalizacja kontrolera co 60 s i po błędzie wysyłki klatki (002 §5.6) — wspólne dla wszystkich wariantów (`app::ui::render`); pole `display.rotate_180` w Web Serial (B6).
  - [ ] Test na płytce: J10 SPI (domyślne zworki), J10 I²C (JP1–JP4), Waveshare SSD1315 na J5.
- [~] B3 (kod gotowy, bez sprzętu):
  - [x] `app::power::charger` — kontrakt SGM41511 (WD_RST pierwszy, IINDPM, SYS_MIN, ICHG = min(PACK_MAH × CHARGE_C / 60, 16) × 60 mA, ITERM ≈ C/10, VREG 4,112 V, WATCHDOG off, VINDPM 4,5 V, BATFET_DIS = 0); zapis read-modify-write z odczytem kontrolnym; status REG08/REG09 (VBUS, ładowanie, NTC) w `CHARGER`; kontrola co 30 s i ponowny zapis po błędzie albo resecie watchdoga. 6 testów.
  - [x] `BatteryCurve::LIPO_V1B` (3350…4110 mV); `charging` z `CHARGER`.
  - [x] v1b: ADC0 16 bit z uśrednianiem ×16 — VBAT (`PIO0_31`) co 10 s, CC1/CC2 (`PIO0_15`/`PIO1_8`) co 1 s → `cc_advert` → `iindpm_for` → limit wejścia ładowarki; współczynnik baterii platformy = 3300/65535 × 3,7625.
  - [ ] **Bity rejestrów SGM41511 [DO WERYFIKACJI]** z pełną kartą (mapa jak BQ25601).
  - [ ] Przerwanie `/CHG_INT` (PIO0_24) — dziś wystarcza odpytywanie statusu co 1 s.
  - [x] Próg Wi-Fi (`app::power::wifi_gate`): mediana 3 próbek < 3350 mV → `WIFI_POWER_OK = false`, z powrotem od 3500 mV albo przy ładowaniu; v1b mierzy VBAT co 1 s w trybie Wi-Fi, a przy niskiej próbce dobiera 2 próbki co 300 ms. 4 testy.
  - [ ] Nakładka NTC i komunikat „Bateria za słaba na Wi-Fi” w UI.
  - [ ] Kalibracja ADC (embassy-nxp jej nie robi) i pomiar współczynnika na płytce.
- [~] B4 (kod gotowy, bez sprzętu):
  - [x] `app::storage::ab::AbStore` — zapis ustawień A/B w dwóch sektorach 4 KiB (magic, licznik, długość, CRC); zawsze nadpisuje starszą kopię. 3 testy, w tym zanik zasilania w trakcie programowania.
  - [x] `app::storage::spi_nor::SpiNor` — GD25Q64 (JEDEC `C8 40 17`, READ/PP z podziałem na strony 256 B/SE 4 KiB/WIP, deep power-down) nad `embedded-hal-async` `SpiDevice`.
  - [x] v1b: storage używa U2 (sektory od 0x000000); gdy flash nie odpowiada → ustawienia w RAM + błąd w logu.
  - [ ] **`embassy-nxp` nie ma sterownika HS_SPI (Flexcomm 8)** — na razie SPI programowe (bit-bang) na tych samych pinach (`PIO1_2`/`PIO0_26`/`PIO1_3`, CS `PIO1_1`). Sprzętowy HS_SPI z DMA potrzebny przed W3 (blob AIC, setki KiB). Wymaga UM11126.
- [ ] B5: DPD + wybudzenie ENC_SW na PIO0_28 (§6.10, §17).
- [~] B6 (kod gotowy, bez sprzętu):
  - [x] Protokół `longfred_proto::webserial`: ramka `COBS(kind | seq u16 | body | CRC-16/CCITT-FALSE)` + `0x00`, odpowiedź `kind | 0x80` ze statusem; Hello/Info (JSON), Get/PutSettings (ten sam JSON co HTTP), nowe hasło AP, obrót ekranu, BlobBegin/Data/Commit/Status, EnterIsp, Reboot. 7 testów (wektory COBS i CRC, resynchronizacja, uszkodzona ramka, ramka maksymalna).
  - [x] `app::usbcfg::run(impl SerialPort, BlobWriter, wersja)` — ustawienia przez `ReplaceRecord` + `STORAGE_ACK` (jak serwer HTTP Soft-AP). `BlobWriter`: obszar U2 0x010000 (1 MiB), nagłówek w sektorze 0 zapisywany **po** sprawdzeniu SHA-256 kopii odczytanej z flasha, dane sekwencyjnie z kasowaniem sektorów w locie, powtórzona porcja po zgubionym ACK przyjmowana bez zapisu. 4 testy.
  - [x] `SharedNor` — U2 współdzielony przez zapis ustawień A/B i zapis bloba (mutex na operację).
  - [x] Sterownik `board::usb0` (`embassy-usb-driver` dla kontrolera USB0 FS): lista endpointów i bufory w ostatnim 1 KiB USB SRAM, EP1–EP4 bulk/interrupt 64 B, EP0 z obsługą SETUP/DATA/STATUS, adres po etapie statusu, VBUS z `PIO0_22`, zegar FRO 96 MHz / 2 z odzyskiem zegara z SOF. `embassy-usb` (tylko rola `device` + CDC-ACM) z tej samej rewizji embassy.
  - [x] Zadanie `usb` w v1b: CDC-ACM + `usbcfg::run`; hak `system::enter_isp` → ROM `runBootloader` (adres drzewa API i argument **[DO WERYFIKACJI w UM11126]**; przy nieprawidłowym wskaźniku reset).
  - [x] Strona `tools/webserial/index.html` (jeden plik, bez budowania): połączenie, informacje, formularz ustawień (Wi-Fi, hostname, BigFred, lista loków, obrót ekranu), nowe hasło AP, kontener `LFAB` z plików AIC (+ SHA-256) z postępem i ponowieniami, wejście w ISP, restart. Ramkowanie JS sprawdzone tymi samymi wektorami co Rust.
  - [ ] VID/PID: dziś testowy `1209:0001` (pid.codes) — przed wydaniem kitu własny PID z pid.codes.
  - [ ] Na płytce: enumeracja (Linux, Windows, macOS), Web Serial w Chrome/Edge, zapis bloba ~400 KiB, `blhost` po wejściu w ISP.

### Tor L — LocoNet

- [ ] L1: FC2/FC7 16 666 bd, TXPOL, BREAK, detekcja kabla (oscyloskop).
- [ ] L2: dostęp do magistrali na sprzęcie (kolizje z drugim pilotem).
- [ ] L3: sesja + `LinkMode` + przekazanie Wi-Fi → LocoNet; jazda z DCS52/DCS240 + monitor JMRI.
- [ ] L4: start z kablem, powrót do Wi-Fi (po W5), uśpienie w LocoNet.

### Tor W — Wi-Fi USB

- [~] W1 — polityka portu gotowa, host USB1 nie:
  - [x] `app::usb_port::PortFsm` + `USB_PORT` (§9.1): zapotrzebowanie (Wi-Fi) ∧ bateria → EN; `VBUS_valid` ≤ 100 ms (inaczej „boost nie wstał” i restart), oczekiwanie na urządzenie bez wyłączania portu (po 2 s „Włóż moduł Wi-Fi”), uruchamianie ≤ 15 s, OC → natychmiast EN = 0 i ponowienie po 5 s, restart 200 ms, po 3 porażkach `Disabled` do resetu, `Rejected` / `NoFirmware` do zmiany zapotrzebowania; licznik prób zerowany po udanym starcie. 7 testów.
  - [x] `board::usb1_host` — host IP3516HS według sterownika NXP SDK (`usb_host_ip3516hs.c`, `fsl_clock.c`, `usb_phy.c`; BSD-3): PLL PHY ×30 z kwarcu 16 MHz, kalibracja PHY (wartości płytki LPCXpresso55S69), reset kontrolera, lista ATL i bufory w USB SRAM (bez ostatniego 1 KiB USB0), podłączenie/reset portu/prędkość, potoki control i bulk (po jednym PTD i buforze), przerwanie z mapą zakończeń, przerwanie transferu przy porzuceniu future. Bitów USBPHY/zegarów nie brałem z pamięci — z nagłówka urządzenia SDK i `nxp-pac`.
  - [x] `aic8800::usb_enum` — SETUP, deskryptory, wybór endpointów jak w fdrv, wysunięcie MSC (BOT `START STOP UNIT`); 6 testów.
  - [x] `board::dongle` — zadanie: `PortFsm` → `USB_A_EN` (`PIO1_29`), OC przez `USB1_OVERCURRENTN` (`PIO1_30`, funkcja 4) i `PORTSC.OCA`, enumeracja (adres 1), MSC → wysunięcie, DC/DW → pliki z kontenera `LFAB` w U2 (`LfabFiles`), `dw::bring_up`, `open_sta`; `USB_PORT` dla UI. Zapotrzebowanie: łącze Wi-Fi ∧ próg baterii.
  - [ ] `VBUS_valid` portu nie jest czytany (przyjęte po 20 ms) — odczyt z USBPHY/pinu 36 przy bring-upie.
  - [ ] Wszystko powyżej na płytce z TX1U. Uwaga: `embassy-usb` w przypiętej rewizji ma już rolę **host** (enumeracja, klasy hub/MSC/CDC) — do oceny zamiast `cotton-usb-host` (§9.2); sterownik kontrolera IP3516HS i tak trzeba napisać.
- [ ] W2: MSC eject → enumeracja WLAN (tryb MSC prawdopodobnie `A69C:5721` — [DO WERYFIKACJI z TX1U]).
- [ ] W3: blob z U2 → start fmacfw, komunikaty, skan (najpierw O2: przegląd możliwości fmacfw w źródłach Linux).
  - [x] **O2 — przegląd sterownika Linux:** [aic8800.md](aic8800.md). Ustalenia: TX1U = AIC8800DW (`A69C:88DD`), firmware w ROM, host wysyła tylko patch Wi-Fi (~32 KB) i tablicę patchy (~1 KB) + ~5,6 KB tablic konfiguracji radia **zapisanych w źródle sterownika**; Soft-AP, SAE (zewnętrzne uwierzytelnienie), FT (`update_ft_ies`), PS off — wspierane; 4-way/SAE liczy host (nasz `longfred-wpa` potrzebny w pełnym zakresie); przekazywanie ramek akcji WNM/RRM do hosta niepewne. Licencja sterownika niejednoznaczna (GPL-2 vs GPL-2+) → decyzja O3 rozszerzona o tablice.
  - [x] **Start AIC8800DC/DW przeniesiony ze sterownika Linux** (`crates/aic8800`, [aic8800.md](aic8800.md) §4): `dw::bring_up(impl Dongle, impl FirmwareFiles, Variant)` — konfiguracja USB, `system_config_8800dc` (+ BBPLL, tablice z maskami), patch Wi-Fi, patch config (wifisetting, LDPC, AGC, txgain, plik tablicy patchy), kalibracja DPD, userconfig, watchdog, start LMAC (`0x150000`, DUMMY), inicjalizacja FullMAC aż do `ME_CHAN_CONFIG`. Identyfikatory komunikatów (`msg_ids.rs`, 338), układ struktur (`lmac.rs`) i tablice (`tables_dc.rs`) policzone kompilatorem C z nagłówków/źródeł sterownika z jego flagami builda — nie przepisywane ręcznie. `userconfig.rs` z wartościami domyślnymi i parserem jak w sterowniku. Testy: 5 na symulowanym donglu (pełna kolejność i zawartość komunikatów U02, „H”, pominięcie kalibracji, brak userconfig → `TXPWR_OFST`, błędy) + jednostkowe. **Poprawka:** `DBG_MEM_BLOCK_WRITE` w fdrv ma zawsze 520 B (wcześniej 1024).
  - [ ] `ME_CONFIG` / `ME_CHAN_CONFIG` pochodzą ze stanu cfg80211 hosta — porównać ze zrzutem usbmon TX1U; tak samo cała sekwencja startu.
  - [ ] Implementacja `Dongle` nad hostem USB1 (W1) i `FirmwareFiles` nad kontenerem `LFAB` w U2; obsługa wskazań (`*_IND`) i ścieżki danych (W4).
  - [x] Crate `longfred-aic8800` (no_std, bez alloc): lista VID/PID i tryb MSC, ramka komendy (`len+4`, typ `0x11`, nagłówek komunikatu), podział transferu bulk IN na komunikaty i pakiety danych, komunikaty `TASK_DBG` (odczyt/zapis/zapis blokowy/maska/start aplikacji), stałe startu DW i dzielenie wysyłki na bloki. 9 testów; w `make test` i CI.
  - [x] Parser kontenera `longfred_proto::aic_blob` (`LFAB` v1: nagłówek, tabela plików, zakresy, CRC32 każdego pliku). 3 testy + test na kontenerze wygenerowanym funkcją `buildContainer` ze strony Web Serial (fixture).
- [~] W4/W5 — protokół gotowy, bez hosta USB1:
  - [x] `link::MsgLink` — `Dongle` nad potokami bulk komunikatów (osobne EP komunikatów, jak `CONFIG_USB_MSG_OUT/IN_EP`); potwierdzenie dopasowane po identyfikatorze, pozostałe komunikaty do `IndicationSink`.
  - [x] `sta`: `MM_START`, wzmocnienie RX, `MM_SET_COEX`, `MM_ADD_IF` (`open_sta`), `SCANU_START`, `SM_CONNECT`, `MM_KEY_ADD`, `ME_SET_CONTROL_PORT`, `SM_DISCONNECT`; parsery `SCANU_RESULT_IND` (BSSID, SSID), `SM_CONNECT_IND`, `SM_DISCONNECT_IND`, `SM_EXTERNAL_AUTH_REQUIRED_IND`. Układy z kompilatora C.
  - [x] `data`: ramka TX (`txdesc_api` 28 B, potwierdzenie i wyrównanie dla EAPOL), nagłówek RX (`hw_rxhdr`, pola bitowe z kompilatora), 802.11 → 802.3 (QoS, HTC, nagłówek zabezpieczeń wg `decr_status`, LLC/SNAP), A-MSDU.
  - [x] `wpa_sta::WpaStation` — WPA2-PSK: `SM_CONNECT` z RSNE, EAPOL przez ścieżkę danych, po komunikacie 4 klucze i port; test end-to-end z `Authenticator`.
  - [x] `reorder::ReorderWindow` — okno BA jak w sterowniku (64, 50 ms; EAPOL bez czekania, stare ramki przekazywane, duplikaty odrzucane, przesunięcie okna przy skoku); 5 testów.
  - [x] `rx_path::RxPath` — dyspozytor bulk IN danych: konwersja do Ethernetu, reorder per TID w puli ramek wywołującego, EAPOL → suplikant, potwierdzenia TX (typ `0x12`), komunikaty. Odstępstwa (pamięć MCU): A-MSDU i ramki większe niż slot bez reorder, fragmenty odrzucane.
  - [x] `net::NetBridge` — `embassy_net_driver::Driver` (0.2, jak w `app`) nad kanałami ramek, stan łącza, MAC. `embassy-net-driver-channel` z przypiętej rewizji używa już `xarxa-driver`, niezgodnego z `embassy-net` 0.9.
  - [x] Kredyty TX: przy `CONFIG_PER_STA_FC = n` sterownik ich nie egzekwuje (zmniejszanie w `#if 0`) — tylko odbierane jako komunikat.
  - [ ] Zadanie-runner na płytce (host USB1 → `MsgLink` + `RxPath` + `NetBridge` + `WpaStation`), DHCP/mDNS/sesje.
- [ ] W5: WPA2-PSK z cache PMK, próg baterii, przełączanie z LocoNet.
- [ ] W6: Soft-AP WPA2.
- [ ] W7: FT-PSK + 11k/v.
- [ ] W8: WPA3-SAE, tryb mieszany, PMF.
- [ ] W9: bootloader embassy-boot + OTA + powrót.

### E-Z. Zamknięcie

- [ ] Wydanie (`release.yml`), dokumentacja (§14.5), pomiary czasu pracy, decyzje O1–O8.
- [ ] **TODO licencja (O3, użytkownik zajmie się później):** sterownik AIC8800 bez SPDX, `MODULE_LICENSE("GPL")` vs `debian/copyright` „GPL-2”; tablice konfiguracji radia DC/DW przeniesione z kodu sterownika do `crates/aic8800/src/tables_dc.rs` (warianty a/b/c w [aic8800.md](aic8800.md) §6); niespójność `LICENSE` (GPL-3.0) vs `Cargo.toml` (Apache-2.0). Rozstrzygnąć przed wydaniem v1b.
