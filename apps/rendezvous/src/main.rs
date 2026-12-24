//! ReachMyDevice rendezvous server (Phase 2) — binary entrypoint.
//!
//! Thin wrapper over the [`rmd_rendezvous`] library. Config is via
//! environment (see [`rmd_rendezvous::Config`]).

use rmd_rendezvous::{Config, init_state, serve};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,rmd_rendezvous=debug".into()),
        )
        .init();

    let cfg = Config::from_env();
    let addr = cfg.bind_addr;
    match &cfg.turn {
        Some(t) => tracing::warn!(
            host = %t.host, port = t.port,
            "TURN relay ENABLED — media that can't go peer-to-peer relays through \
             this server and uses its bandwidth"
        ),
        None => tracing::info!("TURN relay disabled (STUN-only, peer-to-peer)"),
    }
    let state = init_state(cfg).await?;
    if let Some(pool) = &state.turn_pool {
        tracing::info!(
            nodes = pool.len(),
            servers_per_client = pool.servers_per_client(),
            stale_ttl_secs = pool.stale_ttl().as_secs(),
            "multi-node TURN pool enabled"
        );
        pool.spawn_eviction_task(std::time::Duration::from_secs(10), pool.stale_ttl());
    }

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "RTCI Access rendezvous listening");
    serve(state, listener).await
}
