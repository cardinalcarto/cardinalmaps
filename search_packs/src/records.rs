//! Convert Cardinal's existing offline documents to Open Geocode search records.
use airmail::poi::{Kind, OsmType, ToIndexPoi as Doc};
use anyhow::{Context, Result};
use geocoder_flutter::documents::LOCAL_ID_TAG;
use og::{country::CountryCode, record::*};

pub fn tier(placetype: &str) -> PlaceLayer {
    match placetype {
        "country" => PlaceLayer::Country,
        "region" | "dependency" => PlaceLayer::Region,
        "macroregion" | "macrocounty" => PlaceLayer::SubRegion,
        "county" => PlaceLayer::District,
        "localadmin" => PlaceLayer::SubDistrict,
        "locality" => PlaceLayer::Locality,
        "borough" | "macrohood" => PlaceLayer::SubLocality,
        "neighbourhood" => PlaceLayer::Neighbourhood,
        "microhood" => PlaceLayer::SubNeighbourhood,
        _ => PlaceLayer::Place,
    }
}

// The native codec only has node/way/relation slots for these records, plus
// GERS for Overture POIs. Reserve negative keys per namespace, independent of
// row order. Never expose a codec key as a result ID. See catalog::resolve.
fn source(doc: &Doc) -> Result<SourceProvenance> {
    let (dataset, object_type, id) = if let Some(admin) = &doc.wof {
        ("wof", ObjectType::Relation, admin.id)
    } else if let Some(id) = doc.poi_id() {
        ("cardinal:poi", ObjectType::Node, id)
    } else if let Some(osm) = doc.osm {
        let kind = match osm.osm_type {
            OsmType::Node => ObjectType::Node,
            OsmType::Way => ObjectType::Way,
            OsmType::Relation => ObjectType::Relation,
        };
        return Ok(SourceProvenance::osm(kind, osm.id));
    } else {
        (
            "cardinal:local",
            ObjectType::Way,
            doc.tag(LOCAL_ID_TAG).context("missing local ID")?.parse()?,
        )
    };
    Ok(SourceProvenance {
        dataset: dataset.into(),
        object_type,
        object_id: -i64::try_from(id)?,
        tags: None,
    })
}

fn wikidata(value: Option<&str>) -> Option<u32> {
    value?.strip_prefix('Q')?.parse().ok().filter(|n| *n > 0)
}

pub fn project(doc: &Doc, observations: Option<usize>) -> Result<(Record, Option<AddressRecord>)> {
    let point = [doc.center.x(), doc.center.y()];
    let geometry = og::geo::point_geometry(point[0], point[1]);
    if doc.kind == Kind::Postcode {
        let postcode = doc.postcode.clone().context("postcode missing code")?;
        return Ok((
            Record::Postcode(PostcodeRecord {
                postcode,
                country: doc.country_code.as_deref().and_then(CountryCode::parse),
                geometry,
                source: DerivedSourceProvenance::osm_address_records(
                    observations.context("postcode requires source count")? as u64,
                ),
            }),
            None,
        ));
    }
    let source = source(doc)?;
    let name = doc
        .wof
        .as_ref()
        .map(|w| &w.default_name)
        .or_else(|| doc.names.first())
        .cloned()
        .unwrap_or_default();
    let alt_names = doc
        .names
        .iter()
        .chain(&doc.variant_names)
        .filter(|n| **n != name)
        .cloned()
        .collect();
    let prominence = Prominence {
        importance: (doc.importance * 255.).round() as u8,
        ..Default::default()
    };
    let address = || AddressComponents {
        number: doc.house_number.clone().unwrap_or_default(),
        street: doc.road.clone(),
        unit: doc.unit.clone(),
        postcode: doc.postcode.clone(),
        block_number_len: None,
        place: None,
        locality: None,
        region: None,
        country: None,
        areas: vec![],
    };
    let address_record = || AddressRecord {
        building: None,
        access: vec![],
        disputed: false,
        street_postcodes: vec![],
        address: address(),
        geometry: geometry.clone(),
        location_precision: LocationPrecision::Point,
        source: source.clone(),
    };
    let mut link = None;
    let record = match doc.kind {
        Kind::Admin => {
            let a = doc.wof.as_ref().context("admin without WOF record")?;
            Record::Place(
                tier(&a.placetype),
                PlaceRecord {
                    name,
                    alt_names,
                    place_type: a.placetype.clone(),
                    geometry,
                    source,
                    prominence,
                    wikidata: None,
                },
            )
        }
        Kind::Address => Record::Address(address_record()),
        Kind::Poi => {
            // Numbered street queries search the address index separately.
            if doc.house_number.is_some() && doc.road.is_some() {
                link = Some(address_record());
            }
            let category = doc
                .tags
                .iter()
                .find(|(k, v)| k != "building" && airmail::categories::is_category_tag(k, v))
                .map(|(k, v)| format!("{k}:{v}"))
                .unwrap_or_else(|| "place:other".into());
            let cuisine = doc
                .tag("cuisine")
                .map(airmail::categories::split_values)
                .unwrap_or_default();
            let brand = doc.tag("brand").map(|name| Brand {
                name: name.into(),
                wikidata: wikidata(doc.tag("brand:wikidata")),
            });
            Record::Poi(PoiRecord {
                name,
                alt_names,
                category,
                geometry,
                source,
                address: doc.house_number.as_ref().map(|_| address()),
                prominence,
                location_precision: LocationPrecision::Point,
                wikidata: wikidata(doc.tag("wikidata")),
                brand,
                aliases: vec![],
                gers_aliases: vec![],
                details: PoiDetails {
                    cuisine,
                    ..Default::default()
                }
                .kept(),
            })
        }
        Kind::Street => Record::Street(StreetRecord {
            name,
            alt_names,
            road_class: doc
                .tag("highway")
                .map(RoadClass::of_highway)
                .unwrap_or_default(),
            locality: None,
            geometry: geojson::Geometry::new(geojson::GeometryValue::from(&doc.geometry)),
            representative_point: point,
            source,
            other_ways: Default::default(),
        }),
        Kind::Postcode => unreachable!(),
    };
    Ok((record, link))
}
