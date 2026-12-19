use super::*;
use geo::Point;
use geocoder_flutter::{
    extract::{ExtractedFeature, SourceLayer, TileKey},
    region::FeatureSink,
};
use og::country::CountryCode;

// A city whose parent sorts after it, a non-searchable ancestor and a hole.
fn places() -> Vec<u8> {
    serde_json::to_vec(&json!({"places":[
        {"id":123,"placetype":"locality","country":"ch","ancestors":[456,85633051],
         "names":[["und","default",false,"Zürich"],["fra","preferred",false,"Zurich"],
                  ["eng","variant",false,"Turicum"]],
         "label":[8.54,47.37],"geometry":{"type":"Polygon","coordinates":[
          [[8.4,47.2],[8.7,47.2],[8.7,47.5],[8.4,47.5],[8.4,47.2]],
          [[8.45,47.25],[8.45,47.3],[8.5,47.3],[8.5,47.25],[8.45,47.25]]
         ]}},
        {"id":456,"placetype":"region","country":"CH","ancestor_only":true,
         "names":[["und","default",false,"Ancestor"]]},
        {"id":85633051,"placetype":"country","country":"CH","lang_x_spoken":["deu","fra"],
         "names":[["und","default",false,"Schweiz"]],"label":[8.2,46.8]}
    ]}))
    .unwrap()
}

fn poi(id: u64) -> ExtractedFeature {
    ExtractedFeature {
        layer: SourceLayer::Poi,
        id: Some(id),
        tiles: vec![TileKey {
            z: 14,
            x: 8580,
            y: 5737,
        }],
        names: vec![("name".into(), "Lotus Bistro".into())],
        address: vec![
            ("addr:housenumber".into(), "17".into()),
            ("addr:street".into(), "Seestrasse".into()),
            ("addr:postcode".into(), "8002".into()),
        ],
        admins: vec![],
        importance: Some(0.4),
        tags: vec![
            ("amenity".into(), "restaurant".into()),
            ("cuisine".into(), "vietnamese".into()),
            ("diet:vegan".into(), "only".into()),
        ],
        geometry: Point::new(8.54, 47.37).into(),
    }
}

#[test]
fn wof_context_ids_tags_and_addresses_round_trip() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let response = places();
    let mut sink = build::Sink::new(dir.path(), &response)?;
    sink.feature(poi(42));
    let mut outside = poi(43);
    outside.geometry = Point::new(8.47, 47.27).into();
    sink.feature(outside.clone());
    outside.id = Some(44);
    outside.admins = vec![("locality".into(), 123)];
    sink.feature(outside);
    let counts = sink
        .finish(&response, br#"{"z":8,"x":134,"y":89}"#)?
        .unwrap();
    assert_eq!(counts.places, 2);
    assert_eq!(counts.pointers, 3);
    assert_eq!(counts.address_links, 3);
    let p = pack::Reader::open(dir.path())?;
    p.verify()?;
    pack::places::load(&p)?;
    catalog::verify(p.path())?;
    let city = catalog::lookup(&p, "wof:123")?.unwrap();
    let country = catalog::lookup(&p, "wof:85633051")?.unwrap();
    assert_eq!(p.countries_of(CountryCode::parse("CH").unwrap()), [country]);
    assert_eq!(
        p.area_bbox(city),
        Some([84000000, 472000000, 87000000, 475000000])
    );
    assert!(
        p.names_by_language(city)
            .contains(&("fra".into(), "Zurich".into()))
    );
    assert!(catalog::lookup(&p, "wof:456")?.is_none());
    let ptr = catalog::lookup(&p, "poi:42")?.unwrap();
    let (_, hit) = catalog::resolve(&p, ptr)?;
    assert_eq!(hit.id, "poi:42");
    assert_eq!(hit.tile.unwrap().to_string(), "14/8580/5737");
    assert!(hit.admins.contains(&123) && hit.admins.contains(&456));
    assert_eq!(
        p.boundary_context(ptr)?
            .unwrap()
            .admin_context
            .country_record_id(),
        Some(country)
    );
    assert!(
        !catalog::resolve(&p, catalog::lookup(&p, "poi:43")?.unwrap())?
            .1
            .admins
            .contains(&123)
    );
    assert!(
        catalog::resolve(&p, catalog::lookup(&p, "poi:44")?.unwrap())?
            .1
            .admins
            .contains(&123)
    );
    assert_eq!(catalog::resolve(&p, ptr + 1)?.0, ptr);
    assert_eq!(
        p.record_summary(ptr + 1)?.address.housenumber.as_deref(),
        Some("17")
    );
    assert!(catalog::lookup(&p, "postcode:CH/8002")?.is_some());
    assert!(catalog::resolve(&p, counts.records).is_err());
    let tags = catalog::categories(&p)?;
    for tag in [
        "amenity=restaurant",
        "cuisine=vietnamese",
        "diet:vegetarian=yes",
        "diet:vegan=only",
    ] {
        assert!(tags[tag].contains(&ptr), "{tag}");
    }
    let result = inspect(Inspect {
        pack: dir.path().into(),
        mode: Mode {
            text: Some("Turicum".into()),
            id: None,
            tag: None,
        },
        limit: 5,
    })?;
    assert_eq!(result["results"][0]["details"]["id"], "wof:123");
    Ok(())
}

