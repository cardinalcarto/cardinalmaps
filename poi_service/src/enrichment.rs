//! Load a complete crawler export atomically. Only PostgreSQL-backed patches
//! consume it. The original tags, identity and public replication log stay intact.
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use futures_util::TryStreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

#[derive(Deserialize)]
pub struct Field {
    pub value: String,
    pub source: String,
}

#[derive(Deserialize)]
struct Observation {
    poi_id: i64,
    version: i32,
    osm: String,
    sources: Vec<serde_json::Value>,
    fields: BTreeMap<String, Field>,
}

fn web_url(s: &str) -> bool {
    reqwest::Url::parse(s).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.has_host() && u.username().is_empty() && u.password().is_none()
    })
}

fn allowed(key: &str, value: &str) -> bool {
    // The crawler checks numbering plans. Require the same basic shape
    // at import even for snapshots produced by an older crawler.
    static PHONE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\+?(?:[0-9]|\([0-9]+\))(?:[ ./-]?(?:[0-9]|\([0-9]+\)))*$").unwrap());
    if value.is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
        return false;
    }
    match key {
        "opening_hours" | "opening_hours:notes" => {
            value.trim() == value
                && value.chars().count() <= 255
                && !value.contains(['<', '>', '@'])
                && !value.contains("://")
                && !value.to_ascii_lowercase().contains("www.")
        }
        "price_range" => matches!(value, "$" | "$$" | "$$$" | "$$$$"),
        "contact:phone" => {
            let digits: Vec<_> = value.bytes().filter(u8::is_ascii_digit).collect();
            value.len() <= 64
                && PHONE.is_match(value)
                && (6..=15).contains(&digits.len())
                && digits.iter().any(|&d| d != digits[0])
        }
        "contact:email" => true,
        "website"
        | "website:menu"
        | "website:orders"
        | "website:reservation"
        | "contact:facebook"
        | "contact:instagram"
        | "contact:twitter"
        | "contact:youtube"
        | "contact:tiktok"
        | "contact:linkedin" => web_url(value),
        "reservation" => matches!(value, "yes" | "no"),
        "payment:cash"
        | "payment:credit_cards"
        | "payment:debit_cards"
        | "payment:visa"
        | "payment:mastercard"
        | "payment:american_express"
        | "payment:discover_card"
        | "payment:apple_pay"
        | "payment:google_pay"
        | "payment:contactless"
        | "payment:cheque"
        | "payment:paypal" => value == "yes",
        _ => false,
    }
}

