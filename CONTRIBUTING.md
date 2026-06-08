# Contributing to CrawMcp

Thanks for your interest! CrawMcp is two decoupled halves connected by a message contract,
so you can work on either side without touching the other.

## Project layout

- `src/*.ts`: the **MCP server** (TypeScript): tools, RabbitMQ producer, result consumer,
  Redis job store, MinIO read.
- `worker-rs/`: the production **crawler** (Rust): consumes requests, crawls, writes content
  to MinIO, publishes pointers.
- They communicate **only** via the message contract. See `docs/MESSAGE-CONTRACT.md`. Any
  worker honoring it works with the MCP unchanged.

## Develop

```bash
npm install && npm run build          # build the MCP server (dist/)
npm run infra:up                      # docker: rabbitmq + redis + minio + worker-rs
npm run crawl -- https://example.com  # drive it end-to-end
docker compose build worker-rs        # rebuild the Rust worker after changes
npm run infra:down                    # stop everything
```

`worker-rs` is built/run **only** in Docker (needs Chromium plus a BoringSSL toolchain).

## Conventions

- **`cargo build` must be warning-free.** Remove dead code rather than `#[allow]`.
- **MCP tool `inputSchema` is a Zod raw shape** (`{ url: z.string().url() }`), not
  `z.object({...})`. Don't "fix" it.
- **The codebase and user-facing strings are in English.**
- **Never commit secrets.** `worker-rs/proxies.txt` and `.env` files are gitignored. Use the
  `.example` templates.
- See `docs/ARCHITECTURE.md` for more architecture notes and non-obvious gotchas.

## Licensing

CrawMcp is licensed under **AGPL-3.0-only** (see `LICENSE`). By contributing, you agree your
contributions are licensed under the same terms. Note `worker-rs` statically links the
GPL-3.0 crate `wreq-util`; AGPL-3.0 is compatible with this.

## Pull requests

- Keep changes focused; describe what changed and why.
- For `worker-rs` changes, confirm `cargo build` is warning-free and an end-to-end crawl still
  works (`npm run crawl -- <url>` against `npm run infra:up`).
