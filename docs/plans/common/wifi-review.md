# Review Wi-Fi: szybkość łączenia, reconnect, WPA2/WPA3, roaming

Data: 2026-12-08. Dotyczy repozytorium `longfred-software`: crate'y `longfred-wpa`, `longfred-80211`, `longfred-aic8800`, `longfred-rtl8821a`, `longfred-rtl8852b`, `longfred-app` (`net/wifi.rs`), `firmware-lpc55` (`board/wifi.rs`, `board/dongle.rs`), `firmware-esp32c6` (`net/wifi.rs`).

**Stan:** review z lektury kodu. Trzy znaleziska potwierdzone uruchomionym testem (W2, W3, pusty GTK w W6). Nic nie było mierzone na sprzęcie: czasy to wyliczenia ze stałych albo szacunki. Legenda: `[x]` zrobione, `[ ]` do zrobienia, `[~]` częściowo (opis przy pozycji).

**Zasady kodu:** [ARCHITECTURE.md](../../../ARCHITECTURE.md), [CODING-GUIDELINES.md](../../../CODING-GUIDELINES.md). Kod i komentarze po angielsku, plany po polsku.

---

## 1. Założenia środowiska (od użytkownika)

- Na hali pracuje mesh, np. 3 AP z tym samym SSID, różnymi BSSID, na różnych kanałach.
- 802.11r i 802.11k/v raz są, raz ich nie ma, zależnie od imprezy. Pilot ma działać dobrze w obu przypadkach, bez ustawień: czyta z beacona, co AP potrafi.
- Sterowanie klientami może iść przez BTM (802.11v) albo przez deauth. Trzeba obsłużyć oba.

Wniosek: roaming jest ścieżką podstawową, nie brzegową. Decyzja ma trzy etapy, każdy z własnym fallbackiem:

| Etap | Najlepsza opcja | Fallback |
|---|---|---|
| Kiedy roamować | BTM od AP, uśrednione własne RSSI | deauth od AP traktowany jak „przenieś się” |
| Gdzie szukać | raport sąsiadów 802.11k | zapamiętana lista kanałów sieci, na końcu pełny skan |
| Jak się przełączyć | FT w tej samej domenie mobilności | PMKSA (WPA3) albo 4-way z PMK z cache (WPA2) |

## 2. Ścieżki sprzętowe

| Płytka | Radio | Kto robi SME i WPA |
|---|---|---|
| v1b + RTL8811AU / RTL8852BU | SoftMAC | własne: `ieee80211/sme.rs` + `wpa` |
| v1b + AIC8800 | FullMAC | firmware dongla robi asocjację, host robi 4-way i SAE (`aic8800/station.rs`) |
| v1a (ESP32-C6) | esp-radio 1.0.0-beta.0 | blob IDF, konfiguracja w `firmware-esp32c6/src/net/wifi.rs` |

## 3. Szybkość łączenia i reconnect

### S1. Pełny skan przy każdym połączeniu — `[~]`

Zostało: ESP32-C6 nie pamięta kanałów sieci (łączy z `ScanMethod::AllChannels`, F6), a całość jest niesprawdzona na sprzęcie.

`crates/firmware-lpc55/src/board/wifi.rs` (`SmeWifi::connect`) skanuje wszystkie kanały `D::CHANNELS`. Dla RTL8811AU to 32 kanały: 17 aktywnych × 40 ms + 15 DFS pasywnych × 110 ms = min. 2,33 s plus strojenie. Tablica skanu jest potem wyrzucana.

AIC8800 zawsze skanuje całe 2,4 GHz (`crates/aic8800/src/sta.rs`, `scanu_start`). ESP32-C6: `StationConfig` ma pola `channel` i `bssid`, których `configure_station` nie ustawia.

Kierunek:
- Zapamiętać **listę kanałów sieci** (kanały, na których widziano ten SSID), nie jeden BSSID: w RAM i w NVS obok `TAG_PMK_CACHE`, z kluczem zależnym od SSID.
- Przy łączeniu: najpierw skan tylko tych kanałów, wybór najsilniejszego AP; pełny skan dopiero po pudle (mesh potrafi zmienić kanały).
- Tę samą listę użyć w skanie roamingowym (patrz F3).
- Zapis do flash tylko gdy lista się zmieniła.

### S2. Start v1b: `NoDongle` i backoff — `[x]`

`SmeWifi::connect` (i dispatch w `DongleWifi::connect`) zwraca `NoDongle` natychmiast, a `crates/app/src/net/wifi.rs` (`backoff_or_cmd`) narzuca odstępy 0,5 → 1 → 2 → 4 → 5 s. Dongle wstaje kilka sekund; jeśli wstanie tuż po nieudanej próbie, czeka się do kilku sekund.

