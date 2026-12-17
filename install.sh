#!/bin/sh
# Installs the `ocadox` command on macOS or Linux.
#   curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.sh | sh
# Options (environment): OCADOX_VERSION=v0.3.0 to pin a version (or nightly),
# OCADOX_DIR=/somewhere/bin to choose where it goes (default ~/.local/bin).
set -eu

repo="kennethyork/Ocadox"
dir="${OCADOX_DIR:-$HOME/.local/bin}"

case "$(uname -s)" in
  Darwin) os="apple-darwin" ;;
  Linux) os="unknown-linux-gnu" ;;
  *) echo "This installer is for macOS and Linux. On Windows use install.ps1." >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch="x86_64" ;;
  arm64 | aarch64) arch="aarch64" ;;
  *) echo "There's no prebuilt ocadox for $(uname -m). Build it from source: cargo build --release -p ocadox-cli" >&2; exit 1 ;;
esac
target="$arch-$os"
asset="ocadox-$target.tar.gz"

if [ -n "${OCADOX_BASE_URL:-}" ]; then
  base="$OCADOX_BASE_URL"
elif [ -n "${OCADOX_VERSION:-}" ]; then
  base="https://github.com/$repo/releases/download/$OCADOX_VERSION"
else
  base="https://github.com/$repo/releases/latest/download"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $asset"
if ! curl -fsSL "$base/$asset" -o "$tmp/$asset" 2>/dev/null; then
  if [ -n "${OCADOX_VERSION:-}${OCADOX_BASE_URL:-}" ]; then
    echo "Couldn't download $base/$asset" >&2; exit 1
  fi
  # No release yet: use the nightly, the newest build of main that passed every check.
  base="https://github.com/$repo/releases/download/nightly"
  echo "There's no release yet, so this installs the nightly build."
  curl -fsSL "$base/$asset" -o "$tmp/$asset"
fi
curl -fsSL "$base/SHA256SUMS" -o "$tmp/SHA256SUMS"

expected="$(grep " $asset\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp/$asset" | cut -d' ' -f1)"
else
  actual="$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)"
fi
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  echo "The download doesn't match its checksum, so it wasn't installed." >&2
  exit 1
fi

tar -xzf "$tmp/$asset" -C "$tmp"
mkdir -p "$dir"
install -m 755 "$tmp/ocadox" "$dir/ocadox"
echo "Installed ocadox to $dir/ocadox"

case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add it to your PATH: export PATH=\"$dir:\$PATH\"  (put that line in ~/.zshrc or ~/.bashrc)" ;;
esac
echo "Next: cd into a project and run: ocadox setup"
