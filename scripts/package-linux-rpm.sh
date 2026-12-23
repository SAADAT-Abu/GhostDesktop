#!/usr/bin/env bash
# @author kongweiguang
#
# Builds the Fedora package from release binaries that are already compiled. rpm reads the needed
# shared libraries from the programs, so only what they load at run time is listed by hand.

set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 ]]; then
    echo "Usage: $0 <version> <output-dir> [target-triple]" >&2
    exit 2
fi

VERSION="$1"
OUTPUT_DIR="$2"
TARGET="${3:-x86_64-unknown-linux-gnu}"

[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || {
    echo "version must be exact SemVer: $VERSION" >&2
    exit 1
}
command -v rpmbuild >/dev/null 2>&1 || {
    echo "rpmbuild is required to build the Fedora package" >&2
    exit 1
}

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "$OUTPUT_DIR"
OUT="$(cd "$OUTPUT_DIR" && pwd)"
RELEASE_DIR="$ROOT/target/$TARGET/release"
if [[ ! -f "$RELEASE_DIR/ghostdesk-desktop" && -f "$ROOT/target/release/ghostdesk-desktop" ]]; then
    RELEASE_DIR="$ROOT/target/release"
fi
for required in ghostdesk-desktop ghostdesk-host; do
    [[ -f "$RELEASE_DIR/$required" ]] || {
        echo "required packaging input is missing: $RELEASE_DIR/$required" >&2
        exit 1
    }
done

# rpm does not allow "-" in a version; "~" sorts a pre-release before its final version.
RPM_VERSION="${VERSION//-/\~}"
RPM_OUT="$OUT/GhostDesk-v${VERSION}-linux-x86_64.rpm"
TOP="$(mktemp -d)"
trap 'rm -rf "$TOP"' EXIT

cat > "$TOP/ghostdesk.spec" <<SPEC
%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}
%global _binary_payload w12.zstdio

Name: ghostdesk
Version: $RPM_VERSION
Release: 1
Summary: Native P2P Remote Desktop built with Rust and GPUI
License: GPL-3.0-or-later
URL: https://github.com/SAADAT-Abu/GhostDesktop
Requires: vulkan-loader
Recommends: mesa-vulkan-drivers
Recommends: libglvnd-egl
Recommends: polkit

%description
GhostDesk is a cross-platform remote desktop client and host powered by Iroh P2P and GPUI.

%install
install -Dm755 "$RELEASE_DIR/ghostdesk-desktop" "%{buildroot}/usr/bin/ghostdesk"
install -Dm755 "$RELEASE_DIR/ghostdesk-host" "%{buildroot}/usr/bin/ghostdesk-host"
install -Dm644 "$ROOT/resources/linux/com.kongweiguang.ghostdesk.desktop" "%{buildroot}/usr/share/applications/com.kongweiguang.ghostdesk.desktop"
install -Dm644 "$ROOT/resources/icons/ghostdesk-256.png" "%{buildroot}/usr/share/icons/hicolor/256x256/apps/com.kongweiguang.ghostdesk.png"
install -Dm644 "$ROOT/LICENSE" "%{buildroot}/usr/share/licenses/ghostdesk/LICENSE"
install -Dm644 "$ROOT/README.md" "%{buildroot}/usr/share/doc/ghostdesk/README.md"

%files
/usr/bin/ghostdesk
/usr/bin/ghostdesk-host
/usr/share/applications/com.kongweiguang.ghostdesk.desktop
/usr/share/icons/hicolor/256x256/apps/com.kongweiguang.ghostdesk.png
%license /usr/share/licenses/ghostdesk/LICENSE
%doc /usr/share/doc/ghostdesk/README.md
SPEC

rpmbuild -bb --target x86_64 --define "_topdir $TOP" "$TOP/ghostdesk.spec"
install -m644 "$TOP"/RPMS/x86_64/ghostdesk-*.rpm "$RPM_OUT"
echo "Fedora package created: $RPM_OUT"