Kierunek: `connect()` czeka na gotowość dongla (sygnał / `Watch` zamiast odpytywania `active_chip()`), ograniczony limitem połączenia. Alternatywnie brak backoffu dla „radia jeszcze nie ma”.

### S3. 500 ms pauzy przed pierwszą próbą po zerwaniu — `[x]`

`crates/app/src/net/wifi.rs`, `stay_connected`: po utracie łącza idzie `backoff_or_cmd` przed pierwszą próbą. Backoff ma działać dopiero po nieudanej próbie.

### S4. Brak PMKSA dla WPA3 — `[~]`

Zostało: AIC8800 ma tylko cache PT i PWE, bez PMKSA (nie wiadomo, czy firmware przyjmie `SM_CONNECT_REQ` z `AUTH_OPEN`, AKM SAE i PMKID), a całość jest niesprawdzona na sprzęcie.

PMKID z SAE jest wyrzucany (`sme.rs`, `connect_auth`: `let (pmk, _) = ...`). Każdy reconnect i każdy roam bez FT to pełne SAE (PWE, trzy mnożenia skalarne, cztery ramki).

Kierunek:
- Cache PMKSA (PMK + PMKID) per BSSID, kilka wpisów, w RAM. Przy ponownym łączeniu z tym BSSID: Open System + PMKID w RSNE żądania asocjacji, od razu 4-way. Gdy AP odrzuci PMKID (status 53) albo 4-way nie ruszy: wpis usunąć, pełne SAE.
- PT (H2E) zależy tylko od SSID i hasła: policzyć raz, trzymać w RAM.
- PWE dla hunting-and-pecking zależy od (hasło, MAC, BSSID): cache per BSSID.
- AIC8800: sprawdzić, czy firmware pozwala na PMKID w `SM_CONNECT_REQ`; jeśli nie, zostaje cache PT/PWE.

### S5. Bring-up RTL8811AU przy każdym starcie — `[ ]` (wymaga pomiaru)

eFuse to 512 bajtów czytanych pojedynczo, min. 3 transfery kontrolne na bajt (`crates/rtl8821a/src/efuse.rs`, `read_physical`), potem firmware i tablice BB/RF. Najpierw dodać znaczniki czasu per etap w `rtl_dongle::bring_up`. Mapa eFuse nadaje się do cache w NVS (z weryfikacją prefiksem fizycznych bajtów), ale dopiero po pomiarze.

### S6. Limity czasu — `[x]`

- Odpowiedź SAE ma 200 ms (`RESPONSE_TIMEOUT` w `wait_for`); mac80211 daje SAE 2 s. Wolny AP wymusi retransmisje i pełną powtórkę. Kierunek: osobny, dłuższy limit dla ramek SAE.
- `handshake()` czyta tylko EAPOL i ignoruje deauth: złe hasło to pełne 6 s czekania. Kierunek: deauth / disassoc od AP kończy handshake od razu.
- AIC: `ASSOC_TIMEOUT` 10 s + `HANDSHAKE_TIMEOUT` 10 s przy budżecie aplikacji 5 + 3 s (`SSID_CONNECTION_TIMEOUT_MS`, `WIFI_SETTLE_TIMEOUT_MS`). Aplikacja porzuca połączenie w locie, firmware zostaje w nieznanym stanie. Kierunek: limity sterownika poniżej limitu aplikacji i jawny `SM_DISCONNECT` po przerwaniu.

### S7. PBKDF2 — `[~]`

Zostało: na AIC8800 PBKDF2 liczy się nadal po skanie, a ESP32-C6 bez zmian (esp-radio odrzuca 64 znaki).

Cache `TAG_PMK_CACHE` jest i działa na v1b. Uwagi:
- PMK liczy się dopiero po skanie (`secure_join`). Lepiej równolegle ze skanem albo przy zapisie hasła.
- 64 znaki szesnastkowe powinny być traktowane jako gotowy PSK, nie jako hasło do PBKDF2.
- ESP32-C6: IDF liczy PBKDF2 przy każdym starcie (`nvs_enable: 0`), a esp-radio odrzuca hasło 64-znakowe (`StationConfig::validate`), więc gotowego PSK podać się nie da. Do zmierzenia; ewentualnie zmiana upstream.

### S8. DHCP — poza zakresem

