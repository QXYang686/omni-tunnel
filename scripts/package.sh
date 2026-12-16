#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(awk -F'"' '/^version = / { print $2; exit }' Cargo.toml)"
DIST="$ROOT/dist"
HOST_OS="$(uname -s)"

TARGETS=("$@")
if [ "${#TARGETS[@]}" -eq 0 ]; then
    TARGETS=(aarch64-apple-darwin)
fi

NEEDS_ZIG=0

for TARGET in "${TARGETS[@]}"; do
    case "$TARGET" in
        aarch64-apple-darwin) ;;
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

for TARGET in "${TARGETS[@]}"; do
    if command -v rustup >/dev/null 2>&1; then
        if ! rustup target list --installed | grep -qx "$TARGET"; then
            rustup target add "$TARGET"
        fi
    fi

    if [ "$HOST_OS" = "Darwin" ] && [[ "$TARGET" == *-apple-darwin ]]; then
        cargo build --release --target "$TARGET"
    else
        if [[ "$TARGET" == *-apple-darwin ]]; then
            export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
        fi
        cargo zigbuild --release --target "$TARGET"
    fi

    case "$TARGET" in
        *-apple-darwin)
            BIN="target/$TARGET/release/omni-tunnel"
            BIN_NAME="omni-tunnel"
            PATTERN="arm64|aarch64"
            ;;
    esac

    if ! file -b "$BIN" | grep -qiE "$PATTERN"; then
        echo "error: $BIN does not match the expected architecture for $TARGET" >&2
        file -b "$BIN" >&2
        exit 1
    fi

    NAME="omni-tunnel-v${VERSION}-${TARGET}"
    STAGE="$(mktemp -d)"
    trap 'rm -rf "$STAGE"' EXIT

    mkdir -p "$STAGE/$NAME" "$DIST"
    cp "$BIN" "$STAGE/$NAME/$BIN_NAME"
    chmod 755 "$STAGE/$NAME/$BIN_NAME"
    if [ -f README.md ]; then
        cp README.md "$STAGE/$NAME/README.md"
    fi

    ARCHIVE="$NAME.tar.gz"
    tar -C "$STAGE" -czf "$DIST/$ARCHIVE" "$NAME"

    if command -v shasum >/dev/null 2>&1; then
        (cd "$DIST" && shasum -a 256 "$ARCHIVE" > "$ARCHIVE.sha256")
    else
        (cd "$DIST" && sha256sum "$ARCHIVE" > "$ARCHIVE.sha256")
    fi

    echo "package: $DIST/$ARCHIVE"
    echo "checksum: $DIST/$ARCHIVE.sha256"

    rm -rf "$STAGE"
    trap - EXIT
done
