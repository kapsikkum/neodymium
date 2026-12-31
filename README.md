# Neodymium

[![CI](https://github.com/kapsikkum/neodymium/actions/workflows/ci.yml/badge.svg)](https://github.com/kapsikkum/neodymium/actions/workflows/ci.yml)

> [!WARNING]
> **Work in Progress (WIP)** — Neodymium is under active early development. Storage formats, YAML site schemas, UI themes, and APIs may change before `v1.0`.

Self-hosted, single-binary pure-Rust BitTorrent DHT crawler, multi-site meta-search indexer, and Torznab server inspired by [Magnetissimo](https://github.com/sergiotapia/magnetissimo).

Built for small footprint (~24 MB binary, ~17 MiB idle RSS), fast full-text search, router-safe DHT crawling, declarative YAML torrent site definitions, and Prowlarr/*arr integration.

## Highlights

- **100% Pure-Rust Storage & Search (`fjall` v3 + `tantivy`)**:
  - `fjall` v3 LSM-tree (`DB_DIR`) is the single source of truth with LZ4 compression and key-value separation on `torrents` so multi-file manifests stay in blob files.
  - Skinny `tantivy` search index (`INDEX_DIR`) with dual word + 3-gram tokenizers (`spider-man` matches `Spider.Man.2002`, `toy story 4` matches `4`, CJK substring matching, searches inside names, descriptions, and DHT file trees) and BM25 + seeder-boost ranking.
  - Crash-safe `outbox` keyspace + batched Tantivy committer; all blocking storage calls run off the Tokio async runtime via `spawn_blocking`.
  - Independent disk paths (`DB_DIR`, `INDEX_DIR`, `SITES_DIR`, `BACKUP_DIR`) plus online & CLI `.ndbak.gz` backup, restore, and standalone Tantivy `reindex`.
- **Dynamic YAML Site Definitions (`sites/*.yaml`)**:
  - Ships with 9 built-in definitions (The Pirate Bay, YTS, EZTV, Nyaa.si, Sukebei, TorrentDownloads, AudioBookBay, OxTorrent, BTDigg) supporting `json`, `rss`, and `html` (with paced/capped detail-page follow).
  - Add, edit, hot-reload, enable/disable, and live dry-run test site definitions from the Admin UI without recompiling.
  - Optional per-site `proxy` and `flaresolverr` hooks, per-site pacing, zero retries, SSRF IP filtering, and on-demand-only search (never polled on timers).
- **Router-Safe BitTorrent DHT Crawler (Off by Default)**:
  - Pure-Rust BEP 3/5/9/10/27/33/43/51 implementation (`ro: 1` read-only node — zero port forwarding needed).
  - Single global UDP token bucket, `SO_LINGER(0)` TCP resets, fetch-queue backpressure, bogon/RFC1918 peer IP blocklist, bounded bencode & SHA-1 verified BEP 9 metadata, BEP 27 private rejection, CSAM + custom admin keyword blocklist, and rolling 2-minute router conntrack telemetry.
  - View logging (`view_count`, `last_viewed_at`, `last_scraped_at`, `event_log`), stale-on-view refresh, on-demand swarm/metadata refresh, and admin editing.
- **Torznab & Magnetissimo JSON APIs**:
  - Full Newznab/Torznab XML at `GET /api` (and `/api/torznab`) for **Prowlarr** (Generic Torznab), Sonarr, Radarr, Lidarr, Readarr/Chaptarr/Bookshelf, Listenarr, and LazyLibrarian.
  - Magnetissimo-compatible JSON API at `GET /api/latest` and `GET /api/search/{term}`.
- **Private-by-Default Security**:
  - `#![forbid(unsafe_code)]`, first-run `/setup` wizard (or env bootstrap), Argon2id password hashing, hashed `HttpOnly` sessions + CSRF tokens, login rate limiting, scoped API keys (`torznab`, `json_read`, `admin`), and strict CSP (`script-src 'self'`).
- **Embedded Svelte 5 UI (4 Themes)**:
  - `metalheart` *(default)* & `aluminum`: Y2K `fiBlack3D` / `AcidTech` brushed-steel scene tracker with live source/category counts, 9-column bordered table, and live Pre/DHT wire.
  - `modern-dark` & `modern-light`: Clean flat contemporary sidebar high-density tracker.

## Quickstart (Docker Compose)

```sh
docker compose up -d --build
```

Open `http://localhost:4000` to create the initial admin account and copy your generated Prowlarr API key (or set `NEODYMIUM_ADMIN_USER` and `NEODYMIUM_ADMIN_PASSWORD` before first boot).

See [compose.yaml](compose.yaml) for split-disk mounts (`DB_DIR`, `INDEX_DIR`, `SITES_DIR`, `BACKUP_DIR`), `gluetun` VPN routing, and `flaresolverr` sidecar setup.

## Building from Source

With Nix (`flake.nix`):

```sh
nix develop -c pnpm --dir web install --frozen-lockfile
nix develop -c pnpm --dir web build
nix develop -c cargo build --release
```

Binary output: `target/release/neodymium`.

### UI development

With the backend running on port 4000, run `nix develop -c pnpm --dir web dev` in another terminal. Open the local URL it prints. The dev server proxies API requests to the backend and applies saved UI edits immediately. Rebuild the frontend and then the Rust binary to embed those edits in a release.

## CLI Commands

```text
neodymium [COMMAND]

COMMANDS:
    serve                                  Run HTTP server, search coordinator & DHT runner (default)
    backup [--out <path>] [--config-only]  Export compressed .ndbak.gz backup
    restore <path>                         Restore .ndbak.gz backup and rebuild Tantivy index
    reindex                                Rebuild Tantivy search index from Fjall database
    help, -h, --help                       Print this help message
    -V, --version                          Print version information
```

## Configuration (Environment Variables)

All variables are optional; zero setup is required to boot.

| Variable | Default | Description |
| --- | --- | --- |
| `NEODYMIUM_DATA_DIR` | `./data` | Root data directory |
| `DB_DIR` / `DATABASE_PATH` | `<NEODYMIUM_DATA_DIR>/db` | Fjall database directory (`DATABASE_PATH` takes precedence) |
| `INDEX_DIR` | `<NEODYMIUM_DATA_DIR>/index` | Tantivy full-text index directory |
| `SITES_DIR` | `<NEODYMIUM_DATA_DIR>/sites` | Custom / overridden YAML site definitions |
| `BACKUP_DIR` | `<NEODYMIUM_DATA_DIR>/backups` | Default output directory for `neodymium backup` |
| `BIND_ADDR` | `0.0.0.0:4000` | HTTP listen `ip:port` (overrides `PORT`) |
| `PORT` | `4000` | HTTP listen port when `BIND_ADDR` is unset |
| `DHT_PORT` | `0` | Local UDP port for DHT (`0` = ephemeral) |
| `DHT_BIND_IP` | `0.0.0.0` | Local bind IP for DHT UDP socket |
| `NEODYMIUM_ADMIN_USER` | *(unset)* | Optional initial admin username (used only when no users exist) |
| `NEODYMIUM_ADMIN_PASSWORD` | *(unset)* | Optional initial admin password |
| `RUST_LOG` | `neodymium=info,tower_http=info` | `tracing` log filter |

## Prowlarr / *arr Integration

Add a **Generic Torznab** indexer in Prowlarr (or Torznab in Sonarr/Radarr/Lidarr/Readarr):
- **URL**: `http://<host>:4000`
- **API Path**: `/api`
- **API Key**: Copy the key shown during `/setup` or create a `torznab`-scoped key in **Admin -> API Keys**.

## License

[MIT](LICENSE)
