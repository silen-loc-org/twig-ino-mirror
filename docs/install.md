# Installing ino

## Prebuilt release

The install script downloads `ino-<target>` and its `.sha256` file from the
latest GitHub release, checks the checksum, and installs `ino` to
`~/.local/bin`:

```sh
curl -fsSL https://raw.githubusercontent.com/silen-loc-org/twig-ino-mirror/main/scripts/install-release.sh | sh
```

- `INO_VERSION=v1.2.2` installs a specific release instead of the latest.
- `INO_INSTALL_DIR` changes the install directory.
- Only `x86_64-unknown-linux-gnu` is published. Other platforms need a source build.

Releases are published by the GitHub workflow described in
[releasing](releasing.md#github-release-workflow).

## Build from source

Run `mise run install` to build with `cargo build --release --locked` and install
to `$INO_PREFIX/bin` (default: `~/.local/bin`). An `ino` previously installed with
`cargo install` (`~/.cargo/bin/ino`) is uninstalled, including its cargo
metadata, rather than overwritten, since `~/.cargo/bin` usually comes before
`~/.local/bin` on PATH and a cargo-managed copy would keep returning the old
build. Any other regular-file `ino` on PATH that differs from the new build is
overwritten. The task then verifies that `ino` on PATH reports the version from
`Cargo.toml`. Without mise, `cargo install --git https://twig.silenlocatelli.ch/twig/ino --locked`
installs the same tool.

## GitHub Actions

Workflows can install ino with the `install-ino` composite action. See the
[README](../README.md#use-the-github-action) for usage.
