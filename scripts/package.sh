#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(awk -F'"' '/^version = / { print $2; exit }' Cargo.toml)"
DIST="$ROOT/dist"
HOST_OS="$(uname -s)"

TARGETS=("$@")
if [ "${#TARGETS[@]}" -eq 0 ]; then
    case "$HOST_OS" in
        Darwin) TARGETS=(aarch64-apple-darwin) ;;
        Linux) TARGETS=(x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu) ;;
        *) TARGETS=(x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm) ;;
    esac
fi

NEEDS_ZIG=0
NEEDS_NASM=0
NEEDS_ZIP=0

for TARGET in "${TARGETS[@]}"; do
    case "$TARGET" in
        aarch64-apple-darwin) ;;
        x86_64-pc-windows-gnu)
            NEEDS_ZIP=1
            NEEDS_NASM=1
            ;;
        aarch64-pc-windows-gnullvm)
            NEEDS_ZIP=1
            ;;
        x86_64-unknown-linux-gnu | aarch64-unknown-linux-gnu) ;;
        *)
            echo "error: unsupported target: $TARGET" >&2
            exit 1
            ;;
    esac

    if [ "$HOST_OS" != "Darwin" ] || [[ "$TARGET" != *-apple-darwin ]]; then
        NEEDS_ZIG=1
    fi
done

if [ "$NEEDS_ZIG" = "1" ] && ! command -v cargo-zigbuild >/dev/null 2>&1; then
    echo "error: cargo-zigbuild is required for cross-compilation" >&2
    echo "install it with: cargo install cargo-zigbuild --locked" >&2
    exit 1
fi
if [ "$NEEDS_NASM" = "1" ] && ! command -v nasm >/dev/null 2>&1; then
    echo "error: nasm is required to build x86_64-pc-windows-gnu" >&2
    exit 1
fi
if [ "$NEEDS_ZIP" = "1" ] && ! command -v zip >/dev/null 2>&1; then
    echo "error: zip is required to create Windows archives" >&2
    exit 1
fi

verify_arch() {
    local binary="$1"
    local pattern="$2"
    if ! file -b "$binary" | grep -qiE "$pattern"; then
        echo "error: $binary does not match the expected architecture" >&2
        file -b "$binary" >&2
        exit 1
    fi
}

write_checksum() {
    local archive="$1"
    if command -v shasum >/dev/null 2>&1; then
        (cd "$DIST" && shasum -a 256 "$archive" > "$archive.sha256")
    else
        (cd "$DIST" && sha256sum "$archive" > "$archive.sha256")
    fi
}

append_common_docs() {
    local directory="$1"
    if [ -f README.md ]; then
        cp README.md "$directory/README.md"
    fi
    if [ -f LICENSE-MIT ]; then
        cp LICENSE-MIT "$directory/LICENSE-MIT"
    fi
    if [ -f LICENSE-APACHE ]; then
        cp LICENSE-APACHE "$directory/LICENSE-APACHE"
    fi
    if [ -f config.example.toml ]; then
        cp config.example.toml "$directory/config.example.toml"
    fi
    if [ -f profiles.example.toml ]; then
        cp profiles.example.toml "$directory/profiles.example.toml"
    fi
}

package_cli() {
    local target="$1"
    local pattern="$2"
    local binary name format archive stage

    case "$target" in
        *-apple-darwin)
            binary="target/$target/release/omni-tunnel"
            name="omni-tunnel"
            format="tar.gz"
            ;;
        *-windows-*)
            binary="target/$target/release/omni-tunnel.exe"
            name="omni-tunnel.exe"
            format="zip"
            ;;
        *-linux-*)
            binary="target/$target/release/omni-tunnel"
            name="omni-tunnel"
            format="tar.gz"
            ;;
    esac

    verify_arch "$binary" "$pattern"

    stage="$(mktemp -d)"
    STAGE_DIRS="${STAGE_DIRS:-} $stage"
    archive="omni-tunnel-v${VERSION}-${target}.${format}"

    mkdir -p "$stage/omni-tunnel-v${VERSION}-${target}"
    local directory="$stage/omni-tunnel-v${VERSION}-${target}"
    cp "$binary" "$directory/$name"
    if [ "$name" = "omni-tunnel" ]; then
        chmod 755 "$directory/$name"
    fi
    append_common_docs "$directory"

    if [ "$format" = "zip" ]; then
        (cd "$stage" && zip -qr "$DIST/$archive" "omni-tunnel-v${VERSION}-${target}")
    else
        tar -C "$stage" -czf "$DIST/$archive" "omni-tunnel-v${VERSION}-${target}"
    fi

    write_checksum "$archive"
    echo "package: $DIST/$archive"
    echo "checksum: $DIST/$archive.sha256"
}

