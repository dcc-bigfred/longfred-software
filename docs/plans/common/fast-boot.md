# Szybki start pilota i ostatnia lokomotywa — plan

Data: 2026-12-07. Dotyczy repozytorium `longfred-software`, wszystkich płytek (wspólny crate `longfred-app`).

**Stan:** zatwierdzony przez użytkownika 2026-12-07; zaimplementowany i sprawdzony na emulatorze, czeka pomiar na sprzęcie. Legenda: `[x]` zrobione, `[ ]` do zrobienia.

**Cel:**

1. Podczas splasha pilot łączy się już w tle z zapamiętaną siecią Wi-Fi i serwerem.
2. Tuż po połączeniu z serwerem wybiera lokomotywę, która była wybrana przed restartem.

**Zasady kodu:** [ARCHITECTURE.md](../../../ARCHITECTURE.md), [CODING-GUIDELINES.md](../../../CODING-GUIDELINES.md). Kod i komentarze po angielsku, plany po polsku.

---

## 1. Stan przed zmianą

- `domain/task.rs` czeka na splashu `SPLASH_MS` (2 s), potem wysyła `WifiConnect`, a adres serwera dopiero po `NetStatus::Ready`.
- Splash ignoruje `WifiReady` i `ServerConnected`, a domena przy `Connected` ustawia `BootWait::Done`. Połączenie w czasie splasha zostawiłoby pilota na splashu z zablokowanymi przyciskami. Na v1b dotyczy to już dziś startu z kablem LocoNet (sesja wstaje po ok. 0,3 s).
- Odtwarzanie lokomotyw (`restore_locos`) istnieje, ale nikt ich nie zapisuje: `StorageCmd::SaveLocos` nie jest nigdzie wysyłane, `collect_saved_locos` nie jest wołane.
- `collect_saved_locos` gubi literę `S`/`L`, więc długi adres ≤ 127 wróciłby jako krótki.

## 2. Decyzje

| # | Decyzja |
|---|---|
| B1 | Splash trwa najwyżej 2 s (`SPLASH_MS`). Kończy się wcześniej, gdy pilot połączy się z serwerem (albo z LocoNetem). |
| B2 | Splash trwa co najmniej 1 s (`SPLASH_MIN_MS`), żeby dało się wcisnąć STOP (tryb programowania). Przed upływem 1 s domena nie wybiera serwera i nie obsługuje `Connected`. |
| B3 | STOP na splashu działa jak dotąd: tryb programowania, także w trakcie łączenia. Na splashu pilot nie ma przejętej żadnej lokomotywy. |
| B4 | Po 2 s bez połączenia łączenie trwa dalej, bez restartu. Nieudana próba ze splasha nie pokazuje błędu: po splashu idzie od razu druga próba, a dopiero jej porażka prowadzi do „Wi-Fi failed” i listy sieci. |
| B5 | Pierwszy start (język niewybrany), brak zapisanej sieci i płytki bez OLED działają jak dotąd. Przy niewybranym języku splash trwa pełne 2 s i zawsze prowadzi do wyboru języka. |
| B6 | Zapisywana jest **jedna** lokomotywa: prowadząca z bieżącego throttle slotu. Zapis po 2 s bez zmiany wyboru (przewijanie listy nie niszczy flash). Ten sam adres nie jest zapisywany ponownie. |
| B7 | Utrata lokomotywy, rozłączenie, uśpienie i odmowa przejęcia **nie** kasują zapisu. |
| B8 | Odtworzenie działa raz na uruchomienie, przy pierwszym połączeniu (BigFred: po potwierdzeniu sesji lub parowaniu, jak dzisiejszy reacquire), i tylko gdy żaden slot nie ma lokomotywy. Wynik jest taki jak przy ręcznym wyborze: `AddLoco` i kierunek z dźwigni, bez komendy prędkości. |
| B9 | Automatyczne odtworzenie **nigdy samo nie odbiera** lokomotywy innemu operatorowi. `StealNeeded` dla odtwarzanej lokomotywy zawsze pokazuje pytanie (`StealConfirm`), także w protokołach, które przy ręcznym wyborze przejmują same. |
| B10 | Na LocoNecie (v1b) też wraca ostatnia lokomotywa, ścieżką `acquire_current_for_loconet` (od prędkości 0, D5/D8). |

## 3. Zmiany

### 3.1 `crates/app/src/domain/boot.rs` (nowy)

Maszyna stanów startu bez I/O, wzorem `LinkFsm`: czas podawany z zewnątrz w ms, wejścia zwracają akcje. Zastępuje `BootWait`, `phase_until` i `saw_wifi_connecting` z `task.rs`. `task.rs` tylko wykonuje akcje.

Stan Wi-Fi ze splasha po 2 s decyduje o ekranie:

| Stan po 2 s | Dalej |
|---|---|
| Łączenie Wi-Fi albo DHCP w toku | `Connecting`, nowy limit `SSID_CONNECTION_TIMEOUT_MS`, **bez** drugiego `Connect` |
| `Ready`, serwer wybrany | `Connecting`, limit `SERVER_CONNECTION_TIMEOUT_MS` |
| `Ready`, brak zapisanego serwera | `ServerList` (z mDNS) |
| `Disconnected` | `Connecting` i ponowne `Connect` (B4) |
| LocoNet | `Throttle` |
| Język niewybrany | `Language` |
| Brak zapisanej sieci | `SsidScanning` |

### 3.2 `crates/app/src/domain/task.rs`

