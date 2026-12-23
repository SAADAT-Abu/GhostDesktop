#!/usr/bin/env bash
# @author kongweiguang

set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "Usage: $0 <installer.AppImage> <installer.deb> <expected-version>" >&2
    exit 2
fi

APPIMAGE="$1"
DEB="$2"
EXPECTED="$3"

[[ -f "$APPIMAGE" && -f "$DEB" ]] || {
    echo "Linux installers are missing: $APPIMAGE / $DEB" >&2
    exit 1
}

TEMPORARY="$(cd "$(mktemp -d)" && pwd -P)"
cleanup() {
    if dpkg-query -W -f='${Status}' ghostdesk 2>/dev/null | grep -q 'install ok installed'; then
        sudo dpkg --purge ghostdesk >/dev/null 2>&1 || true
    fi
    rm -rf "$TEMPORARY"
}
trap cleanup EXIT

cp "$APPIMAGE" "$TEMPORARY/GhostDesk.AppImage"
chmod +x "$TEMPORARY/GhostDesk.AppImage"
(cd "$TEMPORARY" && ./GhostDesk.AppImage --appimage-extract >/dev/null)

APPIMAGE_BIN="$TEMPORARY/squashfs-root/usr/bin/ghostdesk"
APPIMAGE_HOST="$TEMPORARY/squashfs-root/usr/bin/ghostdesk-host"
[[ -x "$APPIMAGE_BIN" && -x "$APPIMAGE_HOST" ]] || {
    echo "AppImage binaries usr/bin/ghostdesk or usr/bin/ghostdesk-host are missing" >&2
    exit 1
}

readelf -d "$APPIMAGE_BIN" | grep -E 'RUNPATH|RPATH' | grep -q '\$ORIGIN/lib' || {
    echo "AppImage binary is missing \$ORIGIN/lib RUNPATH" >&2
    readelf -d "$APPIMAGE_BIN" >&2
    exit 1
}

version="$("$TEMPORARY/squashfs-root/AppRun" --version)"
[[ "$version" == "GhostDesk $EXPECTED" ]] || {
    echo "AppImage version mismatch: expected 'GhostDesk $EXPECTED', got '$version'" >&2
    exit 1
}

deb_depends="$(dpkg-deb -f "$DEB" Depends)"
for dep in libxcb1 libxkbcommon0 libxkbcommon-x11-0 libxcb-xkb1 libvulkan1; do
    [[ "$deb_depends" == *"$dep"* ]] || {
        echo "Debian package Depends is missing $dep: $deb_depends" >&2
        exit 1
    }
done

sudo dpkg -i "$DEB"
[[ -x /usr/bin/ghostdesk && -x /usr/bin/ghostdesk-host ]] || {
    echo "Debian install missing /usr/bin/ghostdesk or /usr/bin/ghostdesk-host" >&2
    exit 1
}
version="$(/usr/bin/ghostdesk --version)"
[[ "$version" == "GhostDesk $EXPECTED" ]] || {
    echo "Debian package version mismatch: expected 'GhostDesk $EXPECTED', got '$version'" >&2
    exit 1
}

sudo dpkg -i "$DEB"
sudo dpkg --purge ghostdesk
[[ ! -e /usr/bin/ghostdesk && ! -e /usr/bin/ghostdesk-host ]] || {
    echo "Debian uninstall left binaries behind" >&2
    exit 1
}

echo "Linux AppImage and Debian install lifecycle smoke passed."
