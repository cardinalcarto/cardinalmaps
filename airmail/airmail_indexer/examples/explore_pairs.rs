//! Count Explore predicate matches and intersections on individual OSM objects.
//! Prints nonzero (context, candidate, count) rows as TSV. The diagonal
//! is the denominator. Open now counts nonempty schedules and Open 24 hours
//! counts literal 24/7, since a dump has no query time or time zone.
use airmail::explore::{Expr, HoursFilter, OsmQuery, Predicate, filters};
use anyhow::Context;
use osmpbf::{BlobReader, BlobType, ByteOffset, Element};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    thread,
};

type Index = HashMap<&'static str, HashMap<&'static str, Vec<usize>>>;

fn index(q: &OsmQuery, i: usize, lookup: &mut Index) {
    match q {
        Expr::Term(Predicate::Exact(t)) => lookup
            .entry(t.key)
            .or_default()
            .entry(t.value)
            .or_default()
            .push(i),
        Expr::Term(Predicate::Hours { .. }) => lookup
            .entry("opening_hours")
            .or_default()
            .entry("")
            .or_default()
            .push(i),
        Expr::Term(Predicate::Missing { .. }) => (), // always paired with a positive tag
        Expr::Any(xs) | Expr::All(xs) => {
            for x in xs {
                index(x, i, lookup);
            }
        }
    }
}

fn count<'a>(
    tags: impl Iterator<Item = (&'a str, &'a str)> + Clone,
    lookup: &Index,
    hits: &mut Vec<usize>,
    counts: &mut [u64],
) {
    hits.clear();
    for (key, raw) in tags.clone() {
        let Some(values) = lookup.get(key) else {
            continue;
        };
        if key == "opening_hours" {
            hits.extend(&values[""]);
            continue;
        }
        for v in raw.split(';').map(str::trim) {
            let lower;
            let v = if v.bytes().any(|b| b.is_ascii_uppercase()) {
                lower = v.to_ascii_lowercase();
                lower.as_str()
            } else {
                v
            };
            if let Some(ids) = values.get(v) {
                hits.extend(ids);
            }
        }
    }
    if hits.is_empty() {
        return;
    }
    let tags: Vec<_> = tags.collect();
    let fs = filters();
    hits.sort_unstable();
    hits.dedup();
    hits.retain(|&i| {
        fs[i].osm.matches_with_hours(&tags, &|h, raw| match h {
            HoursFilter::OpenNow => !raw.is_empty(),
            HoursFilter::Open24Hours => raw == "24/7",
        })
    });
    for &i in hits.iter() {
        for &j in hits.iter() {
            counts[i * fs.len() + j] += 1;
        }
    }
}

fn blob_offsets(
    mut reader: BlobReader<impl Read + Seek + Send>,
) -> anyhow::Result<Vec<ByteOffset>> {
    let end = reader.seek_raw(SeekFrom::End(0))?;
    reader.seek(ByteOffset(0))?;
    let mut offsets = Vec::new();
    // osmpbf treats a partial length prefix as EOF and can seek past a
    // truncated payload. Only an exact boundary is a clean end of file.
    while reader.seek_raw(SeekFrom::Current(0))? != end {
        let (header, offset) = reader
            .next_header_skip_blob()
            .context("truncated PBF blob")??;
        anyhow::ensure!(header.get_blob_size() >= 0, "negative PBF blob size");
        offsets.push(offset.expect("seekable"));
    }
    Ok(offsets)
}

