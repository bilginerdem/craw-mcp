//! The HTTP strategies. Each one is a distinct TLS/header fingerprint.
//!
//! Rather than the many separate TLS-fingerprint HTTP libraries other stacks use
//! (bogdanfinn/tls-client, azuretls, imroc/req, fasthttp, grequests, net/http),
//! these unify on
//! `wreq` (a reqwest fork with BoringSSL JA3/JA4/HTTP2 browser emulation).
//! Distinctness is preserved per-strategy via emulation profiles + header sets,
//! mirroring each Go strategy's intent. Every client binds to the outbound IP
//! via `local_address` (no proxy needed: only the browser needs the proxy).
//!
//! Note: `Accept-Encoding` is intentionally left to `wreq` (so responses are
//! auto-decompressed by `.text()`); all other headers from the Go strategies
//! are preserved verbatim.

use super::{Options, ScrapeResult, profiles, proxy_pool};
use dashmap::DashMap;
use once_cell::sync::Lazy;
use rand::seq::IndexedRandom;
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;
use wreq_util::Emulation;

static POOL: Lazy<DashMap<String, wreq::Client>> = Lazy::new(DashMap::new);

fn build_client(
    ip: &str,
    proxy: Option<&str>,
    emu: Option<Emulation>,
    follow_redirects: bool,
) -> wreq::Client {
    let redirect = if follow_redirects {
        wreq::redirect::Policy::limited(10)
    } else {
        wreq::redirect::Policy::none()
    };
    let mut b = wreq::Client::builder()
        .timeout(Duration::from_secs(30))
        .cookie_store(true)
        .cert_verification(false)
        .redirect(redirect);
    if let Some(e) = emu {
        b = b.emulation(e);
    }
    // An upstream proxy takes precedence over local-IP binding: egress via the
    // proxy's exit IP, with the JA3/JA4 fingerprint preserved end-to-end through
    // its CONNECT tunnel. Only bind a local interface IP when no proxy is set.
    if let Some(px) = proxy {
        match wreq::Proxy::all(px) {
            Ok(p) => b = b.proxy(p),
            Err(e) => tracing::warn!("[proxy] invalid proxy {}: {}", proxy_pool::redact(px), e),
        }
    } else if !ip.is_empty()
        && let Ok(p) = ip.parse::<IpAddr>()
    {
        b = b.local_address(p);
    }
    b.build().expect("wreq client build failed")
}

/// Per-(ip, tag) client pool. Mirrors Go's per-IP `sync.Map` client pools,
/// but also keys on `tag` so randomised/by-UA emulation profiles each get a
/// stable client without freezing one profile per IP.
fn get_client(
    ip: &str,
    proxy: Option<&str>,
    tag: &str,
    emu: Option<Emulation>,
    follow_redirects: bool,
) -> wreq::Client {
    let key = format!("{ip}|{}|{tag}|{follow_redirects}", proxy.unwrap_or(""));
    if let Some(c) = POOL.get(&key) {
        return c.clone();
    }
    let c = build_client(ip, proxy, emu, follow_redirects);
    POOL.insert(key, c.clone());
    c
}

fn emulation_for_browser(browser: &str) -> Emulation {
    match browser {
        "Chrome" => Emulation::Chrome137,
        "Firefox" | "Mozilla-based" => Emulation::Firefox139,
        "Safari" => Emulation::Safari18_5,
        "Internet Explorer" | "Microsoft Edge" => Emulation::Edge134,
        "Mobile Browser" => Emulation::SafariIos18_1_1,
        _ => Emulation::Chrome137,
    }
}

fn random_emulation() -> (Emulation, &'static str) {
    let choices: [(Emulation, &str); 6] = [
        (Emulation::Chrome137, "Chrome137"),
        (Emulation::Chrome136, "Chrome136"),
        (Emulation::Chrome135, "Chrome135"),
        (Emulation::Firefox139, "Firefox139"),
        (Emulation::Safari18_5, "Safari18_5"),
        (Emulation::Edge134, "Edge134"),
    ];
    let mut rng = rand::rng();
    *choices.choose(&mut rng).unwrap()
}

fn collect_headers(h: &wreq::header::HeaderMap) -> HashMap<String, Vec<String>> {
    let mut m: HashMap<String, Vec<String>> = HashMap::new();
    for (k, v) in h.iter() {
        m.entry(k.as_str().to_string())
            .or_default()
            .push(v.to_str().unwrap_or("").to_string());
    }
    m
}

fn method_of(opts: &Options) -> wreq::Method {
    wreq::Method::from_bytes(opts.method.as_bytes()).unwrap_or(wreq::Method::GET)
}

