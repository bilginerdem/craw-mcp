//! Multi-strategy anti-block scraper.
//!
//! `try_scrape` is the orchestrator (`TryScrape`): it assigns an outbound IP,
//! injects cached Cloudflare cookies, runs the strategies in order, treats
//! 401/403/429 as "blocked". If everything looks Cloudflare-blocked, it
//! solves the challenge in the browser and retries with the TLS client.
//!
//! Only the site-specific *parsing* was dropped; the strategy system is preserved.

pub mod browser;
pub mod cloudflare;
pub mod ip_pool;
pub mod profiles;
pub mod proxy_pool;
pub mod session_harvester;
pub mod strategies;

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Request options (Go `scraper.Options`). Defaults are applied in `try_scrape`,
/// mirroring the Go code.
#[derive(Clone, Default)]
pub struct Options {
    pub timeout: Duration,
    pub max_attempts: u32,
    pub follow_redirects: bool,
    pub user_agents: Vec<String>,
    pub headers: HashMap<String, String>,
    pub cookies: HashMap<String, String>,
    pub method: String,
    pub body: Vec<u8>,
    pub retry_delay: Duration,
    pub geo_location: String,
    pub strategies: Vec<String>,
    pub country: String,
    pub redirect_count: u32,
    pub redirect_error: bool,
    pub redirect_error_code: i32,
    /// Which local IP to egress from (`""` == OS default).
    pub outbound_ip: String,
    /// Upstream proxy URL for this job (chosen from the proxy pool). When set,
    /// strategies egress through it instead of binding `outbound_ip`.
    pub proxy_url: Option<String>,
}

/// Result of a single strategy / the whole scrape (Go `scraper.Result`).
#[derive(Clone, Default)]
pub struct ScrapeResult {
    pub body: String,
    pub status_code: i32,
    pub headers: HashMap<String, Vec<String>>,
    pub strategy: String,
    pub url: String,
    pub duration: Duration,
}

/// The 9 strategies. The variant set and `name()` keys match Go's `strategieMap`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Strategy {
    NetHttpWithTlsProfile,
    HttpWithFingerprint,
    FastHttp,
    MultiHttp,
    GHttp,
    AzureTlsClient,
    TlsClient,
    ReqHttp,
    BrowserFetch,
}

impl Strategy {
    /// Registry key (matches Go `strategieMap` keys used by `Options.strategies`).
    pub fn name(self) -> &'static str {
        match self {
            Strategy::NetHttpWithTlsProfile => "NetHTTPWithTLSProfile",
            Strategy::HttpWithFingerprint => "HTTPWithFingerprint",
            Strategy::FastHttp => "FastHTTP",
            Strategy::MultiHttp => "MultiHTTP",
            Strategy::GHttp => "GHTTP",
            Strategy::AzureTlsClient => "TLSClient",
            Strategy::TlsClient => "RealHTTP",
            Strategy::ReqHttp => "ReqHTTP",
            Strategy::BrowserFetch => "BrowserFetch",
        }
    }

    pub fn from_name(name: &str) -> Option<Strategy> {
        Some(match name {
            "NetHTTPWithTLSProfile" => Strategy::NetHttpWithTlsProfile,
            "HTTPWithFingerprint" => Strategy::HttpWithFingerprint,
            "FastHTTP" => Strategy::FastHttp,
            "MultiHTTP" => Strategy::MultiHttp,
            "GHTTP" => Strategy::GHttp,
            "TLSClient" => Strategy::AzureTlsClient,
            "RealHTTP" => Strategy::TlsClient,
            "ReqHTTP" => Strategy::ReqHttp,
            "BrowserFetch" => Strategy::BrowserFetch,
            _ => return None,
        })
    }

    /// Default ordering when `Options.strategies` is empty (Go default slice).
    pub const DEFAULT_ORDER: [Strategy; 8] = [
        Strategy::TlsClient,
        Strategy::BrowserFetch,
        Strategy::AzureTlsClient,
        Strategy::ReqHttp,
        Strategy::GHttp,
        Strategy::HttpWithFingerprint,
        Strategy::NetHttpWithTlsProfile,
        Strategy::FastHttp,
    ];

    async fn run(self, url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
        match self {
            Strategy::TlsClient => strategies::try_tls_client(url, opts).await,
            Strategy::AzureTlsClient => strategies::try_azure_tls_client(url, opts).await,
            Strategy::ReqHttp => strategies::try_req_http(url, opts).await,
            Strategy::GHttp => strategies::try_grequest(url, opts).await,
            Strategy::HttpWithFingerprint => strategies::try_fingerprint(url, opts).await,
            Strategy::NetHttpWithTlsProfile => strategies::try_net_tls_profile(url, opts).await,
            Strategy::FastHttp => strategies::try_fast_http(url, opts).await,
            Strategy::MultiHttp => strategies::try_multi_header(url, opts).await,
            Strategy::BrowserFetch => browser::try_browser_fetch(url, opts).await,
        }
    }
}

const BLOCKED_STATUS: [i32; 3] = [401, 403, 429];

