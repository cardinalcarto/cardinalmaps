//! Server-side generation and inspection of downloadable offline search regions.
#![forbid(unsafe_code)]
use cardinal_regional::catalog;
use geocoder_flutter::pack_builder as build;
mod image;

mod source;

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use og::{
    pack,
    search::{Caller, TextSearchOptions, TextSearcher, rank_places, suggest},
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use source::{Cell, Map, ZOOM};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use wof_service::places::Database;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build one immutable tree ready to package as SquashFS.
    Build(Build),
    /// Combine a regional tree and the matching full geocoder release into one server image.
    Bundle {
        /// Directory produced by build (or the read-only mount of search.sqfs).
        #[arg(long)]
        packs: PathBuf,
        /// Directory with index/, categories/ and tagger.model.
        #[arg(long)]
        geocoder: PathBuf,
        /// New geocoder.sqfs.
        #[arg(long)]
        output: PathBuf,
    },
    /// Inspect Cardinal results from a single downloaded pack.
    Inspect(Inspect),
    /// Check a pack and its companion file, including all Cardinal ID links.
    Verify { pack: PathBuf },
}

#[derive(Args)]
struct Build {
    /// Local Cardinal planet.pmtiles, including the z14 MLT layers.
    #[arg(long)]
    map: PathBuf,
    /// Matching Who's On First spatial database.
    #[arg(long)]
    wof: PathBuf,
    /// Map release identifier to embed in each pack.
    #[arg(long)]
    release: String,
    /// New directory, or new image file with --squashfs.
    #[arg(long)]
    output: PathBuf,
    /// Package the whole release with squashfs-tools.
    #[arg(long)]
    squashfs: bool,
    /// Repeat for each z8 cell, given as X/Y.
    #[arg(long, required_unless_present = "all")]
    cell: Vec<Cell>,
    /// Consider every z8 cell in the world. Skip cells without z14 tiles.
    #[arg(long, conflicts_with = "cell")]
    all: bool,
}

#[derive(Args)]
struct Inspect {
    pack: PathBuf,
    #[command(flatten)]
    mode: Mode,
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=100))]
    limit: u32,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct Mode {
    #[arg(long)]
    id: Option<String>,
    /// Airmail category term such as cuisine=vietnamese, in record order.
    #[arg(long)]
    tag: Option<String>,
    /// Open Geocode text autocomplete, before any cross-region ranking.
    #[arg(long)]
    text: Option<String>,
}

#[derive(Serialize)]
struct Asset {
    bytes: u64,
    sha256: String,
}
impl Asset {
    fn read(path: &Path) -> Result<Self> {
        let mut hash = Sha256::new();
        let bytes = io::copy(&mut File::open(path)?, &mut hash)?;
        Ok(Self {
            bytes,
            sha256: format!("{:x}", hash.finalize()),
        })
    }
}

#[derive(Serialize)]
struct Entry {
    tiles: usize,
    counts: build::Counts,
    pack: Asset,
    places: Asset,
}

fn cell(
    map: &mut Map,
    db: &Database,
    cell: Cell,
    release: &str,
    tree: &Path,
) -> Result<Option<Entry>> {
    let tiles = map.plan(cell)?;
    if tiles.is_empty() {
        return Ok(None);
    }
    let response = cell.admins(db)?;
    let work = tempfile::tempdir_in(tree)?;
    let mut sink = build::Sink::new(work.path(), &response)?;
    map.extract(&tiles, &mut sink)?;
    let region = json!({"release":release,"z":ZOOM,"x":cell.0,"y":cell.1});
    let Some(counts) = sink.finish(&response, &serde_json::to_vec(&region)?)? else {
        return Ok(None);
    };
    let src = pack::resolve_pack_path(work.path())?;
    let dir = tree.join(ZOOM.to_string()).join(cell.0.to_string());
    fs::create_dir_all(&dir)?;
    let dest = dir.join(format!("{}.ogp", cell.1));
    fs::rename(src, &dest)?;
    let reader = pack::Reader::open(&dest)?;
    pack::places::load(&reader)?;
    let entry = Entry {
        tiles: tiles.len(),
        counts,
        pack: Asset::read(&dest)?,
        places: Asset::read(&pack::places::sidecar_path(&dest))?,
    };
    work.close()?;
    Ok(Some(entry))
}

