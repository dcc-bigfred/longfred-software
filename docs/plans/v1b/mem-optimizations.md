# LongFred v1b — plan optymalizacji RAM i flasha

Stan: 2026-12-02, po WX3 i decyzji D36. Wdrożenie części planu (A1–A3, S1–S3, N1–N4, N6, R1–R4) i zmierzone wyniki: §9. Liczby w §0–§8 opisują stan **przed** wdrożeniem. Dotyczy `crates/firmware-lpc55` (LPC55S69, trzy obrazy: AIC8800, RTL8811AU, RTL8852BU).
Powiązane: [software.md](software.md) §5.3 i D36, [etapy.md](etapy.md) tor WX („Nakładka sterownika i budżet flasha").

Oznaczenia w tekście:

- **[POMIAR]** — liczba z builda i narzędzi (`llvm-size`, `llvm-nm`, mapa lld, `llvm-objdump`, DWARF).
- **[EKSPERYMENT]** — liczba z builda zmodyfikowanej kopii źródeł w `/tmp` (repozytorium bez zmian). Sprawdzony jest tylko rozmiar po linkowaniu, nie działanie.
- **[SZACUNEK]** — wyliczenie z rozmiarów symboli lub typów, bez builda.
- **[DO WERYFIKACJI]** — nie sprawdzone; wymaga sprzętu, dokumentacji albo osobnego builda.

---

## 0. Streszczenie

1. **Flash obrazu AX da się odzyskać bez powiększania nakładki.** Trzy zmiany dają razem ok. −100 KiB:
   - handler paniki przestaje formatować `PanicInfo` — **−67 KiB** [EKSPERYMENT];
   - usunięcie strażnika `Drop` z transferu USB1 — **−16 KiB** flash i **−4,7 KiB** nakładki [EKSPERYMENT];
   - poziom logów `warn` w obrazach wydań — **−17 KiB** [EKSPERYMENT].

   Dwie pierwsze razem, zmierzone na wszystkich obrazach: AX 603,9 → **521,0 KiB** (nakładka 46,4 → 40,6), RTL 563,5 → **493,1 KiB**, AIC 502,1 → **444,0 KiB**.
2. **Przyczyna:** 1758 struktur `core::panic::Location` (28,1 KiB) i 181 ścieżek plików źródłowych (16,4 KiB, w tym `/home/<użytkownik>/…`) siedzi w `.rodata` tylko dlatego, że handler wypisuje `{info}`. Logi kosztują w AX łącznie ~55 KiB.
3. **Budżet stosu jest błędny i to on ogranicza pomysł „górne 24–32 KiB SRAM3 na nakładkę".** Statyczna analiza wywołań bezpośrednich daje najgłębszy łańcuch **45,6 KiB (AX), 45,4 KiB (RTL), 33,9 KiB (AIC)** [POMIAR]. Bramka zakłada 32 KiB. W obrazie RTL zostaje dziś 50,2 KiB na stos. Nie ma strażnika stosu (`MSPLIM`) ani handlera `HardFault`.
4. **RAM statyczny: realnie −45 KiB, górna granica ~−65 KiB** [SZACUNEK]. Największe pozycje: areny zadań trybu programowania i stacji, które się wykluczają; kopie `PersistRecord`; bufory sektora w `storage`; bufor RX sterownika.
5. **Nakładka:** oba regiony są pełne (SRAMX 1132 B wolne, SRAM4 496 B). 10,5 % nakładki to thunki lld. `chip::start` zajmuje 26,6 z 32 KiB SRAMX i działa raz na start. Najtańsze powiększenie to **podmiana zawartości SRAMX po starcie** (bez dodatkowego RAM, ~−20 KiB flash [SZACUNEK]). Wszystkie moduły sterownika poza `runtime` w RAM to −73 KiB flash za +79,6 KiB RAM [EKSPERYMENT].
6. **Prognoza WX8 dla AX:** bez zmian ~656 KiB (48 KiB ponad budżet). Po punktach z 1.: ~550 KiB przy logach `warn`, ~566 KiB przy pełnych logach [SZACUNEK na bazie eksperymentów].
7. **Znalezione ryzyka nakładki** (§6): utrata nakładki poprzedniego obrazu w okresie próbnym, potwierdzanie obrazu bez sprawdzenia nakładki, odczyt U2 blokujący executor po ~65 ms, obrazy bez nakładki odrzucają plik OTA obrazu AX, reguła `overlay-refs` szersza niż gwarancja „nakładka załadowana".

---

## 1. Metoda

- Build: `./scripts/check-lpc55-size.sh` (trzy obrazy, stabilny Rust 1.97.0, `opt-level = "z"`, fat LTO). Wynik zgodny z planem: bootloader 5,4 KiB, AIC 502,1 / 206,9, RTL 563,5 / 205,8, AX 603,9 / 197,5 + nakładka 46,4 KiB, „overlay references ok".
- Symbole: `llvm-nm --print-size --size-sort -C` z przypisaniem do sekcji po adresie i do crate'a po pierwszej ścieżce nazwy. Kod generyczny sterownika instancjonowany typami płytki liczy się do crate'a sterownika. Zadania (`TaskStorage<…>::poll`) liczą się do crate'a zadania.
- `.rodata`: dodatkowy build z `-Map` do `/tmp` (te same rozmiary sekcji z dokładnością do długości ścieżek). Klasyfikacja wpisów mapy po zawartości: `Location` = 16 B, wskaźnik do `.rodata`, długość, linia, kolumna.
- Stos: `llvm-objdump -d`, suma `push` / `vpush` / `sub sp` na funkcję i najgłębszy łańcuch po `bl` / `b.w`. **Bez wywołań pośrednich, bez przerwań, bez ramki executora.** Skoki ogonowe liczone jak zagnieżdżone. To dolne oszacowanie potrzeb, nie pomiar na sprzęcie.
- Rozmiary typów: `llvm-dwarfdump` (`DW_AT_byte_size`).
- Eksperymenty: kopie źródeł w `/tmp`, każda z jedną zmianą. Flagi nightly przez `RUSTC_BOOTSTRAP=1` na stabilnym 1.97. Kopie mają krótsze ścieżki, więc ich punkt odniesienia dla AX to 600,5 KiB zamiast 603,9. Tam, gdzie ścieżki i tak znikają z obrazu, wynik odnoszę do 603,9.
- Skrypty analizy były w `/tmp` i nie są częścią repozytorium. Przepisy na powtórzenie: §8.

---

## 2. Stan wyjściowy [POMIAR]

### 2.1 Sekcje

| Obraz | `.text` | `.rodata` | `.data` | `.bss` | `.ovl_x` | `.ovl_4` | Flash | RAM stat. | Zostaje na stos |
|---|---|---|---|---|---|---|---|---|---|
| AIC (`longfred-v1b`) | 413 536 | 97 192 | 3 072 | 208 784 | 0 | 0 | 502,1 KiB | 206,9 KiB | 49,1 KiB |
| RTL (`-rtl`) | 467 424 | 106 192 | 3 072 | 207 640 | 0 | 0 | 563,5 KiB | 205,8 KiB | 50,2 KiB |
| AX (`-ax`) | 504 580 | 110 476 | 3 072 | 199 144 | 31 636 | 15 888 | 603,9 KiB | 197,5 KiB | 58,5 KiB |

Nakładka AX: SRAMX 31 636 / 32 768 B, SRAM4 15 888 / 16 384 B.

### 2.2 Flash (`.text`) według crate'ów, KiB

| Crate | AIC | RTL | AX | Uwagi |
|---|---|---|---|---|
| `longfred_v1b` (bin: ciała zadań, `main`) | 72,1 | 64,5 | 72,6 | `net_task` 16,2; `wifi_task` 9,9 (AX); `main` 8,7; `http_task` 7,5; `display_task` 6,3 |
| `longfred_app` | 67,0 | 77,3 | 67,0 | zadania sieci 19,0; domena 22,7 (zadanie 14,2) |
| `longfred_firmware_lpc55::board` | 36,7 | 60,0 | 48,3 | AX: `dongle::session` 13,0; `SmeWifi::secure_join` 11,8; `roam_to` 6,7 |
| `longfred_rtl8852b` | — | — | 89,2 (+41,5 w nakładce) | tabela w §2.7 |
| `longfred_rtl8821a` | — | 39,4 | — | |
| `longfred_aic8800` | 28,6 | 0,5 | 0,5 | `Station::associate` 10,5 |
| `longfred_ui` | 34,7 | 34,7 | 34,6 | `screens` 15,5; `router` 10,6 |
| `longfred_proto` | 24,5 | 24,5 | 24,5 | `deserialize_settings_put` 4,1 |
| `longfred_wpa` | 7,4 | 11,1 | 10,9 | |
| `longfred_80211` | 1,4 | 10,5 | 8,1 | `sme` 6,5 |
| `core` | 16,8 | 17,2 | 17,6 | `fmt` 6,9; `str` 4,9 |
| `embassy_usb` | 16,9 | 16,9 | 16,8 | |
| `smoltcp` + `embassy_net` | 19,4 | 19,2 | 19,3 | |
| funkcje wydzielone (`OUTLINED_FUNCTION_*`) | 9,3 | 11,1 | 15,6 | outliner LLVM |
| krypto programowe (`sha1`, `sha2`, `digest`/`hmac`, `aes`, `p256`, `primeorder`, `crypto_bigint`, `sec1`, `der`, `const_oid`) | 20,8 | 20,8 | 19,4 | §4.5 |
| `embassy_sync` | 7,8 | 7,5 | 7,4 | |
| `embedded_graphics` | 6,4 | 6,5 | 6,4 | |
| DHCP (`esp_hal_dhcp_server`, `edge_dhcp`, `edge_raw`) | 5,5 | 5,8 | 5,8 | tylko tryb programowania |
| `qrcodegen_no_heap` | 5,1 | 5,1 | 5,1 | |
| `heapless` | 5,2 | 5,5 | 5,1 | |
| `serde_json_core` | 3,2 | 3,2 | 3,2 | |
| `compiler_builtins` | 3,1 | 3,1 | 3,1 | `memmove` 1,5 |

Symbole pokrywają 99,9 % `.text`. W `.rodata` nazwane symbole to tylko ~6 KiB, reszta w §2.4.

### 2.3 Największe funkcje (AX)

| B | Funkcja |
|---|---|
| 26 592 | `rtl8852b::chip::start` (nakładka, SRAMX) |
| 16 620 | `net_task` (smoltcp + embassy-net wklejone w `poll`) |
| 14 508 | `app::domain::task` |
| 13 264 | `board::dongle::session` |
| 12 128 | `Join<UsbDevice::run, usbcfg::run>::poll` |
| 12 116 | `SmeWifi<Ax>::secure_join` |
| 11 928 | `rtl8852b::runtime::control` |
| 10 140 | `wifi_task` |
| 8 916 | `main` |
| 8 208 | `rtl8852b::iqk::do_iqk` |
| 8 204 | `ui::router::Router::handle` |
| 7 708 | `http_task` |
| 7 224 | `ScreenState::view` |
| 7 160 | `rtl8852b::channel::set_channel` |
| 6 824 | `SmeWifi<Ax>::roam_to` |
| 6 780 | `rtl8852b::dpk::main_path` |
| 5 044 | `rtl8852b::tssi::tssi` (nakładka, SRAM4) |
| 4 472 | `rtl8852b::fwdl::download` |
| 4 208 | `proto::…::deserialize_settings_put` |

W obrazie AIC dochodzą `aic_dongle::bring_up` (14 048), `dongle::run` (11 084), `Station::associate` (10 720) i `soft_ap_task` (10 648).

### 2.4 `.rodata` — skład

| Klasa | AIC | RTL | AX | Co to jest |
|---|---|---|---|---|
| `core::panic::Location` (16 B każda) | 21 664 (1354) | 25 376 (1586) | 28 128 (1758) | po jednej na miejsce możliwej paniki |
| `.rodata.str1.1` (łańcuchy łączone) | 21 143 | 21 963 | 22 698 | AX: 181 ścieżek plików = 16 591 B (średnio 91 B), reszta to łańcuchy formatów |
| tekst UTF-8 w osobnych stałych | 21 972 | 21 654 | 23 134 | w tym `index.html` 5 164 B, teksty i18n (3 języki), komunikaty logów |
| dane binarne | 17 767 | 22 533 | 19 268 | fonty 4 656 (10×20: 2 400, 8×13: 1 248, 6×10: 720, 4×6: 288), splash 896, tablice unicode `core` ~2,4 KiB, listy `ops::Op` sterownika AX, tablice RTL8821A ~9 KiB (tylko RTL) |
| tablice wskaźników | 9 916 | 9 624 | 11 556 | i18n: 6 × 1 112 B (`ui::i18n::Strings`) + 3 × 728 B (`app::ui::i18n::Strings`) = 8 856 B; reszta to vtable |
| stałe łączone (`.cst*`) | 2 472 | 2 644 | 3 148 | m.in. stałe P-256 |

Miejsca paniki w AX według pochodzenia:

| Źródło | Liczba |
|---|---|
| `rtl8852b` | 469 |
| `app` | 293 |
| `firmware-lpc55` (`main.rs` 44, `wifi.rs` 25, `ax_dongle.rs` 20, `dongle.rs` 19, `usb0.rs` 17, inne) | ~170 |
| `smoltcp` | 154 |
| `embassy-usb` | 120 |
| `proto` | 95 |
| `wpa` | 92 |
| `ieee80211` | 76 |
| `qrcodegen-no-heap` | 48 |
| `embassy-nxp` | 34 |
| `embassy-net` | 33 |
| `core` | 32 |

Ścieżki w obrazie są bezwzględne: `/home/<użytkownik>/Projects/…`, `/home/<użytkownik>/.cargo/registry/src/index.crates.io-…/smoltcp-0.13.1/src/…`. To także kwestia powtarzalności builda i prywatności.

### 2.5 RAM statyczny (`.data` + `.bss`), KiB

| Kategoria | AIC | RTL | AX |
|---|---|---|---|
| areny zadań (`…::POOL`) | 116,5 | 123,5 | 114,5 |
| statyki sterownika Wi-Fi | 22,7 | 16,5 | 17,2 |
| `PROTO_EVENTS` (96 × 152 B) | 14,3 | 14,3 | 14,3 |
| kopie `PersistRecord` w statykach | 12,6 | 12,6 | 12,6 |
| most embassy-net `board::dongle::NET` (4 + 4 ramki po 1514 B) | 12,0 | 12,0 | 12,0 |
| bufory gniazd (sesja, mDNS, pairing) + RTT 1 KiB | 8,6 | 8,6 | 8,6 |
| `StackResources` stacji (4,6) i trybu programowania (3,2) | 7,7 | 7,7 | 7,7 |
| pozostałe statyki `app` (`WIFI_SCAN` 2,4; `Watch`, `Signal`) | 6,4 | 6,4 | 6,4 |
| `DongleWifi` | 3,3 | 1,2 | 1,2 |
| `embassy-nxp` (deskryptory DMA) | 1,5 | 1,5 | 1,5 |

Areny zadań (B):

| Zadanie | AIC | RTL | AX | Główna zawartość |
|---|---|---|---|---|
| `domain::task` | 23 720 | 23 720 | 23 720 | `UiWorld` 21 680 B, w nim `DomainState` 17 896 B, w nim `[ThrottleSlot; 9]` 12 708 B |
| `http_task` | 14 528 | 14 528 | 14 528 | `rx` 2048 + `tx` 4096 + `hdr` 2048 + `body_buf` 1536 + `json` 1536 |
| `usb_task` | 13 568 | 13 568 | 13 568 | `FrameDecoder` 4 124 + `Handler` 2 176 (`json` 2048) + `tx` 2 073 + embassy-usb |
| `wifi_task` | 9 256 | 13 200 | 13 200 | przyszłości SME (ramki `Vec<u8, 1024>`, bufory 512 / 384 / 448 B) |
| `dongle_task` | 11 912 | 13 592 | 13 120 | sesja; AIC: 2 × `[u8; 2048]` + ramka 1600 |
| `storage_task` | 10 312 | 10 312 | 10 312 | `AbStore::load`: 2 × `[u8; 4096]` |
| `soft_ap_task` | 7 536 | 9 080 | 424 | tylko tryb programowania |
| `mdns::task` | 6 144 | 6 144 | 6 144 | `rbuf` 1536 + `rx_buf` 1536 + mniejsze |
| `provisioning::dhcp_task` | 5 888 | 5 888 | 5 888 | tylko tryb programowania |
| `session::task` | 3 280 | 3 280 | 3 280 | |

Statyki sterowników: AIC `RX_PATH` 12 732 + `SHARED` 10 472; RTL `RTL` 16 936; AX `AX` (`runtime::Shared`) 9 456 + `RX_BUF` 8 208.

`PersistRecord` ma 1 824 B. Kopie w statykach: `STORAGE_CTRL` 7 328 B (kanał 4 × `StorageCmd`, wariant `ReplaceRecord(PersistRecord)` rozdyma każdy element do 1 824 B), `PERSIST_LOADED` 1 880 B (w `.data`, więc także 1,9 KiB flasha), `STA_REC` 1 844 B, `PROG_REC` 1 844 B.

### 2.6 Stos — analiza statyczna

Najgłębsze łańcuchy wywołań bezpośrednich:

| Obraz | Zadanie | Głębokość | Największe ramki |
|---|---|---|---|
| AX | `wifi_task` | **45 572 B** | `wifi_task` 8 936 → `roam_to` 11 928 → `secure_join` 13 552 → `sme::join_ies` 2 560 → `sme::associate` 4 104 → `rx_mgmt` 3 124 |
| AX | `dongle_task` | 30 920 B | `poll` 11 824 → `dongle::session` 17 552 |
| AX | `domain::task` | 27 024 B | `poll` 17 088 → `run_intents` 4 168 → `persist_last_server` 3 664 |
| AX | `storage_task` | 14 364 B | `poll` 9 464 + klon `PersistRecord` |
| AX | `net_task` | 12 308 B | `poll` 6 920 → `dispatch_ip` 4 680 |
| RTL | `wifi_task` | **45 448 B** | jak AX, z `RadioHandle::queue` 4 184 |
| RTL | `domain::task` | 27 024 B | |
| RTL | `main` | 16 948 B | `main` 7 768 + zapis przyszłości `soft_ap_task` przez stos 9 064 |
| AIC | `dongle_task` | **33 928 B** | `dongle::run` 29 488 |
| AIC | `domain::task` | 27 024 B | |
| AIC | `wifi_task` | 19 924 B | `Station::associate` 7 320 |

Wnioski:

- Bramka `RAM_BUDGET = 224 KiB` w `scripts/check-lpc55-size.sh` („at least 32 KiB stay for the stack") nie chroni przed przepełnieniem. Obraz z 224 KiB RAM statycznego przeszedłby bramkę z 32 KiB stosu przy potrzebie ≥ 45 KiB.
- RTL ma dziś 50,2 KiB na stos przy łańcuchu 45,4 KiB + przerwania. Zapas < 5 KiB. [DO WERYFIKACJI na sprzęcie: znakowanie stosu wzorcem i odczyt wysokiej wody.]
- Stos zaczyna się na 0x2004_0000 i rośnie w dół w stronę końca `.bss`. Nie ma `MSPLIM`, `flip-link` ani handlera `HardFault`. Przepełnienie nadpisze po cichu statyki.
- Ramki biorą się z dużych wartości przenoszonych przez stos w `poll`: `DomainState` (17,9 KiB) budowany w `UiWorld::new()`, `Session` / `AxUp` (2 692 B) z `chip::Radio` (2 476 B) przenoszone kilka razy, tymczasowe `MgmtFrame` (`Vec<u8, 1024>`), `PersistRecord` przez wartość (1,8 KiB na kopię; ramki 3 664 B w `persist_last_server`, `usbcfg::replace_record`, `exit_programming_mode`).
- `software.md` §5.3 podaje bramkę „RAM ≤ 280 KB", skrypt ma 224 KiB. Do ujednolicenia.

### 2.7 Nakładka — zawartość

Sterownik `rtl8852b` w obrazie AX, B:

| Moduł | Flash | Nakładka | Charakter |
|---|---|---|---|
| `chip` | 0 | 28 454 (SRAMX) | `start` 26 592 (raz na start); `scan_end` 552; `set_channel` 284; `Debug` dla `StartError` 316; drop glue ~700 |
| `tssi` | 0 | 14 060 (SRAM4) | kalibracja, skan, śledzenie |
| `runtime` | 15 430 | — | praca ciągła |
| `iqk` | 10 276 | — | kalibracja przy dołączaniu |
| `dpk` | 9 408 | — | kalibracja przy dołączaniu |
| `channel` | 9 158 | — | zmiana kanału |
| `rfk` | 7 104 | — | start + dołączanie |
| `fwdl` | 5 674 | — | tylko start |
| `power` | 4 466 | — | tylko start / stop |
| `btc` | 4 292 | — | start |
| `phy_init` | 4 192 | — | tylko start |
| `dmac` | 3 166 | — | tylko start |
| `bb` | 2 468 | — | |
| `dm` | 2 346 | — | co 2 s |
| `efuse` | 2 016 | — | tylko start |
| `role` | 1 924 | — | |
| `h2creg`, `tables`, `txpwr`, `ops`, `h2c`, `mac_init`, `fwhdr`, `elements`, `probe`, `mfw`, `trx` | 9 574 | — | |
| thunki lld | 220 | 5 000 | 318 w SRAMX, 182 w SRAM4, 22 we flashu |

- **Thunki:** 500 sztuk po 10 B = 5 000 B, czyli **10,5 % nakładki**. 287 z nich prowadzi do `OUTLINED_FUNCTION_*`. Outliner wydziela wspólne fragmenty do flasha, a kod w RAM sięga po nie przez thunk.
- **Zapas regionów:** SRAMX 1 132 B, SRAM4 496 B. WX4 zmienia `chip.rs` (klucze, `join`, `associated`), więc pierwsza większa zmiana zatrzyma linkowanie.
- **Poprawność outlinera przy thunkach:** outliner ARM odrzuca kandydatów, w których `r12` albo flagi żyją przez wywołanie, bo thunk `movw / movt / bx ip` niszczy `r12`. Wiedza o LLVM, nie test. [DO WERYFIKACJI w `ARMBaseInstrInfo::getOutliningCandidateInfo` dla wersji LLVM z Rust 1.97.]

### 2.8 Drop glue, `Debug`, duplikaty

- **Drop glue:** AX 447 funkcji `core::ptr::drop_glue`, 15 196 B (z tego 12 196 B dla przyszłości `rtl8852b`); RTL 187 / 7 224 B; AIC 140 / 4 546 B. Przyczyna: strażnik `Armed` z `impl Drop` w `Pipe::run` (`board/usb1_host.rs`, ~402–415). Każda przyszłość, która przez `RegIo::read` / `write` zawiera transfer USB, przestaje być trywialnie usuwalna.
- **`Debug::fmt`:** AX 137 implementacji, 11 538 B; RTL 128 / 9 614 B; AIC 120 / 8 958 B. `Display::fmt`: 32 / 3 378 B. Są wśród nich typy, których nikt świadomie nie drukuje: `der::error::ErrorKind` (556 B), `const_oid::Error`, `edge_dhcp::DhcpOption` / `Packet` / `Options`, `embassy_usb::control::Request`.
- **Duplikaty monomorfizacji:** poza drop glue pomijalne — AX ~3,3 KiB (`serde_json_core::deserialize_str` × 3 = 0,4 KiB, `H2c::send` × 2 = 0,3 KiB, drobne metody `heapless` i `embassy_sync::Watch`). Nie warto ruszać.
- **Krypto:** jedna instancja każdej funkcji (`sha1::compress`, `sha256::compress256`, `aes::soft::fixslice`). Brak duplikatów.

---

## 3. Eksperymenty

Obraz AX, o ile nie napisano inaczej. Kolumny: flash / nakładka w KiB.

| # | Zmiana | Flash | Nakładka | Różnica flash |
|---|---|---|---|---|
| — | stan wyjściowy (repozytorium) | 603,9 | 46,4 | |
| — | stan wyjściowy (kopia w `/tmp`, krótsze ścieżki) | 600,5 | 46,4 | |
| E1 | `--remap-path-prefix` dla rejestru cargo, checkoutów git i katalogu `crates/` (stabilny) | 594,2 | 46,4 | −9,7 |
| E2 | `-Zlocation-detail=none` | 544,5 | 45,3 | −59,4 |
| E4 | E2 + `-Zbuild-std=core,panic_abort` z `optimize_for_size` | 542,9 | 45,3 | −61,0 |
| E3 | E2 + `-Zbuild-std=core` + `-Cpanic=immediate-abort` | 514,6 | 44,3 | −89,3 |
| X2c | handler paniki bez `{info}` (stabilny) | 536,9 | 44,9 | −67,0 wzgl. repozytorium (−63,6 wzgl. kopii) |
| X1 | bez `impl Drop for Armed` | 584,3 | 41,7 | −16,2 wzgl. kopii |
| **X1 + X2c** | obie zmiany | **521,0** | **40,6** | **−82,9** |
| X1 + X2c, obraz RTL | | **493,1** | — | **−70,4** (z 563,5) |
| X1 + X2c, obraz AIC | | **444,0** | — | **−58,1** (z 502,1) |
| X2b | `log` `release_max_level_info`, handler bez zmian | 596,7 | 46,4 | −3,8 wzgl. kopii |
| X2c + `warn` | `release_max_level_warn` | 520,2 | 44,9 | −16,7 wzgl. X2c |
| X2c + `error` | `release_max_level_error` | 500,2 | 44,9 | −36,7 wzgl. X2c |
| X2c + `off` | `release_max_level_off` | 482,2 | 44,6 | −54,7 wzgl. X2c |
| X1 + X2c + `off` | | 466,7 | 40,2 | −137,2 |
| X1 + X2c + E3 | wariant nightly | 499,8 | 39,1 | −104,1 |
| X5 | `smoltcp`, `sha1`, `hmac`, `pbkdf2`, `aes`, `aic8800` z „s" na „z" | 604,9 | 46,4 | **+4,4** wzgl. kopii |
| X6 | wszystko na „s" | nie linkuje się | | flash +~80 KiB, SRAMX +17,0 KiB, SRAM4 +6,7 KiB |
| X3 | wszystkie moduły `rtl8852b` poza `runtime` w fikcyjnych regionach nakładki | 527,5 | 46,4 + 79,6 | −73,0 wzgl. kopii |

Szczegóły X3 — rozmiar grup po przeniesieniu do RAM, z thunkami:

| Grupa | Moduły | W RAM | Flash mniej (≈) |
|---|---|---|---|
| A | `iqk`, `dpk`, `rfk` | 29 288 B | 26 KiB |
| B | `fwdl`, `power`, `btc`, `phy_init`, `dmac`, `efuse`, `mac_init`, `fwhdr`, `mfw`, `probe` | 27 716 B | 25 KiB |
| C | `channel`, `bb`, `txpwr`, `tables`, `elements` | 15 800 B | 14 KiB |
| D | `role`, `h2creg`, `dm`, `ops`, `h2c`, `trx` | 8 660 B | 8 KiB |

Narzut przeniesienia: 79,6 KiB RAM za 73,0 KiB flasha, czyli ~9 % (thunki). Podział flasha na grupy jest proporcjonalny do rozmiaru w RAM [SZACUNEK].

Wnioski z eksperymentów:

- X2c działa na stabilnym kompilatorze. Gdy handler nie czyta `PanicInfo`, LTO usuwa argumenty lokalizacji i komunikatów ze wszystkich miejsc paniki. W `.rodata` po X1 + X2c zostaje 8 ścieżek `/home/…` (metadane wywołań `log`), po E3 i po `off` — zero.
- E2 (nightly) daje mniej niż X2c (stabilny), więc nightly nie jest potrzebne do głównego zysku. E3 dokłada 21 KiB ponad X1 + X2c.
- Profil jest dobrze ustawiony: „z" globalnie, „s" dla wybranych pakietów. Pakiety na „s" są na „s" mniejsze niż na „z" (X5).
- Sama zmiana poziomu na `info` nie daje prawie nic (X2b). Koszt logów to `info` + `warn` + `error`, razem ~51 KiB.

---

## 4. Plan

Kolejność według stosunku zysku do nakładu. Zyski flash dla AX; dla pozostałych obrazów podane, gdzie zmierzone.

### 4.0 Tabela zbiorcza

| # | Działanie | Flash (KiB) | RAM (KiB) | Obrazy | Nakład | Ryzyko | Status liczby |
|---|---|---|---|---|---|---|---|
| A1 (zrobione, §9) | handler paniki bez formatowania `PanicInfo` | −67 (AX), z A2: RTL −70,4, AIC −58,1 | 0 | wszystkie | 1 h | niskie | EKSPERYMENT |
| A2 (zrobione, §9) | `Armed` bez `Drop` (sprzątanie PTD przy następnym użyciu) | −16,2; nakładka −4,7 | 0 | wszystkie (RTL ~−7, AIC ~−4,5 [SZACUNEK]) | 0,5 dnia + test na płytce | średnie | EKSPERYMENT |
| A3 (zrobione, §9) | poziom logów obrazów wydań (`warn`) | −16,7 (`error` −36,7, `off` −54,7) | 0 | wszystkie | 2 h | niskie | EKSPERYMENT |
| A4 | `--remap-path-prefix` | −9,7 bez A1; ≤ −2 po A1 | 0 | wszystkie | 0,5 h | brak | EKSPERYMENT / SZACUNEK |
| A5 | nightly: `build-std` + `panic=immediate-abort` | −21 ponad A1 + A2 | 0 | wszystkie | 0,5 dnia + utrzymanie nightly | średnie | EKSPERYMENT |
| S1 (zrobione, §9) | `MSPLIM` + handler `HardFault` → reset | +0,1 | 0 | wszystkie | 2 h | niskie | — |
| S2 (zrobione, §9) | bramka stosu w `check-lpc55-size.sh` | 0 | 0 | wszystkie | 0,5 dnia | brak | — |
| S3 (częściowo, §9) | zmniejszenie ramek (`DomainState`, `Session` / `Radio`, ramki SME, `PersistRecord`) | −2…−4 | stos −15…−25 | wszystkie | 2–3 dni | średnie | SZACUNEK |
| R1 (zrobione, §9) | `AbStore`: jeden bufor sektora | ~0 | −4,1 | wszystkie | 2 h | niskie | SZACUNEK |
| R2 (zrobione, §9) | `StorageCmd::ReplaceRecord` bez rekordu w kanale | −0,5 | −6,2 | wszystkie | 0,5 dnia | niskie | SZACUNEK |
| R3 (krok 1, §9) | wspólna pamięć dla zadań trybu programowania i stacji | ~0 | −13,2 (AX), −20,1 (AIC), −21,6 (RTL) | wszystkie | 1–2 dni | średnie | SZACUNEK |
| R4 (częściowo, §9) | bufory `http_task` | 0 | −5,5 | wszystkie | 0,5 dnia | niskie | SZACUNEK |
| R5 | jedna kopia `PersistRecord` (`PERSIST_LOADED`, `STA_REC`, `PROG_REC`) | −1,9 | −3,7 | wszystkie | 1 dzień | średnie | SZACUNEK |
| R6 | odbiór USB bez kopii | 0 | −8,2 (AX), −4,1 (RTL), −4,0 (AIC) | wszystkie | 1 dzień | średnie | SZACUNEK |
| R7 | etykiety funkcji w `ThrottleSlot` | 0 | −5…−8 | wszystkie + ESP | 1 dzień | średnie | SZACUNEK |
| R8 | `usb_task`: dekoder w miejscu, wspólny bufor JSON | 0 | −4 | wszystkie | 0,5 dnia | niskie | SZACUNEK |
| R9 | `PROTO_EVENTS` 96 → 48 z `send().await` | 0 | −7,1 | wszystkie + ESP | 1 dzień | średnie | SZACUNEK |
| R10 | `NET` 4 + 4 → 3 + 3, `Shared::mgmt_rx`, bufory mDNS | 0 | −3…−8 | wszystkie | 0,5 dnia | średnie | SZACUNEK |
| C0 | po A2: kolejne małe moduły do wolnego miejsca w SRAMX / SRAM4 | −5…−6 | 0 | AX | 1 h | niskie | SZACUNEK |
| C1 | podmiana SRAMX po starcie (`chip::start` ↔ `iqk` + `dpk`) | −20…−29 | 0 | AX | 3–5 dni | średnie–wysokie | SZACUNEK z X3 |
| C2 | region 48 KiB (góra SRAM3 + SRAM4) + C1 | do −73 | +32 (kod) | AX | 1–2 tyg. (po S i R) | wysokie | EKSPERYMENT (X3) |
| C3 | thunki do `OUTLINED_FUNCTION_*` | −1 | nakładka −1,5…−2 | AX | 1–2 dni | średnie | SZACUNEK |
| D1 | `index.html` gzip w obrazie | −3,2 | 0 | wszystkie | 1 h | niskie | POMIAR pliku |
| D2 | i18n: jeden zestaw podpowiedzi, offsety `u16` | −3,3 / −4 | 0 | wszystkie | 0,5–1 dzień | niskie | SZACUNEK |
| D3 | tablice RTL8821A do U2 (D31) | −9 | 0 | RTL | 1–2 dni | średnie | SZACUNEK |
| D4 | stałe sterownika AX do nakładki (`link_section`) | −5…−10 | 0 lub + | AX | 1 dzień | średnie | SZACUNEK |
| K1 | Hashcrypt dla SHA-1 / SHA-256 / AES | −4…−6 | 0 | wszystkie | 2–3 dni | średnie | SZACUNEK |
| K2 | CASPER dla P-256 | −4…−6 | 0 | AIC, RTL (AX: konflikt z SRAMX) | 1–2 tyg. | wysokie | SZACUNEK |
| L1 | `defmt` zamiast `log` | −35…−45 przy zachowaniu logów | 0 | wszystkie | 3–5 dni | średnie | SZACUNEK |

### 4.1 Etap A — flash, zmiany tanie

**A1. Handler paniki nie formatuje `PanicInfo`.**

- Plik: `crates/firmware-lpc55/src/bin/main.rs`, `#[panic_handler] fn panic` (linie ~478–482), dziś `log::error!("panic: {info}")`.
- Zmiana: w obrazach wydań `log::error!("panic")`, zapis przyczyny `ResetReason::Panic` do rejestru retencji, reset. Zgodne z §5.1 planu („w release log, zapis przyczyny do rejestru retencji i reset"). Pełny komunikat pod cechą deweloperską, np. `panic-info`.
- Zysk: AX 603,9 → 536,9 KiB; nakładka −1,5 KiB. Znika 28,1 KiB `Location`, 16,4 KiB ścieżek, ~23 KiB kodu przygotowania argumentów.
- Ryzyko: w wydaniu brak pliku i linii paniki. Zysk zależy od usuwania martwych argumentów przez LTO — zabezpieczyć bramką.
- Weryfikacja: `./scripts/check-lpc55-size.sh`. Dodać do skryptu: `llvm-objcopy -O binary --only-section=.rodata` + `strings | grep -c '/home/\|/rustc/'` ≤ mały próg oraz próg rozmiaru `.rodata`. Test ręczny: wymuszona panika resetuje urządzenie i zostawia przyczynę.

**A2. `Armed` bez `Drop`.**

- Plik: `crates/firmware-lpc55/src/board/usb1_host.rs`, `struct Armed`, `impl Drop for Armed`, `Pipe::run`.
- Zmiana: pole `armed: bool` w `Pipe`. `run()` na wejściu dezaktywuje PTD, jeśli poprzedni transfer nie doszedł do końca (ta sama sekwencja `ATLPTDS` / `W3_A` / bit V, co dziś w `drop`). To samo w `Usb1Host::free_pipes()`. Bufor i PTD należą do `Pipe`, więc porzucony transfer nie narusza pamięci.
- Zysk: AX −16,2 KiB flash, SRAMX 31 636 → 28 972 B, SRAM4 15 888 → 13 728 B. RTL ~−7 KiB, AIC ~−4,5 KiB [SZACUNEK z rozmiaru drop glue; razem z A1 zmierzone w §3].
- Ryzyko: po przekroczeniu czasu (500 ms na EP0) PTD zostaje aktywny do następnego użycia potoku. Spóźniony pakiet IN zostanie potwierdzony i odrzucony. [DO WERYFIKACJI na płytce: timeout EP0 w trakcie startu, odłączenie dongla w trakcie transferu, ponowna enumeracja.]
- Weryfikacja: `llvm-nm -C <elf> | grep -c drop_glue` (AX: 447 → oczekiwane < 150 [SZACUNEK]); testy `tests/axsim` bez zmian (symulator nie używa `usb1_host`).
- Uwaga: inne źródła drop glue zostają (`MutexGuard` przy `SharedNor`, `H2cVia`).

**A3. Poziom logów w obrazach wydań.**

- Plik: `crates/firmware-lpc55/Cargo.toml` (`log = "0.4"`), ewentualnie cechy `"log"` crate'ów embassy.
- Fakty: logi widać tylko przez RTT na SWD. Użytkownik ich nie zobaczy. Przed bring-upem płytki logi `info` są potrzebne.
- Propozycja: obrazy deweloperskie z pełnymi logami, obrazy wydań z `release_max_level_warn`. `error` i `off` to rezerwa (−36,7 / −54,7 KiB).
- Pułapka: `[profile.dev]` w tym crate ma `debug-assertions = false`, więc cechy `release_max_level_*` działają też w profilu dev. Crate `log` przy kilku cechach bierze najostrzejszą. Poziom musi więc wynikać z cech obrazu (np. `image-ax` ciche i `image-ax-dev` głośne), nie z profilu.
- Weryfikacja: `check-lpc55-size.sh` dla obu zestawów cech; obraz deweloperski może mieć osobny, luźniejszy próg.

**A4. `--remap-path-prefix`.**

- Plik: `crates/firmware-lpc55/.cargo/config.toml` (`rustflags`) albo `RUSTFLAGS` w Makefile i CI (ścieżka rejestru zawiera skrót indeksu, więc lepiej wyliczać ją w skrypcie).
- Zysk: −9,7 KiB, jeśli A1 nie wejdzie. Po A1 zostają tylko ścieżki z metadanych `log` (≤ 2 KiB [SZACUNEK]).
- Wartość dodatkowa: powtarzalny build, brak ścieżek domowych w obrazie i w ELF-ie z artefaktów CI.

**A5. Wariant nightly.**

- `-Zbuild-std=core -Zbuild-std-features=optimize_for_size`, `-Zunstable-options -Cpanic=immediate-abort`, `-Zlocation-detail=none`.
- Zysk: AX 521,0 → 499,8 KiB ponad A1 + A2; nakładka 40,6 → 39,1 KiB.
- Koszt: przypięty nightly dla `firmware-lpc55` albo `RUSTC_BOOTSTRAP=1` (obejście, niezalecane w CI). Panika staje się pułapką `udf` → `HardFault`; wymaga S1.
- Rekomendacja: trzymać w rezerwie. Na stabilnym podobny efekt (~14 KiB [SZACUNEK]) da usuwanie miejsc paniki we własnym kodzie (`get()` zamiast indeksowania; lint `clippy::indexing_slicing` dla `rtl8852b` — 469 miejsc), ale to dużo pracy.

**Profil builda — bez zmian.** X5 i X6 pokazują, że obecny podział „z" / „s" jest optymalny. Outliner zostaje (15,6 KiB wydzielonego kodu w AX; koszt po stronie nakładki opisany w C3).

### 4.2 Etap S — stos

Ten etap jest warunkiem każdego oddania RAM nakładce (C2).

**S1. Strażnik stosu i `HardFault`.**

- `MSPLIM` (Cortex-M33) ustawiony na koniec `.bss` (`__ebss`) w `__pre_init` albo na początku `main`. `#[exception] HardFault` → zapis przyczyny → `SCB::sys_reset()`.
- Dziś: brak handlera (domyślna pętla nieskończona w `cortex-m-rt`), sprzętowy WWDT niezrobiony (etapy, linia „Zegary"), `domain::task::watchdog_task` jest zadaniem i nie zadziała przy zawieszonym executorze. Panika po A5, skok do niezaładowanej nakładki albo przepełnienie stosu oznaczają martwe urządzenie do wyjęcia baterii.
- Weryfikacja: test na płytce z celowo głęboką rekurencją → reset z przyczyną. [DO WERYFIKACJI]

**S2. Bramka stosu.**

- `scripts/check-lpc55-size.sh`: zamiast stałej `RAM_BUDGET` warunek `256 KiB − RAM statyczny ≥ najgłębszy łańcuch × 1,2 + 4 KiB na przerwania`, z łańcuchem liczonym analizą jak w §2.6 (np. `longfred-image-tool stack-depth <elf>`; crate `object` już jest w `image-tool`).
- Do tego jednorazowo pomiar wysokiej wody na sprzęcie dla scenariuszy: roaming z SAE, start dongla, zapis ustawień podczas sesji. [DO WERYFIKACJI]

**S3. Zmniejszenie ramek.**

| Miejsce | Dziś | Zmiana | Cel |
|---|---|---|---|
| `app::domain::task::task` (`UiWorld::new()`, `ui/adapter.rs` ~136) | ramka 17 088 B (kopia `DomainState` 17 896 B przez stos) | budowa w miejscu: `UiWorld` w `StaticCell` z inicjalizacją `const`, albo inicjalizacja pól przez `&mut` | < 2 KiB |
| `board::dongle::session` / `run`, enum `Session`, `ax_dongle::AxUp`, `aic_dongle::Up` | 17 552 B (AX), 29 488 B (AIC) | `chip::Radio` i stan sesji w statyku (`StaticCell` / `Mutex`), funkcje biorą `&mut`; bufory 512 B enumeracji wspólne | < 4 KiB |
| `SmeWifi::secure_join` 13 552, `roam_to` 11 928, `find_target` 9 536, `sme::associate` 4 104, `rx_mgmt` 3 124 | suma 45 KiB w łańcuchu | jeden bufor ramki zarządzania w `DongleWifi` (już jest statykiem); budowanie IE do `&mut Vec`, nie przez wartość; duże kroki jako `#[inline(never)]`, żeby ich ramki nie żyły jednocześnie | łańcuch < 20 KiB |
| `PersistRecord` przez wartość (`persist_last_server`, `usbcfg::replace_record`, `exit_programming_mode`, `publish_persist`) | 3 664 B na funkcję | patrz R2 i R5: rekord pod `Mutex`, modyfikacja w miejscu | < 0,5 KiB |
| `main` → zapis przyszłości `soft_ap_task` przez stos (7,5–9 KiB) | 15–17 KiB | znika z R3; albo mniejsza przyszłość | < 8 KiB |

- Zysk: najgłębszy łańcuch 45 KiB → < 24 KiB [SZACUNEK], czyli rezerwa 32 KiB wystarcza. Mniej `memcpy` to także 2–4 KiB flasha [SZACUNEK].
- Weryfikacja: analiza z S2 przed i po.

### 4.3 Etap R — RAM statyczny

Liczby to rozmiary symboli lub typów, które znikają albo maleją [SZACUNEK].

**R1. `AbStore`: jeden bufor sektora.** `crates/app/src/storage/ab.rs`: `load` trzyma `a` i `b` po 4096 B, `store` osobne 4096 B. Zmiana: czytać slot 0, zapamiętać `(seq, ważny)`, czytać slot 1 do tego samego bufora, w razie potrzeby wrócić do slotu 0. `storage_task::POOL` 10 312 → ~6 200 B. Weryfikacja: testy `storage::ab` (w tym „odcięcie zasilania"), rozmiar `storage_task::POOL`.

**R2. `StorageCmd` bez rekordu.** `crates/app/src/storage/state.rs`: `ReplaceRecord(PersistRecord)` zastąpić odwołaniem do jednego współdzielonego miejsca (np. `&'static Mutex<…, PersistRecord>` + komenda bez danych). `STORAGE_CTRL` 7 328 → ~1 100 B (największym wariantem zostaje `SaveLocos`). Maleją też przyszłości i ramki nadawców. Weryfikacja: `llvm-nm … | grep STORAGE_CTRL`.

**R3. Tryb programowania i stacja nie żyją razem.** `main.rs`: `spawn_programming` albo `spawn_station`, wybór raz na start.

- Tylko tryb programowania: `soft_ap_task::POOL` (7 536 / 9 080 / 424), `dhcp_task::POOL` 5 888, `spawn_programming::RESOURCES` 3 224, `PROG_REC` 1 844, `sync_persist_task::POOL` 1 912, `pairing_ui_task::POOL` 192.
- Tylko stacja: `domain::task::POOL`, `wifi_task::POOL`, `mdns`, `session`, `pairing_http`, `ping`, `loconet`, `PROTO_EVENTS`, `spawn_station::RESOURCES`, `STA_REC` — razem ~70 KiB.
- Krok 1 (godzina): jedno `StackResources<8>` i jeden rekord dla obu trybów → −5,0 KiB.
- Krok 2: zadania trybu programowania w pamięci zadań stacji. Na stabilnym Rust: jeden statyczny bufor i ręczne umieszczanie `embassy_executor::raw::TaskStorage<F>` z asercją rozmiaru i wyrównania (wymaga `unsafe`), albo jedno zadanie `mode_task` z `if programming { join(...).await } else { join(...).await }` — układ korutyny nakłada na siebie gałęzie. Drugi wariant jest prostszy, ale łączy budzenie zadań w `join`.
- Zysk: −20,1 KiB (AIC), −21,6 KiB (RTL), −13,2 KiB (AX dziś; po WX6 rząd 21 KiB, bo Soft-AP AX dostanie arenę jak RTL).
- Weryfikacja: suma `POOL` z `llvm-nm`; test obu trybów na płytce.

**R4. `http_task`.** `crates/app/src/net/provisioning/http.rs`: `TX_BUF` 4096 → 1536 (największa odpowiedź to `index.html`, wysyłana w kawałkach), `hdr` i `body_buf` w jednym buforze, `json` w `body_buf`. 14 528 → ~9 000 B. Ryzyko: wolniejsze wysłanie strony; ścieżka OTA zależy od `rx`, nie od `tx`.

**R5. Jedna kopia `PersistRecord`.** Dziś: `PERSIST_LOADED: Watch<_, PersistRecord, 4>` (1 880 B, `.data`), `STA_REC` / `PROG_REC` (po 1 844 B) i kopie w przyszłościach. Zmiana: jeden `Mutex<PersistRecord>` + `Watch<()>` jako powiadomienie. Zysk −3,7 KiB RAM i −1,9 KiB flasha. Dotyka też wariantów ESP (`longfred-app` wspólny).

**R6. Odbiór USB bez kopii.** AX: `ax_dongle::RX_BUF` 8 208 B to kopia bufora potoku, który już leży w USB SRAM (`Pipe::bulk_in` kopiuje). Zmiana: `Pipe::bulk_in_with(|dane| …)` i parsowanie agregatu w USB SRAM. Analogicznie RTL (`RX_TRANSFER` 4096 w statyku `RTL`) i AIC (2 × `[u8; 2048]` w przyszłości zadania). Ryzyko: czas przetwarzania wydłuża zajęcie potoku. [DO WERYFIKACJI: dostęp niewyrównany i szybkość odczytu z 0x4010_0000.]

**R7. Etykiety funkcji.** `proto::model::ThrottleSlot` = 1 412 B, z czego `labels: [ShortText; 32]` = 1 152 B; 9 slotów = 10,4 KiB. Warianty: `heapless::String<16, u8>` (17 B) → −5,5 KiB; etykiety tylko dla bieżącego slotu → −8 KiB. Wymaga decyzji produktowej (maksymalna długość etykiety na OLED).

**R8. `usb_task`.** `proto::webserial::FrameDecoder` 4 124 B (dwa bufory `MAX_RAW`) → dekodowanie COBS w miejscu (~2 KiB). `Handler::json` 2048 i `tx` 2 073 mogą dzielić bufor z ramką wejściową po jej obsłużeniu. −4 KiB.

**R9. `PROTO_EVENTS`.** Głębokość 96 wynika z jednej linii rostera WiThrottle (do 71 zdarzeń). Sesja używa `try_send` (gubi przy przepełnieniu). Zmiana na `send().await` w dekoderze pozwala zejść do 48 (−7,1 KiB) albo 32 (−9,5 KiB). Ryzyko: zmiana zachowania przy zalaniu zdarzeniami; dotyczy też ESP.

**R10. Drobne.** `board::dongle::NET` 4 + 4 ramki → 3 + 3 (−3,0 KiB); `rtl8852b::runtime::Shared::mgmt_rx` 6 × 1 KiB → kolejka bajtowa (−3 KiB); `mdns` `rbuf` / `rx_buf` 1536 → 768 (−1,5 KiB). Każde wymaga testu pod ruchem.

Suma: R1 + R2 + R3 + R4 + R5 + R6 + R8 = **−44,9 KiB (AX)**, ok. −48 KiB (AIC, RTL). Z R7, R9, R10: do ~−65 KiB.

### 4.4 Etap C — nakładka

Po etapach A obraz AX ma ~85 KiB zapasu flasha, a nakładka ~7,5 KiB wolnego (SRAMX 4,3 KiB, SRAM4 3,3 KiB po A1 + A2). Dalsze kroki to rezerwa na wypadek, gdyby WX4–WX8 urosły ponad prognozę.

**C0. Wykorzystać zwolnione miejsce.** Po A2 dopisać do `memory.x` wzorce małych modułów startowych (`efuse` 2,0, `mac_init` 0,8, `fwhdr` 0,6, `tables` 1,6, `txpwr` 1,4 KiB). Lepiej jednak zostawić to miejsce na przyrost `chip` w WX4.

**C1. Podmiana SRAMX po starcie — bez dodatkowego RAM.**

**Zrobione 2026-12-03 (D37, etapy.md):** podmieniane są oba regiony (SRAMX + SRAM4), nie tylko SRAMX; faza „start” = `probe` (przez `outlined`) i `chip::start` z `fwdl`, `power`, `dmac`, `rfk`, `mfw`, `fwhdr`, `mac_init`, faza „praca” = reszta `chip`, `tssi`, `iqk`, `channel`, `dpk`, `role`; fazy pod różnymi aliasami tego samego RAM (thunki lld), wspólne funkcje w `.text_keep`. AX −39,1 KiB flash (554,7 → 515,7 KiB), RAM bez zmian.

- Obserwacja: `chip::start` (26,6 KiB, 84 % SRAMX) działa raz na `bring_up`. Potem z modułu `chip` potrzebne są tylko małe funkcje (`set_channel`, `scan_start` / `scan_end`, `join`, `associated`, `leave`, `track`, `rfk_channel`, `add_station`; razem ~2 KiB z drop glue).
- Projekt:
  - faza „start": `chip::start` wydzielone do własnego modułu (np. `boot`), bo wzorce `memory.x` działają po nazwie modułu;
  - faza „praca": małe funkcje `chip` + `iqk` + `dpk` (grupa A bez `rfk` ≈ 21–23 KiB w RAM) + ewentualnie `channel` (9,2 KiB);
  - `ax_dongle::bring_up`: `ensure_phase(Start)` → `probe` → `chip::start` → `ensure_phase(Run)` → `chip::set_channel` → …; przy ponownym `bring_up` z powrotem faza „start". Podmiana tylko w zadaniu dongla, gdy nie istnieje żadna przyszłość sterownika (sesja zakończona).
- Warunki:
  - `chip::start` nie może wołać niczego z fazy „praca" (wołający jest wtedy zawieszony w SRAMX). `rfk::init` jest wołane ze `start`, więc `rfk` zostaje we flashu albo w SRAM4. Drobne funkcje inicjujące z `iqk` / `dpk`, jeśli są wołane ze `start`, muszą zostać rezydentne. [DO WERYFIKACJI w kodzie `chip::start`.]
  - `longfred-image overlay-refs` musi zgłaszać odwołania między fazami tego samego regionu.
  - Dwie sekcje pod tym samym adresem: polecenie `OVERLAY` skryptu linkera albo dwa regiony o tym samym początku z `--no-check-sections`. [DO WERYFIKACJI: obsługa w rust-lld z Rust 1.97.]
  - Plik `.ovl` z tablicą części (faza, region, długość, SHA-256 części). Sloty U2 64 → 128 KiB (0x010000 i 0x030000, w dzisiejszej rezerwie do 0x110000). Do zmiany: `proto::image::lpc55::OVERLAY_SLOT_SIZE`, `app::overlay::MAX_LEN`, `OVL_BUDGET` w skrypcie, limit w `OtaWriter::new`.
- Zysk: −20 KiB flash (`iqk` + `dpk`), do −29 KiB z `channel` [SZACUNEK z X3].
- Koszt czasu: dodatkowe ładowanie ~24–32 KiB na start dongla; przy 0,5 Mbit/s +0,4–0,5 s, przy HS_SPI pomijalne.
- Efekt uboczny: po fazie „start" SRAMX nie musi być zajęty w całości, co otwiera drogę do okien dla CASPER-a (§4.5).

**C2. Region 48 KiB: góra SRAM3 + SRAM4.**

- `memory.x`: `RAM` 256 → 224 KiB (0x2000_0000…0x2003_8000), nowy region 0x2003_8000…0x2004_4000 (48 KiB, ciągły z SRAM4). `_stack_start` spada na 0x2003_8000.
- Warunek: RAM statyczny + stos ≤ 224 KiB. Dziś AX: 197,5 + 45,6 (łańcuch) = 243 KiB — **nie mieści się**. Po R (−45) i S3 (łańcuch < 24): ~153 + 32 = 185 KiB — mieści się z zapasem ~39 KiB.
- Układ:
  - region trwały 48 KiB: `tssi` + grupa A (`iqk`, `dpk`, `rfk`) ≈ 43–45 KiB;
  - SRAMX podmieniany: faza 1 = grupa B (moduły startowe, 27,7 KiB), faza 2 = `chip::start`, po starcie grupa C + D (24,5 KiB) albo wolne dla CASPER-a.
- Wymaga podziału `chip::start` na kolejne etapy wołane z płytki (dziś `start` woła `power`, `dmac`, `fwdl` zagnieżdżone, więc faza 1 i 2 nie mogą się wymieniać w trakcie).
- Zysk: do −73 KiB flash (X3). Koszt: 32 KiB RAM, refaktor startu, format pliku, narzędzia.

**C3. Thunki do funkcji wydzielonych.** 287 thunków (2,9 KiB RAM) prowadzi do `OUTLINED_FUNCTION_*`. Wariant: dwuprzebiegowe linkowanie — po pierwszym przebiegu `image-tool` wypisuje sekcje `.text.OUTLINED_FUNCTION_N` wołane wyłącznie z nakładki, drugi przebieg dopisuje je do `.ovl_*`. Kruche (numeracja zależy od builda); robić dopiero, gdy zabraknie kilku KiB w regionie. [DO WERYFIKACJI: czy outliner daje osobne sekcje na funkcję.]

**C4. Inne zastosowania (pomysły, niezmierzone).**

- Obrazy AIC i RTL nie używają SRAMX ani SRAM4 (48 KiB wolne). Kod używany tylko chwilowo mógłby tam trafiać z U2: SAE (`p256` + `primeorder` + `wpa::sae` ≈ 10–12 KiB) albo cały tryb programowania (Soft-AP, HTTP, DHCP, `index.html`, JSON ustawień ≈ 35–40 KiB). Obraz RTL po A ma 115 KiB zapasu, więc nie jest to potrzebne.
- Po etapie A obrazy AIC + RTL prawdopodobnie zmieściłyby się w jednym (493 + ~83 KiB sterownika AIC ≈ 576 KiB [SZACUNEK]). To decyzja produktowa (D33), nie optymalizacja.

### 4.5 Krypto

Stan: programowe RustCrypto, 19,4–20,8 KiB kodu + ~1,5 KiB stałych; `longfred_wpa::crypto` 4,3 KiB kleju.

**K1. Hashcrypt (SHA-1, SHA-256, AES-ECB).**

- `embassy-nxp` (przypięta rewizja) ma `hashcrypt/lpc55.rs`: SHA-1, SHA-256, AES ECB / CBC / CTR. Nie używa SRAMX, więc nie koliduje z nakładką. [DO WERYFIKACJI w UM11126.]
- Zysk flash: znikają `sha1::compress` (2,4 KiB), `sha256::compress256` (1,8 KiB), `aes::soft::fixslice` (2,2–3,6 KiB) i część `digest`; dochodzi sterownik (~1,5–2,5 KiB). Netto **−4…−6 KiB** [SZACUNEK].
- Zysk czasu: PBKDF2 (4096 iteracji = 16 384 kompresji SHA-1), SHA-256 nakładki i obrazu OTA.
- Ryzyko: HMAC w PBKDF2 klonuje stan pośredni skrótu. Jeśli Hashcrypt w LPC55S69 nie pozwala wgrać stanu, każda iteracja kosztuje 4 kompresje zamiast 2. [DO WERYFIKACJI: funkcja „reload" w UM11126 / SDK.] Testy na hoście zostają na wersji programowej (trait `Crypto` z §9.4 planu).
- Rekomendacja: zrobić przy W8, głównie dla czasu. Po etapie A flash nie jest tu argumentem.

**K2. CASPER (P-256 dla SAE).**

- `embassy-nxp/src/casper/lpc55.rs` daje tylko operacje na dużych liczbach. Używa 8 KiB SRAMX w adresowaniu z przeplotem: z funkcji `interleave()` wynika 0x0400_0000…0x0400_0FFF i 0x0400_4000…0x0400_4FFF. [DO WERYFIKACJI w UM11126.]
- Warstwę ECC (pole, punkty, mnożenie skalarne, SSWU i pierwiastek dla H2E, stałoczasowość) trzeba napisać: ~4–6 KiB kodu [SZACUNEK]. Znika `p256` + `primeorder` + `crypto_bigint` + `sec1` + `der` + `const_oid` ≈ 9,8 KiB. Netto **−4…−6 KiB**.
- Konflikt z nakładką: `.ovl_x` zajmuje całe SRAMX. Możliwe wyjścia: (a) zostawić w `.ovl_x` dwie dziury po 4 KiB (−8 KiB nakładki, przy pełnych regionach nierealne bez C1 / C2); (b) po C1 / C2 SRAMX jest wolne po starcie, a SAE działa dopiero po starcie; (c) SAE programowo w AX.
- Rekomendacja: **nie robić dla rozmiaru.** Zysk ≤ 6 KiB przy wysokim ryzyku i braku testów na hoście. Wrócić tylko, gdy SAE okaże się za wolne (czas programowego SAE [DO WERYFIKACJI na płytce; dziś rdzeń ma 12 MHz, zegar 96 MHz niezrobiony]), a wtedy z wariantem (b).

**Drobne:** `der` / `const_oid` / `sec1` (2,4 KiB) są w obrazie głównie przez `Debug` typów błędów. Po A1 i A3 sprawdzić, czy zostały; jeśli tak — nie formatować błędów `p256` przez `{:?}`.

### 4.6 Zasoby do U2 i `.rodata`

Z pomiarów wynika, że „zasoby do U2" dają mało. Lista z §5.3 planu (splash, `index.html`, tablice RTL) to razem ~15 KiB w obrazie RTL i ~6 KiB w pozostałych.

**D1. `index.html`.** 5 164 B w każdym obrazie. `gzip -9` daje 2 003 B. Podawać z `Content-Encoding: gzip`, pakować w `build.rs` → **−3,2 KiB** bez zależności od U2. Wariant U2: −5,0 KiB, ale strona trybu programowania zależałaby od zawartości U2 i jej wersji — niezalecane.

**D2. i18n.**

- `ui::i18n`: 6 tablic po 1 112 B (3 języki × 2 zestawy podpowiedzi), różniących się 7 polami `HintRow`. v1b ma jeden rodzaj sterowania, więc wybór `HintSet` może być stałą wariantu → **−3,3 KiB**.
- `&'static str` (8 B) → offset `u16` do bloku tekstu języka: 139 × 3 × 6 B + 91 × 3 × 6 B ≈ **−4,0 KiB**. Większa przeróbka (dostęp przez funkcję).
- Teksty nieaktywnych języków do U2: nie robić (UI zależne od U2).

**D3. Tablice RTL8821A do U2.** ~9 KiB spakowanych (LZSS) w obrazie RTL: wpisy 3 384, 2 021, 1 025, 788, 684, 450 B i mniejsze. Zgodne z D31 („do U2, jeśli zabraknie flasha"). Po etapie A RTL ma 115 KiB zapasu — odłożyć.

**D4. Stałe sterownika AX do nakładki.** Wzorce w `memory.x` łapią tylko `.text.*`. Listy `ops::Op`, tablice kanałów i mocy używane wyłącznie przez `chip` / `tssi` leżą w `.rodata` jako anonimowe stałe bez nazwy modułu. Żeby je przenieść, trzeba nazwanych `static` z `#[link_section]` pod cechą crate'a. Zysk −5…−10 KiB flash [SZACUNEK; nie da się rozdzielić z mapy], kosztem miejsca w regionach. Sens dopiero po C1 / C2.

**D5. Fonty i splash.** Fonty 4 656 B, splash 896 B. `FONT_10X20` (2 400 B) ma jedno użycie; zastąpienie skalowanym 6×10 dałoby −2,4 KiB kosztem wyglądu. Niezalecane bez potrzeby. Do U2 nie przenosić (ekran startowy przed U2).

**D6. `.data`.** `PERSIST_LOADED` w `.data` (1 880 B kopii inicjalnej we flashu) — znika z R5.

### 4.7 Logi i `fmt` — wariant `defmt`

- Koszt logów w AX: ~55 KiB. Składniki: łańcuchy formatów (~6 KiB w `.rodata.str1.1` + część z 23 KiB tekstu), `core::fmt` (6,9 KiB) i `core::str` (4,9 KiB), 137 implementacji `Debug` (11,5 KiB) z nazwami wariantów, kod wywołań.
- `defmt`: łańcuchy poza obrazem (tablica w ELF-ie), argumenty jako surowe bajty, brak `core::fmt` na ścieżce logów. Oczekiwane zatrzymanie pełnych logów `info` za ~10–15 KiB zamiast ~55 KiB [SZACUNEK; bez builda].
- Koszt przejścia:
  - fasada makr (np. `longfred-log`) z zapleczem `log` (ESP, testy na hoście) albo `defmt` (LPC55); ~260 wywołań w `app`, `firmware-lpc55`, sterownikach i `ieee80211`;
  - `#[cfg_attr(feature = "defmt", derive(defmt::Format))]` przy typach drukowanych przez `{:?}` (rząd 100–150 typów);
  - różnice składni (`{:02x?}`, `{:#04x}`);
  - crate'y embassy: cecha `defmt` zamiast `log`;
  - dekodowanie wymaga ELF-a tego samego builda (`probe-rs`).
- Rekomendacja: **nie teraz.** A3 daje większość zysku za 2 godziny. `defmt` rozważyć, jeśli obraz wydania ma zachować logi `info`.
- Niezależnie: nie drukować przez `{:?}` całych struktur protokołów zewnętrznych (`edge_dhcp::Packet` / `Options`, `embassy_usb::control::Request`); drukować kod błędu.

---

## 5. Prognoza budżetu WX4–WX8

Przyrost kodu AX [SZACUNEK; punkt odniesienia: pełny sterownik RTL8811AU z Soft-AP, PS i BA to 39,4 KiB + ~12 KiB kleju płytki; SME, suplikant i P-256 są już w obrazie AX]:

| Etap | Zakres | Przyrost dziś | Po etapie A (× 0,87) |
|---|---|---|---|
| WX4 | klucze (CAM, H2C), ramki chronione, PMF / BIP, SAE przez wspólny SME | +8 (6–10) | +7 |
| WX5 | FT / 11k / 11v przez wspólny SME, ramki akcji, 5 GHz | +6 (4–8) | +5 |
| WX6 | Soft-AP: rola AP, beacon przez H2C, klienci, authenticator | +15 (12–18) | +13 |
| WX7 | PS, BA, HT / HE, 2SS | +20 (15–25) | +17 |
| WX8 | domknięcie obrazu, Diagnostyka | +3 | +3 |
| Razem | | **+52 (40–65)** | **+45 (35–57)** |

Współczynnik 0,87 = 521,0 / 600,5: nowy kod skorzysta z A1 i A2 jak istniejący.

Flash obrazu AX na WX8, budżet 608 KiB:

| Scenariusz | Dziś | WX8 (środek) | WX8 (góra) | Zapas (środek) |
|---|---|---|---|---|
| bez zmian | 603,9 | 656 | 669 | **−48** |
| A1 + A2 | 521,0 | 566 | 578 | +42 |
| A1 + A2 + A3 (`warn`) | ~505 | ~550 | ~562 | +58 |
| A1 + A2 + A3 (`error`) | ~485 | ~530 | ~542 | +78 |
| + C1 (podmiana SRAMX, −20) przy `warn` | ~485 | ~530 | ~542 | +78 |
| A1 + A2 + A5 (nightly), pełne logi | 499,8 | ~545 | ~557 | +63 |

Nakładka: część przyrostu WX4–WX7 trafi do `chip` (klucze, `join`, AP). Po A1 + A2 wolne jest 4,3 KiB w SRAMX i 3,3 KiB w SRAM4. Jeśli przyrost `chip` przekroczy ~4 KiB, potrzebne C1 albo rozbicie `chip` na moduły rozłożone między SRAMX i SRAM4.

Pozostałe obrazy (przyrost z etapów sprzętowych B — HS_SPI, DPD, WWDT / BOD, zegary — +6…+10 KiB [SZACUNEK]):

| Obraz | Dziś | Po A1 + A2 | Po A + B | Zapas |
|---|---|---|---|---|
| AIC | 502,1 | 444,0 | ~452 | ~156 |
| RTL | 563,5 | 493,1 | ~501 | ~107 |

RAM (KiB), z przyrostem statycznym AX w WX4–WX8 +10…+20 [SZACUNEK: arena Soft-AP rzędu 9 KiB jak w RTL, okna BA, klucze]:

| Obraz | RAM stat. dziś | Stos dostępny / potrzebny dziś | WX8 bez zmian | Po R (−45) i S3 | Stos dostępny / potrzebny po zmianach |
|---|---|---|---|---|---|
| AX | 197,5 | 58,5 / ≥ 45,6 | ~213 → stos 43 < 45,6 ✗ | ~168 | 88 / < 24 (albo 56 / < 24 po oddaniu 32 KiB nakładce) |
| RTL | 205,8 | 50,2 / ≥ 45,4 | ~206 | ~158 | 98 / < 24 |
| AIC | 206,9 | 49,1 / ≥ 33,9 | ~207 | ~159 | 97 / < 24 |

Obraz AX bez etapów S i R wyczerpie stos przed końcem toru WX, nawet jeśli flash się zmieści.

---

## 6. Nakładka — błędy i ryzyka

**N1. Nakładka poprzedniego obrazu może zniknąć w okresie próbnym (średnie).** **Zrobione 2026-12-02 (§9).**
`app::overlay::spare_slot` chroni tylko slot działającego obrazu. Obraz B na próbie (`BootState::Trial`) ma nakładkę w slocie 1, obraz A (cel powrotu) w slocie 0. Każdy zapis nakładki w tym czasie — kolejne OTA (`OtaWriter::decide`) albo `BlobBegin` z `chip` 0x40 (`usbcfg`) — trafia do slotu 0 i kasuje nakładkę A. Jeśli B nie zostanie potwierdzony, bootloader przywraca A bez nakładki: Wi-Fi AX nie wstaje (`BringUp::NoFirmware`), naprawa tylko przez USB.
Poprawka: odrzucać zapis nakładki, gdy `ota::boot_state() == Trial` (w `Lpc55Ota::flash_from_socket` i w obsłudze `BlobBegin`). Test: rozszerzyć `the_running_overlay_survives_updates` o stan próbny.

**N2. Obraz z niedziałającą nakładką zostaje potwierdzony (średnie).** **Zrobione 2026-12-02 (§9).**
`board::ota::confirm_boot` woła `mark_booted` po połączeniu z serwerem **albo po 60 s**. Obraz AX, którego nakładka nie daje się załadować, nie ma Wi-Fi, ale po minucie jest potwierdzany i nie ma powrotu.
Poprawka: w obrazie z nakładką przed `mark_booted` wymagać `overlay::find(digest).is_some()`. Szerzej: warunek „60 s" zastąpić warunkiem z §10.2 planu (domena w `Done` i Wi-Fi Ready albo LocoNet Connected).

**N3. Obrazy bez nakładki odrzucają plik OTA obrazu AX (funkcjonalne).** [DO WERYFIKACJI: czy zamierzone] **Decyzja 2026-12-02: bez zmian (§9).**
`Lpc55Ota::flash_from_socket` tworzy `OverlaySink` tylko, gdy działający obraz ma nakładkę (`overlay::digest()`). W obrazach AIC / RTL plik z prefiksem `LFOV` kończy się `ImageError::BadOverlay`, a `BlobBegin` z `chip` 0x40 daje `Status::Unsupported`. Przejście AIC / RTL → AX wymaga ISP i Web Serial, a D33 zakłada, że pilot „podaje, który obraz wgrać". Wystarczy przyjmować nakładkę w każdym obrazie (`running: None` → slot 0); koszt kilkuset bajtów.

**N4. Odczyt U2 blokuje executor (średnie; nie tylko nakładka).** **Zrobione 2026-12-02 (§9).**
`board::flash::BitBangSpi::transaction` jest w całości synchroniczne. `app::overlay::load` czyta po `CHUNK = 4096` B. Przy ~0,5 Mbit/s to ~65 ms bez oddania sterowania na kawałek, 12 razy z rzędu (zegar rdzenia jest dziś 12 MHz; przy 96 MHz ~8 ms [SZACUNEK]). W tym czasie stoją wszystkie zadania: enkoder, USB0, UI. To samo przy czytaniu firmware dongla (327 KiB).
Poprawka doraźna: `CHUNK` 256–512 B i `embassy_futures::yield_now()` między kawałkami. Docelowo HS_SPI (B4). [DO WERYFIKACJI: rzeczywisty czas `overlay: … loaded in … ms` na płytce.]

**N5. Regiony pełne (wysokie dla harmonogramu, nie dla poprawności).**
SRAMX 1 132 B wolne, SRAM4 496 B. Przepełnienie zatrzyma linkowanie przy pierwszej zmianie `chip.rs` / `tssi.rs` w WX4. A2 zwalnia 4,7 KiB i powinno wejść przed WX4.

**N6. Reguła `overlay-refs` jest szersza niż gwarancja „załadowane" (utajone).** **Zrobione 2026-12-02 (§9).**
`image-tool/src/overlay.rs`: `ALLOWED_CALLERS` dopuszcza każdą funkcję, której zdemanglowana nazwa **zawiera** `longfred_rtl8852b::`. Obejmuje to `runtime::RadioHandle` i kod generyczny `longfred_80211::sme::…::<rtl8852b::runtime::RadioHandle>`, które działają w zadaniu Wi-Fi na statyku `AX: Shared` istniejącym od startu — także **przed** `ensure_loaded`. Dziś żadna taka funkcja nie woła nakładki (sprawdzone: w `.ovl_*` są tylko `chip::*`, `tssi::*`, ich drop glue i `Debug` dla `StartError`), więc błędu nie ma. Jeśli WX4+ doda w `RadioHandle` bezpośrednie wywołanie `chip::…`, narzędzie go nie zgłosi, a skok w niezaładowany RAM skończy się `HardFault` bez handlera.
Poprawka: lista dozwolonych po stronie „po `bring_up`": `chip::`, `tssi::`, `runtime::serve` / `control` i ich domknięcia, `board::ax_dongle::`, `board::dongle::`; bez `runtime::RadioHandle` i bez generyków SME. Do tego `debug_assert!(LOADED)` na wejściach `RadioHandle`.

**N7. Dopasowanie sekcji po fragmencie nazwy (utajone).** **Zalecenie wdrożone 2026-12-02 (`note:` w `overlay-refs`, §9).**
`*(.text.*17longfred_rtl8852b4chip*)` łapie każdą monomorfizację, która ma w nazwie typ z `chip` jako parametr generyczny, także z innych crate'ów (np. metody `Channel<_, chip::X, N>`, `Option<chip::Radio>`, `Debug` typów błędów). Dziś trafia tak do SRAMX tylko `Debug` dla `StartError` (316 B). W drugą stronę: funkcje pomocnicze z innych modułów użyte wyłącznie przez `chip` zostają we flashu. Skutek to rozmiar i zaskoczenia, nie błąd. Zalecenie: `overlay-refs` niech drukuje listę symboli w `.ovl_*` spoza `chip::` / `tssi::` jako ostrzeżenie.

**N8. Thunki — 10,5 % nakładki.** Patrz §2.7 i C3.

**N9. Brak strażnika stosu przy planie „góra SRAM3".** Patrz §2.6, S1, S2. Dodatkowo: `_stack_start` = 0x2004_0000 = początek `.ovl_4`. Stos rośnie w dół, więc poprawne użycie nie koliduje, ale zapis poza tablicę w najstarszej ramce trafiłby w kod nakładki.

**N10. Uśpienie (B5).** DPD kończy się resetem — nakładka ładuje się od nowa, dobrze. Jeśli B5 użyje trybu z wyłączaniem retencji banków RAM, SRAMX i SRAM4 muszą zostać zasilone albo `LOADED` trzeba wyzerować. [DO WERYFIKACJI przy B5.]

**N11. Zegary SRAM1–4.** `__pre_init` ustawia bity 3–6 `AHBCLKCTRLSET0`. SRAMX nie ma osobnego bitu. [DO WERYFIKACJI w UM11126, razem z otwartym punktem z etapów o wartości rejestru po resecie.]

**Sprawdzone, bez zastrzeżeń:**

- Skrót wiąże nakładkę z konkretnym linkowaniem aplikacji: aplikacja niesie SHA-256 nakładki, a nakładka zawiera adresy bezwzględne flasha (thunki, pule literałów), więc identyczne bajty nakładki oznaczają identyczne cele.
- Błąd ładowania zostawia `LOADED = false`; częściowo zapisany region nie jest wykonywany.
- Długość regionów z symboli linkera zgadza się z rozmiarem sekcji (thunki są wewnątrz `__sovl_*`…`__eovl_*`).
- `blob::stored` czyta tylko nagłówek, więc `Hello` i `find` nie czytają całego slotu.
- Wykonywanie z SRAM4 (0x2004_0000) jest dozwolone w domyślnej mapie ARMv8-M. USB SRAM (0x4010_0000) leży w obszarze peryferiów (XN) i nie nadaje się na kod.

---

## 7. Kolejność wdrożenia

1. **Przed WX4:** A1, A2, S1, N1, N2, N4 (doraźnie), N6. Skutek: AX ~521 KiB, nakładka ~40,6 KiB, reset zamiast zawieszenia.
2. **Równolegle z WX4:** S2 (bramka stosu), S3, R1, R2, R3 krok 1, R4. Decyzja o A3 dla obrazów wydań, A4.
3. **Przed WX6 (Soft-AP AX):** R3 krok 2, R5, R6, R8. Pomiar wysokiej wody stosu na płytce.
4. **Rezerwa, gdy prognoza z §5 się nie sprawdzi:** A3 `error`, C1, A5, D1, D2, K1; C2 dopiero po 2. i 3.
5. **Nie robić bez nowego powodu:** K2 (CASPER), L1 (`defmt`), zasoby UI do U2, zmiany profilu builda.

Zmiany w dokumentach po wdrożeniu: `software.md` §5.3 (bramka RAM 280 KB kontra 224 KiB w skrypcie, stan rozmiarów, kolejność działań przy braku miejsca), `etapy.md` (wpis „Nakładka sterownika i budżet flasha": zapas, N1–N6).

---

## 8. Jak powtórzyć pomiary

```sh
# budżety trzech obrazów
./scripts/check-lpc55-size.sh

ELF=crates/firmware-lpc55/target/longfred-v1b-ax/thumbv8m.main-none-eabihf/release/longfred-v1b

# sekcje i największe symbole
llvm-size -A $ELF | grep -E '^\.(vector_table|text|rodata|data|bss|ovl)'
llvm-nm --print-size --size-sort --radix=d -C $ELF | tail -80

# RAM: areny zadań
llvm-nm --print-size --size-sort --radix=d -C $ELF | grep '::POOL$'

# nakładka: thunki i drop glue
llvm-nm -C $ELF | grep -c 'Thumbv7ABSLongThunk'
llvm-nm --print-size --radix=d -C $ELF | grep drop_glue | awk '{s+=$2} END {print NR, s}'

# ścieżki w obrazie
llvm-objcopy -O binary --only-section=.rodata $ELF /tmp/ro.bin
strings -n 8 /tmp/ro.bin | grep -c '/home/\|/rustc/'

# stos: najgłębsze łańcuchy wywołań bezpośrednich (od 2026-12-02 także w check-lpc55-size.sh)
cargo run -q -p longfred-image-tool -- stack-depth $ELF

# mapa linkera (klasyfikacja .rodata) — osobny katalog wyjściowy
cd crates/firmware-lpc55 && cargo build --release --target-dir /tmp/lf-map \
  --no-default-features --features image-ax \
  --config "target.thumbv8m.main-none-eabihf.rustflags=['-C','link-arg=-Map=/tmp/lf-ax.map']"

# ramki stosu
llvm-objdump -d --no-show-raw-insn -C $ELF | grep -E '^[0-9a-f]+ <|sub(\.w)?\s+sp, (sp, )?#'

# rozmiary typów
llvm-dwarfdump --debug-info $ELF | grep -A6 'DW_AT_name.*("DomainState")' | grep byte_size
```

Uwagi do eksperymentów:

- Tablica `rustflags` z `--config` **dopisuje się** do tej z `.cargo/config.toml`. Nie powtarzać `-Tlink.x`, bo linker zgłosi „region 'FLASH' already defined".
- Wariant nightly na stabilnym kompilatorze (tylko do pomiaru): `RUSTC_BOOTSTRAP=1 cargo build … -Zbuild-std=core -Zbuild-std-features=optimize_for_size` z flagami `-Zlocation-detail=none -Zunstable-options -Cpanic=immediate-abort`. Stara cecha `panic_immediate_abort` w `build-std-features` kończy się błędem kompilacji `core` w 1.97.
- Każdy katalog wyjściowy pełnego builda to 530–750 MB. Przy `/tmp` na tmpfs kilkanaście równoległych buildów wyczerpuje pamięć (objaw: `ld terminated with signal 7`).

---

## 9. Wdrożenie 2026-12-02 [POMIAR]

Wszystkie liczby z `./scripts/check-lpc55-size.sh` na repozytorium (stabilny Rust 1.97.0), po każdym kroku. Stos: `longfred-image stack-depth` (§9.2). Bootloader bez zmian, 5,4 KiB.

### 9.1 Flash i RAM statyczny, KiB

| Krok | AIC flash / RAM | RTL flash / RAM | AX flash / RAM | Nakładka |
|---|---|---|---|---|
| Przed (§2) | 502,1 / 206,9 | 563,5 / 205,8 | 603,9 / 197,5 | 46,4 |
| A1 | 447,3 | 502,8 | 538,2 | 44,9 |
| + A2 | 445,3 | 494,1 / 205,3 | 523,0 | 39,8 |
| + A3 (`warn`) | 428,8 | 475,8 | 506,0 | 39,8 |
| + S1–S3 | 428,4 / 206,9 | 473,5 / 205,3 | 503,9 / 197,5 | 39,8 |
| + R1, R3 krok 1, R4 | 429,9 / 194,4 | 475,2 / 193,3 | 505,5 / 185,0 | 39,8 |
| **+ R2 (stan końcowy)** | **429,9 / 189,8** | **475,2 / 188,7** | **505,5 / 180,4** | **39,8** |
| Zmiana | **−72,2 / −17,1** | **−88,3 / −17,1** | **−98,4 / −17,1** | **−6,6** |

W „RAM statycznym” jest teraz też `.uninit` (12 B rekordu przyczyny resetu). Ścieżki źródeł w `.rodata` obrazu AX: 181 → ~22 (zostają ścieżki z makr `include_*` i `file!()` w zależnościach; bramka w skrypcie: ≤ 48). Drop glue w AX: 447 → 210 funkcji (5672 B).

### 9.2 Stos

Narzędzie `longfred-image stack-depth <elf>` (`crates/image-tool/src/stack.rs`) zastępuje ręczną analizę z §1:

- ramka funkcji = suma `push` / `push.w` / `str.w …, [sp, #-n]!` / `vpush` / `sub sp` / `sub.w` / `subw` w jej kodzie;
- krawędzie: `bl`, `b.w` i skoki warunkowe / 16-bitowe poza funkcję; thunki lld (`__…Thunk_<cel>`) rozwiązane do celu; pule literałów (`$d`) pomijane;
- korzenie: funkcje bez wołających (wątki zadań executora, wektory); rekurencja przerywana i zgłaszana;
- bramka w `check-lpc55-size.sh`: najgłębszy łańcuch × 1,2 + 4096 B na przerwania ≤ `_stack_start − _stack_end`.

Nadal bez wywołań pośrednich (vtable, `dyn`) — dolne oszacowanie, nie pomiar.

| Obraz | Łańcuch przed (narzędzie, po A1–A3) | Łańcuch po | Potrzebne po | Dostępne przed → po | Najgłębszy korzeń po |
|---|---|---|---|---|---|
| AIC | 33,0 | **20,7** | 28,9 | 49,1 → **66,2** | `domain::task` (ramka 17 080 B) |
| RTL | 43,6 ✗ (56,3 > 50,7) | **24,8** | 33,7 | 50,7 → **67,3** | `wifi_task` |
| AX | 43,6 | **29,6** | 39,5 | 58,5 → **75,6** | `dongle_task` → sesja AX → `chip::start` |

Co zmniejszyło ramki:

- `longfred_80211::outline::outlined()` — future-opakowanie z `poll` `#[inline(never)]`. Bez niego `poll` kroków SME (`sae_auth`, `handshake`, `connect_auth`, `ft_roam`, `scan`, `secure_join`, `supervise`…) i sesji dongla wchodził w ramkę wołającego i ramki się sumowały. Musi być strukturą: opakowanie `async fn` podwaja future (miejsce na przeniesiony argument) — w pierwszej próbie `wifi_task` POOL 13,2 → 51,3 KiB. `wifi_task`: RTL 44,6 → 25,4 KiB, AX 44,6 → 24,5 KiB.
- `RxPath` AIC (`aic8800::rx_path`) z `const fn new` w `ConstStaticCell` zamiast `StaticCell::init_with` (wartość budowana na stosie): łańcuch `dongle_task` AIC 33,8 → 12,5 KiB.
- R2 (bez kopii `PersistRecord` w ścieżce poleceń): `domain::task` 26,3 → 21,2 KiB.
- **Nie zadziałało:** `UiWorld` w `StaticCell` + `#[inline(never)]` — łańcuch domeny 26,9 → 42,0 KiB (`UiWorld::new` z ramką 15 KiB). Wycofane.

S1: `__pre_init` ustawia `MSPLIM` = `_stack_end` (wyrównane do 8). `HardFault` (`board::fault`, asembler w `.HardFault.user`) zeruje `MSPLIM`, przenosi `MSP` na `_stack_start`, zapisuje przyczynę (`StackOverflow` przy `UFSR.STKOF`, inaczej `HardFault`) w `.uninit.longfred.reset_cause` (magia + przyczyna + negacja) i resetuje. Panika zapisuje `Panic`. `main` loguje przyczynę po następnym starcie (`warn`). Koszt ~0,1 KiB.

### 9.3 Zrobione — szczegóły

- **A1** — handler paniki: `log::error!("panic")`, przyczyna, reset; `{info}` tylko z cechą `panic-info` (`make … V1B_PANIC_INFO=1`). Clippy obrazu z tą cechą w `make clippy-v1b`.
- **A2** — `usb1_host`: bez `Armed` i `Drop`. `Pipe::armed`; `bulk_out` / `bulk_in` / `control` najpierw `disarm()` (bit skip w ATLPTDS, wyzerowanie `W3_A` i V, zdjęcie skip, skasowanie DONE); `free_pipes` czyści wszystkie PTD pod skip. Future porzucony w trakcie (timeout, `select`) zostawia PTD aktywny do następnego użycia tego potoku albo `free_pipes`.
- **A3** — cechy: `image-aic` / `image-rtl` / `image-ax` = `image-*-dev` + `log-warn` (`log/release_max_level_warn`); `make … V1B_LOG=dev` buduje `image-*-dev` z pełnymi logami. Uwaga: `log` bierze najostrzejszy poziom z całego grafu cech.
- **S2** — §9.2. Skrypt sprawdza też ścieżki źródeł w `.rodata` (offset z `readelf -SW`; `objcopy` hosta nie czyta ELF ARM).
- **S3** — częściowo, §9.2.
- **N1** — `app::overlay::spare_slot` / `writer` zwracają `None`, gdy `ota::boot_state() == Trial` (także między `mark_updated` a resetem). OTA: błąd „an update is on trial: upload again after it is confirmed”; `BlobBegin` nakładki → `Status::Busy`. Testy: `no_slot_is_free_while_an_update_is_on_trial`, druga aktualizacja w stanie próbnym w `ota`.
- **N2** — `board::ota::confirm_boot` w stanie próbnym, w obrazie z nakładką: `app::overlay::verify` (SHA-256 slotu, 3 próby przy błędzie flasha); niepowodzenie → bez `mark_booted`, log `error`; następny reset wraca do poprzedniego obrazu. Warunek „60 s” z §10.2 bez zmian.
- **N3** — decyzja: bez zmian. `OtaWriter::finish` porównuje nazwę obrazu z działającym, więc OTA między typami obrazów jest odrzucane niezależnie od nakładki. Zmiana typu obrazu: ISP/SWD, potem nakładka przez Web Serial z obrazu AX. Do D33 („podaje, który obraz wgrać”) wystarcza komunikat.
- **N4** — `CHUNK` 4096 → 512 B i `embassy_futures::yield_now()` po każdym kawałku. Odczyt jednego kawałka nadal blokuje (~8 ms przy 0,5 Mbit/s [SZACUNEK]). Odczyt firmware dongla bez zmian.
- **N6** — `overlay-refs`: symbole nakładki = symbole zdefiniowane w sekcjach `.ovl_*` (nie po adresie: `_stack_start` = początek `.ovl_4`); wołający dozwoleni tylko `board::ax_dongle::`, `board::dongle::` (po własnej ścieżce funkcji, nie po parametrach generycznych) i `embassy_executor::raw::…<__dongle_task_task…>`; pozostali wołający sprawdzani rekurencyjnie aż do dozwolonego albo korzenia. Odwołania danych i funkcje bez wołających → błąd. `RadioHandle` i generyki SME już nie są dozwolone. Test: `only_the_dongle_session_may_call_into_the_overlay`. `debug_assert!(LOADED)` w `RadioHandle` — nie dodane (build wydania i tak go pomija).
- **N7** — `overlay-refs` drukuje `note:` dla symboli w `.ovl_*` spoza `chip::` / `tssi::` (dziś `Debug` dla `StartError` i drop glue).
- **R1** — `AbStore::load` z jednym buforem sektora (ponowny odczyt slotu, gdy potrzebny). Test `newest_copy_in_either_slot_wins_and_a_bad_one_falls_back`.
- **R2** — `StorageCmd::ReplaceRecord` bez danych; rekord w statycznym slocie `REPLACEMENT` (`heapless::Vec<_, 1>`, żeby został w `.bss` — `Option` dawał 1,8 KiB w `.data` i tyle samo flasha); `try_replace_record` → `false`, gdy inna zamiana czeka albo kanał jest pełny. `STORAGE_CTRL` 832 B.
- **R3 krok 1** — jedno `StackResources<max(8, 4)>` i jeden rekord HTTP (`HTTP_REC`) dla trybu programowania i stacji (wykluczają się).
- **R4 częściowo** — `TX_BUF` 4096 → 1536 B, `GET /settings` serializuje do bufora ciała (bez `JSON_MAX`). Połączenie buforów nagłówka i ciała — nie zrobione.

### 9.4 Pominięte

- Zgodnie z zakresem: C1 / C2 (podmiana SRAMX, region w SRAM3), K2 (CASPER), L1 (`defmt`), A5 (nightly).
- A4 (`--remap-path-prefix`): po A1 zostało ~22 ścieżek, zysk ≤ 2 KiB [SZACUNEK].
- Ramka `domain::task` (17 KiB, `UiWorld` / `DomainState`) — wymaga przebudowy inicjalizacji UI (próba z `StaticCell` pogorszyła wynik).
- R3 krok 2, R5–R10, C0, C3, D1–D4, K1.
- `software.md` §5.3: bramka RAM 280 KB kontra 224 KiB w skrypcie — do uzgodnienia.

### 9.5 Do weryfikacji na płytce

- A2: timeout EP0, odłączenie dongla w trakcie bulk, ponowna enumeracja po porzuconym transferze.
- S1: SRAM zachowuje rekord po `SYSRESETREQ`; wymuszona panika i rekurencja kończą się resetem z przyczyną w logu następnego startu; `MSPLIM` nie zgłasza fałszywych przepełnień.
- Wysoka woda stosu (malowanie stosu) kontra §9.2 — narzędzie nie widzi wywołań pośrednich.
- N2: obraz AX z uszkodzoną nakładką nie jest potwierdzany i wraca do poprzedniego.
- N4: czas `overlay: … loaded in … ms` z `CHUNK` 512 i responsywność enkodera / USB0 w trakcie.
- Ładowanie nakładki 39,8 KiB i bring-up AX po zmianach w `overlay-refs` i A2.

## 10. Flash — wdrożenie 2026-12-03 [POMIAR]

Po WX7 / WX8 (AX 555,6 KiB). Z propozycji wybrane: zwięzłe błędy w logach, zasoby, przebudowa `runtime::control` (próba) i nakładka dwufazowa (osobna ocena). Zamiast przenosić zasoby do U2 strona jest kompresowana: fonty i i18n w U2 wymagałyby kopii w RAM, bo rysowanie jest synchroniczne. Użytkownik odrzucił większą nakładkę kosztem RAM i wyłączenie SAE / FT.

### 10.1 Flash, KiB (kolejne kroki, każdy po poprzednim)

| Krok | AIC | RTL | AX |
|---|---|---|---|
| start (WX8) | 429,9 | 476,3 | 555,6 |
| `Brief` w logach `warn` / `error` | 426,9 | 473,0 | 548,6 |
| `esp-hal-dhcp-server` bez cechy `log` | 417,8 | 467,8 | 543,6 |
| bez `Debug` dla `str` (`fail_on`, ID U2) | 417,5 | 463,6 | 539,1 |
| `ax_dongle::AX` w `.bss` | 417,5 | 463,6 | 523,1 |
| `index.html` skompresowany gzipem | **414,6** | **460,6** | **520,2** |

RAM statyczny się nie zmienił (189,8 / 188,7 / 198,7 KiB), nakładka zmalała z 40,9 do 40,7 KiB. Razem z nakładką dwufazową (D37, etapy.md): AIC 414,3, RTL 460,3, **AX 480,8 KiB**, nakładka 87,9 KiB (dwie fazy). Kroki wpływają na siebie nawzajem: wspólny kod `fmt` znika dopiero wtedy, gdy nikt go już nie używa. Podział zysku między kroki zależy więc od ich kolejności.

### 10.2 Szczegóły

- **`Brief(&e)`** — moduł `longfred_80211::brief` z kopią w `longfred_app::brief`, bo `app` nie zależy od `longfred-80211`.
  - W obrazach wydań cecha `log-warn` włącza `brief-log` w obu crate'ach. Wtedy wypisywany jest tylko wariant enuma (`#2` albo jawny dyskryminant), a w obrazach `-dev` pełny `Debug`.
  - Numer wariantu pochodzi z `mem::discriminant` przez `Hash` do własnego `Hasher`. Część generyczna to tylko odczyt znacznika (~30 B na typ), formatowanie jest w jednej funkcji.
  - Zmienionych ~70 wywołań `warn!` / `error!` w `app`, `firmware-lpc55`, sterownikach i `ieee80211`. `ax_dongle::fail` i `rtl_dongle::fail` dostają `&Brief(&e)`.
  - Testy: numery wariantów (z niszą, `repr(u8)`, `Result`, `Option<NonZero>`) i formatowanie w obu trybach (`cargo test … --features longfred-80211/brief-log,longfred-app/brief-log`).
- **`overlay-refs`:** `Brief<T>` z typem sterownika w nazwie trafia do nakładki przez wzorzec w `memory.x`, tak jak drop glue. Wpis vtable `Debug` takiego `Brief<chip::…>` jest więc dopuszczony na tej samej zasadzie co metoda typu sterownika (`LOG_WRAPPERS` w `image-tool`).
- **DHCP Soft-AP:** ostrzeżenia `esp-hal-dhcp-server` formatowały cały pakiet (`DhcpOption`, `Packet`, `Options`: ~1,7 KiB kodu `Debug` plus napisy). Cecha `log` jest wyłączona we wszystkich obrazach, także ESP.
- **`Debug` dla `str`** (550 B kodu plus tablice Unicode `escape_debug`):
  - `fail("pipes", &"IN")` zastąpione przez `fail_on(krok, powód)` z `{}`;
  - błąd U2 w `main` rozbity na zły JEDEC ID (`{:02x?}`) i błąd magistrali (`Brief`).
- **`.data` → `.bss`:** `rtl8852b::runtime::Shared` miało `nss: Cell::new(1)`. Ten jeden niezerowy bajt trzymał całą statyczną `ax_dongle::AX` (16 KiB, głównie pula `RxReorder`) w `.data`, czyli z kopią we flashu. Teraz 0 oznacza „nieznane”, a odczyt robi `.max(1)`. W `.data` zostają 3 KiB, z czego `PERSIST_LOADED` to 1,8 KiB (nisza `Option<PersistRecord>`).
- **`index.html`:** `build.rs` crate'u `app` kompresuje stronę przez miniz_oxide, z nagłówkiem gzip bez czasu, więc wynik jest powtarzalny. Serwer wysyła ją z `Content-Encoding: gzip` (5,2 → 2,0 KiB). Test sprawdza, że rozpakowana kopia jest równa plikowi źródłowemu, oraz CRC-32 i długość ze stopki.
- **`runtime::control` (próba, wycofana):** profil wywołań pokazuje, że 10,9 KiB to wkompilowane jednorazowe ciała `role` / `ap` / `ps` (H2C), a nie powtórzony kod. Wyniki:
  - wydzielenie poleceń AP do osobnej przyszłości (`outlined`): −0,2 KiB;
  - wydzielenie także poleceń STA: +1,1 KiB;
  - `outlined` dla bloku `track`: bez zmian.

  W repo nic nie zostało.
- **Pomiar:** obrazy zbudowane w innym katalogu (kopie robocze) różnią się o ~1 KiB, bo ścieżki plików z miejsc wywołań logów trafiają do `.rodata` (A4, §9.4; `trim-paths` w cargo 1.97 jest nadal niestabilne). Porównywać można tylko obrazy z tego samego katalogu.

### 10.3 Do weryfikacji na płytce

- Logi obrazu wydania pokazują `#n` w miejscu błędów (numer wariantu według kolejności deklaracji). Pełne błędy daje `make … V1B_LOG=dev`.
- Strona trybu programowania z `Content-Encoding: gzip` działa w przeglądarkach telefonów, także w oknie „captive portal” iOS i Androida.
- AX: `ht_caps` po starcie dongla bierze `rx_nss` z chipa (przed startem 0 jest czytane jako 1).

## 11. LocoNet — 2027-01-01 [POMIAR]

Obrazy `origin/main` i gałęzi zbudowane w tym samym katalogu, Rust 1.101.

| | AIC | RTL | AX |
|---|---|---|---|
| RAM statyczny przed, B | 176 828 | 176 268 | 186 492 |
| RAM statyczny po, B | 176 188 | 175 628 | 185 860 |
| Zmiana RAM | **−640** | **−640** | **−632** |
| Zmiana flasha, B | −88 | −92 | −64 |

- **Adapter LocoNet poza sesją IP:** `net::session::task::POOL` 3280 → 2632 B. Enum `Adapter` miał 672 B przez wariant, którego sesja IP nigdy nie tworzy.
- **Odbiór na przerwaniu FC7:** +12 B na `RX_WAKER`, bez bufora w RAM. Znika odpytywanie UART-u co 100 µs, także w trybie Wi-Fi bez kabla.
- **Nie robione:** LocoNet jako moduł ładowany z U2. Kod (ok. 10,5 KiB) działa z flasha i nie zajmuje RAM, a jego zmienne to ok. 2 KiB. Moduł uzależniłby LocoNet od U2.

Do weryfikacji na płytce: obciążenie procesora przed i po (odpytywanie: szacunek 8–70 % przy 12 MHz), odbiór przy dużym ruchu na magistrali, przejęcie loka i F9+ z prawdziwą centralą.