fn main() -> anyhow::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("pass an .osm.pbf file"))?;
    let fs = filters();
    let mut lookup = Index::new();
    for (i, f) in fs.iter().enumerate() {
        index(&f.osm, i, &mut lookup);
    }
    let offsets = blob_offsets(BlobReader::seekable_from_path(&path)?)?;
    // Skip the compulsory OSMHeader. Split by blob, so each thread can
    // stream a contiguous range and keep one private matrix for the run.
    anyhow::ensure!(offsets.len() > 1, "expected OSM data after the header");
    let offsets = &offsets[1..];
    let mut totals = vec![0u64; fs.len() * fs.len()];
    let threads = thread::available_parallelism()?.get().min(16);
    let chunks = offsets.len().div_ceil(threads);
    thread::scope(|scope| -> anyhow::Result<()> {
        let mut jobs = Vec::new();
        for chunk in offsets.chunks(chunks) {
            let mut reader = BlobReader::seekable_from_path(&path)?;
            reader.seek(chunk[0])?;
            let lookup = &lookup;
            let mut counts = vec![0u64; totals.len()];
            jobs.push(scope.spawn(move || -> anyhow::Result<_> {
                let mut hits = Vec::new();
                for blob in reader.take(chunk.len()) {
                    let blob = blob?;
                    if blob.get_type() != BlobType::OsmData {
                        continue;
                    }
                    let block = blob.to_primitiveblock()?;
                    for e in block.elements() {
                        match e {
                            Element::DenseNode(n) => {
                                count(n.tags(), lookup, &mut hits, &mut counts)
                            }
                            Element::Node(n) => count(n.tags(), lookup, &mut hits, &mut counts),
                            Element::Way(n) => count(n.tags(), lookup, &mut hits, &mut counts),
                            Element::Relation(n) => count(n.tags(), lookup, &mut hits, &mut counts),
                        }
                    }
                }
                Ok(counts)
            }));
        }
        for job in jobs {
            for (n, delta) in totals.iter_mut().zip(job.join().unwrap()?) {
                *n += delta;
            }
        }
        Ok(())
    })?;
    for (i, a) in fs.iter().enumerate() {
        for (j, b) in fs.iter().enumerate() {
            let n = totals[i * fs.len() + j];
            if n > 0 {
                println!("{}\t{}\t{n}", a.name, b.name);
            }
        }
    }
    Ok(())
}

#[test]
fn scan_requires_a_complete_final_blob() {
    let scan =
        |bytes: &[u8]| blob_offsets(BlobReader::new_seekable(std::io::Cursor::new(bytes)).unwrap());
    // BlobHeader with type OSMData, datasize 4, followed by a raw empty block.
    let blob = b"\0\0\0\x0b\x0a\x07OSMData\x18\x04\x0a\x02\x0a\x00";
    assert_eq!(scan(blob).unwrap(), [ByteOffset(0)]);
    assert!(scan(&blob[..blob.len() - 1]).is_err());
    for n in 1..=3 {
        assert!(scan(&[blob.as_slice(), &blob[..n]].concat()).is_err());
    }
}

#[test]
fn indexed_counts_match_direct_evaluation() {
    let fs = filters();
    let mut lookup = Index::new();
    for (i, f) in fs.iter().enumerate() {
        index(&f.osm, i, &mut lookup);
    }
    let mut actual = vec![0; fs.len() * fs.len()];
    let mut expected = actual.clone();
    let mut hits = Vec::new();
    // Exercise parent categories, duplicated values, negative predicates,
    // compound terms, and a schedule that contains semicolons.
    for tags in [
        &[("amenity", "fast_food"), ("cuisine", "Thai;thai; pizza")][..],
        &[("amenity", "fast_food"), ("takeaway", "no")],
        &[
            ("amenity", "toilets"),
            ("wheelchair", "yes"),
            ("opening_hours", "24/7"),
        ],
        &[
            ("diet:vegan", "yes;no"),
            ("opening_hours", "Mo-Fr 09:00-17:00; Sa off"),
        ],
        &[("highway", "trailhead"), ("information", "map")],
        &[("name", "Ignored")],
    ] {
        count(tags.iter().copied(), &lookup, &mut hits, &mut actual);
        let matching: Vec<_> = fs
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.osm.matches_with_hours(tags, &|hours, raw| match hours {
                    HoursFilter::OpenNow => !raw.is_empty(),
                    HoursFilter::Open24Hours => raw == "24/7",
                })
            })
            .map(|(i, _)| i)
            .collect();
        for &i in &matching {
            for &j in &matching {
                expected[i * fs.len() + j] += 1;
            }
        }
    }
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            *a,
            b,
            "{} & {}",
            fs[i / fs.len()].name,
            fs[i % fs.len()].name
        );
    }
}
