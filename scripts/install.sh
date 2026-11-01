#!/usr/bin/env bash
set -euo pipefail

repository="https://twig.silenlocatelli.ch/twig/ino"
prefix="${INO_PREFIX:-$HOME/.local}"

if ! command -v git >/dev/null 2>&1; then
  echo "git is required to install Ino." >&2
  exit 1
fi
if ! command -v zig >/dev/null 2>&1; then
  cat >&2 <<'EOF'
Zig is required to install Ino. Install Zig 0.14.1 or newer from
https://ziglang.org/download/ and run this script again.
EOF
  exit 1
fi

temporary="$(mktemp -d)"
trap 'rm -rf "$temporary"' EXIT

git clone --depth 1 "$repository" "$temporary/ino"
(
  cd "$temporary/ino"
  zig build -Doptimize=ReleaseSafe
)

install -d "$prefix/bin"
install -m 755 "$temporary/ino/zig-out/bin/ino" "$prefix/bin/ino"
echo "Installed Ino to $prefix/bin/ino"
