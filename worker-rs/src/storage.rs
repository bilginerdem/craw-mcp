//! MinIO / S3 content store (write side of the Claim-Check pattern).
//!
//! Mirrors `worker/example-worker.mjs` + `src/storage.ts`: gzip the page and
//! `PutObject` it at the job's `storageKey`. Path-style addressing and the
//! `WHEN_REQUIRED` checksum settings keep S3-compatible MinIO happy.

use crate::config::Config;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::primitives::ByteStream;
use flate2::Compression;
use flate2::write::GzEncoder;
use std::io::Write;

#[derive(Clone)]
pub struct Storage {
    client: Client,
    bucket: String,
}

impl Storage {
    pub fn new(cfg: &Config) -> Self {
        let creds = Credentials::new(
            &cfg.minio_access_key,
            &cfg.minio_secret_key,
            None,
            None,
            "crawmcp-static",
        );
        let conf = aws_sdk_s3::config::Builder::new()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url(&cfg.minio_endpoint)
            .region(Region::new(cfg.s3_region.clone()))
            .credentials_provider(creds)
            .force_path_style(true)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .build();

        Storage {
            client: Client::from_conf(conf),
            bucket: cfg.minio_bucket.clone(),
        }
    }

    /// Create the bucket if it does not exist (idempotent).
    pub async fn ensure_bucket(&self) -> anyhow::Result<()> {
        if self
            .client
            .head_bucket()
            .bucket(&self.bucket)
            .send()
            .await
            .is_err()
        {
            // Ignore "already owned" races; surface only hard failures.
            if let Err(e) = self
                .client
                .create_bucket()
                .bucket(&self.bucket)
                .send()
                .await
            {
                let msg = format!("{e:?}");
                if !msg.contains("BucketAlreadyOwnedByYou") && !msg.contains("BucketAlreadyExists")
                {
                    return Err(anyhow::anyhow!("create bucket failed: {e}"));
                }
            }
        }
        Ok(())
    }

    /// Gzip `html` and write it at `key`. Returns the *original* (uncompressed)
    /// byte length, which becomes the `size` field of the result pointer.
    pub async fn put_gzip(
        &self,
        key: &str,
        html: &str,
        content_type: &str,
    ) -> anyhow::Result<usize> {
        let raw = html.as_bytes();
        let size = raw.len();

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw)?;
        let gz = encoder.finish()?;

        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .body(ByteStream::from(gz))
            .content_type(content_type)
            .content_encoding("gzip")
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("put_object failed: {e}"))?;

        Ok(size)
    }
}
