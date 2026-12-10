//! Chains of stations: the stations of one road in one signed direction, in order of travel.
//!
//! A station alone says little about which carriageway it measures:
//! the two carriageways of a motorway are a few tens of meters apart,
//! and a signed direction is the road's, not the compass heading at the point.
//! A chain in order of travel does: only one carriageway can be driven through its stations
//! in that order.
//! The order comes from the mileposts and from the provider's rule for which way they rise
//! ([`RoadKnowledge::mileposts_rise`]), and is checked against the stations' positions.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use valhalla_graphtile::midgard::PointLL;
use valinor_live_traffic::{Direction, PointReading};

use crate::knowledge::{MilepostDoubt, RoadKnowledge, RoadSpec, StationDoubt, UnknownRoad};

/// Why a station sets no speeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    /// Another station of the feed has the same ID.
    DuplicateId,
    /// The station has no road designation, milepost, or position.
    Incomplete,
    /// The station's direction is "both" or unknown.
    NoDirection,
    /// The provider's rules don't cover the road designation.
    UnknownRoad,
    /// The designation names reversible or express lanes, which aren't a carriageway
    /// with one direction in the map.
    SpecialLanes,
    /// The provider's name or class for the station isn't one known to mean general lanes
    /// (an HOV, ramp, or collector-distributor detector, say).
    NotGeneralLanes,
    /// The station's position is a ramp meter's, on the ramp
    /// ([`StationDoubt::AtRampMeter`]).
    AtRampMeter,
    /// The station's name gives another milepost ([`StationDoubt::MilepostContradictsName`]).
    MilepostContradictsName,
    /// The station's name places it on another road or carriageway
    /// ([`StationDoubt::NameContradictsRoad`]).
    NameContradictsRoad,
    /// Another station of the chain has the same milepost, so their order is unknown.
    SharedMilepost,
    /// The chain has one station, so nothing fixes its carriageway.
    LoneStation,
    /// The chain's stations, in milepost order of travel, don't lead in its signed direction.
    ContradictsDirection,
    /// No line could be built for the station's road and direction
    /// ([`crate::carriageway`]).
    NoLine,
    /// No piece of its line covers the station.
    NotCovered,
    /// The station isn't an anchor, and lies before the first anchor of its piece or after
    /// the last: nothing is extrapolated ([`crate::line_placement`]).
    BeyondEndAnchors,
    /// The station isn't an anchor, and lies between two calibration stretches
    /// (across a milepost step or a seam).
    BetweenStretches,
    /// Placed by its milepost, the station's coordinates are too far from its position.
    FarFromMilepostPosition,
    /// The station isn't an anchor, and its provider's words cast doubt on placing it by its
    /// milepost ([`MilepostDoubt`]).
    MilepostDoubted,
    /// The station's position is on a bridge edge: not its road.
    OnBridge,
    /// The station's position is along a parallel stretch: two roadways carry its road,
    /// and nothing says which it measures.
    OnParallel,
    /// The station's position is on an edge its road's line in the other direction uses too.
    OnSharedEdge,
    /// The station is placed out of order along its line with a neighbor.
    OutOfOrder,
    /// The only station placed on its piece of line, so no neighbor confirms it.
    Isolated,
}

impl From<StationDoubt> for DropReason {
    fn from(doubt: StationDoubt) -> Self {
        match doubt {
            StationDoubt::AtRampMeter => Self::AtRampMeter,
            StationDoubt::MilepostContradictsName => Self::MilepostContradictsName,
            StationDoubt::NameContradictsRoad => Self::NameContradictsRoad,
        }
    }
}

