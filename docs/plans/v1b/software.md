# LongFred v1b — plan oprogramowania (firmware)

Data: 2026-11-27, zmiany 2026-11-30 (drugi chip Wi-Fi RTL8811AU, D26–D31) i 2026-12-01 (trzeci chip RTL8852BU/RTL8832BU, D32–D35). Dotyczy repozytorium `longfred` (firmware). Wejście sprzętowe: `longfred-hardware/context/plans/v1b/` — [000-intro], [001-usb-version], [002-changes] (MCU, piny, port rozszerzeń, §5.6 odporność, §7 polityka portu), [003-schematics], [004-pre-review-1], [005-nets], [006-loconet-optional-port] — oraz `v1a/oled.md`, `v1a/charging.md`, `v1a/b2-tca9555.md`. Zasady kodu: [ARCHITECTURE.md](../../../ARCHITECTURE.md), [CODING-GUIDELINES.md](../../../CODING-GUIDELINES.md).

Przy konflikcie: decyzje z §1 tego pliku wygrywają z planami sprzętowymi w sprawach firmware. W sprawach elektrycznych wygrywa schemat KiCad.

Oznaczenia: **[DO WERYFIKACJI]** — fakt do potwierdzenia w UM11126, karcie albo kodzie źródłowym sterownika Linux. **[OTWARTE]** — decyzja użytkownika jeszcze nie zapadła.

---

## 1. Rejestr decyzji (2026-11-27)

| # | Temat | Decyzja |
|---|---|---|
| D1 | Kolejność prac | **Równolegle**: wspólny refaktor i bring-up płytki, potem trzy tory naraz — LocoNet, Wi-Fi (USB), reszta płytki (§13) |
| D2 | Sprzęt do rozwoju | **Tylko docelowe płytki v1b** (bez LPCXpresso). Konsekwencje w §15 |
| D3 | Provisioning | **Trzy drogi**: USB0 (Web Serial), Soft-AP przez dongle, wpisywanie hasła na urządzeniu (ekran `wifi_password` już jest) |
| D4 | Plik planu | `longfred/docs/plans/v1b/software.md` (ten plik) |
| D5 | Wi-Fi → LocoNet (wpięcie kabla) | **Bezpieczny stop**: przed odłączeniem Wi-Fi wysyłamy prędkość 0 do przejętych loków i je zwalniamy. LocoNet startuje od prędkości 0 |
| D6 | Wyzwalanie trybu LocoNet | **Stan kabla**: dopóki kabel jest wpięty, pilot jest w LocoNet. „Przejdź na WiFi” pojawia się dopiero po odpięciu |
| D7 | Start pilota | **Według kabla przy starcie**: kabel wpięty → od razu LocoNet, bez kreatora Wi-Fi. Brak kabla → Wi-Fi. Trybu nie zapisujemy w NVS |
| D8 | Loki w LocoNet | **Tylko bieżący throttle slot.** W trybie LocoNet jeździ jeden pojazd. Przełączanie slotów i źródło listy loków to [OTWARTE] O1 |
| D9 | Centrale LocoNet | **Digitrax DCS52 / DCS210 / DCS240** (standardowy protokół slotów, F9–F28 przez `OPC_IMM_PACKET`) |
| D10 | EStop / Stop w LocoNet | **Tylko własny lok**: EStop → prędkość 1 (awaryjny stop DCC) w slocie, Stop → prędkość 0. Zasilanie toru tylko z menu (`OPC_GPON`/`OPC_GPOFF`) |
| D11 | Slot zajęty (IN_USE) | **Pytamy użytkownika**: nowy dialog potwierdzenia przejęcia (steal) |
| D12 | Odpięcie kabla w LocoNet | **Nic się nie dzieje.** Przepinanie kabla to norma. Brak nakładek i alarmów. Po odpięciu w menu pojawia się tylko „Przejdź na WiFi”. Po ponownym wpięciu pilot płynnie wraca do tego samego slotu |
| D13 | Blob AIC8800 → flash U2 | **Przez narzędzie USB0** (Web Serial) |
| D14 | Aktualizacja firmware | **ROM ISP przez USB0** (bootloader NXP) **oraz OTA przez Wi-Fi** (bootloader + staging w U2) |
| D15 | Zabezpieczenia Wi-Fi | **Wszystkie**: sieć otwarta, WPA2-PSK, FT-PSK (802.11r) + 802.11k/v, WPA3-SAE oraz tryb mieszany WPA2/WPA3 (PMF) |
| D16 | Licencja | **Port sterownika z Linuksa, firmware na GPL** (zgodność wersji GPL — §16, O3) |
| D17 | Wyświetlacze v1b | **J10 SSD1306 128×64 z autodetekcją SPI/I²C** oraz **moduł Waveshare SSD1315 SPI na J5**. SPI nie wchodzi do wariantów ESP — **zmienione** planem v1a (D42): SPI2 wchodzi do ESP pod cechą `display-autodetect`. Mapa TCA9555, sonda panelu, `PanelProfile`, `debounced` i `INPUT_LIMIT_MA` są od 2026-12-04 wspólne w `app` (plan v1a D40–D48) |
| D18 | Prąd ładowania | **0,5C domyślnie**, opcja **build-time `LONGFRED_CHARGE_C`** w zakresie **0,5…0,9** (walidacja w `build.rs`), **twardy limit ICHG 960 mA** bez zmian wobec v1a |
| D19 | Uśpienie | **Deep power-down** jak deep sleep na ESP. **ENC_SW przenosimy na PIO0_28 (WAKEUP, pin 66)** — wymóg dla schematu (§17) |
| D20 | Struktura kodu | **Nowy crate `longfred-app`** (logika bez HAL) oraz cienkie crate'y czipów `firmware-esp32c6` (v1, markwtech) i `firmware-lpc55` (v1b) |
| D21 | „Przejdź na WiFi” | **Pierwsza pozycja menu głównego**, widoczna tylko w LocoNet przy odpiętym kablu. Numery skrótów pozostałych pozycji przesuwają się wtedy o 1 |
| D22 | LocoNet → Wi-Fi | Po połączeniu z serwerem bieżący lok jest przejmowany z **ostatnią prędkością pilota** (tak jak dzisiejszy reacquire) |
| D23 | Soft-AP | **WPA2-PSK, hasło 8 znaków `[a-z0-9]`** generowane przy pierwszym starcie i zapisane w NVS. Pokazywane na ekranie razem z kodem QR. **Dotyczy wszystkich wariantów**, także ESP |
| D24 | Narzędzie PC | **Tylko strona Web Serial** (konfiguracja, wgranie bloba AIC, wejście w ISP) |
| D25 | Dźwignia kierunku, środek | **Pauza** (zmiana 2026-12-08): wejście w środek wysyła prędkość 0, a pilot pamięta ustawioną prędkość. Enkoder zmienia wtedy tylko zapamiętaną wartość; wysyła ją dopiero wyjście dźwigni ze środka, po kierunku. Szczegóły: `docs/plans/common/ux-improvements.md` |
| D26 (2026-11-30) | Drugi chip Wi-Fi | **Realtek RTL8811AU** (wzorzec: TP-Link **Archer T2U Nano**, USB `2357:011E`, 802.11ac 1T1R, 2,4 + 5 GHz) obok AIC8800DW (TX1U). **Oba obsługiwane równolegle**: rodzina wykrywana po VID/PID przy enumeracji, ten sam `WifiControl`, Soft-AP i suplikant (§9.6) |
| D27 | Gdy oba sterowniki nie mieszczą się we flashu | **Cechy kompilacji** `wifi-aic8800` i `wifi-rtl8821a` w `firmware-lpc55` (domyślnie obie). Jeśli obraz z obiema przekroczy bramkę §5.3, wydanie dostaje dwa obrazy (`longfred-v1b-aic`, `longfred-v1b-rtl`); kod wspólny i testy nie zależą od cech |
| D28 | Źródło sterownika RTL | **Port z `rtw88`** (mainline, `rtw88_8821au`, licencja **GPL-2.0 OR BSD-3-Clause**). Sterownik producenta `8821au` (morrownr, v5.12.5.2) tylko jako odniesienie dla 802.11r/k/v (`rtw_ft.c`, `rtw_rm.c`, `rtw_wnm.c`) |
| D29 | Szybki roaming | Na RTL8811AU **pełny: FT-PSK/FT-SAE (802.11r over-the-air), 802.11k, 802.11v** — chip jest SoftMAC, ramki uwierzytelnienia, (re)asocjacji i akcji buduje host. Na AIC8800 (SME w firmware, `update_ft_ies` pusta) **tylko pełna reasocjacja** z PMK z cache (W7). Domena i UI nie rozróżniają chipów poza Diagnostyką |
| D30 | Pasma | RTL8811AU: **STA na 2,4 i 5 GHz** (20/40/80 MHz, kanały DFS tylko skan pasywny, bez nadawania przed beaconem AP). **Soft-AP zawsze 2,4 GHz, kanał 1** (zgodność z telefonami, bez DFS). AIC8800DW: tylko 2,4 GHz |
| D32 (2026-12-01) | Trzeci chip Wi-Fi | **Realtek RTL8852BU / RTL8832BU** (wzorzec: TP-Link **Archer TX20U Nano**, USB `35bc:0108`, **Wi-Fi 6 (802.11ax)**, 2T2R, 2,4 + 5 GHz), równolegle z AIC8800DW i RTL8811AU. Port z **`rtw89`** (mainline `rtw89_8852bu` od Linux 6.17, GPL-2.0 OR BSD-3-Clause). Chip SoftMAC — **szybki roaming (FT, 11k, 11v) na Wi-Fi 6**, ten sam SME hosta co RTL8811AU (§9.7) |
| D33 | Obrazy firmware przy trzech chipach (uzupełnione 2026-12-01; **podział wykonany 2026-12-01**, cechy `image-rtl` / `image-ax`) | **Trzy obrazy:** `longfred-v1b` (AIC8800), `longfred-v1b-rtl` (RTL8811AU), `longfred-v1b-ax` (RTL8852BU) — gdy AIC + RTL8811AU przestaną mieścić się razem (najpóźniej WR3); każdy rozpoznaje pozostałe dongle i podaje, który obraz wgrać. Wcześniej: cecha `wifi-rtl8852b`. Sterownik rtw89 jest kilkakrotnie większy od rtw88: obraz z RTL8852BU będzie **osobny** (`longfred-v1b-ax`: RTL8852BU, ewentualnie + RTL8811AU, jeśli zmieści się w bramce). Do WR2 obraz podstawowy miał AIC8800 + RTL8811AU (D27); od WR3 `longfred-v1b` ma tylko AIC8800. Pilot z obrazem bez danego sterownika rozpoznaje dongle i podaje obraz do wgrania (`UsbPortState::OtherImage`) |
| D34 | Firmware i tablice RTL8852BU | Plik `rtw8852b_fw-2.bin` / `-1.bin` (`linux-firmware`, 1,2–1,6 MB, kontener MFW z 5 obrazami) — **strona Web Serial wycina tylko obrazy `NORMAL_CE` (typ 5) dla cut 1 i 2 (~2 × 327 KB)** i zapisuje je jako osobne pliki w `LFAB`. Tablice BB/RF (~150 KB danych z `rtw8852b_table.c`, BSD-3-Clause) **zawsze w U2**: generuje je skrypt w repo (`tools/rtw89-tables`), strona dołącza je do kontenera. **Uzupełnienie 2026-12-01:** plik FW niesie nowsze tablice BB/RF/NCTL i moc per RFE jako elementy — jak rtw89 mają pierwszeństwo; strona zapisuje je jako `rtw8852b_fw_elm.bin`, tablice z kodu zostają zapasem i źródłem RFK |
| D35 | Układ U2 | Obszar plików Wi-Fi (`LFAB`) przeniesiony z 0x010000 (1 MB) na **0x210000, 3 MB** (pliki trzech chipów naraz); stary obszar staje się rezerwą (§6.8) |
| D36 (2026-12-02) | Flash przy obrazie AX | **Bootloader 32 → 16 KiB**, ACTIVE **0x4000…0x9D000 (612 KiB)**, budżet aplikacji 608 KiB. **Nakładka sterownika:** moduły `chip` i `tssi` RTL8852B wykonywane z SRAMX/SRAM4, przechowywane w U2 (dwa sloty, §6.8), ładowane raz na start przy pierwszym włożeniu dongla AX i sprawdzane SHA-256 wpieczętowanym w aplikację (`longfred-image seal`); OTA niesie nakładkę przed aplikacją, Web Serial ją wgrywa (`chip` 0x40). MCU bez zmian (§5.3) |
| D37 (2026-12-03) | Nakładka dwufazowa (AX) | Nakładka sterownika w **dwóch fazach na zmianę w tym samym SRAMX + SRAM4** (bez dodatkowego RAM): „start” (probe + `chip::start`, `fwdl`, `power`, `dmac`, `rfk` startowe; adresy aliasów secure 0x1400_0000 / 0x3004_0000) i „praca” (`chip`, `tssi`, `iqk`, `channel`, `dpk`, `role`; 0x0400_0000 / 0x2004_0000). Faza „start” ładowana na początku każdego `bring_up`, „praca” po powrocie z `chip::start`. Sloty U2 64 → **128 KiB** (0x010000, 0x030000). AX 554,7 → **515,7 KiB** flash, RAM bez zmian |
| D31 | Firmware i tablice RTL | `rtw8821a_fw.bin` (~31 KB, `linux-firmware`, licencja redystrybucji Realtek) **wgrywa użytkownik przez Web Serial do U2** w kontenerze `LFAB` (nowy wariant czipu), jak blob AIC (D13). Tablice MAC/BB/AGC/RF/limity mocy (~15 KB, z `rtw8821a_table.c`) w kodzie; do U2, jeśli zabraknie flasha |

---

## 2. Zakres

**W zakresie:**

- refaktor workspace;
- wariant `variant-longfred-v1b` na LPC55S69 z pełną mapą pinów;
- wyświetlacz SPI/I²C;
- wejścia (TCA9555, enkoder, EStop, dźwignia 3-pozycyjna);
- pomiar baterii i sterownik ładowarki SGM41511;
- NVS w zewnętrznym flashu U2;
- host USB1 HS z polityką portu;
- sterownik AIC8800 z suplikantem (STA i AP);
- sterownik RTL8811AU/8821AU z SME stacji na hoście, szybkim roamingiem (FT, 11k, 11v) i Soft-AP (D26–D31), równolegle z AIC8800;
- sterownik RTL8852BU/8832BU (Wi-Fi 6) z tym samym SME hosta i szybkim roamingiem (D32–D35), w osobnym obrazie, jeśli nie zmieści się z pozostałymi;
- urządzenie USB0 (CDC-ACM) ze stroną Web Serial;
- sterownik i protokół LocoNet z trybami łącza Wi-Fi/LocoNet;
- uśpienie DPD;
- ROM ISP i OTA przez Wi-Fi z bootloaderem;
- Soft-AP WPA2 we wszystkich wariantach;
- CI, Makefile i dokumentacja.

**Poza zakresem:**

- 5 GHz na AIC8800 (TX1U jest 2,4 GHz) i Soft-AP na 5 GHz (D30); 5 GHz STA jest w zakresie dla RTL8811AU;
- dongle USB inne niż rodziny AIC8800, RTL8811AU/8821AU i RTL8852BU/8832BU (np. RTL8821CU, RTL8851BU, MT7601U) — lista dozwolonych odrzuca je komunikatem;
- hub USB (plan B Full-Speed tylko jako test);
- e-ink na J5 i OLED 0,91″ na J5;
- SPI dla wariantów ESP;
- podpisywanie obrazów i secure boot (O4);
- obsługa wielu pojazdów w LocoNet (O1);
- LocoNet w wariantach ESP (brak sprzętu);
- drugi rdzeń CPU1.

---

## 3. Architektura docelowa

### 3.1 Workspace

