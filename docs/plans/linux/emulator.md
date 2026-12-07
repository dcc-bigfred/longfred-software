# Emulator pilota na Linuksa (`VARIANT=linux-amd64`) — plan

Data: 2026-12-06. Dotyczy repozytorium `longfred-software`.

**Stan:** zatwierdzony przez użytkownika 2026-12-06; zaimplementowany i przejrzany; workflow CI jeszcze nieuruchomiony. Legenda: `[x]` zrobione, `[~]` w toku, `[ ]` do zrobienia.

**Cel:** uruchomić pilota jako aplikację na Linuksa (ekran, przyciski, sieć hosta), żeby szybko sprawdzać zmiany w interfejsie i zachowaniu. Ten sam kod `longfred-app` / `-ui` / `-proto` co na sprzęcie.

**Zasady kodu:** [ARCHITECTURE.md](../../../ARCHITECTURE.md), [CODING-GUIDELINES.md](../../../CODING-GUIDELINES.md). Kod, komentarze i README po angielsku, plany po polsku.

---

## 1. Decyzje

| # | Decyzja |
|---|---|
| L1 | Natywna binarka: nowy crate `crates/firmware-linux` (pakiet `longfred-firmware-linux`, binarka `longfred-emu`), równorzędny z `firmware-esp32c6` i `firmware-lpc55`. Nie jest to `variant-*` w crate ESP. Emulacja pliku `.bin` (QEMU, Wokwi, Renode) odrzucona. |
| L2 | Emulowana płytka wybierana w czasie działania: `--board longfred-v1a-rev1` (domyślna), `longfred-v1a-rev2`, `markwtech-v1-1`. |
| L3 | Sprzęt jest udawany na poziomie I²C i pinów, a nie zdarzeń: prawdziwe sterowniki z `longfred-app` (`tca9555`, `charger`, `Ssd13xx` + `I2cPanel`, `buttons::debounced`) rozmawiają z modelami układów. |
| L4 | Wi-Fi udawane: skan zwraca jedną sieć `test`, hasło `12345678`. Link stosu IP wstaje dopiero po udanym połączeniu. |
| L5 | Sieć przez `passt` (userspace, bez roota). Emulator sam uruchamia i zamyka proces `passt`. Bez `passt` emulator działa dalej, bez sieci, z czytelnym komunikatem. |
| L6 | Adresy gościa: `10.0.2.15/24`, brama `10.0.2.2` = `127.0.0.1` hosta. Domyślnie `passt` daje gościowi adres hosta; BigFred na tym samym komputerze ogłasza się wtedy adresem, który gość uważa za własny, i połączenie się nie udaje. |
| L7 | mDNS: `passt` nie przenosi multicastu, więc robi to pośrednik na poziomie ramek. Pakiety gościa do `224.0.0.251:5353` wychodzą przez socket hosta, a odpowiedzi wracają do gościa jako ramki. `app::net::mdns::task` działa bez zmian, razem z sondą HTTP BigFreda i autopołączeniem. |
| L8 | Tryb programowania działa bez Soft-AP (zmiana 2026-12-06 na prośbę użytkownika): strona ustawień z `longfred-app` jest dostępna na hoście pod `http://127.0.0.1:8080/`, bo `passt` przekierowuje ten port na port 80 gościa. Tylko loopback, bo strona podaje i przyjmuje hasła Wi-Fi. Wgrywanie firmware'u przez stronę i OTA po HTTP nie są zaimplementowane: odpowiedź z błędem albo wpis `info` w logu. |
| L9 | Kolejność startu jest powielona w `main` nowego crate'u (jak w LPC55), bez wynoszenia jej do `app`. |
| L10 | Tryb bez okna ze skryptem wejścia i zrzutami PNG, żeby zachowanie dało się sprawdzać automatycznie (testy, CI, agent). |

Dozwolone zmiany poza nowym crate'em: przeniesienie `MarkwtechSurface` do `longfred-app` (E4), ewentualnie drobna zmiana widoczności. Obrazy ESP i LPC55 nie mogą zmienić zachowania.

---

## 2. Budowa

