#!/usr/bin/env bash
set -euo pipefail

# Builds a clean Debian/Raspberry Pi OS .deb package for MandarinSDR.
# Usage:
#   ./deploy/build-deb.sh <path-to-mandarinsdr-binary> [arch] [version]
# Example:
#   ./deploy/build-deb.sh target/aarch64-unknown-linux-gnu/release/mandarinsdr arm64

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_PATH="${1:-${ROOT_DIR}/target/aarch64-unknown-linux-gnu/release/mandarinsdr}"
ARCH="${2:-arm64}"
VERSION="${3:-$(sed -n 's/^version = "\([^"]*\)"/\1/p' "${ROOT_DIR}/Cargo.toml" | head -n1)}"
VERSION="${VERSION#v}"
# Debian sorts ~ before empty string so 0.2.6 < 0.3.0~beta.1 < 0.3.0 upgrades cleanly via apt
DEB_VERSION="$(echo "$VERSION" | sed -E 's/-(alpha|beta|rc)/~\1/g')"

if [[ ! -f "$BIN_PATH" ]]; then
    echo "ERROR: Binary not found: $BIN_PATH" >&2
    exit 1
fi

OUT_DIR="${ROOT_DIR}/dist"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$OUT_DIR"
mkdir -p \
    "${STAGE}/DEBIAN" \
    "${STAGE}/usr/bin" \
    "${STAGE}/lib/systemd/system" \
    "${STAGE}/etc/default" \
    "${STAGE}/etc/sudoers.d" \
    "${STAGE}/etc/udev/rules.d" \
    "${STAGE}/etc/modprobe.d"

install -m 0755 "$BIN_PATH" "${STAGE}/usr/bin/mandarinsdr"
install -m 0755 "${ROOT_DIR}/deploy/mandarinsdr-ctl" "${STAGE}/usr/bin/mandarinsdr-ctl"
install -m 0644 "${ROOT_DIR}/deploy/mandarinsdr.service" "${STAGE}/lib/systemd/system/mandarinsdr.service"
install -m 0644 "${ROOT_DIR}/deploy/mandarinsdr.default" "${STAGE}/etc/default/mandarinsdr"
install -m 0644 "${ROOT_DIR}/deploy/99-rtlsdr.rules" "${STAGE}/etc/udev/rules.d/99-mandarinsdr-rtlsdr.rules"
install -m 0644 "${ROOT_DIR}/deploy/blacklist-mandarinsdr-rtlsdr.conf" "${STAGE}/etc/modprobe.d/blacklist-mandarinsdr-rtlsdr.conf"

# Scoped sudoers rule allowing ONLY RadioServer Admin/Advanced panel to trigger `mandarinsdr-ctl update` and `install-decoders`
cat > "${STAGE}/etc/sudoers.d/mandarinsdr-update" <<'SUDOEOF'
mandarinsdr ALL=(root) NOPASSWD: /usr/bin/mandarinsdr-ctl update, /usr/bin/mandarinsdr-ctl install-decoders *
SUDOEOF
chmod 0440 "${STAGE}/etc/sudoers.d/mandarinsdr-update"

# Normalize any CRLF if edited on Windows
sed -i 's/\r$//' \
    "${STAGE}/usr/bin/mandarinsdr-ctl" \
    "${STAGE}/lib/systemd/system/mandarinsdr.service" \
    "${STAGE}/etc/default/mandarinsdr" \
    "${STAGE}/etc/udev/rules.d/99-mandarinsdr-rtlsdr.rules" \
    "${STAGE}/etc/modprobe.d/blacklist-mandarinsdr-rtlsdr.conf"

INSTALLED_KB="$(du -sk "${STAGE}/usr" "${STAGE}/lib" "${STAGE}/etc" | awk '{s+=$1} END {print s}')"

cat > "${STAGE}/DEBIAN/control" <<EOF
Package: mandarinsdr
Version: ${DEB_VERSION}
Section: hamradio
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_KB}
Maintainer: Mandarin <noreply@mandarinsdr.local>
Depends: libc6, systemd, udev
Recommends: rtl-433, multimon-ng, codec2, direwolf, wsjtx, fldigi, ffmpeg, sox, welle.io, dump1090-mutability, libjxl-tools, webp
Description: RadioServer by Mandarin — WebSDR & rtl_tcp server for RTL-SDR Blog V3 & V4
 Turbo-optimized Rust WebSDR server with native FM RDS, DAB/DAB+ (HE-AAC + MOT),
 DMR AMBE+2 voice, CTCSS/DCS tone squelch, APRS/FT8 OpenStreetMap distance map,
 and Wi-Fi-optimized rtl_tcp relay for Raspberry Pi 4B.
EOF

cat > "${STAGE}/DEBIAN/conffiles" <<'EOF'
/etc/default/mandarinsdr
EOF

cat > "${STAGE}/DEBIAN/postinst" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

if ! getent group plugdev >/dev/null 2>&1; then
    groupadd --system plugdev || true
fi

if ! id -u mandarinsdr >/dev/null 2>&1; then
    useradd --system --no-create-home --home-dir /var/lib/mandarinsdr --shell /usr/sbin/nologin --gid plugdev mandarinsdr || true
else
    usermod -aG plugdev mandarinsdr || true
fi

mkdir -p /var/lib/mandarinsdr
chown -R mandarinsdr:plugdev /var/lib/mandarinsdr
if [[ -f /etc/sudoers.d/mandarinsdr-update ]]; then
    chown root:root /etc/sudoers.d/mandarinsdr-update || true
    chmod 0440 /etc/sudoers.d/mandarinsdr-update || true
fi

# Stop & disable conflicting background SDR daemons installed via Recommends (e.g. dump1090-mutability!)
# Their CLI binaries remain available on demand, but they MUST NOT hog the RTL-SDR USB port!
if [[ -f /etc/default/dump1090-mutability ]]; then
    sed -i 's/^START_DAEMON=.*/START_DAEMON="no"/' /etc/default/dump1090-mutability 2>/dev/null || true
fi
if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    for _svc in dump1090-mutability dump1090-fa readsb rtl-433 direwolf; do
        if systemctl list-unit-files "${_svc}.service" 2>/dev/null | grep -q "${_svc}" || [[ -f "/etc/init.d/${_svc}" ]]; then
            systemctl stop "${_svc}.service" 2>/dev/null || true
            systemctl disable "${_svc}.service" 2>/dev/null || true
            systemctl mask "${_svc}.service" 2>/dev/null || true
        fi
    done
fi
pkill -x dump1090-mutability 2>/dev/null || true
pkill -x dump1090 2>/dev/null || true

# Unload kernel DVB-T driver immediately so RTL-SDR works without rebooting
if command -v modprobe >/dev/null 2>&1; then
    modprobe -r rtl2832_sdr dvb_usb_rtl28xxu rtl2832 rtl2830 r820t dvb_usb_v2 2>/dev/null || true
fi

if command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules 2>/dev/null || true
    udevadm trigger --subsystem-match=usb 2>/dev/null || true
fi

if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    systemctl daemon-reload
    systemctl enable mandarinsdr.service
    # Notify Web UI progress tracker right before restarting the service
    if [[ -f /var/lib/mandarinsdr/update-status.json ]] && grep -q '"state":"running"' /var/lib/mandarinsdr/update-status.json 2>/dev/null; then
        _NOW="$(date +%s 2>/dev/null || echo 0)"
        _VER="$(dpkg-query -W -f='${Version}' mandarinsdr 2>/dev/null || echo '')"
        printf '{"state":"restarting","percent":88,"stage":"restarting","message":"Instalacja zakończona! Restartowanie serwera RadioServer...","target_version":"%s","updated_at":%s}\n' \
            "$_VER" "$_NOW" > /var/lib/mandarinsdr/update-status.json.tmp 2>/dev/null || true
        chmod 644 /var/lib/mandarinsdr/update-status.json.tmp 2>/dev/null || true
        mv -f /var/lib/mandarinsdr/update-status.json.tmp /var/lib/mandarinsdr/update-status.json 2>/dev/null || true
    fi
    systemctl restart --no-block mandarinsdr.service
    IP="$(hostname -I 2>/dev/null | awk '{print $1}' || echo '127.0.0.1')"
    echo ""
    echo "=========================================================="
    echo "  RadioServer zainstalowany i uruchomiony!"
    echo "  Panel WWW:   http://${IP}:8073"
    echo "  Aktualizacja: sudo apt update && sudo apt upgrade -y"
    echo "  Zarządzanie:  mandarinsdr-ctl status | logs | update"
    echo "=========================================================="
fi
EOF
chmod 0755 "${STAGE}/DEBIAN/postinst"

cat > "${STAGE}/DEBIAN/prerm" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "remove" ]] && command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    systemctl stop mandarinsdr.service || true
    systemctl disable mandarinsdr.service || true
fi
EOF
chmod 0755 "${STAGE}/DEBIAN/prerm"

cat > "${STAGE}/DEBIAN/postrm" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    systemctl daemon-reload || true
fi
if [[ "${1:-}" == "purge" ]]; then
    rm -rf /var/lib/mandarinsdr
fi
EOF
chmod 0755 "${STAGE}/DEBIAN/postrm"

DEB_FILE="${OUT_DIR}/mandarinsdr_${VERSION}_${ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE" "$DEB_FILE"
echo "Built Debian package: ${DEB_FILE} ($(du -h "$DEB_FILE" | awk '{print $1}'))"
