//! Device / geo profiles and header builders.
//!
//! Data tables and helpers for realistic request fingerprints: desktop/mobile/
//! tablet profiles, geo profiles, randomized client IPs, realistic header sets,
//! User-Agent / Sec-CH-UA construction, and platform/device detection.
//!
//! The dead `GeoSpoofConfig`/`getGeoSpoofConfig` table (only referenced by the
//! commented-out `tryGeoSpoofing`) is intentionally not ported.

use rand::RngExt;
use rand::seq::IndexedRandom;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct DeviceProfile {
    pub user_agent: String,
    pub headers: HashMap<String, String>,
    #[allow(dead_code)]
    pub supports_http2: bool,
    #[allow(dead_code)]
    pub viewport: String,
}

fn h(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Desktop device profile (getDesktopProfile).
pub fn desktop_profile() -> DeviceProfile {
    DeviceProfile {
        user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36".to_string(),
        headers: h(&[
            ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8"),
            ("Accept-Language", "en-US,en;q=0.9"),
            ("Accept-Encoding", "gzip, deflate, br"),
            ("sec-ch-ua", "\"Not_A Brand\";v=\"8\", \"Chromium\";v=\"120\", \"Google Chrome\";v=\"120\""),
            ("sec-ch-ua-mobile", "?0"),
            ("sec-ch-ua-platform", "\"Windows\""),
            ("sec-fetch-dest", "document"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-site", "none"),
            ("sec-fetch-user", "?1"),
            ("upgrade-insecure-requests", "1"),
        ]),
        supports_http2: true,
        viewport: "1920x1080".to_string(),
    }
}

/// Mobile device profile (getMobileProfile).
pub fn mobile_profile() -> DeviceProfile {
    DeviceProfile {
        user_agent: "Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1".to_string(),
        headers: h(&[
            ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            ("Accept-Language", "en-US,en;q=0.9"),
            ("Accept-Encoding", "gzip, deflate, br"),
            ("sec-fetch-dest", "document"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-site", "none"),
            ("sec-fetch-user", "?1"),
            ("upgrade-insecure-requests", "1"),
        ]),
        supports_http2: true,
        viewport: "375x812".to_string(),
    }
}

/// Tablet device profile (getTabletProfile).
pub fn tablet_profile() -> DeviceProfile {
    DeviceProfile {
        user_agent: "Mozilla/5.0 (iPad; CPU OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1".to_string(),
        headers: h(&[
            ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            ("Accept-Language", "en-US,en;q=0.9"),
            ("Accept-Encoding", "gzip, deflate, br"),
            ("sec-fetch-dest", "document"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-site", "none"),
            ("sec-fetch-user", "?1"),
            ("upgrade-insecure-requests", "1"),
        ]),
        supports_http2: true,
        viewport: "768x1024".to_string(),
    }
}

pub fn device_profile(device: &str) -> DeviceProfile {
    match device {
        "mobile" => mobile_profile(),
        "tablet" => tablet_profile(),
        _ => desktop_profile(),
    }
}

/// Live subset of getGeoProfile: only Accept-Language and Timezone are consumed
/// (by the GHTTP/MultiHTTP strategies). Returns (accept_language, timezone).
pub fn geo_profile(location: &str) -> (&'static str, &'static str) {
    match location {
        "US" => ("en-US,en;q=0.9", "America/New_York"),
        "GB" => ("en-GB,en;q=0.9", "Europe/London"),
        "EU" => ("en-GB,en;q=0.9,de;q=0.8", "Europe/London"),
        "TR" => ("tr-TR,tr;q=0.9,en;q=0.8", "Europe/Istanbul"),
        "JP" => ("ja-JP,ja;q=0.9,en;q=0.8", "Asia/Tokyo"),
        "CN" => ("zh-CN,zh;q=0.9,en;q=0.8", "Asia/Shanghai"),
        "DE" => ("de-DE,de;q=0.9,en;q=0.8", "Europe/Berlin"),
        "FR" => ("fr-FR,fr;q=0.9,en;q=0.8", "Europe/Paris"),
        "IT" => ("it-IT,it;q=0.9,en;q=0.8", "Europe/Rome"),
        "ES" => ("es-ES,es;q=0.9,en;q=0.8", "Europe/Madrid"),
        "PL" => ("pl-PL,pl;q=0.9,en;q=0.8", "Europe/Warsaw"),
        "SE" => ("sv-SE,sv;q=0.9,en;q=0.8", "Europe/Stockholm"),
        "IN" => ("en-IN,en;q=0.9,hi;q=0.8", "Asia/Kolkata"),
        "RU" => ("ru-RU,ru;q=0.9,en;q=0.8", "Europe/Moscow"),
        "BR" => ("pt-BR,pt;q=0.9,en;q=0.8", "America/Sao_Paulo"),
        "MX" => ("es-MX,es;q=0.9,en;q=0.8", "America/Mexico_City"),
        "AE" => ("ar-AE,ar;q=0.9,en;q=0.8", "Asia/Dubai"),
        "SA" => ("ar-SA,ar;q=0.9,en;q=0.8", "Asia/Riyadh"),
        "EG" => ("ar-EG,ar;q=0.9,en;q=0.8", "Africa/Cairo"),
        "ZA" => ("en-ZA,en;q=0.9", "Africa/Johannesburg"),
        "TH" => ("th-TH,th;q=0.9,en;q=0.8", "Asia/Bangkok"),
        "VN" => ("vi-VN,vi;q=0.9,en;q=0.8", "Asia/Ho_Chi_Minh"),
        "SG" => ("en-SG,en;q=0.9,zh;q=0.8", "Asia/Singapore"),
        "ID" => ("id-ID,id;q=0.9,en;q=0.8", "Asia/Jakarta"),
        "AZ" => ("az-Latn-AZ,az;q=0.9,en;q=0.8,tr;q=0.7", "Asia/Baku"),
        "RO" => ("ro-RO,ro;q=0.9,en;q=0.8", "Europe/Bucharest"),
        // Default US profile (matches Go fallback).
        _ => ("en-US,en;q=0.9", "America/New_York"),
    }
}

/// generateRandomIP: country-based IP ranges, last two octets randomised.
pub fn generate_random_ip(country_code: &str) -> String {
    let ranges: &[&str] = match country_code {
        "US" => &["8.8.8.0", "73.0.0.0", "24.0.0.0", "173.252.0.0"],
        "GB" => &["81.2.69.0", "86.1.0.0", "90.155.0.0", "94.75.0.0"],
        "DE" => &["85.25.0.0", "89.247.0.0", "91.97.0.0", "93.104.0.0"],
        "JP" => &["126.0.0.0", "210.188.0.0", "219.117.0.0", "222.7.0.0"],
        "CN" => &["58.240.0.0", "116.255.0.0", "124.172.0.0", "221.176.0.0"],
        "AU" => &["1.128.0.0", "14.1.0.0", "27.50.0.0", "103.7.0.0"],
        "TR" => &["81.212.0.0", "188.38.0.0", "31.177.224.0", "149.0.224.0"],
        "AE" => &["94.200.0.0", "5.36.0.0", "176.204.0.0"],
        "FR" => &["80.10.0.0", "90.0.0.0", "82.120.0.0"],
        "IT" => &["93.32.0.0", "95.224.0.0", "151.0.0.0"],
        "ID" => &["36.72.0.0", "110.136.0.0", "114.4.0.0"],
        "SG" => &["58.185.0.0", "116.86.0.0", "103.1.0.0"],
        "SA" => &["2.88.0.0", "5.208.0.0", "188.48.0.0"],
        "EG" => &["41.32.0.0", "197.32.0.0", "156.192.0.0"],
        "ZA" => &["105.224.0.0", "41.0.0.0", "197.80.0.0"],
        "TH" => &["27.55.0.0", "49.48.0.0", "171.96.0.0"],
        "VN" => &["113.160.0.0", "117.0.0.0", "125.212.0.0"],
        "PL" => &["83.0.0.0", "89.64.0.0", "91.192.0.0"],
        "ES" => &["83.32.0.0", "88.0.0.0", "90.160.0.0"],
        "SE" => &["81.224.0.0", "85.224.0.0", "90.224.0.0"],
        "AZ" => &["5.197.0.0", "31.170.224.0", "185.72.0.0"],
        "MX" => &["189.128.0.0", "187.128.0.0", "201.96.0.0"],
        "BR" => &["177.0.0.0", "179.0.0.0", "200.128.0.0"],
        "IN" => &["49.32.0.0", "103.48.0.0", "106.192.0.0"],
        "RU" => &["5.18.0.0", "31.132.0.0", "46.146.0.0"],
        "RO" => &["82.76.0.0", "86.120.0.0", "188.24.0.0"],
        _ => &["8.8.8.0", "73.0.0.0", "24.0.0.0", "173.252.0.0"], // US fallback
    };
    let mut rng = rand::rng();
    let base = ranges.choose(&mut rng).copied().unwrap_or("8.8.8.0");
    let mut parts: Vec<String> = base.split('.').map(|s| s.to_string()).collect();
    if parts.len() == 4 {
        parts[2] = rng.random_range(0..255).to_string();
        parts[3] = (1 + rng.random_range(0..254)).to_string(); // exclude 0 and 255
    }
    parts.join(".")
}

pub fn default_user_agents() -> Vec<String> {
    vec![
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36".to_string(),
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36".to_string(),
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:121.0) Gecko/20100101 Firefox/121.0".to_string(),
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:121.0) Gecko/20100101 Firefox/121.0".to_string(),
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Safari/605.1.15".to_string(),
    ]
}

/// pickUserAgent: random from the provided list, falling back to defaults.
pub fn pick_user_agent(user_agents: &[String]) -> String {
    let mut rng = rand::rng();
    if user_agents.is_empty() {
        let defaults = default_user_agents();
        return defaults.choose(&mut rng).cloned().unwrap_or_default();
    }
    user_agents.choose(&mut rng).cloned().unwrap_or_default()
}

/// getRealisticHeaders: browser-like header set keyed off a chosen UA.
pub fn realistic_headers(user_agents: &[String]) -> HashMap<String, String> {
    let ua = pick_user_agent(user_agents);
    let mut headers = h(&[
        (
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
        ),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("Accept-Encoding", "gzip, deflate, br"),
        ("Connection", "keep-alive"),
        ("Upgrade-Insecure-Requests", "1"),
        ("Cache-Control", "max-age=0"),
        ("sec-fetch-dest", "document"),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-site", "none"),
        ("sec-fetch-user", "?1"),
    ]);
    headers.insert("User-Agent".to_string(), ua.clone());
    if ua.contains("Chrome") {
        headers.insert(
            "sec-ch-ua".to_string(),
            "\"Not_A Brand\";v=\"8\", \"Chromium\";v=\"120\", \"Google Chrome\";v=\"120\""
                .to_string(),
        );
        headers.insert("sec-ch-ua-mobile".to_string(), "?0".to_string());
        headers.insert("sec-ch-ua-platform".to_string(), "\"Windows\"".to_string());
    }
    headers
}

pub fn build_sec_ch_ua(ua: &str) -> String {
    if ua.contains("Chrome") || ua.contains("Chromium") || ua.contains("Edg/") {
        "\"Not_A Brand\";v=\"8\", \"Chromium\";v=\"120\", \"Google Chrome\";v=\"120\"".to_string()
    } else if ua.contains("Firefox") {
        "\"Not_A Brand\";v=\"8\", \"Firefox\";v=\"121\"".to_string()
    } else {
        "\"Not_A Brand\";v=\"8\", \"Chromium\";v=\"120\"".to_string()
    }
}

pub fn device_is_mobile(device: &str) -> &'static str {
    if device == "mobile" { "?1" } else { "?0" }
}

pub fn build_sec_ch_platform(device: &str) -> &'static str {
    match device {
        "mobile" => "\"Android\"",
        "tablet" => "\"iPad\"",
        _ => "\"Windows\"",
    }
}

