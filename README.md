# MandarinSDR — Turbo-Zoptymalizowany WebSDR w Rust (RTL-SDR Blog V3 & V4)

Szybki, lekki serwer WebSDR i `rtl_tcp` napisany w czystym Ruście (`axum` + `tokio` + `rustfft` SIMD AVX2/NEON + natywny sterownik USB `nusb`). Obsługuje **RTL-SDR Blog V3** oraz **RTL-SDR Blog V4** na **Windows** i **Raspberry Pi 4B (ARM64)**.

## Główne funkcje

- **Natywny sterownik RTL-SDR Blog V3 & V4 (`nusb`)**: auto-detekcja R820T2 / R828D, HF Upconverter (+28.8 MHz) i Notch na V4, Direct Sampling Auto-HF na V3, Bias-Tee 4.5V, wbudowany instalator WinUSB (Windows) oraz automatyczne reguły udev + blacklist `dvb_usb_rtl28xxu` (Raspberry Pi).
- **Wbudowane dekodery Pure Rust (zero zależności zewnętrznych)**:
  - **WFM Stereo + IEC 62106 RDS** (240 kSPS + korekcja FEC + skaner FM i pasywny odczyt nazw w tle + prawdziwe loga stacji).
  - **DAB / DAB+** (`dabradio` + HE-AAC/MP2 + DLS + ikony MOT Slideshow + skaner Band III).
  - **DMR 4FSK + mowa AMBE+2** (natywny dekoder głosu TS1/TS2).
  - **NFM + CTCSS (50 tonów) & DCS (104 kody N/I)** + blokada tonowa i filtr HPF 280 Hz.
  - **Mapa OpenStreetMap** (APRS 2m z auto-strojeniem 144.800 MHz, FT8, WSPR, M17, lokatory Maidenhead, dystans i azymut od QTH serwera).
  - **Okno odczytu tekstu na żywo**: CW (Morse), RTTY, PSK31, APRS, POCSAG, FT8, WSPR, ADS-B, DMR, M17 i inne.
- **Wyłączny serwer `rtl_tcp` zoptymalizowany pod Wi-Fi**: przełączany w Ustawieniach (`WebSDR` ↔ `Serwer rtl_tcp`), z profilami Wi-Fi (`8–16 MB` bufor jitter, `2–4 MB SO_SNDBUF`, `write_vectored`) i telemetrią Mbps / dropów na żywo.
- **Konta użytkowników (sesja 90 dni)**, zapisywane kanały, synchronizacja stanu na żywo oraz dedykowany interfejs mobilny w stylu iOS.

---

## Raspberry Pi 4B (64-bit) — Instalacja i aktualizacja jak `apt`

Pakiet `.deb` dla Raspberry Pi 4B (kompilowany pod **ARM64 Cortex-A72 + NEON**) automatycznie:
- instaluje `/usr/bin/mandarinsdr` oraz menedżer `/usr/bin/mandarinsdr-ctl`,
- dodaje reguły `udev` i blokuje moduł `dvb_usb_rtl28xxu` (działa od razu bez restartu Pi!),
- tworzy usługę `systemd` (`mandarinsdr.service`) z danymi w `/var/lib/mandarinsdr` (ustawienia, konta i stacje **przetrwają każdą aktualizację**).

### Opcja 1: Instalacja i aktualizacje przez `apt` (GitHub Actions + GitHub Pages)

1. Wypchnij repozytorium na GitHub, włącz w ustawieniach repozytorium **Settings → Pages → Branch: `gh-pages`** i wypchnij tag wydania:
   ```bash
   git tag v0.2.0
   git push origin main --tags
   ```
   Workflow [release-pi4.yml](.github/workflows/release-pi4.yml) automatycznie skompiluje paczkę `mandarinsdr_0.2.0_arm64.deb` (Debian Bookworm glibc 2.36 + Cortex-A72 NEON) i opublikuje pełne repozytorium APT.

2. **Instalacja na Raspberry Pi 4B (1 polecenie):**
   ```bash
   curl -fsSL https://bartikele.github.io/MandarinRADIO/install.sh | sudo bash
   ```

3. **Aktualizacja na Raspberry Pi 4B (jak zwykły pakiet `apt`!):**
   ```bash
   sudo apt update && sudo apt upgrade -y
   ```
   lub:
   ```bash
   sudo mandarinsdr-ctl update
   ```

### Opcja 2: Lokalne zbudowanie `.deb` na Windows (Docker) i wysyłka na Pi 4B w 1 poleceniu

Z Windows PowerShell (wymagany uruchomiony Docker Desktop):
```powershell
# Samo zbudowanie dist\mandarinsdr_0.2.0_arm64.deb:
.\deploy\build-pi4.ps1

# Zbudowanie + automatyczna instalacja/aktualizacja na Pi po SSH jednym poleceniem:
.\deploy\build-pi4.ps1 -DeployTo pi@raspberrypi.local
```

### Opcja 3: Kompilacja natywna bezpośrednio na Raspberry Pi 4B

```bash
sudo bash deploy/install-pi4.sh --from-source
```

### Zarządzanie na Raspberry Pi 4B (`mandarinsdr-ctl`)

```bash
mandarinsdr-ctl status        # status usługi, adres http://<IP>:8073 i wykryty RTL-SDR
mandarinsdr-ctl logs          # logi na żywo
sudo mandarinsdr-ctl update   # aktualizacja przez APT (lub sudo mandarinsdr-ctl update plik.deb)
sudo mandarinsdr-ctl restart  # restart usługi
```

---

## Uruchomienie na Windows

```powershell
cargo build --release
.\target\release\mandarinsdr.exe
```
Panel WWW: **http://127.0.0.1:8073** (domyślne konto administratora tworzone przy pierwszym starcie, widoczne w logach konsoli).
