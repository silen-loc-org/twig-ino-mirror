---
name: ino-cli
description: Explain and operate the `ino` command-line tool. Covers version determination (semver, autoincrement, commit date and hash), `ino exec` version injection, automatic and explicit releases, binary uploads, the Git and Dockerfile preconditions for releasing, and the `ino once` commands for Once-managed apps and the remote deployment server. Use when the user asks what ino does, which ino command to run, how to configure or release with ino, or why an ino release or deploy failed.
---

# Ino CLI

Ino determines project versions and releases them. It answers four version
questions at once: semantic version, commit-count autoincrement, latest commit
date, and full commit hash. It can also build and push a Docker image, upload
prebuilt binaries, and deploy apps to Once-compatible hosts or an Ino server.

Ino is a single Rust binary. The repository is `https://twig.silenlocatelli.ch/twig/ino`.
Run `ino --help` or `ino <command> --help` for the authoritative flag list.

## Command summary

| Command | What it does |
| --- | --- |
| `ino` or `ino auto` | Release. Bumps the version from the latest conventional commit, builds and pushes, then commits and pushes the release. |
| `ino patch` / `ino minor` / `ino major` | Same release flow with an explicit bump. |
| `ino new` | Print the versions without changing anything. Read-only. |
| `ino exec <cmd...>` | Run a command with version values in its environment. |
| `ino binaries` | Build and upload the configured binaries for the current version, without releasing. |
| `ino skill` | Print the app-preparation guidance (`skills/ino-once/SKILL.md`) for an agent. Prints only. |
| `ino once ...` | Manage Once-compatible apps, the remote Ino server, and scheduled backups. See below. |

## Versions

`ino new` prints:

```
semver: 1.0.0
autoincrement: 64
commit date: 2026-11-07
commit hash: 6c9fe2cbd3b0e6c4b8ec7f7fb18aad47ae0f038a
```

- **semver** comes from the project manifest (`Cargo.toml` `[package].version`,
  or `build.zig.zon` `.version`; `build.zig.zon` wins if both exist).
- **autoincrement** is the commit count.
- **commit date** and **commit hash** come from the latest commit.

`ino exec` runs a command with both naming forms set:

| Value | `INO_*` | `VERSION_*` |
| --- | --- | --- |
| Semver | `INO_VERSION`, `INO_SEMVER` | `VERSION`, `VERSION_SEMVER` |
| Autoincrement | `INO_AUTOINCREMENT` | `VERSION_AUTOINCREMENT` |
| Commit date | `INO_COMMIT_DATE` | `VERSION_COMMIT_DATE` |
| Commit hash | `INO_COMMIT_HASH` | `VERSION_COMMIT_HASH` |

```sh
ino exec npm run build
```

Exit status is the wrapped command's status.

## Releasing

A release does the following, in order:

1. Picks the bump. Plain `ino` and `ino auto` read the latest conventional
   commit. Breaking changes (`!` after the type, or a `BREAKING CHANGE:` footer)
   bump major. `feat` and `perf` bump minor. Anything else bumps patch.
   `ino patch`, `ino minor`, and `ino major` override this.
2. Writes the new version to the manifest. For Rust it also updates the matching
   package entry in `Cargo.lock`. That lockfile change stays uncommitted, so
   commit it separately if you want it kept.
3. If a `Dockerfile` exists, builds the image with Docker Buildx and pushes the
   versioned tag and `latest`. The image name comes from `LABEL remote="owner/image"`,
   which is required whenever a Dockerfile is present.
4. If `[package.metadata.ino.binaries]` is set in `Cargo.toml`, builds each target
   and uploads it to the Twig binary registry. Skipped with a notice when no token
   is set.
5. If the Dockerfile has both `ino.deploy.server` and `ino.deploy.host` labels,
   asks that Ino server to update the app to the new image. This needs `INO_API_KEY`
   in the local environment.
6. Commits the release and pushes it.

Preconditions: a Git repository with a remote, a current branch ready to push,
and a usable manifest. Missing any of these stops the release before side effects.
Releases push to the remote. Confirm with the user before running one unless they
asked for it.

## Binary uploads

`ino binaries` (or `mise run binaries`) builds the version in `Cargo.toml` and uploads
it without releasing. Configure targets in `Cargo.toml`:

```toml
[package.metadata.ino.binaries]
registry = "https://twig.silenlocatelli.ch"
namespace = "twig"
repository = "ino"
targets = ["x86_64-unknown-linux-gnu"]
```

Uploads need `TWIG_TOKEN` (or `INO_TWIG_TOKEN`) with push permission. Twig keeps
the three newest SemVer releases and rejects older versions.

## Once apps (`ino once`)