```
longfred/crates/
├── proto/              longfred-proto     (bez zmian roli; + loconet/, + Protocol::LocoNet, + image LPC55)
├── ui/                 longfred-ui        (bez zmian roli; + LinkView, + StealConfirm, + DirectionNeutral)
├── app/                longfred-app       NOWY: logika firmware bez HAL (z dzisiejszego crates/firmware)
├── wpa/                longfred-wpa       NOWY: suplikant/authenticator 802.11 (no_std, bez alloc, testy na hoście)
├── ieee80211/          longfred-80211     NOWY: wspólne 802.11 bez HAL (ramki zarządzania i IE, 802.11↔802.3, A-MSDU, reorder BA, NetBridge dla embassy-net, enumeracja USB, SME Soft-AP i **SME stacji dla czipów SoftMAC**: skan, auth, assoc, FT, 11k/v) — wydzielone z aic8800 (D26, D32)
├── aic8800/            longfred-aic8800   NOWY: sterownik dongla AIC8800 (port z Linux aic8800 fdrv, GPL), cecha `wifi-aic8800`
├── rtl8821a/           longfred-rtl8821a  NOWY: sterownik RTL8811AU/8821AU (port z rtw88, GPL-2.0 OR BSD-3-Clause), cecha `wifi-rtl8821a`
├── rtl8852b/           longfred-rtl8852b  NOWY: sterownik RTL8852BU/8832BU (port z rtw89, GPL-2.0 OR BSD-3-Clause), cecha `wifi-rtl8852b` (D32–D35)
├── lpc55-usb/          longfred-lpc55-usb NOWY: host USB1 HS (PTD) + urządzenie USB0 FS (embassy-usb-driver)
├── build-support/      NOWY: wspólne parsowanie zmiennych LONGFRED_* w build.rs
├── firmware-esp32c6/   dzisiejszy crates/firmware po odchudzeniu (warianty v1, markwtech-v1-1)
├── firmware-lpc55/     NOWY: wariant v1b (bin longfred-v1b)
└── bootloader-lpc55/   NOWY: embassy-boot, ACTIVE w flashu wewnętrznym, DFU + STATE w U2
```

**Zależności:** `proto ← ui ← app ← firmware-*`; `wpa`, `ieee80211`, `aic8800`, `rtl8821a`, `rtl8852b` i `lpc55-usb` są zależnościami tylko `firmware-lpc55` (sterowniki → `ieee80211`, `wpa`). `app` nie zależy od żadnego HAL. Używa wyłącznie embassy-sync/time/futures/net, embedded-hal(-async), embedded-storage, embedded-graphics, heapless i log.

**Zasady przenoszenia** (ARCHITECTURE §1.6, §1.8):

1. Zadania embassy nie mogą być generyczne. `app` udostępnia więc **ciała zadań jako `pub async fn run_…<T: Trait>(…)`**, a crate czipu deklaruje `#[embassy_executor::task]` z typami konkretnymi. Tak samo jak dziś alias `NetDriver` w `net/wifi.rs`.
2. Cechy `variant-*` żyją tylko w `firmware-*/src/board/variants/`. `scripts/check-variant-cfgs.sh` sprawdza oba crate'y czipów i **zabrania** `variant-` w `app`.
3. Wywołania `esp_hal::system::software_reset()` w domenie, provisioningu i makrach `spawn_or_reset!` zastępuje kanał **`SYSTEM_CTRL: Channel<SystemCmd>`** (`Reset`, `EnterProgramming`, `EnterIsp`, `Sleep(reason)`). Obsługuje go zadanie `system` w crate'cie czipu. Domena nie zna platformy.
4. Kod wspólny dla obu płytek LongFred, czyli `LongFredSurface` (dziś `board/variants/longfred_family.rs`), przechodzi do `app::board::surfaces`. Mapy przycisków zostają w wariantach.

### 3.2 Granica HAL — traity w `longfred-app`

| Trait (moduł `app::hal`) | Rola | ESP32-C6 | LPC55S69 |
|---|---|---|---|
| `WifiControl` | scan, connect STA, disconnect, wait_disconnect, link_info (ssid/rssi/bssid/channel), start_ap/stop_ap, power_save_off | esp-radio `WifiController` | `aic8800::Control` |
| sterownik embassy-net | `embassy_net_driver::Driver` (Medium::Ethernet) | `esp_radio::wifi::Interface` | `aic8800::NetDevice` |
| `PersistFlash` | `embedded_storage::nor_flash::NorFlash` + region (offset, size) | `FlashStorage` + partycja `nvs` | GD25Q64 (U2) na HS_SPI |
| `PanelBus` | `async write_cmds(&[u8])`, `async write_data(&[u8])` | I²C (SSD1306 0x3C) | SPI FC3 + DMA albo I²C FC1 (autodetekcja) |
| `BatterySense` | `async read_raw() -> u16` + rozdzielczość | ADC1 GPIO4 | ADC0_3 (PIO0_31) |
| `LnUart` | bajty RX ze znacznikiem czasu, TX bajtu, BREAK, poziom linii | — | FC2 TX / FC7 RX |
| `UsbPortPower` | EN portu, flaga OC, VBUS_valid | — | PIO1_29, USB1_OVERCURRENTN, PORTSC |
| `Entropy` | losowość (device id, seed sieci, hasło AP) | `Rng` | TRNG LPC55 (PUF/RNG) [DO WERYFIKACJI w embassy-nxp] |

Rysowanie (dziś `ui/display.rs`, 828 linii) przechodzi do `app::display::render` i rysuje do **własnego `Framebuffer<128, H>`** (`DrawTarget<BinaryColor>`, 1 bpp, układ stron SSD1306). Zastępuje to tryb buforowany crate'u `ssd1306`. Nowy sterownik `app::display::ssd13xx` ma sekwencję inicjalizacji z `v1a/oled.md` §„Firmware”, parametryzowaną wysokością (32/64) i orientacją. Wysyła 1024 B na klatkę przez `PanelBus`. Warianty ESP dostają ten sam sterownik po I²C, bez zmiany wyglądu (test regresji §14.3).

### 3.3 Łącze (bearer) jako osobne pojęcie

Wi-Fi i LocoNet to dwa łącza, a nie dwa „serwery”. `Protocol` zostaje językiem przewodowym (ARCHITECTURE §1.7). Dochodzi:

- `Protocol::LocoNet` + `ProtocolSpec` w `proto/src/loconet/` (tylko `Protocol::info()` dopasowuje tożsamość);
- `Transport::LocoNetBus` w `caps.rs` (obok `Tcp`, `Udp`);
- w `app`: **`LinkMode { Wifi, LocoNet }`** i zadanie `link` (FSM z §7). Zadanie publikuje `LINK: Watch<LinkState>`, gdzie `LinkState { mode, cable_present }`.

Sesja IP (`net/session.rs`) pracuje tylko przy `LINK.mode == Wifi`. Sesja LocoNet (`app::loconet::session`) pracuje tylko przy `LINK.mode == LocoNet`. Obie używają tej samej pętli `run_session` z prywatnym traitem `Transport`, który `app` udostępni crate'owi. `PROTO_COMMANDS` w danej chwili czyta tylko jedna z nich (sesja LocoNet pilnuje tego od 2027-01-02, wcześniej kasowała komendy także w trybie Wi-Fi, w tym EStop). Przy przełączeniu kanał jest najpierw opróżniany (§7.3).

Nowy `ACTIVE_PROTOCOL: Watch<Option<Protocol>>` publikuje aktywna sesja przy `Connected`. Domena bierze z niego `caps()`, a nie z `SERVER.protocol`. `SERVER` i `last_server` zostają wyłącznie po stronie IP. LocoNet **nie nadpisuje** zapisanego serwera Wi-Fi (`persist_last_server` tylko przy `mode == Wifi`).

### 3.4 Nowe kanały i statyki

| Symbol | Rodzaj | Kierunek | Ładunek |
|---|---|---|---|
| `SYSTEM_CTRL` | Channel | domena/provisioning → system | `SystemCmd` |
| `LINK` | Watch | link → domena, UI, sesje, wifi | `LinkState` |
| `LINK_CTRL` | Channel | domena → link | `SwitchToWifi`, `HandoverDone` |
| `LN_CABLE` | Watch | sterownik LocoNet → link | `bool` (po debounce) |
| `ACTIVE_PROTOCOL` | Watch | sesja → domena | `Option<Protocol>` |
| `USB_PORT` | Watch | port USB1 → UI (Diagnostyka), wifi | `UsbPortState` |
| `CHARGER` | Watch | ładowarka → UI, bateria | `ChargerStatus` |
| `DISTURBANCE` | Signal | sterowniki → domena | znacznik czasu zakłócenia (002 §5.6) |

Przy dodawaniu odbiorców do `STATE`, `SERVER` i `CONN` trzeba podnieść N w `Watch<…, N>`. Dziś oba sloty są zajęte (`net/mod.rs`).

---

## 4. Mapa pinów v1b (LPC55S69JBD100K, HLQFP100)

Na podstawie 002 §3.5, 006 §3.3 i schematu z 2026-11-25, **ze zmianą D19** (ENC_SW). Funkcja `fN` to numer funkcji w IOCON.

| Sygnał | Port | Pin | Peryferium / funkcja | Uwagi firmware |
|---|---|---|---|---|
| `/SW_ESTOP` → `/ESTOP_MCU` | PIO1_4 | 1 | GPIO, PINT | aktywne niskim, R42 10 k do +3V3; EStop po ≥ 10 ms stabilnego stanu (002 §5.6) |
| `/ENC_SW_MCU` | **PIO0_28** | **66** | GPIO, PINT, **WAKEUP** | **zmiana z PIO0_1 / pin 7** (§17). Przed DPD funkcja 0 (GPIO) i zewnętrzny pull-up |
| `/ENC_PU` | PIO0_1 | 7 | GPIO, wyjście | zasila pull-upy styków A i B (R85, R86 2,2 kΩ). Wysoki podczas pracy, w DPD stan Z (D-022) |
| `/ENC_B_MCU` | PIO0_17 | 8 | GPIO + PINT (SCT0_GPI7 f3) | R86 2,2 kΩ do `/ENC_PU` i wewnętrzny pull-up IOCON |
| `/ENC_A_MCU` | PIO1_7 | 9 | GPIO + PINT (SCT0_GPI4 f4) | j.w. |
| SWDIO / SWCLK / SWO | PIO0_12 / PIO0_11 / PIO0_10 | 12 / 13 / 21 | SWD, SWO f6 | TC2030; RTT przez probe-rs |
| `/CC1_ADC` | PIO0_15 | 22 | ADC0_2 | detekcja prądu USB-C (§6.7) |
| `/VBAT_ADC` | PIO0_31 | 23 | ADC0_3 | dzielnik 442 k / 160 k (§6.6) |
| `/CC2_ADC` | PIO1_8 | 24 | ADC0_4 | j.w. CC1 |
| XTAL32M N/P | — | 28 / 29 | 16 MHz | wewnętrzne kondensatory obciążenia ustawia firmware (C7/C8 DNP) |
| `USB_A_DP` / `USB_A_DM` | USB1 | 34 / 35 | USB1 HS host | bez rezystorów |
| `/USB_A_5V` | USB1_VBUS | 36 | VBUS_valid > 4,192 V | diagnostyka „boost nie wstał” |
| `FLASH_CS` | PIO1_1 | 59 | HS_SPI_SSEL1 f5 | U2 GD25Q64 |
| `FLASH_D` (MOSI) | PIO0_26 | 60 | HS_SPI_MOSI f9 | |
| `FLASH_SCK` | PIO1_2 | 61 | HS_SPI_SCK f6 | R27 22 Ω |
| `FLASH_MISO` | PIO1_3 | 62 | HS_SPI_MISO f6 | |
| `USB_A_OC` | PIO1_30 | 65 | USB1_OVERCURRENTN f4 | aktywne niskim, pull-up 47 k |
| `/CHG_INT` | PIO0_24 | 70 | GPIO, PINT | nINT SGM41511 |
| `/I2C_SDA` / `/I2C_SCL` | PIO0_13 / PIO0_14 | 71 / 72 | FC1 I²C f1 | 400 kHz, R17/R18 2,2 k |
| `/MCP_INTA` | PIO1_28 | 73 | GPIO, PINT | wspólny INT obu TCA9555 |
| `/LN_RX` | PIO0_20 | 74 | FC7_RXD f7 | poziom linii czytany przez GPIO PIN niezależnie od funkcji (karta §7.24) |
| `/LN_RX_SCT` (opcja) | PIO0_21 | 76 | SCT0_GPI3 f4 | tylko przy wlutowanym R80. Plan go nie wymaga |
| `/LN_TX_MCU` | PIO1_25 | 77 | FC2_TXD f1 | **TXPOL = 1** (§6.11) |
| `/USB0_VBUS` | PIO0_22 | 78 | USB0_VBUS f7 | dzielnik 100 k / 150 k |
| `USB_A_EN` | PIO1_29 | 80 | GPIO, wyjście | EN boosta i klucza, 100 k do GND |
| `/EPD_MOSI` | PIO0_3 | 83 | FC3 MOSI f1 | 22 Ω |
| `/EPD_DC` | PIO1_27 | 85 | GPIO | w I²C trzymany nisko (SA0 = 0 → 0x3C) |
| `/EPD_CS` | PIO0_4 | 86 | GPIO | R44 10 k pull-up; w I²C trzymany nisko |
| ISP (TP3) | PIO0_5 | 88 | ISP0 | tylko przy resecie. Firmware nie rusza |
| `/EPD_SCK` | PIO0_6 | 89 | FC3 SCK f1 | 22 Ω |
| `/EPD_BUSY` | PIO0_19 | 90 | GPIO | tylko J5. **Wewnętrzny pull-down**, bo linia bez modułu pływa |
| `/EPD_RST` | PIO1_31 | 91 | GPIO | R45 10 k pull-up |
| `/U0RXD` / `/U0TXD` | PIO0_29 / PIO0_30 | 92 / 94 | FC0 USART f1 | konsola serwisowa 115200 (opcjonalnie log) |
| USB0 D+ / D− | USB0 | 97 / 98 | USB0 FS device | CDC-ACM (§9.2), ROM ISP |

**PINT (8 kanałów):** EStop, ENC_SW, ENC_A, ENC_B, CHG_INT, MCP_INTA — razem 6. Dwa wolne. Detekcja kabla LocoNet nie potrzebuje PINT, bo idzie odczytem poziomu (§6.11). `USB_A_OC` ma wejście sprzętowe. Pin 7 (PIO0_1) zwolnił się po zmianie D19; od 2026-12-30 zasila pull-upy enkodera (`/ENC_PU`, D-022).

**Ekspandery TCA9555** (netlista schematu v1b z 2026-12-29; inna niż w v1a). W kodzie: `app::board::surfaces::LONGFRED_V1B_TCA9555`.

| U5 (0x20) | Funkcja | U5 (0x20) | Funkcja | U6 (0x21) | Funkcja |
|---|---|---|---|---|---|
| P00 | EStop (gałąź redundantna) | P10 | F8 | P10 | Joy Up (J6 pad 5) |
| P01 | F1 | P11 | F5 | P11 | Joy Left (pad 1) |
| P02 | F4 | P12 | F2 | P12 | Joy Down (pad 2) |
| P03 | F7 | P13 | Menu | P13 | Joy Right (pad 3) |
| P04 | F6 | P14 | Shift2 | P14 | Joy OK (pad 6) |
| P05 | F3 | P15 | Shift1 | P15 / P16 | DIR_FWD / DIR_REV |
| P06 | F0 | P16 | Back | P00–P07, P17 | NC |
| P07 | F9 | P17 | NC | | |

Klawisz F9 nie należy do warstw Shift (te mają 9 klawiszy: F0–F8, F9–F17, F18–F26). Sam i z dowolnym Shiftem daje zawsze F9.

DIR: tylko P15 niski → przód; tylko P16 niski → tył; oba wysokie → **środek (STOP, D25)**; oba niskie → traktujemy jak środek.

---

## 5. Platforma LPC55S69 (crate `firmware-lpc55`)

### 5.1 Toolchain i narzędzia

