<p align="center">
  <img src="web/public/favicon.svg" width="128" height="128" alt="Neodymium logo">
</p>

<p align="center">
  <img src="docs/neodymium-metalheart.png" width="420" alt="Neodymium">
</p>

<p align="center">
  <strong>Self-hosted, single-binary pure-Rust BitTorrent DHT crawler, multi-site meta-search indexer, and Torznab server.</strong><br>
  Fast full-text search, router-safe DHT crawling, dedicated Fresh releases, and a crisp four-theme UI.
</p>

<p align="center">
  <a href="https://github.com/kapsikkum/neodymium/actions/workflows/ci.yml"><img src="https://github.com/kapsikkum/neodymium/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
</p>

> [!WARNING]
> **Work in Progress (WIP)** — Neodymium is under active early development. Storage formats, YAML site schemas, UI themes, and APIs may change before `v1.0`.

Inspired by [Magnetissimo](https://github.com/sergiotapia/magnetissimo), Neodymium is built for a small footprint (~24 MB binary, ~17 MiB idle RSS), fast local search, declarative YAML site definitions, and Prowlarr/*arr integration.

## Screenshots

<table>
  <tr>
    <td width="50%"><a href="docs/screenshots/browse-metalheart.png"><img src="docs/screenshots/browse-metalheart.png" alt="Browse view in the Metalheart theme" width="100%"></a></td>
    <td width="50%"><a href="docs/screenshots/fresh-modern-dark.png"><img src="docs/screenshots/fresh-modern-dark.png" alt="Fresh releases feed in the Modern Dark theme" width="100%"></a></td>
  </tr>
  <tr>
    <td width="50%"><a href="docs/screenshots/dht-metalheart.png"><img src="docs/screenshots/dht-metalheart.png" alt="DHT Control Deck with two-minute traffic graph" width="100%"></a></td>
    <td width="50%"><a href="docs/screenshots/warning-modern-light.png"><img src="docs/screenshots/warning-modern-light.png" alt="Potential virus warning on a torrent detail page in Modern Light" width="100%"></a></td>
  </tr>
</table>

## Features

- **Browse & Fresh search**:
  - Full-text search with dual-tokenizer matching (`spider-man` matches `Spider.Man.2002`, `toy story 4` matches `4`, plus CJK substring search), BM25 relevance, and seeder-boosted ranking.
  - Filters for category, source, names-only, size, seeders, and age; sortable columns; keyboard navigation (`j`/`k`/`Enter`/`c`); copy and open magnet links.
  - Dedicated **Fresh** feed at `/fresh` with `1h`, `6h`, `24h`, and `7d` windows, windowed category counts ranked by activity, and subcategory drill-down.
  - Indexed DHT results are included by default in Browse, Fresh, and searches; explicit source filters still let you narrow to a single source.
  - Visible-tab auto-refresh every 60 seconds and on tab return, preserving submitted filters, page, unsent drafts, and selected row.
  - Top and bottom page controls in both Browse and Fresh.
- **Potential-virus indicators**:
  - Single-pass filename and manifest heuristics flag risky torrents without scanning file contents or making extra network/DB calls.
  - Detects executables, scripts, installers, shortcuts, and libraries inside media torrents; double extensions like `Movie.mkv.exe`; hidden Unicode direction controls; macro-enabled Office documents; and suspicious codec/password lure files.
  - Red pixel-skull marker appears in listing tables with a `Potential virus` tooltip; torrent detail pages show the flagged files and reasons, and admins can edit metadata from the top-right dossier actions.
- **DHT Control Deck**:
  - Pure-Rust BEP 3/5/9/10/27/33/43/51 crawler (off by default) with read-only `ro: 1` mode, single global UDP token bucket, backpressure, bogon/RFC1918 peer filtering, SHA-1 verified metadata, CSAM/custom keyword blocking, and rolling 2-minute router conntrack telemetry.
  - Power toggle, Off/Gentle/Normal/Max/Custom presets with remembered selection across disable and re-enable, router threshold gauge, detailed statistics, and a Y2K-style 2-minute bandwidth/packets graph backed by recent crawler samples.
  - Stale-on-view refresh, on-demand swarm/metadata refresh, and a searchable latest-discoveries table.
- **Dynamic YAML site definitions (`sites/*.yaml`)**:
  - Ships with **16 built-in providers**: The Pirate Bay, YTS, EZTV, Nyaa.si, Sukebei, TorrentDownloads, AudioBookBay, OxTorrent, BTDigg, AnimeTosho, ACG.RIP, DMHY, Knaben, LimeTorrents, LinuxTracker, and Torrents CSV.
  - Supports `json`, `rss`, and `html` responses, including paced/capped detail-page follow and HTML highlight-safe text extraction.
  - Add, edit, hot-reload, enable/disable, and dry-run test definitions from the Admin UI without recompiling.
  - Per-site pacing, optional proxy/FlareSolverr routing, zero retries, SSRF IP filtering, and on-demand-only remote search.
- **100% pure-Rust storage & search (`fjall` v3 + `tantivy`)**:
  - `fjall` v3 LSM-tree database with LZ4 compression and key-value separation for multi-file manifests.
  - Skinny `tantivy` index with word + 3-gram tokenizers, fast fields for categories/sources, and crash-safe outbox commits.
  - Independent disk paths (`DB_DIR`, `INDEX_DIR`, `SITES_DIR`, `BACKUP_DIR`) plus online and CLI `.ndbak.gz` backup, restore, and standalone index rebuild.
- **APIs**:
  - Full Newznab/Torznab XML at `GET /api` and `/api/torznab` for Prowlarr, Sonarr, Radarr, Lidarr, Readarr/Chaptarr/Bookshelf, Listenarr, and LazyLibrarian.
  - Magnetissimo-compatible JSON API at `GET /api/latest` and `GET /api/search/{term}`.
- **Private-by-default security**:
  - `#![forbid(unsafe_code)]`, first-run `/setup` wizard or env bootstrap, Argon2id password hashing, hashed `HttpOnly` sessions, CSRF tokens, login rate limiting, scoped API keys (`torznab`, `json_read`, `admin`), and strict CSP.
- **Embedded Svelte 5 UI**:
  - Four themes: `metalheart` *(default)* and `aluminum` as Y2K `fiBlack3D`/`AcidTech` brushed-steel trackers, plus flat `modern-dark` and `modern-light` sidebars.
  - Matches the brand mark in the favicon, read-friendly type sizing, crisp retro text rendering, and responsive layouts for desktop and mobile.

## Quickstart (Docker Compose)

```sh
docker compose up -d --build
```

Open `http://localhost:4000` to create the initial admin account and copy your generated Prowlarr API key (or set `NEODYMIUM_ADMIN_USER` and `NEODYMIUM_ADMIN_PASSWORD` before first boot).

See [compose.yaml](compose.yaml) for split-disk mounts (`DB_DIR`, `INDEX_DIR`, `SITES_DIR`, `BACKUP_DIR`), `gluetun` VPN routing, and `flaresolverr` sidecar setup.

## Installation Packages

GitHub Releases publish `x86_64` and `aarch64` builds for:

| Format | Target | Install |
| --- | --- | --- |
| `.deb` | Debian, Ubuntu | `sudo apt install ./neodymium_*_amd64.deb` |
| `.rpm` | Fedora, RHEL, Alma, Rocky, openSUSE | `sudo dnf install ./neodymium-*.rpm` or `sudo zypper install ./neodymium-*.rpm` |
| `.pkg.tar.zst` | Arch Linux | `sudo pacman -U ./neodymium-*.pkg.tar.zst` |
| `.tar.gz` | Generic glibc Linux | Extract and place `neodymium` on your `PATH` |
| Docker image | Multi-arch | `docker pull ghcr.io/kapsikkum/neodymium:latest` |

Distro packages install `/usr/bin/neodymium`, a hardened `neodymium.service` systemd unit, and `/etc/neodymium/neodymium.env` for optional configuration. The service uses a dynamic unprivileged user with persistent state in `/var/lib/neodymium`; enable it with:

```sh
sudo systemctl enable --now neodymium
```

Set initial admin credentials or other options in `/etc/neodymium/neodymium.env` before enabling if needed.

## Nix / NixOS

The repository is also a Nix flake providing a binary package, overlay, and NixOS module. Run from source:

```sh
nix run github:kapsikkum/neodymium
```

Add the flake to a NixOS configuration:

```nix
inputs.neodymium.url = "github:kapsikkum/neodymium";

# In your nixosSystem modules:
{
  imports = [ inputs.neodymium.nixosModules.default ];
  services.neodymium = {
    enable = true;
    port = 4000;
    openFirewall = true;
    # environmentFile = "/run/secrets/neodymium.env";
  };
}
```

The module manages a dedicated `neodymium` user/group, data directory (default `/var/lib/neodymium`), and hardened systemd service. It accepts `bindAddress`, `port`, `dhtBindAddress`, `dhtPort`, `dataDir`, `environmentFile`, and extra `environment` variables.

## Building from Source

With Nix (`flake.nix`):

```sh
nix develop -c pnpm --dir web install --frozen-lockfile
nix develop -c pnpm --dir web build
nix develop -c cargo build --release
```

Binary output: `target/release/neodymium`.

Or build the packaged binary directly with Nix:

```sh
nix build .#default
```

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
