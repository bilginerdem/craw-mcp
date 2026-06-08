#!/usr/bin/env node
/**
 * Example crawl worker (REFERENCE). Claim Check version.
 *
 * Flow:
 *   Take {jobId, url, storageKey} from [crawl.requests]
 *   -> fetch the page
 *   -> gzip the content and WRITE it to MinIO (storageKey)
 *   -> send only a POINTER + meta to [crawl.results] (NO text)
 *
 * For now the content is fetched with a plain `fetch`. This is only to test
 * the pipeline. On your side, replace the body of `fetchPage()` with your REAL
 * crawler. The MCP side stays the same as long as the write-to-MinIO and
 * send-pointer contract is unchanged.
 *
 * Run:  node worker/example-worker.mjs
 */
import amqp from "amqplib";
import { S3Client, PutObjectCommand, HeadBucketCommand, CreateBucketCommand } from "@aws-sdk/client-s3";
import { gzipSync } from "node:zlib";

const RABBITMQ_URL = process.env.RABBITMQ_URL ?? "amqp://guest:guest@localhost:5672";
const REQUEST_QUEUE = process.env.CRAWL_REQUEST_QUEUE ?? "crawl.requests";
const RESULT_QUEUE = process.env.CRAWL_RESULT_QUEUE ?? "crawl.results";

const MINIO_ENDPOINT = process.env.MINIO_ENDPOINT ?? "http://localhost:9000";
const MINIO_ACCESS_KEY = process.env.MINIO_ACCESS_KEY ?? "minioadmin";
const MINIO_SECRET_KEY = process.env.MINIO_SECRET_KEY ?? "minioadmin";
const MINIO_BUCKET = process.env.MINIO_BUCKET ?? "crawl-content";
const S3_REGION = process.env.S3_REGION ?? "us-east-1";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const s3 = new S3Client({
  endpoint: MINIO_ENDPOINT,
  region: S3_REGION,
  forcePathStyle: true,
  credentials: { accessKeyId: MINIO_ACCESS_KEY, secretAccessKey: MINIO_SECRET_KEY },
  requestChecksumCalculation: "WHEN_REQUIRED",
  responseChecksumValidation: "WHEN_REQUIRED",
});

async function ensureBucket() {
  try {
    await s3.send(new HeadBucketCommand({ Bucket: MINIO_BUCKET }));
  } catch {
    await s3.send(new CreateBucketCommand({ Bucket: MINIO_BUCKET }));
  }
}

async function connectWithRetry(retries = 30) {
  for (let i = 0; i < retries; i++) {
    try {
      return await amqp.connect(RABBITMQ_URL);
    } catch (err) {
      console.log(`[worker] waiting for RabbitMQ... (${err.message})`);
      await sleep(2000);
    }
  }
  throw new Error("could not connect to RabbitMQ");
}

function publishResult(ch, jobId, result) {
  ch.sendToQueue(RESULT_QUEUE, Buffer.from(JSON.stringify({ jobId, result })), {
    persistent: true,
    contentType: "application/json",
  });
}

async function fetchPage(url) {
  // ===== REAL CRAWLER INTEGRATION POINT =====
  // Call your own crawler API here. It must return: { ok, status, contentType, text }
  // The code below is just a plain fetch for testing:
  const res = await fetch(url, { redirect: "follow" });
  const text = await res.text();
  return {
    ok: res.ok,
    status: res.status,
    contentType: res.headers.get("content-type") ?? undefined,
    text,
  };
  // =============================================
}

await ensureBucket();
const conn = await connectWithRetry();
const ch = await conn.createChannel();
await ch.assertQueue(REQUEST_QUEUE, { durable: true });
await ch.assertQueue(RESULT_QUEUE, { durable: true });
ch.prefetch(1);

console.log(`[worker] listening: ${REQUEST_QUEUE} (content -> MinIO bucket "${MINIO_BUCKET}")`);

ch.consume(REQUEST_QUEUE, async (msg) => {
  if (!msg) return;
  let jobId;
  try {
    const { jobId: id, url, storageKey } = JSON.parse(msg.content.toString());
    jobId = id;
    const key = storageKey ?? `crawl/${jobId}`;
    console.log(`[worker] job received ${jobId} -> ${url}`);

    const page = await fetchPage(url);
    if (!page.ok) {
      publishResult(ch, jobId, { ok: false, status: page.status, error: `HTTP ${page.status}` });
      console.log(`[worker] job failed ${jobId}: HTTP ${page.status}`);
      return;
    }

    // Gzip the content and write it to MinIO (heavy text does NOT go into RabbitMQ/Redis)
    const raw = Buffer.from(page.text, "utf8");
    const gz = gzipSync(raw);
    await s3.send(new PutObjectCommand({
      Bucket: MINIO_BUCKET,
      Key: key,
      Body: gz,
      ContentType: page.contentType,
      ContentEncoding: "gzip",
    }));

    // Send only the pointer + meta
    publishResult(ch, jobId, {
      ok: true,
      status: page.status,
      contentType: page.contentType,
      size: raw.length,
      storageKey: key,
      encoding: "gzip",
    });
    console.log(`[worker] job done ${jobId} -> MinIO ${key} (${raw.length}B -> ${gz.length}B gzip)`);
  } catch (err) {
    if (jobId) publishResult(ch, jobId, { ok: false, error: String(err?.message ?? err) });
    console.log(`[worker] job error ${jobId ?? "?"}: ${err?.message ?? err}`);
  } finally {
    ch.ack(msg);
  }
});

process.on("SIGTERM", () => process.exit(0));
process.on("SIGINT", () => process.exit(0));
