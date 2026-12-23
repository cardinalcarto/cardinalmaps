//! Look up only the WOF areas and postcodes needed by this request.
//! The same generation is checked on each read-only SQLite connection.
use airmail::{
    geometry,
    index::{SearchHit, name_key},
    poi::{Kind, WofPlace, one_per_placetype, postcode_key},
};
use anyhow::{Context, Result, ensure};
use geo::{Intersects, Point};
use rusqlite::{Connection, OptionalExtension};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub struct Areas {
    path: PathBuf,
    generation: String,
}
impl Areas {
    pub fn open(dir: &Path, generation: &str) -> Self {
        Self {
            path: dir.join("areas.sqlite"),
            generation: generation.to_owned(),
        }
    }
    pub fn attach(&self, db: &Connection) -> Result<()> {
        db.execute(
            "ATTACH DATABASE ? AS wof",
            [self.path.to_str().context("area path")?],
        )?;
        let id: String = db.query_row("SELECT generation FROM wof.link", [], |r| r.get(0))?;
        ensure!(id == self.generation, "area pack generation mismatch");
        db.execute_batch("PRAGMA query_only=ON")?;
        Ok(())
    }
    pub fn at(&self, db: &Connection, p: Point) -> Result<Vec<u64>> {
        let mut q = db.prepare_cached(
            "SELECT a.id,a.parents,a.shape FROM wof.bounds b CROSS JOIN wof.areas a ON a.id=b.id
              WHERE b.west<=?1 AND b.east>=?1 AND b.south<=?2 AND b.north>=?2
              UNION ALL SELECT a.id,a.parents,NULL FROM wof.points b CROSS JOIN wof.areas a ON a.id=b.id WHERE b.x=?1 AND b.y=?2",
        )?;
        let mut rows = q.query([p.x(), p.y()])?;
        let mut ids = vec![];
        while let Some(r) = rows.next()? {
            if let Some(data) = r.get_ref(2)?.as_blob_or_null()?
                && !geometry::from_wkb(data)?.intersects(&p)
            {
                continue;
            }
            ids.push(u64::try_from(r.get::<_, i64>(0)?)?);
            ids.extend(serde_json::from_slice::<Vec<u64>>(
                r.get_ref(1)?.as_blob()?,
            )?);
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }
    pub fn summaries(
        &self,
        db: &Connection,
        ids: impl IntoIterator<Item = u64>,
    ) -> Result<HashMap<u64, WofPlace>> {
        let mut q = db.prepare_cached("SELECT summary FROM wof.areas WHERE id=?")?;
        let mut ans = HashMap::new();
        for id in ids {
            if ans.contains_key(&id) {
                continue;
            }
            if let Some(data) = q
                .query_row([i64::try_from(id)?], |r| r.get::<_, Vec<u8>>(0))
                .optional()?
            {
                ans.insert(id, serde_json::from_slice(&data)?);
            }
        }
        Ok(ans)
    }
    pub fn lookup(&self, db: &Connection, id: u64) -> Result<Option<SearchHit>> {
        let Ok(id) = i64::try_from(id) else {
            return Ok(None);
        };
        let mut q = db.prepare_cached(
            "SELECT x,y,importance,parents,summary,shape FROM wof.areas WHERE id=?",
        )?;
        let mut rows = q.query([id])?;
        let Some(r) = rows.next()? else {
            return Ok(None);
        };
        let center = Point::new(r.get(0)?, r.get(1)?);
        let shape = match r.get_ref(5)?.as_blob_or_null()? {
            None => center.into(),
            Some(s) => geometry::from_wkb(s)?,
        };
        Ok(Some(SearchHit {
            kind: Kind::Admin,
            wof: Some(serde_json::from_slice(r.get_ref(4)?.as_blob()?)?),
            center,
            geometry: shape,
            admin_ids: serde_json::from_slice(r.get_ref(3)?.as_blob()?)?,
            importance: r.get(2)?,
            score: 0.,
            tags: vec![],
            pointer: None,
            osm: None,
            poi: None,
            local_id: None,
        }))
    }
    pub fn link(
        &self,
        db: &Connection,
        layer: &str,
        name: &str,
        point: Point,
    ) -> Result<Option<SearchHit>> {
        let name = name_key(name);
        let ids = self.at(db, point)?;
        let mut q = db.prepare_cached("SELECT aliases FROM wof.areas WHERE id=?")?;
        let mut candidate = None;
        for (id, place) in self.summaries(db, ids)? {
            if place.placetype != layer {
                continue;
            }
            let data: Vec<u8> = q.query_row([i64::try_from(id)?], |r| r.get(0))?;
            if serde_json::from_slice::<Vec<String>>(&data)?.contains(&name) {
                if candidate.is_some() {
                    return Ok(None);
                }
                candidate = Some(id);
            }
        }
        match candidate {
            None => Ok(None),
            Some(id) => self.lookup(db, id),
        }
    }
    pub fn country(&self, db: &Connection, ids: &[u64]) -> Result<Option<String>> {
        let summaries = self.summaries(db, ids.iter().copied())?;
        Ok(
            one_per_placetype(ids.iter().filter_map(|id| summaries.get(id)).collect())
                .into_iter()
                .find_map(|a| a.country.clone()),
        )
    }
    pub fn postcode(&self, db: &Connection, key: &str) -> Result<Option<SearchHit>> {
        let mut q =
            db.prepare_cached("SELECT code,x,y FROM wof.codes WHERE k=? ORDER BY seq DESC")?;
        let mut rows = q.query([key])?;
        while let Some(r) = rows.next()? {
            let center = Point::new(r.get(1)?, r.get(2)?);
            let code: String = r.get(0)?;
            let admin_ids = self.at(db, center)?;
            if !self
                .country(db, &admin_ids)?
                .is_some_and(|cc| postcode_key(&cc, &code) == key)
            {
                continue;
            }
            return Ok(Some(SearchHit {
                score: 0.,
                kind: Kind::Postcode,
                center,
                geometry: center.into(),
                tags: vec![
                    ("postal_code".into(), code.clone()),
                    ("addr:postcode".into(), code),
                ],
                admin_ids,
                osm: None,
                poi: None,
                pointer: None,
                wof: None,
                local_id: None,
                importance: 0.,
            }));
        }
        Ok(None)
    }
}
