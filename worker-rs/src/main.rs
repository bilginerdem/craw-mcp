//! CrawMcp crawler worker: a Rust multi-strategy anti-block scraper,
//! wired into CrawMcp's RabbitMQ + MinIO Claim-Check pipeline.
//!
//! Flow: warm per-IP browsers -> consume `crawl.requests` -> `try_scrape` HTML
//! -> gzip into MinIO -> publish a pointer to `crawl.results`.

mod config;
mod queue;
mod scraper;
mod storage;

use config::Config;
use std::sync::Arc;
use std::time::Duration;
use storage::Storage;
use tokio::sync::Notify;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cfg = Config::from_env();
    tracing::info!("crawmcp-worker starting");
    tracing::info!("  RabbitMQ : {}", cfg.rabbitmq_url);
    tracing::info!(
        "  MinIO    : {} (bucket {})",
        cfg.minio_endpoint,
        cfg.minio_bucket
    );
    tracing::info!("  chromium : {}", cfg.chrome_bin);

    // Tell the browser layer where Chromium is + resolve the User-Agent
    // (queries the Chrome version API, so this is async).
    scraper::browser::init_browser_config(cfg.chrome_bin.clone()).await;

    // Install the upstream-proxy rotation pool (empty = local-IP egress).
    tracing::info!("  proxies  : {} configured", cfg.proxies.len());
    scraper::proxy_pool::init_proxy_pool(cfg.proxies.clone());

    // MinIO: ensure the content bucket exists (non-fatal if MinIO is briefly down).
    let store = Storage::new(&cfg);
    if let Err(e) = store.ensure_bucket().await {
        tracing::warn!("could not ensure MinIO bucket (will retry per-job): {}", e);
    }

    // Discover outbound IPs before warming browsers / consuming.
    scraper::ip_pool::init_ip_pool().await;

    let shutdown = Arc::new(Notify::new());

    // Proactive cookie harvest (skipped when WARM_DOMAIN is empty).
    if !cfg.warm_domain.is_empty() {
        tracing::info!("warming browser sessions for {} ...", cfg.warm_domain);
        scraper::session_harvester::start_session_harvester(
            cfg.warm_domain.clone(),
            cfg.warm_refresh,
            shutdown.clone(),
        )
        .await;
    }

    // Consume the request queue in the background.
    let worker = tokio::spawn(queue::run(cfg.clone(), store.clone(), shutdown.clone()));

    tracing::info!("worker running. press Ctrl+C to stop");
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");

    shutdown.notify_waiters();
    // Give the consumer a moment to stop cleanly, then tear down browsers.
    let _ = tokio::time::timeout(Duration::from_secs(10), worker).await;
    scraper::browser::close_browser_pool().await;
    tracing::info!("bye");
    Ok(())
}
