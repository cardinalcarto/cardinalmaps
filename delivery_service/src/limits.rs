//! Short bursts are local to a process. Accepted writes also share a
//! transactional allowance across replicas, restarts and storage backends.
use std::{sync::Mutex, time::Instant};

use anyhow::ensure;
use clap::Args;
use hashlink::LruCache;
use sqlx::PgConnection;

use crate::{Error, Result};

const MIB: usize = 1 << 20;
pub(crate) const MAX_REQUEST: usize = 32 * MIB;
const MAX_ACTIVE: usize = 16_384;

#[derive(Args, Clone, Copy)]
pub struct Limits {
    /// Sustained API requests per second for this process.
    #[arg(long, env = "DELIVERY_REQUESTS_PER_SECOND", default_value_t = Self::default().requests_per_second)]
    pub requests_per_second: u32,
    /// Sustained MiB/s for uploads and separately for payload reads.
    #[arg(long, env = "DELIVERY_MIB_PER_SECOND", default_value_t = Self::default().mib_per_second)]
    pub mib_per_second: u32,
    /// New maps per installation per UTC day.
    #[arg(long, env = "DELIVERY_MAPS_PER_DAY", default_value_t = Self::default().maps_per_day)]
    pub maps_per_day: u32,
    /// Signed join and append MiB per installation per UTC day (minimum 32).
    #[arg(long, env = "DELIVERY_UPLOAD_MIB_PER_DAY", default_value_t = Self::default().upload_mib_per_day)]
    pub upload_mib_per_day: u32,
    /// New moderation cases per installation per UTC day.
    #[arg(long, env = "DELIVERY_REPORTS_PER_DAY", default_value_t = Self::default().reports_per_day)]
    pub reports_per_day: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            requests_per_second: 128,
            mib_per_second: 16,
            maps_per_day: 64,
            upload_mib_per_day: 128,
            reports_per_day: 64,
        }
    }
}

pub(crate) enum Write {
    Map,
    Upload(usize),
    Report,
}

impl Limits {
    pub(crate) fn validate(self) -> anyhow::Result<()> {
        ensure!(
            self.requests_per_second > 0
                && self.mib_per_second > 0
                && self.maps_per_day > 0
                && self.reports_per_day > 0,
            "delivery limits must be positive"
        );
        ensure!(
            self.upload_mib_per_day >= (MAX_REQUEST / MIB) as u32,
            "the daily upload limit must allow a full 32 MiB request"
        );
        Ok(())
    }

    /// Call in the write transaction after the idempotency check. PostgreSQL
    /// serializes concurrent increments even for writes on different maps.
    pub(crate) async fn charge(
        &self,
        db: &mut PgConnection,
        actor: &str,
        write: Write,
    ) -> Result<()> {
        let (maps, uploads, reports) = match write {
            Write::Map => (1i64, 0i64, 0i64),
            Write::Upload(bytes) => (0, i64::try_from(bytes).map_err(|_| Error::Large)?, 0),
            Write::Report => (0, 0, 1),
        };
        let updated = sqlx::query(
            "INSERT INTO delivery_daily_usage AS usage (day, installation, maps, uploads, reports)
             VALUES ((statement_timestamp() AT TIME ZONE 'UTC')::date, $1, $2, $3, $4)
             ON CONFLICT (day, installation) DO UPDATE SET
                maps = usage.maps + EXCLUDED.maps,
                uploads = usage.uploads + EXCLUDED.uploads,
                reports = usage.reports + EXCLUDED.reports
             WHERE ($2 = 0 OR usage.maps + $2 <= $5)
               AND ($3 = 0 OR usage.uploads + $3 <= $6)
               AND ($4 = 0 OR usage.reports + $4 <= $7)",
        )
        .bind(actor)
        .bind(maps)
        .bind(uploads)
        .bind(reports)
        .bind(i64::from(self.maps_per_day))
        .bind(i64::from(self.upload_mib_per_day) * MIB as i64)
        .bind(i64::from(self.reports_per_day))
        .execute(db)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(Error::DailyLimit);
        }
        Ok(())
    }
}

// An instantaneous decision. Never queue sleeping handlers behind a busy
// service. Use monotonic time and retain fractional credit between calls.
struct Bucket {
    last: Instant,
    remaining: f64,
    burst: f64,
    rate: f64,
}

impl Bucket {
    fn new(now: Instant, rate: f64, burst: f64) -> Self {
        Self {
            last: now,
            remaining: burst,
            burst,
            rate,
        }
    }

    fn take(&mut self, now: Instant, amount: usize) -> Result<()> {
        let refill = now.duration_since(self.last).as_secs_f64() * self.rate;
        self.last = now;
        self.remaining = (self.remaining + refill).min(self.burst);
        if self.remaining < amount as f64 {
            return Err(Error::Busy);
        }
        self.remaining -= amount as f64;
        Ok(())
    }
}

struct Allowance {
    requests: Bucket,
    uploads: Bucket,
    reads: Bucket,
}

impl Allowance {
    fn new(now: Instant, requests: u32, burst: f64, mib: u32) -> Self {
        let bytes = f64::from(mib) * MIB as f64;
        // Even with a low configured rate one full admission must fit.
        let transfer = || Bucket::new(now, bytes, (bytes * 2.0).max(MAX_REQUEST as f64));
        Self {
            requests: Bucket::new(now, requests.into(), burst),
            uploads: transfer(),
            reads: transfer(),
        }
    }
}

