//! Outbound IP rotation pool.
//!
//! Discovers every non-loopback local IPv4, learns each one's public IP via
//! ipify (skipping interfaces with no internet / duplicate public IPs), and
//! hands them out round-robin. HTTP strategies bind to the chosen IP via
//! `wreq`'s `local_address`; the browser binds via the per-IP CONNECT proxy.

use once_cell::sync::OnceCell;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

struct PoolState {
    /// Local interface IPs used for binding. Always non-empty; `""` means
    /// "OS default" when no usable interface was found.
    local_ips: Vec<String>,
    /// local IP -> public IP (for logging behind NAT).
    public: HashMap<String, String>,
}

static STATE: OnceCell<PoolState> = OnceCell::new();
static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Enumerate non-loopback IPv4 interface addresses (discoverLocalIPs).
fn discover_local_ips() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            let ip = iface.ip();
            if ip.is_loopback() {
                continue;
            }
            if let IpAddr::V4(v4) = ip {
                ips.push(v4.to_string());
            }
        }
    }
    ips
}

/// Learn the public IP reachable from a given local IP (discoverPublicIPFor).
/// Returns None if that interface has no internet access.
async fn discover_public_ip_for(local_ip: &str) -> Option<String> {
    let mut builder = wreq::Client::builder().timeout(Duration::from_secs(10));
    if !local_ip.is_empty()
        && let Ok(ip) = local_ip.parse::<IpAddr>()
    {
        builder = builder.local_address(ip);
    }
    let client = builder.build().ok()?;
    let resp = client
        .get("https://api.ipify.org?format=text")
        .send()
        .await
        .ok()?;
    let text = resp.text().await.ok()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Initialise the pool once. Async because it probes each interface's public IP.
/// Safe to call multiple times; only the first run does the work.
pub async fn init_ip_pool() {
    if STATE.get().is_some() {
        return;
    }

    let candidates = discover_local_ips();
    if candidates.is_empty() {
        tracing::info!("[ip_pool] no local IPv4 found, using OS default");
        let _ = STATE.set(PoolState {
            local_ips: vec![String::new()],
            public: HashMap::new(),
        });
        return;
    }

    let mut local_ips = Vec::new();
    let mut public = HashMap::new();
    let mut seen_public: HashMap<String, bool> = HashMap::new();

    for local_ip in candidates {
        match discover_public_ip_for(&local_ip).await {
            None => {
                tracing::info!("[ip_pool] {} has no internet, skipping", local_ip);
            }
            Some(pub_ip) => {
                if seen_public.contains_key(&pub_ip) {
                    tracing::info!("[ip_pool] {} -> {} (duplicate, skipping)", local_ip, pub_ip);
                    continue;
                }
                seen_public.insert(pub_ip.clone(), true);
                public.insert(local_ip.clone(), pub_ip.clone());
                tracing::info!("[ip_pool] ✓ local={:<18} -> public={}", local_ip, pub_ip);
                local_ips.push(local_ip);
            }
        }
    }

    if local_ips.is_empty() {
        tracing::info!("[ip_pool] no IP has internet access, using OS default");
        local_ips.push(String::new());
    } else {
        tracing::info!("[ip_pool] {} IP(s) added to rotation", local_ips.len());
    }

    let _ = STATE.set(PoolState { local_ips, public });
}

/// Round-robin next outbound local IP (nextOutboundIP). `""` == OS default.
pub fn next_outbound_ip() -> String {
    match STATE.get() {
        None => String::new(),
        Some(state) => {
            if state.local_ips.is_empty() {
                return String::new();
            }
            let idx = COUNTER.fetch_add(1, Ordering::Relaxed);
            state.local_ips[idx % state.local_ips.len()].clone()
        }
    }
}

/// All discovered local IPs (GetLocalIPs). Used by the session harvester.
pub fn get_local_ips() -> Vec<String> {
    match STATE.get() {
        None => Vec::new(),
        Some(state) => state.local_ips.clone(),
    }
}

/// Public IP for logging (formatIP): turns a private bind IP into its public one.
pub fn format_ip(local_ip: &str) -> String {
    if local_ip.is_empty() {
        return "default".to_string();
    }
    match STATE.get() {
        Some(state) => state
            .public
            .get(local_ip)
            .cloned()
            .unwrap_or_else(|| local_ip.to_string()),
        None => local_ip.to_string(),
    }
}