impl DropReason {
    /// The reason in a few words, for reports.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::DuplicateId => "duplicate station ID",
            Self::Incomplete => "no road, milepost, or position",
            Self::NoDirection => "no single direction",
            Self::UnknownRoad => "unknown road designation",
            Self::SpecialLanes => "reversible or express lanes",
            Self::NotGeneralLanes => "not known to measure general lanes",
            Self::AtRampMeter => "placed at a ramp meter, off its carriageway",
            Self::MilepostContradictsName => "its name gives another milepost",
            Self::NameContradictsRoad => "its name places it on another road or carriageway",
            Self::SharedMilepost => "shares its milepost with another station of the chain",
            Self::LoneStation => "only station of its road and direction",
            Self::ContradictsDirection => "milepost order contradicts the signed direction",
            Self::NoLine => "its road and direction have no line",
            Self::NotCovered => "no piece of its line covers it",
            Self::BeyondEndAnchors => "beyond its piece's end anchors (nothing is extrapolated)",
            Self::BetweenStretches => "between two calibration stretches",
            Self::FarFromMilepostPosition => "coordinates far from where its milepost places it",
            Self::MilepostDoubted => "not an anchor, and its name casts doubt on its milepost",
            Self::OnBridge => "placed on a bridge edge, not its road",
            Self::OnParallel => "placed along a parallel stretch (two roadways carry the road)",
            Self::OnSharedEdge => "placed on an edge shared with the other direction's line",
            Self::OutOfOrder => "placed out of order along its line",
            Self::Isolated => "the only station placed on its piece of line",
        }
    }
}

/// A station that can be matched.
#[derive(Clone, Debug, PartialEq)]
pub struct Station {
    pub id: String,
    pub milepost: f64,
    pub position: PointLL,
    pub description: Option<String>,
    /// Why the station must not be placed by its milepost, should its coordinates fail
    /// ([`RoadKnowledge::milepost_doubt`]).
    pub milepost_doubt: Option<MilepostDoubt>,
}

/// The stations of one road in one signed direction, in order of travel.
#[derive(Clone, Debug)]
pub struct Chain {
    pub road: String,
    pub direction: Direction,
    pub spec: RoadSpec,
    pub stations: Vec<Station>,
}

impl Chain {
    /// The chain's name in reports (`005 northbound`).
    pub fn label(&self) -> String {
        format!("{} {}", self.road, direction_name(self.direction))
    }
}

/// A direction's name in reports.
pub const fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Northbound => "northbound",
        Direction::Southbound => "southbound",
        Direction::Eastbound => "eastbound",
        Direction::Westbound => "westbound",
        Direction::Both => "both",
        Direction::Unknown => "unknown",
    }
}

/// The compass heading of a signed direction, in degrees.
pub const fn direction_heading_deg(direction: Direction) -> Option<f64> {
    match direction {
        Direction::Northbound => Some(0.0),
        Direction::Eastbound => Some(90.0),
        Direction::Southbound => Some(180.0),
        Direction::Westbound => Some(270.0),
        Direction::Both | Direction::Unknown => None,
    }
}

/// A station left out of every chain, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedStation {
    pub id: String,
    pub road: Option<String>,
    pub direction: Direction,
    pub reason: DropReason,
}

