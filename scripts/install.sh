#!/usr/bin/env bash
set -euo pipefail

repository="https://twig.silenlocatelli.ch/twig/ino"

if ! command -v cargo >/dev/null 2>&1; then
  cat >&2 <<'EOF'
Rust and Cargo are required to install Ino. Install Rust from https://rustup.rs/
and then run this script again.
EOF
  exit 1
fi

cargo install --git "$repository" --locked --force
