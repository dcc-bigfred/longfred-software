# LongFred v1a — plan oprogramowania (firmware)

Data: 2026-12-04. Plan dotyczy repozytorium `longfred` (firmware).

**Stan (2026-12-04):** decyzje §2 zatwierdzone przez użytkownika z poprawkami (D39, D49, D50, D52, D54 zmienione). Faza 1 (A1–A7) wdrożona; faza 2 (R, V0–V9) czeka na płytki. 20 egzemplarzy v1a — darmowe próbki dla kolegów, nie sprzedaż.

**Ścieżki w tym pliku:**
- `longfred/…` = `/home/damian/Projects/modelarstwo/dcc-bigfred/longfred/…`
- `longfred-hardware/…` = `/home/damian/Projects/modelarstwo/contexts/longfred/longfred-hardware/…`

**Wejście sprzętowe:**
- `longfred-hardware/context/plans/v1a/`:
  - 001-requirements;
  - 004-schematic — mapa GPIO; część o ekspanderach opisuje jeszcze MCP23017;
  - b2-tca9555;
  - mts_102_mts_103_change;
  - oled;
  - charging;
  - charging-led;
  - power-options;
  - review-10-pre-order §„Firmware”;
  - review-11-pre-order §„Firmware”.
- `longfred-hardware/context/plans/v1b/000-intro.md` i `002-changes.md` (§1, §2) — różnice v1a → v1b.
- Netlista ze schematu `longfred-hardware/boards/longfred-v1a/longfred-v1a.kicad_sch` (KiCad 10.0.8).

**Zasady kodu:** [ARCHITECTURE.md](../../../ARCHITECTURE.md), [CODING-GUIDELINES.md](../../../CODING-GUIDELINES.md), decyzje D1–D37 z [docs/plans/v1b/software.md](../v1b/software.md).

**Przy konflikcie:**
- w sprawach firmware wygrywają decyzje z §2 tego pliku, potem D1–D37;
- w sprawach elektrycznych wygrywa schemat KiCad (netlista), a nie plany `.md`.

**Oznaczenia:**
- **[DO WERYFIKACJI]** — fakt do potwierdzenia w karcie, w kodzie esp-hal albo na płytce;
- **[OTWARTE]** — decyzja użytkownika jeszcze nie zapadła.

---

## 0. Streszczenie

v1a to płytka **ESP32-C6** (goły QFN-40) i ma tę samą rodzinę wejść i zasilania co v1b:
- TCA9555 ×2;
- dźwignia 3-pozycyjna;
- EStop na pinie MCU i na ekspanderze;
- SGM41511 z kontraktem rejestrów;
- J10 SSD1306 128×64 z wyborem SPI/I²C zworkami;
- krzywa 3,35–4,11 V.

Radio jest w czipie. Nie ma LocoNet, USB-A ani zewnętrznego NVS.

Wniosek: v1a to **trzeci wariant crate'u `firmware-esp32c6`** (`variant-longfred-v1a`). Prawie cała logika urządzeń jest już w `longfred-app`, bo powstała dla v1b. Brakuje głównie warstwy ESP:
- SPI2;
- adapter async I²C;
- ADC dla CC;
- wybudzanie;
- kilka parametrów wariantu.

Do tego dwie poprawki bezpieczeństwa wspólne dla ESP:
- OTA sprawdza wariant;
- OLED gaśnie przed snem.

Dzisiejszy wariant `longfred-v1` na płytce v1a działa **źle**:
- GPIO10 czyta jako VBUS, więc stale widzi „ładowanie”;
- rozmawia z TCA9555 rejestrami MCP23017;
- nie programuje ładowarki.

Instrukcja `longfred-hardware/docs/src/user-guide/bateria.md` każe dziś wgrywać `VARIANT=longfred-v1`.

---

## 1. Fakty o v1a (ze źródłami)

### 1.1 Płytka

| Temat | v1a | Źródło |
|---|---|---|
| MCU | **ESP32-C6, goły QFN-40** (LCSC C5364646), U1 | 001 §2, 002-sbom l. 64/78, netlista U1 |
| Flash | **GD25Q64ESIGR, 8 MB** QSPI (U2), 0 Ω na liniach (R23–R28), R29 pull-up HD | 004 §6, 002-sbom l. 79, netlista |
| Kwarc | 40 MHz Y1 + L2 24 nH, C7/C8 15 pF. Strojenie odchyłki [DO WERYFIKACJI] | 004 §6 |
| Wi-Fi | radio w czipie: 2,4 GHz, 802.11ax 20 MHz, BLE. Antena przez u.FL J4 (sieć CLCCL C14/L1/C15/C16/L3). Antena referencyjna **Airgain N2420, 3,3 dBi**. Goły czip = pełne badanie RED, bez dziedziczenia certyfikacji modułu | 001 §7, 002-sbom §6.1, `rf.kicad_sch` |
| Wyświetlacz | Jedna obsada naraz: **J10** ZIF FH34SRJ-30S, szkło ER-OLED0.96-1.3W **SSD1306 128×64**, pompa wewnętrzna z `VIN_LDO`. Fabrycznie **4-wire SPI**, I²C po przełożeniu JP1–JP4. **J9** moduł Waveshare 0,96″ **SSD1315 SPI 128×64**. **J5** 2×5: OLED 0,91″ 128×32 I²C (piny 1–4) albo e-ink SPI | oled.md §1–§5, 001 §4.2–§4.3, netlista J5/J9/J10/JP1–JP4 |
| Linie wyświetlacza | MOSI GPIO18, SCK GPIO19, CS GPIO20 (R44 pull-up), DC GPIO21 (w I²C to SA0 → 0x3C), RST GPIO22 (R45 pull-up), BUSY GPIO23 (tylko J5) | netlista, oled.md §3–§4 |
| Ekspandery | **2× TCA9555PWR**: U5 0x20 (przyciski), U6 0x21 (joystick, dźwignia). Wspólne INT → `/MCP_INTA` GPIO11 (R22 10 k). Stałe pull-upy 100 k, brak RESET | b2-tca9555.md, netlista U5/U6 |
| Enkoder | EC11 (SW15, w planach EC11E15244B2). A GPIO1, B GPIO2, SW GPIO0, każda linia z 100 Ω szeregowo i 10 nF. **Brak zewnętrznych pull-upów.** J7 równolegle. **30 zatrzasków / 15 impulsów → 2 kroki Graya na zatrzask** | 004 §1, review-10 „Co zmienić” #6, netlista R33–R35, C18–C20 |
| Dźwignia | **3 pozycje**, MTS-103 ON-OFF-ON. COM na GND, przód → U6.P16, tył → U6.P15. Oba wysokie = środek = STOP, oba niskie traktujemy jak STOP | mts_102_mts_103_change.md, netlista J8 |
| EStop | SW12 → **U5.P04 i GPIO15** (R42 10 k do +3V3). GPIO15 to pin strappingu JTAG, przy fabrycznych eFuse bez wpływu. Nie budzi z deep sleep | b2-tca9555.md, review-10 „Mapa GPIO”, netlista `/SW_ESTOP` |
| Ładowarka | **SGM41511** U3, I²C 0x6B, nINT → **GPIO10** (`/CHG_INT`, R38 10 k pull-up). PSEL → REGN (500 mA bez firmware), `nCE` na GND, `nPG` NC, `nQON` na TP4. Kontrakt rejestrów jak w v1b §6.7 | charging.md (D1–D8, „Konfiguracja rejestrów”), netlista U3 |
| CC USB-C | Rd 5,1 k (R1/R2), odczep przez 10 k (R40/R41) na **GPIO3 (CC1) i GPIO5 (CC2)**, ADC1 bez dzielnika | charging.md „Zgodność z USB-C”, netlista |
| Pomiar baterii | **R7 442 k / R8 160 k**, C13 100 nF → **GPIO4** (ADC1_CH4). Źródło wybiera **JP7**: `/BAT_CELL` (Li-Po, fabrycznie) albo `/AAA_IN` | netlista `/VBAT_SENSE`, power-options.md „JP7” |
| Krzywa | 0 % = 3,35 V (dropout LDO), 100 % = 4,11 V (VREG 4,112 V). Przy `VBUS_STAT ≠ 0` nie pokazywać procentów | charging.md „D2 … mapa napięcie → procent” |
| Ogniwo | Li-Po 1S z PCM. J2 **Molex PicoBlade 3-pin, 1 A** — stąd ICHG ≤ 960 mA. J12 goldpin DNP. NTC wybiera JP5: RT3 na płytce albo NTC pakietu | charging.md D7, power-options.md P1–P2 |
| Opcja AAA | 3×AAA na J13: Q1 (polaryzacja), U7 TLV75801 (3,86 V), U8 XC61C (odcięcie 3,0 V). **JP6** wybiera źródło przed kołyską, **JP7** źródło pomiaru. Firmware nie widzi pozycji zworek | power-options.md, netlista J13/U7/U8/JP6/JP7 |
| Zasilanie 3,3 V | NCV8177 (U4) z `/VIN_LDO`. Kołyska J3 na gałęzi `/SYS → /VIN_LDO`; ładowanie działa przy wyłączonej kołysce | charging.md, netlista |
| Dioda ładowania | D2 i dwukolorowa D3 sterowane sprzętowo przez STAT/REGN. Firmware nie dotyka | charging-led.md |
| USB | USB-C GCT USB4105, USBLC6 (D1), 22 Ω (R3/R4) → **natywny USB-Serial-JTAG** GPIO13 (D+) / GPIO12 (D−). Brak pinu VBUS: obecność USB z `VBUS_STAT` (REG08) | 004 §3, charging.md, netlista |
| Strapping / serwis | GPIO8 R32 pull-up, GPIO9 `/BOOT` R20 + TP3, EN R19/C11/SW17, UART0 GPIO16/17 na TP1/TP2 | 004 §3, netlista |
| Wybudzanie | **GPIO0** (`/ENC_SW_MCU`, pin LP). Z deep sleep budzą tylko GPIO0–7 | review-10 „Mapa GPIO”, 001 §4.2 |
| Stan produkcji | przegląd przed zamówieniem 2026-11-17 (review-12), lista zamówienia JLCPCB 2026-10-19. **Czy płytki są zamówione i ile ich jest — [DO WERYFIKACJI]** | jlcpcb-order.md, review-12 |