Pełna wymiana DISCOVER/OFFER/REQUEST/ACK przy każdym połączeniu. Statyczny adres już jest w ustawieniach. Cache dzierżawy dopiero po pomiarze.

## 4. Błędy przy ponownym łączeniu

### R1. AIC: przeterminowana tablica skanu — `[x]`

`crates/aic8800/src/station.rs`, `connect`: skan jest pomijany, gdy SSID jest w `self.bss`, a nieudane połączenie tablicy nie czyści. Po zmianie kanału AP albo wyjściu z jego zasięgu pilot w kółko próbuje starego BSS, aż do ręcznego skanu. W meshu to typowy przypadek (przejście od AP1 do AP3 z utratą łącza).

Kierunek: wpisy ze znacznikiem czasu; tablica użyta tylko gdy świeża; po każdej nieudanej próbie i po utracie łącza skan od nowa.

### R2. Brak kolejnego kandydata — `[x]`

`SmeWifi::connect` bierze najsilniejszy BSS i przy porażce kończy. AIC bierze pierwszy pasujący. Kierunek: kandydaci posortowani po RSSI, próba kolejnego po porażce (z limitem).

### R3. PMF bez SA Query — `[x]`

`sme.rs`, `mgmt_event`: przy PMF niechroniony deauth / disassoc jest ignorowany (poprawnie), ale nic nie sprawdza, czy AP jeszcze zna asocjację. Po restarcie AP, gdy beacony wracają przed upływem `BEACON_LOSS`, pilot zostaje „połączony” z AP, który go nie zna.

Kierunek: po niechronionym deauth / disassoc od AP wysłać chronione SA Query Request; brak odpowiedzi w ok. 1 s (z ponowieniami) kończy łącze. Ograniczyć częstość, żeby atakujący nie wymuszał zalewu.

### R4. Deauth jako sterowanie — `[x]`

Dziś deauth od AP kończy się zerwaniem łącza, pauzą (S3), pełnym skanem (S1) i wyborem najsilniejszego AP, którym może być ten sam, który właśnie wyrzucił pilota (pętla).

Kierunek: natychmiastowe ponowienie, skan tylko znanych kanałów, krótka blokada (kilkanaście sekund) wyrzucającego BSSID, o ile widać inny AP tej sieci.

## 5. Poprawność WPA2/WPA3

### W1. Otwarty bliźniak — `[x]`

Przy zapisanym haśle pilot dołączy do otwartej sieci o tym samym SSID, jeśli jest najsilniejsza: `SmeWifi::connect` + `sme::connect_auth` (gałąź `bss.rsne.is_empty()`), AIC `Station::connect` + `security`. ESP tego nie zrobi (próg `Wpa2Personal`).

Kierunek: niepuste hasło wyklucza BSS bez RSN z listy kandydatów (skan, roaming, BTM). Puste hasło wyklucza BSS z RSN.

### W2. Sfałszowany message 1 — `[x]` (potwierdzone testem)

`crates/wpa/src/fourway.rs`, `on_msg1`: nadpisuje `self.ptk`, `self.anonce` i `last_replay` na podstawie ramki bez MIC. Sterowniki Realteka przekazują nieszyfrowany EAPOL do SME także po instalacji kluczy (`rtl8821a/src/runtime.rs` i `rtl8852b/src/runtime.rs`, gałąź `ETHERTYPE_EAPOL` w odbiorze danych). Jedna wstrzyknięta ramka z dużym licznikiem i prawdziwy group rekey zwraca `Replay`, potem `Mic`; pilot traci ruch grupowy, AP w końcu go wyrzuca.

Kierunek:
- PTK tymczasowy (TPTK) w `on_msg1`; właściwy PTK i licznik replay zmieniają się dopiero po ramce ze zweryfikowanym MIC (message 3, group message 1).
- Sterowniki: po ustawieniu TK nieszyfrowany EAPOL odrzucać (jak `wpa_supplicant` ≥ 2.11).
- Test regresyjny ze scenariuszem ataku.

### W3. Parser RSNE trzyma 4 AKM — `[x]` (potwierdzone testem)

`crates/wpa/src/rsn.rs`, `RsnInfo::akms: Vec<[u8; 4], 4>`; `read_list` cicho gubi nadmiar. Dla PSK, FT-PSK, PSK-SHA256, SAE, FT-SAE gubi FT-SAE (brak FT). Przy innej kolejności zgubi SAE.

Kierunek: pojemność 8 albo maska bitowa znanych AKM. Sprawdzić też bufory RSNE (`Vec<u8, 64>` w `Bss`): przepełnienie zostawia sam nagłówek elementu.