struct Meters {
    process: Allowance,
    active: LruCache<String, Allowance>,
}

pub(crate) struct Traffic(Mutex<Meters>);

impl Traffic {
    pub(crate) fn new(limits: Limits) -> Self {
        Self(Mutex::new(Meters {
            process: Allowance::new(
                Instant::now(),
                limits.requests_per_second,
                f64::from(limits.requests_per_second) * 2.0,
                limits.mib_per_second,
            ),
            active: LruCache::new(MAX_ACTIVE),
        }))
    }

    // No network, parsing or database work while the lock is held.
    fn with(&self, f: impl FnOnce(&mut Meters, Instant) -> Result<()>) -> Result<()> {
        let mut meters = self.0.lock().map_err(|_| Error::Unavailable)?;
        f(&mut meters, Instant::now())
    }

    pub(crate) fn request(&self) -> Result<()> {
        self.with(|m, now| m.process.requests.take(now, 1))
    }

    pub(crate) fn upload(&self, bytes: usize) -> Result<()> {
        self.with(|m, now| m.process.uploads.take(now, bytes))
    }

    /// Only verified installation keys get a cache entry. The short burst
    /// accommodates foreground polling of many maps after coming online.
    pub(crate) fn authenticated(&self, actor: &str, bytes: usize) -> Result<()> {
        self.with(|m, now| {
            if !m.active.contains_key(actor) {
                m.active
                    .insert(actor.to_owned(), Allowance::new(now, 8, 128.0, 4));
            }
            let actor = m.active.get_mut(actor).ok_or(Error::Unavailable)?;
            actor.requests.take(now, 1)?;
            actor.uploads.take(now, bytes)
        })
    }

    /// Charge before the first object GET. A floor per object bounds small
    /// reads even with an unusually low inline threshold.
    pub(crate) fn read(&self, actor: &str, bytes: i64, objects: usize) -> Result<()> {
        let bytes = usize::try_from(bytes).map_err(|_| Error::Unavailable)?;
        let cost = bytes.max(objects * 32 * 1024);
        self.with(|m, now| {
            m.active
                .get_mut(actor)
                .ok_or(Error::Busy)?
                .reads
                .take(now, cost)?;
            m.process.reads.take(now, cost)
        })
    }

    pub(crate) fn cleanup(&self) -> Result<()> {
        self.with(|m, now| {
            m.active
                .retain(|_, budget| now.duration_since(budget.requests.last).as_secs() < 60);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn budgets_refill_monotonically_without_banking_idle_time() {
        let start = Instant::now();
        let mut bucket = Bucket::new(start, 4., 8.);
        bucket.take(start, 8).unwrap();
        assert!(matches!(bucket.take(start, 1), Err(Error::Busy)));
        assert!(bucket.take(start + Duration::from_millis(125), 1).is_err());
        bucket.take(start + Duration::from_millis(250), 1).unwrap();
        let later = start + Duration::from_secs(30);
        assert!(bucket.take(later, 9).is_err());
        bucket.take(later, 8).unwrap();
    }

    #[test]
    fn separate_read_and_write_budgets_fit_a_full_admission() {
        let traffic = Traffic::new(Limits {
            mib_per_second: 1,
            ..Limits::default()
        });
        traffic.upload(MAX_REQUEST).unwrap();
        assert!(matches!(traffic.upload(MAX_REQUEST), Err(Error::Busy)));
        traffic.authenticated("first", MAX_REQUEST).unwrap();
        assert!(matches!(
            traffic.authenticated("first", MAX_REQUEST),
            Err(Error::Busy)
        ));
        traffic.authenticated("second", MAX_REQUEST).unwrap();
        traffic.read("first", 16 * MIB as i64, 2).unwrap();
        traffic.read("second", 16 * MIB as i64, 2).unwrap();
        assert!(matches!(
            traffic.read("first", 16 * MIB as i64, 2),
            Err(Error::Busy)
        ));
    }

    #[test]
    fn verified_installation_cache_is_bounded_and_keeps_recent_budgets() {
        let traffic = Traffic::new(Limits::default());
        traffic.0.lock().unwrap().active = LruCache::new(2);
        traffic.authenticated("first", MAX_REQUEST).unwrap();
        traffic.authenticated("second", 1).unwrap();
        traffic.read("first", 1024, 1).unwrap();
        traffic.authenticated("third", 1).unwrap();
        let meters = traffic.0.lock().unwrap();
        assert_eq!(meters.active.len(), 2);
        assert!(!meters.active.contains_key("second"));
        assert_eq!(meters.active.peek("first").unwrap().uploads.remaining, 0.0);
    }

    #[test]
    fn invalid_settings_fail_at_startup() {
        assert!(Limits::default().validate().is_ok());
        for limits in [
            Limits {
                maps_per_day: 0,
                ..Limits::default()
            },
            Limits {
                requests_per_second: 0,
                ..Limits::default()
            },
            Limits {
                mib_per_second: 0,
                ..Limits::default()
            },
            Limits {
                upload_mib_per_day: 31,
                ..Limits::default()
            },
            Limits {
                reports_per_day: 0,
                ..Limits::default()
            },
        ] {
            assert!(limits.validate().is_err());
        }
    }
}
