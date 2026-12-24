mod admin_import;
mod areas;
mod catalog;
mod explore;
mod import;
mod search;

use airmail_service::{
    api::{self, GeometryMode, PlaceParams, SearchParams},
    error::Problem,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    routing::{get, post},
};
use clap::{Parser, Subcommand};
use open_geocode::builder::{BuildOsmOptions, build_osm_pack};
use search::Engine;
use serde_json::{Value, json};
use std::{net::SocketAddr, path::PathBuf, sync::Arc};

#[derive(Parser)]
struct Options {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build into a fresh directory from one immutable patched extract.
    Build {
        #[arg(long)]
        pbf: PathBuf,
        #[arg(long)]
        wof: PathBuf,
        /// Original full extract if patching removed untagged nodes needed by OG.
        #[arg(long)]
        og_pbf: Option<PathBuf>,
        /// Pass QRank's CSV or gzipped CSV to OG for Wikidata prominence.
        #[arg(long)]
        qrank: Option<PathBuf>,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value_t = 4096)]
        memory_mib: usize,
    },
    /// Continue an interrupted catalog build with the same binary and input.
    ResumeCatalog {
        #[arg(long)]
        pbf: PathBuf,
        #[arg(long)]
        dir: PathBuf,
    },
    Serve {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        poi_status: Option<PathBuf>,
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: SocketAddr,
    },
}

fn timestamp(path: &std::path::Path) -> Result<i64> {
    let blob = osmpbf::BlobReader::from_path(path)?
        .next()
        .context("empty PBF")??;
    let osmpbf::BlobDecode::OsmHeader(header) = blob.decode()? else {
        anyhow::bail!("missing PBF header")
    };
    header
        .osmosis_replication_timestamp()
        .context("separate inputs require replication timestamps")
}

type Reply = Result<Json<Value>, Problem>;

async fn blocking(work: impl FnOnce() -> Reply + Send + 'static) -> Reply {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Problem::internal(&e.into()))?
}
fn internal(e: anyhow::Error) -> Problem {
    eprintln!("{e:#}");
    Problem::internal(&e)
}

async fn search(State(state): State<Arc<Engine>>, RawQuery(raw): RawQuery) -> Reply {
    let params = SearchParams::parse(raw.as_deref().unwrap_or_default())?;
    blocking(move || state.search(&params).map(Json).map_err(internal)).await
}

async fn place(State(state): State<Arc<Engine>>, RawQuery(raw): RawQuery) -> Reply {
    let params = PlaceParams::parse(raw.as_deref().unwrap_or_default())?;
    blocking(move || {
        let catalog = &state.catalog;
        let db = catalog.connection().map_err(internal)?;
        let hit = catalog
            .lookup(&db, &params.id)
            .map_err(internal)?
            .ok_or_else(|| api::not_found_place(&params.id, state.status.as_ref()))?;
        let admins = catalog
            .areas
            .summaries(&db, hit.admin_ids.iter().copied())
            .map_err(internal)?;
        Ok(Json(
            json!({"result":api::result_json(&hit,&admins,params.lang.as_deref(),params.geometry)}),
        ))
    })
    .await
}

async fn explore(State(state): State<Arc<Engine>>, Json(params): Json<explore::Request>) -> Reply {
    let query = params.query()?;
    blocking(move || {
        let catalog = &state.catalog;

        let db = catalog.connection().map_err(internal)?;
        let hits = params.run(catalog, &db, query).map_err(internal)?;
        let admins = catalog
            .areas
            .summaries(&db, hits.iter().flat_map(|h| h.admin_ids.iter().copied()))
            .map_err(internal)?;
        let results: Vec<_> = hits
            .iter()
            .map(|hit| api::result_json(hit, &admins, params.lang.as_deref(), GeometryMode::Point))
            .collect();
        Ok(Json(json!({"results":results})))
    })
    .await
}

async fn health(State(state): State<Arc<Engine>>) -> Json<Value> {
    Json(
        json!({"status":"ok","documents":state.catalog.objects,"stable_pois":state.catalog.stable,
        "generation":state.catalog.generation,"category_languages":[]}),
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    match Options::parse().command {
        Command::Build {
            pbf,
            wof,
            og_pbf,
            qrank,
            dir,
            memory_mib,
        } => {
            let pack = dir.join("pack");
            let catalog = dir.join("catalog.sqlite");
            let areas = dir.join("areas.sqlite");
            ensure!(
                !pack.join("CURRENT").exists() && !catalog.exists() && !areas.exists(),
                "use a fresh build directory"
            );
            if let Some(ref original) = og_pbf {
                ensure!(
                    timestamp(original)? == timestamp(&pbf)?,
                    "PBF replication timestamps differ"
                );
            }
            std::fs::create_dir_all(&dir)?;

            if qrank.is_none() {
                eprintln!("Building without QRank. Supply --qrank for OG popularity ranking.");
            }
            build_osm_pack(&BuildOsmOptions {
                inputs: vec![og_pbf.unwrap_or_else(|| pbf.clone())],
                pack: pack.clone(),
                qrank,
                memory_budget_bytes: Some(
                    memory_mib
                        .checked_mul(1 << 20)
                        .context("invalid memory budget")?,
                ),
                ..Default::default()
            })?;
            let generation = std::fs::read_to_string(pack.join("CURRENT"))?;
            let reader = open_geocode::pack::Reader::open(&pack)?;
            // OG may finalize the pack after writing the initial place table.
            // Refresh it now while the build directory is still writable.
            open_geocode::pack::places::load(&reader)?;
            admin_import::build(&wof, &dir, &reader, generation.trim())?;
            drop(reader);
            import::catalog(&pbf, &catalog, generation.trim(), false)?;
        }
        Command::ResumeCatalog { dir, pbf } => {
            let generation = std::fs::read_to_string(dir.join("pack/CURRENT"))?;
            let catalog = dir.join("catalog.sqlite");
            let db = rusqlite::Connection::open_with_flags(
                &catalog,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            areas::Areas::open(&dir, generation.trim()).attach(&db)?;
            drop(db);
            import::catalog(&pbf, &catalog, generation.trim(), true)?;
        }
        Command::Serve {
            dir,
            poi_status,
            bind,
        } => {
            let state = Engine::open(&dir, poi_status.as_deref())?;
            // Initialize the time zone database before accepting requests.
            explore::warm_timezone();
            let app = Router::new()
                .route("/v1/search", get(search))
                .route("/v1/place", get(place))
                .route("/v1/explore", post(explore))
                .route("/health", get(health))
                .fallback(api::not_found)
                .with_state(Arc::new(state));
            let listener = tokio::net::TcpListener::bind(bind).await?;
            eprintln!("Listening on {}", listener.local_addr()?);
            axum::serve(listener, app).await?;
        }
    }
    Ok(())
}