- Target **`thumbv8m.main-none-eabihf`** (dopisać w `rust-toolchain.toml`).
- **`embassy-nxp`** jako zależność git przypięta do konkretnej rewizji. Używamy CPU0. Obsługuje: ADC, DMA, GPIO, I²C, SPI, USART, PINT, SCT, CASPER, Hashcrypt i time driver (002 §3).
- Executor `embassy-executor`: `arch-cortex-m`, `executor-thread` oraz **`executor-interrupt`** dla zadań USB1 i taktowania LocoNet na wyższym priorytecie.
- Logi: fasada `log` jak dziś (bez przepisywania wywołań). Backend `rtt-target` przez SWD (probe-rs) i opcjonalnie FC0 UART 115200. Panic: w dev `panic-probe`; w release log, zapis przyczyny do rejestru retencji i `SCB::sys_reset()`.
- Wgrywanie deweloperskie: **probe-rs** (`--chip LPC55S69JBD100`) przez TC2030-CTX-NL. Użytkownik wgrywa przez ROM ISP po USB0 (§10.1).
- **Luki w embassy-nxp**, do dopisania lokalnie (moduł `firmware-lpc55/src/hal_ext/`, docelowo upstream):
  - host USB1;
  - urządzenie USB0 (`embassy-usb-driver`);
  - flash wewnętrzny przez ROM IAP (`NorFlash`);
  - polaryzacja TX i BREAK w USART;
  - HS_SPI na FC8 [DO WERYFIKACJI];
  - tryby DPD i power-down;
  - skalowanie napięcia DC-DC;
  - kalibracja i uśrednianie ADC [DO WERYFIKACJI].

### 5.2 Zegary, zasilanie, odporność

- **Rdzeń 96 MHz z FRO_HF**, bez PLL0. To spełnia wymóg ≥ 90 MHz przy aktywnym USB HS (002 §3, tab. 14) i omija erratę PLL.1. Kwarc 16 MHz zasila tylko PLL PHY USB1. Wewnętrzne kondensatory obciążenia kwarcu ustawia firmware (AN13033 §4.1; wartość dobrać pomiarem przy bring-upie). Opcja na później: 150 MHz z PLL0, jeśli SAE okaże się za wolne (po starcie PLL odczekać ≥ 525 µs, errata PLL.1).
- **Skalowanie napięcia DC-DC rdzenia** pod częstotliwość: w SDK robi to `POWER_SetVoltageForFreq` z zamkniętej biblioteki `libpower`. Odtwarzamy to z UM11126 albo linkujemy bibliotekę (O5).
- **WWDT** około 2 s, karmiony przez dzisiejszy `domain::watchdog_task` (przeniesiony do `app`). **BOD** na VBAT_DCDC włączony, z resetem.
- Rewizja krzemu **1B** (errata VDD.1, USB.2, GPIO.1). Firmware loguje rewizję przy starcie i ostrzega przy 0A.
- IOCON: **SLEW = 0 (standard) wszędzie** (002 §5.4). Nieużywane piny jako wejścia z pull-down. Nieużywane piny TCA9555 nigdy jako wyjścia (002 §5.2).

### 5.3 Pamięć i rozmiar

**Stan dzisiejszy longfred-v1 na ESP32-C6:**
- ~800 KB `.text`, z czego ~240 KB to esp-radio z blobami, a ~250 KB to `longfred-firmware`, `-proto` i `-ui`;
- ~128 KB `.rodata`;
- 332 KB `.bss`, z czego 72 KB to sterta esp-radio, a 111 KB to sam `PROTO_EVENTS` (96 × `ServerEvent`).

**LPC55S69:** 640 KB flash, z czego ~630 KB użytkowe (PFR na końcu [DO WERYFIKACJI w UM11126]), 320 KB SRAM i 16 KB USB RAM [DO WERYFIKACJI].

| Pozycja | Szacunek flash | Szacunek RAM | Działanie |
|---|---|---|---|
| bootloader (embassy-boot) | 16 KB (strefa 0x0000–0x3FFF; do 2026-12-02 32 KB) | — | §10.2 |
| proto + ui + app (Thumb-2 ~15–25 % gęściej) | 220–260 KB | — | — |
| embassy-net + smoltcp | 40–60 KB | 30–40 KB (gniazda, bufory) | `NET_SOCKETS` 8 → 6 |
| host USB1 + AIC8800 | 40–60 KB | 20–30 KB + USB RAM (PTD, bufory) | cecha `wifi-aic8800` |
| RTL8811AU: sterownik + SME stacji + FT/11k/v | 60–90 KB kodu + ~15 KB tablic | 15–25 KB (kolejki TX/RX, stan SME) | cecha `wifi-rtl8821a`; tablice do U2 przy braku miejsca; firmware chipu (~31 KB) zawsze w U2 (D31) |
| RTL8852BU: sterownik (MAC AX, H2C, kalibracje RFK, kanały, 2T2R) | 120–200 KB kodu (SME wspólny) | 30–50 KB (agregacja RX USB, kolejki, H2C) | cecha `wifi-rtl8852b`, **osobny obraz** (D33); tablice BB/RF (~150 KB) i firmware (~2 × 327 KB) w U2 (D34) |
| suplikant (PSK, FT, SAE P-256, AP) | 40–60 KB | 6–10 KB | CASPER/Hashcrypt zamiast programowych, jeśli zabraknie miejsca |
| USB0 CDC + embassy-usb | 15–20 KB | 3 KB | — |
| LocoNet, ładowarka, TCA9555, SPI flash | 15–20 KB | 2 KB | — |
| fonty, i18n, splash, `index.html`, QR | ~100 KB | — | splash i `index.html` mogą zejść do U2 |
| `PROTO_EVENTS` | — | dziś 111 KB | **zmniejszyć do ≤ 24 KB**: głębokość 96 → 24 albo mniejszy `ServerEvent` (teksty `LongText` przez pulę). Dotyczy wszystkich wariantów |
| areny zadań (`domain` 26 KB, 2× `http_server` po 20 KB) | — | ~80 KB | na v1b jeden serwer HTTP naraz (AP **albo** STA) |
| sterta | — | **0** | embassy-net nie potrzebuje alloc. `esp_alloc` zostaje tylko w ESP |

**Bramki:** aplikacja ≤ **608 KB** (ACTIVE = 612 KB minus margines; do 2026-12-02: 560 z 596 KB), RAM ≤ **280 KB**. Pilnuje ich `scripts/check-lpc55-size.sh` w CI **dla każdego obrazu** (D33), razem z nakładką AX (≤ slot U2) i kontrolą odwołań do niej. Jeśli zabraknie miejsca, kolejno: `opt-level = "z"` dla wybranych crate'ów (zrobione 2026-11-30), zasoby do U2 (tablice RTL, `index.html`, splash), sprzętowe krypto, trzy obrazy (D33, zrobione), nakładka sterownika z U2 (D36, zrobione dla AX).

Stan 2026-11-30 (AIC8800 z W4–W7, bez RTL): 518,8 KB flash, 202,3 KB RAM. 2026-12-01, po WR1 (start MAC RTL8811AU) i `opt-level = "z"` także dla crate'a firmware: obraz domyślny (AIC + RTL8811AU) 514,8 KB, obraz AX bez sterownika 410,9 KB. Po WR0: obraz bez sterownika AIC ma 426,6 KB / 152,1 KB, czyli **sterownik AIC z runtime'em i Soft-AP zajmuje ~96 KB flash i ~50 KB RAM**. Sterownik RTL podobnej wielkości nie zmieści się razem z nim w 560 KB bez dalszych oszczędności — wtedy D27 (dwa obrazy).

**Nakładka sterownika (D36, 2026-12-02).** Obraz AX po WX3 przekroczył budżet o ~80 KiB. Bez zmiany MCU: bootloader zmniejszony do 16 KiB (budżet 608 KiB) i kod startu / kalibracji RTL8852B (`chip`, `tssi`) przeniesiony do nakładki:
- `memory.x`: sekcje `.ovl_x` (SRAMX 0x0400_0000, 32 KiB, magistrala kodu) i `.ovl_4` (SRAM4 0x2004_0000, 16 KiB), adres ładowania w nieistniejącym regionie `OVLSTORE` (0x7000_0000) — nie trafiają do żadnego obrazu flasha; przypisanie po nazwach v0 funkcji; wywołania przez thunki lld. SRAMX i SRAM4 nie są używane do niczego innego (**CASPER w embassy-nxp używa SRAMX — w obrazie AX niedostępny**).
- Plik `.ovl` w slocie U2 (§6.8), `board::overlay::ensure_loaded` kopiuje go do RAM przy pierwszym `bring_up` dongla AX i sprawdza SHA-256 wpieczętowany w symbol `LF_OVERLAY_DIGEST` (`longfred-image seal` po linkowaniu). Nakładka zostaje do resetu.
- Zasada: do nakładki odwołuje się tylko kod sterownika i sesji dongla (`board::ax_dongle` / `board::dongle`), które ładują ją przed pierwszym wywołaniem. Sprawdza to `longfred-image overlay-refs` na relokacjach (`--emit-relocs`) w `check-lpc55-size.sh`.
- `__pre_init` włącza zegary SRAM1–4 przed inicjalizacją RAM (jak `SystemInit` w SDK).
- Stan: AX 603,9 KiB + nakładka 46,4 KiB, AIC 502,1, RTL 563,5, bootloader 5,4 KiB. Zapas AX ~4 KiB; WX4+ wymaga większej nakładki (np. górna część SRAM3 kosztem RAM).

**Nakładka dwufazowa (D37, 2026-12-03).** Większy region RAM odrzucony (rezerwa RAM na dalszy rozwój), więc ten sam SRAMX + SRAM4 (48 KiB) dzielą na zmianę dwie fazy (szczegóły i pomiary: etapy.md, D37):
- `memory.x`: `.ovl_start_x` / `.ovl_start_4` (faza „start”, aliasy secure 0x1400_0000 / 0x3004_0000 tego samego RAM — rdzeń działa jako secure, SAU wyłączony) i `.ovl_run_x` / `.ovl_run_4` (faza „praca”, 0x0400_0000 / 0x2004_0000). Różne adresy fazy: lld nie użyje thunka jednej fazy w drugiej, a narzędzia adresowe (`stack-depth`, `overlay-refs`) widzą jednoznaczny obraz. `.text_keep` (flash, przed `.text`): `Debug` typów sterownika i funkcje wspólne obu faz z modułów nakładki.
- `probe::probe` wołane przez `outlined` (własna funkcja, nie wklejona w rezydentną sesję → faza „start”; przy okazji własna ramka stosu), `chip::start` jak dotąd; `board::overlay::ensure_phase(Start)` na początku `ax_dongle::bring_up`, `ensure_phase(Run)` po powrocie z `chip::start` (żadna przyszłość fazy „start” już nie istnieje), przed kanałem 1.
- Plik `.ovl` = faza „start” | faza „praca”; `LF_OVERLAY_DIGEST` = SHA-256 całego pliku (slot, OTA, Web Serial — format bez zmian), `LF_OVERLAY_PHASES` = SHA-256 każdej fazy, sprawdzany przy każdym kopiowaniu do RAM.
- Zasada (`overlay-refs`): żadna faza nie odwołuje się do drugiej — wprost, przez skok / thunk ani przez kod rezydentny dowolnej głębokości; dane (vtable, wskaźnik funkcji) do nakładki są błędem.
- Stan: AX 515,7 KiB + nakładka 87,9 KiB (start 43,6, praca 44,3 KiB / 48 KiB), RAM statyczny bez zmian, stos AX 29,7 → 28,4 KiB.

---

## 6. Peryferia v1b — wymagania szczegółowe

### 6.1 I²C (FC1, 400 kHz)

- Urządzenia: TCA9555 0x20 i 0x21, SGM41511 0x6B, OLED 0x3C (tylko w trybie I²C).
- Współdzielona magistrala `embassy_embedded_hal::shared_bus::asynch` (async mutex) zastępuje blokującą z ESP. Timeout transakcji 50 ms.
- **Odblokowanie magistrali** po timeoucie: 9 impulsów SCL w trybie GPIO, STOP i ponowna inicjalizacja FC1 (002 §5.6). Każdy błąd I²C wysyła `DISTURBANCE`.
- Oczekiwany skan przy starcie (oled.md): 0x20, 0x21, 0x6B oraz 0x3C tylko w trybie I²C. Wynik trafia do logu i Diagnostyki.

### 6.2 TCA9555 (nowy sterownik `app::input::tca9555`)

- Rejestry: input 0x00/0x01, polarity 0x04/0x05, config 0x06/0x07. Wykrywanie obecności: zapis 0xFF do config z odczytem kontrolnym.
- Stałe pull-upy 100 k (brak GPPU). INT zmienia się przy dowolnej zmianie wejścia i kasuje odczytem. Pinu RESET nie ma.
- Odczyt po **PINT na `/MCP_INTA`** (zbocze opadające), plus odczyt zapasowy co 50 ms, gdyby INT zgubił zbocze. Debounce 2 odczyty (jak dzisiejszy `expander.rs`).
- **Ponowny zapis config i polarity co 1 s** oraz po każdym błędzie I²C (002 §5.6). Po zaniku zasilania ekspander wraca do stanu domyślnego, który jest bezpieczny (same wejścia).
- Mapa przycisków z §4 jako `LONGFRED_V1B_TCA9555` w `app::board::surfaces` (test `v1b_map_matches_the_netlist`). Format wpisów jak w `config/board.rs` (dziś mapa MCP23017 v1 leży poza `variants/` — przy refaktorze przenieść ją do wariantu v1).
- EStop z ekspandera (U5.P00) i z pinu MCU działają jako OR. Pierwsze źródło wyzwala `InputEvent::EStop`.
- **Dźwignia 3-pozycyjna:** `RawEvent::Switch(SwitchId::Direction, v)` z `v ∈ {0 = tył, 1 = przód, 2 = środek}`. `LongFredSurface` mapuje 2 na nowe `InputEvent::DirectionNeutral` (§8.4). Warianty z dźwignią 2-pozycyjną nigdy nie wysyłają 2.
- Akord programowania jak w v1. Sprawdzić zgodność `LongFredSurface` (Shift1 + Stop) z `docs/provisioning.md` (Shift1 + Back, 8 s) i ujednolicić — v1b nie ma przycisku Stop.

### 6.3 EStop (PIO1_4)

PINT na zboczu opadającym, potem odczekanie 10 ms i ponowny odczyt. Stan niski wysyła `InputEvent::EStop`. Pojedyncza szpilka po ESD nie zatrzymuje pociągu (002 §5.6). EStop ma pierwszeństwo przed blokadą `DISTURBANCE` (§8.5).

### 6.4 Enkoder

- A i B: PINT na obu zboczach obu linii, a w przerwaniu dzisiejszy `QuadratureDecoder` (`input/quadrature.rs` → `app`, `DETENT_STEPS = 4`, odrzuca nieprawidłowe przejścia Graya). Zapas: odpytywanie co 1 ms jak dziś (cecha konfiguracji).
- Przycisk: PINT na zboczu opadającym, 50 ms debounce (dzisiejszy `button_task`).
- Wewnętrzne pull-upy IOCON na A, B i SW. Na SW dochodzi zewnętrzny pull-up (D19, §17).

### 6.5 Wyświetlacz (D17)

**Autodetekcja przy starcie** (oled.md):
1. `/EPD_CS` = 0, `/EPD_DC` = 0, `/EPD_SCK` jako GPIO = 0 (bez zboczy).
2. `/EPD_RST` = 0 przez 10 ms, potem 1 i odczekanie 10 ms.
3. Sonda I²C 0x3C (zapis bajtu sterującego 0x00).
4. **ACK → tryb I²C**: CS i DC trzymane nisko, `PanelBus` po FC1.
5. **Brak ACK → tryb SPI**: piny 83/89 przełączone na FC3, SPI mode 0, **8 MHz** (≤ 10 MHz, t_cycle ≥ 100 ns), DMA. DC to GPIO, CS to GPIO.

