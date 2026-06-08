//! RabbitMQ side of the Claim-Check pipeline (lapin).
//!
//! Consumes `crawl.requests` `{ jobId, url, requestedAt, storageKey }`, runs the
//! ported scraper, gzips the HTML into MinIO, and publishes a pointer to
//! `crawl.results`. This is exactly the contract in `src/queue.ts` /
//! `worker/example-worker.mjs`, so the TypeScript MCP needs no changes.

use crate::config::Config;
use crate::scraper::{self, Options};
use crate::storage::Storage;
use futures::StreamExt;
use lapin::options::{
    BasicAckOptions, BasicConsumeOptions, BasicPublishOptions, BasicQosOptions, QueueDeclareOptions,
};
use lapin::types::FieldTable;
use lapin::{BasicProperties, Connection, ConnectionProperties};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrawlRequest {
    job_id: String,
    url: String,
    #[serde(default)]
    storage_key: Option<String>,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct CrawlResultMsg {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    job_id: String,
    result: CrawlResultMsg,
}

/// Request options for the generic crawler. Follows redirects and stores the
/// final page; geo/country are left empty so the geo-aware strategies randomise.
fn worker_options() -> Options {
    Options {
        timeout: Duration::from_secs(30),
        max_attempts: 1,
        follow_redirects: true,
        method: "GET".to_string(),
        ..Default::default()
    }
}

/// Scrape one job and turn it into a result-pointer message.
async fn process(req: &CrawlRequest, storage: &Storage) -> CrawlResultMsg {
    let key = req
        .storage_key
        .clone()
        .unwrap_or_else(|| format!("crawl/{}", req.job_id));

    let res = scraper::try_scrape(&req.url, 0.0, worker_options()).await;
    let status = res.status_code;
    let ok = (200..300).contains(&status) && !res.body.is_empty();

    if !ok {
        return CrawlResultMsg {
            ok: false,
            status: Some(status),
            error: Some(format!("HTTP {status}")),
            ..Default::default()
        };
    }

    let content_type = res
        .headers
        .get("content-type")
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_else(|| "text/html; charset=utf-8".to_string());

    match storage.put_gzip(&key, &res.body, &content_type).await {
        Ok(size) => {
            tracing::info!(
                "[worker] job done {} -> MinIO {} ({}B, strategy={})",
                req.job_id,
                key,
                size,
                res.strategy
            );
            CrawlResultMsg {
                ok: true,
                status: Some(status),
                content_type: Some(content_type),
                size: Some(size),
                storage_key: Some(key),
                encoding: Some("gzip".to_string()),
                ..Default::default()
            }
        }
        Err(e) => CrawlResultMsg {
            ok: false,
            status: Some(status),
            error: Some(format!("storage: {e}")),
            ..Default::default()
        },
    }
}

async fn publish_result(
    channel: &lapin::Channel,
    result_queue: &str,
    job_id: String,
    result: CrawlResultMsg,
) -> anyhow::Result<()> {
    let payload = serde_json::to_vec(&Envelope { job_id, result })?;
    channel
        .basic_publish(
            "".into(),
            result_queue.into(),
            BasicPublishOptions::default(),
            &payload,
            BasicProperties::default()
                .with_delivery_mode(2) // persistent
                .with_content_type("application/json".into()),
        )
        .await?
        .await?;
    Ok(())
}

/// Connect, declare queues, and consume until the connection drops or shutdown.
async fn consume_once(
    cfg: &Config,
    storage: &Storage,
    shutdown: &Arc<Notify>,
) -> anyhow::Result<()> {
    let conn = Connection::connect(&cfg.rabbitmq_url, ConnectionProperties::default()).await?;
    let channel = conn.create_channel().await?;

    let durable = QueueDeclareOptions {
        durable: true,
        ..Default::default()
    };
    channel
        .queue_declare(
            cfg.request_queue.as_str().into(),
            durable,
            FieldTable::default(),
        )
        .await?;
    channel
        .queue_declare(
            cfg.result_queue.as_str().into(),
            durable,
            FieldTable::default(),
        )
        .await?;
    channel
        .basic_qos(cfg.prefetch, BasicQosOptions::default())
        .await?;

    let mut consumer = channel
        .basic_consume(
            cfg.request_queue.as_str().into(),
            "crawmcp-worker-rs".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await?;

    tracing::info!(
        "[worker] listening: {} (content -> MinIO bucket \"{}\")",
        cfg.request_queue,
        cfg.minio_bucket
    );

    loop {
        tokio::select! {
            _ = shutdown.notified() => {
                tracing::info!("[worker] shutdown signal");
                return Ok(());
            }
            next = consumer.next() => {
                let delivery = match next {
                    Some(Ok(d)) => d,
                    Some(Err(e)) => return Err(e.into()),
                    None => return Ok(()), // consumer cancelled
                };

                let result = match serde_json::from_slice::<CrawlRequest>(&delivery.data) {
                    Ok(req) => {
                        tracing::info!("[worker] job received {} -> {}", req.job_id, req.url);
                        let r = process(&req, storage).await;
                        if let Err(e) =
                            publish_result(&channel, &cfg.result_queue, req.job_id.clone(), r).await
                        {
                            tracing::error!("[worker] publish failed for {}: {}", req.job_id, e);
                        }
                        Ok(())
                    }
                    Err(e) => {
                        tracing::error!("[worker] bad request message, dropping: {}", e);
                        Err(())
                    }
                };
                let _ = result;

                // Always ack (matches the reference worker's finally{ack}).
                if let Err(e) = delivery.ack(BasicAckOptions::default()).await {
                    tracing::error!("[worker] ack failed: {}", e);
                }
            }
        }
    }
}

/// Run the consumer with reconnect-on-error until shutdown is requested.
pub async fn run(cfg: Config, storage: Storage, shutdown: Arc<Notify>) {
    loop {
        match consume_once(&cfg, &storage, &shutdown).await {
            Ok(()) => return,
            Err(e) => {
                tracing::error!("[worker] RabbitMQ error: {}, retrying in 3s", e);
                tokio::select! {
                    _ = shutdown.notified() => return,
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                }
            }
        }
    }
}