### 1.2 Mapa GPIO v1a (z netlisty)

| GPIO (pin U1) | Sieć | Funkcja w v1a | Dziś w `longfred-v1` |
|---|---|---|---|
| 0 (6) | `/ENC_SW_MCU` | przycisk enkodera, wybudzanie ext1 (niski) | zgodne |
| 1 (7) / 2 (8) | enkoder A / B | kwadratura, wewnętrzny pull-up | zgodne, `DETENT_STEPS = 4` (ma być 2) |
| 3 (9) / 5 (11) | `/CC1_ADC` / `/CC2_ADC` | ADC1_CH3 / CH5, detekcja Rp | brak |
| 4 (10) | `/VBAT_ADC` | ADC1_CH4, dzielnik ×3,7625 | zgodne, współczynnik 1,7 |
| 6 (12) / 7 (13) | `/I2C_SDA` / `/I2C_SCL` | U3 0x6B, U5 0x20, U6 0x21, OLED 0x3C (tylko w I²C) | zgodne |
| 8 (14) / 9 (15) | strapping | — | — |
| 10 (16) | `/CHG_INT` | nINT SGM41511, aktywny niski | **czytany jako VBUS z pull-down: błąd** |
| 11 (17) | `/MCP_INTA` | INT obu TCA9555 | nieużywany |
| 12 (18) / 13 (19) | USB D− / D+ | USB-Serial-JTAG | zgodne |
| 15 (27) | `/SW_ESTOP` | EStop bezpośrednio | **brak** |
| 16 (29) / 17 (30) | `/U0TXD` / `/U0RXD` | konsola serwisowa | `print-auto` |
| 18–23 (31–36) | `EPD_MOSI/SCK/CS/DC/RST/BUSY` | SPI wyświetlacza (J10, J9, J5) | stałe zdefiniowane, bez sterownika |

### 1.3 Ekspandery (identyczne z v1b)

Mapa U5/U6 jest **bit w bit taka sama jak w v1b**: te same arkusze `mcp-buttons.kicad_sch` / `mcp-ui.kicad_sch`, 002 §1. Dziś leży w `longfred/crates/firmware-lpc55/src/board/inputs.rs` (`MAP`, 21 wpisów):

| Układ | Port 0 | Port 1 |
|---|---|---|
| U5 0x20 | P00 F7, P01 F8, P02 Shift1, P03 Shift2, P04 EStop, P05 Menu, P06 Back (→ `ButtonId::Stop`), P07 NC | P10–P16 F0–F6, P17 NC |
| U6 0x21 | NC | P10 góra, P11 dół, P12 lewo, P13 prawo, P14 OK, P15 `DIR_REV`, P16 `DIR_FWD`, P17 NC |

