#!/usr/bin/env node
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";
import {
  initQueue,
  enqueueCrawl,
  getJob,
  deleteJob,
  isRabbitConnected,
  isRedisConnected,
} from "./queue.js";
import {
  ensureBucket,
  ensureLifecycle,
  getContentText,
  deleteContent,
} from "./storage.js";

/**
 * CrawMcp: URL-crawling MCP server.
 *
 * Idea: the model (Claude) can't request most sites directly. Instead it gives
 * the URL to this MCP. The MCP writes it to RabbitMQ. A separate real browser
 * (Chrome) worker takes it from the queue, opens the page, and writes the
 * content back to the result queue. The MCP reads it and returns it to the model.
 *
 *   crawl_url(url)        -> writes to the queue, returns a job_id immediately
 *   crawl_result(job_id)  -> pending / page content / error
 */

const server = new McpServer({
  name: "crawmcp",
  version: "0.3.0",
});

server.registerTool(
  "crawl_url",
  {
    title: "Crawl URL (via Chrome worker)",
    description:
      "Use this tool to fetch the content of a web page. It writes the URL to " +
      "a queue (RabbitMQ). A separate real browser (Chrome) worker opens the " +
      "page and sends the content back. This is how you fetch pages you can't " +
      "reach directly or that are blocked. It returns a job_id IMMEDIATELY. " +
      "Get the content by passing this job_id to the `crawl_result` tool.",
    inputSchema: {
      url: z
        .string()
        .url()
        .describe("Full URL of the page to crawl (http/https)."),
    },
  },
  async ({ url }) => {
    try {
      const job = await enqueueCrawl(url);
      return {
        content: [
          {
            type: "text",
            text:
              `🕸️ Crawl queued.\njob_id: ${job.id}\nurl: ${url}\n\n` +
              "Once the worker opens the page, ask for the content via the `crawl_result` tool with this job_id.",
          },
        ],
      };
    } catch (err) {
      return {
        content: [{ type: "text", text: `❌ ${(err as Error).message}` }],
        isError: true,
      };
    }
  }
);

server.registerTool(
  "crawl_result",
  {
    title: "Get Crawl Result",
    description:
      "Returns the crawl status/result of a job_id. If the worker hasn't " +
      "finished yet you get 'pending'. If it finished you get the page " +
      "content. If it failed you get the error message. Call it with the " +
      "job_id returned by `crawl_url`. If you get 'pending', wait a bit and " +
      "try again.",
    inputSchema: {
      job_id: z.string().describe("The job_id returned by `crawl_url`."),
      max_length: z
        .number()
        .int()
        .min(100)
        .max(200000)
        .optional()
        .describe("Maximum characters to return from the content (default 20000)."),
    },
  },
  async ({ job_id, max_length }) => {
    const job = await getJob(job_id);
    if (!job) {
      return {
        content: [{ type: "text", text: `No such job: ${job_id}` }],
        isError: true,
      };
    }
    if (job.status === "pending") {
      const elapsed = ((Date.now() - job.createdAt) / 1000).toFixed(1);
      return {
        content: [
          {
            type: "text",
            text: `⏳ Worker still running (${elapsed}s). ${job.url}\nTry again shortly: ${job_id}`,
          },
        ],
      };
    }
    if (job.status === "error") {
      return {
        content: [
          {
            type: "text",
            text: `❌ Crawl failed (${job.url}): ${
              job.result?.error ?? "unknown error"
            }`,
          },
        ],
        isError: true,
      };
    }

    const r = job.result!;
    if (!r.storageKey) {
      return {
        content: [
          { type: "text", text: `✅ ${job.url}\n(No content key. Not written to storage.)` },
        ],
      };
    }

    // Fetch the content from MinIO by storageKey (Claim Check).
    let full: string;
    try {
      full = await getContentText(r.storageKey);
    } catch (err) {
      return {
        content: [
          {
            type: "text",
            text:
              `⚠️ ${job.url}\nCould not read content from storage (MinIO): ` +
              `${(err as Error).message}\nstorageKey: ${r.storageKey}`,
          },
        ],
        isError: true,
      };
    }

    const limit = max_length ?? 20000;
    const body = full.slice(0, limit);
    const trimmed =
      full.length > limit ? `\n\n…(${full.length - limit} characters trimmed)` : "";
    const header =
      `✅ ${job.url}\nHTTP ${r.status ?? "?"}` +
      `${r.contentType ? " · " + r.contentType : ""}` +
      `${r.size ? " · " + r.size + " byte" : ""}\n\n`;
    return { content: [{ type: "text", text: header + body + trimmed }] };
  }
);

server.registerTool(
  "crawl_forget",
  {
    title: "Delete Crawl Result",
    description:
      "Deletes the content of a job_id from MinIO and the metadata from Redis. " +
      "Use it to clean up a crawl you no longer need right away. (Content is " +
      "already deleted automatically when the TTL expires. This is for " +
      "manual/early deletion.)",
    inputSchema: {
      job_id: z.string().describe("The job_id of the crawl to delete."),
    },
  },
  async ({ job_id }) => {
    // storageKey is deterministic: we can delete it even if pending or the meta is gone.
    const job = await getJob(job_id);
    const storageKey = job?.result?.storageKey ?? `crawl/${job_id}`;
    try {
      await deleteContent(storageKey); // idempotent
      const existed = await deleteJob(job_id);
      return {
        content: [
          {
            type: "text",
            text:
              `🗑️ ${job_id} cleaned up.\n` +
              `MinIO content: ${storageKey} deleted\n` +
              `Redis meta: ${existed ? "deleted" : "was not present"}`,
          },
        ],
      };
    } catch (err) {
      return {
        content: [{ type: "text", text: `❌ Delete error: ${(err as Error).message}` }],
        isError: true,
      };
    }
  }
);

async function main(): Promise<void> {
  // When a job TTL expires, also delete the content from MinIO (cleanup in sync with the TTL).
  await initQueue(async (jobId) => {
    try {
      await deleteContent(`crawl/${jobId}`);
      console.error(`TTL expired -> MinIO content deleted: crawl/${jobId}`);
    } catch (err) {
      console.error(`Could not delete MinIO content (crawl/${jobId}):`, (err as Error).message);
    }
  });

  let minioOk = true;
  try {
    await ensureBucket();
    await ensureLifecycle(); // day-based safety net (for missed expiry events)
  } catch (err) {
    minioOk = false;
    console.error("Could not prepare MinIO:", (err as Error).message);
  }
  const transport = new StdioServerTransport();
  await server.connect(transport);
  console.error(
    `crawmcp MCP server running over stdio ` +
      `(RabbitMQ ${isRabbitConnected() ? "connected" : "waiting"}, ` +
      `Redis ${isRedisConnected() ? "connected" : "waiting"}, ` +
      `MinIO ${minioOk ? "ready" : "absent"}).`
  );
}

main().catch((err) => {
  console.error("Could not start crawmcp:", err);
  process.exit(1);
});
