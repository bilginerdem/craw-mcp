import {
  S3Client,
  GetObjectCommand,
  HeadBucketCommand,
  CreateBucketCommand,
  DeleteObjectCommand,
  PutBucketLifecycleConfigurationCommand,
} from "@aws-sdk/client-s3";
import { gunzipSync } from "node:zlib";

/**
 * Content store (MinIO / S3 compatible). This is the "blob store" side of the
 * Claim Check pattern.
 *
 * Heavy page content is kept HERE. Redis and RabbitMQ only carry the pointer
 * and metadata. The MCP only READS (during the crawl_result call). The side
 * that WRITES content to MinIO is the crawler/worker.
 *
 * Because we use the AWS SDK, changing the endpoint lets the same code work
 * against R2/S3.
 */

const ENDPOINT = process.env.MINIO_ENDPOINT ?? "http://localhost:9000";
const ACCESS_KEY = process.env.MINIO_ACCESS_KEY ?? "minioadmin";
const SECRET_KEY = process.env.MINIO_SECRET_KEY ?? "minioadmin";
const REGION = process.env.S3_REGION ?? "us-east-1";

// The real delete happens at TTL time (Redis expiry listener). This is only a
// day-based safety net for missed events (lifecycle backstop).
const BACKSTOP_DAYS = Number(process.env.CONTENT_BACKSTOP_DAYS ?? 1);

export const CONTENT_BUCKET = process.env.MINIO_BUCKET ?? "crawl-content";

const s3 = new S3Client({
  endpoint: ENDPOINT,
  region: REGION,
  forcePathStyle: true, // required for MinIO
  credentials: { accessKeyId: ACCESS_KEY, secretAccessKey: SECRET_KEY },
  // Turn off the new checksum headers so S3-compatible stores do not break:
  requestChecksumCalculation: "WHEN_REQUIRED",
  responseChecksumValidation: "WHEN_REQUIRED",
});

/** Creates the bucket if it does not exist (idempotent). */
export async function ensureBucket(): Promise<void> {
  try {
    await s3.send(new HeadBucketCommand({ Bucket: CONTENT_BUCKET }));
  } catch {
    await s3.send(new CreateBucketCommand({ Bucket: CONTENT_BUCKET }));
  }
}

/** Reads the object. If it is gzipped, decompresses it and returns text. */
export async function getContentText(key: string): Promise<string> {
  const res = await s3.send(
    new GetObjectCommand({ Bucket: CONTENT_BUCKET, Key: key })
  );
  const bytes = await res.Body!.transformToByteArray();
  const buf =
    res.ContentEncoding === "gzip"
      ? gunzipSync(Buffer.from(bytes))
      : Buffer.from(bytes);
  return buf.toString("utf8");
}

/** Deletes the object (idempotent: no error if it does not exist). */
export async function deleteContent(key: string): Promise<void> {
  await s3.send(new DeleteObjectCommand({ Bucket: CONTENT_BUCKET, Key: key }));
}

/** Safety net: puts an "auto-delete after N days" lifecycle rule on the bucket (idempotent). */
export async function ensureLifecycle(): Promise<void> {
  await s3.send(
    new PutBucketLifecycleConfigurationCommand({
      Bucket: CONTENT_BUCKET,
      LifecycleConfiguration: {
        Rules: [
          {
            ID: "crawmcp-backstop-expiry",
            Status: "Enabled",
            Filter: { Prefix: "crawl/" },
            Expiration: { Days: BACKSTOP_DAYS },
          },
        ],
      },
    })
  );
}
