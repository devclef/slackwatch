# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

SlackWatch is a Kubernetes tool that monitors container image versions and automates updates via GitOps. It watches pods annotated with `slackwatch.enable: true`, compares their image tags against container registries using semver, sends ntfy notifications when updates are available, and can automatically commit new image tags to a GitOps repository.

## Architecture

**Dual-component application** — a Rust backend and a React frontend, deployed as a single binary serving embedded static files.

```
┌─────────────────────────────────────────────────────────────┐
│                        Docker Container                      │
│  ┌───────────────────────────────────────────────────────┐  │
│  │  Rust Backend (warp + tokio) — port 8080             │  │
│  │  ┌──────────┐ ┌──────────┐ ┌──────────┐ ┌─────────┐ │  │
│  │  │  API     │ │ Scheduler│ │ Services │ │  GitOps │ │  │
│  │  │ (warp)   │ │ (cron)   │ │(workloads)│ │ (git2)  │ │  │
│  │  └────┬─────┘ └────┬─────┘ └────┬─────┘ └────┬────┘ │  │
│  │       └────────────┴────────────┴────────────┘      │  │
│  │                          │                           │  │
│  │  ┌───────────────────────┴───────────────────────┐  │  │
│  │  │           Core Modules                        │  │  │
│  │  │  kubernetes (kube crate)                      │  │  │
│  │  │  repocheck (oci_distribution for registry)    │  │  │
│  │  │  notifications (ntfy)                         │  │  │
│  │  │  database (rusqlite, local SQLite)            │  │  │
│  │  │  models (Workload, UpdateStatus)              │  │  │
│  │  │  config (config crate: TOML/env vars)         │  │  │
│  │  └───────────────────────────────────────────────┘  │  │
│  └───────────────────────────────────────────────────────┘  │
│  ┌───────────────────────────────────────────────────────┐  │
│  │  Frontend (Vite + React) — static files served by    │  │
│  │  Rust backend from frontend/dist/                     │  │
│  └───────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────┘
```

### Key modules (`src/`)

| Module | Purpose |
|--------|---------|
| `main.rs` | Entry point — initializes settings, creates SQLite DB, spawns the scheduler and the polling-override poller, starts API server |
| `api.rs` | REST API routes (warp filters) — workloads CRUD, settings, schedule info, polling overrides (`/api/poll-overrides`) |
| `config.rs` | Settings loading from TOML file, YAML file, or `SLACKWATCH_*` env vars |
| `kubernetes/client.rs` | Lists pods via kube crate, extracts workloads from pod annotations |
| `repocheck/mod.rs` | Fetches image tags from OCI registries via oci_distribution |
| `services/workloads.rs` | Core logic: tag parsing, semver comparison, include/exclude regex filtering |
| `services/auto_upgrade.rs` | Auto-upgrade policies (`slackwatch.autoupgrade`), target selection, applying via GitOps |
| `services/scheduler.rs` | Cron-based scheduler (cron crate) that periodically refreshes all workloads |
| `services/refresh.rs` | Single-flight background runner and progress status for full scans |
| `services/digest.rs` | Same-tag rebuild check (`slackwatch.digest`): registry digest lookup, change evaluation, digest upgrade target |
| `services/poll_override.rs` | Per-workload polling overrides set from the UI: validation, expiry, due polls, and the poller loop (`run_poll_overrides`) |
| `gitops/mod.rs` | Clones GitOps repo, edits YAML manifests (Deployment/StatefulSet), commits and pushes |
| `notifications/ntfy.rs` | Sends notifications via ntfy (update available + commit confirmation) |
| `database/client.rs` | SQLite persistence via rusqlite — stores scan history |
| `models/mod.rs` | Domain types: `Workload`, `UpdateStatus`, digest types, `PollOverride` |

### Workload discovery

Workloads are discovered from Kubernetes pods. A pod is watched if it has the annotation `slackwatch.enable: true`. Additional annotations control behavior:
- `slackwatch.include` — comma-separated regex patterns for including specific tags
- `slackwatch.exclude` — comma-separated regex patterns for excluding tags
- `slackwatch.repo` — name matching a `[[gitops]]` config entry for auto-upgrade
- `slackwatch.directory` — subdirectory in the GitOps repo to search
- `slackwatch.autoupgrade` — auto-upgrade policy: `patch`, `minor`, `major`, or `none` (default). Logic in `services/auto_upgrade.rs`; attempts are recorded in the `auto_upgrades` table so a tag is committed once per workload. Global kill switch: `system.auto_upgrade_enabled`
- `slackwatch.digest` — same-tag rebuild check: `notify` (default), `upgrade` (also commit a `repo:tag@sha256:…` pin through GitOps), or `off`. Logic in `services/digest.rs`; observations are stored in the `digest_observations` table. Global switch: `system.digest_check_enabled`; `upgrade` commits also obey `system.auto_upgrade_enabled`

### Configuration

Settings are loaded via the `config` crate with this priority (highest first):
1. `SLACKWATCH_*` environment variables
2. File specified by `SLACKWATCH_CONFIG` env var (TOML)
3. `.env.yaml` file
4. `/app/config/config` file

See `docs/configuration.md` for full config reference.

## Build Commands

### Backend (Rust)
```bash
# Build
cargo build

# Run (development)
cargo run

# Run tests
cargo test

# Run a specific test
cargo test test_settings_load_success

# Clippy linting
cargo clippy --all-features

# Format
cargo fmt
```

### Frontend (React + Vite + TypeScript)
```bash
cd frontend

# Install dependencies
npm install

# Development server (hot reload, proxies API to backend)
npm run dev

# Build for production
npm run build

# Preview production build
npm run preview
```

### Docker
```bash
# Build full image (multi-stage: frontend + backend)
docker build -t slackwatch .

# Run
docker run -p 8080:8080 slackwatch
```

### Documentation
```bash
# Build mdBook docs (requires mdbook)
mdbook build
```

## Development Notes

- The scheduler runs on a cron schedule (default: every 2 hours between 9am-10pm). Set `system.run_at_startup = true` to trigger a refresh on startup.
- The frontend dev server (`npm run dev`) proxies `/api` requests to the backend on port 8080.
- The backend serves the React SPA from `frontend/dist/` — production builds require `npm run build` first.
- GitOps operations clone repos to `/tmp/repos/<name>`, edit YAML files matching Deployment/StatefulSet specs, then commit and push to `refs/heads/main`.
- Image tag fetching uses OCI distribution protocol with pagination support. The page budget is configurable via `system.registry_max_pages` (default 500 ≈ 500k tags at GHCR's 1000/page cap); when it runs out the scan is flagged *Scan Exhausted* but still reports the best update found in the collected tags.
- A full scan fetches each repository's tag list once, even when several workloads use the same image (`TagCache` in `services/workloads.rs`).
- Registry rate limits (429) are handled by an adaptive per-registry delay in `repocheck/mod.rs` (`Pace`): it doubles on each 429 (250ms up to 8s), decays 10% per successful page, and is shared by all images on the same registry. An image is given up on only after 7 consecutive 429s on one page.
- The database stores full scan history (not just latest), enabling trend tracking across scans.
- A workload can be polled more often than `system.schedule` with a polling override set from its card in the UI (spec 03). Overrides live in the `poll_overrides` table and expire after 12 hours by default. The poller (`run_poll_overrides`) runs beside the scheduler, checks every 15 s, polls one workload at a time with the Refresh scan, never during a full scan, and only notifies updates that are new since the last stored scan. Global switch: `system.poll_overrides_enabled`. See `docs/workload_polling.md`.
