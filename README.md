# Ino

Ino determines version names, tags, and numbers for a project. See the
[overview](docs/overview.md) for what it does and why.

## Install the binary

Install the latest prebuilt release (Linux x86_64, no Rust needed):

```sh
curl -fsSL https://raw.githubusercontent.com/silen-loc-org/twig-ino-mirror/main/scripts/install-release.sh | sh
```

This installs `ino` to `~/.local/bin`. Set `INO_VERSION=v1.2.2` to install a
specific release, or `INO_INSTALL_DIR` to choose another directory.

To build from source instead, run `mise run install`, or
`cargo install --git https://twig.silenlocatelli.ch/twig/ino --locked`. See
[installing](docs/install.md) for details.

## Use the GitHub Action

Use the `install-ino` composite action in any workflow on a Linux x86_64 runner.
It installs the latest release (or `version`), verifies its checksum, and adds
`ino` to `PATH` for later steps:

```yaml
steps:
  - uses: silen-loc-org/twig-ino-mirror/actions/install-ino@main
    with:
      version: latest   # optional, such as v1.2.2
  - run: ino --version
```

Inputs: `version` (default `latest`) and `install-dir` (default `$HOME/.local/bin`).
The output `path` is the full path to the installed binary.

## Documentation

- [Overview](docs/overview.md): what Ino does and why it exists
- [Installing](docs/install.md): prebuilt and source installs, `INO_PREFIX`
- [Releasing](docs/releasing.md): the `ino` release flow, binary uploads, and the GitHub release workflow
- [Commands](docs/commands.md): versions, `ino exec`, the agent skill, Once apps, and the VPS server
- [`ino once` reference](docs/once-cli.md): complete command, flag, and compatibility reference
- [VPS server guide](docs/once-server.md): bootstrap, API, and release-triggered deployment
