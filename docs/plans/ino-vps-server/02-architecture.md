# Architecture: ino VPS server

## Fit

- Add an `ino once serve` mode to the existing binary. It runs on the VPS and exposes a versioned HTTP API; the existing local CLI remains unchanged by default.
- Add an HTTP adapter around the existing Once operations in `src/commands/once/operations.rs`. Both HTTP requests and local CLI commands continue to use the same `Namespace`, `DockerEngine`, settings validation, health check, and rollback behavior.
- The server talks to the local Docker Engine on the VPS. It does not expose the Docker socket or Docker API to remote clients.
- Add a small server module and an HTTP framework on Tokio. Keep request/response conversion and authentication at the HTTP boundary; keep Once-specific behavior in the existing Once layer.
- The release/image-build path gets an opt-in server target. The normal release flow and its registry push remain unchanged when that option is absent.

## Endpoints

All control routes are under `/api/v1`, use JSON request/response bodies, and require bearer-token authentication.

- `GET /api/v1/apps` — list Once-compatible apps and their running state.
- `POST /api/v1/apps` — deploy an app from an image already available to the VPS Docker Engine, with Once app settings.
- `POST /api/v1/apps/{host}/start` — start an app.
- `POST /api/v1/apps/{host}/stop` — stop an app.
- `PATCH /api/v1/apps/{host}` — update an app's image and/or settings, preserving omitted settings.
- `DELETE /api/v1/apps/{host}?remove_data=false` — remove an app; retain its data unless explicitly requested otherwise.
- `POST /api/v1/apps/{host}/exec` — run a non-interactive command and return its exit status and captured output as JSON. Interactive TTY sessions are not supported over this API.
- `POST /api/v1/images` — upload a Docker image archive built by the client; stream it into the VPS Docker Engine and return the loaded image references. This artifact-transfer route uses a binary request body rather than JSON.

The initial API does not include namespace teardown, backup/restore, key management, or background-service administration. Those remain available through the local `ino once` CLI and can be added as explicit API capabilities later.

## Data

- No new database or persistent server-side application store. Once-compatible Docker containers, labels, volumes, networks, and proxy state remain canonical, as they are for the current CLI.
- The server restores the selected Once namespace from Docker Engine state at startup and refreshes it after mutations. Mutating operations are serialized within the server so concurrent HTTP requests cannot race the in-memory namespace.
- Uploaded image archives are streamed into the Docker Engine; the server does not retain a second copy after import. Image data and deployment state live in Docker as they do for local Once operations.
- The bearer token is configuration, not application data; it is supplied to the server process and must not be written into app labels or returned in responses.

## Flow

1. On the VPS, the operator starts `ino once serve`. The server validates its token configuration, connects to the local Docker Engine, restores the configured Once namespace, then begins accepting HTTP requests.
2. A remote client builds an image. With the opt-in VPS target, the existing build/release flow exports the built image as an archive and streams it to `POST /api/v1/images` with bearer authentication.
3. The server authenticates the request, imports the archive through its local Docker Engine, and responds with the available image reference(s).
4. The client or another tool calls `POST /api/v1/apps` with that image reference and JSON settings. The HTTP adapter validates the payload and invokes the existing Once deploy operation; Once sets up the proxy/network, creates the app and volume, waits for `/up`, and rolls back newly created resources on failure.
5. Later list, update, start, stop, remove, and exec requests follow the same authenticated adapter-to-Once-operation path. Errors are translated to stable JSON error responses and appropriate HTTP status codes.

## External

- Local Docker Engine on the VPS, accessed through the existing Bollard connection configuration. The Docker socket/API is never made remotely accessible by this feature.
- `INO_SERVER_TOKEN` — required bearer token for server mode; there is no anonymous or default credential.
- `INO_SERVER_LISTEN` — optional listen address. The proposed default is `127.0.0.1:8787`; public access should be through an HTTPS reverse proxy or SSH tunnel, not plaintext HTTP over the Internet.
- No other third-party service is required. The normal registry push in the existing release flow remains available, but direct VPS image transfer does not require the VPS to pull from a registry.