| Moduł | Zadanie | Styk w `longfred-app` |
|---|---|---|
| `main.rs`, `cli.rs` | argumenty, start, spawn tasków | `board::platform::register`, `system::set_reset_hook` |
| `board.rs` | opisy emulowanych płytek: descriptor, mapa pinów, surface | `VariantDescriptor`, `ControlSurface` |
| `hw/i2c.rs` | `FakeI2c`: `embedded_hal_async::i2c::I2c`, rozsyła transakcje po adresach, NACK dla braku układu | — |
| `hw/ssd1306.rs` | 0x3C: dekoder komend, GDDRAM 128×64, obrót (A0/A1, C0/C8), AE/AF | `ui::panel::{I2cPanel, Ssd13xx}`, `ui::render::run` |
| `hw/tca9555.rs` | 0x20, 0x21: rejestry input / output / polarity / config, linia INT (kasowana odczytem) | `input::tca9555::run` |
| `hw/wiring.rs` | okablowanie v1a: przyciski do GND, dźwignia, J6 jako przełącznik o 6 nóżkach | — |
| `hw/sgm41511.rs` | 0x6B: rejestry z wartościami po resecie, REG08 (power good, stan ładowania), REG09 | `power::charger::run` |
| `hw/pin.rs` | `FakePin`: `InputPin` + `Wait` (EStop, przycisk enkodera, INT) | `input::buttons::debounced` |
| `controls.rs` | stan fizycznych kontaktów; jedno API dla okna i skryptu | `RAW_CHANNEL` (enkoder, klawiatura MarkWTech) |
| `gui.rs` | okno SDL2 (`sdl2` wprost; `embedded-graphics-simulator` rysuje piksele i zapisuje PNG, bo jego `Window` zamienia Esc na zamknięcie i nie zgłasza utraty fokusu), mapa klawiszy | — |
| `script.rs` | komendy z pliku lub stdin, zrzuty PNG | — |
| `storage.rs` | plik 4 KiB z tym samym kodekiem co NVS | `storage::PersistBackend`, `ensure_identity` |
| `power.rs` | próbki baterii, sen | `report_sample`, `wait_for_sleep` |
| `net/wifi.rs` | `FakeWifi` | `WifiControl`, `run_connection` |
| `net/passt.rs` | proces `passt`, ramki z 4-bajtową długością (big endian) na sockecie unixowym | `NetBridge` z `longfred-80211` jako sterownik embassy-net |
| `net/mdns.rs` | pośrednik mDNS (L7) | — |

**Model J6 musi być niezależny od firmware'u.** Opisuje sprzęt: nóżka 4 to wspólny styk, rev1 ma nóżkę *k* na padzie 7−*k*, pad 4 to GND, pozostałe pady idą na U6.P10–P14 (pad 1→P10, 3→P11, 2→P12, 5→P13, 6→P14). Pin czyta 0, gdy jest połączony z GND albo z pinem sterowanym w stan niski. Nie wolno wyliczać go z `LONGFRED_V1A_REV*_TCA9555`, bo test sprawdzałby mapę nią samą.

**Wątki:** okno w wątku głównym, executor embassy (`platform-std`, `executor-thread`) w osobnym. `CriticalSectionRawMutex` z `critical-section/std` jest bezpieczny między wątkami.

**Reset:** `exec` samego siebie z tymi samymi argumentami. Uruchomiony `passt` musi się przy tym zamknąć. Skrypt nie może zacząć się od początku w pętli: po resecie w trybie skryptu wykonywany jest dalszy ciąg.

**Sen:** po `wait_for_sleep` panel jest zgaszony, a emulator czeka na przycisk enkodera (jak GPIO0 na sprzęcie) i robi reset.

### Klawisze

| Klawisz | v1a | MarkWTech |
|---|---|---|
| strzałki, Enter | joystick, wciśnięcie | lewo / prawo |
| `0`–`9` | F0–F8 | cyfry klawiatury |
| `-`, `=` | — | `*`, `#` |
| Esc | Back (`Stop`) | Back |
| Spacja | EStop | Stop |
| `M` | Menu | Menu |
| Shift lewy / prawy | Shift1 / Shift2 | — |
| PgUp / PgDn, kółko myszy | enkoder | enkoder |
| `E` | przycisk enkodera | przycisk enkodera |
| `Z` / `X` / `C` | dźwignia: tył / środek / przód | — |
| `U` | USB podłączone / odłączone | to samo |
| `P` | zrzut ekranu PNG | to samo |

Powtórzenia klawiszy z systemu są ignorowane. Mapa jest wypisywana przy starcie. Utrata fokusu okna zwalnia wszystkie przyciski.

### Argumenty

`--board`, `--state <plik>` (domyślnie `$XDG_STATE_HOME/longfred-emu/<board>.bin`), `--ssid`, `--psk`, `--server <host:port[/withrottle|z21|bigfred]>` (wybrany po uzyskaniu IP; `localhost` i `127.*` zamieniane na `10.0.2.2`), `--passt <ścieżka>`, `--no-net`, `--prog-port <port>` (strona trybu programowania, domyślnie 8080), `--battery <0-100>`, `--usb`, `--scale <n>` (piksele okna na piksel OLED, domyślnie 2), `--headless`, `--script <plik|->`, `--no-watchdog`. Poziom logów z `RUST_LOG` (domyślnie `info`).

