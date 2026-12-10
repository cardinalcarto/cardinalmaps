//! What is known about one provider's way of naming roads and directions.
//!
//! This is the only provider-specific part of matching.
//! Everything else (chains of stations, extents, closures, writing tiles, staleness)
//! is common, and asks a [`RoadKnowledge`] six questions:
//! which route numbers in the map a road designation means,
//! whether mileposts rise or fall in a signed direction of travel,
//! how long a milepost unit is,
//! whether a station measures general lanes,
//! whether the provider's own words for a station cast doubt on where it is,
//! and whether they cast doubt on placing it by its milepost.

use valinor_live_traffic::{Direction, PointReading};

use crate::graph::opposite;

/// What a provider's road designation means in the map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoadSpec {
    /// The route numbers (as graph tiles spell them: `I 5`, `US 2`, `SR 520`),
    /// any one of which marks an edge as part of this road.
    pub route_numbers: Vec<String>,
}

/// Why a designation or direction can't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownRoad {
    /// The designation isn't one this provider's rules cover.
    Designation,
    /// The designation names lanes that aren't a general carriageway of their own in the map
    /// (reversible or express lanes, say).
    SpecialLanes,
}

/// Why a station of a covered road is doubted, going by the provider's own words for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StationDoubt {
    /// The station is a ramp meter's, and its position is the meter's, on the ramp,
    /// away from the carriageway its detectors measure.
    AtRampMeter,
    /// The station's name gives a milepost far from the station's own.
    MilepostContradictsName,
    /// The station's name places it on another road, or on its road's other carriageway.
    NameContradictsRoad,
}

/// Why a station must not be placed by its milepost when its coordinates fail,
/// going by the provider's own words for it.
///
/// Such a station is still matched by its coordinates, which put it on a carriageway only
/// if it lies by one. Placed by milepost, it would be put on the carriageway wherever it is,
/// and a station that measures a ramp would set the carriageway's speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MilepostDoubt {
    /// The station's name names a ramp meter, though not as its own code
    /// (`Macadam (2DS199) @ NB I-5 MP299.48 [2R301]`).
    NamesRampMeter,
    /// The station's name calls it a ramp (`Powell Ramp (2DS153) @ NB I-205`),
    /// though its class says general lanes.
    CallsItselfARamp,
}

/// A provider's road designations and directions, in the map's terms.
pub trait RoadKnowledge: Sync {
    /// The road a designation means.
    ///
    /// # Errors
    ///
    /// Fails for designations the rules don't cover. Those are dropped and counted, never guessed.
    fn road(&self, designation: &str) -> Result<RoadSpec, UnknownRoad>;

    /// Whether mileposts rise in this direction of travel on this road.
    /// `None` for [`Direction::Both`] and [`Direction::Unknown`].
    fn mileposts_rise(&self, designation: &str, direction: Direction) -> Option<bool>;

    /// The length of one milepost unit, in meters.
    fn milepost_unit_m(&self) -> f64;

    /// Whether a station measures the general lanes of its carriageway,
    /// going by the provider's own name and class for it.
    ///
    /// A detector of HOV or express lanes, a ramp, or a collector-distributor road must
    /// never set its carriageway's speed, so an implementation answers `true` only for
    /// names and classes it knows to be general lanes.
    fn measures_general_lanes(&self, name: Option<&str>, station_class: Option<&str>) -> bool;

    /// Whether the provider's own words for a station (its name, say) contradict
    /// what the matching relies on: its position, milepost, road, or direction.
    ///
    /// A doubted station is dropped and counted. This only ever drops a station:
    /// nothing in a name adds one, or changes where it goes.
    fn doubt(&self, reading: &PointReading) -> Option<StationDoubt>;

    /// Whether the provider's own words for a station that isn't doubted
    /// (see [`RoadKnowledge::doubt`]) cast doubt on placing it by its milepost,
    /// should its coordinates fail.
    ///
    /// This only ever keeps a station from being placed by milepost:
    /// it doesn't change how the station is matched by its coordinates.
    /// Nothing is doubted unless an implementation says so.
    fn milepost_doubt(&self, _reading: &PointReading) -> Option<MilepostDoubt> {
        None
    }
}

/// The knowledge for a provider, by its name in documents.
pub fn knowledge_for(provider: &str) -> Option<&'static dyn RoadKnowledge> {
    match provider {
        "wsdot" => Some(&Wsdot),
        "odot" => Some(&Odot),
        _ => None,
    }
}

