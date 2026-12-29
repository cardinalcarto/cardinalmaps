//! Transactional outbox for opaque payloads and private moderation cases.
//! Readers see the PostgreSQL copy until the S3 upload succeeds. The same
//! random key is reused if a process dies between PUT and the database commit.
use std::time::Duration;

use anyhow::{Result as SetupResult, ensure};
use reqwest::{Client, StatusCode, redirect::Policy};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use url::Url;

use crate::{Error, Result, random_id};

pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
const SIGNATURE_LIFETIME: Duration = Duration::from_secs(120);

enum Attempt {
    Empty,
    Delivered,
    Deferred,
}

fn retry_delay(previous: i32) -> i32 {
    previous.saturating_mul(2).clamp(5, 300)
}

// A failed request is still a completed attempt once its new schedule commits.
// Keep processing eligible rows, then report any failure without identifying
// the object. A database error stops the pass as we cannot advance safely.
async fn drain<F: Future<Output = Result<Attempt>>>(mut next: impl FnMut() -> F) -> Result<()> {
    let mut status = Ok(());
    for _ in 0..64 {
        match next().await? {
            Attempt::Empty => break,
            Attempt::Delivered => {}
            Attempt::Deferred => status = Err(Error::Unavailable),
        }
    }
    status
}

pub struct BucketStore {
    bucket: Bucket,
    credentials: Credentials,
    client: Client,
}