/// BrowserName: classify a UA string into a coarse browser family. Used by the
/// AzureTlsClient strategy to choose an emulation profile (mirrors azuretls).
pub fn browser_name(ua: &str) -> &'static str {
    if ua.is_empty() {
        return "Unknown";
    }
    let l = ua.to_lowercase();
    if l.contains("bot") || l.contains("crawl") || l.contains("spider") || l.contains("slurp") {
        return "Bot/Crawler";
    }
    if l.contains("msie") || l.contains("trident/") {
        return "Internet Explorer";
    }
    if l.contains("edg/") || l.contains("edge/") {
        return "Microsoft Edge";
    }
    if l.contains("samsungbrowser") {
        return "Samsung Internet";
    }
    if l.contains("opr/") || l.contains("opera") {
        return "Opera";
    }
    if l.contains("firefox") || l.contains("fxios") {
        return "Firefox";
    }
    if l.contains("crios")
        || (l.contains("chrome") && !l.contains("chromium"))
        || l.contains("chromium")
    {
        return "Chrome";
    }
    if l.contains("safari") && !l.contains("android") {
        return "Safari";
    }
    if l.contains("mobile") {
        return "Mobile Browser";
    }
    if l.contains("mozilla") {
        return "Mozilla-based";
    }
    "Unknown"
}
