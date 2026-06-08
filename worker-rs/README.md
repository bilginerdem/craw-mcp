# crawmcp-worker (worker-rs)

The **production crawler worker** for [CrawMcp](../README.md). A Rust multi-strategy
anti-block scraper, wired into CrawMcp's RabbitMQ + MinIO **Claim-Check** pipeline. It does
no site-specific parsing; it just fetches the raw page through whichever strategy gets past
the block. The browser layer uses **real Chromium**.

## What it does

```
crawl.requests {jobId,url,storageKey}  ──▶  try_scrape(url) ──▶ HTML
                                                              │
                                          gzip ──▶ MinIO (crawl-content/<storageKey>)
                                                              │
crawl.results {jobId, result:{ok,status,contentType,size,storageKey,encoding}}  ◀──┘
```

This is the contract in `../src/queue.ts` (and the minimal `../worker/example-worker.mjs`
reference), so the TypeScript MCP needs **no changes**. Point it at the same RabbitMQ/MinIO.

## The strategy system

`try_scrape` (`src/scraper/mod.rs`) assigns an outbound IP (or an upstream proxy), injects
cached Cloudflare cookies, runs strategies in order, and treats `401/403/429` as "blocked".
Two extra anti-block layers sit on top:

- **JS-challenge solver** (`strategies.rs`): a "please wait for verification" interstitial
  (HTTP 200) is detected and solved analytically (`solution = nonce·nonce`, resubmitted on
  the same fingerprinted client); if that doesn't yield content the request falls through to
  the next strategy instead of returning the interstitial.
- **BrowserFetch** renders the page in a **real headless Chromium**.

Default order: `TlsClient → BrowserFetch → AzureTlsClient → ReqHTTP → GHTTP → HTTPWithFingerprint
→ NetHTTPWithTLSProfile → FastHTTP`. The HTTP strategies unify on
[`wreq`](https://github.com/0x676e67/wreq) (a reqwest fork with BoringSSL JA3/JA4/HTTP2 browser
emulation), kept distinct via emulation profile + headers:

| Strategy (registry name) | Rust implementation |
|---|---|
| `RealHTTP` → "TlsClient" | wreq + `Emulation::Chrome*` |
| `BrowserFetch` | subprocess `chromium --dump-dom` (fresh process per fetch) |
| `TLSClient` → "AzureTlsClient" | wreq, emulation chosen by UA |
| `ReqHTTP` | wreq, random emulation |
| `GHTTP` | wreq + device/geo headers (2xx-only) |
| `HTTPWithFingerprint` | wreq + fixed Chrome headers |
| `NetHTTPWithTLSProfile` | wreq + basic headers |
| `FastHTTP` | wreq + manual redirect |
| `MultiHTTP` | wreq, random emulation + device/geo |

Egress: each HTTP strategy either binds the rotating local IP (`wreq` `local_address`, via
`ip_pool.rs`) or routes through an upstream proxy (`proxy_pool.rs`, when `PROXIES`/`PROXIES_FILE`
is set). The TLS/JA3 fingerprint is preserved end-to-end through a proxy's CONNECT tunnel.

### Browser layer (`browser.rs`)

- **BrowserFetch** (the path that beats JS/anti-bot HTML walls): spawns a **fresh
  `chromium --dump-dom` subprocess per fetch**. A long-lived CDP-driven browser is itself
  detectable by anti-bot scripts, so CDP is deliberately avoided here. The User-Agent is
  resolved at startup (latest stable Chrome from Google's version API → installed Chromium →
  fallback; `CHROME_UA` overrides) so it never leaks "HeadlessChrome".
- **Optional CDP layer** (chromiumoxide): `solve_cf_challenge` and `warm_browser_for_ip` use a
  persistent browser only for the Cloudflare-challenge solver and session warm-up. Warm-up runs
  **only when `WARM_DOMAIN` is set** (off by default).

### Source layout

```
src/main.rs                       worker entry + graceful shutdown
src/config.rs                     env config
src/queue.rs                      RabbitMQ consume/publish (lapin)
src/storage.rs                    MinIO gzip PutObject (aws-sdk-s3)
src/scraper/mod.rs                Options, ScrapeResult, Strategy, try_scrape
src/scraper/strategies.rs         HTTP strategies (wreq) + JS-challenge solver
src/scraper/browser.rs            BrowserFetch (chromium --dump-dom) + optional CDP
src/scraper/profiles.rs           device/geo tables + header builders
src/scraper/ip_pool.rs            local/public IP discovery + round-robin
src/scraper/proxy_pool.rs         upstream proxy rotation (PROXIES/PROXIES_FILE)
src/scraper/cloudflare.rs         CF cookie cache + detection + injection
src/scraper/session_harvester.rs  optional warm-up (off unless WARM_DOMAIN set)
```

## Run

The whole stack (RabbitMQ + Redis + MinIO + this worker) runs via Docker from the CrawMcp root:

```bash
cd .. && npm run infra:up          # builds + starts everything incl. worker-rs
docker compose build --pull worker-rs   # rebuild to pick up the latest Debian chromium
```

Standalone (needs a local Chromium at `CHROME_BIN`, default `/usr/bin/chromium`):

```bash
cargo run
```

Config is via env (see `.env.example`): `RABBITMQ_URL`, `CRAWL_REQUEST_QUEUE`/`CRAWL_RESULT_QUEUE`,
`MINIO_ENDPOINT`/`MINIO_ACCESS_KEY`/`MINIO_SECRET_KEY`/`MINIO_BUCKET`, `S3_REGION`, `WARM_DOMAIN`,
`WARM_REFRESH_SECONDS`, `CHROME_BIN`, `CHROME_UA` (optional override),
`PROXIES`/`PROXIES_FILE` (optional upstream proxy rotation), `CRAWL_PREFETCH`, `RUST_LOG`.

## Verified

`cargo build` is clean (no warnings). End-to-end against live infra: HTTP strategies fetch
`example.com` / `news.ycombinator.com` / Wikipedia and gzip them into MinIO. For sites behind
a JS "please wait" interstitial plus a bot-fingerprint block, the HTTP strategies soft-fail
and **BrowserFetch returns the real rendered HTML**.

## Notes on fidelity

- Site-specific HTML/JSON *parsing* is dropped; BrowserFetch returns raw rendered HTML.
- `Accept-Encoding` is left to wreq so responses are auto-decompressed; other headers are verbatim.
- Worker request options follow redirects and store the final page; geo/country are left empty
  so the geo-aware strategies randomise.
