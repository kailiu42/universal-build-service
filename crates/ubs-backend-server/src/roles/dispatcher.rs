//! Worker gateway and job dispatch entry point (RFC-0001 §8; UBS-20).

use std::{
    io::{self, Write as _},
    net,
    num::NonZeroU32,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::Deserialize;
use sqlx::Connection as _;
use tokio::net::TcpListener;
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use ubs_config::{
    ComponentConfig, FileSource, LoadOptions, Validate, ValidationIssues,
    components::DispatcherConfig, load, sections::DatabaseConfig,
};
use ubs_db::pool::{Db, DbOptions};
use ubs_db::redis::{DaemonKind, Redis, RedisConnection, RedisOptions};
use ubs_dispatcher::{Gateway, pesign_preflight, server::WorkerServer};
use ubs_model::types::ProjectName;
use ubs_source::placement::PgShardCatalog;
use ubs_storage_client::{ServiceToken, ShardRouter, StorageClient};
use ubs_telemetry::{Health, LogFormat, LogOptions, MetricsHandle, Readiness, init_logging};

use super::{Component, heartbeat, serve_management};

const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const POSTGRES_CHECK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(clap::Args)]
pub struct Args {
    /// Load this YAML file instead of /etc/ubs/dispatcher.yaml.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Check the project's own pesign key and certificate, print JSON, and exit.
    #[arg(long, value_name = "PROJECT")]
    pesign_preflight: Option<ProjectName>,
}

// Do not deserialize unrelated settings: loading the daemon's config would read
// the worker capability signing private key and other runtime secrets.
#[derive(Deserialize, JsonSchema)]
struct PreflightConfig {
    database: DatabaseConfig,
}

impl ComponentConfig for PreflightConfig {
    const COMPONENT: ubs_config::Component = ubs_config::Component::Dispatcher;
}

impl Validate for PreflightConfig {
    fn validate(&self, issues: &mut ValidationIssues) {
        self.database.validate(issues);
    }
}

pub async fn run(args: Args) -> Result<()> {
    let options = LoadOptions {
        file: args.config.map_or(FileSource::Default, FileSource::Path),
        ..LoadOptions::default()
    };
    if let Some(project) = args.pesign_preflight {
        return run_pesign_preflight(&options, &project).await;
    }
    let started_at = super::started_at();
    let mut config = load::<DispatcherConfig>(&options).context("load dispatcher configuration")?;
    let _logging = init_logging(&LogOptions {
        service: Component::Dispatcher.name(),
        format: match config.log.format {
            ubs_config::sections::LogFormat::Json => LogFormat::Json,
            ubs_config::sections::LogFormat::Pretty => LogFormat::Pretty,
            _ => LogFormat::Auto,
        },
        filter: config.log.filter.take(),
    })?;
    let metrics = ubs_telemetry::install_metrics()?;
    let health = Health::new();
    let database_ready = health.component("database");
    let listener_ready = health.component("listener");
    let admin =
        net::TcpListener::bind(config.probes.listen).context("bind dispatcher admin listener")?;

    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("install SIGTERM handler")?;
    let signal = async {
        #[cfg(unix)]
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    };
    let shutdown = CancellationToken::new();
    let admin_shutdown = CancellationToken::new();
    let _admin_guard = admin_shutdown.clone().drop_guard();
    let admin = spawn_management(admin, health, metrics, admin_shutdown.clone());

    // The connection is lazy; Valkey availability does not gate readiness.
    let interval = config.dispatcher.heartbeat_interval();
    let redis = match Redis::with_connection(
        &RedisConnection::from(&config.redis),
        RedisOptions {
            heartbeat_interval: interval,
            ..RedisOptions::default()
        },
    ) {
        Ok(redis) => Some(redis),
        Err(error) => {
            tracing::warn!(
                kind = ?error.kind(),
                %error,
                "Valkey could not be configured; dispatcher will use PostgreSQL leases"
            );
            None
        }
    };
    let (data, admin, signal, ()) = tokio::join!(
        async {
            let result = serve(
                config,
                redis.clone(),
                &database_ready,
                &listener_ready,
                &shutdown,
            )
            .await;
            shutdown.cancel();
            admin_shutdown.cancel();
            result
        },
        async {
            let result = admin
                .await
                .context("join dispatcher management runtime")
                .and_then(|result| result);
            shutdown.cancel();
            result
        },
        async {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => Ok(()),
                result = signal => {
                    tracing::info!("draining dispatcher listeners");
                    shutdown.cancel();
                    result.context("wait for shutdown signal")
                }
            }
        },
        heartbeat::run_role(
            redis.as_ref(),
            DaemonKind::Dispatcher,
            started_at,
            interval,
            &shutdown,
        ),
    );
    data.and(admin).and(signal)
}

