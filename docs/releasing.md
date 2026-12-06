# Releasing

## Release

Run `ino` (or `ino auto`) to automatically bump the package version based on the
latest conventional commit, build and push the Docker image if a `Dockerfile`
exists in the project root, then commit and push the release. Breaking changes
(`!` or `BREAKING CHANGE:`) bump major; `feat` and `perf` bump minor; other
messages default to patch.

Choose a bump explicitly with `ino patch`, `ino minor`, or `ino major`. Each
command performs the same release flow. When a `Dockerfile` is present, it must
declare the image name with a `LABEL remote="owner/image"`; Docker Buildx and
authentication to that image's registry are then required. A git remote/current
branch ready for `git push` is always required.

The release command synchronizes the workspace version in `Cargo.lock` so the
locked Docker build succeeds, and includes the updated lockfile in the release
commit. A successful release leaves no uncommitted changes. The Docker build also
resolves a stale lockfile inside its disposable builder before compiling with
`--locked`, so a fresh checkout can build even before that lockfile is committed.

## Binary releases

Add a `[package.metadata.ino.binaries]` section to `Cargo.toml` to publish
prebuilt binaries to the Twig binary registry:

```toml
[package.metadata.ino.binaries]
registry = "https://twig.silenlocatelli.ch"
namespace = "twig"
repository = "ino"
targets = ["x86_64-unknown-linux-gnu"]
```

When this section is present, `ino` builds each target with
`cargo build --release --locked --target <triple>` and uploads it beside the
Docker build, before the release commit. Assets are named
`<package>-<triple>` (with `.exe` for Windows targets) and uploaded to
`<registry>/api/v1/namespaces/<namespace>/repositories/<repository>/binaries/<version>/`.
Uploads need `TWIG_TOKEN` (or `INO_TWIG_TOKEN`) with push permission on the
repository. If neither is set, the binary build and upload are skipped with a
notice and the release continues.
Twig keeps the three newest SemVer releases and rejects older versions.

Run `ino binaries` (or `mise run binaries`) to build and upload the version in
`Cargo.toml` without making a release.

## GitHub release workflow

`.github/workflows/release-binaries.yml` publishes the binary to a GitHub
release. It runs on pushes to `main` that change `Cargo.toml`. It reads the
version from `Cargo.toml` and checks for a release tagged `v<version>`:

- If the release exists, nothing is built or published. Bump the version to get a new release.
- Otherwise it builds `x86_64-unknown-linux-gnu`, then creates the tag and release at that commit with the binary `ino-<target>` and its `.sha256` file.

The [install script](install.md#prebuilt-release) and the
[install-ino action](../README.md#use-the-github-action) download these assets.