/// Main scraping entry point (Go `TryScrape`). Always returns a best-effort
/// `ScrapeResult`; the caller decides success (we use 2xx + non-empty body).
pub async fn try_scrape(target_url: &str, req_at: f64, mut opts: Options) -> ScrapeResult {
    let _ = req_at; // kept for signature parity with Go (logging only)

    // Defaults (mirrors the head of TryScrape).
    if opts.timeout.is_zero() {
        opts.timeout = Duration::from_secs(15);
    }
    if opts.max_attempts == 0 {
        opts.max_attempts = 1;
    }
    if opts.method.is_empty() {
        opts.method = "GET".to_string();
    }
    if opts.retry_delay.is_zero() {
        opts.retry_delay = Duration::from_secs(2);
    }
    if !opts.country.is_empty() {
        opts.geo_location = opts.country.clone();
    }

    if opts.outbound_ip.is_empty() {
        opts.outbound_ip = ip_pool::next_outbound_ip();
    }
    // Pick a rotating upstream proxy for this whole job (so the challenge fetch
    // and its solution resubmit share one exit IP + cookie jar).
    if opts.proxy_url.is_none() {
        opts.proxy_url = proxy_pool::next_proxy();
    }
    if let Some(px) = &opts.proxy_url {
        tracing::info!("[proxy_pool] job egress via {}", proxy_pool::redact(px));
    }

    // Inject cached CF cookies + harvested fingerprint headers for this IP+domain.
    let outbound_ip = opts.outbound_ip.clone();
    cloudflare::inject_cf_cookies(target_url, &outbound_ip, &mut opts);

    let strategies: Vec<Strategy> = if !opts.strategies.is_empty() {
        opts.strategies
            .iter()
            .filter_map(|s| Strategy::from_name(s))
            .collect()
    } else {
        Strategy::DEFAULT_ORDER.to_vec()
    };

    let mut last_result: Option<ScrapeResult> = None;
    let attempt_start = Instant::now();

    for _attempt in 0..opts.max_attempts {
        for strat in &strategies {
            let start = Instant::now();
            let res = strat.run(target_url, &opts).await;

            // RedirectError path: a strategy returning the sentinel code => 803.
            if opts.redirect_error
                && let Ok(r) = &res
                && r.status_code == opts.redirect_error_code
            {
                return ScrapeResult {
                    status_code: 803,
                    strategy: "Error".to_string(),
                    url: target_url.to_string(),
                    ..Default::default()
                };
            }

            match res {
                Ok(r) if !BLOCKED_STATUS.contains(&r.status_code) => {
                    // A JS "please wait for verification" interstitial is
                    // HTTP 200 but not real content. Try to solve it; if this strategy
                    // can't, treat it as a soft failure so the NEXT strategy (different
                    // fingerprint/headers) gets a shot instead of returning the wall.
                    if strategies::is_js_challenge(&r.body) {
                        if let Some(mut solved) =
                            strategies::try_solve_js_challenge(target_url, &r, &opts).await
                        {
                            solved.duration = start.elapsed();
                            tracing::info!(
                                "SUCCESS (js-solved) url={} outbound_ip={} status={} total={:?} strategie={}",
                                target_url,
                                ip_pool::format_ip(&opts.outbound_ip),
                                solved.status_code,
                                attempt_start.elapsed(),
                                solved.strategy
                            );
                            return solved;
                        }
                        tracing::info!(
                            "FAILED js_challenge unsolved strategie={} outbound_ip={}",
                            r.strategy,
                            ip_pool::format_ip(&opts.outbound_ip)
                        );
                        last_result = Some(r);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    } else {
                        let mut r = r;
                        r.duration = start.elapsed();
                        let total = attempt_start.elapsed();
                        tracing::info!(
                            "SUCCESS url={} outbound_ip={} status={} duration={:?} total={:?} strategie={}",
                            target_url,
                            ip_pool::format_ip(&opts.outbound_ip),
                            r.status_code,
                            r.duration,
                            total,
                            r.strategy
                        );
                        return r;
                    }
                }
                Ok(r) => {
                    tracing::info!(
                        "FAILED strategie={} outbound_ip={} status={}",
                        r.strategy,
                        ip_pool::format_ip(&opts.outbound_ip),
                        r.status_code
                    );
                    last_result = Some(r);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(e) => {
                    tracing::debug!("strategie={} error: {}", strat.name(), e);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    let last = last_result.unwrap_or_else(|| ScrapeResult {
        status_code: 803,
        strategy: "Error".to_string(),
        url: target_url.to_string(),
        ..Default::default()
    });

    // Cloudflare-blocked: solve in browser, then one more TlsClient attempt.
    if cloudflare::is_cloudflare_blocked(&last) {
        tracing::info!(
            "[CF] Cloudflare block detected, solving via browser... ip={}",
            ip_pool::format_ip(&opts.outbound_ip)
        );
        match cloudflare::solve_cf_challenge(target_url, &opts.outbound_ip).await {
            Ok(cf_cookies) => {
                for (k, v) in cf_cookies {
                    opts.cookies.insert(k, v);
                }
                if let Ok(mut r) = strategies::try_tls_client(target_url, &opts).await {
                    r.strategy = "CF+TlsClient".to_string();
                    return r;
                }
            }
            Err(e) => tracing::info!("[CF] browser solve failed: {}", e),
        }
    }

    last
}
