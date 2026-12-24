use crate::areas::Areas;
use airmail::{
    geometry,
    index::SearchHit,
    poi::{Kind, OsmRef, PlaceId},
};
use anyhow::{Context, Result, ensure};
use geo::Point;

use rusqlite::{Connection, OpenFlags, ToSql};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub struct Catalog {
    path: PathBuf,
    pub generation: String,
    pub objects: i64,
    pub stable: i64,
    pub counts: HashMap<String, i64>,
    pub areas: Areas,
}

fn connect(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

impl Catalog {
    pub fn load(dir: &Path, generation: String) -> Result<Self> {
        let path = dir.join("catalog.sqlite");
        let db = connect(&path)?;
        let (expected, objects, stable): (String, i64, i64) =
            db.query_row("SELECT generation,objects,stable FROM meta", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        ensure!(generation == expected, "catalog and OG generation differ");
        let areas = Areas::open(dir, &generation);
        areas.attach(&db)?;
        let counts: HashMap<String, i64> = db
            .prepare("SELECT term,n FROM counts")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        ensure!(
            crate::import::vocabulary().all(|key| counts.contains_key(&key)),
            "catalog lacks Explore terms required by this server, rebuild it"
        );
        Ok(Self {
            counts,
            path,
            generation,
            objects,
            stable,
            areas,
        })
    }
    pub fn connection(&self) -> Result<Connection> {
        let db = connect(&self.path)?;
        let generation: String = db.query_row("SELECT generation FROM meta", [], |r| r.get(0))?;
        ensure!(
            generation == self.generation,
            "catalog replaced while serving"
        );
        self.areas.attach(&db)?;
        Ok(db)
    }
    pub fn lookup(&self, db: &Connection, id: &PlaceId) -> Result<Option<SearchHit>> {
        match id {
            PlaceId::Poi(id) => match i64::try_from(*id) {
                Ok(id) => self.object(db, "poi", &id),
                Err(_) => Ok(None),
            },
            PlaceId::Osm(ty, id) => self.object(db, "osm", &format!("{}/{id}", ty.as_str())),
            PlaceId::Wof(id) => self.areas.lookup(db, *id),
            PlaceId::Postcode(key) => self.areas.postcode(db, key),
        }
    }

    pub fn by_row(&self, db: &Connection, id: i64) -> Result<SearchHit> {
        self.object(db, "rowid", &id)?
            .context("dangling spatial index entry")
    }

    fn object(
        &self,
        db: &Connection,
        column: &'static str,
        key: &dyn ToSql,
    ) -> Result<Option<SearchHit>> {
        let mut stmt = db.prepare_cached(&format!(
            "SELECT osm,version,poi,kind,x,y,importance,tags,shape FROM objects WHERE {column}=?"
        ))?;
        let mut rows = stmt.query([key])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let mut osm = OsmRef::decode(row.get_ref(0)?.as_str()?)?;
        osm.version = row.get(1)?;
        let poi = match row.get::<_, Option<i64>>(2)? {
            Some(id) => Some((
                u64::try_from(id)?,
                osm.version.context("stable ID missing version")?,
            )),
            None => None,
        };
        let kind = Kind::parse(row.get_ref(3)?.as_str()?).context("unknown kind")?;
        let center = Point::new(row.get(4)?, row.get(5)?);
        let shape = match row.get_ref(8)?.as_blob_or_null()? {
            Some(bytes) => geometry::from_wkb(bytes)?,
            None => center.into(),
        };
        Ok(Some(SearchHit {
            score: 0.,
            kind,
            center,
            geometry: shape,
            importance: row.get(6)?,
            poi,
            osm: Some(osm),
            pointer: None,
            local_id: None,
            admin_ids: self.areas.at(db, center)?,
            tags: serde_json::from_slice(row.get_ref(7)?.as_blob()?)?,
            wof: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_to_join_a_replaced_catalog() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("catalog.sqlite");
        let areas = Connection::open(tmp.path().join("areas.sqlite"))?;
        areas.execute_batch("CREATE TABLE link(generation TEXT); INSERT INTO link VALUES('A');")?;
        let writer = Connection::open(&path)?;
        writer
            .execute_batch("CREATE TABLE meta(generation TEXT); INSERT INTO meta VALUES('A');")?;
        let catalog = Catalog {
            path,
            generation: "A".into(),
            objects: 0,
            stable: 0,
            areas: Areas::open(tmp.path(), "A"),
            counts: HashMap::new(),
        };
        drop(catalog.connection()?);
        areas.execute("UPDATE link SET generation='B'", [])?;
        assert!(catalog.connection().is_err());
        areas.execute("UPDATE link SET generation='A'", [])?;
        writer.execute("UPDATE meta SET generation='B'", [])?;
        assert!(catalog.connection().is_err());
        Ok(())
    }
}
