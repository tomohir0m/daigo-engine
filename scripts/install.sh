#!/bin/sh
# Installs a prebuilt DaigoEngine bundle (daigo + clingo + z3) for Linux or macOS.
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/tomohir0m/daigo-engine/main/scripts/install.sh | sh
# Optional environment variables:
#   DAIGO_VERSION      Release tag to install (default: latest)
#   DAIGO_INSTALL_DIR  Directory for the bundle (default: ~/.local/share/daigo)
#   DAIGO_BIN_DIR      Directory for the daigo symlink (default: ~/.local/bin)
set -eu

REPO="tomohir0m/daigo-engine"
INSTALL_DIR="${DAIGO_INSTALL_DIR:-$HOME/.local/share/daigo}"
BIN_DIR="${DAIGO_BIN_DIR:-$HOME/.local/bin}"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "error: required command not found: $1" >&2
        exit 1
    fi
}

need_cmd curl
need_cmd tar

OS=$(uname -s)
ARCH=$(uname -m)

case "$OS" in
    Linux)
        case "$ARCH" in
            x86_64|amd64) TARGET="x86_64-unknown-linux-gnu" ;;
            *) echo "error: unsupported Linux architecture: $ARCH (build from source with cargo install)" >&2; exit 1 ;;
        esac
        ;;
    Darwin)
        case "$ARCH" in
            arm64|aarch64) TARGET="aarch64-apple-darwin" ;;
            x86_64)        TARGET="x86_64-apple-darwin" ;;
            *) echo "error: unsupported macOS architecture: $ARCH" >&2; exit 1 ;;
        esac
        ;;
    *)
        echo "error: unsupported OS: $OS (on Windows, use scripts/install.ps1)" >&2
        exit 1
        ;;
esac

if [ -n "${DAIGO_VERSION:-}" ]; then
    TAG="$DAIGO_VERSION"
else
    TAG=$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n 1)
    if [ -z "$TAG" ]; then
        echo "error: could not determine latest release tag from GitHub" >&2
        exit 1
    fi
fi

ASSET="daigo-${TAG}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMPDIR=$(mktemp -d)
trap 'rm -rf "$TMPDIR"' EXIT

echo "Downloading ${ASSET}..."
curl -fsSL "${BASE_URL}/${ASSET}" -o "${TMPDIR}/${ASSET}"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMPDIR}/SHA256SUMS.txt"

EXPECTED=$(awk -v f="$ASSET" '$2 == f || $2 == ("*" f) { print $1; exit }' "${TMPDIR}/SHA256SUMS.txt")
if [ -z "$EXPECTED" ]; then
    echo "error: ${ASSET} not listed in SHA256SUMS.txt" >&2
    exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL=$(sha256sum "${TMPDIR}/${ASSET}" | awk '{ print $1 }')
elif command -v shasum >/dev/null 2>&1; then
    ACTUAL=$(shasum -a 256 "${TMPDIR}/${ASSET}" | awk '{ print $1 }')
else
    echo "error: neither sha256sum nor shasum found to verify checksum" >&2
    exit 1
fi

if [ "$EXPECTED" != "$ACTUAL" ]; then
    echo "error: checksum mismatch for ${ASSET}" >&2
    echo "  expected: ${EXPECTED}" >&2
    echo "  actual:   ${ACTUAL}" >&2
    exit 1
fi

tar -xzf "${TMPDIR}/${ASSET}" -C "$TMPDIR"
EXTRACTED="${TMPDIR}/daigo-${TAG}-${TARGET}"
if [ ! -f "${EXTRACTED}/daigo" ]; then
    echo "error: unexpected archive layout" >&2
    exit 1
fi

mkdir -p "$(dirname "$INSTALL_DIR")" "$BIN_DIR"
rm -rf "$INSTALL_DIR"
mv "$EXTRACTED" "$INSTALL_DIR"
chmod +x "${INSTALL_DIR}/daigo" "${INSTALL_DIR}/clingo" "${INSTALL_DIR}/z3"

if [ "$OS" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$INSTALL_DIR" 2>/dev/null || true
fi

ln -sf "${INSTALL_DIR}/daigo" "${BIN_DIR}/daigo"

echo "Installed: $("${BIN_DIR}/daigo" --version)"
echo "Bundle:    ${INSTALL_DIR} (daigo, clingo, z3)"
echo "Binary:    ${BIN_DIR}/daigo"

case ":${PATH}:" in
    *":${BIN_DIR}:"*) ;;
    *)
        echo ""
        echo "Add ${BIN_DIR} to your PATH:"
        echo "  export PATH=\"${BIN_DIR}:\$PATH\""
        ;;
esac
