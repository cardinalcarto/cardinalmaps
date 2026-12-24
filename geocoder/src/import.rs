//! Keep the original OSM objects separately from OG's merged search records.
//! The PBF must have LocationsOnWays and Cardinal's versioned POI tags.
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use airmail::{
    explore::{OsmQuery, Predicate, filters},
    geometry,
    poi::{Kind, OsmType},
};
use airmail_importance::{
    multipolygon::{self, Role},
    osm::{is_area, is_name_key},
};
use anyhow::{Context, Result, ensure};
use geo::{Geometry, LineString, Point, Polygon};
use osmpbf::{Blob, BlobDecode, BlobReader, Element, RelMemberType, Relation};
use rusqlite::{Connection, params};

use rayon::prelude::*;

// Only index values the vocabulary can use. Missing-key tests are
// evaluated on the original tags, never inferred from these postings.
type Terms = HashMap<&'static str, HashSet<&'static str>>;
fn explore_terms() -> Terms {
    fn collect(q: &OsmQuery, terms: &mut Terms) {
        match q {
            OsmQuery::Term(Predicate::Exact(t)) => {
                terms.entry(t.key).or_default().insert(t.value);
            }
            OsmQuery::All(xs) | OsmQuery::Any(xs) => {
                for x in xs {
                    collect(x, terms)
                }
            }
            OsmQuery::Term(_) => {}
        }
    }
    let mut terms = Terms::new();
    for f in filters() {
        collect(&f.osm, &mut terms)
    }
    terms
}

// Store even zero-count terms. A newer server must not mistake a
// predicate the build did not index for a predicate with no matches.
pub fn vocabulary() -> impl Iterator<Item = String> {
    explore_terms()
        .into_iter()
        .flat_map(|(key, values)| {
            values
                .into_iter()
                .map(move |value| format!("{key}={value}"))
        })
        .chain(std::iter::once("opening_hours".to_string()))
}