`ino once` is a native port of the non-interactive Once CLI (target: Once v0.3.4).
It talks to Docker Engine directly and does not need the upstream `once` binary.
It works on apps already managed by Once in the same namespace (`-n/--namespace`,
default `once`), with no adoption step. It needs host access to the Docker daemon.
The interactive Once TUI and first-run installer are not included. `ino once` with
no subcommand prints help.

| Subcommand | Purpose |
| --- | --- |
| `list` (`ls`) | List installed apps. |
| `start <host>` / `stop <host>` | Start or stop an app. |
| `deploy <image> --host <host> [flags]` | Deploy an image through the Once proxy. Flags cover hostname/TLS, env, SMTP, CPU/memory, auto-update and backup, backup path, and registry credentials (`--registry-password-stdin` avoids putting a password in the command line). |
| `update <host> [--image ...] [flags]` | Change an app's image or settings. |
| `backup <host> <file>` / `restore <file>` | Archive an app's data, or restore an archive. |
| `remove <host> [--remove-data]` (`rm`) | Remove an app. Data is kept unless `--remove-data` is given. |
| `teardown [--remove-data]` | Remove all apps and the proxy. |
| `keys reset <host>` / `keys set <host>` | Regenerate or set secret keys, then redeploy the app. |
| `exec <host> <cmd...>` | Run a command inside an app container. |
| `background install` / `uninstall` / `run` | Manage the scheduled service. Every five minutes it checks for updates and backups. Updates and automatic backups run at most once a day, with 30 days of backup retention. `install` needs root. `run --once --no-self-update` does one foreground check. |
| `version` | Print Ino and Once compatibility versions. |
| `self-update` | Reinstall Ino from the repository in `[package].repository`. Set `INO_SELF_UPDATE_SCRIPT` to run a custom script instead. |

Only use `--take-over-once` on `background install` when replacing an existing
upstream Once service. Ino refuses to start a second scheduler otherwise.

## Remote Ino server (`ino once server`, `ino once remote`)

- `ino once server setup --host <host> [--version <tag>] [--port 80]` installs or
  reconciles the Ino management server as a Once-managed app. It defaults to the
  running binary's version and mounts the Docker socket only into that app. Build
  and push the image first, and set `INO_API_KEY` to a random bearer key on the
  server side.
- `ino once server serve` runs the server inside its container. Do not run it by hand.
- `ino once remote create` is the first deploy of a new app. Run it from the
  project directory, not `ino`. It reads the deploy labels from the Dockerfile,
  asks for the API key if `INO_API_KEY` is unset (input hidden), asks for
  `KEY=VALUE` environment variables ended by a blank line, warns if the host
  does not resolve, and asks for confirmation. It then releases and asks the
  server to create the app. If it fails after the release was pushed, run it
  again.
- After the app exists, use plain `ino` for releases. A release checks that the
  app exists on the server first. If it is missing, the release stops and points
  to `ino once remote create`. If it already exists, `create` stops and points to `ino`.
- Remote deployment currently supports Rust projects only.

Deploy labels in the Dockerfile:

```dockerfile
LABEL remote="owner/app" \
      ino.deploy.server="https://ino.example.com" \
      ino.deploy.host="app.example.com"
```

The server URL must be HTTPS, except loopback HTTP for local tests. Never put
keys or passwords in labels.

## Troubleshooting

| Symptom | Likely cause |
| --- | --- |
| Release stops before any side effects | Not a Git repo, no remote, branch not ready to push, or no `Cargo.toml` / `build.zig.zon` version. |
| `Dockerfile` error about `remote` | The Dockerfile exists but has no `LABEL remote="owner/image"`. |
| Image build or push fails | Docker Buildx missing, or registry authentication not configured. |
| `INO_API_KEY must be set` | A deploy label pair exists but the key is missing from the local environment. |
| Partial deploy label pair | Only one of `ino.deploy.server` / `ino.deploy.host` is set. Both are required. |
| `create` says the app exists | Use `ino` to update it. |
| `ino` says the app is missing | Use `ino once remote create` for the first deploy. |
| `ino once` cannot see apps | Wrong namespace (`-n`), or no access to the Docker daemon. |
| Binary upload skipped | No `TWIG_TOKEN` or `INO_TWIG_TOKEN`. This is not an error; the release continues. |

## Safety

- Releases commit and push to the remote. Treat them as outward-facing.
- `ino once remove` and `ino once teardown` keep data unless `--remove-data` is
  passed. Confirm before using `--remove-data`.
- `ino once keys reset` regenerates secrets and redeploys the app. Confirm first.
- Read secrets from the environment or stdin. Do not print them or put them in
  command lines.