fn cookie_header(opts: &Options) -> Option<String> {
    if opts.cookies.is_empty() {
        return None;
    }
    Some(
        opts.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Send a request with the given header map, returning a ScrapeResult.
/// `Accept-Encoding` is dropped so wreq owns decompression.
async fn send(
    client: &wreq::Client,
    opts: &Options,
    url: &str,
    headers: HashMap<String, String>,
    strategy: &str,
) -> anyhow::Result<ScrapeResult> {
    let mut rb = client.request(method_of(opts), url);
    if !opts.timeout.is_zero() {
        rb = rb.timeout(opts.timeout);
    }
    for (k, v) in &headers {
        if k.eq_ignore_ascii_case("accept-encoding") {
            continue;
        }
        rb = rb.header(k.as_str(), v.as_str());
    }
    if let Some(c) = cookie_header(opts) {
        rb = rb.header("Cookie", c);
    }
    if opts.method == "POST" && !opts.body.is_empty() {
        rb = rb.body(opts.body.clone());
    }

    let resp = rb.send().await?;
    let status = resp.status().as_u16() as i32;
    let headers_map = collect_headers(resp.headers());
    let body = resp.text().await?;
    Ok(ScrapeResult {
        body,
        status_code: status,
        headers: headers_map,
        strategy: strategy.to_string(),
        url: url.to_string(),
        duration: Duration::ZERO,
    })
}

// ─── RealHTTP -> "TlsClient" (bogdanfinn Chrome_120) ─────────────────────────
pub async fn try_tls_client(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    let client = get_client(
        &opts.outbound_ip,
        opts.proxy_url.as_deref(),
        "tls-chrome",
        Some(Emulation::Chrome137),
        true,
    );
    let mut headers = profiles::realistic_headers(&opts.user_agents);
    // Harvested fingerprint headers (opts.headers) override the defaults.
    for (k, v) in &opts.headers {
        headers.insert(k.clone(), v.clone());
    }
    send(&client, opts, url, headers, "TlsClient").await
}

// ─── TLSClient -> "AzureTlsClient" (azuretls, emulation by UA) ────────────────
pub async fn try_azure_tls_client(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    let headers = profiles::realistic_headers(&opts.user_agents);
    let ua = headers.get("User-Agent").cloned().unwrap_or_default();
    let browser = profiles::browser_name(&ua);
    let emu = emulation_for_browser(browser);
    let tag = format!("azure-{browser}");
    let client = get_client(&opts.outbound_ip, opts.proxy_url.as_deref(),&tag, Some(emu), true);
    send(&client, opts, url, headers, "AzureTlsClient").await
}

// ─── ReqHTTP (imroc/req, randomized TLS fingerprint) ──────────────────────────
pub async fn try_req_http(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    let (emu, tag) = random_emulation();
    let client = get_client(&opts.outbound_ip, opts.proxy_url.as_deref(),&format!("req-{tag}"), Some(emu), true);
    let headers = profiles::realistic_headers(&opts.user_agents);
    send(&client, opts, url, headers, "ReqHTTP").await
}

fn random_device() -> &'static str {
    let mut rng = rand::rng();
    ["desktop", "mobile", "tablet"]
        .choose(&mut rng)
        .copied()
        .unwrap_or("desktop")
}

fn random_geo() -> &'static str {
    let mut rng = rand::rng();
    ["US", "EU", "TR", "JP", "DE", "BR"]
        .choose(&mut rng)
        .copied()
        .unwrap_or("US")
}

/// Build the device+geo header set shared by GHTTP and MultiHTTP.
fn device_geo_headers(opts: &Options, device: &str, geo: &str) -> HashMap<String, String> {
    let dp = profiles::device_profile(device);
    let (accept_lang, timezone) = profiles::geo_profile(geo);

    let mut ua = profiles::pick_user_agent(&opts.user_agents);
    if ua.is_empty() {
        ua = dp.user_agent.clone();
    }

    let mut headers: HashMap<String, String> = HashMap::new();
    headers.insert("User-Agent".into(), ua.clone());
    headers.insert("sec-ch-ua".into(), profiles::build_sec_ch_ua(&ua));
    headers.insert(
        "sec-ch-ua-mobile".into(),
        profiles::device_is_mobile(device).into(),
    );
    headers.insert(
        "sec-ch-ua-platform".into(),
        profiles::build_sec_ch_platform(device).into(),
    );
    headers.insert(
        "Accept".into(),
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".into(),
    );
    headers.insert("Accept-Language".into(), accept_lang.to_string());
    headers.insert("Accept-Encoding".into(), "gzip, deflate, br".into());
    headers.insert("Connection".into(), "keep-alive".into());
    headers.insert(
        "X-Forwarded-For".into(),
        profiles::generate_random_ip(&opts.country),
    );
    headers.insert(
        "X-Real-IP".into(),
        profiles::generate_random_ip(&opts.country),
    );
    headers.insert("X-Timezone".into(), timezone.to_string());
    headers.insert("X-Country".into(), opts.country.clone());

    // Device profile headers, then user-supplied headers override.
    for (k, v) in &dp.headers {
        headers.insert(k.clone(), v.clone());
    }
    for (k, v) in &opts.headers {
        headers.insert(k.clone(), v.clone());
    }
    headers
}