Dalsze wymagania:
- **Inicjalizacja** (oled.md): `8D 14`, `81 CF`, `D9 F1`, `AE`, `D5 80`, `A8 3F`, `D3 00`, `40`, `A1`, `C8`, `DA 12`, `DB 40`, `A4`, `A6`, wyczyszczenie, `AF`. Dla 128×32 (ESP v1): `A8 1F`, `DA 02`.
- **Klatka:** 1024 B w trybie poziomym (`20 00`, okno `21 00 7F`, `22 00 07`). SPI przez DMA, żeby transfer nie trzymał przerwań USB (001 §3). Okres odświeżania jak dziś, 200 ms, z mrugającym pikselem.
- **Moduł Waveshare SSD1315 na J5:** te same linie co J10, więc **tylko jeden wyświetlacz naraz** (do instrukcji). Wykrywany jest jako SPI, a sekwencja SSD1306 obsługuje też SSD1315. Ustawienie `display.rotate_180` w NVS (pole w Web Serial) zmienia `A1/C8` ↔ `A0/C0`.
- **Odporność:** pełna ponowna inicjalizacja co 60 s i po błędzie magistrali (002 §5.6). Przed DPD: `AE` i odczekanie 100 ms.
- **Geometria v1b:** `LAYOUT_128X64` z profilem nawigacji `LONGFRED` (joystick, `has_keypad = false`). To nowa kombinacja, więc trzeba dodać testy routera (§14.1).
- **Deskryptor v1b:** `id: "longfred-v1b"`, `mcu: "lpc55s69"`, `display: Some(LAYOUT_128X64)`, `has_expanders: true`, `has_encoder: true`, `has_keypad: false`, `has_pot: false`. Nowe pola: `has_loconet: true`, `has_charger: true`, `wifi: WifiKind::UsbDongle` (ESP: `OnChip`). Pytamy o zdolności, nie o tożsamość (ARCHITECTURE §2.2).

### 6.6 Pomiar baterii

- **ADC0_3 (PIO0_31).** Kalibracja ADC przy starcie [DO WERYFIKACJI: API embassy-nxp]. Długi czas próbkowania, bo źródło ma ~117 kΩ (C13 100 nF działa jako rezerwuar). 16 próbek uśrednianych sprzętowo albo programowo.
- **Współczynnik domyślny 3,7625** (= (442 + 160) / 160), stała w wariancie v1b. Nadpisanie przez `LONGFRED_BATTERY_FACTOR`, jak dziś.
- **Krzywa procentów per wariant:** nowy `BatteryCurve { empty_mv, full_mv }` w deskryptorze. ESP zostaje przy 3200 / 4200 (dzisiejsze `volts_to_percent`). v1b: **3350 / 4110**, czyli `(V − 3,35) / 0,76` (charging.md). Przy ładowaniu (`CHARGER.vbus != 0`) zamiast procentów pokazujemy ikonę ładowania.
- **Okresy:** 10 s (`BATTERY_POLL_S`). Przy zasilonym donglu dodatkowo **co 1 s** szybki pomiar pod obciążeniem dla progu Wi-Fi.
- **Próg Wi-Fi (002 §4.1):** mediana 3 próbek z 300 ms < **3350 mV** przy włączonym porcie →
  1. port USB1 Off (`USB_A_EN` = 0);
  2. nakładka „Bateria za słaba na Wi-Fi”;
  3. `DISTURBANCE`.

  Każde włączenie portu (pierwsze po starcie, po przeciążeniu, po restarcie dongla) dopiero przy ≥ 3500 mV albo przy podłączonym ładowaniu: rozruch przetwornicy obciąża ogniwo bardziej niż praca (`context/plans/v1b/010` §6.4). Tryb LocoNet działa dalej.
- **Niska bateria:** ≤ 5 % bez ładowania → dzisiejsza ścieżka `request_device_sleep`, czyli EStop wszystkich i uśpienie, tu w DPD (§6.10).
- **Ładowanie:** dziś `charging = VBUS pin`. Na v1b źródłem jest `CHARGER` (REG08 VBUS_STAT/CHRG_STAT), a zapasowo `USB0_VBUS`.

### 6.7 Ładowarka SGM41511 (nowy `app::power::charger`, D18)

**Kontrakt rejestrów** (charging.md). Pierwszy zapis to zawsze **WD_RST**.

| Rejestr | Pole = wartość |
|---|---|
| REG01 | **WD_RST = 1** (pierwszy zapis) |
| REG00 | IINDPM wg CC: 500 mA (domyślnie), 1500 mA (CC 0,70–1,16 V albo 1,31–2,04 V); maks. 1500 mA |
| REG01 | SYS_MIN = 110 (3,6 V), OTG_CONFIG = 0, CHG_CONFIG = 1 |
| REG02 | **ICHG = min(round(PACK_MAH × CHARGE_C / 60), 16)**, czyli kod × 60 mA, **limit 960 mA** |
| REG03 | IPRECHG i ITERM ≈ C/10 |
| REG04 | VREG = 01000 (**4,112 V**), VRECHG = 1 |
| REG05 | **WATCHDOG = 00**, TREG = 0 (80 °C) |
| REG06 | VINDPM = 4,5 V |
| REG07 | JEITA_VSET = 0, JEITA_ISET = 0, **BATFET_DIS = 0** |

Wymagania:
- **Kiedy zapisujemy kontrakt:** przy starcie, przy każdym zboczu `/CHG_INT` (PG_STAT → nowe źródło), po każdym błędzie I²C, oraz co 30 s z odczytem kontrolnym REG01, REG02 i REG04. Gdy odczyt się nie zgadza, zapis od nowa i log.
- **CC1/CC2:** ADC0_2 i ADC0_4. Bierzemy wyższą z dwóch linii; mapowanie progów według tabeli z charging.md.
- **Zmienne build-time** (przez nowy `build-support`):
  - `LONGFRED_PACK_MAH` (100…5000, domyślnie 1200 — sprawdzić z kitem 1100 mAh, O8);
  - **`LONGFRED_CHARGE_C`** (f32 w **0,5…0,9**, domyślnie 0,5; wartość spoza zakresu przerywa build z błędem).

  Makefile: `CHARGE_C=0.9`. Wartość widać w Diagnostyce. Z sieci ani z USB nie da się jej zmienić.
- **Statusy do UI:** ładowanie, zakończone, NTC_FAULT (REG09) — nakładka „Ładowanie wstrzymane: temperatura”, PG. Dioda ładowania jest sprzętowa i firmware jej nie dotyka.
- **Bring-up** (charging.md): pierwsze ładowanie przy włączonej kołysce, żeby MCU zaprogramował ładowarkę. Do instrukcji kitu.

### 6.8 Flash U2 GD25Q64 (HS_SPI FC8)

- Sterownik `app`-neutralny (`embedded-hal-async` `SpiDevice`), zegar 25 MHz (zapas do 50 MHz).
- Sprawdzenie JEDEC ID `C8 40 17` (GD25Q64).
- Komendy: READ `0B`, PP `02` (strony 256 B), SE `20` (4 KB), BE `D8` (64 KB), RDSR `05`, WREN `06`, DP `B9` przed DPD, RDP `AB` po starcie.
- Implementuje `NorFlash` (ERASE_SIZE 4096, WRITE_SIZE 1).

| Adres | Rozmiar | Zawartość |
|---|---|---|
| 0x000000 | 4 KB | persist A |
| 0x001000 | 4 KB | persist B (A/B z licznikiem sekwencji — odporność na zanik zasilania przy zapisie) |
| 0x002000 | 4 KB | embassy-boot STATE |
| 0x010000 | 128 KB | **nakładka sterownika, slot 0** (D36, D37): sektor nagłówka jak w obszarze plików (`chip` 0x40, długość, SHA-256) + plik `.ovl` (obie fazy) |
| 0x030000 | 128 KB | **nakładka sterownika, slot 1** — nowa nakładka (OTA / Web Serial) idzie zawsze do slotu, którego nie używa działający obraz (powrót po nieudanej aktualizacji); do 2026-12-03 sloty po 64 KB pod 0x010000 / 0x020000 |
| 0x050000 | 768 KB | rezerwa (do 2026-12-01 obszar plików Wi-Fi; zasoby: splash, `index.html`) |
| 0x110000 | 1 MB | embassy-boot **DFU** (OTA, ≥ ACTIVE + 1 strona) |
| 0x210000 | 3 MB | **pliki modułów Wi-Fi `LFAB`** (D35): AIC8800, `rtw8821a_fw.bin`, obrazy CE i tablice RTL8852B |
| 0x510000 | reszta | rezerwa (log zdarzeń) |

Odczyt firmware RTL8852B (~0,8 MB z tablicami) przy każdym włożeniu dongla wymaga sprzętowego HS_SPI (B4): programowe SPI byłoby za wolne [DO WERYFIKACJI: czas startu].

### 6.9 Persist (wspólny, `longfred-proto`)

- **VERSION 5 → 6.** Nowe tagi:
  - `TAG_AP_PSK = 12` — 8 znaków `[a-z0-9]`, D23;
  - `TAG_PMK_CACHE = 13` — PMK 32 B + skrót SSID i hasła, bo PBKDF2 z 4096 iteracjami na MCU zajmuje sekundy;
  - `TAG_DISPLAY = 14` — `rotate_180`.
- **Poprawka zgodności z ARCHITECTURE §1.5:** dekoder dziś przerywa na nieznanym tagu (`_ => return None`, `persist.rs` ~L619) i na nieznanym bajcie protokołu w `TAG_SERVER`. Zmiana: nieznane tagi są **pomijane po długości**, a nieznany protokół w `TAG_SERVER` daje `last_server = None`, nie błąd całego rekordu. Rekord z wyższą wersją dekodujemy tym samym sposobem: znane tagi czytamy, resztę pomijamy.
- Rekord zapisywany przez `PersistFlash`: ESP w partycji `nvs`, v1b w U2 A/B.

### 6.10 Uśpienie DPD (D19)

- **Wyzwalacze:** dzisiejszy `SLEEP_CTRL` (bezczynność 15 min bez jadącego loka, niska bateria, polecenie z menu).
- **Sekwencja:**
  1. EStop wszystkich (dziś `request_device_sleep`) — w LocoNet przez sesję LocoNet, w Wi-Fi przez sesję IP;
  2. ekran uśpienia przez 2 s albo 10 s (jak dziś);
  3. port USB1 Off;
  4. OLED `AE`;
  5. U2 `B9`;
  6. FC2 TX z powrotem na GPIO 0, czyli linia LocoNet zwolniona;
  7. IOCON PIO0_28 na funkcję 0, wybudzenie zboczem opadającym;
  8. wejście w DPD (procedura z UM11126 albo `libpower`, O5).
- **Wybudzenie** przyciskiem enkodera to **reset**, jak deep sleep ESP. Pilot startuje od zera; tryb wybiera kabel (D7). Loki są odtwarzane z NVS dzisiejszym `restore_locos`.
- **Pobór** [ANALIZA]: MCU ~0,6 µA. Reszta płytki zostaje na +3V3: TCA9555 2 × ~1 µA, dzielnik VBAT ~6,8 µA, Vref LocoNet ~28 µA + U11 5 µA (006 §2), ładowarka ~20 µA, LDO. Razem rzędu 60–80 µA. Do zmierzenia na J12. Pull-upy enkodera R85 i R86 nie wchodzą do sumy, bo `/ENC_PU` jest w DPD w stanie Z (D-022). **W każdym innym trybie uśpienia firmware musi ustawić PIO0_1 nisko**, inaczej na co drugim zatrzasku płynie 3 mA.

### 6.11 LocoNet — warstwa magistrali (D9, 006 §9)

**Konfiguracja UART:**
- FC2 USART TX i FC7 USART RX: **16 666 bod, 8N1**, zegar FRO 12 MHz, OSR 16, BRG 44 → 16 666,7 bod (błąd 0,0 %).
- **Kolejność inicjalizacji pinu 77**, żeby uniknąć szpilki na linii:
  1. GPIO wyjście = 0 (Q8 wyłączony);
  2. konfiguracja FC2 z **TXPOL = 1**;
  3. dopiero wtedy IOCON → FC2_TXD.

  FC7 z RXPOL = 0. [DO WERYFIKACJI w UM11126: bity TXPOL/RXPOL i TXBRKEN w USART CFG/CTL.]

**RX:**
- Przerwanie poziomu FIFO FC7 (od 2027-01-01, wcześniej odpytywanie co 100 µs). Przerwanie tylko budzi sesję i się wyłącza, a bajt czeka w sprzętowym FIFO (16 bajtów, 9,6 ms), więc nie ma bufora w RAM. Bajty trafiają do bufora ramek `proto::loconet::framer`.
- Bez kabla sesja nie słucha odbiornika, tylko co 10 ms patrzy na poziom linii. Po wpięciu odrzuca to, co było w FIFO, i czeka na ciszę na linii.
- Błąd ramki → resynchronizacja na najbliższym bajcie z bitem 7. Przepełnienie → odrzucenie bieżącej wiadomości.

**Wykrywanie kabla:**
- **Odczyt poziomu pinu 74 rejestrem GPIO PIN co 10 ms.** Karta §7.24: poziom da się czytać niezależnie od wybranej funkcji.
- Stan wysoki ciągle > 250 ms → `LN_CABLE = true`. Stan niski ciągle > 100 ms → `false` (006 §3.4; po DISCONNECT linia ma 250 ms startup backoff).
- PINT nie jest potrzebny.

**Dostęp do magistrali** (LocoNet PE, logika testowalna na hoście z fałszywym zegarem):
- Nadawanie dopiero po ciszy na linii przez **CD backoff 20 bitów (1,2 ms) + master delay 6 bitów (360 µs) + opóźnienie priorytetowe** (startowo 20 bitów, malejące z każdą nieudaną próbą). Ciszę liczymy od końca ostatniego odebranego bajtu, czyli od jego znacznika czasu plus bit stopu.
- Nadawanie bajt po bajcie z porównaniem echa z FC7. **Różnica albo błąd ramki w trakcie własnego TX = kolizja** → **BREAK 15 bitów (900 µs)** przez TXBRKEN → przerwanie wiadomości → ponowna próba.
- Limit: **≥ 25 prób i ≥ 15 ms na próbę**, potem błąd zgłaszany jako `Alert` (kod i18n).
- Brak echa to 5 ms od zapisania bajtu, a nie od początku wiadomości: 14 bajtów trwa 8,4 ms (poprawione 2027-01-01, `OPC_WR_SL_DATA` nigdy nie dochodził do końca).
- Limity odpowiedzi centrali liczy tylko tick sesji (250 ms, `LnAdapter::poll`). Po odebranych bajtach sesja woła `take_queued` (poprawione 2027-01-01, każdy bajt liczył się jak tick i przejęcie loka kończyło się po ok. 15 ms komunikatem „no answer”).
- **Własne echo** jest zjadane przez warstwę magistrali. Do adaptera trafiają tylko cudze wiadomości i odpowiedzi centrali. (Kod robi tak od 2027-01-02. Wcześniej spóźnione echo starszej prędkości wyglądało jak zmiana z innego manipulatora.)
- **Pełna kolejka nadawcza** (16 wiadomości, np. zablokowana magistrala) gubi najstarszą wiadomość, nie najnowszą, bo najnowsza może być zatrzymaniem (2027-01-02).

**Bezpieczeństwo linii (006 §3.2, §8):**
- `send_break` ma długość ograniczoną konstrukcyjnie (≤ 1 ms). Żaden kod nie trzyma TX w stanie aktywnym dłużej.
- WWDT reset → pin 77 w Z → R78 wyłącza Q8.
- Parser odporny na złośliwe ramki (CRA): ograniczone długości, suma kontrolna, fuzz na hoście.

**Trait `LnUart`** (`app::hal`):
- `async fn read_byte() -> u8` (można przerwać, bajt nie ginie) i `fn clear_rx()`;
- `async fn write_byte(u8)`;
- `async fn send_break()`;
- `fn line_high() -> bool`.

Implementacja dla LPC55 jest w `firmware-lpc55`. Logika dostępu i detekcji kabla jest w `app::loconet::bus`.

---

## 7. Tryby łącza Wi-Fi ↔ LocoNet (D5–D8, D12, D21, D22)

### 7.1 Stany

