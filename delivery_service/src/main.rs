use std::{env, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use clap::{Parser, ValueEnum};
use delivery_service::{BucketStore, Delivery, Limits, MAX_PAYLOAD, MIGRATIONS, Storage};
use sqlx::{Connection, PgConnection, postgres::PgPoolOptions};

#[derive(Clone, Copy, ValueEnum)]
enum Migrations {
    /// Apply migrations before serving (local development).
    Auto,
    /// Apply migrations and exit. Needs only DATABASE_URL.
    Only,
    /// Check receipts and serve with a restricted database role.
    Verify,
}

#[derive(Parser)]
#[command(about = "Ordered delivery for Cardinal's encrypted shared maps")]
struct Options {
    /// Bind to a private interface behind an HTTPS proxy.
    #[arg(long, env = "DELIVERY_BIND", default_value = "127.0.0.1:8788")]
    bind: SocketAddr,
    /// Keep messages no larger than this many decoded bytes in PostgreSQL.
    #[arg(long, env = "DELIVERY_INLINE_BYTES", default_value_t = 65_536)]
    inline_bytes: usize,
    /// Local development only. Keep all payloads and reports in PostgreSQL.
    #[arg(long, env = "DELIVERY_POSTGRES_ONLY", conflicts_with = "inline_bytes")]
    postgres_only: bool,
    #[arg(long, env = "DELIVERY_MIGRATIONS", value_enum, default_value = "auto")]
    migrations: Migrations,
    #[command(flatten)]
    limits: Limits,
}

fn setting(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("missing setting {name}"))
}

fn bucket(prefix: &str) -> Result<BucketStore> {
    let required = |suffix| setting(&format!("{prefix}_{suffix}"));
    BucketStore::new(
        required("ENDPOINT")?.parse()?,
        required("BUCKET")?,
        required("REGION")?,
        env::var(format!("{prefix}_VIRTUAL_HOST")).as_deref() == Ok("true"),
        required("ACCESS_KEY_ID")?,
        required("SECRET_ACCESS_KEY")?,
    )
}

async fn migrate(url: &str) -> Result<()> {
    let mut db = PgConnection::connect(url)
        .await
        .map_err(|_| anyhow!("cannot connect to PostgreSQL"))?;
    MIGRATIONS
        .run(&mut db)
        .await
        .map_err(|_| anyhow!("delivery migration failed"))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Options::parse();
    let url = setting("DATABASE_URL")?;
    if matches!(args.migrations, Migrations::Only) {
        return migrate(&url).await;
    }
    let store = if args.postgres_only {
        eprintln!("Local PostgreSQL mode. Reports stay in the local database.");
        Storage::new(MAX_PAYLOAD, None, None)?
    } else {
        Storage::new(
            args.inline_bytes,
            Some(bucket("DELIVERY_S3")?),
            Some(bucket("DELIVERY_REPORTS_S3")?),
        )?
    };
    if matches!(args.migrations, Migrations::Auto) {
        migrate(&url).await?;
    }
    let db = PgPoolOptions::new()
        .max_connections(12)
        .acquire_timeout(Duration::from_secs(5))
        .after_connect(|conn, _| {
            Box::pin(async {
                // A dropped HTTP future need not cancel a running SQL statement.
                // The outbox may wait for a 30-second bucket operation in a transaction.
                sqlx::raw_sql(
                    "SET lock_timeout = '5s'; SET statement_timeout = '20s';
                           SET idle_in_transaction_session_timeout = '45s';",
                )
                .execute(conn)
                .await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .map_err(|_| anyhow!("cannot connect to PostgreSQL"))?;
    let delivery = Delivery::from_migrated(db, store, args.limits).await?;
    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    let outbox = tokio::spawn(Arc::clone(&delivery).run_outbox());
    eprintln!("Delivery listening at {}", listener.local_addr()?);
    axum::serve(listener, delivery.router())
        .with_graceful_shutdown(shutdown())
        .await?;
    outbox.abort();
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        if let Ok(mut stop) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = stop.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
