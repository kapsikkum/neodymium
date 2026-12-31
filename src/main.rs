#![forbid(unsafe_code)]

use std::fs::File;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use chrono::Utc;
use neodymium::auth::{self, LoginRateLimiter};
use neodymium::backup::{self, BackupMode};
use neodymium::config::Config;
use neodymium::db::Store;
use neodymium::dht::DhtRunner;
use neodymium::search::SearchCoordinator;
use neodymium::sites::{SiteHttpClient, SitePacer, SiteRegistry};
use neodymium::torrents;
use neodymium::web::{self, AppState};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

const VERSION: &str = env!("CARGO_PKG_VERSION");

enum CliCommand {
    Serve,
    Backup {
        out: Option<PathBuf>,
        config_only: bool,
    },
    Restore {
        path: PathBuf,
    },
    Reindex,
    Healthcheck,
    Help,
    Version,
}

fn main() -> anyhow::Result<()> {
    let cmd = match parse_args(std::env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("error: {err}\n");
            print_usage();
            std::process::exit(2);
        }
    };

    match cmd {
        CliCommand::Help => {
            print_usage();
            Ok(())
        }
        CliCommand::Version => {
            println!("neodymium {VERSION}");
            Ok(())
        }
        CliCommand::Backup { out, config_only } => run_backup(out, config_only),
        CliCommand::Restore { path } => run_restore(path),
        CliCommand::Reindex => run_reindex(),
        CliCommand::Healthcheck => run_healthcheck(),
        CliCommand::Serve => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("build Tokio runtime")?;
            rt.block_on(run_serve())
        }
    }
}

fn parse_args<I>(args: I) -> anyhow::Result<CliCommand>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(CliCommand::Serve);
    };

    match first.as_str() {
        "serve" => {
            if let Some(extra) = iter.next() {
                bail!("unexpected argument to `serve`: {extra}");
            }
            Ok(CliCommand::Serve)
        }
        "backup" => parse_backup_args(iter),
        "restore" => parse_restore_args(iter),
        "reindex" => {
            if let Some(extra) = iter.next() {
                bail!("unexpected argument to `reindex`: {extra}");
            }
            Ok(CliCommand::Reindex)
        }
        "healthcheck" => {
            if let Some(extra) = iter.next() {
                bail!("unexpected argument to `healthcheck`: {extra}");
            }
            Ok(CliCommand::Healthcheck)
        }
        "-h" | "--help" | "help" => Ok(CliCommand::Help),
        "-V" | "--version" => Ok(CliCommand::Version),
        other => bail!("unknown command or option: {other}"),
    }
}

fn parse_backup_args<I>(mut iter: I) -> anyhow::Result<CliCommand>
where
    I: Iterator<Item = String>,
{
    let mut out: Option<PathBuf> = None;
    let mut config_only = false;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--config-only" => config_only = true,
            "--out" => {
                let path = iter
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--out requires a file path"))?;
                out = Some(PathBuf::from(path));
            }
            _ if arg.starts_with("--out=") => {
                let path = &arg["--out=".len()..];
                if path.is_empty() {
                    bail!("--out requires a non-empty file path");
                }
                out = Some(PathBuf::from(path));
            }
            "-h" | "--help" => return Ok(CliCommand::Help),
            other => bail!("unknown option for `backup`: {other}"),
        }
    }

    Ok(CliCommand::Backup { out, config_only })
}

fn parse_restore_args<I>(mut iter: I) -> anyhow::Result<CliCommand>
where
    I: Iterator<Item = String>,
{
    let mut path: Option<PathBuf> = None;
    for arg in iter.by_ref() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            _ if arg.starts_with('-') => bail!("unknown option for `restore`: {arg}"),
            _ => {
                if path.is_some() {
                    bail!("unexpected extra argument for `restore`: {arg}");
                }
                path = Some(PathBuf::from(arg));
            }
        }
    }
    let path = path.ok_or_else(|| anyhow::anyhow!("`restore` requires a <path> argument"))?;
    Ok(CliCommand::Restore { path })
}

fn print_usage() {
    println!(
        "neodymium {VERSION} — self-hosted torrent indexer & Torznab server

USAGE:
    neodymium [COMMAND]

COMMANDS:
    serve                                  Run HTTP server, search coordinator & DHT runner (default)
    backup [--out <path>] [--config-only]  Export compressed .ndbak.gz backup
    restore <path>                         Restore .ndbak.gz backup and rebuild Tantivy index
    reindex                                Rebuild Tantivy search index from Fjall database
    healthcheck                            Probe local HTTP /healthz endpoint
    help, -h, --help                       Print this help message
    -V, --version                          Print version information"
    );
}

fn open_configured_store() -> anyhow::Result<(Config, Store)> {
    let cfg = Config::from_env().context("load configuration")?;
    let store = Store::open(&cfg.db_dir, &cfg.index_dir).with_context(|| {
        format!(
            "open store at {} and index at {}",
            cfg.db_dir.display(),
            cfg.index_dir.display()
        )
    })?;
    Ok((cfg, store))
}