```
            kabel wpięty (≥250 ms)                       kabel odpięty (≥100 ms)
  ┌──────┐ ─────────────────────────► ┌──────────────────┐ ───────────────► ┌───────────────────┐
  │ Wifi │                            │ LocoNet{cable=1} │                  │ LocoNet{cable=0}  │
  └──────┘ ◄───────────────────────── └──────────────────┘ ◄─────────────── └───────────────────┘
     ▲      (niemożliwe: D6)                                kabel wpięty          │
     └──────────────────────────────────────────────────────────────────────────┘
                                   menu „Przejdź na WiFi” (tylko tu)
```

- **Start (D7):** w czasie splasha zadanie `link` próbkuje kabel. Okno startowe kończy się razem ze splashem: po 2 s albo wcześniej, gdy domena skończy splash (`LinkCmd::BootDone`, plan `common/fast-boot.md`). Kabel wpięty → `LocoNet{cable = 1}`: dongle się nie zasila, kreator Wi-Fi i ekran wyboru serwera są pomijane. Brak kabla → `Wifi`: zapamiętana sieć łączy się już w tle, a kabel wpięty po `BootDone` przechodzi przez bezpieczne zatrzymanie (D5).
- **Wi-Fi + wpięcie kabla → LocoNet (D6):** zawsze, także zaraz po „Przejdź na WiFi”. Tryb Wi-Fi nie trwa, dopóki kabel jest wpięty.
- **LocoNet + odpięcie kabla (D12):** nic się nie dzieje na ekranie. `CONN` przechodzi w `Disconnected`, co pokazuje dzisiejsza ikona połączenia w HUD 128×64. Wejścia jazdy ignoruje router, bo `driving(cx)` wymaga loka i połączenia (§8.3). Stan slotu zostaje w adapterze.
- **LocoNet bez kabla + wpięcie:** płynny powrót (§7.4).
- **LocoNet bez kabla + „Przejdź na WiFi”:** powrót do Wi-Fi (§7.5).

### 7.2 Wi-Fi → LocoNet: bezpieczny stop (D5)

Wykonują to domena i `link`, w tej kolejności:

1. `link` widzi `LN_CABLE = true` przy `mode = Wifi` i wysyła do domeny `AppEvent`/wewnętrzne zdarzenie `HandoverToLocoNet`.
2. Domena wysyła **`SetSpeed 0` dla wszystkich przejętych loków** z priorytetem jak EStop (`flush_cmds`, termin 300 ms). Potem **`ReleaseThrottle` dla wszystkich**. Lokalnie zapamiętuje tożsamość loków w slotach, z prędkością 0.
3. Domena wysyła `LINK_CTRL.HandoverDone`. Jeśli Wi-Fi już nie działa, `link` czeka najwyżej 500 ms.
4. `link` ustawia `LINK = LocoNet{cable = 1}`. Sesja IP kończy się sama, bo pilnuje `LINK`, a `SERVER` zostaje. Zadanie wifi dostaje `WifiCmd::Disable` (nowe — rozłącza i wyłącza auto-rejoin). Port USB1 przechodzi w Off (`USB_A_EN` = 0, PHY wyłączone).
5. Sesja LocoNet startuje. Przy `CONN = Connected` publikuje `ACTIVE_PROTOCOL = LocoNet`.
6. Domena, zamiast dzisiejszego reacquire wszystkich slotów, **przejmuje tylko lok z bieżącego throttle slotu** (D8): `AddLoco` → adapter (§8.1) → po sukcesie `SetSpeed 0` i `SetDirection` według dźwigni (przy środku — ostatni kierunek), funkcje F0–F8 ze slotu centrali (F9+ lokalnie wyczyszczone).
7. Pozostałe throttle sloty są w trybie LocoNet **nieaktywne**. Ich loki zostają w pamięci na powrót do Wi-Fi. Próba przełączenia slotu daje nakładkę „LocoNet: jeden pojazd” (O1).

### 7.3 Opróżnienie kanału

Przed zmianą `LINK` domena czeka, aż `PROTO_COMMANDS` będzie puste (`flush_cmds`). Dopiero potem sesja IP oddaje kanał. Sesja LocoNet zaczyna czytać `PROTO_COMMANDS` dopiero przy `LINK.mode == LocoNet`. Test na hoście modelu FSM: żadna komenda nie trafia do złej sesji.

### 7.4 Ponowne wpięcie kabla w trybie LocoNet (D12)

Adapter pamięta numer slotu i adres. Po `LN_CABLE = true`:

1. `OPC_RQ_SL_DATA(slot)`.
2. Jeśli slot dalej ma nasz adres (IN_USE albo COMMON): `OPC_MOVE_SLOTS(slot, slot)` (NULL MOVE), żeby potwierdzić IN_USE. Pilot **przyjmuje stan ze slotu** (prędkość, kierunek, F0–F8) jako zdarzenia `Speed`/`DirectionLead`/`FunctionState`. Lok jechał dalej, więc centrala ma prawdę.
3. Jeśli slot jest pusty albo przydzielony innemu adresowi: `OPC_LOCO_ADR` od nowa, potem jak w pkt 2.
4. Dźwignia kierunku: obowiązuje dzisiejsza reguła dla kierunku zgłoszonego przez serwer (`on_direction_lead`). Następny ruch dźwigni działa normalnie.

Bez nakładek i komunikatów.

### 7.5 LocoNet → Wi-Fi (D21, D22)

1. Menu → „Przejdź na WiFi” (pozycja 1, tylko przy `LocoNet{cable = 0}`) → `Intent::SwitchToWifi`.
2. Domena kończy sesję LocoNet. Nic nie wysyła, bo kabla nie ma. Slot w centrali zostaje do purge.
3. `link` ustawia `LINK = Wifi`. Port USB1 przechodzi w On, wifi dostaje `WifiCmd::Enable` i łączy się z ostatnią siecią. Jeśli dongla nie ma albo port padł, ekran Wi-Fi pokazuje „Włóż moduł Wi-Fi” (§9.1).
4. Sesja IP łączy się z `last_server` (z NVS, nienadpisanym przez LocoNet).
5. Przy `Connected`: dzisiejszy `reacquire_session_locos` dla wszystkich zajętych slotów. **Bieżący slot dostaje ostatnią prędkość pilota (D22)**, pozostałe 0 (ustawione w §7.2).

### 7.6 Ograniczenia trybu LocoNet w UI

- Menu Serwer, Parowanie, Ustawienia Wi-Fi i Lista serwerów dają nakładkę „Niedostępne w trybie LocoNet”. Pozycje zostają, żeby nie zmieniać numeracji.
- Źródło loków: `Protocol::LocoNet.caps().loco_sources = SHARED` (`StaticRoster | AddressOnly` — wymóg niezmiennika z ARCHITECTURE §8).
- **Minimalne zachowanie do czasu decyzji O1:** jeśli bieżący slot jest pusty (start z kablem), wolno wybrać pojazd przez „Zmień adres” albo z listy statycznej. Zmiana pojazdu przy przejętym: stary lok → prędkość 0 → `SLOT_STAT1` COMMON, nowy przejmowany od 0.
- Bezczynność i uśpienie: jak dziś (`any_loco_moving` liczy lok LocoNet).

---

## 8. LocoNet — protokół (`longfred-proto/src/loconet/`)

### 8.1 Moduły i specyfikacja

**Moduły:**
- `msg.rs` — typ `LnMsg` dla używanych kodów, `encode(&self, &mut WireBuf)`, suma kontrolna (XOR wszystkich bajtów = 0xFF). Długość z kodu: 0x80–0x9F → 2 B, 0xA0–0xBF → 4 B, 0xC0–0xDF → 6 B, 0xE0–0xFF → bajt długości.
- `framer.rs` — strumień bajtów → `LnMsg` z resynchronizacją. Odrzuca błędne sumy i nieznane długości. Bez paniki na żadnym wejściu.
- `slot.rs` — dane slotu z `OPC_SL_RD_DATA`: slot, STAT1, ADR, SPD, DIRF, TRK, SS2, ADR2, SND, ID1, ID2.
- `adapter.rs` — `LnAdapter`. Implementuje to samo API co `WtAdapter`/`Z21Adapter` (`on_connect`, `on_disconnect`, `encode`, `decode`, `poll`, `on_tick`). Należy do sesji LocoNet; enum `Adapter` ma tylko protokoły IP (od 2027-01-01, sesja IP nie rezerwuje na niego 648 B).

**`ProtocolSpec` dla LocoNet:**
- `display_name: "LocoNet"`, `glyph: 'L'`;
- caps: `loco_sources: SHARED`, `steal: true`, **`steal_confirm: true`** (nowe pole caps, §8.3), `dead_man_switch: false`, `function_labels: false`, `pairing: false`;
- `transport: Transport::LocoNetBus`, `default_port: 0`, `mdns_service: ""`, `probe: None`.

Skutki dla kodu:
- `Protocol::from_u8(3)`;
- `Protocol::ALL` ma 4 elementy;
- trzeba uzupełnić dopasowania tożsamości wymienione w ARCHITECTURE: `make_adapter` (sesja IP: `None` dla LocoNet), `layout_protocol_mark`, `server_entry`.

### 8.2 Mapowanie komend (Digitrax, D9–D10)

| `ClientCommand` | LocoNet |
|---|---|
| `AddLoco{throttle, loco}` | `OPC_LOCO_ADR` (0xBF, adres 14-bit: ADR2/ADR) → `OPC_SL_RD_DATA` (0xE7). Slot FREE/COMMON → NULL MOVE `OPC_MOVE_SLOTS` (0xBA). Slot IN_USE z obcym ID → `StealNeeded` (§8.3). Po przejęciu `OPC_WR_SL_DATA` (0xEF) z naszym **throttle ID** (14 bitów z `device_id`). Dla slotu FREE STAT1 = 128 kroków |
| `SetSpeed{0..126}` | `OPC_LOCO_SPD` (0xA0): 0 → 0, n → n + 1 (2…127) |
| `EStop{throttle}` | `OPC_LOCO_SPD` = **1** (tylko własny lok, D10) |
| `SetDirection` | `OPC_LOCO_DIRF` (0xA1), bit DIR (1 = tył) razem z F0–F4 |
| `SetFunction` F0–F4 | `OPC_LOCO_DIRF` (F0 = bit 4, F1–F4 = bity 0–3) |
| `SetFunction` F5–F8 | `OPC_LOCO_SND` (0xA2) |
| `SetFunction` F9–F12 | `OPC_IMM_PACKET` (0xED): pakiet DCC grupy funkcji 2b (`101x DDDD`) |
| `SetFunction` F13–F20 / F21–F26 | `OPC_IMM_PACKET`: pakiety DCC 0xDE / 0xDF. Klawisze 0–8 z warstwami dają F0–F26 (`map_fn_key`) |
| `ReleaseThrottle` | `OPC_SLOT_STAT1` (0xB5) ze statusem **COMMON** (lok jedzie dalej, jak „release” w Digitrax) |
| `Steal` | NULL MOVE + `OPC_WR_SL_DATA` z naszym ID |

Zachowanie adaptera:
- **Odpowiedzi `OPC_LONG_ACK` (0xB4):**
  - `LOCO_ADR` z ACK1 = 0 → brak wolnych slotów → `Alert` „Brak wolnego slotu w centrali”;
  - `IMM_PACKET` z ACK1 = 0 → bufor zajęty → ponowienie po 50 ms, maks. 5 razy;
  - ACK1 = 0x7F → przyjęte.
- **Odbiór:**
  - cudze `OPC_LOCO_SPD`/`DIRF`/`SND` dla naszego slotu → `Speed`/`DirectionLead`/`FunctionState` (centrala albo inny pilot zmienił stan);
  - `OPC_GPON`/`GPOFF` i bit TRK w danych slotu: ignorowane, pilot nie steruje zasilaniem torów (decyzja z 2026-12-08);
  - reszta (fast clock, czujniki, przełączniki) ignorowana.
- **Odświeżanie:** jeśli przez **100 s** nic nie wysłaliśmy, `on_tick` wysyła ponownie `OPC_LOCO_SPD` z bieżącą prędkością. Centrala DT200 robi purge po ~200 s (006 §9). Sesja LocoNet wywołuje tick co 250 ms (jak `run_session`).
- **Funkcje F9–F26** idą przez IMM, więc centrala ich nie pamięta i nie odświeża. Stan trzymamy lokalnie i wysyłamy przy zmianie. Po przejęciu slotu są wyczyszczone (§7.2). Rozszerzone sloty DCS240/DCS52 (0xE6/0xEE, funkcje 0xD4) to rozszerzenie na później.
- **Adres:** 1–127 jako krótki, ≥ 128 jako długi. LocoNet nie odróżnia długiego adresu < 128 — do dokumentacji.

### 8.3 Dialog przejęcia (D11)

- Nowe pole `ProtocolCaps::steal_confirm: bool`. WiThrottle i BigFred: `false` — dzisiejsze automatyczne przejęcie w `state.rs` ~L635 bez zmian. LocoNet: `true`.
- Przy `steal_confirm` domena nie wysyła od razu `Steal`. Publikuje `AppEvent::StealRequested{throttle, addr}`.
- Nowy ekran `ScreenId::StealConfirm`: „Lok {addr} prowadzi inny pilot. Przejąć?”, OK/Back.
  - OK → `Intent::Steal{throttle, addr}` → `ClientCommand::Steal`.
  - Back → slot pusty i nakładka `overlay_loco_busy`.

### 8.4 Dźwignia: środek (D25)

- Nowe `InputEvent::DirectionNeutral` → router (`passthrough`, przy `driving`) → `Intent::Action(Action::LeverCentre)` (prędkość 0, nie EStop).
- Domena trzyma flagę `lever_neutral`. Kasuje ją `DirectionSet`.
- Dopóki flaga jest ustawiona, enkoder zmienia tylko zapamiętaną prędkość (`held_speed`), a do centrali idzie 0. Zmiana kierunku zawsze przechodzi więc przez 0, potem wraca zapamiętana prędkość.
- Stan początkowy dźwigni z pierwszego odczytu U6 jest wysyłany przy starcie.
- Dotyczy wariantów z dźwignią 3-pozycyjną (v1a i v1b). Pierwsze zdarzenie z dźwigni ustawia w domenie `lever_present`: od tej chwili kierunek ustawia tylko dźwignia. Wciśnięcie enkodera tylko zatrzymuje, `DirectionToggle` (np. `*`) jest ignorowany, a przestawienie na przeciwny kierunek przy prędkości > 0 (środek przeskoczony szybciej niż debounce) najpierw wysyła prędkość 0, a po zmianie kierunku poprzednią prędkość.
- Domena śledzi pozycję dźwigni także na splashu i przy wygaszonym ekranie. Ruch dźwigni budzi ekran i od razu działa na loka.

### 8.5 Odporność jazdy (002 §5.6)

`DISTURBANCE` wysyłają: błąd I²C, ponowna konfiguracja ekspandera, utrata USB, BOD, błąd ramki LocoNet w serii. Przez **100 ms** domena ignoruje zmiany prędkości i kierunku. EStop i Stop działają zawsze. Test na hoście w `app`.

---

## 9. Wi-Fi przez USB (D13, D15, D16)

### 9.1 Port rozszerzeń USB1 — polityka (002 §4.1, §7; 004 §2.1)

FSM `UsbPortState` w `firmware-lpc55`, publikowany w `USB_PORT` i widoczny w Diagnostyce:

```
Off ─(Wi-Fi potrzebne ∧ bateria ≥ próg ∧ ¬LocoNet ∧ ¬sen)→ PowerOn: USB_A_EN=1, PORTSC.PP=1
PowerOn ─(VBUS_valid ≤ 100 ms)→ WaitConnect ─(urządzenie ≤ 2 s)→ Reset (50 ms) → Enumerate
Enumerate ─(VID/PID na liście dozwolonych)→ ModeSwitch(MSC eject) → Enumerate(WLAN) → LoadFw → Ready
dowolny ─(USB1_OVERCURRENTN)→ Fault: EN=0 natychmiast; ponowna próba po 5 s; po 3 próbach Disabled do restartu
dowolny ─(brak enumeracji 2 s / timeout kroku / zawieszenie PHY)→ Restart: EN=0 ≥ 200 ms → PowerOn (maks. 3, potem Disabled)
VID/PID spoza listy → Rejected: EN=0, komunikat „Nieobsługiwane urządzenie USB”
```

