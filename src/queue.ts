import amqp from "amqplib";
import type { Channel, ConsumeMessage } from "amqplib";
import { createClient } from "redis";

/**
 * Infrastructure layer:
 *  - RabbitMQ: write URL requests (producer) and read worker results (consumer)
 *  - Redis   : job STATE is kept here (persistent, shared)
 *
 * Flow:
 *   crawl_url  -> enqueueCrawl()  -> write pending to Redis + publish to [crawl.requests]
 *   crawler    -> [crawl.results] -> onResult() -> job is updated in Redis
 *   crawl_result -> getJob() (reads from Redis) -> pending / result / error
 *
 * State lives in Redis, so multiple MCP instances can see the same jobs.
 * Whichever instance consumes the result writes to Redis, and whichever
 * instance receives the poll reads from Redis.
 */

const RABBITMQ_URL = process.env.RABBITMQ_URL ?? "amqp://guest:guest@localhost:5672";
const REDIS_URL = process.env.REDIS_URL ?? "redis://localhost:6379";
const REQUEST_QUEUE = process.env.CRAWL_REQUEST_QUEUE ?? "crawl.requests";
const RESULT_QUEUE = process.env.CRAWL_RESULT_QUEUE ?? "crawl.results";
const JOB_TTL_SECONDS = Number(process.env.JOB_TTL_SECONDS ?? 3600);

const JOB_KEY_PREFIX = "crawmcp:job:";
const COUNTER_KEY = "crawmcp:job:counter";

export type JobStatus = "pending" | "done" | "error";

// Claim Check: the result no longer carries the heavy text. It carries the
// pointer to the content in MinIO and small metadata. Text is read from MinIO
// by storageKey.
export interface CrawlResult {
  ok: boolean;
  status?: number;
  contentType?: string;
  size?: number; // original content length (bytes)
  storageKey?: string; // MinIO object key (e.g. crawl/<jobId>)
  encoding?: string; // e.g. "gzip"
  error?: string;
}

export interface Job {
  id: string;
  url: string;
  status: JobStatus;
  result?: CrawlResult;
  createdAt: number;
  finishedAt?: number;
}

let channel: Channel | null = null;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

// Called when a job's Redis TTL expires (to delete the content from MinIO).
let onJobExpired: ((jobId: string) => Promise<void>) | null = null;
let expirySetUp = false;

// Redis client is set up once at module scope (so type inference is correct).
const redis = createClient({ url: REDIS_URL });
redis.on("error", (e: Error) => console.error("Redis error:", e.message));

// --- Redis: job state ---

async function saveJob(job: Job): Promise<void> {
  if (!redis.isReady) throw new Error("Redis is not connected.");
  await redis.set(JOB_KEY_PREFIX + job.id, JSON.stringify(job), {
    expiration: { type: "EX", value: JOB_TTL_SECONDS },
  });
}

async function loadJob(id: string): Promise<Job | undefined> {
  if (!redis.isReady) return undefined;
  const raw = await redis.get(JOB_KEY_PREFIX + id);
  return raw ? (JSON.parse(raw) as Job) : undefined;
}

async function initRedis(): Promise<void> {
  try {
    await redis.connect();
    console.error(`Redis connected: ${REDIS_URL}`);
    await setupExpiryListener();
  } catch (err) {
    console.error(
      "Redis initial connection failed:",
      (err as Error).message,
      "- will retry in 3s"
    );
    setTimeout(() => {
      void initRedis();
    }, 3000);
  }
}

// Listens to Redis "expired" keyspace events: when a job key drops by TTL
// (crawmcp:job:<id>) it triggers deletion of the matching MinIO content (crawl/<id>).
async function setupExpiryListener(): Promise<void> {
  if (!onJobExpired || expirySetUp) return;
  try {
    // Enable expired events (keyevent channel).
    await redis.configSet("notify-keyspace-events", "Ex");
    const sub = redis.duplicate();
    sub.on("error", (e: Error) => console.error("Redis sub error:", e.message));
    await sub.connect();
    // Pattern subscribe so it is db-independent.
    await sub.pSubscribe("__keyevent@*__:expired", (expiredKey: string) => {
      void handleExpired(expiredKey);
    });
    expirySetUp = true;
    console.error("Redis TTL-expiry listener active (content cleanup).");
  } catch (err) {
    console.error("Failed to set up expiry listener:", (err as Error).message);
  }
}

