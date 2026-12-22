#!/usr/bin/env bash
# Optional helper script for Raspberry Pi 4 (Debian Bookworm / Trixie ARM64)
# Installs external digital voice & broadcast decoders automatically detected by RustSDR.
set -e

echo "=== Updating apt packages ==="
sudo apt-get update
sudo apt-get install -y \
  build-essential cmake git pkg-config \
  libcodec2-dev codec2 \
  rtl-433 multimon-ng direwolf fldigi qsstv sox ffmpeg \
  welle.io \
  wsjtx \
  libsndfile1-dev libfftw3-dev libitpp-dev libpulse-dev || true

echo ""
echo "=== Blacklisting kernel DVB-T driver for RTL-SDR V3 ==="
echo "blacklist dvb_usb_rtl28xxu" | sudo tee /etc/modprobe.d/blacklist-rtlsdr.conf
echo "blacklist rtl2832" | sudo tee -a /etc/modprobe.d/blacklist-rtlsdr.conf
echo "blacklist r820t" | sudo tee -a /etc/modprobe.d/blacklist-rtlsdr.conf

echo ""
echo "=== Installing udev rules ==="
sudo cp "$(dirname "$0")/99-rtlsdr.rules" /etc/udev/rules.d/99-rtlsdr.rules
sudo udevadm control --reload-rules
sudo udevadm trigger

echo ""
echo "=== Building optimized RustSDR binary for Raspberry Pi 4 (Cortex-A72 + NEON) ==="
echo "Run inside project root:"
echo "  RUSTFLAGS='-C target-cpu=cortex-a72 -C target-feature=+neon,-aes,-sha2,-crc' cargo build --release"
echo ""
echo "Optional extra decoders you can build from source into ./decoders/:"
echo "  - dsd-fme (DMR/YSF/D-Star/P25/NXDN): https://github.com/lwvmobile/dsd-fme"
echo "  - nrsc5   (HD Radio / HDR):          https://github.com/theori-io/nrsc5"
echo "  - m17-cxx-demod (M17 Codec2 audio):  https://github.com/mobilinkd/m17-cxx-demod"
echo "  - radae   (RADE-L / RADE-U):         https://github.com/drowe67/radae"
echo "  - tetra-kit / osmo-tetra (TETRA):    https://gitlab.com/larryth/tetra-kit"
echo "  - dream   (DRM):                     https://sourceforge.net/projects/drm/"
