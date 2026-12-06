#!/bin/sh
# Install the latest prebuilt ino release from GitHub.
#
#   curl -fsSL https://raw.githubusercontent.com/silen-loc-org/twig-ino-mirror/main/scripts/install-release.sh | sh
#
# Environment overrides:
#   INO_VERSION      Release tag to install instead of the latest, such as v1.2.2
#   INO_INSTALL_DIR  Directory to install ino into (default: $HOME/.local/bin)
#   INO_REPO         GitHub repository to download from (default: silen-loc-org/twig-ino-mirror)

set -eu

repo="${INO_REPO:-silen-loc-org/twig-ino-mirror}"
version="${INO_VERSION:-latest}"
install_dir="${INO_INSTALL_DIR:-$HOME/.local/bin}"

fail() {
  echo "install-ino: $*" >&2
  exit 1
}

command -v curl >/dev/null 2>&1 || fail "curl is required"

os="$(uname -s)"
arch="$(uname -m)"
case "$os-$arch" in
  Linux-x86_64 | Linux-amd64)
    target="x86_64-unknown-linux-gnu"
    ;;
  *)
    fail "no prebuilt ino binary for $os $arch; build from source instead (see the README)"
    ;;
esac

asset="ino-$target"
if [ "$version" = "latest" ]; then
  base="https://github.com/$repo/releases/latest/download"
else
  base="https://github.com/$repo/releases/download/$version"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading $asset ($version) from $repo..."
curl -fsSL -o "$tmp/$asset" "$base/$asset" || fail "could not download $base/$asset"
curl -fsSL -o "$tmp/$asset.sha256" "$base/$asset.sha256" || fail "could not download $base/$asset.sha256"

echo "Verifying checksum..."
cd "$tmp"
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum -c "$asset.sha256" || fail "checksum mismatch for $asset; not installing"
elif command -v shasum >/dev/null 2>&1; then
  shasum -a 256 -c "$asset.sha256" || fail "checksum mismatch for $asset; not installing"
else
  fail "sha256sum or shasum is required to verify the download"
fi
cd "$HOME"

mkdir -p "$install_dir"
install -m 755 "$tmp/$asset" "$install_dir/ino"
echo "Installed ino to $install_dir/ino"
"$install_dir/ino" --version

case ":$PATH:" in
  *":$install_dir:"*)
    resolved="$(command -v ino || true)"
    if [ "$resolved" != "$install_dir/ino" ]; then
      echo "Warning: 'ino' on PATH resolves to ${resolved:-nothing}, not $install_dir/ino." >&2
      echo "Remove the other copy or move $install_dir earlier in PATH." >&2
    fi
    ;;
  *)
    echo "Note: $install_dir is not on PATH. Add it to your shell profile with:" >&2
    echo "  export PATH=\"$install_dir:\$PATH\"" >&2
    ;;
esac