fn postings(terms: &Terms, tags: &[(&str, &str)]) -> Vec<String> {
    let mut found = Vec::new();
    for &(key, value) in tags {
        if key == "opening_hours" {
            found.push("opening_hours".to_owned());
        }
        if let Some(values) = terms.get(key) {
            for part in value.split(';') {
                let part = part.trim().to_ascii_lowercase();
                if values.contains(part.as_str()) {
                    found.push(format!("{key}={part}"))
                }
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

type Tags<'a> = Vec<(&'a str, &'a str)>;

struct Row {
    osm: String,
    version: Option<i32>,
    stable: Option<i64>,
    kind: Kind,
    center: Point,
    importance: f64,
    tags: Vec<u8>,
    wkb: Option<Vec<u8>>,
    postings: Vec<String>,
}
struct Writer<'a> {
    terms: &'a Terms,
    rows: Vec<Row>,
    incomplete: u64,
}
impl Writer<'_> {
    fn write(
        &mut self,
        ty: OsmType,
        id: i64,
        version: Option<i32>,
        tags: Tags<'_>,
        shape: impl FnOnce() -> Option<Geometry<f64>>,
    ) -> Result<()> {
        if tags.is_empty() {
            return Ok(());
        }
        let tag = |k: &str| tags.iter().find(|(key, _)| *key == k).map(|(_, v)| *v);
        let stable = tag("cardinal:poi_id").map(str::parse::<i64>).transpose()?;
        let version = version.filter(|&v| v > 0);
        if let Some(poi) = stable {
            let patched = tag("cardinal:version")
                .context("POI missing cardinal:version")?
                .parse::<i32>()?;
            ensure!(
                poi > 0 && patched > 0 && version == Some(patched),
                "invalid identity on {}/{id}",
                ty.as_str()
            );
        }
        let named = tags.iter().any(|(k, _)| is_name_key(k));
        let postings = postings(self.terms, &tags);
        let kind = if named && stable.is_some() {
            Kind::Poi
        } else if named && tag("highway").is_some() && ty == OsmType::Way {
            Kind::Street
        } else if named || tag("brand").is_some() {
            Kind::Poi
        } else if tag("addr:housenumber").is_some() {
            Kind::Address
        } else if stable.is_some() || !postings.is_empty() {
            Kind::Poi
        } else {
            return Ok(());
        };
        let Some((shape, center)) = shape().and_then(stored_shape) else {
            self.incomplete += 1;
            return Ok(());
        };
        let importance = tag("cardinal:importance")
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.);
        let raw: Vec<_> = tags
            .iter()
            .filter(|(k, _)| !k.starts_with("cardinal:"))
            .collect();
        let wkb = if matches!(shape, Geometry::Point(_)) {
            None
        } else {
            Some(geometry::to_wkb(&shape)?)
        };
        let osm = format!("{}/{id}", ty.as_str());

        self.rows.push(Row {
            osm,
            version,
            stable,
            kind,
            center,
            importance,
            tags: serde_json::to_vec(&raw)?,
            wkb,
            postings,
        });
        Ok(())
    }
}

// A checkpoint counts complete batches. Keep the batch sizes fixed across
// machines so changing Rayon parallelism cannot change which rows are skipped.
const BLOCKS: usize = 96;
const RELATION_BLOCKS: usize = 32;
type Lines = HashMap<i64, Vec<(f64, f64)>>;
type Points = HashMap<i64, Point>;

fn stored_shape(shape: Geometry) -> Option<(Geometry, Point)> {
    let shape = geometry::simplify(geometry::normalize(shape)?, geometry::MAX_VERTICES);
    let center = geometry::representative_point(&shape)?;
    Some((shape, center))
}

fn is_polygon(r: &Relation<'_>) -> bool {
    r.tags()
        .any(|(k, v)| k == "type" && matches!(v, "multipolygon" | "boundary"))
}

fn is_group(r: &Relation<'_>) -> bool {
    r.members()
        .all(|m| m.member_type == RelMemberType::Relation)
        && !is_polygon(r)
}

fn needed_relation(r: &Relation<'_>) -> bool {
    r.tags().any(|(key, value)| {
        key == "cardinal:poi_id" || key == "type" && matches!(value, "multipolygon" | "boundary")
    })
}

#[derive(Default)]
struct MemberIds {
    nodes: HashSet<i64>,
    ways: HashSet<i64>,
    relations: HashSet<i64>,
}

fn member_ids(path: &Path) -> Result<MemberIds> {
    let mut needed = MemberIds::default();
    let mut reader = BlobReader::from_path(path)?;
    loop {
        let batch = reader
            .by_ref()
            .take(BLOCKS)
            .collect::<osmpbf::Result<Vec<_>>>()?;
        if batch.is_empty() {
            break;
        }
        let groups = batch
            .par_iter()
            .map(|blob| -> Result<_> {
                let mut ids = vec![];
                if let BlobDecode::OsmData(block) = blob.decode()? {
                    for element in block.elements() {
                        if let Element::Relation(r) = element
                            && needed_relation(&r)
                        {
                            let nested = is_group(&r);
                            ids.extend(
                                r.members()
                                    .filter(|m| nested || m.member_type != RelMemberType::Relation)
                                    .map(|m| (m.member_type, m.member_id)),
                            );
                        }
                    }
                }
                Ok(ids)
            })
            .collect::<Result<Vec<_>>>()?;
        for (kind, id) in groups.into_iter().flatten() {
            match kind {
                RelMemberType::Node => needed.nodes.insert(id),
                RelMemberType::Way => needed.ways.insert(id),
                RelMemberType::Relation => needed.relations.insert(id),
            };
        }
    }
    Ok(needed)
}

struct Block {
    rows: Vec<Row>,
    nodes: Vec<(i64, Point)>,
    ways: Vec<(i64, Vec<(f64, f64)>)>,
    located: u64,
    relations: bool,
    incomplete: u64,
}

fn decode(
    blob: &Blob,
    terms: &Terms,
    needed_nodes: &HashSet<i64>,
    needed: &HashSet<i64>,
    skip: bool,
) -> Result<Block> {
    let mut writer = Writer {
        terms,
        incomplete: 0,
        rows: vec![],
    };
    let mut ns = vec![];
    let mut ms = vec![];
    let mut ways = 0u64;
    let mut relation = false;
    if let BlobDecode::OsmData(block) = blob.decode()? {
        for element in block.elements() {
            match element {
                Element::DenseNode(n) => {
                    let point = Point::new(n.lon(), n.lat());
                    if needed_nodes.contains(&n.id()) {
                        ns.push((n.id(), point));
                    }
                    if skip {
                        continue;
                    }
                    writer.write(
                        OsmType::Node,
                        n.id(),
                        n.info().map(|i| i.version()),
                        n.tags().collect(),
                        || Some(point.into()),
                    )
                }
                Element::Node(n) => {
                    let point = Point::new(n.lon(), n.lat());
                    if needed_nodes.contains(&n.id()) {
                        ns.push((n.id(), point));
                    }
                    if skip {
                        continue;
                    }
                    writer.write(
                        OsmType::Node,
                        n.id(),
                        n.info().version(),
                        n.tags().collect(),
                        || Some(point.into()),
                    )
                }
                Element::Way(w) => {
                    let tags: Tags = w.tags().collect();
                    let points = || {
                        w.node_locations()
                            .map(|n| (n.lon(), n.lat()))
                            .collect::<Vec<_>>()
                    };
                    if w.node_locations().next().is_some() {
                        ways += 1
                    }
                    if needed.contains(&w.id()) {
                        ms.push((w.id(), points()));
                    }
                    if skip {
                        continue;
                    }
                    let area = is_area(tags.iter().copied());
                    writer.write(OsmType::Way, w.id(), w.info().version(), tags, || {
                        let line = LineString::from(points());
                        if line.0.len() < 2 {
                            return None;
                        }
                        if area && line.is_closed() && line.0.len() >= 4 {
                            Some(Polygon::new(line, vec![]).into())
                        } else {
                            Some(line.into())
                        }
                    })
                }

                Element::Relation(_) => {
                    relation = true;
                    Ok(())
                }
            }?;
        }
    }

    Ok(Block {
        rows: writer.rows,
        nodes: ns,
        ways: ms,
        located: ways,
        relations: relation,
        incomplete: writer.incomplete,
    })
}

fn relation_shape(r: &Relation<'_>, nodes: &Points, members: &Lines) -> Option<Geometry<f64>> {
    // For routes, waterways and sites retain actual member lines.
    // A node-only group can still be pinned to a member.
    if !is_polygon(r) {
        let lines: Vec<_> = r
            .members()
            .filter(|m| m.member_type == RelMemberType::Way)
            .filter_map(|m| members.get(&m.member_id))
            .filter(|v| v.len() >= 2)
            .map(|v| LineString::from(v.clone()))
            .collect();
        if !lines.is_empty() {
            return Some(geo::MultiLineString(lines).into());
        }
        return r
            .members()
            .filter(|m| m.member_type == RelMemberType::Node)
            .find_map(|m| nodes.get(&m.member_id).copied())
            .map(Geometry::Point);
    }
    let lines = r
        .members()
        .filter(|m| m.member_type == RelMemberType::Way)
        .filter_map(|m| {
            Some((
                Role::parse(m.role().ok()?)?,
                members.get(&m.member_id)?.clone(),
            ))
        })
        .collect();
    multipolygon::assemble(lines)
        .map(Geometry::MultiPolygon)
        .or_else(|| {
            // A clipped boundary may not close within this extract.
            // Only use an explicit label point or administrative seat.
            r.members()
                .filter(|m| {
                    m.member_type == RelMemberType::Node
                        && matches!(m.role(), Ok("label" | "admin_centre"))
                })
                .find_map(|m| nodes.get(&m.member_id).copied())
                .map(Geometry::Point)
        })
}

// Parents and children can occur in either order. Read the buffered
// relation blocks for direct child shapes before writing any groups.
// Restrict this to one hop: a reference cycle cannot invent a location.
fn child_points(
    blobs: &[Blob],
    wanted: &HashSet<i64>,
    nodes: &Points,
    members: &Lines,
) -> Result<Points> {
    if wanted.is_empty() {
        return Ok(Points::new());
    }
    blobs
        .par_iter()
        .map(|blob| -> Result<Points> {
            let mut points = Points::new();
            if let BlobDecode::OsmData(block) = blob.decode()? {
                for element in block.elements() {
                    if let Element::Relation(r) = element
                        && wanted.contains(&r.id())
                        && needed_relation(&r)
                        && let Some((_, center)) =
                            relation_shape(&r, nodes, members).and_then(stored_shape)
                    {
                        points.insert(r.id(), center);
                    }
                }
            }
            Ok(points)
        })
        .try_reduce(Points::new, |mut a, b| {
            a.extend(b);
            Ok(a)
        })
}

fn relations(
    blob: &Blob,
    terms: &Terms,
    nodes: &Points,
    members: &Lines,
    children: &Points,
) -> Result<(Vec<Row>, u64)> {
    let mut writer = Writer {
        terms,
        rows: vec![],
        incomplete: 0,
    };
    if let BlobDecode::OsmData(block) = blob.decode()? {
        for element in block.elements() {
            if let Element::Relation(r) = element
                && needed_relation(&r)
            {
                let tags: Tags = r.tags().collect();
                writer.write(OsmType::Relation, r.id(), r.info().version(), tags, || {
                    if is_group(&r) {
                        // Normalize a group (e.g. a station complex) to a real
                        // member point. Only the parent's own tags and ID apply.
                        let points = r
                            .members()
                            .filter_map(|m| children.get(&m.member_id).copied())
                            .collect();
                        return Some(Geometry::MultiPoint(geo::MultiPoint(points)));
                    }
                    relation_shape(&r, nodes, members)
                })?;
            }
        }
    }
    Ok((writer.rows, writer.incomplete))
}

struct Batch {
    number: usize,
    rows: Vec<Vec<Row>>,
    incomplete: u64,
}

// Rayon preserves input order on collection. The SQLite writer consumes
// bounded batches in that order while workers prepare the next batch.
fn produce(path: &Path, skip: usize, tx: std::sync::mpsc::SyncSender<Batch>) -> Result<()> {
    let terms = explore_terms();
    let MemberIds {
        nodes: needed_nodes,
        ways: needed,
        relations: wanted,
    } = member_ids(path)?;
    let mut nodes = Points::new();
    let mut members = Lines::new();
    let mut pending = vec![];
    let mut blobs = BlobReader::from_path(path)?;
    let mut number = 0;
    let mut located = 0;
    loop {
        let batch = blobs
            .by_ref()
            .take(BLOCKS)
            .collect::<osmpbf::Result<Vec<_>>>()?;
        if batch.is_empty() {
            break;
        }
        number += 1;
        let parts = batch
            .par_iter()
            .map(|blob| decode(blob, &terms, &needed_nodes, &needed, number <= skip))
            .collect::<Result<Vec<_>>>()?;
        let mut rows = Vec::with_capacity(batch.len());
        let mut incomplete = 0;
        for (blob, part) in batch.into_iter().zip(parts) {
            if part.relations {
                pending.push(blob);
            }
            nodes.extend(part.nodes);
            members.extend(part.ways);
            located += part.located;
            incomplete += part.incomplete;
            rows.push(part.rows);
        }
        if number > skip {
            tx.send(Batch {
                number,
                rows,
                incomplete,
            })
            .map_err(|_| anyhow::anyhow!("catalog writer closed"))?;
        }
    }
    ensure!(
        located > 0,
        "no way coordinates found, supply LocationsOnWays"
    );
    drop((needed, needed_nodes));
    let children = child_points(&pending, &wanted, &nodes, &members)?;
    for batch in pending.chunks(RELATION_BLOCKS) {
        number += 1;
        if number <= skip {
            continue;
        }
        let parts = batch
            .par_iter()
            .map(|blob| relations(blob, &terms, &nodes, &members, &children))
            .collect::<Result<Vec<_>>>()?;
        let incomplete = parts.iter().map(|r| r.1).sum();
        let rows = parts.into_iter().map(|r| r.0).collect();
        tx.send(Batch {
            number,
            rows,
            incomplete,
        })
        .map_err(|_| anyhow::anyhow!("catalog writer closed"))?;
    }
    ensure!(number >= skip, "input shorter than checkpoint");
    Ok(())
}

#[derive(Default)]
struct Progress {
    batch: usize,
    count: i64,
    stable: i64,
    incomplete: i64,
}
impl Progress {
    fn append(&mut self, db: &Connection, batch: Batch) -> Result<()> {
        ensure!(batch.number == self.batch + 1, "out-of-order catalog batch");
        let mut object = db.prepare_cached(
            "INSERT INTO objects(osm,version,poi,kind,x,y,importance,tags,shape)
             VALUES(?,?,?,?,?,?,?,?,?)",
        )?;
        let mut pin = db.prepare_cached("INSERT INTO pins VALUES(?,?,?,?)")?;
        for row in batch.rows.into_iter().flatten() {
            object.execute(params![
                row.osm,
                row.version,
                row.stable,
                row.kind.as_str(),
                row.center.x(),
                row.center.y(),
                row.importance,
                row.tags,
                row.wkb
            ])?;
            let id = db.last_insert_rowid();
            self.count += 1;
            self.stable += i64::from(row.stable.is_some());
            for term in row.postings {
                pin.execute(params![term, row.center.y(), row.center.x(), id])?;
            }
        }
        self.batch = batch.number;
        self.incomplete += i64::try_from(batch.incomplete)?;
        Ok(())
    }

    fn checkpoint(&self, tx: rusqlite::Transaction<'_>) -> Result<()> {
        tx.execute(
            "UPDATE progress SET n=?,stable=?,lost=?,batch=?",
            params![
                self.count,
                self.stable,
                self.incomplete,
                i64::try_from(self.batch)?
            ],
        )?;
        tx.commit()?;
        eprintln!(
            "{} objects, {} stable POIs, {} missing geometry",
            self.count, self.stable, self.incomplete
        );
        Ok(())
    }
}

// Resume is only for a stopped build with the same immutable inputs and
// binary. SQLite commits progress with the corresponding objects and pins.
pub fn catalog(path: &Path, output: &Path, generation: &str, resume: bool) -> Result<()> {
    ensure!(
        resume == output.exists(),
        "resume requires an unfinished catalog, otherwise use a fresh directory"
    );
    let meta = path.metadata()?;
    let source = format!(
        "{:?}:{}:{:?}",
        path.canonicalize()?,
        meta.len(),
        meta.modified()?
    );
    let mut db = Connection::open(output)?;
    db.execute_batch("PRAGMA cache_size=-6291456; PRAGMA temp_store=FILE; PRAGMA threads=4;")?;
    if !resume {
        let tx = db.transaction()?;
        tx.execute_batch("
        CREATE TABLE objects(
            id INTEGER PRIMARY KEY, osm TEXT NOT NULL, version INTEGER, poi INTEGER,
            kind TEXT NOT NULL, x REAL NOT NULL, y REAL NOT NULL, importance REAL NOT NULL,
            tags BLOB NOT NULL, shape BLOB
        );
        CREATE TABLE pins(term TEXT,y REAL,x REAL,id INTEGER, PRIMARY KEY(term,y,x,id)) WITHOUT ROWID;
        CREATE TABLE meta(generation TEXT NOT NULL,objects INTEGER NOT NULL,stable INTEGER NOT NULL);
        CREATE TABLE progress(generation TEXT,source TEXT,n INTEGER,stable INTEGER,lost INTEGER,batch INTEGER);")?;
        tx.execute(
            "INSERT INTO progress VALUES(?,?,0,0,0,0)",
            params![generation, source],
        )?;
        tx.commit()?;
    }
    let mut progress = db
        .query_row(
            "SELECT n,stable,lost,batch FROM progress WHERE generation=? AND source=?",
            params![generation, source],
            |r| {
                Ok(Progress {
                    count: r.get(0)?,
                    stable: r.get(1)?,
                    incomplete: r.get(2)?,
                    batch: r.get::<_, u32>(3)? as usize,
                })
            },
        )
        .context("no checkpoint for this pack and PBF")?;
    let skip = progress.batch;
    let (send, recv) = std::sync::mpsc::sync_channel(2);
    std::thread::scope(|scope| -> Result<()> {
        let producer = scope.spawn(move || produce(path, skip, send));
        let mut tx = db.transaction()?;
        let mut last = progress.count;
        for batch in recv {
            progress.append(&tx, batch)?;
            if progress.count - last >= 40_000_000 {
                progress.checkpoint(tx)?;
                last = progress.count;
                tx = db.transaction()?;
            }
        }
        producer
            .join()
            .map_err(|_| anyhow::anyhow!("catalog worker panicked"))??;
        ensure!(
            progress.stable > 0,
            "no stable IDs found, run poi_service patch"
        );
        progress.checkpoint(tx)
    })?;
    let tx = db.transaction()?;
    tx.execute_batch("DROP TABLE progress")?;
    tx.execute_batch(
        "CREATE TABLE counts(term TEXT PRIMARY KEY,n INTEGER NOT NULL) WITHOUT ROWID;
        INSERT INTO counts SELECT term,count(*) FROM pins GROUP BY term;
        CREATE UNIQUE INDEX by_osm ON objects(osm);
        CREATE UNIQUE INDEX by_poi ON objects(poi) WHERE poi IS NOT NULL;",
    )?;
    for term in vocabulary() {
        tx.prepare_cached("INSERT OR IGNORE INTO counts VALUES(?,0)")?
            .execute([term])?;
    }

    tx.execute(
        "INSERT INTO meta VALUES(?,?,?)",
        params![generation, progress.count, progress.stable],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_rejects_a_changed_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("input.osm.pbf");
        let output = dir.path().join("catalog.sqlite");
        std::fs::write(&source, [])?;
        // An interrupted build leaves the last committed progress intact.
        assert!(catalog(&source, &output, "first", false).is_err());
        let message = |g| catalog(&source, &output, g, true).unwrap_err().to_string();
        assert!(message("second").contains("no checkpoint"));
        assert!(!message("first").contains("no checkpoint"));
        std::fs::write(&source, [0])?;
        assert!(message("first").contains("no checkpoint"));
        Ok(())
    }

    #[test]
    fn rejects_mismatched_osm_versions() -> Result<()> {
        let mut writer = Writer {
            terms: &explore_terms(),
            rows: vec![],
            incomplete: 0,
        };
        let invalid = writer.write(
            OsmType::Way,
            42,
            Some(9),
            vec![("cardinal:poi_id", "1"), ("cardinal:version", "8")],
            || None,
        );
        assert!(
            invalid
                .unwrap_err()
                .to_string()
                .contains("invalid identity")
        );
        Ok(())
    }

    #[test]
    fn postings_are_candidates_only() {
        let terms = explore_terms();
        let tags = [("cuisine", "thai; THAI; pizza"), ("diet:vegan", "yes;no")];
        let indexed = postings(&terms, &tags);
        assert_eq!(indexed.iter().filter(|&v| v == "cuisine=thai").count(), 1);
        assert!(indexed.contains(&"diet:vegan=yes".to_string()));
        assert!(
            !airmail::explore::parse("vegan_options")
                .unwrap()
                .to_osm()
                .matches(&tags)
        );
    }
}