fn run_backup(out: Option<PathBuf>, config_only: bool) -> anyhow::Result<()> {
    let (cfg, store) = open_configured_store()?;
    let (mode, mode_label) = if config_only {
        (BackupMode::ConfigOnly, "config")
    } else {
        (BackupMode::Full, "full")
    };

    let out_path = match out {
        Some(path) => path,
        None => {
            let ts = Utc::now().format("%Y%m%d-%H%M%S");
            cfg.backup_dir
                .join(format!("neodymium-{mode_label}-{ts}.ndbak.gz"))
        }
    };

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create backup directory {}", parent.display()))?;
        }
    }

    let file = File::create(&out_path)
        .with_context(|| format!("create backup file {}", out_path.display()))?;
    let stats = backup::export_backup(&store, mode, file)
        .with_context(|| format!("export backup to {}", out_path.display()))?;

    println!(
        "Backup written to {} (mode={mode_label}, app_settings={}, dht_settings={}, dht_nodes={}, sources={}, users={}, api_keys={}, torrents={})",
        out_path.display(),
        stats.app_settings,
        stats.dht_settings,
        stats.dht_nodes,
        stats.sources,
        stats.users,
        stats.api_keys,
        stats.torrents
    );
    Ok(())
}

fn run_restore(path: PathBuf) -> anyhow::Result<()> {
    let (_cfg, store) = open_configured_store()?;
    let file =
        File::open(&path).with_context(|| format!("open backup archive {}", path.display()))?;
    let stats = backup::import_backup(&store, file)
        .with_context(|| format!("import backup archive {}", path.display()))?;

    println!(
        "Restore complete from {} (mode={:?}, app_settings={}, dht_settings={}, dht_nodes={}, sources={}, users={}, api_keys={}, torrents={}, reindexed={})",
        path.display(),
        stats.mode,
        stats.app_settings,
        stats.dht_settings,
        stats.dht_nodes,
        stats.sources,
        stats.users,
        stats.api_keys,
        stats.torrents,
        stats.reindexed
    );
    Ok(())
}

fn run_reindex() -> anyhow::Result<()> {
    let (_cfg, store) = open_configured_store()?;
    let count = torrents::rebuild_tantivy_index(&store).context("rebuild Tantivy index")?;
    println!("Reindexed {count} torrents");
    Ok(())
}

fn run_healthcheck() -> anyhow::Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream};

    let cfg = Config::from_env().context("load configuration")?;
    let ip = match cfg.bind_addr.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    let addr = SocketAddr::new(ip, cfg.bind_addr.port());
    let timeout = Duration::from_secs(3);

    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("connect to healthcheck endpoint {addr}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .context("set healthcheck read timeout")?;
    stream
        .set_write_timeout(Some(timeout))
        .context("set healthcheck write timeout")?;

    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .context("send healthcheck request")?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .context("read healthcheck response status line")?;

    let trimmed = status_line.trim_end();
    if trimmed.starts_with("HTTP/1.1 200") || trimmed.starts_with("HTTP/1.0 200") {
        Ok(())
    } else {
        bail!("healthcheck failed at {addr}: unexpected status {trimmed:?}");
    }
}

async fn run_serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("neodymium=info,tower_http=info")),
        )
        .init();

    let cfg = Config::from_env().context("load configuration")?;
    let store = Store::open(&cfg.db_dir, &cfg.index_dir).with_context(|| {
        format!(
            "open store at {} and index at {}",
            cfg.db_dir.display(),
            cfg.index_dir.display()
        )
    })?;

    let bootstrapped =
        auth::bootstrap_admin_from_env(&store, &cfg).context("bootstrap admin from environment")?;
    if bootstrapped {
        tracing::info!("bootstrapped initial admin user from environment variables");
    } else {
        tracing::debug!("admin environment bootstrap skipped (already initialized or unset)");
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let committer = torrents::spawn_outbox_committer(
        store.clone(),
        Duration::from_secs(10),
        500,
        shutdown_rx.clone(),
    );

    let registry = SiteRegistry::open(store.clone(), cfg.sites_dir.clone())
        .with_context(|| format!("open site registry at {}", cfg.sites_dir.display()))?;
    let http_client = SiteHttpClient::new();
    let pacer = SitePacer::new();
    let search = Arc::new(SearchCoordinator::new(
        store.clone(),
        registry.clone(),
        http_client.clone(),
        pacer.clone(),
    ));
    let dht = Arc::new(
        DhtRunner::start(
            store.clone(),
            committer.clone(),
            cfg.dht_bind_ip,
            cfg.dht_port,
        )
        .await,
    );
    let rate_limiter = LoginRateLimiter::new();

    let state = AppState::new(
        cfg.clone(),
        store.clone(),
        registry,
        search,
        dht.clone(),
        rate_limiter,
        http_client,
        pacer,
    );
    let app = web::build_router(state);

    let listener = tokio::net::TcpListener::bind(cfg.bind_addr)
        .await
        .with_context(|| format!("bind HTTP listener on {}", cfg.bind_addr))?;

    let doc_count = store
        .check_index_health()
        .context("verify Tantivy index health")?;
    tracing::info!(
        version = VERSION,
        bind_addr = %cfg.bind_addr,
        db_dir = %cfg.db_dir.display(),
        index_dir = %cfg.index_dir.display(),
        sites_dir = %cfg.sites_dir.display(),
        backup_dir = %cfg.backup_dir.display(),
        doc_count,
        "Neodymium listening"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("HTTP server error")?;

    tracing::info!("shutting down DHT runner and flushing outbox");
    dht.shutdown().await;
    let _ = shutdown_tx.send(true);
    committer.wait_stopped().await;
    tracing::info!("Neodymium stopped cleanly");

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %err, "failed to install Ctrl+C signal handler");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to install SIGTERM signal handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => tracing::info!("received SIGINT"),
        () = terminate => tracing::info!("received SIGTERM"),
    }
}
