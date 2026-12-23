#!/usr/bin/env bash
# @author kongweiguang

set -euo pipefail

if [[ $# -lt 3 || $# -gt 4 ]]; then
    echo "Usage: $0 <installer.dmg> <updater.app.tar.gz> <expected-version> [expected-arch]" >&2
    exit 2
fi

DMG="$1"
ARCHIVE="$2"
EXPECTED="$3"
EXPECTED_ARCH="${4:-}"

if [[ -n "$EXPECTED_ARCH" ]]; then
    case "$EXPECTED_ARCH" in
        arm64|x86_64) ;;
        *)
            echo "invalid expected architecture: $EXPECTED_ARCH (expected arm64 or x86_64)" >&2
            exit 1
            ;;
    esac
else
    DMG_NAME="$(basename "$DMG")"
    case "$DMG_NAME" in
        *macos-aarch64*)
            EXPECTED_ARCH="arm64"
            ;;
        *macos-x86_64*)
            EXPECTED_ARCH="x86_64"
            ;;
        *)
            echo "warning: cannot infer expected arch from DMG filename '$DMG_NAME'; skipping arch check" >&2
            ;;
    esac
fi

[[ -f "$DMG" && -f "$ARCHIVE" ]] || {
    echo "macOS artifacts are missing: $DMG / $ARCHIVE" >&2
    exit 1
}
[[ "$(uname -s)" == "Darwin" ]] || {
    echo "macOS smoke must run on macOS" >&2
    exit 1
}

TEMP_ROOT="$(mktemp -d)"
MOUNT="$TEMP_ROOT/mount"
EXTRACT="$TEMP_ROOT/extract"

cleanup() {
    hdiutil detach "$MOUNT" >/dev/null 2>&1 ||
        hdiutil detach "$MOUNT" -force >/dev/null 2>&1 || true
    rm -rf "$TEMP_ROOT"
}
trap cleanup EXIT

attach_dmg() {
    local attempt output status=1
    for attempt in 1 2 3 4 5; do
        if output="$(hdiutil attach -nobrowse -readonly -mountpoint "$MOUNT" "$DMG" 2>&1)"; then
            return 0
        else
            status=$?
        fi
        printf 'hdiutil attach failed (%s/5, exit %s):\n%s\n' "$attempt" "$status" "$output" >&2
        hdiutil detach "$MOUNT" -force >/dev/null 2>&1 || true
        if [[ $attempt -lt 5 ]]; then
            sleep $((attempt * 2))
        fi
    done
    return "$status"
}

verify_app_bundle() {
    local app="$1"
    local label="$2"
    local required bundle_id min_os bin_path bin_arch version

    for required in \
        "$app/Contents/Info.plist" \
        "$app/Contents/MacOS/GhostDesk" \
        "$app/Contents/MacOS/ghostdesk-host" \
        "$app/Contents/Resources/ghostdesk.icns" \
        "$app/Contents/Resources/LICENSE" \
        "$app/Contents/Resources/README.md"; do
        [[ -f "$required" ]] || {
            echo "$label missing required file: $required" >&2
            exit 1
        }
    done
    [[ -x "$app/Contents/MacOS/GhostDesk" && -x "$app/Contents/MacOS/ghostdesk-host" ]] || {
        echo "$label executables are not executable" >&2
        exit 1
    }

    bundle_id="$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$app/Contents/Info.plist")"
    [[ "$bundle_id" == "com.kongweiguang.ghostdesk" ]] || {
        echo "$label CFBundleIdentifier mismatch: expected 'com.kongweiguang.ghostdesk', got '$bundle_id'" >&2
        exit 1
    }
    min_os="$(/usr/libexec/PlistBuddy -c "Print :LSMinimumSystemVersion" "$app/Contents/Info.plist")"
    [[ "$min_os" == "13.0" ]] || {
        echo "$label LSMinimumSystemVersion mismatch: expected '13.0', got '$min_os'" >&2
        exit 1
    }

    if [[ -n "$EXPECTED_ARCH" ]]; then
        for bin_path in "$app/Contents/MacOS/GhostDesk" "$app/Contents/MacOS/ghostdesk-host"; do
            bin_arch="$(lipo -archs "$bin_path" | xargs)"
            [[ "$bin_arch" == "$EXPECTED_ARCH" ]] || {
                echo "$label architecture mismatch for $bin_path: expected '$EXPECTED_ARCH', got '$bin_arch'" >&2
                exit 1
            }
        done
    fi

    codesign --verify --strict "$app/Contents/MacOS/ghostdesk-host"
    codesign --verify --deep --strict "$app"

    version="$("$app/Contents/MacOS/GhostDesk" --version)"
    [[ "$version" == "GhostDesk $EXPECTED" ]] || {
        echo "$label version mismatch: expected 'GhostDesk $EXPECTED', got '$version'" >&2
        exit 1
    }
}

mkdir -p "$MOUNT" "$EXTRACT"
attach_dmg

verify_app_bundle "$MOUNT/GhostDesk.app" "DMG bundle"

tar -xzf "$ARCHIVE" -C "$EXTRACT"
if find "$EXTRACT" -type l -print -quit | grep -q .; then
    echo "macOS updater archive contains forbidden symlink" >&2
    exit 1
fi
top_count="$(find "$EXTRACT" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')"
if [[ "$top_count" -ne 1 || ! -d "$EXTRACT/GhostDesk.app" || "$(basename "$(find "$EXTRACT" -mindepth 1 -maxdepth 1)")" != "GhostDesk.app" ]]; then
    echo "macOS updater archive must contain exactly one top-level GhostDesk.app directory (found $top_count)" >&2
    exit 1
fi
verify_app_bundle "$EXTRACT/GhostDesk.app" "macOS updater archive"

echo "macOS DMG and updater archive smoke passed."