/// Washington State DOT.
///
/// A designation is the three-digit state route number (`005` is I-5, `002` is US 2, and
/// `520` is SR 520), optionally followed by a related route type and qualifier
/// (`005RL005EXP`: the reversible lanes of I-5; `395SPNSC`: the North Spokane Corridor spur
/// of US 395).
///
/// Mileposts rise northbound and eastbound, with one exception among the roads that carry
/// stations: SR 16 runs from Tacoma (milepost 0) north-west to Gorst and is signed east-west,
/// so its mileposts rise westbound.
/// (Checked on the December 2026 station list: for every other road and direction the net
/// displacement in milepost order agrees with the signed direction.)
/// The common matching code checks this against the stations' positions for every chain,
/// and drops a chain that contradicts it, so a missing exception fails visibly.
#[derive(Clone, Copy, Debug)]
pub struct Wsdot;

/// State route numbers that are Interstates.
const WSDOT_INTERSTATES: [u16; 7] = [5, 82, 90, 182, 205, 405, 705];
/// State route numbers that are US routes.
const WSDOT_US_ROUTES: [u16; 8] = [2, 12, 97, 101, 195, 197, 395, 730];
/// State routes signed east-west whose mileposts rise westbound.
const WSDOT_RISING_WESTBOUND: [&str; 1] = ["016"];

impl RoadKnowledge for Wsdot {
    fn road(&self, designation: &str) -> Result<RoadSpec, UnknownRoad> {
        let (number, suffix) = designation
            .split_at_checked(3)
            .ok_or(UnknownRoad::Designation)?;
        if !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(UnknownRoad::Designation);
        }
        let number: u16 = number.parse().map_err(|_| UnknownRoad::Designation)?;
        // State routes are `SR 520` in maps built from OpenStreetMap's route relations,
        // and `WA 520` in maps built from way tags.
        let mut route_numbers = if WSDOT_INTERSTATES.contains(&number) {
            vec![format!("I {number}")]
        } else if WSDOT_US_ROUTES.contains(&number) {
            vec![format!("US {number}")]
        } else {
            vec![format!("SR {number}"), format!("WA {number}")]
        };
        match suffix {
            "" => {}
            // The North Spokane Corridor: a freeway of its own beside US 395's present route,
            // mapped as the future US 395.
            "SPNSC" => route_numbers = vec![format!("US {number} Future")],
            // Reversible lanes: one roadway whose direction changes through the day.
            // A graph edge has one direction, so these can't be matched as a carriageway.
            s if s.starts_with("RL") => return Err(UnknownRoad::SpecialLanes),
            _ => return Err(UnknownRoad::Designation),
        }
        Ok(RoadSpec { route_numbers })
    }

    fn mileposts_rise(&self, designation: &str, direction: Direction) -> Option<bool> {
        let rising_westbound = designation
            .get(..3)
            .is_some_and(|number| WSDOT_RISING_WESTBOUND.contains(&number));
        match direction {
            Direction::Northbound => Some(true),
            Direction::Southbound => Some(false),
            Direction::Eastbound => Some(!rising_westbound),
            Direction::Westbound => Some(rising_westbound),
            Direction::Both | Direction::Unknown => None,
        }
    }

    fn milepost_unit_m(&self) -> f64 {
        1_609.344
    }

    /// WSDOT gives no class, and its station names (`005es16732`, and the Eastern region's
    /// `RTMS-...`, `I90-MM...`, and `SSHD-...`) don't tell general lanes from others:
    /// the reversible lanes are told by their road designation instead.
    /// So every station without a class counts, and a class, should one appear,
    /// is one these rules don't know.
    fn measures_general_lanes(&self, _name: Option<&str>, station_class: Option<&str>) -> bool {
        station_class.is_none()
    }

    /// Nothing about WSDOT's stations is doubted: their names are codes (`005es16732`).
    fn doubt(&self, _reading: &PointReading) -> Option<StationDoubt> {
        None
    }
}

/// Oregon DOT (`TripCheck`).
///
/// ODOT designates a road by its signed route, in two spellings:
/// detector stations by their `highway-name` (`I-5`, `OR-217`, `US26`, and outside the
/// Portland region with the region before it: `R3 I-5`, `R4 US97`),
/// and incidents by their `route-id` (`I5`, `OR217`, `OR99W`).
/// Both mean the same route here. A few stations name a highway instead of a route:
/// `Mt. Hood` (US 26 over Mount Hood; the highway goes on as OR 35, and its stations there are
/// told by their names: see its `doubt`) and `R2 Beltline Hwy` (OR 569 in Eugene).
/// Anything else is not covered: ODOT's grab-bag `DS` (ramp and connector stations),
/// `Construction` (test stations), highways without a route number of their own
/// (`R2 Delta Hwy`), and suffixed routes (`US30BY`, `OR126B`, `OR99EB`),
/// whose spelling in the map hasn't been checked.
///
/// Mileposts are those of ODOT's internal highways, which are not routes:
/// US 26 runs over several of them, and on the Warm Springs Highway its mileposts rise
/// "southbound" in ODOT's own words. So whether mileposts rise in a direction is known only
/// for the routes in `ODOT_RISING` below, and only for directions on the axis ODOT names
/// them on; any other route or direction gets `None`, and its stations and one-way
/// closures are dropped, never guessed.
///
/// Only stations of class `MAINLINE` count: ODOT's other classes are `HOV` and
/// `COLLECT/DIST`. (Auxiliary, merge, and ramp lanes, numbered 0, 8, and 9, are already left
/// out of a station's speed when the document is made.)
#[derive(Clone, Copy, Debug)]
pub struct Odot;

