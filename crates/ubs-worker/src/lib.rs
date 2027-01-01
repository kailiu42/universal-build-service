//! Domain: `ubs-worker`.
//!
//! Owns build worker sessions, native build input
//! preparation, log streaming, and the binary cache.
//!
//! RFC-0001 §§4, 8–9; UBS-23.

mod auth;
mod cache;
mod cgroup;
mod config;
mod executor;
mod gateway;
mod hostinfo;
mod inputs;
mod kube;
mod logs;
pub mod pod;
mod project_certificate;
mod project_public_key;
mod provider;
mod resources;
mod session;
mod slot;
mod upload;
mod yocto;

use std::{path::Path, sync::Arc};

use anyhow::Result;
use tokio::sync::watch;
use ubs_storage_client::worker::WorkerDataPlane;
use ubs_telemetry::{
    Health, LogFormat, LogOptions, admin_router, init_logging, install_metrics, serve_admin,
};

use config::WorkerConfig;

mod component {
    include!(concat!(env!("OUT_DIR"), "/component.rs"));
}

const EMBEDDED_AGENT: &[u8] = include_bytes!(env!("UBS_EMBEDDED_AGENT"));

struct Runtime {
    config: WorkerConfig,
    gateway: gateway::Gateway,
    plane: WorkerDataPlane,
    cache: cache::BinaryCache,
    resources: resources::Resources,
    native_kvm: Option<executor::native::Profiles>,
    cgroups: Option<Arc<cgroup::Cgroups>>,
    kube: Option<kube::Controller>,
    podman: Option<Arc<provider::podman::Podman>>,
    yocto: Option<yocto::Host>,
    ready: watch::Sender<bool>,
}

/// Returns the daemon's JSON configuration schema.
pub fn schema() -> schemars::Schema {
    schemars::schema_for!(WorkerConfig)
}

/// Checks local settings and credentials without contacting the dispatcher.
pub async fn validate(path: &Path) -> Result<()> {
    let config = WorkerConfig::load(path)?;
    executor::native::load(&config)?;
    config.plane()?;
    if let Some(settings) = config.yocto() {
        settings.clients(&config)?;
    }
    gateway::Gateway::new(&config).await?;
    Ok(())
}

/// Runs the worker until shutdown, upgrade or a fatal startup error.
pub async fn run(path: &Path) -> Result<()> {
    let _guard = init_logging(&LogOptions {
        service: "ubs-worker",
        format: LogFormat::Auto,
        filter: None,
    })?;
    let config = WorkerConfig::load(path)?;
    let health = Health::new();
    let session_ready = health.component("gateway");
    let router = admin_router(health, Some(install_metrics()?));
    let admin = serve_admin(config.telemetry.listen, router, std::future::pending());
    let (ready, mut status) = watch::channel(false);
    let supervise = async {
        let cache = cache::BinaryCache::open(&config.cache).await?;
        tokio::fs::create_dir_all(&config.build.root_dir).await?;
        // The cache lock alone does not protect two differently configured
        // daemons pointing at the same build roots.
        let roots = std::fs::File::open(&config.build.root_dir)?;
        roots.try_lock()?;
        let plane = config.plane()?;
        let gateway = gateway::Gateway::new(&config).await?;
        let provider = provider::Probed::open(&config, &roots).await?;
        let cache_growth = if provider.podman.is_some() {
            0
        } else {
            cache.remaining_growth().await
        };
        let mut resources = resources::Resources::discover(
            &config,
            cache_growth,
            provider.cgroups.is_some() || provider.podman.is_some(),
        )?;
        provider.qualify(&mut resources).await?;
        let mut hello = hostinfo::hello(&config, &resources)?;
        let capabilities = provider.describe(&config, &resources, &mut hello)?;
        let provider::Probed {
            native_kvm,
            cgroups,
            kube,
            podman,
            yocto,
        } = provider;
        session::run(
            Arc::new(Runtime {
                config,
                gateway,
                plane,
                cache,
                resources,
                native_kvm,
                cgroups,
                kube,
                podman,
                yocto,
                ready,
            }),
            hello,
            capabilities,
        )
        .await
    };
    let monitor = async {
        while status.changed().await.is_ok() {
            let active = *status.borrow_and_update();
            session_ready.set(active);
            metrics::gauge!("ubs_worker_ready").set(u8::from(active) as f64);
        }
        std::future::pending::<()>().await
    };
    tokio::select! {
        result = admin => Ok(result?),
        result = supervise => result,
        () = monitor => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_only_hello_offers_pesign_only_with_an_embedded_agent() -> Result<()> {
        let config: WorkerConfig = serde_saphyr::from_str(
            r#"
worker: {id: worker, pool: test, hostarch: x86_64}
gateway: {url: 'https://gateway.example'}
oidc: {issuer: 'https://idp.example', client_id: test, client_secret_file: /unused}
storage: {trusted_origins: ['https://storage.example']}
build: {root_dir: /unused/build}
provider: {kind: kvm, kvm: {vm: {}, budget: {}}}
workloads: {package: {formats: [rpm], pesign: true}}
cache: {dir: /unused/cache}
"#,
        )?;
        for (agent, expected) in [(&[][..], false), (&b"embedded agent"[..], true)] {
            assert_eq!(provider::offers_pesign(&config, agent), expected);
        }
        Ok(())
    }
}
