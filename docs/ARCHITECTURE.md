# Architecture

CrawMcp lets an MCP client (Claude) crawl URLs it can't fetch directly. The MCP server is a
thin **coordinator**; the heavy lifting (anti-block crawling, real-browser rendering) happens
in a decoupled Rust worker. Data is split by the **Claim-Check** pattern so no component
carries large payloads it shouldn't.

## Components

| Component | Tech | Responsibility |
|---|---|---|
| **MCP server** | TypeScript, `@modelcontextprotocol/sdk` (`src/`) | expose tools; enqueue requests; consume results; own job metadata (Redis); read content (MinIO) |
| **RabbitMQ** | `rabbitmq:3-management` | transport: `crawl.requests` (MCP→worker), `crawl.results` (worker→MCP). Durable queues, persistent messages |
| **Redis** | `redis:7` | job metadata + status, keyed `crawmcp:job:<id>`, TTL'd. Global ID counter. Drives content cleanup via expired-key events |
| **MinIO** | `minio/minio` (S3-compatible) | the only durable home for page content: `crawl-content/crawl/<jobId>`, gzipped |
| **worker-rs** | Rust | consume `crawl.requests`; crawl (multi-strategy HTTP + real-Chromium); write content to MinIO; publish a pointer to `crawl.results` |

All run together via `docker-compose.yml`. The MCP server runs on the host (stdio, launched
by the MCP client) and reaches the published container ports.

## Why Claim-Check

Web pages are large (often 100 KB to MB+). Putting that in:
- **RabbitMQ** → it's transient transport, not storage; large messages hurt throughput and it
  drops the message on ack anyway.
- **Redis** → it's RAM, single-threaded; big values cause latency spikes and OOM risk.

So: **content → MinIO** (cheap object store, gzipped), **pointer + small metadata → Redis**,
**RabbitMQ carries only small messages**. The worker writes content first, then publishes a
pointer; the MCP reads content on demand by `storageKey`.

## End-to-end flow

```
1. Claude → crawl_url(url)
2. MCP: n = INCR crawmcp:job:counter ; jobId = crawl_<n>_<base36 time>
        SET crawmcp:job:<jobId> = {status:"pending", url, createdAt} EX JOB_TTL_SECONDS
        publish {jobId, url, requestedAt, storageKey:"crawl/<jobId>"} → crawl.requests
        return job_id            (returns immediately, non-blocking)

3. worker-rs: consume crawl.requests
        try_scrape(url): run strategies in order until one yields content
        gzip(content) → PutObject MinIO crawl-content/crawl/<jobId> (ContentEncoding: gzip)
        publish {jobId, result:{ok,status,contentType,size,storageKey,encoding}} → crawl.results

4. MCP (background consumer on crawl.results):
        load job from Redis, set status done/error + result pointer, SET (refresh TTL)

5. Claude → crawl_result(job_id)
        read job from Redis:
          pending → "still working"
          error   → error
          done    → GetObject MinIO storageKey, gunzip, return text (truncated to max_length)
```

## Job lifecycle & cleanup

A job's content lives exactly as long as its metadata:

- **TTL-aligned (primary):** `crawmcp:job:<id>` has TTL `JOB_TTL_SECONDS` (default 3600). The
  MCP enables Redis keyspace notifications and subscribes to `__keyevent@*__:expired`; when a
  job key expires it deletes the matching MinIO object `crawl/<id>`. (`storageKey` is
  deterministic, so the listener needs only the key name.)
- **Lifecycle backstop:** the MCP sets a MinIO bucket lifecycle rule expiring `crawl/`
  objects after `CONTENT_BACKSTOP_DAYS` (default 1). This catches anything a missed
  expired-event left behind. (Day granularity, hence "backstop".)
- **Manual:** `crawl_forget(job_id)` deletes both immediately.

Redis expired events are best-effort (a subscriber that's down misses them). The lifecycle
rule is the safety net.

## MCP server internals (`src/`)

- **`index.ts`**: registers the 3 tools, wires the Redis-expiry handler to `deleteContent`,
  ensures the MinIO bucket + lifecycle on startup.
- **`queue.ts`**: RabbitMQ connect/reconnect (producer + `crawl.results` consumer), Redis
  client, `enqueueCrawl` / `getJob` / `deleteJob`, the expired-key listener
  (`setupExpiryListener` → `handleExpired`). Job store keys: `crawmcp:job:<id>`,
  `crawmcp:job:counter`.
- **`storage.ts`**: S3 client (path-style + `WHEN_REQUIRED` checksums for MinIO),
  `getContentText` (GetObject + gunzip), `deleteContent`, `ensureBucket`, `ensureLifecycle`.

## Worker internals (`worker-rs/`)

A Rust multi-strategy anti-block scraper, plus a JS-challenge solver
and a real-Chromium BrowserFetch. The strategy system, anti-bot details, and the BrowserFetch
design are documented in **`docs/ANTI-BOT.md`**. High-level: `try_scrape` runs strategies in
order, treats 401/403/429 as blocked, detects/solves JS interstitials, and falls through to a
real-browser fetch when HTTP strategies can't get content.

## Scaling notes

- Job state is in **shared Redis**, so multiple MCP instances can run; whichever consumes a
  result writes Redis, whichever handles the poll reads Redis. (Untested at scale.)
- `CRAWL_PREFETCH` (default 1) bounds in-flight jobs per worker; scale by running more
  `worker-rs` replicas.
- Egress diversity (for IP-reputation blocks) comes from `ip_pool` (local IPs) or
  `proxy_pool` (upstream proxies). See `docs/ANTI-BOT.md`.
