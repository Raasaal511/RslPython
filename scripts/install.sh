#!/usr/bin/env bash
set -euo pipefail

REPO="Raasaal511/RslPython"
VERSION="${RSLPYTHON_VERSION:-latest}"
INSTALL_DIR="${RSLPYTHON_INSTALL_DIR:-$HOME/.local/bin}"
# Another address, for example a mirror.
RELEASES="${RSLPYTHON_RELEASES:-https://github.com/${REPO}/releases}"

os="$(uname -s | tr '[:upper:]' '[:lower:]')"
arch="$(uname -m)"

case "$os" in
  darwin) os="apple-darwin" ;;
  linux) os="unknown-linux-gnu" ;;
  *)
    echo "unsupported OS: $os" >&2
    exit 1
    ;;
esac

case "$arch" in
  arm64 | aarch64) arch="aarch64" ;;
  x86_64 | amd64) arch="x86_64" ;;
  *)
    echo "unsupported architecture: $arch" >&2
    exit 1
    ;;
esac

target="${arch}-${os}"
mkdir -p "$INSTALL_DIR"

if command -v curl >/dev/null 2>&1; then
  if [ "$VERSION" = "latest" ]; then
    url="${RELEASES}/latest/download/rslpython-${target}"
  else
    url="${RELEASES}/download/${VERSION}/rslpython-${target}"
  fi
  # A failed download leaves the installed version as it was.
  if curl -fsSL "$url" -o "$INSTALL_DIR/rslpython.new"; then
    chmod +x "$INSTALL_DIR/rslpython.new"
    mv -f "$INSTALL_DIR/rslpython.new" "$INSTALL_DIR/rslpython"
    echo "installed rslpython to $INSTALL_DIR/rslpython"
    echo "add $INSTALL_DIR to PATH if needed"
    exit 0
  fi
fi

if ! command -v cargo >/dev/null 2>&1; then
  echo "no release binary found and cargo is not installed" >&2
  exit 1
fi

echo "release binary unavailable, installing from source with cargo"
cargo install --git "https://github.com/${REPO}.git" --locked rslpython
echo "installed rslpython with cargo"