### Skrypt

Jedna komenda w linii, `#` zaczyna komentarz: `tap <przycisk> [ms]`, `press <przycisk>`, `release <przycisk>`, `latch <przycisk>`, `enc <±n>`, `lever <fwd|mid|rev>`, `usb <on|off>`, `wait <ms>`, `shot <plik.png>` (sam OLED), `panel <plik.png>` (cały pilot), `quit`. Nieznana komenda lub przycisk kończy program błędem z numerem linii.

---

## 3. Etapy

Każdy etap kończy się zielonymi: `cargo fmt --all -- --check`, `cargo clippy -p longfred-firmware-linux --all-targets --target x86_64-unknown-linux-gnu -- --no-deps -D warnings` (`--no-deps` jak w `make lint`: bez niego `-D warnings` trafia też w `longfred-proto` i `longfred-app`), testami nowego crate'u i `longfred-app`, `./scripts/check-variant-cfgs.sh`, buildem `make build` (ESP, v1a rev1). Potem przegląd.

### E1. Pilot bez sieci

- [x] Crate w `members` (nie w `default-members`), CLI, rejestracja platformy, reset, trwałe ustawienia w pliku (zapis atomowy).
- [x] `FakeI2c` i modele SSD1306, TCA9555 ×2, SGM41511; `FakePin`; okablowanie v1a rev1 i rev2.
- [x] Okno z mapą klawiszy (sprawdzone przez koordynatora w prawdziwym oknie X11 pod osobnym Xwayland 1920x1080, okno 468x894); tryb bez okna, skrypt, zrzuty PNG.
- [x] Bateria, USB, sen, reset. Tryb programowania: wpis `info`, flaga skasowana (zastąpione przez E2b).
- [x] `FakeWifi` ze skanem, błędnym i poprawnym hasłem (link stosu jeszcze bez `passt`).
- [x] Testy: dekoder SSD1306 (okno, obrót, wyłączenie), rejestry i INT TCA9555, **każdy kierunek joysticka i każdy przycisk przez prawdziwy sterownik `tca9555::run` na rev1 i rev2**, dźwignia, kontrakt ładowarki przez prawdziwy `charger::apply` i `status`, zapis i odczyt stanu, parser skryptu.
- [x] `make build VARIANT=linux-amd64` i `make run VARIANT=linux-amd64 [EMU_ARGS=...]`; pozostałe warianty bez zmian.

### E2. Sieć

- [x] `passt` uruchamiany i zamykany przez emulator (wyjście, reset, sygnał), DHCP, TCP, UDP, ping. Sprawdzone: start, DHCP (`10.0.2.15/24`), TCP do serwera na `127.0.0.1` przez `10.0.2.2`, zamknięcie przy `quit`, SIGTERM, SIGKILL i reset; UDP (sesja Z21 do `127.0.0.1:21105`) i ping (Diagnostyka: `ping 10.0.2.2: 0 ms`) sprawdzone przez koordynatora. Ping działa w przestrzeni nazw po `echo "0 0" > /proc/sys/net/ipv4/ping_group_range`.
- [x] Link zależny od `FakeWifi`; rozłączenie i `WifiCmd::Disable` gaszą link (testy z prawdziwym `run_connection`).
- [x] Pośrednik mDNS; współistnieje z avahi na porcie 5353 (`SO_REUSEADDR`; działał obok `microdns`, przeglądarki i avahi na tym komputerze).
- [x] `--server`; wpis `info` po włączeniu OTA w menu. `--server` sprawdzone (także: nie wybiera drugi raz serwera już wybranego); wpis OTA pokryty testem i sprawdzony w działającym emulatorze przez koordynatora.
- [x] Testy: ramkowanie (częściowe odczyty, za długie ramki), budowa i rozbiór ramek mDNS z sumami kontrolnymi, obieg zapytanie-odpowiedź przez gniazdo na loopbacku. Testy sieciowe działają w przestrzeni nazw (`unshare -Urn`). Test całości (`tests/withrottle.rs`): emulator przez menu łączy się z Wi-Fi, dostaje adres od `passt`, wybiera serwer WiThrottle na `127.0.0.1` i wysyła handshake; pomijany z komunikatem, gdy nie ma `passt`.

### E2b. Tryb programowania przez port hosta (dodany 2026-12-06 na prośbę użytkownika)

