#!/usr/bin/env node
/**
 * CrawMcp client CLI. Starts the MCP server (dist/index.js) over stdio,
 * queues the given URLs with crawl_url and waits for the result with crawl_result.
 * Does the same thing a real MCP client does.
 *
 * Usage:
 *   node scripts/crawl.mjs <url> [url2 ...]
 *   node scripts/crawl.mjs --full <url>        # show more content without trimming
 */
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let args = process.argv.slice(2);
const full = args.includes("--full");
args = args.filter((a) => a !== "--full");
const max = full ? 4000 : 800;

if (args.length === 0) {
  console.error("usage: node scripts/crawl.mjs [--full] <url> [url2 ...]");
  process.exit(1);
}

const transport = new StdioClientTransport({ command: "node", args: ["dist/index.js"] });
const client = new Client({ name: "crawl-cli", version: "1.0.0" });
await client.connect(transport);

for (const url of args) {
  console.log(`\n=== ${url} ===`);
  const enq = await client.callTool({ name: "crawl_url", arguments: { url } });
  const m = enq.content[0].text.match(/crawl_\d+_[a-z0-9]+/);
  if (!m) {
    console.log("crawl_url failed:\n" + enq.content[0].text);
    continue;
  }
  const jobId = m[0];

  const started = Date.now();
  const deadlineMs = 120000;
  let out = "(timeout)";
  while (Date.now() - started < deadlineMs) {
    const r = await client.callTool({
      name: "crawl_result",
      arguments: { job_id: jobId, max_length: max },
    });
    const t = r.content[0].text;
    if (!t.startsWith("⏳")) {
      out = t;
      break;
    }
    await sleep(1500);
  }
  const secs = ((Date.now() - started) / 1000).toFixed(1);
  console.log(`[${jobId} · ${secs}s]`);
  console.log(out);
}

await client.close();
process.exit(0);