/// A system of signed routes in Oregon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OdotSystem {
    Interstate,
    Us,
    Oregon,
}

/// The branch letter of OR 99E and OR 99W, which are routes of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OdotBranch {
    East,
    West,
}

/// A signed route in Oregon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OdotRoute {
    system: OdotSystem,
    number: u16,
    branch: Option<OdotBranch>,
}

impl OdotRoute {
    const fn new(system: OdotSystem, number: u16) -> Self {
        Self {
            system,
            number,
            branch: None,
        }
    }

    /// The route an ODOT designation means: see [`Odot`].
    fn parse(designation: &str) -> Result<Self, UnknownRoad> {
        // `R1 ` to `R5 `: the ODOT region, which some stations' highway names start with.
        let designation = match designation.as_bytes() {
            [b'R', b'1'..=b'5', b' ', ..] => designation.get(3..).unwrap_or_default(),
            _ => designation,
        };
        if let Some((_, route)) = ODOT_NAMED_HIGHWAYS
            .iter()
            .find(|(name, _)| *name == designation)
        {
            return Ok(*route);
        }
        let (system, rest) = if let Some(rest) = designation.strip_prefix("US") {
            (OdotSystem::Us, rest)
        } else if let Some(rest) = designation.strip_prefix("OR") {
            (OdotSystem::Oregon, rest)
        } else if let Some(rest) = designation.strip_prefix('I') {
            (OdotSystem::Interstate, rest)
        } else {
            return Err(UnknownRoad::Designation);
        };
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (number, suffix) = rest
            .split_at_checked(digits)
            .ok_or(UnknownRoad::Designation)?;
        if number.is_empty() || number.len() > 3 || number.starts_with('0') {
            return Err(UnknownRoad::Designation);
        }
        let number: u16 = number.parse().map_err(|_| UnknownRoad::Designation)?;
        let branch = match (system, number, suffix) {
            (_, _, "") => None,
            (OdotSystem::Oregon, 99, "E") => Some(OdotBranch::East),
            (OdotSystem::Oregon, 99, "W") => Some(OdotBranch::West),
            _ => return Err(UnknownRoad::Designation),
        };
        Ok(Self {
            system,
            number,
            branch,
        })
    }

    /// The route number as graph tiles spell it (`I 5`, `US 26`, `OR 217`, `OR 99W`),
    /// from OpenStreetMap's route relations and way tags alike.
    fn route_number(self) -> String {
        let system = match self.system {
            OdotSystem::Interstate => "I",
            OdotSystem::Us => "US",
            OdotSystem::Oregon => "OR",
        };
        let branch = match self.branch {
            None => "",
            Some(OdotBranch::East) => "E",
            Some(OdotBranch::West) => "W",
        };
        format!("{system} {}{branch}", self.number)
    }
}

/// Station highway names that name a highway rather than a route, and the route they carry.
const ODOT_NAMED_HIGHWAYS: [(&str, OdotRoute); 2] = [
    // The Mount Hood Highway, signed US 26 up to Government Camp
    // (beyond, it is OR 35, which `Odot::doubt` tells by the stations' names).
    ("Mt. Hood", OdotRoute::new(OdotSystem::Us, 26)),
    // The Beltline Highway in Eugene, signed OR 569 (with the region prefix: `R2 Beltline Hwy`).
    ("Beltline Hwy", OdotRoute::new(OdotSystem::Oregon, 569)),
];