### W4. Replay CCMP przed buforem reorder — `[x]`

`crates/ieee80211/src/keys.rs`: jeden licznik `rx_pn` na wszystkie TID. `unprotect` jest wołane w odbiorze przed `rq.push` (bufor reorder). Retransmitowane podramki A-MPDU przychodzą z niższym PN niż już przyjęte i odpadają jako replay: straty i skoki opóźnień przy aktywnej sesji Block Ack. Ramki różnych TID też mogą się wyprzedzać.

Kierunek (jak mac80211): licznik PN per TID, sprawdzany przy wydawaniu ramki z bufora reorder (albo po nim), nie przed.

### W5. Downgrade — `[x]`

- Wybór WPA3 / WPA2 zapada wyłącznie na podstawie skanu (`secure_join`, `bss.wpa3()`). Fałszywy AP „tylko WPA2” dostaje message 2 i może łamać hasło słownikowo offline. Decyzja (2026-12-08, właściciel): bez pamięci „widziano WPA3”, bo sieci mieszane WPA2/WPA3 pod jednym SSID są normalne, a pilot ma łączyć się przewidywalnie; każdy AP sieci jest kandydatem, a dołącza się z najlepszym zabezpieczeniem, jakie oferuje.
- RSNXE w message 3 jest sprawdzane tylko przy H2E (`connect_auth`: `set_rsnxe` pod warunkiem `sae && bss.h2e`). Wycięcie RSNXE z beacona przechodzi niezauważone. Kierunek: RSNXE z message 3 porównywać z beaconem zawsze (także „brak = brak”).

### W6. Klucze grupowe — `[x]`

- `find_gtk` przyjmuje KDE z kluczem długości 0 (potwierdzone); `unwrap_gtk` (FT) nie sprawdza długości. Kierunek: dla CCMP dokładnie 16 bajtów.
- RSC z message 3 / group message 1 / podelementu GTK w FT jest pomijane; licznik grupowy startuje od 0. Kierunek: przekazać RSC do `Key::Group` i ustawić `rx_group_pn`.
- Ponowna instalacja tego samego GTK zeruje licznik; instalacja pairwise zeruje PN bezwarunkowo (`StaKeys::install`). Dziś żadna ścieżka nie reinstaluje tego samego TK, ale warto to zabezpieczyć: identyczny klucz nie zeruje liczników.

### W7. PTK rekey — `[x]`

`sme.rs`, `rekey`: po `Completed` (rekey PTK inicjowany przez AP) wysyła message 4, ale nie instaluje nowego TK. Kierunek: zainstalować TK (liczniki od zera) albo kontrolowanie zakończyć łącze.

### W8. TRNG — `[x]`

`crates/firmware-lpc55/src/board/trng.rs`: w trybie zdegradowanym słowa nadal zasilają skalary SAE. Przewidywalny `rand` ujawnia PWE. Kierunek: bez zdrowego TRNG odmówić SAE (błąd widoczny w logu).

### W9. ESP: sieci otwarte — `[~]` (do sprawdzenia)

Zostało: kod poprawiony (domyślny próg `Wpa2Personal` potwierdzony w źródle esp-radio), połączenie z siecią otwartą niesprawdzone na sprzęcie.

Domyślny próg `AuthenticationMethod::Wpa2Personal` prawdopodobnie blokuje sieci otwarte. Kierunek: przy pustym haśle `AuthenticationMethod::None`.

### Co jest dobrze

Wektory RFC 4493 / RFC 3394 / Annex J; MIC porównywany w stałym czasie; walidacja commita SAE (zakres skalara, punkt na krzywej, odbicie, token anti-clogging, 40 rund H&P); porównanie RSNE w message 3; BIP z IPN; message 4 wysyłany przed kluczami; retransmisja message 3 nie reinstaluje TK.

## 6. Roaming

### F1. `supervise` przerywane w pół reakcji — `[x]`

`SmeWifi::serve_link` ściga `sme::supervise` z tikiem 1 s (`select(sup, tick)`). `rekey` czeka na USB (`tx_eapol`, `set_key`). Gdy tik trafi w to okno, group message 2 wychodzi, a GTK nie zostaje zainstalowany. To samo dotyczy ADDBA, SA Query i odpowiedzi BTM. AIC robi to poprawnie (`Station::serve`: zdarzenie jest obsługiwane do końca, tik ściga tylko czekanie).

Kierunek: tik / termin wewnątrz pętli `supervise` (ściga tylko `radio.rx()`), reakcje nieprzerywalne. Podobnie `select(serve_link, ctrl_rx.receive())` w `app/src/net/wifi.rs` nie powinien przerywać roamu w toku komendą bez skutku (`Enable`).