fn spawn_management(
    admin: net::TcpListener,
    health: Health,
    metrics: MetricsHandle,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<Result<()>> {
    // Worker RPCs can do synchronous work; keep their executor off the status path.
    tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("create dispatcher management runtime")?;
        runtime.block_on(async {
            admin.set_nonblocking(true)?;
            let admin =
                TcpListener::from_std(admin).context("register dispatcher admin listener")?;
            serve_management(
                admin,
                Component::Dispatcher.status(health),
                metrics,
                &shutdown,
            )
            .await
        })
    })
}

async fn run_pesign_preflight(options: &LoadOptions, project: &ProjectName) -> Result<()> {
    let config = load::<PreflightConfig>(options)
        .context("load dispatcher preflight database configuration")?;
    let options = DbOptions::from(&config.database)
        .application_name("dispatcher-pesign-preflight")
        .min_connections(0)
        .max_connections(NonZeroU32::MIN);
    let db = Db::connect(&options)
        .await
        .map_err(|_| anyhow::anyhow!("connect dispatcher preflight to PostgreSQL"))?;
    let result = pesign_preflight(&db, project).await?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &result).context("write pesign preflight result")?;
    writeln!(stdout).context("finish pesign preflight result")?;
    Ok(())
}

async fn serve(
    config: DispatcherConfig,
    redis: Option<Redis>,
    database_ready: &Readiness,
    listener_ready: &Readiness,
    shutdown: &CancellationToken,
) -> Result<()> {
    let (server, db, gateway, listener) = tokio::select! {
        biased;
        () = shutdown.cancelled() => return Ok(()),
        result = initialize(config, redis, shutdown) => result?,
    };
    database_ready.set(true);
    listener_ready.set(true);
    let (server, ()) = tokio::join!(
        async {
            let result = server.serve(gateway, listener).await;
            shutdown.cancel();
            result
        },
        async {
            monitor_database(&db, database_ready, shutdown).await;
            listener_ready.set(false);
        },
    );
    server
}

async fn initialize(
    config: DispatcherConfig,
    redis: Option<Redis>,
    shutdown: &CancellationToken,
) -> Result<(WorkerServer, Db, Gateway, TcpListener)> {
    let server = WorkerServer::new(&config.dispatcher).await?;
    let db = Db::connect(&DbOptions::from(&config.database).application_name("dispatcher"))
        .await
        .context("connect dispatcher to PostgreSQL")?;
    let router = ShardRouter::new(Arc::new(PgShardCatalog::new(db.clone())));
    let storage = StorageClient::new(router, ServiceToken::default())
        .map_err(|error| error.without_url())
        .context("configure dispatcher storage client")?;
    let listener = TcpListener::bind(config.dispatcher.listen)
        .await
        .context("bind dispatcher worker listener")?;
    let gateway = Gateway::production(config, db.clone(), redis, storage, shutdown.clone())
        .await
        .context("initialize worker gateway")?;
    tracing::info!(listen = %listener.local_addr()?, "serving worker gateway");
    Ok((server, db, gateway, listener))
}

async fn monitor_database(db: &Db, ready: &Readiness, shutdown: &CancellationToken) {
    let mut ticks = time::interval_at(Instant::now() + CHECK_INTERVAL, CHECK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            healthy = async {
                ticks.tick().await;
                time::timeout(POSTGRES_CHECK_TIMEOUT, async {
                    let mut connection = db.pool().acquire().await?;
                    connection.ping().await
                })
                .await
                .is_ok_and(|result| result.is_ok())
            } => ready.set(healthy),
        }
    }
    ready.set(false);
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn status_responds_while_the_dispatcher_runtime_cannot_poll() -> Result<()> {
        let admin = net::TcpListener::bind((net::Ipv4Addr::LOCALHOST, 0))?;
        let addr = admin.local_addr()?;
        let health = Health::new();
        health.component("database").set(true);
        let shutdown = CancellationToken::new();
        let _guard = shutdown.clone().drop_guard();
        let management = spawn_management(
            admin,
            health,
            ubs_telemetry::install_metrics()?,
            shutdown.clone(),
        );

        // Blocking here prevents the dispatcher's entire test runtime from polling.
        let mut socket = net::TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        socket.write_all(
            b"GET /internal/status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )?;
        let mut response = String::new();
        socket.read_to_string(&mut response)?;
        let (headers, body) = response
            .split_once("\r\n\r\n")
            .context("read HTTP response")?;
        assert!(headers.starts_with("HTTP/1.1 200 "));
        let report: serde_json::Value = serde_json::from_str(body)?;
        assert_eq!(report["name"], "dispatcher");
        assert_eq!(report["status"], "healthy");

        shutdown.cancel();
        time::timeout(Duration::from_secs(2), management).await???;
        Ok(())
    }
}