Kierunki joysticka sprawdzić na egzemplarzu (review-10 #10) [DO WERYFIKACJI].

### 1.4 Porównanie wariantów

| Temat | `longfred-v1` (firmware dziś) | `markwtech-v1-1` | **v1a** | v1b |
|---|---|---|---|---|
| Płytka | stara `longfred-v1`, w hardware usunięta w commicie 865adfe (2026-10-12) — czy istnieją egzemplarze [DO WERYFIKACJI] | moduł TinyC6 + okablowanie | `boards/longfred-v1a` | `boards/longfred-v1b` |
| Czip | ESP32-C6 QFN-40 | ESP32-C6 (moduł TinyC6) | **ESP32-C6 QFN-40** | LPC55S69 |
| Wi-Fi | w czipie, u.FL | w czipie (TinyC6, u.FL) | **w czipie, u.FL + N2420 3,3 dBi** | dongle USB (AIC8800 / RTL8811AU / RTL8852BU) |
| Wyświetlacz | SSD1306 0,91″ 128×32 I²C | SSD1309 2,42″ 128×64 I²C | **J10 128×64 SPI (fabrycznie) / I²C; J9 SSD1315 SPI** | J10 jak v1a + Waveshare na J5 |
| Ekspandery | MCP23017 ×2, odpytywanie | brak (klawiatura na GPIO) | **TCA9555 ×2, INT GPIO11** | TCA9555 ×2, INT PIO1_28 |
| Enkoder | GPIO1/2/0, 4 kroki | KY-040 GPIO1/11/0, 4 kroki | **GPIO1/2/0, 2 kroki** | PIO1_7/PIO0_17/PIO0_28; liczba kroków [DO WERYFIKACJI] |
| Dźwignia | 2 pozycje (GPA5) | brak | **3 pozycje (P16/P15)** | 3 pozycje |
| EStop | MCP GPB4 | przycisk Stop na GPIO | **GPIO15 + U5.P04** | PIO1_4 + U5.P04 |
| Ładowarka | brak sterowania; GPIO10 = VBUS | ładowarka liniowa TinyC6, VBUS GPIO10 | **SGM41511, kontrakt, nINT GPIO10** | SGM41511, kontrakt |
| Bateria | GPIO4, ×1,7 (empirycznie), 3,2–4,2 V | GPIO4, ×1,7, 3,2–4,2 V | **GPIO4, 442 k/160 k, 3,35–4,11 V, opcja AAA** | ADC0_3, ×3,7625, 3,35–4,11 V |
| USB | USB-Serial-JTAG | USB-Serial-JTAG | **USB-Serial-JTAG + CC1/CC2 na ADC** | USB0 FS (CDC, ROM ISP) + USB1 HS host |
| Wybudzanie | GPIO0 ext1 | GPIO0 ext1 | **GPIO0 ext1** (bez zewnętrznego pull-upu) | PIO0_28, DPD = reset |
| Flash / OTA | 8 MB, `partitions.csv`, HTTP OTA | 8 MB [DO WERYFIKACJI], to samo | **8 MB GD25Q64E, to samo** | 640 KB wewn. + U2, embassy-boot |
| LocoNet | — | — | — | tak |

### 1.5 Niezgodności znalezione przy przeglądzie

1. **GPIO10.** `power::battery::task` w `firmware-esp32c6/src/bin/main.rs` dostaje na sztywno `peripherals.GPIO10` jako VBUS z pull-down. Na v1a to otwarty dren nINT z pull-upem 10 k, więc w spoczynku stan jest wysoki:
   - firmware stale widzi „ładowanie”;
   - `report_sample` nigdy nie usypia pilota przy niskiej baterii.
2. **Ekspandery.** `input/expander.rs` zapisuje rejestry MCP23017 0x00 i 0x0C i czyta od 0x12. Na TCA9555 0x0C i 0x12 nie istnieją, więc zachowanie jest nieokreślone (review-10 #1).
3. **OTA bez wariantu.** `validate_esp32c6_app_image` (`proto/src/image.rs`) sprawdza tylko magic i ID czipu. Obraz v1 przejdzie na v1a i odwrotnie. Wszystkie warianty mają w `esp_app_desc!()` ten sam `project_name` (nazwa pakietu).
4. **Parametry panelu.** `ssd13xx::init_sequence` (`ui/src/panel.rs`) wysyła `D9 21`, `81 5F` (bajt w bajt jak crate `ssd1306`, E7d). oled.md §5 wymaga dla pompy wewnętrznej `D9 F1`, `81 CF`. To dotyczy też v1b (§6.5 planu v1b pisze o `81 CF`, `D9 F1`).
5. **Sen przy zapalonym ekranie.** `power/sleep.rs` (ESP) usypia przy zapalonym panelu: nie wysyła `AE` przed `sleep_deep`. Na v1a pompa J10 bierze prąd z `VIN_LDO`.
6. **Pull-up wybudzania.** esp-hal 1.1.1 `Ext1WakeupSource::apply` (C6) nie włącza pull-upu RTC, tylko hold pada. GPIO0 na v1a nie ma zewnętrznego pull-upu [DO WERYFIKACJI: czy pull-up z `InputConfig` przeżywa przejście na funkcję RTC].
7. **Nieaktualne odwołania w dokumentacji v1.** `docs/hardware/longfred-v1.md` i `longfred_v1.rs` odsyłają do `longfred-hardware/longfred-v1/` i `plans/004-schematic.md`, a tych ścieżek już nie ma.
8. **Rozjazd z instrukcją.** `longfred-hardware/docs/src/user-guide/bateria.md` (§„Jak ustawić LONGFRED_PACK_MAH”) mówi `make flash VARIANT=longfred-v1`. To drugie repo — do poprawy przez użytkownika.
9. **Kalibracja baterii.** `report_sample` liczy `suggested_factor` dla 4200 mV. Na v1a ogniwo kończy ładowanie przy 4112 mV.

---

## 2. Rejestr decyzji (zatwierdzone 2026-12-04)

Zasada nadrzędna (użytkownik, O-A8): **zero duplikacji kodu między wariantami.** Kod warunkowy zależy od **cech zdolności** (Cargo features `expander-tca9555`, `display-autodetect`, `estop-pin`, `keypad-matrix`, `gpio-buttons`, `power-lipo`, `power-vbus-pin`, `power-aaa`, `wifi-tx-limit`), nigdy od nazwy wariantu. Cecha wariantu (`variant-…`) tylko włącza cechy zdolności w `Cargo.toml` i występuje wyłącznie w `board/variants/` (`scripts/check-variant-cfgs.sh`).

| # | Temat | Decyzja (propozycja) |
|---|---|---|
| D38 | Gdzie v1a | **Nowy wariant `variant-longfred-v1a` w `firmware-esp32c6`**: id `longfred-v1a`, bin `longfred`, `make … VARIANT=longfred-v1a`. Nie nowy crate: czip, HAL, Wi-Fi, NVS, OTA i partycje są wspólne z v1 / markwtech |
| D39 | Wariant `longfred-v1` | **Usunięty** (O-A1: fizycznie istnieją tylko płytki v1a). Razem z nim zniknął martwy kod: sterownik MCP23017 (`input/expander.rs`), mapa w `config/board.rs`, `longfred_v1.rs`, `longfred_family.rs`, `docs/hardware/longfred-v1.md` |
| D40 | Mapa TCA9555 | **Jedna mapa rodziny LongFred w `app`** (`app::board::surfaces::LONGFRED_TCA9555`, obok `LongFredSurface`), używana przez v1a i v1b. Wyjątek od §3.1 p. 4 v1b („mapy zostają w wariantach”): v1a i v1b mają te same arkusze schematu. v1b importuje ją z `app` |
| D41 | I²C na ESP | Magistrala **zostaje blokująca** (`input/i2c_bus.rs`, `SoftwareTimeout` 50 ms). Sterowniki async z `app` (TCA9555, SGM41511, panel I²C) dostają ją przez adapter `app::hal::BlockingI2c` (`embedded_hal_async::i2c::I2c` nad blokującym `I2cDevice`). Przejście całego ESP na async I²C — osobno (O-A9). TCA9555 czytane po INT na GPIO11 (zbocze opadające) + odpytywanie co 50 ms (jak v1b) |
| D42 | Wyświetlacz v1a | **Autodetekcja I²C/SPI** jak v1b (oled.md §5), stała geometria **`LAYOUT_128X64`**. Sonda (`probe_i2c`: impuls RST + zapis do 0x3C) i transporty `I2cPanel<I>`, `SpiPanel<S, CS, DC>`, `AutoPanel` są w `app::ui::panel`, generyczne nad embedded-hal. Części zależne od czipu zostają w crate'ach czipów: na LPC55 IOCON i FC3 (z adapterami embedded-hal `board/eh.rs`), na ESP SPI2 (cecha `display-autodetect`). **SPI2 wchodzi do ESP tylko w v1a** — doprecyzowanie D17. J5 (OLED 0,91″, e-ink) poza zakresem, jak w v1b §2 |
| D43 | Inicjalizacja panelu | Nowy parametr `PanelProfile` w `Ssd13xx::new`: `Classic` (dzisiejsze bajty, markwtech bez zmian) i `InternalPump` (`81 CF`, `D9 F1` — oled.md §5) dla v1a i v1b. Ostatecznie na płytce (O-A5) |
| D44 | Ładowarka | Kontrakt **`app::power::charger` bez zmian** (WD_RST pierwszy, ICHG ≤ 960 mA — tu z powodu PicoBlade 1 A, VREG 4,112 V, WATCHDOG off, TREG 80 °C, IINDPM z CC ≤ 1,5 A). `LONGFRED_PACK_MAH` / `LONGFRED_CHARGE_C` build-time (D18). CC z GPIO3/GPIO5. `/CHG_INT` (GPIO10) nieużywany — status odpytywany co 1 s jak w v1b; przerwanie później. `INPUT_LIMIT_MA` i `on_cc_sample` w `app::power::charger` (v1a i v1b); `charger::run` czyta limit sam |
| D45 | Bateria | Krzywa **3350/4110 mV** wspólna z v1b: `BatteryCurve::LIPO_V1B` → `LIPO_VREG_4V112` (bez aliasu). Krzywą i flagę „USB” daje **źródło zasilania** `app::power::source::PowerSource` (`ChargerLipo`: krzywa 4,112 V + `charger::usb_present()`; `AaaCells`; na ESP `VbusPinLipo` dla TinyC6). Domyślny współczynnik **1,7** (ten sam dzielnik i ADC co TinyC6) z kalibracją przy bring-upie; `suggested_factor` liczony do `curve.full_mv` |
| D46 | Deskryptor | Nowe pole `VariantDescriptor::encoder_detent_steps: i8` (`HALF_CYCLE_STEPS` = 2 dla v1a; `DETENT_STEPS` = 4 dla markwtech i v1b, v1b [DO WERYFIKACJI], O-A10). `QuadratureDecoder::new` dostaje liczbę kroków. Krzywej i ładowarki nie ma w deskryptorze: wynikają ze źródła zasilania wybieranego przy buildzie (D52) |
| D47 | EStop | **GPIO15 OR U5.P04**: pierwsze źródło wyzwala `ButtonId::EStop`. Na GPIO15 stan niski musi trwać 10 ms (002 §5.6). Wspólne ciało zadania w `app::input::buttons::debounced` (generyczne nad `Wait + InputPin`). v1b (EStop i przycisk enkodera) przechodzi na nie przez adapter `EhInput` |
| D48 | Uśpienie | **Deep sleep ESP**, ext1 GPIO0 niski, z jawnym `rtcio_pullup(true)` przed `sleep_deep`. Przed snem **OLED off** (`AE`, potem 100 ms; oled.md §5) — wspólne dla wszystkich wariantów, przez `DISPLAY_ON` i potwierdzenie z `app::ui::render` (`ui::PANEL_OFF`, limit 500 ms). Flash U2 bez deep power-down (ROM ESP musi go czytać po wybudzeniu) |
| D49 | Tożsamość obrazu ESP | **Odrzucone** (użytkownik: „nie trzeba”). OTA nie sprawdza wariantu; po usunięciu `longfred-v1` jedyne obrazy ESP to v1a (Li-Po / AAA) i markwtech |
| D50 | Moc Wi-Fi | Cecha **`wifi-tx-limit`, domyślnie wyłączona** (`make … WIFI_TX_LIMIT=1`). Wartość to stała wariantu `WIFI_MAX_TX_POWER` (jednostki 0,25 dBm, `WifiController::set_max_tx_power` po `set_config`): v1a 64 = 16 dBm (EIRP z anteną 3,3 dBi ≤ 20 dBm, [DO WERYFIKACJI z badaniem RED]); markwtech 80 = 20 dBm (bez zmiany). Kod kraju bez zmian (domyślny esp-radio) |
| D51 | Provisioning | Droga ESP bez zmian: Soft-AP WPA2 + QR (D23), HTTP, kreator na urządzeniu, akord Shift1 + Back 8 s (`LongFredSurface`). Do `GET/PUT /api/v1/settings` i `index.html` dochodzi płaskie pole `display_rotate_180` (J9 bywa obrócony; działa po restarcie). Płaskie, nie zagnieżdżone: o 0,6 KiB mniej flash w obrazach v1b. Web Serial przez USB-Serial-JTAG — nie (O-A7) |
| D52 | Zasilanie AAA | **Wybór przy buildzie** (O-A3): cecha `power-aaa` (`make … POWER=aaa`, obraz `longfred-v1a-aaa`), bez NVS, menu i HTTP. `power-aaa` zastępuje źródło płytki (`power-lipo` z cechy wariantu — Cargo nie umie cechy wyłączyć). Obraz Li-Po nie zawiera kodu AAA; obraz AAA nie zawiera sterownika ładowarki ani pomiaru CC (przy JP6 na AAA ładowarka nie jest zasilana z ogniw — sterownik zgłaszałby błędy I²C co sekundę). Krzywa `AAA3` (pusta 3550 mV, pełna 4200 mV) [DO WERYFIKACJI pomiarem]; `charging` zawsze `false`. Domyślny obraz: Li-Po; CI i wydanie budują oba |
| D53 | Build / CI / wydanie | Obrazy ESP: `longfred-v1a`, `longfred-v1a-aaa`, `markwtech-v1-1` (Makefile `IMAGES`, `check-esp32c6-size.sh`, macierze `ci.yml`, pętla `release.yml`; clippy dodatkowo `longfred-v1a` + `wifi-tx-limit`). Nazwa obrazu = wariant + `-aaa` przy `POWER=aaa`. Artefakty `longfred-<obraz>-esp32c6.{elf,bin,app.bin}`. Ten sam `partitions.csv` |
| D54 | Wariant domyślny | **`longfred-v1a`** (`default` w `Cargo.toml`, `VARIANT ?=` w Makefile) — od razu, bo `longfred-v1` nie istnieje |

---

## 3. Gdzie żyje v1a i co bierze z v1b

### 3.1 Crate

```
crates/firmware-esp32c6/src/board/variants/
├── mod.rs              + cfg variant-longfred-v1a (wykluczanie trzech wariantów), re-eksport pinów, ACTIVE, surface, spawn_*
├── longfred_family.rs  bez zmian (v1)
├── longfred_v1.rs      bez zmian (v1)
├── longfred_v1a.rs     NOWY: piny, deskryptor V1A, spawn_inputs / spawn_display / spawn_power, stałe Wi-Fi (D50)
└── markwtech/          bez zmian
```

Uzasadnienie:
- ten sam toolchain (`riscv32imac`, esp-hal 1.1, esp-radio, esp-rtos);
- ta sama ścieżka NVS (partycja `nvs`), OTA (`ota_0` / `ota_1`) i provisioning (`net/provisioning`);
- różnice to piny i trzy sterowniki, które i tak są w `app`.

Nowy crate czipu podwoiłby `main.rs`, `net/wifi.rs` i OTA bez żadnego zysku.

### 3.2 Kod z v1b, który v1a bierze z `app`

| Element | Gdzie dziś | W v1a | Zmiana |
|---|---|---|---|
| `input::tca9555` (`ExpanderInputs`, `run`, debounce, dźwignia 3-pozycyjna, rekonfiguracja co 1 s, `DISTURBANCE` po błędzie) | `app` | bez zmian, przez adapter D41 | — |
| Mapa U5/U6 (`MAP`) | `firmware-lpc55/src/board/inputs.rs` | wspólna (D40) | przeniesienie, v1b importuje |
| `LongFredSurface`, akord, `InputEvent::DirectionNeutral`, `lever_neutral` (D25) | `app`, `ui` | bez zmian | — |
| `domain::disturbance` (100 ms po błędzie I²C) | `app` | bez zmian | — |
| `power::charger` (kontrakt, `CHARGER`, `cc_advert`, `iindpm_for`, `run`) | `app` | bez zmian | `INPUT_LIMIT_MA` do `app` (D44) |
| `BatteryCurve`, `report_sample` | `app::power::state` | krzywa 3350/4110 | nazwa, `suggested_factor` (D45) |
| `ui::panel::{PanelBus, Ssd13xx}`, `render::run` (ponowna inicjalizacja co 60 s) | `app` | bez zmian | `PanelProfile` (D43) |
| Detekcja I²C/SPI, `I2cPanel`, `SpiPanel` | `firmware-lpc55/src/board/display.rs` | wersje generyczne (D42) | przeniesienie; v1b zostawia tylko trik IOCON FC3 |
| EStop stabilny 10 ms (`controls::button_loop`) | `firmware-lpc55/src/board/controls.rs` | generyczny (D47) | przeniesienie |
| `QuadratureDecoder` | `app::input::quadrature` | 2 kroki | parametr (D46) |
| Persist v6 (`TAG_DISPLAY`, `TAG_AP_PSK`), Soft-AP z QR | `proto`, `app` | bez zmian | + `TAG_POWER` przy D52 |
| `wifi_gate`, `usb_port`, `link`, `loconet`, `usbcfg`, `overlay`, `ota` (LPC), `storage::{ab, spi_nor}` | `app` | **nie dotyczy** | — |

---

## 4. Zmiany per crate i plik

> **Uwaga (2026-12-04, po wdrożeniu fazy 1):** §4 to projekt sprzed decyzji użytkownika. Gdzie §4 różni się od §2, obowiązuje §2 i stan w §5 (A1–A7). Najważniejsze różnice: bez `project_name` / `WrongVariant` / `firmware.variant` (D49), bez `TAG_POWER` i ustawienia źródła zasilania (D52 — cecha `power-aaa`), bez pól `battery_curve` / `has_charger` w deskryptorze (D46 — `PowerSource`), bez wariantu `longfred-v1` (D39), płaskie `display_rotate_180` zamiast `display.rotate_180` (D51), adapter nazywa się `app::hal::BlockingI2c`, `charger::run(i2c, pack_mah, charge_c)` bez domknięcia, potwierdzenie wygaszenia panelu czeka ≤ 500 ms.

### 4.1 `longfred-app` (`crates/app`)

| Plik | Zmiana |
|---|---|
| `src/board/descriptor.rs` | pola `battery_curve`, `has_charger`, `encoder_detent_steps` (D46). Pola v1b z §6.5 (`has_loconet`, `wifi`) poza tym planem |
| `src/board/platform.rs` | `UNREGISTERED` uzupełniony (krzywa 3,2–4,2 V, `has_charger = false`, 4 kroki) |
| `src/board/surfaces.rs` | `pub static LONGFRED_TCA9555: [PinMap; 21]` + `pub const LONGFRED_EXPANDERS: [u8; 2] = [0x20, 0x21]` (D40) |
| `src/input/quadrature.rs` | `QuadratureDecoder::new(a, b, detent_steps)`; `DETENT_STEPS` zostaje jako domyślne 4 |
| `src/input/buttons.rs` (nowy) | `debounced(pin, ButtonId, stable)` nad `embedded_hal_async::digital::Wait` + `embedded_hal::digital::InputPin` (D47) |
| `src/ui/panel.rs` | `PanelProfile`; `detect(i2c, cs, dc, sck_gpio, rst) -> DetectedBus { I2c, Spi }` (kolejność z oled.md §5, testowalna na hoście); generyczne `I2cPanel<I>` (porcje 32 B, bajt sterujący 0x00/0x40) i `SpiPanel<S: SpiBus, CS, DC>` (porcje 128 B + `yield_now`) |
| `src/ui/render.rs` | potwierdzenie wygaszenia (`DISPLAY_OFF_DONE: Signal`) po `set_display_on(false)` — dla D48 |
| `src/power/state.rs` | `LIPO_VREG_4V112` (alias `LIPO_V1B`), `AAA3` (D52); `suggested_factor = curve.full_mv / raw`; `wait_for_sleep` wygasza panel i czeka ≤ 200 ms na potwierdzenie |
| `src/power/charger.rs` | `pub static INPUT_LIMIT_MA: AtomicU16` (z `firmware-lpc55/src/board/power.rs`); bez zmian kontraktu |
| `src/net/provisioning/http.rs`, `index.html` | `display.rotate_180`, `firmware.variant`, przy D52 `power.source` |

### 4.2 `longfred-ui` (`crates/ui`)

| Plik | Zmiana |
|---|---|
| `src/panel.rs` | `init_sequence(height, rotate_180, profile)`: `Classic` bajt w bajt jak dziś (test `init_matches_ssd1306_crate` zostaje), `InternalPump` = `81 CF`, `D9 F1` |
| `tests/router.rs` | bez zmian: `LAYOUT_128X64` + profil `LONGFRED` jest już testowany (E4) |
| i18n | przy D52: `menu_power_source`, `power_lipo`, `power_aaa` (EN/PL/DE) |

### 4.3 `longfred-proto` (`crates/proto`)

| Plik | Zmiana |
|---|---|
| `src/image.rs` | `esp_app_desc_project_name(prefix)`: nagłówek 24 B + nagłówek segmentu 8 B, magic `0xABCD5432`, `project_name` pod +0x30 (32 B) [DO WERYFIKACJI offsetu z `EspAppDesc`]. `validate_esp32c6_app_image(prefix, len, slot, expected_variant)` + `ImageError::WrongVariant` |
| `src/network/provisioning.rs` | `FirmwareView { version, variant }`; `DisplayView { rotate_180 }` w `SettingsGet` / `SettingsPut` |
| `src/persist.rs` | przy D52: `TAG_POWER = 15` (TLV, `0 = lipo`, `1 = aaa3`); nieznana wartość → `lipo` |

### 4.4 `firmware-esp32c6`

**Cargo.toml:** `variant-longfred-v1a = ["print-auto"]`. `default` bez zmian (D54).

**`board/variants/mod.rs`:**
- `compile_error!`: dokładnie jeden z `variant-longfred-v1`, `variant-longfred-v1a`, `variant-markwtech`;
- re-eksport pinów z `longfred_v1a`, `ACTIVE = longfred_v1a::V1A`, `surface()` = `LongFredSurface::new(&V1A)`;
- `spawn_inputs` / `spawn_display` / `spawn_power` z gałęzią v1a.

**`board/variants/longfred_v1a.rs` (nowy):**

| Stała | Wartość |
|---|---|
| `I2C_SDA` / `I2C_SCL` | 6 / 7 |
| `ENCODER_A` / `ENCODER_B` / `ENCODER_BUTTON` = `WAKE_PIN` | 1 / 2 / 0 |
| `BATTERY_ADC` / `CC1_ADC` / `CC2_ADC` | 4 / 3 / 5 |
| `CHG_INT` / `EXP_INT` / `ESTOP` | 10 / 11 / 15 |
| `EPD_MOSI` / `SCK` / `CS` / `DC` / `RST` | 18 / 19 / 20 / 21 / 22 (`BUSY` 23 nieużywany, wejście z pull-down) |
| `BATTERY_CONVERSION_FACTOR` | 1,7 [DO WERYFIKACJI, V4] |
| `WIFI_COUNTRY`, `WIFI_MAX_TX_POWER` | D50 |

Deskryptor:

```rust
pub const V1A: VariantDescriptor = VariantDescriptor {
    id: "longfred-v1a", name: "LongFred v1a", mcu: "esp32c6",
    display: Some(LAYOUT_128X64),
    has_expanders: true, has_encoder: true, has_keypad: false, has_pot: false,
    auto_pair_when_unconfigured: false,
    battery_curve: BatteryCurve::LIPO_VREG_4V112, has_charger: true, encoder_detent_steps: 2,
};
```

**Zadania (`#[embassy_executor::task]` z typami konkretnymi, ciała w `app`):**

| Zadanie | Ciało | Wejście |
|---|---|---|
| `expanders` | `app::input::tca9555::run(BlockingI2cAsync(dev), LONGFRED_EXPANDERS, &LONGFRED_TCA9555, int_low)` | GPIO11 `Input` z pull-up off (R22), `wait_for_low` |
| `estop` | `app::input::buttons::debounced(GPIO15, EStop, 10 ms)` | `Input`, pull-up wyłączony (R42) |
| `encoder`, `encoder-btn` | dzisiejsze `input/encoder.rs` z liczbą kroków z deskryptora | GPIO1/2/0 |
| `display` | `detect` → `I2cPanel` (wspólna magistrala) albo `SpiPanel` (SPI2, mode 0, **8 MHz**, CS/DC jako GPIO) → `render::run(Ssd13xx::new(…, rotate, InternalPump))` | `rotate_180` z `boot.record.display` |
| `power` | ADC1: VBAT (GPIO4), CC1 i CC2 (GPIO3/5, 11 dB) — CC co 1 s → `INPUT_LIMIT_MA`, VBAT co 10 s → `report_sample(raw, factor, V1A.battery_curve, CHARGER.charging)` | ADC1 jedna instancja, trzy kanały |
| `charger` | `app::power::charger::run(BlockingI2cAsync(dev), PACK_MAH, CHARGE_C, || INPUT_LIMIT_MA.load())` | — |

**Pozostałe pliki:**

| Plik | Zmiana |
|---|---|
| `input/i2c_bus.rs` | `init` zwraca więcej uchwytów (OLED, ekspandery, ładowarka) albo funkcję `device()`. `BlockingI2cAsync<T>` (D41) |
| `input/encoder.rs` | `QuadratureDecoder::new(…, variant().encoder_detent_steps)` |
| `ui/display.rs` | ESP-owe `I2cPanel` zastąpione `app::ui::panel::I2cPanel` (v1 / markwtech bez zmiany bajtów). Nowa część SPI2 tylko pod v1a, przez `spawn_display` w wariancie. GPIO19 jako wyjście 0 na czas detekcji, potem przekazany SPI2 [DO WERYFIKACJI: API esp-hal 1.1 przy zmianie właściciela pinu] |
| `power/battery.rs` | `task` przyjmuje `PowerPins` wariantu: v1 i markwtech = VBAT + VBUS GPIO10 jak dziś; v1a = VBAT + CC1 + CC2. Krzywa z deskryptora zamiast `LIPO_3V2_4V2` |
| `power/charger.rs` (nowy, tylko v1a) | opakowanie zadania |
| `power/sleep.rs` | `wake_gpio.rtcio_pullup(true)` przed `Ext1WakeupSource`; wygaszenie panelu robi `wait_for_sleep` (D48) |
| `bin/main.rs` | `esp_app_desc!(env!("CARGO_PKG_VERSION"), board::variants::ACTIVE.id, …)` (D49). Wywołania `power::battery::task` i `ui::display::task` przez `board::spawn_power` / `board::spawn_display` — bez `GPIO10` na sztywno w `main` |
| `net/provisioning/ota.rs` | `validate_esp32c6_app_image(…, board::active().id)` |
| `net/wifi.rs` | po `WifiController::new`: `set_country_info`, `set_max_tx_power`, gdy wariant ma te stałe (D50) |
| `config/board.rs` | bez zmian (mapa MCP v1); komentarz, że dotyczy tylko v1 |
| `build.rs` | bez zmian (`LONGFRED_BATTERY_FACTOR`, `PACK_MAH`, `CHARGE_C` już są) |

### 4.5 `firmware-lpc55` (konsekwencje wspólnego kodu)

| Plik | Zmiana |
|---|---|
| `board/variants/longfred_v1b.rs` | nowe pola deskryptora (`LIPO_VREG_4V112`, `has_charger = true`, kroki 4 [DO WERYFIKACJI]) |
| `board/inputs.rs` | `MAP` → `longfred_app::board::surfaces::LONGFRED_TCA9555` |
| `board/display.rs` | zostaje: trik IOCON (`PIO0_0` → `PIO0_6`), `SpiPanel` nad FC3 przez `embedded_hal::spi::SpiBus`, detekcja z `app`, `PanelProfile::InternalPump` |
| `board/controls.rs` | EStop i przycisk enkodera przez `app::input::buttons::debounced` |
| `board/power.rs` | `INPUT_LIMIT_MA` z `app` |

Bramka: `make clippy-v1b size-v1b` zielone dla trzech obrazów; zmiana rozmiaru ±1 KiB.

### 4.6 Skrypty, Makefile, CI, wydanie

| Plik | Zmiana |
|---|---|
| `Makefile` | `VARIANTS := longfred-v1 longfred-v1a markwtech-v1-1`, cel `build-longfred-v1a`, `flash-longfred-v1a`, `help`, `.PHONY` |
| `scripts/check-esp32c6-size.sh` | domyślne `VARIANTS` + `longfred-v1a` |
| `scripts/check-variant-cfgs.sh` | bez zmian (sprawdza ogólnie). Kontrola: `variant-longfred-v1a` tylko w `board/variants/` |
| `.github/workflows/ci.yml` | macierz `clippy` i `build`: `{variant: longfred-v1a, features: variant-longfred-v1a}`. `size-check` z artefaktem v1a |
| `.github/workflows/release.yml` | pętla `for variant in longfred-v1 longfred-v1a markwtech-v1-1` |

### 4.7 Flash, partycje, OTA

| Pozycja | v1a |
|---|---|
| Flash | 8 MB (GD25Q64E). `--flash-size 8mb` jak dziś |
| Partycje | `partitions.csv` bez zmian: `nvs` 16 KiB @0x9000, `otadata`, `phy_init`, `ota_0` / `ota_1` po **0x3C0000 (3,75 MiB)** |
| Pierwsze wgranie | `make flash VARIANT=longfred-v1a` (espflash, USB-Serial-JTAG). Awaryjnie TP3 (`/BOOT`, GPIO9) do GND przy resecie |
| OTA | HTTP `POST /api/v1/firmware` (STA i Soft-AP), `mark_running_slot_valid`; **od D49 tylko obraz `longfred-v1a`** |
| Narzędzie `wireless-programmer` (osobne repo) | musi przekazywać właściwy plik wariantu — poza tym repo (§7, O-A7) |

### 4.8 Budżet rozmiaru

| | Dziś `longfred-v1` (E7) | Szacunek v1a | Bramka |
|---|---|---|---|
| Flash (aplikacja) | 1,01 MiB | **+15–25 KiB**: sterownik SPI2 esp-hal 5–8; detekcja i `SpiPanel` 3; ładowarka 4; TCA9555 3; CC i EStop 2 | slot OTA 3,75 MiB (≈ 28 % zajęte) |
| RAM statyczny | 309 KB (70 % z 452 KB) | **+3–6 KiB** (areny zadań `charger`, `estop`, `power`; framebuffer 1 KiB jak w markwtech) | linker + propozycja miękkiej bramki ≤ 80 % w `check-esp32c6-size.sh` |

### 4.9 Dokumentacja

| Plik | Zmiana |
|---|---|
| `README.md` | wiersz `variant-longfred-v1a` w tabeli wariantów; `make build VARIANT=longfred-v1a`; uwaga o `PACK_MAH` / `CHARGE_C` dla v1a |
| `ARCHITECTURE.md` | §1.6 (trzy warianty ESP), §10 tabela (v1a: J10/J9 128×64 SPI/I²C, TCA9555, SGM41511), §11 (CI) |
| `docs/hardware/longfred-v1a.md` (nowy) | mapa GPIO, mapa TCA9555, zworki JP1–JP4 / JP5–JP7, autodetekcja, ładowarka i `PACK_MAH`, pierwsze wgranie, lista bring-upu (§5) |
| `docs/hardware/longfred-v1.md` | stara płytka `longfred-v1` (usunięta z hardware 2026-10-12); poprawione ścieżki; „na v1a nie wgrywać” |
| `docs/provisioning.md` | v1a: Soft-AP + QR + HTTP; `display.rotate_180`; OTA odrzuca inny wariant |
| `docs/plans/v1b/software.md` | D17 (SPI w ESP v1a), §3.1 p. 4 (D40), §6.5 (`PanelProfile`) — odsyłacze do tego planu |
| `longfred-hardware/docs/src/user-guide/bateria.md` | **drugie repo:** `VARIANT=longfred-v1` → `longfred-v1a` (do zrobienia przez użytkownika) |

---

## 5. Etapy

Każdy etap kończy się:
- zielonym `make lint test`;
- `make build-all` (trzy warianty ESP);
- `make clippy-v1b size-v1b`.

Legenda: `[x]` zrobione, `[~]` w toku, `[ ]` do zrobienia.

### Faza 1 — host, bez płytki

#### A0. Decyzje

- [x] Użytkownik zatwierdził D38–D54 z poprawkami (2026-12-04) i odpowiedział na O-A1, O-A3, O-A8, O-A11.

#### A1. Deskryptor i parametry wariantu (D46) — zrobione

- [x] `VariantDescriptor::encoder_detent_steps`; uzupełnione `UNREGISTERED`, markwtech, v1b (4) i v1a (2).
- [x] `QuadratureDecoder::new(a, b, steps)`; test `half_cycle_detents`, testy 4 kroków bez zmian.
- [x] `BatteryCurve::LIPO_VREG_4V112`, `AAA3`; `suggested_factor` do `curve.full_mv`.

#### A2. Wspólne sterowniki rodziny LongFred w `app` (D40, D42, D43, D47, D48) — zrobione

- [x] `LONGFRED_TCA9555` + `LONGFRED_EXPANDERS` w `app::board::surfaces`; test `tca9555_map_matches_schematic`. v1b importuje (`board/inputs.rs` usunięty).
- [x] `app::ui::panel`: `probe_i2c`, `I2cPanel`, `SpiPanel`, `AutoPanel`, `PanelError`, `OLED_I2C_ADDR`; testy na atrapach (kolejność RST i sonda, bajty sterujące i porcje I²C, D/C i CS w SPI).
- [x] `PanelProfile` (`longfred_ui::panel::ssd13xx`), `init_sequence(…, profile)`; `Classic` bajt w bajt, `InternalPump` z `D9 F1 81 CF`.
- [x] `app::input::buttons::debounced` (+ `ESTOP_STABLE`, `BUTTON_DEBOUNCE`); test `needs_stable_low`.
- [x] Wygaszenie panelu w `wait_for_sleep` z potwierdzeniem `ui::PANEL_OFF` z renderera.
- [x] `INPUT_LIMIT_MA`, `on_cc_sample`, `usb_present` w `app::power::charger`; `app::power::source` (`PowerSource`, `ChargerLipo`, `AaaCells`); `app::hal::BlockingI2c`.
- [x] v1b na wspólnych elementach (adaptery `board/eh.rs`: `EhInput`, `EhOutput`, `EhSpi`); `make clippy-v1b size-v1b` zielone.

#### A3. Proto (D51) — zrobione

- [x] ~~`project_name` / `WrongVariant`~~ — D49 odrzucone.
- [x] `display_rotate_180` w `SettingsGet` / `SettingsPut`; test `put_display_rotation`; pole w `index.html`.
- [x] ~~`TAG_POWER`~~ — D52 przy buildzie.

#### A4. Szkielet wariantu v1a w `firmware-esp32c6` (D38, D39, D54) — zrobione

- [x] Cecha `variant-longfred-v1a` (domyślna), `longfred_v1a.rs` (piny §1.2, deskryptor, `Surface`, typy pinów ADC, `PANEL_PROFILE`, `WIFI_MAX_TX_POWER`), `variants/mod.rs` (`pub use <wariant>::*`), `board/pins.rs` z re-eksportami pod cechami zdolności.
- [x] Wariant `longfred-v1` i kod MCP23017 usunięte.
- [x] `check-variant-cfgs.sh` zielony; dodatkowo pilnuje, że `crates/app` nie ma cech poza `brief-log`.

#### A5. Sterowniki v1a na ESP (D41, D42, D44, D45, D47, D48, D50, D52) — zrobione, niesprawdzone na płytce

- [x] `input/i2c_bus.rs`: `init` → `&'static SharedI2cBus`, `device(bus)` → `AsyncI2c` (`BlockingI2c`).
- [x] `input/expanders.rs` (TCA9555, INT GPIO11), `input/estop.rs` (GPIO15), enkoder z krokami z deskryptora, przycisk enkodera przez `debounced`; `input::spawn` pod cechami.
- [x] `ui/display.rs`: `display-autodetect` (sonda, SPI2 8 MHz albo I²C), bez niej tylko I²C; `rotate_180` z rekordu; profil z wariantu.
- [x] `power/`: `battery::run<S: PowerSource>` + `lipo.rs` (ładowarka + CC1/CC2), `aaa.rs`, `vbus_pin.rs`; wybór cechą. Skala CC = współczynnik baterii / dzielnik CC [DO WERYFIKACJI, V3].
- [x] `power/sleep.rs`: `rtcio_pullup(true)` na GPIO0.
- [x] `net/wifi.rs`: `set_max_tx_power` pod `wifi-tx-limit`.
- [x] Rozmiar (`check-esp32c6-size.sh`, release): v1a 1000,0 KiB / 297,5 KiB, v1a-aaa 993,4 / 297,1, markwtech 989,3 / 296,8 — wszystkie ≤ 26 % slotu OTA.

#### A6. Build, CI, wydanie (D53) — zrobione

- [x] Makefile (`POWER`, `WIFI_TX_LIMIT`, `IMAGES`, `build-longfred-v1a(-aaa)`), `check-esp32c6-size.sh`, `ci.yml` (clippy, build, size), `release.yml`.

#### A7. Dokumentacja — zrobione

- [x] README, ARCHITECTURE, `docs/hardware/longfred-v1a.md` (zastępuje `longfred-v1.md`), `docs/provisioning.md`.
- [x] Repo hardware: `docs/src/user-guide/bateria.md` → `VARIANT=longfred-v1a`.
- [x] Odsyłacz w `docs/plans/v1b/software.md` (D17).

### Faza 2 — sprzęt

#### R. Regresja ESP (markwtech) — przed v1a

Płytek `longfred-v1` nie ma (O-A1), więc regresja v1 odpada.

- [ ] markwtech:
  - start;
  - OLED 128×64;
  - klawiatura, przyciski dodatkowe, enkoder;
  - bateria.
- [ ] markwtech, ciąg dalszy:
  - uśpienie — ekran gaśnie przed snem (nowe, D48);
  - wybudzenie enkoderem;
  - Soft-AP + QR;
  - OTA tym samym wariantem → OK;
  - powrót do poprzedniej wersji po nieudanym starcie.

#### V0. Start v1a

- [ ] Zasilanie z USB i z ogniwa (kołyska), `espflash board-info` (ESP32-C6, 8 MB), pierwszy `make flash VARIANT=longfred-v1a`, log `board variant: longfred-v1a`, `battery: pack_mah=…`.
- [ ] Odchyłka kwarcu 40 MHz (log esp-radio, ewentualne strojenie C7/C8) [DO WERYFIKACJI].

#### V1. Wejścia

- [ ] Skan I²C: 0x20, 0x21, 0x6B; 0x3C tylko w trybie I²C J10.
- [ ] 14 przycisków, joystick (kierunki — ewentualna zamiana bitów P10–P13), dźwignia: przód / środek (prędkość 0 na torach, pilot pamięta ustawioną, D25) / tył.
- [ ] EStop: oba źródła w logu; szpilka < 10 ms na GPIO15 nie wyzwala.
- [ ] Enkoder: jeden zatrzask = jeden krok prędkości.
- [ ] INT GPIO11: reakcja na przycisk < 20 ms (log), odczyt zapasowy co 50 ms przy odpiętym INT.

#### V2. Wyświetlacz

- [ ] J10 w SPI (fabryczne zworki), ER-OLED0.96-1.3W:
  - jasność z `InternalPump`, porównanie z `Classic` (O-A5);
  - ponowna inicjalizacja co 60 s.
- [ ] J10 w I²C (JP1–JP4 przełożone): detekcja → I²C, ekspandery i ładowarka dalej odpowiadają.
- [ ] J9 Waveshare SSD1315 (SPI) + `display_rotate_180` z HTTP (po restarcie).

#### V3. Ładowarka (bezpieczeństwo pierwsze)

- [ ] Najpierw zasilacz laboratoryjny zamiast ogniwa (4,0 V, limit 1 A):
  - kontrakt zapisany i odczytany (REG00–REG07);
  - `WATCHDOG = 00`;
  - VREG 4,112 V;
  - po resecie MCU kontrakt wraca w ≤ 1 s.
- [ ] Bity rejestrów SGM41511 [DO WERYFIKACJI z pełną kartą, wspólne z v1b B3] — **v1a jest pierwszą płytką, na której ten kod zadziała na żywo.**
- [ ] ICHG zmierzony dla `PACK_MAH=1200`: 0,5C → 600 mA, `CHARGE_C=0.9` → 960 mA (limit).
- [ ] CC: port 500 mA, 1,5 A i 3 A (IINDPM 500 / 1500 / 1500); kabel A→C.
- [ ] NTC: JP5 INT (RT3) i EXT; poza oknem → dioda miga 1 Hz, `ntc_fault` w `CHARGER`.
- [ ] `/CHG_INT` w logu przy wpięciu i wypięciu USB.

#### V4. Bateria

- [ ] ADC przy 3,35 / 3,70 / 4,10 V z zasilacza:
  - współczynnik (`BATTERY_FACTOR`);
  - błąd ≤ 30 mV w okolicy 3,35 V, inaczej kalibracja dwupunktowa (O-A12).
- [ ] Przy USB ikona ładowania zamiast procentów; po zakończeniu ładowania (`ChargeStat::Done`) ~4,11 V.
- [ ] Uśpienie przy < 5 % bez ładowania (EStop wszystkich, ekran uśpienia, sen).

#### V5. Uśpienie

- [ ] Wejście z menu, po bezczynności i przy baterii; OLED ciemny przed snem.
- [ ] Wybudzenie przyciskiem enkodera; brak samoistnych wybudzeń w 1 h (pull-up RTC).
- [ ] Pobór z ogniwa w śnie na J12/J2. Oczekiwane rzędu kilkudziesięciu µA [DO WERYFIKACJI]:
  - ESP ~7 µA;
  - TCA9555 2 × ~1 µA;
  - dzielnik ~6,8 µA;
  - SGM41511 ~20 µA;
  - LDO;
  - panel w `AE`.

#### V6. Wi-Fi i jazda

- [ ] STA WPA2 / WPA3, WiThrottle / Z21 / BigFred, jazda 30 min, EStop, przełączanie loków.
- [ ] Moc TX po D50 (log `set_max_tx_power`). Pomiar mocy przewodzonej lub zasięgu przed i po [DO WERYFIKACJI z laboratorium RED].

#### V7. Provisioning i OTA

- [ ] Akord Shift1 + Back 8 s → Soft-AP WPA2, QR na 128×64, telefon łączy się, ustawienia przez HTTP (z `rotate_180`).
- [ ] OTA `longfred-longfred-v1a-esp32c6.app.bin` → OK; powrót do poprzedniej wersji (D49 odrzucone — inny obraz nie jest odrzucany).

#### V8. AAA (opcjonalnie, D52)

- [ ] JP6 i JP7 na AAA:
  - skan I²C przy niezasilonym U3 (czy nie obciąża magistrali — review-10);
  - krzywa `AAA3` na NiMH i alkalicznych;
  - sen przed odcięciem U8 (3,0 V), bez cyklicznego włączania;
  - USB w trybie AAA nie pokazuje „ładowania”.

#### V9. Zamknięcie

- [ ] Czas pracy na 1200 mAh z Wi-Fi i OLED; temperatura obudowy przy 0,9C + Wi-Fi (charging.md p. 5).
- [x] Decyzje O-A1 i O-A2 (v1 usunięty, domyślny v1a).
- [ ] Wydanie z tagu.

### 5.3 Plan testów (zbiorczo)

**Na hoście (`make test`, CI):**
- `longfred-app`:
  - kroki enkodera 2 i 4;
  - mapa TCA (21 wpisów);
  - `debounced` 10 ms;
  - `detect` (ACK / NACK, kolejność pinów);
  - `I2cPanel` / `SpiPanel` (bajty sterujące, DC, CS);
  - krzywe;
  - wygaszenie przed snem;
  - dotychczasowe testy `charger` (kody ICHG / IINDPM, kontrakt) bez zmian.
- `longfred-ui`: `init_sequence` (`Classic` bajt w bajt, `InternalPump`), router `LAYOUT_128X64` + `LONGFRED` (już jest).
- `longfred-proto`:
  - `SettingsGet` / `SettingsPut` z `display_rotate_180`.
- Bramki: `check-variant-cfgs.sh`, clippy czterech konfiguracji ESP (v1a, v1a-aaa, v1a + `wifi-tx-limit`, markwtech), `check-esp32c6-size.sh` dla trzech obrazów, `make size-v1b`.

**Regresja ESP (v1, markwtech):** etap R. Każda zmiana wspólna — deskryptor, panel, sen, `esp_app_desc`, OTA — musi zostawić wygląd i zachowanie bez zmian. Jedyne zamierzone różnice to ciemny ekran przed snem i odrzucanie obrazu innego wariantu.

**Na płytce v1a:** V0–V9.

---

## 6. Ryzyka

| Ryzyko | Skutek | Środek |
|---|---|---|
| ~~Obraz `longfred-v1` na płytce v1a~~ — nieaktualne: wariant v1 usunięty, domyślny v1a (D39, D54) | wejścia nie działają, stałe „ładowanie”, brak uśpienia przy pustej baterii, ładowarka na ustawieniach domyślnych (VREG 4,208 V; prąd trzyma PSEL 500 mA) | D49, poprawka `bateria.md`, `docs/hardware/longfred-v1.md` z ostrzeżeniem |
| Pierwszy żywy test kontraktu SGM41511 wypada na v1a, przed v1b | błąd bitu = zły ICHG / VREG na ogniwie w dłoni | V3 najpierw na zasilaczu z limitem; odczyt kontrolny co 30 s; karta przed V3; `PACK_MAH` konserwatywny |
| ADC ESP32-C6 z przesunięciem DC (komentarz w `markwtech/pins_v1_1.rs`) | procenty i próg 0 % = 3,35 V nieprecyzyjne; CC źle sklasyfikowane | kalibracja przy V4; ewentualnie offset + współczynnik (O-A12); CC przy wątpliwości → 500 mA (bezpieczne) |
| Blokująca magistrala I²C z sekcją krytyczną (`CriticalSectionRawMutex`) — więcej urządzeń, panel I²C 25 ms na klatkę | dłużej wyłączone przerwania, opóźnienia Wi-Fi | domyślnie SPI (1 ms na klatkę); porcje 32 B; async I²C później (O-A9) |
| Przekazanie GPIO19 z GPIO (detekcja) do SPI2 w esp-hal 1.1 | brak obrazu albo zbocza przed decyzją | detekcja na `Output` przed konstrukcją SPI; test V2 obu trybów |
| Wartości inicjalizacji panelu (D43) | ciemny albo przepalony ekran J10 | profil przełączany; porównanie na V2; v1 i markwtech bez zmian bajtów |
| Wybudzanie GPIO0 bez zewnętrznego pull-upu | samoistne wybudzenia albo brak wybudzenia | `rtcio_pullup(true)`; test 1 h (V5) |
| Pompa OLED w śnie | prąd mA zamiast µA | D48 (`AE` + 100 ms), pomiar V5 |
| Moc TX gołego ESP32-C6 z anteną 3,3 dBi | przekroczenie EIRP 20 dBm (RED) | D50; wartość z laboratorium |
| AAA: firmware nie widzi JP6 / JP7 | złe procenty, uśpienie za późno albo za wcześnie | D52: osobny obraz `longfred-v1a-aaa`; domyślnie Li-Po; instrukcja |
| Obraz Li-Po na płytce z AAA albo odwrotnie (OTA nie sprawdza wariantu, D49 odrzucone) | AAA: błędy I²C ładowarki, złe procenty; Li-Po z obrazem AAA: brak kontroli ładowarki (zostaje na ustawieniach domyślnych SGM41511: VREG 4,208 V, prąd z PSEL) | instrukcja; nazwa obrazu w artefakcie; próbki rozdawane z wgranym obrazem |
| Zmiany wspólne dotykają v1b (mapa, detekcja, profil, EStop) | regres v1b przed jej bring-upem | testy hosta; `make clippy-v1b size-v1b` w każdym etapie; zrobione w fazie 1 (O-A8) |
| Zgodność radiowa (RED) i CRA dla 20 darmowych próbek | — | O-A11: próbki nie są sprzedawane; ocenę, czy nieodpłatne przekazanie to „udostępnienie na rynku”, zostawiam użytkownikowi; `wifi-tx-limit` gotowy do włączenia |

---

## 7. Otwarte pytania do użytkownika

- **O-A1 [ROZSTRZYGNIĘTE]:** fizycznie istnieją tylko płytki v1a (obecny projekt KiCad). `variant-longfred-v1` usunięty (D39).
- **O-A2 [ROZSTRZYGNIĘTE]:** wariant domyślny `longfred-v1a` (D54).
- **O-A3 [ROZSTRZYGNIĘTE]:** AAA tak, wybór przy buildzie (`power-aaa`, `make … POWER=aaa`); kod AAA tylko w obrazie AAA (D52). Progi krzywej `AAA3` — po pomiarze (V8).
- **O-A4:** OLED 0,91″ 128×32 i e-ink na J5 — zostają poza zakresem (jak v1b §2), czy dodać ustawienie `display.height` w NVS?
- **O-A5:** Wartości inicjalizacji z oled.md (`81 CF`, `D9 F1`) dla J10 — także dla Waveshare SSD1315 (J9) i dla v1b? Rozstrzygnąć na V2.
- **O-A6 [CZĘŚCIOWO]:** limit TX za cechą `wifi-tx-limit`, domyślnie wyłączony (D50). Wartość 16 dBm do potwierdzenia badaniem; kod kraju bez zmian.
- **O-A7:** Web Serial przez USB-Serial-JTAG na v1a — potrzebny? (Logi idą tym samym kanałem.) Czy `wireless-programmer` ma znać wariant?
- **O-A8 [ROZSTRZYGNIĘTE]:** bez duplikacji — przeniesione w fazie 1; to, czego wariant nie potrzebuje, wycinają cechy zdolności (nie warunki po wariantach).
- **O-A9:** Przejście całego ESP na async I²C — teraz czy po bring-upie v1a?
- **O-A10:** Liczba kroków enkodera w v1b (ten sam EC11E15244B2 co v1a?).
- **O-A11 [ROZSTRZYGNIĘTE]:** 20 sztuk, darmowe próbki dla kolegów, nie w sprzedaży. Notka: wpływ na RED / CRA w §6 (ocena po stronie użytkownika; badanie RED i limit TX przed ewentualną sprzedażą).
- **O-A12:** Kalibracja ADC: sam współczynnik (jak dziś) czy współczynnik + offset? Czy kalibracja automatyczna na końcu ładowania (`ChargeStat::Done` ≈ 4,11 V)?
- **O8 (z v1b):** domyślny `LONGFRED_PACK_MAH` dla kitu v1a: Akyga 1200, innCraft 1440 (`bateria.md`).

### Pliki kluczowe dla wdrożenia

- `crates/firmware-esp32c6/src/board/variants/mod.rs` (oraz nowy `longfred_v1a.rs` obok)
- `crates/firmware-esp32c6/src/bin/main.rs`
- `crates/app/src/board/descriptor.rs`
- `crates/app/src/ui/panel.rs` (źródło kodu detekcji: `crates/firmware-lpc55/src/board/display.rs`)
- `crates/proto/src/image.rs`
