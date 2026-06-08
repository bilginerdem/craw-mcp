# Anti-bot crawling (worker-rs)

How `worker-rs` actually gets pages past blocks. This is the most battle-tested part of the
system. The case study at the end explains *why* each piece exists.

## Strategy orchestrator

`try_scrape(url)` (`worker-rs/src/scraper/mod.rs`):

1. Pick egress: a rotating local IP (`ip_pool`) or an upstream proxy (`proxy_pool`, if
   configured).
2. Inject any cached Cloudflare cookies/fingerprint headers for this IP+host.
3. Run strategies in `DEFAULT_ORDER` until one returns content:
   `TlsClient → BrowserFetch → AzureTlsClient → ReqHTTP → GHTTP → HTTPWithFingerprint →
   NetHTTPWithTLSProfile → FastHTTP`.
4. A strategy returning `401/403/429` is "blocked" → try the next.
5. A 200 that is a **JS interstitial** is handled specially (below): solve, else soft-fail
   to the next strategy.
6. If everything is blocked and the body looks like a real Cloudflare challenge, optionally
   solve it in a browser (CDP) and retry once with the TLS client.

### HTTP strategies (`strategies.rs`)

All unify on **`wreq`** (a reqwest fork with BoringSSL **JA3/JA4/HTTP2 browser emulation**:
`Emulation::Chrome*`, Firefox, Safari, Edge). Each strategy is a distinct fingerprint + header
set. The TLS fingerprint is what beats
"network security" checks that flag non-browser clients.

Egress binding: `local_address(ip)` for local-IP rotation, or `.proxy(wreq::Proxy::all(url))`
for an upstream proxy. The JA3/JA4 fingerprint is preserved end-to-end through a proxy's
CONNECT tunnel, so you get **browser fingerprint + proxy IP** together.

### JS-challenge solver (`strategies.rs::try_solve_js_challenge`)

Some sites serve an **HTTP 200** "please wait for verification" page
with a tiny form whose `solution` is just a nonce concatenated with itself:

```html
<form method="GET" action="/path/"><input name="solution"><input name="js_challenge" value="1"></form>
<script>... n = await (async e=>e+e)("NONCE"); solution.value=n; form.requestSubmit();</script>
```

Because that page is 200, the orchestrator would otherwise treat it as success. Instead:
`is_js_challenge` detects it, `try_solve_js_challenge` extracts the nonce, builds
`?solution=<nonce><nonce>&js_challenge=1`, and resubmits on the **same fingerprinted client**
(the challenge cookie carries via `cookie_store`). If that yields real content, return it;
otherwise **soft-fail** so the next strategy (and ultimately BrowserFetch) gets a turn.

This trivial solve passes the *interstitial* but not always the *follow-up* bot block. That's
what BrowserFetch is for.

## BrowserFetch: the key to JS/anti-bot HTML walls

`browser.rs::try_browser_fetch` spawns a **fresh headless Chromium subprocess per fetch**:

```
chromium --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage \
  --disable-blink-features=AutomationControlled --user-agent=<resolved UA> \
  --virtual-time-budget=20000 --dump-dom <url>   [--proxy-server=<proxy> if set]
```

It captures the fully-rendered DOM (Chromium runs the page's JS, including the interstitial's
form auto-submit and the subsequent navigation). Block/interstitial markers in the result
("network security", "you've been blocked", "Whoa there", "Please wait for verification",
Cloudflare markers) are mapped to status 403 so a block page is never stored as content.

**Why a subprocess and not CDP?** chromiumoxide (driving Chrome over the DevTools Protocol)
is itself detectable by anti-bot scripts. The *same* Chromium binary passes a protected site
when run standalone via `--dump-dom`, but gets the block page when driven over a live CDP session. The
one-shot subprocess has no persistent automation session to fingerprint.

> chromiumoxide is still a dependency, used **only** by the optional CF-challenge solver
> (`solve_cf_challenge`) and warm-up (`warm_browser_for_ip`, off unless `WARM_DOMAIN` set).
> These are candidates for removal.

## User-Agent resolution (`browser.rs::resolve_user_agent`)

A stale or mismatched UA is itself a bot tell (and the headless default leaks
`HeadlessChrome`). At startup the worker resolves the UA in priority order:

1. `CHROME_UA` env (explicit override), else
2. **latest stable Chrome major from Google's keyless version API**
   (`versionhistory.googleapis.com/v1/chrome/platforms/linux/channels/stable/versions`) →
   `Chrome/<major>.0.0.0` Linux UA, else
3. the installed Chromium's own `--version` major, else
4. a hardcoded fallback.

If the bundled Chromium is behind the API's latest, it logs a WARN suggesting
`docker compose build --pull worker-rs` (refreshes the Debian `chromium` package; the UA then
auto-tracks it).

## IP diversity & proxies

- **`ip_pool.rs`**: discovers the host's local interface IPs, maps each to its public IP via
  ipify, hands them out round-robin. Only useful with multiple public IPs.
- **`proxy_pool.rs`**: upstream proxy rotation. Set `PROXIES` (comma/newline list) or
  `PROXIES_FILE` (one URL per line: `http://user:pass@host:port`, `socks5://...`). One proxy
  is chosen **per job** (so a JS-challenge's fetch + resubmit share one exit IP + cookie jar)
  and used by both the HTTP strategies and BrowserFetch. **Currently parked**: no proxies
  configured. `worker-rs/proxies.txt` is an empty gitignored placeholder mounted at
  `/proxies.txt`. Prefer a **list of sticky residential proxies** (each = a fixed exit IP). A
  single rotating gateway that changes IP per-connection can break the challenge↔solution
  pairing unless you use sticky sessions.

## Design rationale

Why the layers are ordered the way they are:

1. Many sites return real content to a good TLS fingerprint over plain HTTP, so the HTTP
   strategies run first (cheap and fast).
2. Some sites return an HTTP 200 "please wait for verification" interstitial instead of the
   page. The analytical JS-solve clears the interstitial, but the resubmit can still hit a
   403 "network security" block from every HTTP strategy on the same IP.
3. That block is usually a headless-fingerprint problem, not an IP problem. The
   `HeadlessChrome` UA token and a live CDP session are both detectable, while a standalone
   `chromium --dump-dom` from the same IP returns the full page.
4. So the fix is a real UA plus a subprocess BrowserFetch with no live CDP. That clears both
   the JS interstitial and the fingerprint block.

**Takeaway:** for JS/anti-bot HTML walls the lever is *looking like a real browser* (real UA,
no automation tells, a real render), not the IP. For **rate/reputation** blocks at scale you
still want proxy rotation (parked, ready to enable).