- [x] Po wczytaniu ustawień wysłać `Connect` bez zmiany ekranu (z `begin_wifi_setup` wydzielić przygotowanie `selected_ssid` / `password`).
- [x] `Ready` na splashu: wybrać zapisany serwer, nie wcześniej niż po `SPLASH_MIN_MS`.
- [x] `Connected` na splashu: obsłużyć po `SPLASH_MIN_MS`; `CONN` to `Watch`, więc wystarczy odłożyć odczyt.
- [x] Koniec splasha: `LinkCmd::BootDone` i log z czasem oraz powodem, np. `domain: splash done after 1480 ms (connected)`.
- [x] Po wyborze języka przy aktywnym LocoNecie przejść na `Throttle` (dziś zostaje na ekranie języka).
- [x] `persist_last_server`: nie zapisywać, gdy serwer się nie zmienił (dziś zapis flash przy każdym połączeniu).

### 3.3 `crates/ui/src/screens/splash.rs`

- [x] `ServerConnected` → `nav.root(Throttle)` i `splash_done = true`.

### 3.4 `crates/app/src/net/wifi.rs`

- [x] W `stay_connected` `Connect` z tym samym SSID i hasłem, odebrany tuż po udanym połączeniu (`try_receive`), jest pomijany. Dziś zrywa świeże połączenie. `Connect` w czasie trwałego połączenia działa jak dotąd.
- [x] Każdy nowy `Connect` zaczyna odstępy między próbami od najkrótszego. Inaczej nieudane próby ze splasha (v1b: dongle jeszcze nie wstał) opóźniałyby próby po splashu.

### 3.5 `crates/app/src/link.rs`

- [x] `LinkCmd::BootDone`: `Booting` → `Wifi` (z `Publish`), w innych stanach ignorowane. Bez tego kabel wpięty po szybkim połączeniu, a przed upływem 2 s, przełączyłby pilota bez bezpiecznego zatrzymania (D5).

### 3.6 Ostatnia lokomotywa: `domain/state.rs`, `domain/task.rs`

- [x] Zapis (B6, B7): bezstanowe wobec I/O śledzenie wyboru w `DomainState`, czas podawany z zewnątrz; `task.rs` wysyła `SaveLocos`. Pełny kanał `STORAGE_CTRL` = ponowienie w następnym takcie. Bez zapisu, gdy otwarte jest pytanie o przejęcie i gdy nie ma połączenia.
- [x] Adres w `SavedLoco::addr` w postaci `S3` / `L1234`. Stare wpisy z samymi cyframi dalej działają. Format NVS bez zmian.
- [x] `restore_locos`: od razu wypełnia bieżący slot (jak `acquire_loco`), żeby ręczny wybór innej lokomotywy w trakcie wysłał `ReleaseThrottle`. Inaczej obie trafiłyby na jeden throttle.
- [x] Kierunek z dźwigni po odtworzeniu, tak jak po `Intent::AcquireAddr`.
- [x] Pytanie o przejęcie (B9), także w `apply_event`, który dziś sam wysyła `Steal`. Znacznik kasuje `AddressAdded` tej lokomotywy, decyzja operatora i ręczny wybór.
- [x] LocoNet (B10).
- [x] Nazwa: gdy roster przychodzi po przejęciu, pusta nazwa slotu uzupełnia się z wpisu rostera.
- [x] Usunąć kod, który przestaje być potrzebny (`collect_saved_locos`).

## 4. Testy

- [x] `boot.rs`: każdy wiersz tabeli z §3.1, `Ready` przed i po 1 s, `Connected` przed 1 s, utrata Wi-Fi na splashu, porażka drugiej próby, niewybrany język, płytka bez OLED.
- [x] `link.rs`: `BootDone` i kabel przed upływem 2 s → `RequestSafeStop`; `BootDone` w trybie LocoNet ignorowane.
- [x] `net/wifi.rs`: powtórzony `Connect` nie zrywa połączenia (testy w `firmware-linux/src/net/wifi.rs` już prowadzą prawdziwą maszynę po `FakeWifi`).
- [x] `ui/tests/router.rs`: `ServerConnected` na splashu → `Throttle`.
- [x] `state.rs`: zapis po 2 s, brak zapisu przy przewijaniu i bez zmiany, długi adres ≤ 127, stary wpis z cyframi, odtworzenie raz na uruchomienie, ręczny wybór w trakcie odtwarzania wysyła `ReleaseThrottle`, zajęta lokomotywa → pytanie zamiast `Steal`, brak `SetSpeed` przy odtworzeniu po IP.
- [x] Emulator (`firmware-linux/tests/withrottle.rs`), dwa uruchomienia na jednym pliku stanu z prawdziwym serwerem WiThrottle w teście: w pierwszym użytkownik wybiera lokomotywę; w drugim, bez dotykania przycisków, pilot sam się łączy i wysyła `AddLoco` tej lokomotywy, a Wi-Fi startuje przed końcem splasha.
- [x] Emulator: STOP na splashu w trakcie łączenia → tryb programowania.
- [x] `make test`, `make lint`, `make build-all`, `make build-v1b` (trzy obrazy), `make clippy-v1b`, `make size`, `make size-v1b`.
- [ ] Na sprzęcie (użytkownik): czas od włączenia do ekranu jazdy, przed i po.

## 5. Dokumentacja

- [x] `ARCHITECTURE.md`: start w tle, `domain/boot.rs`, `SaveLocos`.
- [x] `docs/plans/v1b/software.md` §7.1 (D7): okno startowe LocoNet kończy się razem ze splashem.
- [x] `crates/firmware-linux/README.md`: splash trwa 1–2 s.

## 6. Poza zakresem

- Test HTTP BigFred przy serwerze zapisanym jako WiThrottle (do 2 s, gdy port HTTP milczy).
- Zapamiętanie kanału i BSSID.
- Odtwarzanie lokomotyw z pozostałych throttle slotów.