impl BucketStore {
    pub fn new(
        endpoint: Url,
        bucket: String,
        region: String,
        virtual_host: bool,
        access_key: String,
        secret: String,
    ) -> SetupResult<Self> {
        ensure!(
            endpoint.scheme() == "https"
                || (endpoint.scheme() == "http"
                    && matches!(
                        endpoint.host_str(),
                        Some("localhost" | "127.0.0.1" | "[::1]")
                    )),
            "object storage needs HTTPS outside loopback"
        );
        ensure!(
            !access_key.is_empty() && !secret.is_empty() && !bucket.is_empty(),
            "incomplete object storage settings"
        );
        let style = if virtual_host {
            UrlStyle::VirtualHost
        } else {
            UrlStyle::Path
        };
        Ok(Self {
            bucket: Bucket::new(endpoint, style, bucket, region)?,
            credentials: Credentials::new(access_key, secret),
            client: Client::builder()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(30))
                .build()?,
        })
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, create_only: bool) -> Result<()> {
        let mut action = self.bucket.put_object(Some(&self.credentials), key);
        if create_only {
            action.headers_mut().insert("if-none-match", "*");
        }
        let mut request = self.client.put(action.sign(SIGNATURE_LIFETIME));
        if create_only {
            request = request.header("if-none-match", "*");
        }
        let status = request
            .body(bytes)
            .send()
            .await
            .map_err(|_| Error::Unavailable)?
            .status();
        // A previous attempt may have written the same immutable case and
        // crashed before committing. Never overwrite a moderator's version.
        if status.is_success() || (create_only && status == StatusCode::PRECONDITION_FAILED) {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let url = self
            .bucket
            .delete_object(Some(&self.credentials), key)
            .sign(SIGNATURE_LIFETIME);
        let response = self
            .client
            .delete(url)
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }

    async fn get(&self, key: &str, size: usize) -> Result<Vec<u8>> {
        let url = self
            .bucket
            .get_object(Some(&self.credentials), key)
            .sign(SIGNATURE_LIFETIME);
        let mut response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(Error::Unavailable);
        }
        let mut bytes = Vec::with_capacity(size);
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            if chunk.len() > size - bytes.len() {
                return Err(Error::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

pub struct Storage {
    threshold: usize,
    objects: Option<BucketStore>,
    reports: Option<BucketStore>,
}

impl Storage {
    pub fn new(
        threshold: usize,
        objects: Option<BucketStore>,
        reports: Option<BucketStore>,
    ) -> SetupResult<Self> {
        ensure!(
            threshold >= MAX_PAYLOAD || objects.is_some(),
            "configure private S3 storage or set the inline threshold to at least 8388608"
        );
        Ok(Self {
            threshold,
            objects,
            reports,
        })
    }

    pub(crate) async fn save(&self, db: &mut PgConnection, body: &[u8]) -> Result<i64> {
        let key = if body.len() > self.threshold {
            Some(format!("maps/payloads/{}", random_id()?))
        } else {
            None
        };
        let size = i32::try_from(body.len()).map_err(|_| Error::Invalid)?;
        Ok(sqlx::query_scalar(
            "INSERT INTO payloads (body, object_key, size_bytes, digest, next_attempt)
             VALUES ($1, $2, $3, $4, CASE WHEN $2::text IS NOT NULL THEN now() END) RETURNING id",
        )
        .bind(body)
        .bind(key)
        .bind(size)
        .bind(Sha256::digest(body).as_slice())
        .fetch_one(db)
        .await?)
    }

    pub(crate) async fn read(&self, db: &mut PgConnection, id: i64) -> Result<Vec<u8>> {
        #[derive(sqlx::FromRow)]
        struct Payload {
            body: Option<Vec<u8>>,
            object_key: Option<String>,
            size_bytes: i32,
            digest: Vec<u8>,
        }
        let row = sqlx::query_as::<_, Payload>(
            "SELECT body, object_key, size_bytes, digest FROM payloads WHERE id = $1",
        )
        .bind(id)
        .fetch_one(db)
        .await?;
        let size = usize::try_from(row.size_bytes).map_err(|_| Error::Unavailable)?;
        if size > MAX_PAYLOAD {
            return Err(Error::Unavailable);
        }
        let body = match row.body {
            Some(bytes) => bytes,
            None => {
                let objects = self.objects.as_ref().ok_or(Error::Unavailable)?;
                let key = row.object_key.ok_or(Error::Unavailable)?;
                objects.get(&key, size).await?
            }
        };
        if body.len() != size || row.digest != Sha256::digest(&body).as_slice() {
            return Err(Error::Unavailable);
        }
        Ok(body)
    }

    async fn process_payload(&self, pool: &PgPool) -> Result<Attempt> {
        let Some(objects) = &self.objects else {
            return Ok(Attempt::Empty);
        };
        let mut tx = pool.begin().await?;
        let next = sqlx::query_as::<_, (i64, String, Option<Vec<u8>>, i32)>(
            "SELECT id, object_key, body, retry_seconds FROM payloads
             WHERE next_attempt <= now()
             ORDER BY next_attempt, id LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, key, bytes, delay)) = next else {
            return Ok(Attempt::Empty);
        };
        let (result, completed) = match bytes {
            Some(bytes) => (
                objects.put(&key, bytes, false).await,
                "UPDATE payloads SET body = NULL, next_attempt = NULL, retry_seconds = 0 WHERE id = $1",
            ),
            None => (
                objects.delete(&key).await,
                "DELETE FROM payloads WHERE id = $1",
            ),
        };
        let attempt = if result.is_ok() {
            sqlx::query(completed).bind(id).execute(&mut *tx).await?;
            Attempt::Delivered
        } else {
            sqlx::query(
                "UPDATE payloads SET retry_seconds = $2,
                 next_attempt = clock_timestamp() + make_interval(secs => $2::integer) WHERE id = $1",
            )
            .bind(id)
            .bind(retry_delay(delay))
            .execute(&mut *tx)
            .await?;
            Attempt::Deferred
        };
        tx.commit().await?;
        Ok(attempt)
    }

    async fn send_case(&self, pool: &PgPool) -> Result<Attempt> {
        let Some(reports) = &self.reports else {
            return Ok(Attempt::Empty);
        };
        let mut tx = pool.begin().await?;
        let next = sqlx::query_as::<_, (String, Value, i32)>(
            "SELECT id, submission, retry_seconds FROM reports WHERE next_attempt <= now()
             ORDER BY next_attempt, id LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, submission, delay)) = next else {
            return Ok(Attempt::Empty);
        };
        let key = format!("voices/map-reports/{id}");
        let attempt = if reports
            .put(&key, submission.to_string().into_bytes(), true)
            .await
            .is_ok()
        {
            // The row now holds only a receipt. Start its one-day lifetime
            // at handoff, even if the outbox spent days waiting for storage.
            sqlx::query(
                "UPDATE reports SET submission = NULL, next_attempt = NULL, retry_seconds = 0,
                 received = clock_timestamp()
                 WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            Attempt::Delivered
        } else {
            sqlx::query(
                "UPDATE reports SET retry_seconds = $2,
                 next_attempt = clock_timestamp() + make_interval(secs => $2::integer) WHERE id = $1",
            )
            .bind(id)
            .bind(retry_delay(delay))
            .execute(&mut *tx)
            .await?;
            Attempt::Deferred
        };
        tx.commit().await?;
        Ok(attempt)
    }

    pub(crate) async fn flush_payloads(&self, pool: &PgPool) -> Result<()> {
        drain(|| self.process_payload(pool)).await
    }

    pub(crate) async fn flush_reports(&self, pool: &PgPool) -> Result<()> {
        drain(|| self.send_case(pool)).await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_puts_back_off_to_five_minutes() {
        let mut delay = 0;
        for expected in [5, 10, 20, 40, 80, 160, 300, 300] {
            delay = super::retry_delay(delay);
            assert_eq!(delay, expected);
        }
    }
}