/// Sorts a feed's stations into chains.
///
/// `min_direction_cosine` is the least cosine of the angle between a chain's net displacement
/// and its signed direction (see [`crate::settings::MatchSettings::min_direction_cosine`]).
#[expect(clippy::too_many_lines, reason = "the rules for one station, in order")]
pub fn build_chains(
    readings: &[PointReading],
    knowledge: &dyn RoadKnowledge,
    min_direction_cosine: f64,
) -> (Vec<Chain>, Vec<DroppedStation>) {
    let mut dropped = Vec::new();
    let mut id_counts: HashMap<&str, usize> = HashMap::new();
    for reading in readings {
        *id_counts.entry(reading.id.as_str()).or_default() += 1;
    }

    // Ordered, so that chains come out in the same order whatever the feed's order.
    let mut groups: BTreeMap<(String, u8), (Direction, Vec<Station>)> = BTreeMap::new();
    for reading in readings {
        let location = &reading.location;
        let mut drop = |reason| {
            dropped.push(DroppedStation {
                id: reading.id.clone(),
                road: location.road.clone(),
                direction: location.direction,
                reason,
            });
        };
        if id_counts.get(reading.id.as_str()).copied().unwrap_or(0) > 1 {
            drop(DropReason::DuplicateId);
            continue;
        }
        if !knowledge
            .measures_general_lanes(reading.name.as_deref(), reading.station_class.as_deref())
        {
            drop(DropReason::NotGeneralLanes);
            continue;
        }
        let (Some(road), Some(milepost), Some(lat), Some(lon)) = (
            location.road.as_deref(),
            location.milepost,
            location.lat,
            location.lon,
        ) else {
            drop(DropReason::Incomplete);
            continue;
        };
        if !(milepost.is_finite() && lat.is_finite() && lon.is_finite()) {
            drop(DropReason::Incomplete);
            continue;
        }
        let order = match location.direction {
            Direction::Northbound => 0,
            Direction::Southbound => 1,
            Direction::Eastbound => 2,
            Direction::Westbound => 3,
            Direction::Both | Direction::Unknown => {
                drop(DropReason::NoDirection);
                continue;
            }
        };
        // Only a station of a covered road is doubted:
        // any other is dropped for its road below, which says more.
        if knowledge.road(road).is_ok()
            && let Some(doubt) = knowledge.doubt(reading)
        {
            drop(doubt.into());
            continue;
        }
        groups
            .entry((road.to_owned(), order))
            .or_insert_with(|| (location.direction, Vec::new()))
            .1
            .push(Station {
                id: reading.id.clone(),
                milepost,
                position: PointLL::new(lon, lat),
                description: location.description.clone(),
                milepost_doubt: knowledge.milepost_doubt(reading),
            });
    }

    let mut chains = Vec::new();
    for ((road, _), (direction, mut stations)) in groups {
        let mut drop_all = |stations: &[Station], reason| {
            dropped.extend(stations.iter().map(|station| DroppedStation {
                id: station.id.clone(),
                road: Some(road.clone()),
                direction,
                reason,
            }));
        };
        let spec = match knowledge.road(&road) {
            Ok(spec) => spec,
            Err(UnknownRoad::Designation) => {
                drop_all(&stations, DropReason::UnknownRoad);
                continue;
            }
            Err(UnknownRoad::SpecialLanes) => {
                drop_all(&stations, DropReason::SpecialLanes);
                continue;
            }
        };
        let Some(rising) = knowledge.mileposts_rise(&road, direction) else {
            drop_all(&stations, DropReason::NoDirection);
            continue;
        };
        stations.sort_by(|a, b| a.milepost.total_cmp(&b.milepost).then(a.id.cmp(&b.id)));
        // Stations at one milepost have no order of travel between them.
        let same = |a: &Station, b: &Station| a.milepost.to_bits() == b.milepost.to_bits();
        let is_shared: Vec<bool> = (0..stations.len())
            .map(|i| {
                (i > 0 && same(&stations[i - 1], &stations[i]))
                    || stations
                        .get(i + 1)
                        .is_some_and(|next| same(next, &stations[i]))
            })
            .collect();
        let mut shared = Vec::new();
        let mut kept = Vec::new();
        for (station, is_shared) in stations.into_iter().zip(is_shared) {
            if is_shared {
                shared.push(station);
            } else {
                kept.push(station);
            }
        }
        let mut stations = kept;
        drop_all(&shared, DropReason::SharedMilepost);
        if !rising {
            stations.reverse();
        }
        let (Some(first), Some(last)) = (stations.first(), stations.last()) else {
            continue;
        };
        if stations.len() < 2 {
            drop_all(&stations, DropReason::LoneStation);
            continue;
        }
        let agrees = direction_heading_deg(direction).is_some_and(|signed| {
            first.position != last.position
                && (first.position.heading(last.position) - signed)
                    .to_radians()
                    .cos()
                    >= min_direction_cosine
        });
        if !agrees {
            drop_all(&stations, DropReason::ContradictsDirection);
            continue;
        }
        chains.push(Chain {
            road,
            direction,
            spec,
            stations,
        });
    }
    (chains, dropped)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::knowledge::{Odot, Wsdot};
    use valinor_live_traffic::{FlowLevel, RoadLocation};

    pub(crate) fn reading(
        id: &str,
        road: &str,
        direction: Direction,
        milepost: f64,
        lat: f64,
        lon: f64,
    ) -> PointReading {
        PointReading {
            id: id.to_owned(),
            location: RoadLocation {
                road: Some(road.to_owned()),
                direction,
                milepost: Some(milepost),
                lat: Some(lat),
                lon: Some(lon),
                description: None,
            },
            name: None,
            station_class: None,
            observed_at: Some(0),
            level: Some(FlowLevel::FreeFlow),
            speed_kph: None,
        }
    }

    fn ids(chain: &Chain) -> Vec<&str> {
        chain.stations.iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn chains_are_in_order_of_travel() {
        let readings = [
            reading("n2", "005", Direction::Northbound, 2.0, 47.02, -122.0),
            reading("n1", "005", Direction::Northbound, 1.0, 47.01, -122.0),
            reading("n3", "005", Direction::Northbound, 3.0, 47.03, -122.0),
            reading("s1", "005", Direction::Southbound, 1.0, 47.01, -122.0003),
            reading("s3", "005", Direction::Southbound, 3.0, 47.03, -122.0003),
            reading("s2", "005", Direction::Southbound, 2.0, 47.02, -122.0003),
        ];
        let (chains, dropped) = build_chains(&readings, &Wsdot, 0.3);
        assert!(dropped.is_empty());
        assert_eq!(chains.len(), 2);
        assert_eq!(chains[0].label(), "005 northbound");
        assert_eq!(ids(&chains[0]), ["n1", "n2", "n3"]);
        assert_eq!(chains[0].spec.route_numbers, ["I 5"]);
        assert_eq!(chains[1].label(), "005 southbound");
        assert_eq!(ids(&chains[1]), ["s3", "s2", "s1"]);
    }

    #[test]
    fn sr_16_runs_westbound_with_rising_mileposts() {
        // Milepost 0 in the south-east, rising to the north-west.
        let readings = [
            reading("w1", "016", Direction::Westbound, 1.0, 47.24, -122.50),
            reading("w2", "016", Direction::Westbound, 5.0, 47.28, -122.56),
            reading("e1", "016", Direction::Eastbound, 1.0, 47.24, -122.50),
            reading("e2", "016", Direction::Eastbound, 5.0, 47.28, -122.56),
        ];
        let (chains, dropped) = build_chains(&readings, &Wsdot, 0.3);
        assert!(dropped.is_empty());
        assert_eq!(ids(&chains[0]), ["e2", "e1"]);
        assert_eq!(ids(&chains[1]), ["w1", "w2"]);
    }

    #[test]
    fn a_chain_that_contradicts_its_direction_is_dropped() {
        // "Northbound" with mileposts that rise to the south.
        let readings = [
            reading("a", "005", Direction::Northbound, 1.0, 47.03, -122.0),
            reading("b", "005", Direction::Northbound, 2.0, 47.01, -122.0),
        ];
        let (chains, dropped) = build_chains(&readings, &Wsdot, 0.3);
        assert!(chains.is_empty());
        assert_eq!(dropped.len(), 2);
        assert!(
            dropped
                .iter()
                .all(|d| d.reason == DropReason::ContradictsDirection)
        );
    }

    #[test]
    fn a_station_of_a_class_not_known_to_be_general_lanes_is_dropped() {
        let mut hov = reading("hov", "005", Direction::Northbound, 1.5, 47.015, -122.0);
        hov.station_class = Some("HOV".to_owned());
        let readings = [
            reading("a", "005", Direction::Northbound, 1.0, 47.01, -122.0),
            hov,
            reading("b", "005", Direction::Northbound, 2.0, 47.02, -122.0),
        ];
        let (chains, dropped) = build_chains(&readings, &Wsdot, 0.3);
        assert_eq!(chains.len(), 1);
        assert_eq!(ids(&chains[0]), ["a", "b"]);
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].reason, DropReason::NotGeneralLanes);
    }

    #[test]
    fn stations_doubted_by_their_names_are_dropped_with_reasons() {
        let odot = |id: &str, road: &str, milepost: f64, lat: f64, name: &str| {
            let mut reading = reading(id, road, Direction::Northbound, milepost, lat, -122.0);
            reading.name = Some(name.to_owned());
            reading.station_class = Some("MAINLINE".to_owned());
            reading
        };
        let readings = [
            odot("a", "I-5", 1.0, 45.01, "Elm (9DS001) @ NB I-5 MP1.0"),
            odot("meter", "I-5", 1.5, 45.015, "Oak (9R338) to NB I-5 MP1.5"),
            odot("slip", "I-5", 102.0, 45.02, "Ash (9DS002) @ NB I-5 MP2.0"),
            odot("other", "I-5", 2.5, 45.025, "Fir (9DS003) @ NB OR35 MP2.5"),
            odot("b", "I-5", 3.0, 45.03, "Yew (9DS004) @ NB I-5 MP3.0"),
            // A road that isn't covered says so, whatever the name.
            odot("ds", "DS", 3.0, 45.03, "Oak (9R339) to NB I-5"),
        ];
        let (chains, dropped) = build_chains(&readings, &Odot, 0.3);
        assert_eq!(chains.len(), 1);
        assert_eq!(ids(&chains[0]), ["a", "b"]);
        assert_eq!(chains[0].spec.route_numbers, ["I 5"]);
        let mut reasons: Vec<(&str, DropReason)> =
            dropped.iter().map(|d| (d.id.as_str(), d.reason)).collect();
        reasons.sort_unstable();
        assert_eq!(
            reasons,
            [
                ("ds", DropReason::UnknownRoad),
                ("meter", DropReason::AtRampMeter),
                ("other", DropReason::NameContradictsRoad),
                ("slip", DropReason::MilepostContradictsName),
            ]
        );
    }

    #[test]
    fn unusable_stations_are_dropped_with_reasons() {
        let mut no_position = reading("np", "005", Direction::Northbound, 5.0, 47.0, -122.0);
        no_position.location.lat = None;
        no_position.location.lon = None;
        let mut no_milepost = reading("nm", "005", Direction::Northbound, 5.0, 47.0, -122.0);
        no_milepost.location.milepost = None;
        let readings = [
            reading("n1", "005", Direction::Northbound, 1.0, 47.01, -122.0),
            reading("n2", "005", Direction::Northbound, 2.0, 47.02, -122.0),
            // Two stations at one milepost: neither is used.
            reading("t1", "005", Direction::Northbound, 3.0, 47.03, -122.0),
            reading("t2", "005", Direction::Northbound, 3.0, 47.03, -122.0),
            no_position,
            no_milepost,
            reading("dup", "005", Direction::Northbound, 7.0, 47.07, -122.0),
            reading("dup", "005", Direction::Southbound, 7.0, 47.07, -122.0),
            reading("both", "005", Direction::Both, 8.0, 47.08, -122.0),
            reading("unknown", "005", Direction::Unknown, 8.0, 47.08, -122.0),
            reading("lone", "101", Direction::Northbound, 8.0, 47.08, -122.0),
            reading(
                "exp1",
                "005RL005EXP",
                Direction::Northbound,
                8.0,
                47.08,
                -122.0,
            ),
            reading(
                "exp2",
                "005RL005EXP",
                Direction::Northbound,
                9.0,
                47.09,
                -122.0,
            ),
            reading("odd", "5", Direction::Northbound, 9.0, 47.09, -122.0),
        ];
        let (chains, dropped) = build_chains(&readings, &Wsdot, 0.3);
        assert_eq!(chains.len(), 1);
        assert_eq!(ids(&chains[0]), ["n1", "n2"]);
        let mut reasons: Vec<(&str, DropReason)> =
            dropped.iter().map(|d| (d.id.as_str(), d.reason)).collect();
        reasons.sort_unstable();
        assert_eq!(
            reasons,
            [
                ("both", DropReason::NoDirection),
                ("dup", DropReason::DuplicateId),
                ("dup", DropReason::DuplicateId),
                ("exp1", DropReason::SpecialLanes),
                ("exp2", DropReason::SpecialLanes),
                ("lone", DropReason::LoneStation),
                ("nm", DropReason::Incomplete),
                ("np", DropReason::Incomplete),
                ("odd", DropReason::UnknownRoad),
                ("t1", DropReason::SharedMilepost),
                ("t2", DropReason::SharedMilepost),
                ("unknown", DropReason::NoDirection),
            ]
        );
    }
}