#[test]
fn conflicting_pointers_cannot_publish() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let response = places();
    let mut sink = build::Sink::new(dir.path(), &response)?;
    sink.feature(poi(9));
    sink.feature(poi(9));
    assert!(
        sink.finish(&response, b"{}")
            .unwrap_err()
            .to_string()
            .contains("duplicate poi:9")
    );
    assert!(pack::Reader::open(dir.path()).is_err());
    Ok(())
}

#[test]
fn local_and_osm_ids_survive_block_boundaries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let response = br#"{"places":[]}"#;
    let mut sink = build::Sink::new(dir.path(), response)?;
    let mut f = poi(42);
    f.id = None;
    f.address.clear();
    let doc = geocoder_flutter::documents::document(f.clone()).unwrap();
    let local = format!("local:{}", geocoder_flutter::documents::local_id(&doc));
    sink.feature(f.clone());
    for i in 1..=254 {
        let mut d = poi(i);
        d.address.clear();
        sink.feature(d);
    }
    sink.feature(poi(255));
    f.layer = SourceLayer::Park;
    f.id = Some(1232);
    sink.feature(f);
    sink.finish(response, b"{}")?.unwrap();
    let p = pack::Reader::open(dir.path())?;
    assert_eq!(catalog::lookup(&p, &local)?, Some(0));
    assert_eq!(catalog::resolve(&p, 256)?.1.id, "poi:255");
    assert_eq!(catalog::lookup(&p, "osm:way/123")?, Some(257));
    assert!(!catalog::resolve(&p, 257)?.1.tags.is_empty());
    Ok(())
}

#[test]
fn pmtiles_exactly_covers_a_cell_and_preserves_xyz() -> Result<()> {
    use offline_map::{
        pmtiles::{Compression, tile_id},
        write::{ArchiveSpec, TileSize, write_archive},
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("map.pmtiles");
    let spec = ArchiveSpec {
        tile_type: 6,
        tile_compression: Compression::None,
        min_zoom: 14,
        max_zoom: 14,
        bounds: [-180., -85., 180., 85.],
        metadata: "{}".into(),
    };
    let mut tiles: Vec<_> = (2624..2688)
        .flat_map(|x| {
            (5696..5760).map(move |y| TileSize {
                tile_id: tile_id(14, x, y),
                length: 1,
            })
        })
        .collect();
    tiles.push(TileSize {
        tile_id: tile_id(14, 2688, 5696),
        length: 1,
    });
    tiles.sort_unstable_by_key(|t| t.tile_id);
    write_archive(&mut File::create(&path)?, &spec, &tiles, |_, out| {
        Ok(out.write_all(&[0])?)
    })?;
    let mut map = Map::open(&path)?;
    let group = map.plan(Cell(41, 89))?;
    assert_eq!(group.len(), 4096);
    assert_eq!((group[4095].x, group[4095].y), (2687, 5759));
    assert_eq!(map.plan(Cell(42, 89))?.len(), 1);
    assert!(map.plan(Cell(41, 90))?.is_empty());
    let n = path.metadata()?.len();
    File::options().write(true).open(&path)?.set_len(n - 1)?;
    assert!(Map::open(&path).is_err());
    Ok(())
}

#[test]
fn existing_release_is_untouched() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("release.sqfs");
    fs::write(&output, b"previous release")?;
    let opts = Build {
        output: output.clone(),
        map: "unused".into(),
        wof: "unused".into(),
        release: "next".to_owned(),
        cell: vec![Cell(41, 89)],
        all: false,
        squashfs: true,
    };
    assert!(
        build(opts)
            .unwrap_err()
            .to_string()
            .contains("already exists")
    );
    assert_eq!(fs::read(output)?, b"previous release");
    Ok(())
}

