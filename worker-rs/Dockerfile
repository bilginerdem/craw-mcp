# ── Builder ────────────────────────────────────────────────────────────────
# wreq's TLS backend is BoringSSL (boring-sys2): needs cmake + go + clang.
FROM rust:1.94-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
        cmake golang-go clang libclang-dev perl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Cache the (heavy) dependency build in its own layer: build a dummy bin first
# so a source-only change doesn't recompile BoringSSL + all crates.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs \
    && cargo build --release \
    && rm -rf src

# Now build the real binary.
COPY src ./src
RUN touch src/main.rs && cargo build --release

# ── Runtime ──────────────────────────────────────────────────────────────────
FROM debian:bookworm-slim

# Real Chromium for the browser layer: chromiumoxide launches & drives it over
# CDP (replaces the from-scratch obscura engine, which couldn't complete some
# JS challenges). Debian's `chromium` lands at /usr/bin/chromium with its libs.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates libstdc++6 chromium fonts-liberation \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/crawmcp-worker /usr/local/bin/crawmcp-worker

ENTRYPOINT ["crawmcp-worker"]
