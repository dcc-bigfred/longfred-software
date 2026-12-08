# Funkcje F9–F26 przez Shift1 i Shift2 — plan

Data: 2026-12-07. Dotyczy repozytorium `longfred-software`, płytek LongFred v1a i v1b (oraz emulatora). MarkWTech nie ma Shiftów i działa jak dotąd.

**Stan:** zrobione i sprawdzone na hoście, w emulatorze i w budowach; czeka tylko próba na sprzęcie (sekcja 4). Legenda: `[x]` zrobione, `[ ]` do zrobienia.

**Cel:** Shift1 i Shift2 wciśnięte razem z klawiszem F0–F8 uruchamiają funkcje DCC F9–F26.

| Klawisz | sam | + Shift1 | + Shift2 |
|---|---|---|---|
| F0 | F0 | F9 | F18 |
| F1 | F1 | F10 | F19 |
| F2 | F2 | F11 | F20 |
| F3 | F3 | F12 | F21 |
| F4 | F4 | F13 | F22 |
| F5 | F5 | F14 | F23 |
| F6 | F6 | F15 | F24 |
| F7 | F7 | F16 | F25 |
| F8 | F8 | F17 | F26 |

**Zasady kodu:** [ARCHITECTURE.md](../../../ARCHITECTURE.md), [CODING-GUIDELINES.md](../../../CODING-GUIDELINES.md). Kod i komentarze po angielsku, plany po polsku.

---

## 1. Stan przed zmianą

- `proto/input_map.rs` (`map_fn_key`) liczy numer zgodnie z tabelą, a `LongFredSurface` wysyła `FnPress(0..=26)`.
- Ekran jazdy tłumaczy klawisz przez `UiEnv::fn_to_dcc`, a ta tabela (`FN_TO_DCC`) ma 11 pozycji. `FnPress(11..=26)` przepada bez śladu. Działają tylko Shift1+F0 i Shift1+F1.
- Sterownik TCA9555 zgłasza zmiany z jednego odczytu w kolejności bitów. F7 i F8 (P00, P01) idą przed Shift1 i Shift2 (P02, P03), więc wciśnięte w tej samej chwili dają F7/F8 zamiast F16/F17 i F25/F26.
- Puszczenie klawisza F jest liczone z bieżącego stanu Shiftów. Gdy Shift puści się pierwszy, `FnRelease` ma inny numer niż `FnPress`.
- Po błędzie I²C sterownik zapomina stan układu (`reset_chip`), a pierwszy odczyt zgłasza tylko wciśnięte przyciski. Shift puszczony w czasie błędu zostaje dla pilota wciśnięty i następne klawisze F uruchamiają złe funkcje.

Dalsza droga obsługuje F0–F26 bez zmian: domena (`MAX_FUNCTIONS` = 32), WiThrottle / BigFred, Z21, LocoNet (do F28), pasek aktywnych funkcji na ekranie jazdy.

## 2. Decyzje

| # | Decyzja |
|---|---|
| S1 | Oba Shifty naraz: wygrywa Shift2 (tak działa `map_fn_key`). |
| S2 | Liczy się Shift w chwili wciśnięcia klawisza F. Zmiana Shiftu przy trzymanym klawiszu niczego nie uruchamia ani nie zmienia. |
| S3 | Klawisz działa jak dotąd: każde wciśnięcie przełącza funkcję, puszczenie nic nie robi. |
| S4 | Shift1 + Back przez 8 s (tryb programowania) i Shift1 jako zmiana wielkości liter zostają bez zmian. |
| S5 | Listy i pola tekstowe bez zmian: tam klawisz F wybiera wiersz o pokazanym numerze albo wpisuje cyfrę. |

## 3. Zmiany

- [x] `crates/proto/src/input_map.rs`: stała z liczbą klawiszy logicznych (9 klawiszy × 3 warstwy = 27), obok `map_fn_key`, używana zamiast liczb `9`, `18` i `11` (`FN_KEYS`, `FN_LAYERS`, `FN_LOGICAL_KEYS`).
- [x] `crates/app/src/config/buttons.rs`, `crates/ui/src/context.rs`: `FN_TO_DCC` / `fn_to_dcc` mają pozycję dla każdego klawisza logicznego. Rozmiar wynika ze stałej, więc tabela nie może być za krótka. `fn_action` nie jest nigdzie używane: usunąć.
- [x] `crates/app/src/input/tca9555.rs`: w jednym odczycie wciśnięcie Shiftu jest zgłaszane przed innymi zmianami. Pozostała kolejność i liczba zdarzeń bez zmian.
- [x] `crates/app/src/input/tca9555.rs`: Shift puszczony w czasie błędu I²C jest po powrocie układu zgłaszany jako puszczony. Przy starcie pilota nie dochodzą żadne nowe zdarzenia.
- [x] `crates/app/src/board/surfaces.rs`: `LongFredSurface` pamięta numer z chwili wciśnięcia i zgłasza puszczenie tego samego numeru (S2). Klawisz trzymany w czasie błędu I²C, zgłoszony po nim ponownie, nie uruchamia funkcji drugi raz.

## 4. Testy

- [x] `surfaces.rs`: cała tabela z góry planu (27 kombinacji) przez `on_raw`; oba Shifty; Shift puszczony przed klawiszem; Shift wciśnięty przy trzymanym klawiszu.
- [x] `tca9555.rs`: Shift1 + F7 i Shift2 + F8 w jednym odczycie → Shift pierwszy, na prawdziwej mapie `LONGFRED_TCA9555`; Shift puszczony między `reset_chip` a następnym odczytem → zgłoszone puszczenie; pierwszy odczyt po starcie bez dodatkowych zdarzeń.
- [x] `ui/tests/router.rs`: na ekranie jazdy z lokomotywą `FnPress(k)` daje `Intent::Function(k)` dla każdego k z 0..=26. Tabela w `Fixture` jest budowana ze stałej.
- [x] Emulator (`firmware-linux/tests/withrottle.rs`): prawdziwe przyciski przez model TCA9555 aż do serwera WiThrottle w teście. Każda z 27 kombinacji wysyła dokładnie jedno włączenie właściwej funkcji (`M0A*<;>f1<n>`), w kolejności, bez żadnej innej.
- [x] `make test` (z `LONGFRED_REQUIRE_NET_TESTS=1`), `make lint`, `make build-all`, `make build-v1b` (trzy obrazy), `make clippy-v1b`, `make size`, `make size-v1b`.
- [ ] Na sprzęcie (użytkownik): Shift1 i Shift2 z F0–F8 na pilocie.

## 5. Dokumentacja

- [x] `docs/hardware/longfred-v1a.md`: tabela klawiszy z Shiftami.
- [x] `crates/firmware-linux/README.md`: Shift + F w opisie sterowania.