/// The routes whose mileposts are known to rise in one signed direction wherever ODOT names
/// that route's directions on that axis, and the direction.
///
/// ODOT's own data says so: an incident carries its highway's `increasing-direction`,
/// and the stations of a route give the order of their mileposts along it.
/// (Checked on the December 2026 incidents and detector inventory.)
///
/// - I 5 (the Pacific Highway, from California), I 205, and I 405: northbound.
/// - I 84 (the Columbia River and Old Oregon Trail highways): eastbound.
/// - US 26 where ODOT says eastbound or westbound (the Sunset, Mount Hood,
///   and Ochoco highways): eastbound. On the Warm Springs Highway ODOT calls US 26's
///   directions northbound and southbound, which this table leaves unknown.
/// - US 97 (The Dalles-California Highway, from the Columbia River): southbound.
/// - OR 62 (the Crater Lake Highway): eastbound, in ODOT's words, though OR 62 runs north
///   from Medford and the map signs it north-south; its stations are dropped by the common
///   check of a chain's course against its signed direction.
/// - OR 217 (the Beaverton-Tigard Highway, from US 26): southbound.
/// - OR 569 (the Beltline Highway): eastbound.
///
/// The common matching code checks this against the stations' positions for every chain,
/// and drops a chain that contradicts it. A closure has no such check, which is why routes
/// whose highways disagree are left out rather than given a majority rule.
const ODOT_RISING: [(OdotRoute, Direction); 9] = [
    (
        OdotRoute::new(OdotSystem::Interstate, 5),
        Direction::Northbound,
    ),
    (
        OdotRoute::new(OdotSystem::Interstate, 84),
        Direction::Eastbound,
    ),
    (
        OdotRoute::new(OdotSystem::Interstate, 205),
        Direction::Northbound,
    ),
    (
        OdotRoute::new(OdotSystem::Interstate, 405),
        Direction::Northbound,
    ),
    (OdotRoute::new(OdotSystem::Us, 26), Direction::Eastbound),
    (OdotRoute::new(OdotSystem::Us, 97), Direction::Southbound),
    (OdotRoute::new(OdotSystem::Oregon, 62), Direction::Eastbound),
    (
        OdotRoute::new(OdotSystem::Oregon, 217),
        Direction::Southbound,
    ),
    (
        OdotRoute::new(OdotSystem::Oregon, 569),
        Direction::Eastbound,
    ),
];

impl RoadKnowledge for Odot {
    fn road(&self, designation: &str) -> Result<RoadSpec, UnknownRoad> {
        let route = OdotRoute::parse(designation)?;
        Ok(RoadSpec {
            route_numbers: vec![route.route_number()],
        })
    }

    fn mileposts_rise(&self, designation: &str, direction: Direction) -> Option<bool> {
        let route = OdotRoute::parse(designation).ok()?;
        let (_, rising) = ODOT_RISING.iter().find(|(known, _)| *known == route)?;
        if matches!(direction, Direction::Both | Direction::Unknown) {
            None
        } else if direction == *rising {
            Some(true)
        } else if direction == opposite(*rising) {
            Some(false)
        } else {
            // A direction on the other axis: what ODOT calls it there isn't known.
            None
        }
    }

    fn milepost_unit_m(&self) -> f64 {
        1_609.344
    }

    fn measures_general_lanes(&self, _name: Option<&str>, station_class: Option<&str>) -> bool {
        station_class == Some("MAINLINE")
    }

    /// ODOT's names follow a pattern: the cross street, the station's own item code in
    /// parentheses, where it is, and often its milepost
    /// (`Denney (2R342) to NB OR217 MP2.68`, `Halsey (2DS004) @ NB I-205 MP21.68`).
    /// Three things in a name are trusted to rule a station out, in this order:
    ///
    /// - An item code of a ramp meter (`(2R342)`, `(5R002)`, `(2R306_2)`):
    ///   the station's position is its meter's, on the ramp.
    ///   Matching through a point on a ramp leads the matched path off the road and through
    ///   the interchange, which costs the stations around it their checks.
    ///   (Data stations, `(2DS004)`, are left to the common checks: most lie by their
    ///   carriageway, and those nearer a ramp are dropped there. A ramp meter's code in
    ///   brackets after a data station's, `[2R035]`, names a neighbor, not the station:
    ///   see [`Odot::milepost_doubt`].)
    /// - A milepost (`MP2.68`) more than a mile (`ODOT_NAME_MILEPOST_TOLERANCE`) from the station's:
    ///   one of the two is wrong, and the station's place in its chain is unknown.
    ///   (Within the tolerance the two often differ a little, and either may be the closer.)
    /// - A carriageway after `@`, a direction and a route (`@ EB OR35`),
    ///   of another route than the station's road (the Mount Hood Highway carries OR 35
    ///   beyond Government Camp, and its stations there are designated `Mt. Hood`, as on
    ///   US 26), or in the opposite direction.
    ///   A route without a direction after `@` (`NB I-5 (2DS011) @ I-405`) names a junction,
    ///   not a carriageway, and is not read.
    fn doubt(&self, reading: &PointReading) -> Option<StationDoubt> {
        let name = reading.name.as_deref()?;
        if names_ramp_meter(name, &['(']) {
            return Some(StationDoubt::AtRampMeter);
        }
        if let (Some(stated), Some(milepost)) = (name_milepost(name), reading.location.milepost)
            && (stated - milepost).abs() > ODOT_NAME_MILEPOST_TOLERANCE
        {
            return Some(StationDoubt::MilepostContradictsName);
        }
        let own = reading
            .location
            .road
            .as_deref()
            .map(OdotRoute::parse)?
            .ok()?;
        let (direction, route) = name_carriageway(name)?;
        (route != own || direction == opposite(reading.location.direction))
            .then_some(StationDoubt::NameContradictsRoad)
    }

