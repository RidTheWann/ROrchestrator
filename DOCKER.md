# ROrchestrator in Docker

Compose builds the Rust gateway from this checkout. The runtime image contains
the gateway and embedded dashboard. It runs as UID and GID 1000. Headroom runs
as a separate service. Neither Node nor npm is needed for the gateway.

## First start

Install Docker with Compose 2.24 or newer. From the repository root, run this
in Bash. Enter a unique password when prompted. You can also set
`INITIAL_PASSWORD` in a private `.env` file in this directory.

```bash
(
  IFS= read -r -s -p 'Initial dashboard password: ' INITIAL_PASSWORD || exit 1
  printf '\n'
  export INITIAL_PASSWORD
  docker compose up -d --build
)
```

Open [the dashboard](http://127.0.0.1:20128/dashboard). Set the dashboard
password in Settings. A saved password takes precedence on later starts.
Compose requires a nonempty initial password on every invocation. Keep it
in the environment when using the commands below. Users who can inspect
containers can read environment variables.

The process binds to all interfaces **inside the container**. Compose publishes
the gateway on the host loopback interface only. Keep the API key requirement
enabled for clients. Operations restricted to local connections may require
the native executable on the host because Docker forwards traffic from a
bridge address.

## Existing data

The named volume `rorchestrator-data` is mounted at `/app/data`. To reuse an existing
9Router Docker volume, set `RORCHESTRATOR_VOLUME=9router-data`. Stop existing
writers and back up the volume before switching. Confirm that UID 1000 can
read and write it. Do not start two instances on the same database.

```bash
docker compose logs --tail 100 rorchestrator
docker compose stop
docker compose up -d --build
```

For a standalone image build, run `docker build -t rorchestrator:local .`.
When running it directly, supply your own `INITIAL_PASSWORD`, publish
`127.0.0.1:20128:20128`, and mount persistent storage at `/app/data`.
The minimal image omits host CLI tools, desktop features and optional
helper executables: `ffmpeg` (needed for [transcription with Codex](docs/CODEX_STT.md)
and Gemini live models), `Xvfb` (for headed Linux browser sign-ins), and Node.js
(only needed when opting into the 9Router JS sidecar with `RO_JS_BRIDGE=1`;
native Rust with BoringSSL TLS fingerprinting is the default). See [coverage](crates/README.md)
for provider details.

## Networks with a private certificate authority

If Docker's builder cannot verify the crates.io certificate through your
network, supply a trusted PEM bundle that includes the network's root
certificate. BuildKit mounts it only for the Cargo build step.

```bash
docker build --secret id=cargo_ca,src=/etc/ssl/certs/ca-certificates.crt -t rorchestrator:local .
docker compose up -d --no-build
```
