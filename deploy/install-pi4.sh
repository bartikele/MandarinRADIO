#!/usr/bin/env bash
set -euo pipefail

# MandarinSDR 1-Command Installer for Raspberry Pi 4B (Raspberry Pi OS 64-bit / Debian ARM64)
#
# Modes:
#   1) APT Repo (1-command install + future `sudo apt update && sudo apt upgrade`!):
#        curl -fsSL https://bartikele.github.io/MandarinRADIO/install.sh | sudo bash
#      or:
#        sudo bash deploy/install-pi4.sh --apt-url https://bartikele.github.io/MandarinRADIO
#
#   2) Local .deb package:
#        sudo bash deploy/install-pi4.sh --deb ./dist/mandarinsdr_0.2.0_arm64.deb
#
#   3) Native build-from-source on Raspberry Pi 4B (automatically builds .deb and installs via apt):
#        sudo bash deploy/install-pi4.sh --from-source

# Automatically filled in by GitHub Actions when published to GitHub Pages:
DEFAULT_APT_URL="__MANDARINSDR_APT_URL__"

APT_URL=""
DEB_FILE=""
FROM_SOURCE=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --apt-url)
            APT_URL="${2:-}"
            shift 2
            ;;
        --deb)
            DEB_FILE="${2:-}"
            shift 2
            ;;
        --from-source)
            FROM_SOURCE=1
            shift
            ;;
        *)
            if [[ -f "$1" && "$1" == *.deb ]]; then
                DEB_FILE="$1"
            fi
            shift
            ;;
    esac
done

if [[ "${EUID:-$(id -u)}" -ne 0 ]]; then
    echo "Uruchom instalator jako root (sudo): curl -fsSL ... | sudo bash" >&2
    exit 1
fi

ARCH="$(dpkg --print-architecture 2>/dev/null || uname -m)"
echo "=========================================================="
echo "  MandarinSDR — Instalator dla Raspberry Pi 4B (${ARCH})"
echo "=========================================================="

if [[ "$ARCH" != "arm64" && "$ARCH" != "amd64" ]]; then
    echo "UWAGA: Wykryto architekturę '${ARCH}'."
    echo "Dla Raspberry Pi 4B zalecany jest 64-bitowy Raspberry Pi OS (arm64)."
fi

# 1. Local .deb install
if [[ -n "$DEB_FILE" ]]; then
    DEB_ABS="$(realpath "$DEB_FILE")"
    echo "==> Instalacja lokalnego pakietu: $DEB_ABS"
    apt-get update
    apt-get install -y "$DEB_ABS"
    /usr/bin/mandarinsdr-ctl install-decoders all || true
    exit 0
fi

# 2. APT repository install (enables `sudo apt update && sudo apt upgrade` and `sudo mandarinsdr-ctl update`!)
if [[ -z "$APT_URL" && "$DEFAULT_APT_URL" == http* ]]; then
    APT_URL="$DEFAULT_APT_URL"
fi

if [[ -n "$APT_URL" && "$FROM_SOURCE" -eq 0 ]]; then
    APT_URL="${APT_URL%/}"
    echo "==> Konfiguracja repozytorium APT: ${APT_URL}"
    apt-get update -qq
    apt-get install -y --no-install-recommends ca-certificates curl apt-transport-https

    echo "deb [trusted=yes arch=${ARCH}] ${APT_URL} stable main" > /etc/apt/sources.list.d/mandarinsdr.list

    echo "==> Instalacja pakietu mandarinsdr przez APT..."
    apt-get update
    apt-get install -y mandarinsdr
    echo "==> Automatyczna instalacja koderów i dekoderów SDR..."
    /usr/bin/mandarinsdr-ctl install-decoders all || true
    echo ""
    echo "Aktualizacja w przyszłości wymaga tylko:"
    echo "  sudo apt update && sudo apt upgrade -y"
    echo "lub:"
    echo "  sudo mandarinsdr-ctl update"
    exit 0
fi

# 3. Native build from source directly on Raspberry Pi 4B -> builds .deb -> installs via apt!
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

if [[ ! -f "${ROOT_DIR}/Cargo.toml" ]]; then
    echo "ERROR: Brak URL repozytorium APT i brak lokalnych źródeł Cargo.toml." >&2
    echo "Podaj --apt-url https://<USER>.github.io/<REPO> lub --deb ./mandarinsdr_..._arm64.deb" >&2
    exit 1
fi

echo "==> Kompilacja natywna na Raspberry Pi 4B (Cortex-A72 + NEON) + budowa pakietu .deb..."
apt-get update
apt-get install -y --no-install-recommends build-essential curl ca-certificates dpkg-dev pkg-config

if ! command -v cargo >/dev/null 2>&1; then
    export RUSTUP_HOME="/root/.rustup"
    export CARGO_HOME="/root/.cargo"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    export PATH="/root/.cargo/bin:${PATH}"
fi

cd "$ROOT_DIR"
RUSTFLAGS="-C target-cpu=native" cargo build --release
chmod +x deploy/build-deb.sh
./deploy/build-deb.sh "${ROOT_DIR}/target/release/mandarinsdr" "$ARCH"

LATEST_DEB="$(ls -t "${ROOT_DIR}/dist"/mandarinsdr_*_"${ARCH}".deb | head -n1)"
apt-get install -y "$LATEST_DEB"
/usr/bin/mandarinsdr-ctl install-decoders all || true
