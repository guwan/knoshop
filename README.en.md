# knoshop

[![CI](https://github.com/guwan/knoshop/actions/workflows/ci.yml/badge.svg)](https://github.com/guwan/knoshop/actions/workflows/ci.yml)
[中文](README.md)

> **Website · Live Demo**: <https://guwan.github.io/knoshop-web/>
>
> Open the website to try the full console in your browser (simulated data only — no installation, no sign-in). To manage real servers, follow the [one-command install](#quick-start-one-command-install) below.

A self-hosted server software installer — the **executor daemon** (one of four repositories).

One command installs itself (systemd service, listening on port 8899); the Web console handles first-time initialization. From the console you can one-click install service packs (standard = nginx + node + npm + java + git), on the local machine or over SSH (no agent required). You can also configure and deploy your own applications: Java/Spring Boot backend jars or Node.js frontend static sites.

> Companion repositories: `knoshop-web` (console UI, source of the website and live demo), `knoshop-server` (version catalog), `knoshop-server-web` (catalog admin UI).
>
> The live demo shares the same console pages as this daemon and only swaps the data layer for a front-end Mock API. Demo jobs, component states and deployments never touch the local machine and issue no real `/api` requests.

## Quick start: one-command install

Run as root on a Linux host (systemd, curl and openssl are required):

```bash
curl -fsSL https://raw.githubusercontent.com/guwan/knoshop/main/scripts/bootstrap/install.sh | sudo bash
```

> Note: the installer requires root, so pipe into `sudo bash`. Do not add `-E` (`sudo -E` is ignored with a warning under many Ubuntu configurations, and the script does not need your environment). To pass variables such as `KSHOP_VERSION`, download the script first and run it explicitly:
>
> ```bash
> curl -fsSL https://raw.githubusercontent.com/guwan/knoshop/main/scripts/bootstrap/install.sh -o /tmp/knoshop-install.sh
> sudo env KSHOP_VERSION=0.1.18 bash /tmp/knoshop-install.sh
> ```

The installer will: detect the architecture → download the matching binary from GitHub Releases → verify its SHA-256 → create the `knoshop` system user and directories → write a systemd unit → start the service → print the access URL and a one-time initialization token.

Open `http://<server-ip>:8899` and initialize the admin account with the printed token (stored at `/var/lib/knoshop/first-run.token`, mode 0600, removed after initialization).

Installer options:

```bash
# Pin a version / change the port
KSHOP_VERSION=0.1.18 bash install.sh --port 8899
# Print actions without changing the system
bash install.sh --dry-run
# Remove the service (data directory is kept)
bash install.sh --uninstall
```

## Features

- **Self-install**: bootstrap script + systemd, with `KSHOP_VERSION`, `--port`, `--uninstall`, `--dry-run`
- **Service packs**: pick a pack in the Web console → resolve versions via the catalog → download SHA-256-verified scripts → execute locally or over SSH → live logs via SSE
- **Application deployment** (a port of `doc/deploy.sh`):
  - backend (Java/Spring Boot): git clone/pull → Gradle/Maven build → stop old process → `nohup java -jar` → startup probe via log; external `application-secret.yml` merged through `SPRING_CONFIG_IMPORT`
  - frontend (Node.js): pnpm/npm/yarn install → build → publish `dist` to the Nginx root
  - `GET/POST /api/deploy/apps`, `POST /api/deploy/apps/{id}/actions` (deploy/start/stop/restart; frontend only supports deploy), `GET /api/deploy/apps/{id}/status`
- **Remote monitoring & alerts**: agentless SSH probes check remote reachability plus CPU / memory / disk usage; a background loop watches server outages, SSL certificate expiry (escalated to `critical` within 7 days), and resource thresholds, with cooldown-based deduplication and recovery history.
- **Component config catalog**: the catalog serves full component schemas and defaults per OS (multiple Ubuntu / Debian / RHEL / CentOS versions) via `GET /api/v1/components/{key}/config`. The executor prefers catalog entries when online and validates saved configs against them; if the catalog is unreachable or has no entry for the OS it falls back to built-in defaults (offline behavior). The console labels the schema source as "catalog / built-in".
- **Notification channels**: generic Webhook (raw JSON / WeCom / DingTalk / Feishu / Slack / Discord / Telegram / ntfy / Pushover), signed DingTalk bots, SMTP email (none / STARTTLS / implicit TLS), and SMS (Twilio or a custom JSON gateway). Secrets are write-only: `GET /api/settings` returns configuration flags only.
- **Security**: argon2id passwords, HttpOnly cookies + CSRF, encrypted SSH credentials at rest, SSH host key verification (changed keys rejected), pinned script refs + SHA-256

Notification and monitoring endpoints: `PATCH /api/settings` (`notify*` / `monitor*` fields), `POST /api/settings/notify/test`, `GET /api/monitor/status`, `POST /api/monitor/check`, `GET /api/monitor/alerts`, `GET /api/monitor/history`.

## Tech stack

Rust (tokio + axum + rusqlite + russh) + SQLite (WAL). This repository contains:

- `contracts/ts/index.ts` — shared DTO and error-code contract (single source of truth; web repos inline their subsets)
- `scripts/bootstrap/install.sh` — one-command self-installer
- `scripts/packs/` — service pack scripts (fetched and verified by `repo/ref/path/sha256` from the catalog)
- `scripts/deploy/app.sh` — application deployment script (embedded in the binary)

## Build and run locally

```bash
cargo build --release
# binary: target/release/knoshop(.exe)

KSHOP_DATA_DIR=./.data cargo run -- serve --dev --port 8899
```

| Command | Description |
|---|---|
| `knoshop serve [--config <yaml>] [--port <n>] [--host <addr>] [--dev]` | Start the Web console |
| `knoshop install --pack standard [--server local]` | Trigger an install job from the CLI |
| `knoshop doctor` | Environment check (root, systemd, directories, catalog connectivity) |
| `knoshop reset-password` | Interactively reset the admin password |
| `knoshop version` | Print version |

On first start a default `config.yaml` is written (`catalog.baseUrl`, `scripts.ref`, ...); restart after editing.

## CI / releases

- `.github/workflows/ci.yml`: on PRs and pushes to main, runs `cargo fmt --check`, `cargo clippy`, `cargo build --release`, `cargo test`
- `.github/workflows/release.yml`: on `knoshop-v*` tags, builds `linux-x64` / `linux-arm64` packages on native runners, generates `sha256sums.txt`, and publishes them as GitHub Release assets (the artifacts consumed by the one-command installer)

Release tag format: `knoshop-v0.1.18` (corresponds to `KSHOP_VERSION=0.1.18` in `scripts/bootstrap/install.sh`). Each archive contains the backend binary and Web console assets (`assets/web/`).

## Configuration (YAML)

```yaml
server:
  host: 0.0.0.0
  port: 8899
catalog:
  baseUrl: "http://localhost:8081"
  apiKey: "${KSHOP_CATALOG_KEY}"
  timeoutMs: 5000
  cacheTtlSeconds: 300
  offlineFallback: true
scripts:
  baseUrl: "https://raw.githubusercontent.com/guwan/knoshop"
  ref: "v0.4.2"
  verifySha256: true
storage:
  dataDir: "/var/lib/knoshop"
security:
  sessionTtlHours: 12
  loginRateLimit: "10/5m"
```

## Security

- argon2id passwords; HttpOnly + SameSite=Strict session cookies with double-submit CSRF
- SSH credentials encrypted with AES-256-GCM; master key at `dataDir/master.key` (0600) or `KSHOP_MASTER_KEY`
- SSH host key SHA-256 fingerprint is verified; changes are rejected with `KSH-3202`
- Scripts are pinned to a fixed ref + SHA-256; checksum failures abort the job
- App names are restricted to `[A-Za-z0-9._-]` (used for process matching and file names, preventing injection)

## License

Apache-2.0