- Bit PP w PORTSC zawsze zgodny z `USB_A_EN` (004 §3.5). Zasilanie portu dopiero po wstaniu hosta.
- „Boost nie wstał” (brak VBUS_valid bez OC) odróżniamy od „dongle przeciążył port” (OC) — komunikaty i18n.
- Lista dozwolonych: rodzina AIC8800 (DC/DW/D80; VID/PID trybu MSC i trybu WLAN z sterownika Linux [DO WERYFIKACJI]) oraz **RTL8811AU/8821AU** (tabela `rtw8821au.c` z rtw88, m.in. `2357:011E` Archer T2U Nano, `0BDA:0811`, `0BDA:0820`). Rodzina wybiera sterownik; obraz zbudowany bez danej cechy (D27) zgłasza `Rejected` z komunikatem „Ten moduł Wi-Fi nie jest obsługiwany przez ten firmware”.
- RTL8811AU nie ma trybu MSC (start od razu jako WLAN) [DO WERYFIKACJI z T2U Nano: `lsusb -v`].

### 9.2 Host USB1 HS (crate `lpc55-usb`, moduł `host`)

- **Kontroler:** USB1 to IP3516HS (sterownik SDK `usb_host_ip3516hs.c`). Rejestry są w stylu EHCI, a transfery idą przez **PTD** (listy ATL dla control/bulk i INT dla interrupt) w **USB RAM**. Errata **USB.7**: MULT = 1, czyli jedna transakcja na mikroramkę. **USB.1**: brak Low-Speed bez huba, nas to nie dotyczy.
- **Inicjalizacja:**
  1. zegary USB1 i PHY;
  2. PLL PHY z kwarcu 16 MHz;
  3. tryb host;
  4. listy PTD;
  5. przerwania (InterruptExecutor).

  Rdzeń ≥ 90 MHz, czyli nasze 96 MHz. Timeout i reset USB przy zawieszeniu PHY (002 §4.1, przypis o USB1_3V3 < 2,8 V).
- **API async:**
  - `wait_connect()`, `port_reset()`;
  - `control(setup, &mut buf)`;
  - `bulk_in(ep, &mut buf)`, `bulk_out(ep, &buf)`;
  - `interrupt_in(…)`;

  każda operacja z timeoutem. Jedno urządzenie, bez huba.
- **Enumeracja:** ocenić wdrożenie traitu `HostController` z `cotton-usb-host`, żeby użyć jego enumeracji i parsera deskryptorów (002 §3). Jeśli interfejs nie pasuje, piszemy własną minimalną: deskryptory, SET_ADDRESS, SET_CONFIGURATION.
- **MSC eject:** minimalny Bulk-Only Transport, CBW z SCSI START STOP UNIT (LoEj = 1, Start = 0), potem CSW. Sekwencję porównać z ładowaniem sterownika Linux i regułą usb_modeswitch dla AIC [DO WERYFIKACJI].

### 9.3 Sterownik AIC8800 (crate `aic8800`, GPL, port z Linux `aic8800` USB fdrv)

**Ładowanie firmware** z magazynu w U2 (§6.8). Kontener zapisywany przez Web Serial ma nagłówek:
- `magic "LFAB"`, wersja, wariant czipu (DC/DW/D80);
- tabela plików `{id, offset, len, crc32}`;
- SHA-256 całości.

Przy starcie sterownik sprawdza SHA-256; wynik trafia do cache w RAM do resetu. Sekwencja według czipu z sterownika Linux:
- DC/DW: `fmacfw_patch_*`, `lmacfw_rf_*`;
- D80: `fw_patch_table_*`, `fw_adid_*`, `fw_patch_*`, `fmacfw_*`;

wysyłana komunikatami zapisu pamięci (DBG_MEM_BLOCK_WRITE), zakończona startem aplikacji. Każdy krok z timeoutem (004 §3.2). Brak bloba → `UsbPortState::NoFirmware` i komunikat „Wgraj firmware modułu Wi-Fi przez USB”.

**Komunikaty sterujące (rwnx):** reset, konfiguracja ME/MM, dodanie interfejsu STA albo AP, `SCANU_START`, `SM_CONNECT`, `SM_DISCONNECT`, `MM_KEY_ADD`/`DEL`, `MM_SET_PS_MODE` = **off** (opóźnienie, 001 §4), `APM_START`/`STOP` (Soft-AP), odczyt RSSI, ramki zarządzania i akcji dla 11k/v (jeśli fmacfw je przepuszcza [DO WERYFIKACJI]). Nazwy i identyfikatory wiadomości bierzemy wprost ze źródeł Linux (D16).

**Ścieżka danych:** ramki 802.3 z nagłówkiem hostdesc. Implementacja `embassy_net_driver::Driver` (Medium::Ethernet, więc dzisiejsze dopasowanie `HardwareAddress::Ethernet` w `status_task` działa). MAC z dongla. Multicast przepuszczany, bo potrzebuje go mDNS (`join_multicast_group`).

**`WifiControl`:** to samo API co adapter esp-radio. Kontrakt dla domeny bez zmian: `WIFI_CTRL`, `STATE`, `WIFI_SCAN`, `WIFI_LINK`, `WIFI_HOSTNAME`.

**Nowe `WifiCmd`** (wspólne):
- `Disable` / `Enable` — tryb LocoNet; dziś brak komendy zatrzymującej auto-rejoin;
- `StartAp{ssid, psk}` / `StopAp`.

### 9.4 Suplikant (crate `wpa`, D15)

`no_std`, bez alloc, testowalny na hoście. Backend krypto przez trait `Crypto`: programowy RustCrypto (sha1, sha2, hmac, pbkdf2, aes, aes-kw, cmac, p256) do testów i pierwszej wersji, potem sprzętowy Hashcrypt/CASPER na LPC55 (oszczędza flash i czas).

| Funkcja | Wymagania |
|---|---|
| Sieć otwarta | bez EAPOL |
| WPA2-PSK (AKM 2), PSK-SHA256 (AKM 6) | 4-way + group handshake, PBKDF2-SHA1 (4096 iteracji) z **cache PMK w NVS** (`TAG_PMK_CACHE`), PRF-SHA1 / KDF-SHA256, AES key unwrap, MIC HMAC-SHA1 / AES-CMAC. Klucze do dongla przez `MM_KEY_ADD` |
| PMF (802.11w) | MFPC = 1 (capable) dla WPA2. Wymagane przy SAE i trybie mieszanym (IGTK) |
| FT-PSK (AKM 4), 802.11r | PMK-R0/R1 (KDF-SHA256), MDIE/FTIE w Association, FT over-the-air przy roamingu (FTIE MIC AES-CMAC). **Tylko RTL8811AU** (SME na hoście, D29). AIC8800: fmacfw nie dostaje FTIE (`update_ft_ies` pusta, [aic8800.md](aic8800.md) §5) → szybka pełna reasocjacja z PMK z cache, łącze IP bez przerwy (zrobione w W7) |
| 802.11k | Neighbor Report Request po asocjacji i gdy RSSI < −70 dBm. Lista kandydatów w RAM. RTL: tak; AIC: jeśli fmacfw przekaże ramki akcji [DO WERYFIKACJI] |
| 802.11v | obsługa BTM Request: wybór kandydata, roam (FT, jeśli ten sam MD). Odpowiedź BTM Response. RTL: tak; AIC: jak 11k |
| WPA3-SAE (AKM 8), FT-SAE (AKM 9), tryb mieszany | SAE commit/confirm na P-256 (H2E i hunting-and-pecking). AIC: przez zewnętrzne uwierzytelnienie fmacfw (`SM_EXTERNAL_AUTH_*`); RTL: ramki uwierzytelnienia SAE buduje SME hosta. FT-SAE tylko RTL. W trybie mieszanym wybór SAE, jeśli AP i dongle je wspierają, inaczej PSK |
| **Authenticator (Soft-AP WPA2-PSK, D23)** | 4-way po stronie AP, GTK, 1–2 klienci. Tylko LPC55 — na ESP authenticator ma esp-radio. Wspólny dla AIC i RTL |

**Testy:** wektory RFC 6070 (PBKDF2), IEEE 802.11 Annex J (PRF, KDF, FT), wektory hostapd (licencja BSD) dla 4-way i SAE. Pełny 4-way na hoście: STA z crate'u przeciw authenticatorowi z crate'u.

### 9.6 Sterownik RTL8811AU/8821AU (crate `rtl8821a`, D26–D31)

Szczegóły ze źródeł: [rtl8821a.md](rtl8821a.md). Wzorzec sprzętu: TP-Link Archer T2U Nano (`2357:011E`, RTL8811AU, 1T1R, bez Bluetooth).

**Model:** chip jest **SoftMAC**. Firmware chipu (8051, `rtw8821a_fw.bin`) robi rate adaptation (`HAS_RATE_CONTROL`, sterowanie H2C), oszczędzanie energii i część kalibracji; **skan, uwierzytelnianie, asocjacja, roaming, ramki akcji, Soft-AP (beacon) robi host**. Na Linuksie robi to mac80211; u nas `rtl8821a::sme` i wspólne `longfred-80211`.

**Warstwy portu (z rtw88, kolejność bring-upu):**
1. USB: endpointy bulk OUT (mapowanie kolejek BK/BE/VI/VO/MGMT/BCN/H2C na potoki jak `rtw_usb` z liczby EP), bulk IN z agregacją RX, odczyt/zapis rejestrów przez control transfer (`0x05` vendor request, jak `rtw_usb_read/write`).
2. Włączenie zasilania (`card_enable_flow_8821a`), odczyt efuse (MAC, kalibracja mocy TX, typ PA/LNA, wersja RFE).
3. Ładowanie firmware (strony 4 KB przez rejestry `REG_MCUFWDL`, sprawdzenie sumy i gotowości), H2C/C2H.
4. Inicjalizacja MAC (`rtw8821a_mac`), BB (`rtw8821a_bb`, `agc`, `bb_pg`), RF (`rtw8821a_rf_a`), kolejki/strony TRX (`rtw88xxa`), tryb RX (filtry beacon/probe/mgmt).
5. Przełączanie kanału 2,4/5 GHz i szerokości 20/40/80 MHz, moc TX z efuse + `txpwr_lmt` (domena regulacyjna z ustawień kraju), IQK i LCK (`rtw88xxa.c`), śledzenie mocy wg temperatury.
6. TX: deskryptor 40 B (kolejka, rate/retry z firmware, szyfrowanie sprzętowe, sekwencja), RX: deskryptor 24 B + phy status (RSSI), dekodowanie 802.11 → 802.3 przez `longfred-80211`.
7. Bezpieczeństwo: CAM kluczy CCMP (parzysty, grupowy), BIP (PMF) programowo na hoście dla ramek broadcast.
8. H2C: `MEDIA_STATUS`, `RA_INFO` (maska szybkości, BW, SGI), strony zarezerwowane (null, PS-Poll, probe response, beacon dla Soft-AP).
9. Agregacja: BA (ADDBA/DELBA) jako ramki akcji z SME, reorder RX we wspólnym `longfred-80211`.

**SME stacji (`longfred-80211::sme`, wspólny z RTL8852BU, D32):** skan aktywny/pasywny po kanałach (pasywny na DFS, D30), auth Open/FT/SAE, (Re)Association z RSNE, MDIE, FTIE, RM Enabled Capabilities, Extended Capabilities (BTM), HT/VHT caps; wykrywanie utraty beaconów (np. 10 × interwał) → rozłączenie; deauth/disassoc; keep-alive (null). **Roaming (D29):** wyzwalacz RSSI z phy status (średnia) i/lub BTM Request; kandydaci z Neighbor Report (11k) lub skanu; FT over-the-air do AP z tym samym MDID, inaczej pełna reasocjacja.

**Wspólne z AIC8800:** `WifiControl`, `NetBridge`/embassy-net, Soft-AP (`SoftAp` po wydzieleniu do `longfred-80211`: dla RTL beacon w stronie zarezerwowanej zamiast `APM_START`), suplikant/authenticator, cache PMK, polityka portu, kontener `LFAB` (nowy `Chip::Rtl8821a = 3`, plik `rtw8821a_fw.bin`), Diagnostyka (chip, wersja firmware, pasmo, szerokość, AKM, FT tak/nie, licznik roamingów).

**Weryfikacja bez sprzętu:** jak dla AIC — testy na hoście z symulowanym chipem (rejestry jako mapa, sprawdzenie kolejności zapisów wobec sekwencji rtw88), symulowanym AP (FT/11k/v) i wspólnymi wektorami 802.11 (Annex J dla FT). Zrzuty usbmon z PC Linux z T2U Nano i `rtw88_8821au` jako wzorzec sekwencji startu.

### 9.7 Sterownik RTL8852BU/8832BU (crate `rtl8852b`, D32–D35)

Szczegóły ze źródeł: [rtl8852b.md](rtl8852b.md). Wzorzec: TP-Link Archer TX20U Nano (`35bc:0108`, RTL8832BU, Wi-Fi 6, 2T2R, USB 2.0 HS).

- **Model jak RTL8811AU (SoftMAC):** `rtw89` to sterownik mac80211 (`HAS_RATE_CONTROL`, `MFP_CAPABLE`, `SUPPORTS_PS`, `AMPDU_AGGREGATION`). Firmware chipu robi rate adaptation i część kalibracji; skan, auth/assoc, FT, 11k/v, beacon Soft-AP robi host. **SME stacji jest wspólny dla obu czipów Realtek** (`longfred-80211::sme`), sterowniki dostarczają tylko „radio” (kanał, TX/RX, klucze, stan łącza).
- **Różnice wobec rtw88:** MAC generacji AX (inne rejestry, „DMAC/CMAC”, HCI FC), wszystkie polecenia do firmware przez **H2C na USB bulk (kanał CH12)**, także ładowanie firmware; kontener MFW z obrazami dla cut; kalibracje RFK (IQK, DPK, TSSI, DACK, RCK) w dużej części w kodzie hosta; tablice BB/RF ~150 KB; 2 tory RF (2T2R); HE (802.11ax) w ramkach assoc i w `RA_INFO`.
- **Ładowanie:** strona Web Serial rozpakowuje MFW i zapisuje `rtw8852b_fw_ce_cv1.bin`, `rtw8852b_fw_ce_cv2.bin` + `rtw8852b_tables.bin`; sterownik wybiera obraz „cv ≤ wersja czipu, najbliższy” jak `rtw89_mfw_recognize`.
- **Etapy (tor WX):** po WR3 (wspólny SME gotowy na RTL8811AU), bo WX korzysta z tego samego SME i ścieżki danych.
- **Weryfikacja bez sprzętu:** jak WR — symulowany czip (rejestry + kolejka H2C/C2H), zrzuty usbmon z PC z `rtw89_8852bu`.

### 9.5 Wi-Fi w UI

- Brak dongla albo `UsbPortState ∉ {Ready}` w trybie Wi-Fi: ekran łączenia pokazuje przyczynę („Włóż moduł Wi-Fi”, „Wgraj firmware modułu Wi-Fi przez USB”, „Przeciążenie portu USB”, „Bateria za słaba na Wi-Fi”).
- Diagnostyka v1b: stan portu USB1, VID/PID, **chip (AIC8800DW / RTL8811AU / RTL8852BU)**, wersja firmware chipu, RSSI, BSSID, kanał i pasmo, AKM, FT tak/nie, licznik roamingów.

---

## 10. Aktualizacja firmware (D14)

### 10.1 ROM ISP przez USB0

- Nowa pozycja w Extras: „Aktualizacja przez USB”. Po potwierdzeniu `SystemCmd::EnterIsp` wywołuje **ROM API `runBootloader`** z interfejsem USB0 (HID ISP) [DO WERYFIKACJI: format argumentu w UM11126, rozdz. ROM API].
- Zapasowo: TP3 zwarte do GND przy resecie (002 §3.1).
- Po stronie PC narzędzie NXP `blhost` / SPSDK — instrukcja w `docs/hardware/longfred-v1b.md`. Obraz dla ISP to **pełny `longfred-v1b.bin` od 0x0** (bootloader + aplikacja).
- Strona Web Serial ma przycisk „Wejdź w tryb aktualizacji”, który wysyła komendę `EnterIsp` przez CDC.

