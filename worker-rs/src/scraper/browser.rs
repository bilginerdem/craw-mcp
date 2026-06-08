//! Browser layer for the scraper. Two distinct mechanisms live here:
//!
//!  - `try_browser_fetch` (the BrowserFetch strategy): spawns a FRESH headless
//!    `chromium --dump-dom` subprocess per fetch. A long-lived CDP-driven browser
//!    is itself detectable by anti-bot scripts, so we deliberately avoid CDP here.
//!    A one-shot subprocess renders the page (running its JS, including the
//!    "please wait" interstitials) and we capture the resulting DOM.
//!  - `solve_cf_challenge` / `warm_browser_for_ip`: a persistent chromiumoxide
//!    (CDP) browser used only for the optional Cloudflare-challenge solver and
//!    session warm-up (warm-up runs only when WARM_DOMAIN is set).
//!
//! Everything is fail-soft: if Chromium can't launch, the HTTP strategies still
//! carry the load.

use super::{Options, ScrapeResult, cloudflare, ip_pool};
use chromiumoxide::{Browser, BrowserConfig};
use futures::StreamExt;
use once_cell::sync::{Lazy, OnceCell};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Fallback UA if the browser version can't be read (recent Chrome on Linux).
const FALLBACK_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36";

struct BrowserCfg {
    chrome_bin: String,
    chrome_ua: String,
}

static CFG: OnceCell<BrowserCfg> = OnceCell::new();

/// Google's official, keyless Chrome Version History API (newest stable first).
const VERSION_API: &str =
    "https://versionhistory.googleapis.com/v1/chrome/platforms/linux/channels/stable/versions";

/// Called once from main. Resolves the User-Agent (async: it queries the version
/// API) and caches it. `CHROME_UA` env overrides everything.
pub async fn init_browser_config(chrome_bin: String) {
    let chrome_ua = resolve_user_agent(&chrome_bin).await;
    tracing::info!("  user-agent: {}", chrome_ua);
    let _ = CFG.set(BrowserCfg {
        chrome_bin,
        chrome_ua,
    });
}

/// UA resolution order: `CHROME_UA` env → latest stable Chrome major from the
/// version API → installed Chromium's own major → hardcoded fallback. Warns if
/// the bundled browser is behind the latest stable (time to rebuild the image).
async fn resolve_user_agent(bin: &str) -> String {
    if let Ok(ua) = std::env::var("CHROME_UA") {
        if !ua.trim().is_empty() {
            tracing::info!("[browser] using CHROME_UA override");
            return ua;
        }
    }

    let local = local_chrome_major(bin);
    match fetch_latest_chrome_major().await {
        Some(api_major) => {
            if let (Some(l), Ok(a)) = (local.as_deref().and_then(|m| m.parse::<u32>().ok()), api_major.parse::<u32>()) {
                if a > l {
                    tracing::warn!(
                        "[browser] bundled Chromium is {} but latest stable Chrome is {}. Rebuild the image (docker compose build --pull worker-rs) to update the browser",
                        l, a
                    );
                }
            }
            tracing::info!("[browser] latest stable Chrome (version API): {}", api_major);
            build_ua(&api_major)
        }
        None => match local {
            Some(m) => {
                tracing::warn!("[browser] version API unavailable; using installed Chromium major {}", m);
                build_ua(&m)
            }
            None => {
                tracing::warn!("[browser] version API + local version both unavailable; using fallback UA");
                FALLBACK_UA.to_string()
            }
        },
    }
}

/// `Chrome/<major>.0.0.0` Linux UA (reduced-UA form real Chrome sends).
fn build_ua(major: &str) -> String {
    format!(
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    )
}

/// Fetch the latest stable Chrome major version from Google's version API.
async fn fetch_latest_chrome_major() -> Option<String> {
    let client = wreq::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    let body = client.get(VERSION_API).send().await.ok()?.text().await.ok()?;
    let json: serde_json::Value = serde_json::from_str(&body).ok()?;
    let version = json["versions"].get(0)?.get("version")?.as_str()?;
    let major = version.split('.').next()?;
    if major.is_empty() || !major.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(major.to_string())
}