Start z ustawioną flagą trybu programowania odpowiada `spawn_programming_net` z ESP, bez radia: stos IP ze stałym adresem `10.0.2.15/24` i linkiem od razu w górze, `http::serve_ap` z `NoFirmwareUpdate`, `pairing_ui_task`, `sync_persist_task`. Bez Soft-AP, serwera DHCP, tasków stacji, domeny i jej watchdoga.

- [x] Flaga jest znana przed startem `passt`, bo przekierowanie portu jest jego argumentem. W zwykłym trybie żaden port hosta nie jest otwierany.
- [x] Port z `--prog-port`. Zajęty port domyślny: następny wolny (8081, 8082, ...). Zajęty port podany jawnie: czytelny błąd. Faktyczny adres zawsze w logu: `programming mode: http://127.0.0.1:<port>/`.
- [x] Wyjście przez stronę albo Back / EStop kasuje flagę i restartuje do zwykłego trybu; zapisane ustawienia są po restarcie widoczne. Sprawdzone wyjście przez stronę (`POST /api/v1/programming-mode/off`), widoczność ustawień po restarcie oraz Back i EStop na OLED (reset, potem zwykły start).
- [x] Bez `passt` albo z `--no-net`: ostrzeżenie, że strona jest niedostępna; kreator na OLED działa i da się z niego wyjść. Sprawdzone ostrzeżenie dla `--no-net` i `--passt` ze złą ścieżką oraz start kreatora i wyjście z niego (Back, EStop) z `--no-net`.
- [x] Test całości: wejście, `GET /`, `GET` i `PUT /api/v1/settings`, `POST /api/v1/firmware` odrzucony, wyjście, ustawienia po restarcie.

Kreator na OLED pokazuje nazwę sieci i adres Soft-AP, bo te teksty są we wspólnym kodzie. Właściwy adres jest w logu i w tytule okna.

### E3. Panel pilota w oknie (dodany 2026-12-06 na prośbę użytkownika)

Pod wyświetlaczem klikalna klawiatura, pokrętło, dźwignia i joystick, wyglądem przypominające Freda: jasna obudowa z zaokrąglonymi rogami, srebrne radełkowane pokrętło z kreską, metalowa dźwignia, okrągłe czarne przyciski z podpisami, czerwony EStop, żółte Shifty. Napis „LongFred”.

Wygląd dopracowany 2026-12-06 według zdjęcia wiFreda: jasnozielonkawa obudowa z zagłębioną płytą czołową, pokrętło z widocznym radełkowanym bokiem, przełącznik dźwigienkowy, małe wystające kapturki z podpisami pod spodem. Rozmieszczenie bez zmian (płytka v1a). Rysuje `src/panel/art.rs` (`tiny-skia`, litery z Noto Sans na licencji OFL w `assets/`). Wciśnięty element ma niebieską obwódkę, zatrzaśnięty pomarańczową.

Rozmieszczenie jak na płytce v1a (pozycje z `longfred-v1a.kicad_pcb`, patrząc od przodu, wyświetlacz u góry), od góry. Odstępy w pionie są ściśnięte, żeby okno mieściło się na ekranie:

| Rząd | Lewo | Środek | Prawo |
|---|---|---|---|
| 1 | | OLED | |
| 2 | | pokrętło (enkoder) | |
| 3 | EStop | | |
| 4 | Back | dźwignia: `<<` tył w lewo, środek, `>>` przód w prawo | joystick |
| 5 | F0 | F1 | F2 |
| 6 | F3 | F4 | F5 |
| 7 | F6 | F7 | F8 |
| 8 | Shift1 | | Shift2 |
| 9 | dioda D3 | napis LongFred | Menu |

Dioda D3: czerwona przy ładowaniu, zielona przy pełnej baterii i podłączonym USB, zgaszona bez USB. Stan z modelu SGM41511.

Mysz:
- Lewy przycisk trzyma przycisk pilota tak długo, jak jest wciśnięty; puszczenie poza przyciskiem też go zwalnia.
- Shift1 i Shift2 (zmiana 2026-12-06 na prośbę użytkownika): kliknięcie lewym przyciskiem wciska na stałe, następne puszcza, bo Shift służy do wciskania razem z innym przyciskiem. Klawisze Shift na klawiaturze działają, dopóki są trzymane.
- Prawy przycisk zatrzaskuje i odpuszcza (Shift + F, akord Shift1 + Back przez 8 s). Zatrzaśnięty przycisk jest widocznie oznaczony.
- Pokrętło: kółko myszy w dowolnym miejscu okna albo przeciąganie po okręgu, jeden ząbek co 12° (30 na obrót, jak EC11). Kliknięcie bez przeciągania to przycisk enkodera. Kreska obraca się razem z ząbkami, także z klawiatury i skryptu.
- Dźwignia: kliknięcie w lewą, środkową lub prawą część. Joystick: cztery kierunki i środek.