fn build(opts: Build) -> Result<()> {
    ensure!(!opts.release.trim().is_empty(), "empty release");
    ensure!(!opts.output.try_exists()?, "output already exists");
    let parent = opts
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temp = tempfile::tempdir_in(parent)?;
    let mut map = Map::open(&opts.map)?;
    let db = Database::open(&opts.wof)?;
    let wanted: BTreeSet<_> = if opts.all {
        (0..=255)
            .flat_map(|x| (0..=255).map(move |y| Cell(x, y)))
            .collect()
    } else {
        opts.cell.into_iter().collect()
    };
    let mut cells = BTreeMap::new();
    for c in wanted {
        let key = format!("{ZOOM}/{}/{}", c.0, c.1);
        if let Some(entry) =
            cell(&mut map, &db, c, &opts.release, temp.path()).with_context(|| key.clone())?
        {
            eprintln!(
                "{key}  {} records  {} bytes",
                entry.counts.records,
                entry.pack.bytes + entry.places.bytes
            );
            cells.insert(key, entry);
        } else {
            eprintln!("{key} empty");
        }
    }
    ensure!(!cells.is_empty(), "no searchable cells");
    let manifest =
        json!({"format":catalog::VERSION,"release":opts.release,"zoom":ZOOM,"cells":cells});
    fs::write(
        temp.path().join("manifest.json"),
        serde_json::to_vec(&manifest)?,
    )?;
    // tempfile creates the root as 0700. The serving process needs traversal
    // after mksquashfs assigns all files to root.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))?;
    }
    if opts.squashfs {
        image::pack(temp.path(), &opts.output)?;
    } else {
        fs::rename(temp.path(), opts.output)?;
    }
    Ok(())
}

fn inspect(opts: Inspect) -> Result<Value> {
    let pack = Arc::new(pack::Reader::open(opts.pack)?);
    pack.verify()?;
    let region: Value = serde_json::from_slice(
        &pack
            .container()
            .section(catalog::REGION, catalog::VERSION)?,
    )?;
    let mut wof = geocoder_flutter::wof::WofPlaces::new();
    wof.add_response(&zstd::decode_all(
        pack.container()
            .section(catalog::WOF, catalog::VERSION)?
            .as_slice(),
    )?)?;
    let rows = if let Some(id) = opts.mode.id {
        catalog::lookup(&pack, &id)?.into_iter().collect()
    } else if let Some(tag) = opts.mode.tag {
        catalog::categories(&pack)?.remove(&tag).unwrap_or_default()
    } else {
        let query = opts.mode.text.context("missing text")?;
        let s = TextSearcher::from_pack(pack.clone())?;
        let typed = s.typed_places(&query, &[])?;
        let options = TextSearchOptions {
            query,
            limit: opts.limit as usize * 2,
            focus: None,
            bbox: None,
            countries: vec![],
            layer: None,
        };
        let places = s.places();
        let mut hits = suggest(&s, &places, &options, &typed)?;
        if hits.is_empty() {
            hits = s.short_named(&options)?;
            hits.extend(places.short_named(&options)?);
        }
        rank_places(&s, &options, hits, &Caller::default(), false)?
            .into_iter()
            .map(|h| h.record_id)
            .collect()
    };
    let mut seen = BTreeSet::new();
    let mut hits = vec![];
    for row in rows {
        let (primary, details) = catalog::resolve(&pack, row)?;
        if !seen.insert(primary) {
            continue;
        }
        let record = pack.record_summary(primary)?;
        let admins: Vec<_> = details
            .admins
            .iter()
            .filter_map(|&id| wof.record(id))
            .map(|a| {
                let label = a
                    .names
                    .iter()
                    .find(|n| n.tag == "default")
                    .or_else(|| a.names.first());
                json!({"id":format!("wof:{}",a.id),"name":label.map(|n|&n.name),"type":a.placetype})
            })
            .collect();
        hits.push(json!({"name":record.name,"label":record.label,"point":record.point,"category":record.category,
                         "admins":admins,"details":details}));
        if hits.len() >= opts.limit as usize {
            break;
        }
    }
    Ok(json!({"region":region,"results":hits}))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Build(opts) => build(opts),
        Command::Bundle {
            packs,
            geocoder,
            output,
        } => image::bundle(&packs, &geocoder, &output),
        Command::Verify { pack } => catalog::verify(&pack),
        Command::Inspect(opts) => {
            println!("{}", serde_json::to_string_pretty(&inspect(opts)?)?);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