// ─── GHTTP (grequests + device/geo) ───────────────────────────────────────────
pub async fn try_grequest(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    let device = random_device();
    let geo = if opts.geo_location.is_empty() {
        random_geo()
    } else {
        opts.geo_location.as_str()
    };
    let headers = device_geo_headers(opts, device, geo);
    let client = get_client(&opts.outbound_ip, opts.proxy_url.as_deref(),"ghttp", None, true);
    let mut res = send(
        &client,
        opts,
        url,
        headers,
        &format!("GHTTP-{device}-{geo}"),
    )
    .await?;
    // grequests strategy rejects non-2xx.
    if res.status_code < 200 || res.status_code >= 300 {
        anyhow::bail!("bad status code {} for {}", res.status_code, url);
    }
    res.strategy = format!("GHTTP-{device}-{geo}");
    Ok(res)
}

// ─── MultiHTTP (net/http randomized TLS + device/geo) ─────────────────────────
pub async fn try_multi_header(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    let device = random_device();
    let geo = if opts.geo_location.is_empty() {
        random_geo()
    } else {
        opts.geo_location.as_str()
    };
    let headers = device_geo_headers(opts, device, geo);
    let (emu, tag) = random_emulation();
    let client = get_client(&opts.outbound_ip, opts.proxy_url.as_deref(),&format!("multi-{tag}"), Some(emu), true);
    let res = send(
        &client,
        opts,
        url,
        headers,
        &format!("MultiHTTP-Direct-{device}-{geo}"),
    )
    .await?;
    if res.status_code < 200 || res.status_code >= 300 {
        anyhow::bail!("MultiHTTP exhausted all fallbacks for {}", url);
    }
    Ok(res)
}