- [x] Rysowanie panelu niezależne od SDL (ten sam kod w oknie i do PNG), skalowane z `--scale`. Domyślne okno mieści się na ekranie 1080p; gdy użyteczny obszar ekranu jest mniejszy, skala jest zmniejszana. Sprawdzone w prawdziwym oknie (1920x1080, po zmianie wyglądu 504x954 przy skali 3; domyślna skala 2 to 336x636).
- [x] Wciśnięcia z klawiatury, myszy i skryptu widać na panelu, także wciśnięcie i zatrzask pokrętła. Ten sam przycisk trzymany naraz klawiszem i myszą zwalnia się dopiero po puszczeniu obu. Mysz i klawiatura sprawdzone przez koordynatora w prawdziwym oknie (trzymanie, puszczenie poza przyciskiem, zatrzask, dźwignia, przeciąganie i kółko na pokrętle, kliknięcie pokrętła, klawisz 5). Ruch w piaście pokrętła (ćwierć promienia) jest ignorowany, więc kliknięcie środka nie kręci.
- [x] Utrata fokusu zwalnia wszystko poza zatrzaśniętymi.
- [x] Komenda skryptu `panel <plik.png>` (cały pilot); `shot` dalej zapisuje sam OLED. Komenda `latch <przycisk>` dodana dla skryptów (odpowiednik prawego przycisku).
- [x] Układ panelu należy do opisu płytki, żeby MarkWTech (E4) miał własny.
- [x] Testy: trafienie w każdy element, trzymanie, zatrzask, puszczenie poza przyciskiem, obrót przez 0°, kliknięcie a przeciągnięcie, brak nakładania się elementów.

### E4. MarkWTech, CI, dokumentacja

- [x] `MarkwtechSurface`, `DESCRIPTOR` i mapy klawiatury przeniesione do `longfred-app/src/board/surfaces/markwtech.rs` (moduł `surfaces::markwtech`, `surfaces.rs` bez zmian poza deklaracją modułu); crate ESP re-eksportuje je, piny i sterowniki zostają w ESP. Przeniesienie bez zmian zachowania; test w `longfred-app` przypina, co emituje każdy przycisk (cyfry, `*`, `#`, lewo/prawo, Stop, Back, Menu, enkoder, akord `*` + Stop 8 s).
- [x] `--board markwtech-v1-1`: klawiatura 3×4, pięć przycisków (Menu left, Stop, Menu right, Back, Menu), enkoder z przyciskiem, bez ekspanderów, bez dźwigni, bez układu ładowarki na magistrali (TinyC6 ładuje sam; USB jak pin VBUS), panel SSD1309 (`PanelProfile::Classic`), własny panel w oknie z `docs/hardware/markwtech/v1.1.md`. Klawisze `0`-`9`, `-` = `*`, `=` = `#`. Test: każdy klawisz przez prawdziwy `MarkwtechSurface` do `InputEvent`; scenariusz skryptowy (pierwszy start, język, Wi-Fi przez `passt`, menu, akord `*` + Stop do trybu programowania).
- [x] CI: clippy, testy (z `LONGFRED_REQUIRE_NET_TESTS=1`) i build release emulatora w jobie `test` z `libsdl2-dev`, `passt` i odblokowanym userns. `make test` i `make lint` obejmują nowy crate. Workflow nie był uruchamiany (nie ma jak lokalnie); YAML sprawdzony parserem, a każde polecenie uruchomione lokalnie. `passt` z Ubuntu 24.04 nie był sprawdzany.
- [x] README (`crates/firmware-linux/README.md`) i ARCHITECTURE (§4, §5, §10, §11); polecenia z README uruchomione (okno ze sterownikiem `dummy`).

---

## 4. Czego emulator nie sprawdza

Radia, timingów magistral, zużycia pamięci i stosu na MCU, Soft-AP i jego DHCP, wgrywania firmware'u, OTA, sterowników specyficznych dla chipu (kod w `firmware-esp32c6` i `firmware-lpc55`), LocoNetu.

Na MarkWTech klawiatura, przyciski dodatkowe i Stop dochodzą jako `RawEvent` (bez matrycy i odbijania styków z `firmware-esp32c6/src/input/{keypad,extra_buttons}.rs`), więc skanowanie matrycy i drgania styków nie są sprawdzane.