/// Read the installed Chromium's major version (`<bin> --version`).
fn local_chrome_major(bin: &str) -> Option<String> {
    let out = std::process::Command::new(bin).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    s.split_whitespace()
        .filter_map(|w| w.split('.').next())
        .find(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
        .map(|seg| seg.to_string())
}

fn chrome_bin() -> String {
    CFG.get()
        .map(|c| c.chrome_bin.clone())
        .unwrap_or_else(|| "/usr/bin/chromium".to_string())
}

fn chrome_ua() -> String {
    CFG.get()
        .map(|c| c.chrome_ua.clone())
        .unwrap_or_else(|| FALLBACK_UA.to_string())
}

struct BrowserEntry {
    browser: Arc<Browser>,
}

static POOL: Lazy<Mutex<HashMap<String, BrowserEntry>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Launch a real headless Chromium (via chromiumoxide) for `ip`, egressing
/// through that IP's local CONNECT proxy, and return a shared Browser. Slow init
/// runs outside the pool lock; a race that double-launches drops the loser.
async fn ensure_browser(ip: &str) -> anyhow::Result<Arc<Browser>> {
    if let Some(e) = POOL.lock().await.get(ip) {
        return Ok(e.browser.clone());
    }

    let bin = chrome_bin();
    tracing::info!(
        "[browser_pool] launching chromium: ip={} bin={}",
        ip_pool::format_ip(ip),
        bin
    );

    // Stealth config that looks like a real Chrome (beats anti-bot fingerprinting):
    //  - new_headless_mode(): new headless, fewer rendering quirks
    //  - disable_default_args(): drops chromiumoxide's --enable-automation, the
    //    switch that sets navigator.webdriver=true (a dead giveaway). The
    //    connection-critical args (remote-debugging-port, user-data-dir) are
    //    still added unconditionally by chromiumoxide.
    //  - hide(): navigator.webdriver=false + --disable-blink-features=AutomationControlled
    //  - CHROME_UA: strips the "HeadlessChrome" UA token.
    // Direct egress (single IP). When upstream proxies are wired, add a
    // --proxy-server=<proxy> arg here for per-IP rotation.
    let config = BrowserConfig::builder()
        .chrome_executable(&bin)
        .no_sandbox()
        .new_headless_mode()
        .disable_default_args()
        .hide()
        .arg("--disable-dev-shm-usage")
        .arg("--disable-gpu")
        .arg(format!("--user-agent={}", chrome_ua()))
        .build()
        .map_err(|e| anyhow::anyhow!("chromium config: {}", e))?;

    let (browser, mut handler) = Browser::launch(config)
        .await
        .map_err(|e| anyhow::anyhow!("chromium launch failed ('{}'): {}", bin, e))?;
    tokio::spawn(async move {
        while let Some(ev) = handler.next().await {
            if ev.is_err() {
                break;
            }
        }
    });
    let browser = Arc::new(browser);

    // Re-check under lock (another task may have won the race).
    let mut guard = POOL.lock().await;
    if let Some(e) = guard.get(ip) {
        return Ok(e.browser.clone());
    }
    guard.insert(ip.to_string(), BrowserEntry { browser: browser.clone() });
    Ok(browser)
}

async fn eval_string(page: &chromiumoxide::Page, expr: &str) -> Option<String> {
    match page.evaluate(expr).await {
        Ok(res) => res
            .into_value::<String>()
            .ok()
            .filter(|s| !s.is_empty() && s != "null"),
        Err(_) => None,
    }
}

/// Harvest the browser's real UA / fingerprint headers (extractBrowserHeaders).
async fn extract_browser_headers(page: &chromiumoxide::Page) -> HashMap<String, String> {
    let mut headers: HashMap<String, String> = [
        ("sec-fetch-dest", "document"),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-site", "none"),
        ("sec-fetch-user", "?1"),
        ("sec-ch-ua-mobile", "?0"),
        ("upgrade-insecure-requests", "1"),
        ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8"),
        ("Accept-Encoding", "gzip, deflate, br"),
        ("Accept-Language", "tr-TR,tr;q=0.9,en;q=0.8"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    if let Some(ua) = eval_string(page, "navigator.userAgent").await {
        headers.insert("User-Agent".into(), ua);
    }
    if let Some(brands) = eval_string(
        page,
        "(navigator.userAgentData?.brands ?? []).map(b => '\"' + b.brand + '\";v=\"' + b.version + '\"').join(', ')",
    )
    .await
    {
        headers.insert("sec-ch-ua".into(), brands);
    }
    if let Some(platform) =
        eval_string(page, "navigator.userAgentData?.platform ?? 'Windows'").await
    {
        headers.insert("sec-ch-ua-platform".into(), format!("\"{platform}\""));
    }
    if let Some(lang) = eval_string(
        page,
        "(navigator.languages?.length ? navigator.languages.join(',') : navigator.language) ?? 'tr-TR'",
    )
    .await
    {
        headers.insert("Accept-Language".into(), lang);
    }
    headers
}

async fn page_cookies(page: &chromiumoxide::Page) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Ok(cookies) = page.get_cookies().await {
        for c in cookies {
            out.insert(c.name, c.value);
        }
    }
    out
}

/// Warm a browser for an IP: navigate to the domain home, harvest cookies +
/// fingerprint headers, and cache them for the HTTP strategies (WarmBrowserForIP).
pub async fn warm_browser_for_ip(domain: &str, ip: &str) -> anyhow::Result<()> {
    let target = format!("https://{domain}");
    let browser = ensure_browser(ip).await?;

    let page = tokio::time::timeout(Duration::from_secs(35), browser.new_page(&target))
        .await
        .map_err(|_| anyhow::anyhow!("page open timed out"))??;
    let _ = tokio::time::timeout(Duration::from_secs(30), page.wait_for_navigation()).await;

    let cookies = page_cookies(&page).await;
    if !cookies.is_empty() {
        let headers = extract_browser_headers(&page).await;
        tracing::info!(
            "[browser_pool] ✓ ip={} cookies={} headers={}",
            ip_pool::format_ip(ip),
            cookies.len(),
            headers.len()
        );
        cloudflare::set_cf_cookies(ip, domain, cookies, headers);
    }
    let _ = page.close().await;
    tracing::info!(
        "[browser_pool] browser ready: ip={}",
        ip_pool::format_ip(ip)
    );
    Ok(())
}

/// BrowserFetch strategy: load the URL in the warmed browser and return HTML.
/// (Any site-specific JSON extraction is intentionally dropped.)
pub async fn try_browser_fetch(url: &str, opts: &Options) -> anyhow::Result<ScrapeResult> {
    // Spawn a FRESH headless Chromium per fetch via `--dump-dom` instead of
    // driving a long-lived browser over CDP. A persistent chromiumoxide/CDP
    // session is itself detectable by anti-bot scripts (the same Chromium that
    // passes when run standalone gets blocked when driven over CDP).
    // `--virtual-time-budget` lets the page's JS (incl. the "please wait" form
    // auto-submit) run to completion before the DOM is dumped.
    let bin = chrome_bin();
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("--headless=new")
        .arg("--no-sandbox")
        .arg("--disable-gpu")
        .arg("--disable-dev-shm-usage")
        .arg("--disable-blink-features=AutomationControlled")
        .arg(format!("--user-agent={}", chrome_ua()))
        .arg("--virtual-time-budget=20000")
        .arg("--dump-dom")
        .arg(url)
        .stderr(std::process::Stdio::null());
    // When an upstream proxy is configured, egress the browser through it too.
    if let Some(px) = &opts.proxy_url {
        cmd.arg(format!("--proxy-server={px}"));
    }

    let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("chromium dump-dom timed out"))??;
    let html = String::from_utf8_lossy(&out.stdout).to_string();

    let mut status = 200;
    if html.trim().is_empty() {
        status = 502;
    } else if html.contains("Just a moment")
        || html.contains("cf-browser-verification")
        || html.contains("challenge-platform")
        || html.contains("network security")
        || html.contains("you've been blocked")
        || html.contains("Whoa there")
        || html.contains("Please wait for verification")
        || html.contains("name=\"js_challenge\"")
    {
        // Block/verification interstitial. Render succeeded but it's not content.
        status = 403;
    }

    Ok(ScrapeResult {
        body: html,
        status_code: status,
        headers: HashMap::new(),
        strategy: "BrowserFetch".to_string(),
        url: url.to_string(),
        duration: Duration::ZERO,
    })
}

/// Solve a Cloudflare challenge in the browser (solveCFChallenge): poll until
/// `cf_clearance` appears or the title clears, best-effort Turnstile click.
pub async fn solve_cf_challenge(
    target_url: &str,
    ip: &str,
) -> anyhow::Result<HashMap<String, String>> {
    let domain = url::Url::parse(target_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("URL parse error"))?;

    if let Some(cached) = cloudflare::get_cf_cookies(ip, &domain) {
        return Ok(cached);
    }

    let browser = ensure_browser(ip).await?;
    let page = tokio::time::timeout(Duration::from_secs(35), browser.new_page(target_url))
        .await
        .map_err(|_| anyhow::anyhow!("page open timed out"))??;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if tokio::time::Instant::now() >= deadline {
            let _ = page.close().await;
            anyhow::bail!("CF challenge timeout (60s) - domain={domain}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;

        let cookies = page_cookies(&page).await;
        if cookies.contains_key("cf_clearance") {
            cloudflare::set_cf_cookies(ip, &domain, cookies.clone(), HashMap::new());
            let _ = page.close().await;
            tracing::info!(
                "[CF] ✓ cf_clearance obtained: domain={} ip={}",
                domain,
                ip_pool::format_ip(ip)
            );
            return Ok(cookies);
        }

        if let Ok(Some(title)) = page.get_title().await {
            let lt = title.to_lowercase();
            if !lt.contains("just a moment")
                && !title.is_empty()
                && title != "Attention Required!"
                && !cookies.is_empty()
            {
                cloudflare::set_cf_cookies(ip, &domain, cookies.clone(), HashMap::new());
                let _ = page.close().await;
                tracing::info!("[CF] ✓ page loaded (title={:?}): domain={}", title, domain);
                return Ok(cookies);
            }
        }

        try_click_turnstile(&page).await;
    }
}

/// Best-effort Turnstile checkbox click (tryClickTurnstile). Silently no-ops if
/// the challenge is non-interactive (stealth mode usually passes these).
async fn try_click_turnstile(page: &chromiumoxide::Page) {
    if let Ok(el) = page.find_element("input[type=checkbox]").await {
        let _ = el.click().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Kill all obscura children and drop browsers (CloseBrowserPool).
pub async fn close_browser_pool() {
    let mut guard = POOL.lock().await;
    // Dropping the Arc<Browser> closes CDP; chromiumoxide terminates the launched
    // Chromium child when the Browser it spawned is dropped.
    guard.clear();
}