    /// Two things in a name keep a station from being placed by its milepost,
    /// though it is matched by its coordinates as any other:
    ///
    /// - A ramp meter's item code in brackets after the station's own
    ///   (`Macadam (2DS199) @ NB I-5 MP299.48 [2R301]`).
    ///   Most such stations lie by their carriageway, and their speeds track its,
    ///   but the coordinates of those that fail to match were found on the meter's ramp,
    ///   and nothing tells which of the two such a station measures.
    /// - The word `Ramp` (`Powell Ramp (2DS153) @ NB I-205`), as a whole word and in that
    ///   case: the class says general lanes, the name says a ramp, and nothing tells which.
    ///   (Names with `on-ramp` or `off-ramp` in lower case name a cross street's ramp,
    ///   and aren't read.)
    fn milepost_doubt(&self, reading: &PointReading) -> Option<MilepostDoubt> {
        let name = reading.name.as_deref()?;
        if names_ramp_meter(name, &['[']) {
            Some(MilepostDoubt::NamesRampMeter)
        } else if calls_itself_a_ramp(name) {
            Some(MilepostDoubt::CallsItselfARamp)
        } else {
            None
        }
    }
}

/// How far, in miles, a milepost in a station's name may be from the station's own.
/// The two differ by up to 0.8 on the stations of December 2026
/// (and by 100 on one, a typing slip).
const ODOT_NAME_MILEPOST_TOLERANCE: f64 = 1.0;

/// Whether an ODOT station name holds a ramp meter's item code after one of `opening`
/// (`(` or `[`, say): the region's digits, `R`, and a digit
/// (`(2R342)`, `(5R002)`, `(2R306_2)`, `[2R301]`).
fn names_ramp_meter(name: &str, opening: &[char]) -> bool {
    name.match_indices(opening).any(|(at, open)| {
        let code = name.get(at + open.len()..).unwrap_or_default().as_bytes();
        let region = code.iter().take_while(|b| b.is_ascii_digit()).count();
        region > 0
            && code.get(region) == Some(&b'R')
            && code.get(region + 1).is_some_and(u8::is_ascii_digit)
    })
}