### F2. Wyzwalanie na jednej próbce RSSI — `[x]`

`LinkState::rssi` to RSSI ostatniego beacona; `maybe_roam` porównuje je z progiem. Kierunek: średnia krocząca (EWMA) i histereza; próg na średniej.

### F3. Kandydaci do roamingu — `[x]`

Bez raportu 802.11k `roam_channels` daje tylko bieżące pasmo bez DFS: AP na drugim paśmie albo na kanałach 52–140 nie zostanie znaleziony. Skan idzie jednym blokiem (do ok. 520 ms poza kanałem).

Kierunek: raport sąsiadów → lista kanałów sieci z S1 → pasmo. Skan w porcjach z powrotem na kanał AP między nimi. Kandydaci filtrowani tak jak w W1.

### F4. MIC w FT — `[~]`

Zostało: RIC w odpowiedzi na reasocjację jest odrzucany zamiast liczony do MIC (żądań zasobów nie wysyłamy), a zgodność z prawdziwym AP nadal niesprawdzona na sprzęcie.

`crates/wpa/src/ft.rs`, `mic` i `on_reassoc_response`: na sztywno RSNE + MDE + FTE. Licznik elementów z FTE, RIC i RSNXE są pomijane; żądanie reasocjacji nigdy nie niesie RSNXE ani bitu „RSNXE Used”. Brakuje sprawdzenia PMKR1Name, R0KH-ID i R1KH-ID w odpowiedzi; porównanie MIC nie jest w stałym czasie. Testy używają własnego authenticatora, więc zgodność z prawdziwym AP jest niezweryfikowana.

Kierunek: MIC liczony po elementach faktycznie obecnych, z walidacją licznika; przy SAE H2E żądanie z RSNXE i bitem „RSNXE Used”; brakujące sprawdzenia; porównanie w stałym czasie. Porażka FT logowana tak, żeby było widać, czy FT w ogóle działa.

### F5. AIC bez FT — bez zmian

Ograniczenie firmware. Każdy roam to pełna asocjacja; zysk da S4 (PT/PWE, ewentualnie PMKSA).

### F6. ESP32-C6: brak wyboru AP i roamingu — `[~]`

Zostało: logika roamingu i jej progi są niesprawdzone na sprzęcie (do strojenia na miejscu).

- Domyślny `ScanMethod::Fast` kończy skan na pierwszym pasującym AP, zaczynając od kanału 1. Przy AP na kanałach 1/6/11 pilot weźmie ten z kanału 1, jeśli go w ogóle słyszy.
- esp-radio zeruje pola bitowe konfiguracji stacji: 802.11k/v/r wyłączone. Pilot trzyma się AP do utraty beaconów (6 s).

Kierunek: `ScanMethod::AllChannels` przy łączeniu (sortowanie po sygnale już jest); własna logika w `serve_link`: uśrednione RSSI poniżej progu → skan znanych kanałów → przełączenie na wyraźnie lepszy BSSID (`with_bssid` + `with_channel`), z histerezą i odstępem. Niesprawdzalne bez sprzętu: ostrożne progi, kompilacja i testy logiki na hoście.

### F7. BTM „imminent” bez kandydatów — `[x]`

`SmeWifi::serve_link`, gałąź `Steered`: pusta lista kandydatów daje pusty skan i zerwanie łącza. Kierunek: skan znanych kanałów jak przy zwykłym roamingu.

## 7. Kolejność

1. Bezpieczeństwo i stabilność: W1, W2, F1, R1, W3, W4.
2. Mesh: S1 (lista kanałów), F2, F3, R2, R4, F6, F7.
3. Czas: S2, S3, S6.
4. WPA3: S4 (PMKSA, PT, PWE), W5, F4.
5. Reszta: W6, W7, W8, W9, R3, S7.
6. Po pomiarze na sprzęcie: S5, S8.

## 8. Testy

- Każda poprawka z testem na hoście, jeśli się da: `wpa`, `ieee80211`, `aic8800`, `app`, emulator (`firmware-linux` ma `FakeWifi`).
- `make test`, `make lint`, `make build-all`, `make build-v1b` (trzy obrazy), `make clippy-v1b`, `make size`, `make size-v1b`.
- Na sprzęcie (użytkownik): dwa AP z OpenWrt, cztery konfiguracje (802.11r tak/nie × k/v tak/nie) plus wymuszony deauth; czas od włączenia do połączenia przed i po.
