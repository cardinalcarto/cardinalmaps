//! Ordered delivery for Cardinal's encrypted shared maps.
mod auth;
mod limits;
mod maps;
mod storage;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use http_body_util::BodyExt;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::{Notify, Semaphore};

pub use limits::Limits;
pub use storage::{BucketStore, MAX_PAYLOAD, Storage};
pub static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Debug)]
enum Error {
    Invalid,
    Unauthenticated,
    Forbidden,
    Missing,
    Conflict,
    Gone,
    Large,
    Media,
    Busy,
    DailyLimit,
    Unavailable,
}

type Result<T> = std::result::Result<T, Error>;

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            Self::Conflict
        } else {
            // Database errors can include names of fields and submitted
            // values. Never log them or put them in responses.
            Self::Unavailable
        }
    }
}

impl Error {
    fn status(&self) -> StatusCode {
        match self {
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::Unauthenticated => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::Missing => StatusCode::NOT_FOUND,
            Self::Conflict => StatusCode::CONFLICT,
            Self::Gone => StatusCode::GONE,
            Self::Large => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Media => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::Busy | Self::DailyLimit => StatusCode::TOO_MANY_REQUESTS,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = self.status().into_response();
        if matches!(self, Self::DailyLimit)
            && let Ok(now) = auth::now_ms()
        {
            let seconds = 86400 - (now / 1000) % 86400;
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}

fn random_id() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(hex::encode(bytes))
}

pub struct Delivery {
    db: PgPool,
    storage: Storage,
    requests: Arc<Semaphore>,
    health: Semaphore,
    traffic: limits::Traffic,
    limits: Limits,
    payloads: Notify,
    reports: Notify,
}

async fn run_queue<F: Future<Output = Result<()>>>(wake: &Notify, flush: impl Fn() -> F) {
    loop {
        if flush().await.is_err() {
            eprintln!("Some queued storage operations failed. Delivery will retry.");
        }
        tokio::select! {
            _ = wake.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(5)) => {},
        }
    }
}

impl Delivery {
    pub async fn new(db: PgPool, storage: Storage) -> anyhow::Result<Arc<Self>> {
        Self::with_limits(db, storage, Limits::default()).await
    }

    pub async fn with_limits(
        db: PgPool,
        storage: Storage,
        limits: Limits,
    ) -> anyhow::Result<Arc<Self>> {
        limits.validate()?;
        MIGRATIONS.run(&db).await?;
        Self::from_migrated(db, storage, limits).await
    }

    /// The serving role only needs to read the migration receipts. Check
    /// every version and checksum before binding, without attempting DDL.
    pub async fn from_migrated(
        db: PgPool,
        storage: Storage,
        limits: Limits,
    ) -> anyhow::Result<Arc<Self>> {
        limits.validate()?;
        let applied = sqlx::query_as::<_, (i64, Vec<u8>, bool)>(
            "SELECT version, checksum, success FROM _sqlx_migrations ORDER BY version",
        )
        .fetch_all(&db)
        .await
        .map_err(|_| anyhow::anyhow!("cannot verify delivery migrations"))?;
        let expected = MIGRATIONS
            .iter()
            .filter(|m| !m.migration_type.is_down_migration());
        anyhow::ensure!(
            applied
                .iter()
                .map(|(version, checksum, success)| (*version, checksum.as_slice(), *success))
                .eq(expected.map(|m| (m.version, m.checksum.as_ref(), true))),
            "database migrations do not match this delivery build"
        );
        Ok(Arc::new(Self {
            db,
            storage,
            requests: Arc::new(Semaphore::new(8)),
            health: Semaphore::new(1),
            traffic: limits::Traffic::new(limits),
            limits,
            payloads: Notify::new(),
            reports: Notify::new(),
        }))
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/health", get(health))
            .route("/v1/maps/{action}", post(handle))
            .layer(middleware::from_fn(no_store))
            .with_state(Arc::clone(self))
    }

    /// Run once at startup, on a signal from a successful write, and
    /// periodically so interrupted writes recover across process restarts.
    pub async fn run_outbox(self: Arc<Self>) {
        // Keep each loop listening independently. A slow payload PUT must
        // not postpone moderation, nonce cleanup, or their wakeups.
        tokio::join!(
            run_queue(&self.payloads, || self.storage.flush_payloads(&self.db)),
            run_queue(&self.reports, || self.storage.flush_reports(&self.db)),
            self.run_cleanup()
        );
    }

