# Ino VPS server

The VPS server is a Zig HTTP process running inside a Once-managed app. It uses
the existing Once namespace, the local Docker CLI, network, persistent volume,
and Kamal proxy; it does not expose the Docker API to remote clients.

## Bootstrap

Publish the root server image to `silenloc/ino` with the version tag used by
the local `ino` binary. On the VPS host, with Docker access to the target Once
namespace, set a non-empty bearer key and run:

```sh
INO_VERSION="$(ino once version | awk '{print $2}')"
docker buildx build --push \
  -t "silenloc/ino:${INO_VERSION}" -t silenloc/ino:latest .

export INO_API_KEY="$(openssl rand -hex 32)"
ino once server setup --host ino.example.com
```

The image version defaults to the running CLI version; choose another tag with
`--version`. Setup reuses the selected image if it is already present in the
local Docker image store, otherwise it pulls that tag from the registry. The
server listens on port 80 by default; use `--port` to select a different
internal port. Setup is safe to rerun for the marked server app and
does not replace unrelated Once apps or their data. The public hostname must
resolve to the VPS, with ports 80 and 443 reachable for the existing proxy's
TLS handling.

The server container receives `INO_API_KEY` as a runtime environment value,
not as an image label or Once settings label. Docker administrators can inspect
container runtime configuration and have host-level privileges. The Docker
socket is mounted only into the marked server container, so protect the API
key and allow access only to trusted operators.

## Tracer API

The server exposes:

| Route | Authentication | Response |
| --- | --- | --- |
| `GET /up` | None | `200 {"status":"ok"}` |
| `GET /api/v1/apps` | `Authorization: Bearer <INO_API_KEY>` | `200` array of redacted app summaries refreshed from the selected Once namespace |
| `POST /api/v1/apps` | `Authorization: Bearer <INO_API_KEY>` | `201` redacted summary after Once deploy and `/up` verification |
| `PATCH /api/v1/apps/{host}` | `Authorization: Bearer <INO_API_KEY>` | `200` redacted summary after safe image/settings update |
| `POST /api/v1/apps/{host}/start` | `Authorization: Bearer <INO_API_KEY>` | `200` refreshed app summary |
| `POST /api/v1/apps/{host}/stop` | `Authorization: Bearer <INO_API_KEY>` | `200` refreshed app summary |
| `POST /api/v1/apps/{host}/restart` | `Authorization: Bearer <INO_API_KEY>` | `200` refreshed app summary |
| `DELETE /api/v1/apps/{host}?remove_data=false` | `Authorization: Bearer <INO_API_KEY>` | `204`; app data is retained by default |
| `POST /api/v1/apps/{host}/exec` | `Authorization: Bearer <INO_API_KEY>` | `200` exit code and separate stdout/stderr, even for a nonzero exit |
| `GET /api/v1/apps/{host}/logs?tail=100` | `Authorization: Bearer <INO_API_KEY>` | `200` bounded log output |

Missing or invalid bearer credentials receive a JSON `401` response. App
summaries include name, hostname, image, running state, and URL; environment
values, SMTP/registry credentials, and Once keys are not returned.

Deploy request fields mirror the Once app settings while keeping sensitive
values inside the authenticated request body:

```json
{
  "image": "traefik/whoami:latest",
  "settings": {
    "host": "whoami.example.com",
    "env": {"MODE": "production"},
    "autoUpdate": true
  }
}
```

The `settings.host` value is required. Optional settings include `disableTLS`,
`env`, `smtp`, `resources`, `autoUpdate`, `backup`, and `registry`. Registry
credentials, if supplied, are used for the image pull and persisted through the
existing Once settings convention. The registry host must match the image
reference. Hostname conflicts return `409`; invalid settings return sanitized
`400` JSON, and Docker deployment failures return a sanitized `502`. For
`PATCH`, omitted fields retain their current settings; provided nested sections
replace that section. The server app may update itself: its replacement keeps
the Docker socket mount, runtime API key, and port. Because replacing the
current server can interrupt its own response, clients should read the app list
after a transport or gateway failure to confirm the requested image is running.
Removing an app keeps its persistent volume unless `remove_data=true` is
explicitly supplied. The API does not allow the server to start, stop, restart,
or remove its own container; use local `ino once server setup` to reconcile it
and local `ino once remove` for recovery.

Exec is non-interactive (no TTY), accepts a JSON `command` argument array, and
caps combined stdout/stderr at 1 MiB. A nonzero process exit is returned in the
JSON `exitCode`; it does not turn the HTTP response into an error. Logs default
to the last 100 lines, clamp `tail` to 500, and cap output at 1 MiB. Both return
a `truncated` flag when the byte limit is reached. The namespace lock is held
while an operation runs; each request refreshes Docker-backed state before it
starts, and mutations refresh again before returning.

JSON request bodies are limited to 128 KiB. Exec accepts at most 128 arguments
and 64 KiB of command text. Invalid JSON, query, and path inputs receive
sanitized JSON errors; error responses never include raw Docker messages or
request settings. Missing applications return `404`, invalid state and hostname
conflicts return `409`, and Docker/proxy failures return `502`.

## Release-triggered deployment

Opt in from an app's Dockerfile with both target labels; keep the bearer key in
the local release environment, never in the image:

```dockerfile
LABEL remote="owner/app" \
      ino.deploy.server="https://ino.example.com" \
      ino.deploy.host="writer.example.com"
```

Then run the normal `ino` release command with `INO_API_KEY` available locally.
After the versioned image is pushed and the Git release is committed/pushed,
Ino sends the selected server `PATCH` to update the app to `owner/app:<version>`.
With neither deployment label, existing release behavior is unchanged. A
partial label pair or missing key fails before release side effects. The server
URL must be HTTPS, except loopback HTTP for local tests.

To create a new app, run `ino once remote create` from the project root. It reads
the deployment labels from the Dockerfile, then asks interactively for:

- the Ino server API key, unless `INO_API_KEY` is already set (input is hidden);
- the app's environment variables, as `KEY=VALUE` lines, ended by a blank line.

It warns if the host does not resolve yet and asks for confirmation. It then runs
the normal release (version bump, image build and push, Git commit and push) and
asks the server to create the app with `POST /api/v1/apps`. Just before that
request, it checks the server and stops if the app already exists. The app is
created from the image it just pushed. Creation failures show the server's error
code. If creation fails after the release was pushed, run `ino once remote
create` again; it releases a new version and retries.

Ino checks the server immediately before it deploys, after the image and Git
release are published. A missing app stops the deployment and points to
`ino once remote create`; `create` stops if the app already exists and points
to `ino`.

Deployment supports Rust projects that version `Cargo.toml` and Zig projects
that version `build.zig.zon`. If both manifests exist, `build.zig.zon` wins.

If replacing the server itself interrupts the release client's request, Ino
confirms the result by polling the authenticated app list until the target host
reports the requested image running. This avoids reporting a successful
rollout as failed solely because the old server container was removed before
its response reached the client.
