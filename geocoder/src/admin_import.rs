//! Stream WOF twice so the build keeps only ancestor metadata in memory.
//! Serving uses the on-disk spatial index and never scans all OG records.
use crate::areas::Areas;
use airmail::{
    geometry,
    index::name_key,
    poi::{is_containing_admin, postcode_key},
    wof::{self, WofName, WofRecord},
};
use anyhow::{Result, ensure};
use geo::{BoundingRect, Point};
use open_geocode::{pack::Reader, record::Layer};
use rusqlite::{Connection, params};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, DeserializeSeed, Error, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use std::{collections::HashMap, fmt, fs::File, io::BufReader, path::Path};

/// A place as the service sends it (see `wof_service/README.md`).
#[derive(Deserialize)]
struct Place {
    id: u64,
    placetype: String,
    /// `[lang, tag, abbr, name]`.
    names: Vec<(String, String, bool, String)>,
    #[serde(default)]
    ancestors: Vec<u64>,
    country: Option<String>,
    population: Option<u64>,
    population_rank: Option<u32>,
    #[serde(default)]
    lang_x_spoken: Vec<String>,
    label: Option<[f64; 2]>,
    geometry: Option<geojson::Geometry>,
    #[serde(default)]
    ancestor_only: bool,
}
fn record(place: Place) -> Result<WofRecord> {
    Ok(WofRecord {
        id: place.id,
        placetype: place.placetype,
        names: place
            .names
            .into_iter()
            .map(|(lang, tag, abbr, name)| WofName {
                lang,
                tag,
                abbr,
                name,
            })
            .collect(),
        ancestors: place.ancestors,
        population: place.population,
        population_rank: place.population_rank,
        country: place.country,
        languages: place.lang_x_spoken,
        label: place.label.map(|[x, y]| Point::new(x, y)),
        boundary: place.geometry.map(TryInto::try_into).transpose()?,
    })
}

#[derive(Deserialize)]
struct Parent {
    id: u64,
    placetype: String,
    population: Option<u64>,
    population_rank: Option<u32>,
}

// Use serde's sequence interface. The WOF endpoint also returns compact
// JSON with the entire array on one line.
struct Places<T, F>(F, std::marker::PhantomData<T>);