package_gui() {
    local target="$1"
    local pattern="$2"
    local binary format archive stage

    case "$target" in
        *-apple-darwin)
            binary="target/$target/release/omni-tunnel-gui"
            format="tar.gz"
            ;;
        *-windows-*)
            binary="target/$target/release/omni-tunnel-gui.exe"
            format="zip"
            ;;
        *-linux-*)
            binary="target/$target/release/omni-tunnel-gui"
            format="tar.gz"
            ;;
    esac

    verify_arch "$binary" "$pattern"

    stage="$(mktemp -d)"
    STAGE_DIRS="${STAGE_DIRS:-} $stage"
    archive="omni-tunnel-gui-v${VERSION}-${target}.${format}"
    local directory="$stage/omni-tunnel-gui-v${VERSION}-${target}"
    mkdir -p "$directory"

    case "$target" in
        *-apple-darwin)
            local app="$directory/omni-tunnel-gui.app"
            mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
            cp "$binary" "$app/Contents/MacOS/omni-tunnel-gui"
            chmod 755 "$app/Contents/MacOS/omni-tunnel-gui"
            cp assets/omni-tunnel.icns "$app/Contents/Resources/omni-tunnel.icns"
            cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>omni-tunnel</string>
    <key>CFBundleDisplayName</key>
    <string>omni-tunnel</string>
    <key>CFBundleIdentifier</key>
    <string>dev.omni-tunnel.gui</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleExecutable</key>
    <string>omni-tunnel-gui</string>
    <key>CFBundleIconFile</key>
    <string>omni-tunnel.icns</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST
            append_common_docs "$directory"
            tar -C "$stage" -czf "$DIST/$archive" "omni-tunnel-gui-v${VERSION}-${target}"
            ;;
        *-linux-*)
            cp "$binary" "$directory/omni-tunnel-gui"
            chmod 755 "$directory/omni-tunnel-gui"
            cp assets/omni-tunnel.png "$directory/omni-tunnel.png"
            cat > "$directory/omni-tunnel-gui.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=omni-tunnel
Comment=SSH tunnel and forwarding tray application
Exec=omni-tunnel-gui
Icon=omni-tunnel
Terminal=false
Categories=Network;Utility;
DESKTOP
            append_common_docs "$directory"
            tar -C "$stage" -czf "$DIST/$archive" "omni-tunnel-gui-v${VERSION}-${target}"
            ;;
        *-windows-*)
            cp "$binary" "$directory/omni-tunnel-gui.exe"
            append_common_docs "$directory"
            (cd "$stage" && zip -qr "$DIST/$archive" "omni-tunnel-gui-v${VERSION}-${target}")
            ;;
    esac

    write_checksum "$archive"
    echo "package: $DIST/$archive"
    echo "checksum: $DIST/$archive.sha256"
}

STAGE_DIRS=""
cleanup_stages() {
    for stage in $STAGE_DIRS; do
        rm -rf "$stage"
    done
}
trap cleanup_stages EXIT

if [ "$HOST_OS" != "Darwin" ] && printf '%s\n' "${TARGETS[@]}" | grep -q 'apple-darwin'; then
    if [ -z "${SDKROOT:-}" ]; then
        sdk="$(find "$HOME/.cache/omni-tunnel/macos-sdk" -maxdepth 1 -type d -name 'MacOSX*.sdk' 2>/dev/null | sort -V | tail -1 || true)"
        if [ -n "$sdk" ]; then
            export SDKROOT="$sdk"
            echo "using macOS SDK: $SDKROOT"
        fi
    fi
fi

for TARGET in "${TARGETS[@]}"; do
    if command -v rustup >/dev/null 2>&1; then
        if ! rustup target list --installed | grep -qx "$TARGET"; then
            rustup target add "$TARGET"
        fi
    fi

    if [ "$HOST_OS" = "Darwin" ] && [[ "$TARGET" == *-apple-darwin ]]; then
        cargo build --release --package omni-tunnel-cli --package omni-tunnel-ui-egui --target "$TARGET"
    else
        if [[ "$TARGET" == *-apple-darwin ]]; then
            export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
        fi
        cargo zigbuild --release --package omni-tunnel-cli --package omni-tunnel-ui-egui --target "$TARGET"
    fi

    case "$TARGET" in
        *-apple-darwin)
            PATTERN="arm64|aarch64"
            ;;
        *-windows-*)
            case "$TARGET" in
                x86_64-*) PATTERN="x86-64" ;;
                aarch64-*) PATTERN="arm64|aarch64" ;;
            esac
            ;;
        *-linux-*)
            case "$TARGET" in
                x86_64-*) PATTERN="x86-64" ;;
                aarch64-*) PATTERN="aarch64|arm64" ;;
            esac
            ;;
    esac

    mkdir -p "$DIST"
    package_cli "$TARGET" "$PATTERN"
    package_gui "$TARGET" "$PATTERN"
done
