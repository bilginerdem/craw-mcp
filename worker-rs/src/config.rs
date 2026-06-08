//! Runtime configuration, read from environment variables.
//!
//! Mirrors the CrawMcp TypeScript side (`src/queue.ts`, `src/storage.ts`,
//! `worker/example-worker.mjs`) so this Rust worker plugs into the exact same
//! RabbitMQ + MinIO Claim-Check pipeline.

use std::time::Duration;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Load upstream proxy URLs from `PROXIES` (inline, comma/newline/semicolon
/// separated) and/or `PROXIES_FILE` (one per line, `#` comments ignored).
fn load_proxies() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let inline = std::env::var("PROXIES").unwrap_or_default();
    for p in inline.split([',', '\n', ';']) {
        let p = p.trim();
        if !p.is_empty() {
            out.push(p.to_string());
        }
    }
    if let Ok(path) = std::env::var("PROXIES_FILE")
        && let Ok(content) = std::fs::read_to_string(&path)
    {
        for line in content.lines() {
            let p = line.trim();
            if !p.is_empty() && !p.starts_with('#') {
                out.push(p.to_string());
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Config {
    // RabbitMQ
    pub rabbitmq_url: String,
    pub request_queue: String,
    pub result_queue: String,

    // MinIO / S3
    pub minio_endpoint: String,
    pub minio_access_key: String,
    pub minio_secret_key: String,
    pub minio_bucket: String,
    pub s3_region: String,

    // Worker behaviour
    pub warm_domain: String,
    pub warm_refresh: Duration,
    /// Path to the Chromium binary. Used two ways: a fresh `--dump-dom`
    /// subprocess per fetch (BrowserFetch strategy, anti-bot), and via CDP
    /// (chromiumoxide) for the optional CF-challenge solver / session warm-up.
    pub chrome_bin: String,
    /// How many jobs to process concurrently (RabbitMQ prefetch). The reference
    /// worker uses 1; we keep that default so ordering/back-pressure matches.
    pub prefetch: u16,
    /// Upstream proxy URLs for rotation (from PROXIES / PROXIES_FILE). Empty =
    /// none → fall back to local-IP binding.
    pub proxies: Vec<String>,
}

impl Config {
    pub fn from_env() -> Self {
        let warm_refresh_secs: u64 = env_or("WARM_REFRESH_SECONDS", "1200")
            .parse()
            .unwrap_or(1200);

        Config {
            rabbitmq_url: env_or("RABBITMQ_URL", "amqp://guest:guest@localhost:5672"),
            request_queue: env_or("CRAWL_REQUEST_QUEUE", "crawl.requests"),
            result_queue: env_or("CRAWL_RESULT_QUEUE", "crawl.results"),

            minio_endpoint: env_or("MINIO_ENDPOINT", "http://localhost:9000"),
            minio_access_key: env_or("MINIO_ACCESS_KEY", "minioadmin"),
            minio_secret_key: env_or("MINIO_SECRET_KEY", "minioadmin"),
            minio_bucket: env_or("MINIO_BUCKET", "crawl-content"),
            s3_region: env_or("S3_REGION", "us-east-1"),

            // Empty WARM_DOMAIN (the default) disables browser warm-up entirely;
            // the HTTP strategies still run. Set it to a domain to pre-harvest
            // that domain's cookies/fingerprint via the browser before consuming.
            warm_domain: env_or("WARM_DOMAIN", ""),
            warm_refresh: Duration::from_secs(warm_refresh_secs),
            chrome_bin: env_or("CHROME_BIN", "/usr/bin/chromium"),
            prefetch: env_or("CRAWL_PREFETCH", "1").parse().unwrap_or(1),
            proxies: load_proxies(),
        }
    }
}