    async fn run_cleanup(&self) {
        let mut cleanup = tokio::time::interval(Duration::from_secs(300));
        loop {
            cleanup.tick().await;
            if self.cleanup().await.is_err() {
                eprintln!("Delivery cleanup will retry.");
            }
        }
    }

    pub async fn flush(&self) -> anyhow::Result<()> {
        let (payloads, reports) = tokio::join!(
            self.storage.flush_payloads(&self.db),
            self.storage.flush_reports(&self.db)
        );
        payloads
            .and(reports)
            .map_err(|_| anyhow::anyhow!("outbox unavailable"))
    }

    async fn cleanup(&self) -> Result<()> {
        self.traffic.cleanup()?;
        sqlx::query(
            "DELETE FROM delivery_daily_usage WHERE day < (now() AT TIME ZONE 'UTC')::date",
        )
        .execute(&self.db)
        .await?;
        sqlx::query("DELETE FROM nonces WHERE expires < now()")
            .execute(&self.db)
            .await?;
        sqlx::query(
            "DELETE FROM reports WHERE submission IS NULL AND received < now() - interval '1 day'",
        )
        .execute(&self.db)
        .await?;
        Ok(())
    }
}

async fn no_store(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    response
}

async fn health(State(service): State<Arc<Delivery>>) -> Result<StatusCode> {
    // Keep a probe independent of the API budget, with one DB check at a time.
    let _permit = service
        .health
        .try_acquire()
        .map_err(|_| Error::Unavailable)?;
    tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query("SELECT 1").execute(&service.db),
    )
    .await
    .map_err(|_| Error::Unavailable)??;
    Ok(StatusCode::OK)
}

async fn read_envelope(traffic: &limits::Traffic, mut body: Body, limit: usize) -> Result<Bytes> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| Error::Invalid)?.into_data() else {
            continue;
        };
        if data.len() > limit - bytes.len() {
            return Err(Error::Large);
        }
        traffic.upload(data.len())?;
        bytes.extend_from_slice(&data);
    }
    Ok(bytes.into())
}

async fn handle(State(service): State<Arc<Delivery>>, req: Request) -> Result<Response> {
    service.traffic.request()?;
    let permit = Arc::clone(&service.requests)
        .try_acquire_owned()
        .map_err(|_| Error::Busy)?;
    if req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/octet-stream")
        || req.headers().contains_key(header::CONTENT_ENCODING)
    {
        return Err(Error::Media);
    }
    if req.uri().query().is_some() {
        return Err(Error::Invalid);
    }
    let path = req.uri().path().to_owned();
    let action = path
        .strip_prefix("/v1/maps/")
        .ok_or(Error::Missing)?
        .to_owned();
    let limit = match action.as_str() {
        "append" => limits::MAX_REQUEST,
        "join" => 256 * 1024,
        "create" | "close" | "fetch" | "waiting" | "decline" | "cancel" | "status" | "report"
        | "withdraw" => 16 * 1024,
        _ => return Err(Error::Missing),
    };
    let bytes = tokio::time::timeout(
        Duration::from_secs(30),
        read_envelope(&service.traffic, req.into_body(), limit),
    )
    .await
    .map_err(|_| Error::Busy)??;
    // Blocking jobs continue to run after their caller disconnects. Keep
    // their permit until verification finishes, including on cancellation.
    let (signed, _permit) =
        tokio::task::spawn_blocking(move || (auth::Signed::verify(&path, bytes), permit))
            .await
            .map_err(|_| Error::Unavailable)?;
    let signed = signed?;
    service
        .traffic
        .authenticated(&signed.actor, signed.envelope.len())?;
    tokio::time::timeout(Duration::from_secs(25), deliver(&service, &action, signed))
        .await
        .map_err(|_| Error::Unavailable)?
}

async fn deliver(service: &Delivery, action: &str, signed: auth::Signed) -> Result<Response> {
    signed.claim(&service.db).await?;
    let result = match service.dispatch(action, &signed).await {
        Ok(value) => value,
        // These decisions can retire pending work or end local membership.
        // Distinguish them from generic HTTP failures outside the service.
        Err(e @ (Error::Forbidden | Error::Missing | Error::Conflict | Error::Gone)) => {
            let status = e.status();
            let receipt = json!({"status":status.as_u16(),"request":signed.request_id()});
            return Ok((status, Json(receipt)).into_response());
        }
        Err(e) => return Err(e),
    };
    match action {
        "append" | "join" | "close" => service.payloads.notify_one(),
        "report" => service.reports.notify_one(),
        _ => {}
    }
    Ok(Json(result).into_response())
}