### 10.2 OTA przez Wi-Fi (embassy-boot)

- **`bootloader-lpc55`** (embassy-boot):
  - bootloader 0x0000…0x3FFF (16 KB), ACTIVE w flashu wewnętrznym 0x0000_4000…0x0009_D000 (612 KB; do 2026-12-02 0x8000…, 596 KB — D36), sterownik ROM IAP z `NorFlash`, strona 512 B;
  - DFU i STATE w U2 (§6.8), wspólna strona 4 KB;
  - swap z możliwością powrotu do poprzedniej wersji.

  Bootloader ma własny minimalny sterownik HS_SPI i GD25Q64.
- **Aplikacja:** dzisiejszy `POST /api/v1/firmware` (`app::net::provisioning::http`, `FirmwareSink`) w trybie STA zapisuje przez `FirmwareUpdater` do DFU, a po walidacji obrazu oznacza aktualizację. `mark_booted` dopiero po udanym starcie: domena w `Done` i (Wi-Fi Ready albo LocoNet Connected albo 60 s pracy). W przeciwnym razie przy następnym resecie bootloader wraca do poprzedniej wersji.
- **Obraz OTA** `longfred-v1b.app.bin` ze stopką: magic, długość, CRC32, SHA-256, chip `LPC55S69`, wariant, wersja, SHA-256 nakładki (zera: bez nakładki). Obraz z nakładką (AX, D36) zaczyna się prefiksem `LFOV` (długość, SHA-256) i nakładką; aplikacja zapisuje ją najpierw do wolnego slotu U2, a `finish` sprawdza zgodność slotu ze stopką przed oznaczeniem aktualizacji. Walidator `validate_lpc55_app_image` w `proto/src/image.rs` (obok `validate_esp32c6_app_image`, testy na hoście). Strona OTA przyjmuje plik właściwy dla wariantu (`firmware.kind` w `SettingsGet`).
- Podpis obrazu (CRA): O4.

---

## 11. Provisioning (D3, D23, D24)

### 11.1 Soft-AP WPA2 (wszystkie warianty)

- **Hasło:**
  - 8 znaków `[a-z0-9]` z `Entropy`, generowane przy pierwszym starcie, gdy brak `TAG_AP_PSK`, i od razu zapisane;
  - nie zmienia się przy restarcie;
  - wygenerowanie nowego: pole w Web Serial albo pozycja „Nowe hasło AP” w Extras.
- **SSID:** `longfred_prog_XXXXXX`. Na ESP XXXXXX pochodzi z MAC (jak dziś). Na v1b z `device_id` w NVS, bo dongle może się zmienić.
- **Ekran trybu programowania:** SSID i hasło tekstem oraz **dynamiczny kod QR** `WIFI:T:WPA;S:<ssid>;P:<psk>;;` (wersja 3, 29 × 29, 2 px na moduł mieści się w 64 px). Generator `qrcodegen-no-heap` (MIT) zastępuje dzisiejszą stałą bitmapę 21 × 21 w `display.rs`. Na 128 × 32 (v1) sam tekst, bez QR.
- **ESP:** `AccessPointConfig` z `AuthMethod::Wpa2Personal` i hasłem.
- **v1b:** `aic8800` w trybie AP + authenticator z `wpa` + serwer DHCP (`esp-hal-dhcp-server` nie zależy od HAL — przenosimy go jako zależność `app`) + dzisiejszy serwer HTTP i strona `index.html`.
- **Warunek dla v1b:** fmacfw musi wspierać AP (O2). Bez tego provisioning v1b idzie przez USB0 i ekran urządzenia.
- Dokumentacja: `docs/provisioning.md` — hasło zamiast „open SSID”.

### 11.2 USB0 CDC-ACM + strona Web Serial (v1b)

- **USB0 FS device:** własna implementacja `embassy_usb_driver::Driver` dla kontrolera USB0 LPC55 (IP3511, lista komend i statusów endpointów w RAM; crate `lpc55-usb`, moduł `device`), klasa CDC-ACM z `embassy-usb`.
- **Zasilanie USB0:** domena USB0 włączona tylko przy VBUS (`/USB0_VBUS`) i po wykryciu hosta. Przy ładowarce bez danych wyłączona (002 §3.6).
- **Ramki:** COBS + CRC-16, nagłówek `{typ u8, seq u16}`.

  | Typ | Treść |
  |---|---|
  | `Hello` / `Info` | wariant, wersja firmware, `device_id`, stan bloba AIC, stan portu USB1 |
  | `GetSettings` / `PutSettings` | ten sam JSON co dzisiejsze `GET`/`PUT /api/v1/settings` (`proto::network::provisioning`: `SettingsGet`/`SettingsPut`, `apply_settings_put`), rozszerzony o `ap_psk_regenerate` i `display.rotate_180` |
  | `BlobBegin{len, sha256, chip}` / `BlobData{offset, ≤512 B}` / `BlobCommit` / `BlobStatus` | zapis kontenera AIC do U2 z potwierdzeniem każdej porcji |
  | `EnterIsp` | §10.1 |
  | `Reboot` | restart |
  | `Log` (opcja) | strumień logów |

- **Strona Web Serial:** `longfred/tools/webserial/index.html` (jeden plik HTML + JS, bez budowania), Chrome/Edge. Funkcje:
  - ustawienia (Wi-Fi, BigFred, lista loków, hasło AP, ekran);
  - **wgranie firmware dongla** — użytkownik wskazuje pliki AIC z dysku, strona składa kontener `LFAB`, liczy SHA-256 i wysyła;
  - wejście w ISP.

  Hosting przez GitHub Pages (Web Serial wymaga secure context; `file://` [DO WERYFIKACJI]).
- Tryb programowania nie jest potrzebny do pracy przez USB0. Ustawienia można zmieniać przy normalnej pracy; zapis idzie przez `STORAGE_CTRL`.

### 11.3 Na urządzeniu

Bez zmian: skan, lista sieci, ekran `wifi_password` (CharCycle). Na v1b skan dostarcza `aic8800` przez `WifiControl`.

---

## 12. Zmiany w UI i domenie (podsumowanie)

| Element | Zmiana |
|---|---|
| `NetInfo` (ScreenCtx) | nowe `link: LinkView { mode, cable_present }` i `usb_port: Option<UsbPortView>` (tylko Diagnostyka). Fixture testów routera do uzupełnienia |
| Menu główne (`screens/menu.rs`) | etykiety dynamiczne (`heapless::Vec`, wzorzec `ChoiceScreen`). Przy `LocoNet ∧ ¬cable` pozycja 1 to „Przejdź na WiFi” (`Intent::SwitchToWifi`), a pozostałe przesuwają się o 1 (D21) |
| `Intent` | `SwitchToWifi`, `Steal{throttle, addr}`, `RegenerateApPsk`, `EnterIsp` |
| `AppEvent` | `StealRequested{…}`, `LinkChanged` |
| `InputEvent` | `DirectionNeutral` |
| Ekrany | `StealConfirm` (nowy); ekran programowania z hasłem i QR; Diagnostyka v1b (USB1, ładowarka, LocoNet: kabel, slot, ID) |
| HUD | glif protokołu `L`; ikona połączenia zgodna z `CONN` (po odpięciu kabla X). Bez nowych nakładek (D12) |
| Domena | §7 (przekazanie, tylko bieżący slot, ograniczenia LocoNet), `steal_confirm`, `lever_neutral`, `DISTURBANCE`, `persist_last_server` tylko w Wi-Fi, `ACTIVE_PROTOCOL` zamiast `SERVER.protocol` |
| i18n | EN/PL/DE (ASCII). Nowe klucze: `menu_switch_to_wifi` („Przejdz na WiFi”), `steal_confirm_*`, `ln_only_one_loco`, `ln_not_available`, `ln_no_free_slot`, `ln_bus_error`, `wifi_insert_dongle`, `wifi_no_fw`, `usb_overcurrent`, `usb_rejected`, `battery_low_wifi`, `charger_ntc_fault`, `prog_ap_password`, `menu_new_ap_psk`, `menu_usb_update`. Kompilator wymusza komplet w każdym języku |

---

## 13. Etapy i tory prac (D1)

Każdy etap kończy się zielonym `make lint test` i buildem wszystkich wariantów.

### Etap R — wspólny refaktor (przed płytką)

- **R1.** Crate `app`: przeniesienie domeny, net (session, mdns, ping, probe, pairing_http, provisioning bez OTA ESP), storage, rysowania (+ Framebuffer i `ssd13xx`), wejść (bridge, quadrature, expander, surfaces), power (logika), traitów z §3.2, `SYSTEM_CTRL`. `firmware` → `firmware-esp32c6`.
- **R2.** `PROTO_EVENTS` ≤ 24 KB; persist v6 (pomijanie nieznanych tagów, nowe tagi); `build-support` z `LONGFRED_CHARGE_C`.
- **R3.** Soft-AP WPA2 + hasło + QR na ESP (D23). Test na sprzęcie v1 i markwtech.
- **R4.** Regresja ESP: rozmiar w slocie OTA, test dymny jazdy po WiThrottle/Z21/BigFred, provisioning, OTA.

### Etap P — proto/UI na hoście (równolegle z R)

- **P1.** `proto::loconet` (msg, framer, slot, adapter) + `Protocol::LocoNet` + `Transport::LocoNetBus` + `steal_confirm`. Testy §14.1.
- **P2.** UI: `LinkView`, dynamiczne menu, `StealConfirm`, `DirectionNeutral`, i18n. Testy routera.
- **P3.** Model FSM łącza (§7) jako czysta logika w `app::link` z testami na hoście.
- **P4.** Crate `wpa`: PSK + 4-way (STA i AP) z wektorami; potem FT, SAE.
- **P5.** `validate_lpc55_app_image`, format kontenera `LFAB` (wspólny z Web Serial).

### Etap B — bring-up płytki v1b (po dostawie)

- **B0.** Zegary 96 MHz, RTT, WWDT, BOD, ROM ISP (wgranie przez USB0 `blhost`), rewizja krzemu.
- **B1.** I²C FC1, TCA9555, enkoder (PINT), EStop, dźwignia 3-pozycyjna → HUD reaguje.
- **B2.** Wyświetlacz: autodetekcja, SPI + DMA, I²C po przestawieniu zworek, Waveshare na J5.
- **B3.** Bateria (ADC, współczynnik), SGM41511 (kontrakt, CC, NTC), progi.
- **B4.** U2 (JEDEC, NorFlash), persist A/B.
- **B5.** DPD + wybudzenie ENC_SW (po zmianie D19 na płytce) i pomiar prądu.
- **B6.** USB0 CDC + strona Web Serial (ustawienia).

### Tor L — LocoNet (po B1)

- **L1.** FC2/FC7, TXPOL, BREAK, detekcja kabla (oscyloskop: inwersja, zbocza, zwolnienie linii w resecie).
- **L2.** Dostęp do magistrali (CD, priorytet, echo, kolizje).
- **L3.** Sesja LocoNet + `LinkMode` + przekazanie §7. Jazda z DCS: przejęcie, steal, F0–F26, EStop, zasilanie toru, przepinanie kabla, purge po 200 s.
- **L4.** Start z kablem, powrót do Wi-Fi (po W5), uśpienie w trybie LocoNet.

### Tor W — Wi-Fi USB (po B0)

- **W1.** Host USB1: PTD, enumeracja, polityka portu (OC: zwarcie obciążeniem na USB-A; restart).
- **W2.** MSC eject → enumeracja WLAN.
- **W3.** Blob z U2 (wgrany przez Web Serial, B6) → start fmacfw, komunikaty sterujące, skan.
- **W4.** Sterownik embassy-net, sieć otwarta, DHCP, mDNS, sesja WiThrottle/Z21/BigFred.
- **W5.** WPA2-PSK z cache PMK; próg baterii; przełączanie Wi-Fi ↔ LocoNet od strony Wi-Fi.
- **W6.** Soft-AP WPA2 (AP + authenticator + DHCP + HTTP).
- **W7.** FT-PSK + 11k/v (dwa AP z FT, ping co 10 ms, przerwa przy roamingu).
- **W8.** WPA3-SAE, tryb mieszany, PMF (opcjonalnie CASPER).
- **W9.** Bootloader + OTA przez Wi-Fi + powrót do poprzedniej wersji.

### Tor WR — Wi-Fi USB, drugi chip RTL8811AU (D26–D31; po W7, równolegle z W8/W9)

- **WR0.** Wydzielenie `longfred-80211` z `aic8800` (ramki i IE, konwersje danych, A-MSDU, reorder, `NetBridge`, SME Soft-AP); AIC bez zmian zachowania (te same testy). Cechy `wifi-aic8800` / `wifi-rtl8821a` w `firmware-lpc55`, wybór sterownika po rodzinie VID/PID, `Chip::Rtl8821a` w `LFAB` i w stronie Web Serial, bramka rozmiaru dla trzech konfiguracji.
- **WR1.** USB (endpointy, odczyt/zapis rejestrów), włączenie zasilania, efuse (MAC), ładowanie `rtw8821a_fw.bin` z U2, H2C/C2H.
- **WR2.** Inicjalizacja MAC/BB/RF z tablic, kanał/szerokość/moc, IQK/LCK, odbiór beaconów → skan (2,4 i 5 GHz, pasywny na DFS).
- **WR3.** TX/RX deskryptory, SME: auth/assoc do sieci otwartej, `RA_INFO`, embassy-net, DHCP, sesja.
- **WR4.** WPA2-PSK / PSK-SHA256 + PMF (CAM, BIP programowo), rekey, cache PMK.
- **WR5.** **Szybki roaming:** FT-PSK (crate `wpa`: PMK-R0/R1, FT-PTK, FTIE MIC; Annex J), FT over-the-air, 802.11k Neighbor Report, 802.11v BTM, wyzwalacze RSSI; test: dwa AP z FT, ping co 10 ms.
- **WR6.** Soft-AP na RTL (beacon w stronie zarezerwowanej, wspólne SME AP i authenticator) — tryb programowania niezależny od chipu.
- **WR7.** VHT 80 MHz, BA/agregacja, oszczędzanie energii (LPS) zgodnie z wymaganiem opóźnień (001 §4: PS off w jeździe).
- **WR8.** WPA3-SAE i FT-SAE na RTL (wspólne z W8).

### Tor WX — trzeci chip RTL8852BU/8832BU, Wi-Fi 6 (D32–D35; po WR3)

- **WX0.** Crate `longfred-rtl8852b` (lista ID z `rtw8852bu.c`, parser MFW z wyborem obrazu), cecha `wifi-rtl8852b`, `Chip::Rtl8852b` w `LFAB`, U2: obszar Wi-Fi 3 MB od 0x210000 (D35), strona Web Serial wycina obrazy CE, rozpoznanie dongla w obrazach bez sterownika.
- **WX1.** USB (endpointy, rejestry), zasilanie, efuse, H2C/C2H, ładowanie firmware przez CH12.
- **WX2.** Generator `tools/rtw89-tables` + tablice w U2, inicjalizacja MAC AX/BB/RF, kanał/BW (do 80 MHz), RFK (IQK, DPK, TSSI, DACK, RCK), skan.
- **WX3.** TX/RX (deskryptory AX, agregacja RX USB), radio pod wspólnym SME, `RA_INFO` z HE, embassy-net.
- **WX4.** WPA2/WPA3 + PMF (CAM), cache PMK.
- **WX5.** FT/11k/v (wspólne z WR5) — **szybki roaming na Wi-Fi 6**.
- **WX6.** Soft-AP; **WX7.** PS, BA, 2T2R/MIMO w praktyce; **WX8.** obraz `longfred-v1b-ax`, bramka rozmiaru, wydanie.

### Etap Z — zamknięcie

CI dla v1b, skrypt rozmiaru, wydanie (`release.yml`), dokumentacja (§14.4), pomiary czasu pracy (8 h z Wi-Fi, ~30 h z LocoNet; 001 §5, 006 §2).

---

## 14. Testy i weryfikacja

### 14.1 Na hoście (`make test`)