/// Whether an ODOT station name has the word `Ramp`, not inside a longer word
/// (`Powell Ramp (2DS153)`, but not `Rampart`, `Tramp`, or `off-ramp`).
fn calls_itself_a_ramp(name: &str) -> bool {
    name.match_indices("Ramp").any(|(at, word)| {
        let before = name.get(..at).and_then(|before| before.chars().next_back());
        let after = name
            .get(at + word.len()..)
            .and_then(|after| after.chars().next());
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// The first milepost an ODOT station name states: `MP`, not inside a word,
/// an optional space, and a number (`MP2.68`, `MP 2.33`, `MP25`).
fn name_milepost(name: &str) -> Option<f64> {
    name.match_indices("MP").find_map(|(at, _)| {
        let inside_word = name
            .get(..at)
            .and_then(|before| before.chars().next_back())
            .is_some_and(char::is_alphanumeric);
        if inside_word {
            return None;
        }
        let rest = name.get(at + 2..)?;
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        let length = rest
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'.')
            .count();
        rest.get(..length)?.parse::<f64>().ok()
    })
}

/// The carriageway an ODOT station name places it on after `@`, if it names one:
/// a direction (`NB`, `SB`, `EB`, or `WB`) and a route (`I-205`, `US26`, `OR35`, `OR 217`).
fn name_carriageway(name: &str) -> Option<(Direction, OdotRoute)> {
    let (_, place) = name.split_once('@')?;
    let mut words = place.split_whitespace();
    let direction = match words.next()? {
        "NB" => Direction::Northbound,
        "SB" => Direction::Southbound,
        "EB" => Direction::Eastbound,
        "WB" => Direction::Westbound,
        _ => return None,
    };
    let first = words.next()?;
    // `OR 217` and `US 26` are written with a space as often as without.
    let route = match (first, words.next()) {
        ("I" | "US" | "OR", Some(number)) => OdotRoute::parse(&format!("{first}{number}")),
        _ => OdotRoute::parse(first),
    };
    route.ok().map(|route| (direction, route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsdot_designations() {
        let road = |d| Wsdot.road(d).map(|spec| spec.route_numbers);
        assert_eq!(road("005"), Ok(vec!["I 5".to_owned()]));
        assert_eq!(road("002"), Ok(vec!["US 2".to_owned()]));
        assert_eq!(
            road("520"),
            Ok(vec!["SR 520".to_owned(), "WA 520".to_owned()])
        );
        assert_eq!(
            road("020"),
            Ok(vec!["SR 20".to_owned(), "WA 20".to_owned()])
        );
        assert_eq!(road("395SPNSC"), Ok(vec!["US 395 Future".to_owned()]));
        assert_eq!(road("005RL005EXP"), Err(UnknownRoad::SpecialLanes));
        assert_eq!(road("005XX"), Err(UnknownRoad::Designation));
        assert_eq!(road("I-5"), Err(UnknownRoad::Designation));
        assert_eq!(road("5"), Err(UnknownRoad::Designation));
        assert_eq!(road("é05"), Err(UnknownRoad::Designation));
    }

    #[test]
    fn wsdot_mileposts_rise_north_and_east_except_on_sr_16() {
        assert_eq!(
            Wsdot.mileposts_rise("005", Direction::Northbound),
            Some(true)
        );
        assert_eq!(
            Wsdot.mileposts_rise("005", Direction::Southbound),
            Some(false)
        );
        assert_eq!(
            Wsdot.mileposts_rise("090", Direction::Eastbound),
            Some(true)
        );
        assert_eq!(
            Wsdot.mileposts_rise("090", Direction::Westbound),
            Some(false)
        );
        assert_eq!(
            Wsdot.mileposts_rise("016", Direction::Eastbound),
            Some(false)
        );
        assert_eq!(
            Wsdot.mileposts_rise("016", Direction::Westbound),
            Some(true)
        );
        assert_eq!(Wsdot.mileposts_rise("005", Direction::Both), None);
        assert_eq!(Wsdot.mileposts_rise("005", Direction::Unknown), None);
    }

    #[test]
    fn providers_without_knowledge_have_none() {
        assert!(knowledge_for("wsdot").is_some());
        assert!(knowledge_for("odot").is_some());
        assert!(knowledge_for("elsewhere").is_none());
    }

    #[test]
    fn odot_designations_in_both_spellings() {
        let road = |d| Odot.road(d).map(|spec| spec.route_numbers);
        let one = |number: &str| Ok(vec![number.to_owned()]);
        // Detector stations' highway names.
        assert_eq!(road("I-5"), one("I 5"));
        assert_eq!(road("I-205"), one("I 205"));
        assert_eq!(road("OR-217"), one("OR 217"));
        assert_eq!(road("US26"), one("US 26"));
        assert_eq!(road("R3 I-5"), one("I 5"));
        assert_eq!(road("R4 US97"), one("US 97"));
        assert_eq!(road("R3 OR62"), one("OR 62"));
        assert_eq!(road("Mt. Hood"), one("US 26"));
        assert_eq!(road("R2 Beltline Hwy"), one("OR 569"));
        // Incidents' route IDs.
        assert_eq!(road("I5"), one("I 5"));
        assert_eq!(road("I84"), one("I 84"));
        assert_eq!(road("OR229"), one("OR 229"));
        assert_eq!(road("OR99W"), one("OR 99W"));
        assert_eq!(road("OR99E"), one("OR 99E"));
        assert_eq!(road("US101"), one("US 101"));
        // Not covered.
        for designation in [
            "DS",
            "Construction",
            "R2 Delta Hwy",
            "R2 Staleys",
            "R4 Century",
            "US30BY",
            "OR126B",
            "OR99EB",
            "OR18B",
            "OR62E",
            "OR",
            "I-",
            "I-05",
            "I-5000",
            "R6 I-5",
            "R3",
            "i-5",
            "SR 520",
            "005",
            "",
            "é5",
        ] {
            assert_eq!(
                road(designation),
                Err(UnknownRoad::Designation),
                "{designation}"
            );
        }
    }

    #[test]
    fn odot_mileposts_rise_by_route_on_its_axis_only() {
        let rise = |d, direction| Odot.mileposts_rise(d, direction);
        assert_eq!(rise("I-5", Direction::Northbound), Some(true));
        assert_eq!(rise("I5", Direction::Southbound), Some(false));
        assert_eq!(rise("R3 I-5", Direction::Northbound), Some(true));
        assert_eq!(rise("I-84", Direction::Eastbound), Some(true));
        assert_eq!(rise("R5 I-84", Direction::Westbound), Some(false));
        assert_eq!(rise("I-205", Direction::Northbound), Some(true));
        assert_eq!(rise("I-405", Direction::Southbound), Some(false));
        assert_eq!(rise("US26", Direction::Eastbound), Some(true));
        assert_eq!(rise("Mt. Hood", Direction::Westbound), Some(false));
        // OR 217 and US 97 rise southbound.
        assert_eq!(rise("OR-217", Direction::Southbound), Some(true));
        assert_eq!(rise("OR-217", Direction::Northbound), Some(false));
        assert_eq!(rise("R4 US97", Direction::Northbound), Some(false));
        assert_eq!(rise("R2 Beltline Hwy", Direction::Eastbound), Some(true));
        // The other axis: US 26 on the Warm Springs Highway, in ODOT's words.
        assert_eq!(rise("US26", Direction::Southbound), None);
        assert_eq!(rise("I-5", Direction::Eastbound), None);
        // Routes whose highways aren't known to agree, and undirected or unknown roads.
        assert_eq!(rise("US101", Direction::Southbound), None);
        assert_eq!(rise("US30", Direction::Westbound), None);
        assert_eq!(rise("OR99W", Direction::Northbound), None);
        assert_eq!(rise("I-5", Direction::Both), None);
        assert_eq!(rise("I-5", Direction::Unknown), None);
        assert_eq!(rise("DS", Direction::Northbound), None);
    }

    #[test]
    fn odot_counts_mainline_stations_only() {
        assert!(Odot.measures_general_lanes(Some("Halsey (2DS004)"), Some("MAINLINE")));
        assert!(!Odot.measures_general_lanes(Some("Going HOV (2R002)"), Some("HOV")));
        assert!(!Odot.measures_general_lanes(Some("Kruse (2R310)"), Some("COLLECT/DIST")));
        assert!(!Odot.measures_general_lanes(Some("Halsey (2DS004)"), None));
        assert!(!Odot.measures_general_lanes(None, Some("mainline")));
    }

    fn odot_station(name: &str, road: &str, direction: Direction, milepost: f64) -> PointReading {
        PointReading {
            id: "1".to_owned(),
            name: Some(name.to_owned()),
            station_class: Some("MAINLINE".to_owned()),
            location: valinor_live_traffic::RoadLocation {
                road: Some(road.to_owned()),
                direction,
                milepost: Some(milepost),
                lat: Some(45.0),
                lon: Some(-122.0),
                description: Some(name.to_owned()),
            },
            observed_at: None,
            level: None,
            speed_kph: None,
        }
    }

    #[test]
    fn odot_doubts_ramp_meters_contradicting_mileposts_and_other_carriageways() {
        let doubt = |name, road, direction, milepost| {
            Odot.doubt(&odot_station(name, road, direction, milepost))
        };
        let north = Direction::Northbound;
        let east = Direction::Eastbound;
        // Data stations, as they should be.
        assert_eq!(
            doubt("Elm (9DS004) @ NB I-5 MP21.68", "I-5", north, 21.68),
            None
        );
        assert_eq!(
            doubt("Elm (9DS004) @ NB OR 217 MP0.25", "OR-217", north, 0.25),
            None
        );
        assert_eq!(
            doubt("Elm (9DS188) to NB OR217 MP3.0", "OR-217", north, 3.0),
            None
        );
        // A name's milepost within the tolerance of the station's (often the cross street's).
        assert_eq!(
            doubt("Elm (9DS014) @ NB I-5 MP0.58", "I-5", north, 1.21),
            None
        );
        assert_eq!(
            doubt("Elm (9DS022) Oak Rd MP 2.33", "I-5", north, 2.33),
            None
        );
        // A ramp meter named in brackets is a data station's neighbor, not its code.
        assert_eq!(
            doubt("Elm (9DS171) to I-5 NB [9R035]", "I-5", north, 10.45),
            None
        );
        // A route after `@` with no direction is a junction.
        assert_eq!(
            doubt("NB I-5 (9DS011) @ I-405 MP303.47", "I-5", north, 303.47),
            None
        );
        // A direction on the other axis contradicts nothing.
        assert_eq!(
            doubt("Elm (9DS117) @ SB US26 MP55.99", "Mt. Hood", east, 55.99),
            None
        );
        // `MP` inside a word, or without a number, isn't a milepost.
        assert_eq!(doubt("Camp Loop (9DS087) MPH", "I-5", north, 52.47), None);
        assert_eq!(doubt("CAMP9 (9DS087)", "I-5", north, 52.47), None);
        // No name: nothing to doubt.
        let mut nameless = odot_station("", "I-5", north, 1.0);
        nameless.name = None;
        assert_eq!(Odot.doubt(&nameless), None);

        // Ramp meters, by their own code in parentheses.
        for name in [
            "Elm (9R338) to NB I-5 MP3.85",
            "Elm (9R306_2) on NB I-5 MP3.85",
            "Elm Hwy (5R002) @ NB I-5 MP 3.85",
            "Elm (10R4) to NB I-5",
        ] {
            assert_eq!(
                doubt(name, "I-5", north, 3.85),
                Some(StationDoubt::AtRampMeter),
                "{name}"
            );
        }
        // A milepost slip in the station's fields.
        assert_eq!(
            doubt(
                "Elm (9DS200) to SB I-5 MP306.6 [9R021]",
                "I-5",
                Direction::Southbound,
                206.6
            ),
            Some(StationDoubt::MilepostContradictsName)
        );
        assert_eq!(
            doubt("Elm (9DS200) MP 306.6", "I-5", north, 305.5),
            Some(StationDoubt::MilepostContradictsName)
        );
        // Another route's carriageway, and the opposite carriageway.
        assert_eq!(
            doubt("US26 (9DS092) @ EB OR35 MP57.52", "Mt. Hood", east, 57.52),
            Some(StationDoubt::NameContradictsRoad)
        );
        assert_eq!(
            doubt(
                "Elm (9DS008) @ SB I-405 MP1.77",
                "I-5",
                Direction::Southbound,
                1.77
            ),
            Some(StationDoubt::NameContradictsRoad)
        );
        assert_eq!(
            doubt(
                "Elm (9DS010) @ WB OR569 MP 10.05",
                "R2 Beltline Hwy",
                east,
                10.05
            ),
            Some(StationDoubt::NameContradictsRoad)
        );
        assert_eq!(
            doubt("Elm (9DS010) @ SB I-5 MP 10.05", "I-5", north, 10.05),
            Some(StationDoubt::NameContradictsRoad)
        );
    }

    #[test]
    fn odot_doubts_placing_by_milepost_a_station_naming_a_ramp_meter_in_brackets() {
        let station = |name| odot_station(name, "I-5", Direction::Northbound, 299.48);
        for name in [
            "Elm (9DS199) @ NB I-5 MP299.48 [9R301]",
            "Elm (9DS010) @ NB I-5 [9R001] MP299.48",
            "Elm (9DS171) to I-5 NB [9R035]",
            "Elm (9DS200) to NB I-5 MP299.5 [9R021_2]",
            "Elm [10R4]",
        ] {
            // Matched by its coordinates as any other station.
            assert_eq!(Odot.doubt(&station(name)), None, "{name}");
            assert_eq!(
                Odot.milepost_doubt(&station(name)),
                Some(MilepostDoubt::NamesRampMeter),
                "{name}"
            );
        }
        // Brackets that hold no meter's code: a data station's, a word, or nothing.
        for name in [
            "Elm (9DS199) @ NB I-5 MP299.48 [9DS301]",
            "Elm (9DS199) @ NB I-5 MP299.48 [R301]",
            "Elm (9DS199) @ NB I-5 MP299.48 [9R]",
            "Elm (9DS199) @ NB I-5 MP299.48 [old]",
            "Elm (9DS199) @ NB I-5 MP299.48 []",
            "Elm (9DS199) @ NB I-5 MP299.48 [",
            "Elm (9DS199) @ NB I-5 MP299.48",
        ] {
            assert_eq!(Odot.milepost_doubt(&station(name)), None, "{name}");
        }
    }

    #[test]
    fn odot_doubts_placing_by_milepost_a_station_whose_name_calls_it_a_ramp() {
        let station = |name| odot_station(name, "I-205", Direction::Northbound, 19.54);
        for name in [
            "Powell Ramp (9DS153) @ NB I-205 MP19.54",
            "Run Away Truck Ramp (9DS114) @ NB I-205 MP19.54",
            "Ramp (9DS153)",
            "Elm/Ramp-B (9DS153)",
            "Elm Ramp",
        ] {
            // Matched by its coordinates as any other station.
            assert_eq!(Odot.doubt(&station(name)), None, "{name}");
            assert_eq!(
                Odot.milepost_doubt(&station(name)),
                Some(MilepostDoubt::CallsItselfARamp),
                "{name}"
            );
        }
        // Not the whole word, or not in that case.
        for name in [
            "Rampart (9DS153) @ NB I-205 MP19.54",
            "Tramp (9DS153) @ NB I-205 MP19.54",
            "Ramps2 (9DS153) @ NB I-205 MP19.54",
            "Elm off-ramp (9DS153) @ NB I-205 MP19.54",
            "Elm RAMP (9DS153) @ NB I-205 MP19.54",
        ] {
            assert_eq!(Odot.milepost_doubt(&station(name)), None, "{name}");
        }
        // A meter's code in brackets is the first reason.
        assert_eq!(
            Odot.milepost_doubt(&station("Powell Ramp (9DS153) @ NB I-205 [9R367]")),
            Some(MilepostDoubt::NamesRampMeter)
        );
    }

    #[test]
    fn wsdot_doubts_placing_nothing_by_milepost() {
        let station = odot_station(
            "Elm Ramp (9DS153) [9R367]",
            "005",
            Direction::Northbound,
            1.0,
        );
        assert_eq!(Wsdot.milepost_doubt(&station), None);
    }
}