impl<'de, T: DeserializeOwned, F: FnMut(T) -> Result<()>> DeserializeSeed<'de>
    for &mut Places<T, F>
{
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, T: DeserializeOwned, F: FnMut(T) -> Result<()>> Visitor<'de> for &mut Places<T, F> {
    type Value = ();
    fn expecting(&self, fmt: &mut fmt::Formatter) -> fmt::Result {
        fmt.write_str("WOF response containing a places array")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let mut seen = false;
        while let Some(key) = map.next_key::<String>()? {
            if key == "places" {
                if seen {
                    return Err(M::Error::duplicate_field("places"));
                }
                map.next_value_seed(&mut *self)?;
                seen = true;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        if !seen {
            return Err(M::Error::missing_field("places"));
        }
        Ok(())
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
        while let Some(item) = seq.next_element()? {
            (self.0)(item).map_err(S::Error::custom)?;
        }
        Ok(())
    }
}
fn stream<T: DeserializeOwned>(path: &Path, mut visit: impl FnMut(T) -> Result<()>) -> Result<()> {
    let mut reader = serde_json::Deserializer::from_reader(BufReader::new(File::open(path)?));
    (&mut reader).deserialize_map(&mut Places(&mut visit, std::marker::PhantomData::<T>))?;
    reader.end()?;
    Ok(())
}

fn write_areas(path: &Path, db: &Connection) -> Result<()> {
    let mut parent = HashMap::new();
    stream(path, |p: Parent| {
        parent.insert(
            p.id,
            WofRecord {
                id: p.id,
                placetype: p.placetype,
                population: p.population,
                population_rank: p.population_rank,
                ..Default::default()
            },
        );
        Ok(())
    })?;
    eprintln!("{} parent records", parent.len());
    db.execute_batch("
    CREATE TABLE wof.areas(id INTEGER PRIMARY KEY,x REAL,y REAL,importance REAL,parents BLOB,summary BLOB,aliases BLOB,shape BLOB);
    CREATE VIRTUAL TABLE wof.bounds USING rtree(id,west,east,south,north);
    CREATE TABLE wof.points(x REAL,y REAL,id INTEGER,PRIMARY KEY(x,y,id)) WITHOUT ROWID;")?;

    let mut stored = 0;
    let mut polygons = 0;
    stream(path, |p: Place| {
        let link = !p.ancestor_only;
        let r = record(p)?;
        let Some(doc) = wof::admin_document(&r, |id| parent.get(&id), &[]) else {
            return Ok(());
        };
        let Some(area) = doc.wof else { return Ok(()) };
        let mut keys = vec![];
        if link {
            for n in r.names.iter().filter(|n| n.is_searchable()) {
                keys.push(name_key(&n.name))
            }
        }
        keys.sort_unstable();
        keys.dedup();
        let id = i64::try_from(r.id)?;
        let shape = if let geo::Geometry::Point(point) = doc.geometry {
            if is_containing_admin(&r.placetype) {
                db.prepare_cached("INSERT INTO wof.points VALUES(?,?,?)")?
                    .execute(params![point.x(), point.y(), id])?;
            }
            None
        } else {
            if is_containing_admin(&r.placetype)
                && let Some(b) = doc.geometry.bounding_rect()
            {
                db.prepare_cached("INSERT INTO wof.bounds VALUES(?,?,?,?,?)")?
                    .execute(params![id, b.min().x, b.max().x, b.min().y, b.max().y])?;
            }
            polygons += 1;
            Some(geometry::to_wkb(&doc.geometry)?)
        };
        db.prepare_cached("INSERT INTO wof.areas VALUES(?,?,?,?,?,?,?,?)")?
            .execute(params![
                id,
                doc.center.x(),
                doc.center.y(),
                doc.importance,
                serde_json::to_vec(&doc.admin_ids)?,
                serde_json::to_vec(&area)?,
                serde_json::to_vec(&keys)?,
                shape
            ])?;
        stored += 1;
        Ok(())
    })?;

    ensure!(stored > 0, "WOF export has no usable places");
    eprintln!("{stored} areas of which {polygons} polygons");
    Ok(())
}

pub fn build(path: &Path, dir: &Path, pack: &Reader, generation: &str) -> Result<()> {
    let output = dir.join("areas.sqlite");
    ensure!(!output.exists(), "refusing to replace an area catalog");
    let lookup = Areas::open(dir, generation);
    let mut db = Connection::open_in_memory()?;
    db.execute(
        "ATTACH DATABASE ? AS wof",
        [output
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid area path"))?],
    )?;
    db.execute_batch("PRAGMA wof.cache_size=-262144")?;
    let tx = db.transaction()?;
    write_areas(path, &tx)?;
    tx.execute_batch(
        "CREATE TABLE wof.link(generation TEXT NOT NULL);
         CREATE TABLE wof.codes(k TEXT,seq INTEGER,code TEXT,x REAL,y REAL,
             PRIMARY KEY(k,seq)) WITHOUT ROWID;",
    )?;
    tx.execute("INSERT INTO link VALUES(?)", [generation.trim()])?;
    let (mut n, mut missing, mut skipped) = (0, 0, 0);
    for i in 0..pack.records().record_count() {
        if pack.records().header(i)?.layer != Layer::Postcode {
            continue;
        }
        let rec = pack.record_summary(i)?;
        let Some(point) = rec.point else { continue };
        let cc = if let Some((cc, _)) = rec
            .id
            .split_once(":postcode:")
            .and_then(|(_, s)| s.split_once(':'))
        {
            cc.to_string()
        } else {
            missing += 1;
            let ids = lookup.at(&tx, geo::Point::new(point.lon, point.lat))?;

            let Some(cc) = lookup.country(&tx, &ids)? else {
                skipped += 1;
                continue;
            };
            cc
        };
        tx.prepare_cached("INSERT INTO codes VALUES(?,?,?,?,?)")?
            .execute(params![
                postcode_key(&cc, &rec.name),
                i as i64,
                rec.name,
                point.lon,
                point.lat
            ])?;
        n += 1;
    }
    tx.commit()?;
    eprintln!(
        "{n} postcode records, {missing} without OG country, of which {skipped} also lack a WOF country"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn administrative_layers_require_an_unambiguous_containing_namesake() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("wof.json");
        let places = [
            ("county", "West County"),
            ("borough", "West"),
            ("locality", "West"),
            ("localadmin", "West"),
            ("macroregion", "Ouest"),
        ];
        let data: Vec<_>=places.iter().enumerate().map(|(i,(kind,name))|json!({
            "id":i+1,"placetype":kind,"names":[["eng","preferred",false,name]],"label":[1.,1.]
        })).collect();
        std::fs::write(&source, serde_json::to_vec(&json!({"places":data}))?)?;
        let db = Connection::open_in_memory()?;
        db.execute_batch("ATTACH DATABASE ':memory:' AS wof")?;
        write_areas(&source, &db)?;
        let areas = Areas::open(dir.path(), "test");
        let lookup = |layer: &str, names: &[&str]| -> Result<Option<u64>> {
            Ok(areas
                .link(&db, layer, names.iter().copied(), Point::new(1., 1.))?
                .and_then(|hit| hit.wof.map(|a| a.id)))
        };
        assert_eq!(lookup("district", &["West County"])?, Some(1));
        assert_eq!(lookup("district", &["West"])?, Some(2));
        assert_eq!(lookup("locality", &["West"])?, Some(3));
        assert_eq!(lookup("region", &["West", "Ouest"])?, Some(5));
        assert_eq!(lookup("district", &["West", "West County"])?, None);
        assert_eq!(lookup("country", &["West"])?, None);
        Ok(())
    }

    #[test]
    fn link_compact_wof_export_by_containment_and_name() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("wof.json");
        let data = json!({"metadata":{"ignored":true},"places":[{
            "id":23,"placetype":"locality","names":[["eng","preferred",false,"Seattle"]],
            "label":[1.,1.],"country":"US","geometry":{"type":"Polygon","coordinates":[[[0.,0.],[2.,0.],[0.,2.],[0.,0.]]]}
        }]});
        std::fs::write(&source, serde_json::to_vec(&data)?)?;
        let db = Connection::open_in_memory()?;
        db.execute(
            "ATTACH DATABASE ? AS wof",
            [dir.path().join("areas.sqlite").to_str().unwrap()],
        )?;
        write_areas(&source, &db)?;
        db.execute_batch(
            "CREATE TABLE wof.link(generation TEXT); INSERT INTO wof.link VALUES('first')",
        )?;
        drop(db);
        let db = Connection::open_in_memory()?;
        let areas = Areas::open(dir.path(), "first");
        areas.attach(&db)?;
        let inside = Point::new(0.5, 0.5);
        let area = areas.link(&db, "locality", ["seattle"], inside)?.unwrap();
        assert_eq!(area.wof.unwrap().id, 23);
        assert!(areas.link(&db, "locality", ["Tacoma"], inside)?.is_none());
        assert!(areas.at(&db, Point::new(1.5, 1.5))?.is_empty());
        assert!(
            Areas::open(dir.path(), "second")
                .attach(&Connection::open_in_memory()?)
                .is_err()
        );
        Ok(())
    }
}
