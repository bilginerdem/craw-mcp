//! Proactive cookie harvesting.
//!
//! Warms a browser for every outbound IP (navigating the target domain home to
//! collect cookies + fingerprint headers) before the worker starts consuming,
//! then refreshes them periodically in the background.

use super::{browser, ip_pool};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

async fn harvest_all(domain: &str) {
    let ips = ip_pool::get_local_ips();
    let mut tasks = Vec::new();
    for ip in ips {
        let domain = domain.to_string();
        tasks.push(tokio::spawn(async move {
            if let Err(e) = browser::warm_browser_for_ip(&domain, &ip).await {
                tracing::warn!(
                    "[harvester] FAILED domain={} ip={} err={}",
                    domain,
                    ip_pool::format_ip(&ip),
                    e
                );
            }
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
}

/// Warm all IPs now (blocking) and keep refreshing until `shutdown` is notified.
pub async fn start_session_harvester(domain: String, refresh: Duration, shutdown: Arc<Notify>) {
    ip_pool::init_ip_pool().await;
    tracing::info!("[harvester] initial browser warm-up for {} ...", domain);
    harvest_all(&domain).await;
    tracing::info!("[harvester] browsers ready for {}", domain);

    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(refresh);
        ticker.tick().await; // consume the immediate first tick
        loop {
            tokio::select! {
                _ = shutdown.notified() => {
                    tracing::info!("[harvester] shutdown, closing browsers...");
                    browser::close_browser_pool().await;
                    return;
                }
                _ = ticker.tick() => {
                    tracing::info!("[harvester] refreshing {} cookies...", domain);
                    harvest_all(&domain).await;
                    tracing::info!("[harvester] refresh complete for {}", domain);
                }
            }
        }
    });
}
