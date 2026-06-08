//! External upstream-proxy rotation pool.
//!
//! The local-IP path (`ip_pool` + `local_address`) rotates among the host's
//! *local* interface IPs. That only gives IP diversity if the host has
//! many public IPs. For real per-request IP diversity against IP-reputation
//! blocks we rotate through a pool of upstream proxies (residential/datacenter)
//! instead: each job picks one proxy round-robin and every request in that job
//! (including the JS-challenge resubmit) egresses through it, so the challenge
//! cookie + exit IP stay consistent. The wreq TLS/JA3 fingerprint is preserved
//! end-to-end through the proxy's CONNECT tunnel.
//!
//! Configure via `PROXIES` (inline) or `PROXIES_FILE` (one per line). Each entry
//! is a full URL: `http://user:pass@host:port`, `https://...`, or `socks5://...`.

use once_cell::sync::OnceCell;
use std::sync::atomic::{AtomicUsize, Ordering};

static PROXIES: OnceCell<Vec<String>> = OnceCell::new();
static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Install the proxy list once at startup.
pub fn init_proxy_pool(proxies: Vec<String>) {
    let n = proxies.len();
    let _ = PROXIES.set(proxies);
    if n > 0 {
        tracing::info!("[proxy_pool] {} upstream proxy(ies) loaded for rotation", n);
    } else {
        tracing::info!("[proxy_pool] no proxies configured, using local-IP egress");
    }
}

/// Round-robin next proxy URL, or `None` when none are configured.
pub fn next_proxy() -> Option<String> {
    let proxies = PROXIES.get()?;
    if proxies.is_empty() {
        return None;
    }
    let idx = COUNTER.fetch_add(1, Ordering::Relaxed);
    Some(proxies[idx % proxies.len()].clone())
}

/// Strip credentials for safe logging: `scheme://host:port`.
pub fn redact(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => format!(
            "{}://{}{}",
            u.scheme(),
            u.host_str().unwrap_or("?"),
            u.port().map(|p| format!(":{p}")).unwrap_or_default()
        ),
        Err(_) => "proxy".to_string(),
    }
}
