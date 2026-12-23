//! Count Explore predicate matches and intersections on individual OSM objects.
//! Prints nonzero (context, candidate, count) rows as TSV. The diagonal
//! is the denominator. Open now counts nonempty schedules and Open 24 hours
//! counts literal 24/7, since a dump has no query time or time zone.
use airmail::explore::{Expr, HoursFilter, OsmQuery, Predicate, filters};
use osmpbf::{BlobReader, Element};
use std::{collections::HashMap, thread};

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

fn main() -> anyhow::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("pass an .osm.pbf file"))?;
    let fs = filters();
    let mut lookup = Index::new();
    for (i, f) in fs.iter().enumerate() {
        index(&f.osm, i, &mut lookup);
    }
    let mut reader = BlobReader::seekable_from_path(&path)?;
    let mut offsets = Vec::new();
    while let Some(h) = reader.next_header_skip_blob() {
        offsets.push(h?.1.expect("seekable"));
    }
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
                for b in reader.take(chunk.len()) {
                    let block = b?.to_primitiveblock()?;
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