**`longfred-proto`:**
- LocoNet:
  - suma kontrolna i długości;
  - wektory z LocoNet PE (np. `OPC_LOCO_ADR` adr 3 → `BF 00 03 43`);
  - framer: resync, śmieci, ramki obcięte; fuzz (`cargo fuzz` albo proptest) bez paniki.
- Adapter przeciw **symulatorowi centrali** (tabela slotów FREE/COMMON/IN_USE, LACK, purge):
  - przejęcie;
  - steal z potwierdzeniem i bez;
  - F0–F26 (IMM);
  - EStop = 1;
  - odświeżanie co 100 s;
  - ponowne wpięcie z przyjęciem stanu;
  - slot przydzielony innemu adresowi.
- Persist v6: round-trip, zgodność z v5, pomijanie nieznanego tagu.
- `validate_lpc55_app_image`.
- Niezmiennik caps dla `Protocol::ALL` (4 elementy).

**`longfred-ui`:**
- „Przejdź na WiFi” tylko przy `LocoNet ∧ ¬cable`, na pozycji 1, z przesuniętymi skrótami cyfrowymi;
- nakładki „Niedostępne w trybie LocoNet”;
- `StealConfirm` (OK/Back);
- `DirectionNeutral` → Stop;
- `LAYOUT_128X64` z profilem `LONGFRED`.

**`longfred-app`:**
- FSM łącza §7 (start z kablem i bez, przekazanie z bezpiecznym stopem, przepinanie, powrót z ostatnią prędkością, opróżnianie `PROTO_COMMANDS`);
- dostęp do magistrali LocoNet z fałszywym zegarem;
- `DISTURBANCE` 100 ms;
- `lever_neutral`;
- krzywa baterii, kody ICHG/IINDPM;
- odrzucenie `LONGFRED_CHARGE_C` spoza 0,5–0,9 (test `build-support`).

Uruchamiane z `embassy-time` z cechą `std` i `generic-queue`.

**`longfred-wpa`:** RFC 6070, Annex J, wektory hostapd, 4-way STA ↔ AP, SAE, FT (PMK-R0/R1, FT-PTK, MIC FTIE).

**`longfred-80211`:** ramki zarządzania i IE (wspólne dla obu chipów), konwersje danych, reorder, SME Soft-AP.

**`longfred-rtl8852b`:** parser MFW (wybór obrazu wg cut), sekwencje rejestrów/H2C na symulowanym czipie, deskryptory AX.

**`longfred-rtl8821a`:** kolejność zapisów rejestrów (zasilanie, firmware, tablice) wobec sekwencji rtw88 na symulowanym chipie; deskryptory TX/RX; SME stacji przeciw symulowanemu AP (open, WPA2, PMF, FT over-the-air między dwoma AP, Neighbor Report, BTM).

### 14.2 CI (`.github/workflows/ci.yml`, `release.yml`)

- **Macierz:** `{variant, chip, target}`: v1 i markwtech-v1-1 na riscv32imac + espflash; v1b na `thumbv8m.main-none-eabihf`.
- **Artefakty v1b:**
  - `dist/longfred-v1b-lpc55.elf`;
  - `longfred-v1b.bin` (bootloader + aplikacja, do ISP);
  - `longfred-v1b.app.bin` (OTA);
  - SHA256SUMS.
- `scripts/check-lpc55-size.sh` z bramkami §5.3 dla konfiguracji cech Wi-Fi: obie, `wifi-aic8800`, `wifi-rtl8821a` (D27). `check-variant-cfgs.sh` dla obu crate'ów czipów i zakaz `variant-` w `app`.
- Clippy `-D warnings` dla `app`, `wpa`, `ieee80211`, `aic8800`, `rtl8821a` i `lpc55-usb`.

### 14.3 Regresja ESP

Po etapie R obraz i zachowanie v1 i markwtech jak przed refaktorem: ten sam wygląd ekranu (porównanie zrzutu framebuffera z dzisiejszym rysowaniem), jazda, provisioning (teraz WPA2), OTA, uśpienie, rozmiar w slocie 0x3C0000.

### 14.4 Na sprzęcie v1b (lista bring-upu)

1. Prąd i narastanie +3V3 (002 §3.1), start 96 MHz, RTT, WWDT (zawieszenie → reset), BOD.
2. I²C: skan 0x20/0x21/0x6B (+0x3C w I²C); przyciski, joystick, dźwignia 3 pozycje, enkoder, EStop (szpilka < 10 ms nie wyzwala).
3. Wyświetlacz SPI (domyślne zworki), I²C (JP1–JP4 przestawione), Waveshare na J5.
4. ADC baterii przy 3,35 / 3,7 / 4,1 V z zasilacza; ICHG zmierzony dla 0,5C i 0,9C (limit 960 mA); NTC poza oknem → przerwa ładowania i nakładka.
5. LocoNet z **DCS52/DCS240** (port USB centrali jako interfejs LocoNet dla monitora **JMRI**):
   - przejęcie, steal z innym pilotem;
   - funkcje F0–F26 na dekoderze;
   - EStop tylko własnego loka;
   - GPON/GPOFF;
   - przepinanie kabla podczas jazdy (lok jedzie, po wpięciu płynny powrót);
   - kolizje przy dwóch pilotach;
   - linia nigdy nie zostaje w stanie niskim > 100 ms (zawieszenie firmware, reset).
6. Wi-Fi: dongle TX1U Nano
   - OC (zwarcie obciążeniem na USB-A);
   - restart dongla;
   - sieć otwarta, WPA2, FT, SAE, tryb mieszany;
   - roaming między dwoma AP (ping co 10 ms);
   - Soft-AP WPA2 + QR z telefonu;
   - OTA i powrót do poprzedniej wersji.

   Dongle Archer T2U Nano (RTL8811AU), dodatkowo:
   - pobór prądu przy TX 2,4 i 5 GHz (O9), start z obu donglem na zmianę bez restartu pilota;
   - sieć 5 GHz 80 MHz, kanał DFS (tylko skan pasywny), WPA2 + PMF, WPA3-SAE;
   - **FT-PSK między dwoma AP z 802.11r (ping co 10 ms, przerwa < 50 ms)**, Neighbor Report, BTM od AP;
   - Soft-AP na RTL (kanał 1) + QR.

   Dongle Archer TX20U Nano (RTL8832BU), dodatkowo: pobór prądu (O11), czas startu (odczyt ~0,8 MB z U2), sieć Wi-Fi 6 (HE) 2,4/5 GHz, WPA3, **FT między dwoma AP Wi-Fi 6 (ping co 10 ms)**, BTM/Neighbor Report.
7. Przełączanie: jazda Wi-Fi 40 → wpięcie kabla → lok staje → LocoNet od 0. Odpięcie → „Przejdź na WiFi” na pozycji 1 → Wi-Fi z ostatnią prędkością.
8. DPD: pobór na J12, wybudzenie enkoderem, start według kabla.
9. USB0: Web Serial (ustawienia, blob, ISP), `blhost` przez ROM ISP.

### 14.5 Dokumentacja do zaktualizowania

- `ARCHITECTURE.md`:
  - §1.5 — persist, pomijanie tagów;
  - §1.6 / §10 — crate'y czipów;
  - §3–§6 — nowe zadania i kanały, łącze;
  - §8 — wiersz LocoNet;
  - §9 — VERSION 6;
  - §11 — CI.
- `README.md` — tabela wariantów i komendy v1b.
- Nowy `docs/hardware/longfred-v1b.md` — piny, zworki wyświetlacza, ISP/blhost, Web Serial, LocoNet, dongle i blob.
- `docs/provisioning.md` — WPA2 AP, USB0.
- `Makefile`:
  - `VARIANTS += longfred-v1b`, mapowanie wariant → chip i target;
  - `flash` przez probe-rs dla lpc55, nowy cel `isp` (blhost);
  - `CHARGE_C`.
- `rust-toolchain.toml` — target thumbv8m. `.cargo/config.toml` — bez globalnego `[build] target`; target i runner podaje Makefile.

---

## 15. Ryzyka

| Ryzyko | Skutek | Środek |
|---|---|---|
| **Brak płytki deweloperskiej (D2)** — host USB, PTD i AIC debugowane tylko na prototypie | długi tor W, trudna diagnoza | RTT i SWO, szczegółowe logi stanów portu; zrzuty referencyjne usbmon/Wireshark z PC Linux z TX1U (001 §6.3) jako wzorzec sekwencji; zalecany tani analizator USB HS albo druga płytka v1b do eksperymentów |
| Możliwości fmacfw (AP, FT, SAE z zewnętrznym uwierzytelnieniem, ramki akcji 11k/v, PS off) | W6–W8 mogą być niewykonalne | weryfikacja w źródłach Linux przed W3 (O2); zapasy: Soft-AP → USB0; FT → pełna reasocjacja (zrobione) **albo dongle RTL8811AU z pełnym FT (D29)**; SAE → tylko PSK |
| **RTL8811AU: zakres portu** (SoftMAC: kalibracje IQK/LCK, śledzenie mocy, SME na hoście) | dużo kodu, trudne do sprawdzenia bez sprzętu i analizatora | port 1:1 z rtw88 (dojrzały, mainline), testy kolejności zapisów rejestrów, zrzuty usbmon z PC; etapy WR1–WR3 przed jakąkolwiek funkcją roamingu |
| **Pobór prądu T2U Nano** (802.11ac, 5 GHz; większy niż TX1U) | przekroczenie budżetu boosta/klucza portu, krótszy czas pracy | pomiar na J12 przy TX ciągłym (O9); limit portu i próg baterii §6.6 bez zmian; w razie potrzeby PS w czasie postoju |
| **Flash dla dwóch sterowników** | obraz > 560 KB | D27: tablice do U2, potem dwa obrazy z cechami |
| **RTL8852BU: rozmiar portu rtw89** (MAC AX, H2C, RFK ~4 tys. linii, tablice 150 KB, rdzeń rtw89 ~90 tys. linii C) | najdłuższy tor, obraz osobny, RAM na agregację RX | SME i ścieżka danych wspólne z WR, tablice i firmware w U2, port tylko ścieżki 8852B/USB; jeśli WX2 (RFK) okaże się nieosiągalne — dongle tylko jako opcja eksperymentalna |
| **Czas odczytu ~0,8 MB z U2** przy każdym włożeniu RTL8852BU | wolny start Wi-Fi | sprzętowy HS_SPI (B4) przed WX1; cache niepotrzebny (firmware ładowany do dongla) |
| Budżet flash 612 KB (ACTIVE) / RAM 320 KB | brak miejsca na SAE albo AP | bramki CI od B0, sprzętowe krypto, zasoby w U2, `opt-level = "z"` |
| Luki embassy-nxp (USB0, USB1, IAP, USART polarity, DPD, DC-DC) | dodatkowa praca HAL | `hal_ext` lokalnie; `libpower` (O5) |
| Licencje (O3), licencja bloba | sprzedaż kitu | decyzja przed wydaniem; blob dostarcza użytkownik przez Web Serial |
| Czas PBKDF2 na MCU | wolne pierwsze łączenie | cache PMK w NVS, Hashcrypt |
| LocoNet: rozszerzone sloty DCS240 | F9+ bez pamięci w centrali | IMM teraz, rozszerzone sloty później |

---

## 16. Otwarte decyzje

- **O1 [OTWARTE, użytkownik]:** pojazdy w trybie LocoNet. Lista (dziś z WiThrottle), więcej niż jeden pojazd, przełączanie throttle slotów. Do decyzji obowiązuje minimum z §7.6.
- **O2:** możliwości fmacfw AIC8800 (§15) — **przegląd zrobiony 2026-11-30: [aic8800.md](aic8800.md)**. Do potwierdzenia na PC: tryb MSC TX1U, ramki akcji WNM/RRM do hosta, FT na dwóch AP.
- **O3:** licencja. **Uzupełnienie 2026-11-30 ([aic8800.md](aic8800.md) §6):** źródła sterownika bez SPDX, `MODULE_LICENSE("GPL")` (v2+), ale `debian/copyright` mówi „GPL-2”; ~5,6 KB tablic konfiguracji radia DC/DW jest w kodzie sterownika — trzy warianty decyzji w aic8800.md §6. **RTL8811AU (D28):** rtw88 ma SPDX `GPL-2.0 OR BSD-3-Clause` (także tablice `rtw8821a_table.c`) — port można objąć BSD-3-Clause; firmware `rtw8821a_fw.bin` z `linux-firmware` (licencja redystrybucji Realtek), dostarcza go użytkownik jak blob AIC.
  - Stan: `LICENSE` = GPL-3.0, `Cargo.toml` = Apache-2.0 (niespójne).
  - Port z Linux aic8800 (D16): sprawdzić nagłówki SPDX źródeł. Jeśli GPL-2.0-only, to GPL-3.0 jest z nią niezgodna. Propozycja: własny kod na **GPL-2.0-or-later**, binarka v1b na GPL-2.0.
  - Poprawić pola `license` w `Cargo.toml`. Zależności MIT/Apache wybierać w wersji MIT.
- **O4:** podpis obrazów i secure boot LPC55 (CRA, AN12283) — po W9.
- **O5:** tryby niskiego poboru i skalowanie DC-DC — odtworzenie z UM11126 czy linkowanie `libpower` (licencja).
- **O6:** hosting strony Web Serial (GitHub Pages) i działanie z `file://`.
- **O7:** limit ICHG 960 mA przy 0,9C (D18) — do ponownej oceny po pomiarach temperatury U3 (J2 to dziś 2 A).
- **O8:** domyślny `LONGFRED_PACK_MAH` dla kitu v1b (1100 mAh wg 001 §5, dziś 1200).
- **O9:** budżet prądu portu USB-A dla RTL8811AU (Archer T2U Nano) — pomiar przy TX 5 GHz; czy boost i klucz z 002 §4 wystarczają (§17 p. 7).
- **O11:** pobór prądu Archer TX20U Nano (2T2R, Wi-Fi 6) na porcie USB-A — razem z O9 (§17 p. 7).
- **O10:** domena regulacyjna 5 GHz (lista kanałów i limity mocy z `txpwr_lmt`): kraj z ustawień (Web Serial) czy stała „EU”. Do decyzji przed WR2; domyślnie EU (ETSI).

---

## 17. Wymagania wobec sprzętu (do przeniesienia do 002/006)

1. **ENC_SW → PIO0_28 (pin 66, WAKEUP)** zamiast PIO0_1 (pin 7), D19. Linia przechodzi przez lewy bok obudowy (002 §3.5, akapit „Koszt”).
2. **Zewnętrzny pull-up 100 kΩ do +3V3 na ENC_SW przy U1.** Karta LPC55S6x Rev 2.5 (opis pinów WAKEUP przy tab. 3; to samo w AN13033): pin WAKEUP musi być „pulled HIGH externally” przed DPD, a w DPD piny są w stanie Z (§7.23.4). Filtr R35 1 kΩ / C20 10 nF zostaje. Akapit „Koszt” w 002 §3.5 do usunięcia, PINT bez zmian, pin 7 wolny (od 2026-12-30 zajęty przez `/ENC_PU`, D-022).
3. Rewizja krzemu 1B (errata GPIO.1: szpilka 200 µs na PIO0_28 przy starcie w 0A).
4. `/EPD_BUSY` bez rezystora — firmware włącza wewnętrzny pull-down. Opisy J5 (`Description`/`Wiring`) w `oled.kicad_sch` są nieaktualne.
5. `.kicad_pcb` nie ma jeszcze sieci LocoNet (piny 74/76/77) — zsynchronizować przed bramką 006 §7.
6. R80 (pin 76) może zostać DNP — firmware go nie wymaga (detekcja kabla przez odczyt pinu 74).
7. **Port USB-A a RTL8811AU (D26) i RTL8852BU (D32, Archer TX20U Nano — 2T2R, największy pobór z trzech):** sprawdzić z 002 §4.1, czy boost, klucz i limit OC wytrzymują szczytowy pobór Archer T2U Nano przy TX na 5 GHz (O9). Mechanicznie: T2U Nano jest dłuższy od TX1U — sprawdzić wycięcie w obudowie.