pub async fn import(pool: &PgPool, path: &Path) -> Result<()> {
    let file = BufReader::new(std::fs::File::open(path)?);
    let mut tx = pool.begin().await?;
    sqlx::query("CREATE TEMP TABLE incoming (LIKE poi_enrichment INCLUDING INDEXES) ON COMMIT DROP")
        .execute(&mut *tx)
        .await?;
    let mut rows = Vec::new();
    let mut count = 0u64;
    let mut complete = false;
    for line in file.lines() {
        let line = line?;
        ensure!(!complete, "data after trailer");
        if let Some(n) = line.strip_prefix("END ") {
            ensure!(count == n.parse::<u64>()? && count > 0, "empty or incomplete enrichment snapshot");
            complete = true;
            continue;
        }
        let row: Observation = serde_json::from_str(&line).with_context(|| format!("observation {}", count + 1))?;
        ensure!(row.poi_id > 0 && row.version > 0 && !row.osm.is_empty(), "missing identity");
        for (k, f) in &row.fields {
            ensure!(
                allowed(k, &f.value)
                    && web_url(&f.source)
                    && row.sources.iter().any(|s| s["url"].as_str() == Some(&f.source)),
                "invalid {k} for POI {}",
                row.poi_id
            );
        }
        count += 1;
        rows.push(line);
        if rows.len() == 1000 {
            batch(&mut tx, &rows).await?;
            rows.clear();
        }
    }
    ensure!(complete, "missing snapshot trailer");
    batch(&mut tx, &rows).await?;
    sqlx::query("LOCK TABLE poi_enrichment IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    sqlx::query("DELETE FROM poi_enrichment").execute(&mut *tx).await?;
    let imported = sqlx::query(
        "INSERT INTO poi_enrichment SELECT e.* FROM incoming e JOIN pois p
        ON p.poi_id=e.poi_id AND p.version=e.version AND p.active AND e.osm=p.osm_type::text||'/'||p.osm_id::text",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    ensure!(imported > 0, "no active POI versions matched");
    // Only matched rows are published. Stream fixed-size hashes in stable
    // order so neither input ordering nor rejected rows affect the key.
    let mut digest = Sha256::new();
    {
        let mut hashes = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT sha256(convert_to(to_jsonb(e)::text, 'UTF8')) FROM poi_enrichment e ORDER BY poi_id",
        )
        .fetch(&mut *tx);
        while let Some(hash) = hashes.try_next().await? {
            digest.update(hash);
        }
    }
    sqlx::query("INSERT INTO enrichment_snapshot(digest) VALUES($1) ON CONFLICT(singleton) DO UPDATE SET digest=excluded.digest")
        .bind(hex::encode(digest.finalize())).execute(&mut *tx).await?;
    tx.commit().await?;
    tracing::info!("imported {imported} of {count} POI observations");
    Ok(())
}

async fn batch(conn: &mut sqlx::PgConnection, rows: &[String]) -> Result<()> {
    sqlx::query(
        "INSERT INTO incoming SELECT (j->>'poi_id')::bigint,j->>'osm',(j->>'version')::integer,j->'sources',j->'fields'
                 FROM (SELECT unnest($1::text[])::jsonb AS j) s",
    )
    .bind(rows)
    .execute(conn)
    .await?;
    Ok(())
}

pub type Corrections = HashMap<(i64, i32), BTreeMap<String, Field>>;

pub async fn load(conn: &mut sqlx::PgConnection) -> Result<Corrections> {
    let mut result = HashMap::new();
    let mut rows = sqlx::query_as::<_, (i64, i32, String)>(
        "SELECT e.poi_id,e.version,e.fields::text FROM poi_enrichment e JOIN pois p USING(poi_id,version)
         WHERE p.active AND e.fields <> '{}'::jsonb",
    )
    .fetch(conn);
    while let Some((id, version, raw)) = rows.try_next().await? {
        result.insert((id, version), serde_json::from_str(&raw)?);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[sqlx::test]
    #[ignore = "requires a PostgreSQL DATABASE_URL with permission to create a test database"]
    async fn snapshot_key_and_rows_stay_together(pool: PgPool) -> Result<()> {
        sqlx::query("INSERT INTO checkpoints VALUES (1, now(), 3, decode(repeat('00',32),'hex'), now(), true)")
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO pois VALUES ('node',1,1,1,true,'{}'), ('node',2,1,2,false,'{}')")
            .execute(&pool)
            .await?;
        let file = tempfile::NamedTempFile::new()?;
        let url = "https://example.org/";
        let row = |id: i64| {
            serde_json::json!({
                "poi_id": id, "version": 1, "osm": format!("node/{id}"),
                "sources": [{"url": url}], "fields": {"price_range": {"source": url, "value": "$"}}
            })
        };
        std::fs::write(file.path(), format!("{}\n{}\nEND 2\n", row(1), row(2)))?;
        import(&pool, file.path()).await?;
        // The same file now matches both rows, with no checkpoint change.
        sqlx::query("UPDATE pois SET active=true WHERE poi_id=2").execute(&pool).await?;
        let (mut prior, _, before) = db::build_snapshot(&pool, true).await?;
        import(&pool, file.path()).await?;
        let (mut current, _, after) = db::build_snapshot(&pool, true).await?;
        assert_ne!(before, after);
        assert_eq!(load(&mut prior).await?.len(), 1);
        assert_eq!(load(&mut current).await?.len(), 2);
        prior.commit().await?;
        current.commit().await?;
        // Reordering the same retained rows must not invalidate the key.
        std::fs::write(file.path(), format!("{}\n{}\nEND 2\n", row(2), row(1)))?;
        import(&pool, file.path()).await?;
        let (tx, _, reordered) = db::build_snapshot(&pool, true).await?;
        assert_eq!(reordered, after);
        tx.commit().await?;
        Ok(())
    }

    #[test]
    fn only_accept_price_tiers_and_well_formed_phones() {
        for tier in ["$", "$$", "$$$", "$$$$"] {
            assert!(allowed("price_range", tier));
        }
        for value in ["$$$$$", "$$-$$$", "$200", "Call for pricing"] {
            assert!(!allowed("price_range", value));
        }
        for number in ["800-233-2328", "(206) 555-1234", "+44 20 7946 0018"] {
            assert!(allowed("contact:phone", number));
        }
        for value in ["//800-233-2328", "0000000", "12345", "206--555-1234", "555-0123 ext 5"] {
            assert!(!allowed("contact:phone", value));
        }
    }

    #[test]
    fn limit_writable_fields() {
        assert!(allowed("opening_hours:notes", "Saturday by appointment only."));
        assert!(allowed("opening_hours", r#"Mo-Fr 09:00-17:00; Sa "By appointment""#));
        assert!(!allowed("opening_hours:kitchen", "Mo-Su 09:00-21:00"));
        assert!(!allowed("opening_hours:notes:conditional", "Sa"));
        for bad in [" ", "See https://example.org", "<html>", "line\nbreak", &"x".repeat(256)] {
            for key in ["opening_hours", "opening_hours:notes"] {
                assert!(!allowed(key, bad));
            }
        }
        assert!(allowed("payment:visa", "yes"));
        assert!(!allowed("payment:visa", "no"));
        assert!(!allowed("website:menu", "javascript:alert(1)"));
        for key in ["name", "lat", "source:opening_hours", "cardinal:poi_id", "addr:street"] {
            assert!(!allowed(key, "changed"));
        }
    }
}
