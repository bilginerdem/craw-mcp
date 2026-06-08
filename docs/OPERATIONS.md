# Operations

Build, run, configure, and troubleshoot CrawMcp.

## Prerequisites

- Node.js ≥ 18 (MCP server), npm
- Docker + Docker Compose (infra + the Rust worker; the worker is built/run only in Docker)

## Build & run

```bash
npm install
npm run build                 # compile MCP → dist/ (bin: dist/index.js)
npm run infra:up              # docker: rabbitmq + redis + minio + worker-rs
npm run crawl -- https://example.com   # drive the MCP end-to-end via stdio client
npm run infra:down            # stop everything
```

After editing Rust:

```bash
docker compose build worker-rs && docker compose up -d worker-rs
```

Refresh the bundled Chromium to the latest Debian build (UA auto-tracks it):

```bash
docker compose build --pull worker-rs && docker compose up -d worker-rs
```

### Consoles
- RabbitMQ management: http://localhost:15672 - guest / guest
- MinIO console: http://localhost:9001 - minioadmin / minioadmin

### Register the MCP with a client
```bash
claude mcp add crawmcp -- node /ABS/PATH/CrawMcp/dist/index.js
```
The MCP server is launched by the client over stdio and connects to the published container
ports. For a non-default deploy, pass env vars to that command (see below).

## Environment variables

### MCP server (`src/`, the Node process)
| Var | Default | Purpose |
|---|---|---|
| `RABBITMQ_URL` | `amqp://guest:guest@localhost:5672` | broker |
| `REDIS_URL` | `redis://localhost:6379` | job metadata store |
| `CRAWL_REQUEST_QUEUE` | `crawl.requests` | must match the worker |
| `CRAWL_RESULT_QUEUE` | `crawl.results` | must match the worker |
| `JOB_TTL_SECONDS` | `3600` | Redis metadata TTL (= content lifetime) |
| `MINIO_ENDPOINT` | `http://localhost:9000` | S3 endpoint (swap for R2/S3) |
| `MINIO_ACCESS_KEY` / `MINIO_SECRET_KEY` | `minioadmin` / `minioadmin` | S3 creds |
| `MINIO_BUCKET` | `crawl-content` | content bucket |
| `S3_REGION` | `us-east-1` | S3 region |
| `CONTENT_BACKSTOP_DAYS` | `1` | MinIO lifecycle expiry backstop |

### Worker (`worker-rs/`, set in `docker-compose.yml` / `.env`)
| Var | Default | Purpose |
|---|---|---|
| `RABBITMQ_URL` | `amqp://guest:guest@rabbitmq:5672` | broker (compose-net host) |
| `CRAWL_REQUEST_QUEUE` / `CRAWL_RESULT_QUEUE` | `crawl.requests` / `crawl.results` | queues |
| `MINIO_ENDPOINT` | `http://minio:9000` | S3 (compose-net host) |
| `MINIO_ACCESS_KEY` / `MINIO_SECRET_KEY` / `MINIO_BUCKET` / `S3_REGION` | minioadmin / minioadmin / crawl-content / us-east-1 | S3 |
| `CHROME_BIN` | `/usr/bin/chromium` | Chromium binary |
| `CHROME_UA` | _(unset)_ | override the auto-resolved User-Agent |
| `WARM_DOMAIN` | _(empty)_ | enables optional CDP warm-up for this domain; empty = off |
| `WARM_REFRESH_SECONDS` | `1200` | warm-up refresh interval |
| `PROXIES` | _(empty)_ | comma/newline list of upstream proxy URLs |
| `PROXIES_FILE` | `/proxies.txt` | file of proxy URLs (one per line), mounted from `worker-rs/proxies.txt` |
| `CRAWL_PREFETCH` | `1` | in-flight jobs per worker |
| `RUST_LOG` | `info` | log level |

## Enabling proxies (currently parked)

1. Put proxies in `worker-rs/proxies.txt` (gitignored), one per line:
   ```
   http://user:pass@host:port
   socks5://user:pass@host2:port
   ```
2. `docker compose up -d worker-rs` (the file is mounted at `/proxies.txt`, `PROXIES_FILE` set).
3. Startup logs `[proxy_pool] N upstream proxy(ies) loaded`; one is chosen per job.

Use a **list of sticky proxies** (each a fixed exit IP). See `docs/ANTI-BOT.md` § proxies.

## Content cleanup (how data is reaped)

Content lifetime = job metadata lifetime:
- Redis `crawmcp:job:<id>` expires after `JOB_TTL_SECONDS` → the MCP's keyspace listener deletes
  the MinIO object `crawl/<id>`.
- MinIO lifecycle rule expires `crawl/` objects after `CONTENT_BACKSTOP_DAYS` (safety net).
- `crawl_forget(job_id)` deletes both on demand.

## Troubleshooting

| Symptom | Check |
|---|---|
| `crawl_url` returns "RabbitMQ/Redis not connected" | infra up? `docker compose ps`; ports 5672/6379/9000 reachable |
| `crawl_result` stuck on `pending` | worker logs `docker compose logs -f worker-rs`; is it consuming? did it publish to `crawl.results`? |
| content looks like a block page | worker should mark blocks as 403; check `SUCCESS ... strategie=`. `BrowserFetch` means the real browser ran |
| BrowserFetch fails / empty | is Chromium present (`CHROME_BIN`)? container has `chromium` + `fonts-liberation`; `--no-sandbox` is required as root |
| UA looks like `HeadlessChrome` | shouldn't happen. UA is resolved at startup; check the `user-agent:` startup log |
| site still blocked by anti-bot | likely IP reputation/rate at scale, so enable proxies (above). For HTML walls, confirm BrowserFetch ran |
| `cargo build` warnings | keep it warning-free; remove dead code (don't `#[allow]`) |

Useful:
```bash
docker compose logs -f worker-rs          # crawl strategy logs (SUCCESS/FAILED ... strategie=)
docker compose exec redis redis-cli keys 'crawmcp:job:*'
# inspect a stored object:
docker compose exec minio sh -c 'mc alias set local http://localhost:9000 minioadmin minioadmin >/dev/null 2>&1; mc ls local/crawl-content/crawl/'
```

## Publishing as an npm package (not done yet)

`package.json` is mostly ready (name, version 0.3.0, bin, files, keywords, author, license MIT,
`type: module`). Before `npm publish`:
- add a `LICENSE` file matching the `license` field,
- set `repository` (and optionally `homepage`),
- `npm pack` and verify `dist/` + `README.md` are included and `dist/index.js` keeps its shebang.