// ─── HTTPWithFingerprint (net/http + fixed Chrome headers) ────────────────────
pub async fn try_fingerprint(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    let mut headers: HashMap<String, String> = [
        ("sec-ch-ua", "\"Not_A Brand\";v=\"8\", \"Chromium\";v=\"120\", \"Google Chrome\";v=\"120\""),
        ("sec-ch-ua-mobile", "?0"),
        ("sec-ch-ua-platform", "\"Windows\""),
        ("Upgrade-Insecure-Requests", "1"),
        ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7"),
        ("sec-fetch-site", "none"),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-user", "?1"),
        ("sec-fetch-dest", "document"),
        ("Accept-Encoding", "gzip, deflate, br"),
        ("Accept-Language", "en-US,en;q=0.9"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    headers.insert(
        "User-Agent".into(),
        profiles::pick_user_agent(&opts.user_agents),
    );
    for (k, v) in &opts.headers {
        headers.insert(k.clone(), v.clone());
    }
    let client = get_client(&opts.outbound_ip, opts.proxy_url.as_deref(),"fingerprint", None, true);
    send(&client, opts, url, headers, "HTTPWithFingerprint").await
}

// ─── NetHTTPWithTLSProfile (net/http basic) ───────────────────────────────────
pub async fn try_net_tls_profile(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    let mut headers: HashMap<String, String> = HashMap::new();
    // Custom headers first; if none, basic defaults (mirrors Go ordering).
    for (k, v) in &opts.headers {
        headers.insert(k.clone(), v.clone());
    }
    if opts.headers.is_empty() {
        headers.insert(
            "User-Agent".into(),
            profiles::pick_user_agent(&opts.user_agents),
        );
        headers.insert(
            "Accept".into(),
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".into(),
        );
        headers.insert("Accept-Language".into(), "en-US,en;q=0.9".into());
        headers.insert("Accept-Encoding".into(), "gzip".into());
    }
    let client = get_client(&opts.outbound_ip, opts.proxy_url.as_deref(),"net-tls", None, true);
    send(&client, opts, url, headers, "NetHTTPWithTLSProfile").await
}

// ─── FastHTTP (fasthttp + manual redirect) ────────────────────────────────────
pub fn try_fast_http<'a>(
    url: &'a str,
    opts: &'a Options,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<ScrapeResult>> + Send + 'a>>
{
    Box::pin(async move {
        let headers = if opts.headers.is_empty() {
            profiles::realistic_headers(&opts.user_agents)
        } else {
            opts.headers.clone()
        };
        // redirect=none so we can replicate fasthttp's manual redirect handling.
        let client = get_client(&opts.outbound_ip, opts.proxy_url.as_deref(),"fast", None, false);
        let res = send(&client, opts, url, headers, "FastHTTP").await?;

        if !opts.redirect_error
            && opts.follow_redirects
            && res.status_code >= 300
            && res.status_code < 400
            && let Some(loc) = res.headers.get("location").and_then(|v| v.first())
        {
            if opts.redirect_count >= opts.max_attempts {
                anyhow::bail!("max redirects exceeded");
            }
            let next = url::Url::parse(url)
                .ok()
                .and_then(|base| base.join(loc).ok())
                .map(|u| u.to_string())
                .unwrap_or_else(|| loc.clone());
            let mut next_opts = opts.clone();
            next_opts.redirect_count += 1;
            // Box::pin'd recursion; we leak the owned opts into a 'static-ish
            // frame by calling the non-borrowed variant.
            return try_fast_http_owned(next, next_opts).await;
        }
        Ok(res)
    })
}

async fn try_fast_http_owned(url: String, opts: Options) -> anyhow::Result<ScrapeResult> {
    try_fast_http(&url, &opts).await
}

// ─── JS "please wait for verification" challenge ──────────────────────────────
// The interstitial is HTTP 200 with a hidden form whose `solution` is the nonce
// doubled (`(async e=>e+e)("NONCE")`) and auto-submitted via GET. We solve it
// analytically and resubmit through the SAME pooled wreq client, so the browser
// JA3/JA4 fingerprint + the challenge cookie (cookie_store) carry over, exactly
// what beats the follow-up "network security" check.

pub fn is_js_challenge(body: &str) -> bool {
    body.contains("name=\"js_challenge\"") || body.contains("Please wait for verification")
}

/// Pull the nonce out of `(async e=>e+e)("NONCE")` (minified form).
fn extract_js_challenge_nonce(body: &str) -> Option<String> {
    let marker = "e+e)(\"";
    let start = body.find(marker)? + marker.len();
    let rest = &body[start..];
    let end = rest.find('"')?;
    let nonce = &rest[..end];
    if nonce.is_empty() {
        None
    } else {
        Some(nonce.to_string())
    }
}

/// If `res` is a JS-challenge interstitial, solve it and return the real
/// page; otherwise `None` (caller keeps the original result).
pub async fn try_solve_js_challenge(
    url: &str,
    res: &ScrapeResult,
    opts: &Options,
) -> Option<ScrapeResult> {
    if res.status_code != 200 || !is_js_challenge(&res.body) {
        return None;
    }
    let nonce = match extract_js_challenge_nonce(&res.body) {
        Some(n) => n,
        None => {
            tracing::info!("[js_challenge] detected but no nonce: {}", url);
            return None;
        }
    };
    let solution = format!("{nonce}{nonce}");
    let mut u = url::Url::parse(url).ok()?;
    u.query_pairs_mut()
        .append_pair("solution", &solution)
        .append_pair("js_challenge", "1");
    let solved_url = u.to_string();
    tracing::info!("[js_challenge] solving {} (nonce_len={})", url, nonce.len());

    // Mimic a same-origin form-submit navigation: a real browser sends Referer
    // (the challenge page) + sec-fetch-site=same-origin. Without these the
    // resubmit looks like a cold hit and the site escalates to a 403 block.
    let mut opts2 = opts.clone();
    for (k, v) in [
        ("Referer", url),
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-dest", "document"),
        ("sec-fetch-user", "?1"),
        ("Upgrade-Insecure-Requests", "1"),
    ] {
        opts2.headers.insert(k.to_string(), v.to_string());
    }

    match try_tls_client(&solved_url, &opts2).await {
        Ok(mut r2) => {
            if (200..300).contains(&r2.status_code) && !is_js_challenge(&r2.body) {
                tracing::info!(
                    "[js_challenge] ✓ solved {} -> status={} bytes={}",
                    url,
                    r2.status_code,
                    r2.body.len()
                );
                r2.strategy = "TlsClient+JSChallenge".to_string();
                r2.url = url.to_string();
                Some(r2)
            } else {
                tracing::info!(
                    "[js_challenge] resubmit not content: status={} bytes={}",
                    r2.status_code,
                    r2.body.len()
                );
                None
            }
        }
        Err(e) => {
            tracing::info!("[js_challenge] resubmit error: {}", e);
            None
        }
    }
}
