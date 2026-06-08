//! Cloudflare handling: cache, detection, and cookie injection. The
//! browser-driven challenge solver lives in `browser.rs` (it needs the
//! obscura/CDP machinery). `solve_cf_challenge` here is a thin re-export to keep
//! the orchestrator readable.

use super::Options;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct CfCacheEntry {
    pub cookies: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub expires_at: Instant,
}

static CF_CACHE: Lazy<DashMap<String, CfCacheEntry>> = Lazy::new(DashMap::new);

fn cf_cache_key(ip: &str, domain: &str) -> String {
    format!("{ip}::{domain}")
}

fn get_cf_entry(ip: &str, domain: &str) -> Option<CfCacheEntry> {
    let key = cf_cache_key(ip, domain);
    if let Some(e) = CF_CACHE.get(&key) {
        if Instant::now() > e.expires_at {
            drop(e);
            CF_CACHE.remove(&key);
            return None;
        }
        return Some(e.clone());
    }
    None
}

pub fn get_cf_cookies(ip: &str, domain: &str) -> Option<HashMap<String, String>> {
    get_cf_entry(ip, domain).map(|e| e.cookies)
}

/// Cache harvested cookies (+ optional fingerprint headers) for 25 minutes.
pub fn set_cf_cookies(
    ip: &str,
    domain: &str,
    cookies: HashMap<String, String>,
    headers: HashMap<String, String>,
) {
    CF_CACHE.insert(
        cf_cache_key(ip, domain),
        CfCacheEntry {
            cookies,
            headers,
            expires_at: Instant::now() + Duration::from_secs(25 * 60),
        },
    );
}

/// Inject cached CF cookies + harvested fingerprint headers into opts (without
/// overriding anything already set).
pub fn inject_cf_cookies(target_url: &str, ip: &str, opts: &mut Options) {
    let domain = match url::Url::parse(target_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    {
        Some(d) => d,
        None => return,
    };
    let entry = match get_cf_entry(ip, &domain) {
        Some(e) => e,
        None => return,
    };
    for (k, v) in entry.cookies {
        opts.cookies.entry(k).or_insert(v);
    }
    for (k, v) in entry.headers {
        opts.headers.entry(k).or_insert(v);
    }
}

/// True only for a real CF JS/Managed challenge page (not every 403).
pub fn is_cloudflare_blocked(res: &super::ScrapeResult) -> bool {
    let body = &res.body;
    if body.contains("Just a moment")
        || body.contains("cf-browser-verification")
        || body.contains("challenge-platform")
        || body.contains("window._cf_chl_opt")
        || body.contains("cf-chl-bypass")
        || body.contains("chl_page")
    {
        return true;
    }
    // cf-mitigated: challenge header (our header keys are lowercased).
    res.headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("cf-mitigated"))
}

/// Solve a CF challenge in the browser and return the harvested cookies.
/// Delegates to the obscura/CDP solver in `browser.rs`.
pub async fn solve_cf_challenge(
    target_url: &str,
    ip: &str,
) -> anyhow::Result<HashMap<String, String>> {
    super::browser::solve_cf_challenge(target_url, ip).await
}