#[test]
fn installed_packs_respect_coverage_aliases_and_wof() -> Result<()> {
    use cardinal_regional::{Region, merge};
    use geocoder_flutter::search::{DeviceIndex, Query};
    let dir = tempfile::tempdir()?;
    let response = places();
    let mut sink = build::Sink::new(dir.path(), &response)?;
    sink.feature(poi(42));
    let mut missing = poi(43);
    missing.tiles[0].x += 1;
    sink.feature(missing);
    sink.finish(&response, br#"{"z":8,"x":134,"y":89,"release":"map"}"#)?;
    let source = pack::resolve_pack_path(dir.path())?;
    let key = "f".repeat(64);
    let cache = dir.path().join("packs").join(&key);
    fs::create_dir_all(&cache)?;
    let file = cache.join("cell.ogp");
    fs::copy(&source, &file)?;
    pack::places::load(&pack::Reader::open(&file)?)?;
    assert!(Region::open(&file, "wrong", [134, 89], None).is_err());
    let region = Region::open(&file, "map", [134, 89], None)?;
    let request = airmail::index::SearchRequest {
        tags: vec!["diet:vegetarian=yes".into(), "cuisine=vietnamese".into()],
        limit: 5,
        ..Default::default()
    };
    let hits = merge(
        [
            region.search(&request, None)?,
            region.search(&request, None)?,
        ],
        5,
    );
    assert_eq!(hits.hits.len(), 2);
    let generation = dir.path().join("index-1");
    fs::create_dir(&generation)?;
    fs::write(generation.join("packs.json"),json!({"format":catalog::VERSION,"release":"map","cells":[{"key":key,"x":134,"y":89,"tiles":[(8580%64)*64+5737%64]}]}).to_string())?;
    let device = DeviceIndex::open(&generation, None, None)?;
    let pc = device.search(&Query {
        text: "8002".into(),
        prefix: true,
        limit: 5,
        ..Default::default()
    })?;
    assert_eq!(pc[0]["id"], "postcode:CH/8002");
    let areas = device.search(&Query {
        text: "Zurich Schweiz".into(),
        prefix: true,
        limit: 5,
        ..Default::default()
    })?;
    assert!(areas.iter().any(|h| h["id"] == "wof:123"));
    let place = device.place("poi:42", None)?.unwrap();
    assert_eq!(place["pointer"]["tile"], json!([14, 8580, 5737]));
    assert_eq!(place["name"], "Lotus Bistro");
    assert!(device.place("poi:43", None)?.is_none());
    let city = device.place("wof:123", Some("fr"))?.unwrap();
    assert_eq!(city["name"], "Zurich");
    assert_eq!(city["feature"]["geometry"]["type"], "Polygon");
    for text in ["Lo", "Lotus Bis", "17 Seestrasse"] {
        let q = Query {
            text: text.into(),
            prefix: true,
            typos: true,
            limit: 10,
            ..Default::default()
        };
        let hits = device.search(&q)?;
        assert!(hits.iter().any(|h| h["id"] == "poi:42"), "{text}: {hits:?}");
        assert!(!hits.iter().any(|h| h["id"] == "poi:43"));
        let outside = device.search(&Query {
            bbox: Some([0., 0., 1., 1.]),
            ..q
        })?;
        assert!(outside.is_empty());
    }
    Ok(())
}

/// The pack knows a name absent from the global text index. Only a stable ID
/// join can find the full server record, including tags absent from the map.
#[tokio::test]
async fn api_serves_verified_assets_and_resolves_regional_suggestions() -> Result<()> {
    use airmail::{
        index::{AirmailIndex, SCHEMA_VERSION},
        poi::{Kind, OsmRef, OsmType, SchemafiedPoi, ToIndexPoi},
    };
    use airmail_service::{api::AppState, regions::Regions, router};
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let dir = tempfile::tempdir()?;
    let response = places();
    let mut sink = build::Sink::new(dir.path(), &response)?;
    sink.feature(poi(42));
    sink.finish(&response, br#"{"z":8,"x":134,"y":89,"release":"map"}"#)?;
    let path = dir.path().join("8/134/89.ogp");
    fs::create_dir_all(path.parent().unwrap())?;
    fs::copy(pack::resolve_pack_path(dir.path())?, &path)?;
    pack::places::load(&pack::Reader::open(&path)?)?;
    let asset = Asset::read(&path)?;
    let companion = Asset::read(&pack::places::sidecar_path(&path))?;
    fs::write(dir.path().join("manifest.json"),json!({
        "format":catalog::VERSION,"zoom":8,"release":"map","cells":{"8/134/89":{"pack":asset,"places":companion}}
    }).to_string())?;
    let index_dir = dir.path().join("index");
    let mut index = AirmailIndex::create(&index_dir)?;
    let mut doc = ToIndexPoi::new(
        Kind::Poi,
        vec!["Bistro".into()],
        Point::new(8.54, 47.37).into(),
        [
            ("name", "Bistro"),
            ("cardinal:poi_id", "42"),
            ("cardinal:version", "9"),
            ("opening_hours", "24/7"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect(),
    )
    .unwrap();
    doc.osm = Some(OsmRef {
        osm_type: OsmType::Node,
        id: 1123,
        version: Some(9),
    });
    let mut writer = index.writer()?;
    writer.add_poi(SchemafiedPoi::from(doc), "test")?;
    writer.commit()?;
    let app = router(Arc::new(AppState {
        index,
        regions: Some(Regions::open(dir.path())?),
        schema_version: SCHEMA_VERSION,
        documents: 1,
        poi_status: None,
        categories: Default::default(),
    }));
    let get = |uri: &str| {
        app.clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
    };
    let read = |r: axum::response::Response| async move {
        assert_eq!(r.status(), 200);
        serde_json::from_slice::<Value>(&to_bytes(r.into_body(), 1_000_000).await.unwrap()).unwrap()
    };
    let meta = read(get("/v1/packs/map/8/134/89.json").await?).await;
    assert_eq!(meta["pack"]["sha256"], asset.sha256);
    assert_eq!(get("/v1/packs/old/8/134/89.ogp").await?.status(), 404);
    assert_eq!(get("/v1/packs/map/8/134/89.unknown").await?.status(), 404);
    for suffix in ["ogp", "ogp.places"] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/v1/packs/map/8/134/89.{suffix}"))
                    .header("Range", "bytes=0-3")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), 206);
        assert_eq!(to_bytes(response.into_body(), 4).await?.len(), 4);
    }
    let no_bias = read(get("/v1/search?q=Lotus").await?).await;
    assert_eq!(no_bias["results"], json!([]));
    let found =
        read(get("/v1/search?q=Lotus&prefix=true&typos=true&focus=8.54,47.37").await?).await;
    let hit = &found["results"][0];
    assert_eq!(hit["id"], "poi:42", "{found}");
    assert_eq!(hit["poi"]["version"], 9);
    assert_eq!(hit["osm"]["tags"]["opening_hours"], "24/7");
    assert!(hit.get("pointer").is_none());
    let reopened = read(get("/v1/place?id=poi:42").await?).await;
    assert_eq!(reopened["result"]["osm"], hit["osm"]);
    let filtered = read(get("/v1/search?q=Lotus&focus=8.54,47.37&kind=street").await?).await;
    assert_eq!(filtered["results"], json!([]));
    Ok(())
}