async function handleExpired(expiredKey: string): Promise<void> {
  if (!onJobExpired) return;
  if (!expiredKey.startsWith(JOB_KEY_PREFIX)) return;
  const jobId = expiredKey.slice(JOB_KEY_PREFIX.length);
  // Skip the counter key and anything that is not a job.
  if (jobId === "counter" || !jobId.startsWith("crawl_")) return;
  try {
    await onJobExpired(jobId);
  } catch (err) {
    console.error(`Failed to clean up expired job (${jobId}):`, (err as Error).message);
  }
}

// --- RabbitMQ: publish request + consume result ---

// Processes every result the worker writes to the [crawl.results] queue into Redis.
async function onResult(msg: ConsumeMessage | null): Promise<void> {
  if (!msg || !channel) return;
  try {
    const payload = JSON.parse(msg.content.toString()) as {
      jobId: string;
      result: CrawlResult;
    };
    const job = await loadJob(payload.jobId);
    if (job) {
      job.result = payload.result;
      job.status = payload.result?.ok ? "done" : "error";
      job.finishedAt = Date.now();
      await saveJob(job);
    }
    channel.ack(msg);
  } catch (err) {
    console.error("Failed to process result message, dropped:", (err as Error).message);
    channel.nack(msg, false, false);
  }
}

async function connect(): Promise<void> {
  const conn = await amqp.connect(RABBITMQ_URL);
  conn.on("error", (e: Error) => console.error("RabbitMQ connection error:", e.message));
  conn.on("close", () => {
    channel = null;
    scheduleReconnect();
  });

  const ch = await conn.createChannel();
  await ch.assertQueue(REQUEST_QUEUE, { durable: true });
  await ch.assertQueue(RESULT_QUEUE, { durable: true });
  await ch.consume(RESULT_QUEUE, onResult);

  channel = ch;
  console.error(`RabbitMQ connected: ${RABBITMQ_URL}`);
  console.error(`  request queue : ${REQUEST_QUEUE}`);
  console.error(`  result queue  : ${RESULT_QUEUE}`);
}

function scheduleReconnect(): void {
  if (reconnectTimer) return;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connect().catch((e) => {
      console.error("RabbitMQ reconnect failed:", (e as Error).message);
      scheduleReconnect();
    });
  }, 3000);
}

/**
 * Once at startup: connects Redis + RabbitMQ. If one is missing, the MCP still starts.
 * If expiryHandler is given, it is called with the jobId when a job's TTL expires
 * (Redis). Used to delete the content from MinIO.
 */
export async function initQueue(
  expiryHandler?: (jobId: string) => Promise<void>
): Promise<void> {
  if (expiryHandler) onJobExpired = expiryHandler;
  await initRedis();
  try {
    await connect();
  } catch (err) {
    console.error(
      "RabbitMQ initial connection failed:",
      (err as Error).message,
      "- will retry in 3s"
    );
    scheduleReconnect();
  }
}

export function isRabbitConnected(): boolean {
  return channel !== null;
}

export function isRedisConnected(): boolean {
  return redis.isReady;
}

/** Writes the URL to Redis as pending and publishes it to the [crawl.requests] queue. */
export async function enqueueCrawl(url: string): Promise<Job> {
  if (!redis.isReady) throw new Error("Redis is not connected. Is `docker compose up -d redis` running?");
  if (!channel) throw new Error("RabbitMQ is not connected. Is `docker compose up -d rabbitmq` running?");

  const n = await redis.incr(COUNTER_KEY);
  const job: Job = {
    id: `crawl_${n}_${Date.now().toString(36)}`,
    url,
    status: "pending",
    createdAt: Date.now(),
  };
  await saveJob(job);

  // We suggest the canonical key where the content will be written to the crawler (Claim Check).
  const storageKey = `crawl/${job.id}`;
  const body = Buffer.from(
    JSON.stringify({ jobId: job.id, url, requestedAt: job.createdAt, storageKey })
  );
  channel.sendToQueue(REQUEST_QUEUE, body, {
    persistent: true,
    contentType: "application/json",
  });
  return job;
}

export async function getJob(id: string): Promise<Job | undefined> {
  return loadJob(id);
}

/** Deletes the job metadata from Redis. Returns true if it existed. */
export async function deleteJob(id: string): Promise<boolean> {
  if (!redis.isReady) throw new Error("Redis is not connected.");
  const removed = await redis.del(JOB_KEY_PREFIX + id);
  return removed > 0;
}
