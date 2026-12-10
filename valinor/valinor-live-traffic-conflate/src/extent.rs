//! Which stretch of its chain's matched path each station governs.
//!
//! Each station governs the path from halfway to the station before it to halfway to the
//! station after it, capped at a reach each way, so that long gaps stay unknown.
//! Where the gap to a neighbor is longer than twice the reach but no longer than a second cap,
//! the middle of the gap is claimed as well, each half for its own station,
//! on the condition that the two stations agree when speeds are written
//! (see [`crate::speeds`]): two stations that say the same thing a few kilometers apart
//! are taken to describe the road between them.
//!
//! A station is joined to a neighbor only by an unbroken matched path whose length agrees
//! with their mileposts. Where it isn't, the station governs no farther that way than the
//! end of the edge it is on. A station joined to no neighbor at all is dropped:
//! nothing confirms that it is on the right carriageway.
//!
//! This module is plain arithmetic on distances along a path, with no graph access.

use crate::chain::DropReason;
use crate::settings::MatchSettings;

/// An edge of a chain's matched path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathEdge {
    /// The edge's graph ID.
    pub edge: u64,
    pub length_m: f64,
    /// Where the edge starts, as a distance along the path, in meters
    /// (before the path's start for the first edge, which the path enters partway).
    pub start_m: f64,
    /// Which unbroken piece of the path the edge is on.
    pub piece: usize,
    /// Whether stations may set this edge's speed: it is a general carriageway of the
    /// chain's road.
    pub claimable: bool,
}

/// A station placed on its chain's path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedStation {
    /// The station's index in the static match.
    pub station: u32,
    /// The index in the path of the edge the station is on.
    pub path_index: usize,
    /// The station's distance along the path, in meters.
    pub along_m: f64,
    /// The station's milepost, in meters.
    pub milepost_m: f64,
}

/// A stretch of an edge that a station governs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Claim {
    pub edge: u64,
    /// The stretch, in meters from the edge's start.
    pub from_m: f64,
    pub to_m: f64,
    pub station: u32,
    /// The neighbor the station must agree with for this claim to count, if any.
    pub partner: Option<u32>,
}

/// The gap between two consecutive placed stations of a chain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gap {
    pub from: u32,
    pub to: u32,
    /// The length of the matched path between the two, in meters
    /// (`None` where the path is broken between them, or runs backwards).
    pub path_m: Option<f64>,
    /// The distance their mileposts imply, in meters.
    pub milepost_m: f64,
    /// Whether the two are joined: the path is unbroken and its length agrees with the
    /// mileposts.
    pub joined: bool,
}

/// What a chain's stations govern.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChainExtents {
    pub claims: Vec<Claim>,
    pub gaps: Vec<Gap>,
    pub dropped: Vec<(u32, DropReason)>,
}

/// Whether a matched gap's length agrees with its mileposts.
pub(crate) fn lengths_agree(path_m: f64, milepost_m: f64, settings: &MatchSettings) -> bool {
    let difference = (path_m - milepost_m).abs();
    difference <= settings.gap_length_tolerance_m
        || difference <= settings.gap_length_tolerance_fraction * milepost_m
}

/// Works out what each placed station of a chain governs.
///
/// `stations` are in order of travel, and `path` in path order.
pub fn chain_extents(
    path: &[PathEdge],
    stations: &[PlacedStation],
    settings: &MatchSettings,
) -> ChainExtents {
    let mut extents = ChainExtents::default();
    let piece_of = |station: &PlacedStation| path.get(station.path_index).map(|edge| edge.piece);

    let mut joined = Vec::with_capacity(stations.len().saturating_sub(1));
    for pair in stations.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let milepost_m = (b.milepost_m - a.milepost_m).abs();
        let path_m = (piece_of(a).is_some() && piece_of(a) == piece_of(b))
            .then_some(b.along_m - a.along_m)
            .filter(|&length| length > 0.0);
        let is_joined = path_m.is_some_and(|length| lengths_agree(length, milepost_m, settings));
        joined.push(is_joined);
        extents.gaps.push(Gap {
            from: a.station,
            to: b.station,
            path_m,
            milepost_m,
            joined: is_joined,
        });
    }

    for (i, station) in stations.iter().enumerate() {
        let before = i
            .checked_sub(1)
            .filter(|&j| joined[j])
            .map(|j| &stations[j]);
        let after = joined
            .get(i)
            .copied()
            .unwrap_or(false)
            .then(|| &stations[i + 1]);
        if before.is_none() && after.is_none() {
            extents
                .dropped
                .push((station.station, DropReason::Isolated));
            continue;
        }
        let Some(own_edge) = path.get(station.path_index) else {
            extents
                .dropped
                .push((station.station, DropReason::NotCovered));
            continue;
        };
        for (neighbor, sign) in [(before, -1.0), (after, 1.0)] {
            // Distances from the station, away from it, on this side.
            let (sure, conditional) = if let Some(neighbor) = neighbor {
                let gap = (neighbor.along_m - station.along_m).abs();
                let half = gap / 2.0;
                let sure = half.min(settings.reach_m);
                let fill = (gap <= settings.agreeing_gap_max_m && half > sure)
                    .then_some((half, neighbor.station));
                (sure, fill)
            } else {
                // No neighbor this way: no farther than the end of the station's own edge.
                let edge_end = if sign < 0.0 {
                    station.along_m - own_edge.start_m
                } else {
                    own_edge.start_m + own_edge.length_m - station.along_m
                };
                (edge_end.clamp(0.0, settings.reach_m), None)
            };
            let mut stretches = vec![(0.0, sure, None)];
            if let Some((half, partner)) = conditional {
                stretches.push((sure, half, Some(partner)));
            }
            for (near, far, partner) in stretches {
                let (lo, hi) = if sign < 0.0 {
                    (station.along_m - far, station.along_m - near)
                } else {
                    (station.along_m + near, station.along_m + far)
                };
                claim_stretch(
                    path,
                    own_edge.piece,
                    lo,
                    hi,
                    station.station,
                    partner,
                    &mut extents.claims,
                );
            }
        }
    }
    extents
}

/// Claims the part of each claimable edge of a piece that lies within `lo..hi` along the path.
fn claim_stretch(
    path: &[PathEdge],
    piece: usize,
    lo: f64,
    hi: f64,
    station: u32,
    partner: Option<u32>,
    claims: &mut Vec<Claim>,
) {
    for edge in path {
        if edge.piece != piece || !edge.claimable {
            continue;
        }
        let from_m = (lo - edge.start_m).max(0.0);
        let to_m = (hi - edge.start_m).min(edge.length_m);
        if to_m > from_m {
            claims.push(Claim {
                edge: edge.edge,
                from_m,
                to_m,
                station,
                partner,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path of consecutive edges of the given lengths, all on one piece.
    fn path(lengths: &[f64]) -> Vec<PathEdge> {
        let mut start_m = 0.0;
        lengths
            .iter()
            .zip(0u64..)
            .map(|(&length_m, edge)| {
                let path_edge = PathEdge {
                    edge,
                    length_m,
                    start_m,
                    piece: 0,
                    claimable: true,
                };
                start_m += length_m;
                path_edge
            })
            .collect()
    }

    /// A station at a distance along the path, with a milepost that agrees with it.
    fn station(path: &[PathEdge], station: u32, along_m: f64) -> PlacedStation {
        let path_index = path
            .iter()
            .rposition(|edge| edge.start_m < along_m)
            .unwrap_or(0);
        PlacedStation {
            station,
            path_index,
            along_m,
            milepost_m: along_m,
        }
    }

    fn settings() -> MatchSettings {
        MatchSettings::default()
    }

    fn claim(edge: u64, from_m: f64, to_m: f64, station: u32, partner: Option<u32>) -> Claim {
        Claim {
            edge,
            from_m,
            to_m,
            station,
            partner,
        }
    }

    #[test]
    fn close_stations_split_the_gap_at_its_midpoint() {
        // Edges of 1 km; stations at 500 m and 2500 m: the midpoint is at 1500 m.
        let path = path(&[1000.0, 1000.0, 1000.0]);
        let stations = [station(&path, 0, 500.0), station(&path, 1, 2500.0)];
        let extents = chain_extents(&path, &stations, &settings());
        assert!(extents.dropped.is_empty());
        assert_eq!(
            extents.claims,
            [
                // Station 0: back to the start of its own edge, forward to the midpoint.
                claim(0, 0.0, 500.0, 0, None),
                claim(0, 500.0, 1000.0, 0, None),
                claim(1, 0.0, 500.0, 0, None),
                // Station 1: back to the midpoint, forward to the end of its own edge.
                claim(1, 500.0, 1000.0, 1, None),
                claim(2, 0.0, 500.0, 1, None),
                claim(2, 500.0, 1000.0, 1, None),
            ]
        );
        assert_eq!(extents.gaps.len(), 1);
        assert_eq!(extents.gaps[0].path_m, Some(2000.0));
        assert!(extents.gaps[0].joined);
    }

    #[test]
    fn the_reach_caps_a_long_gap_and_agreement_may_fill_the_middle() {
        // One 8 km edge between stations at its ends (on short edges of their own).
        let path = path(&[100.0, 8000.0, 100.0]);
        let stations = [station(&path, 0, 100.0), station(&path, 1, 8100.0)];
        let extents = chain_extents(&path, &stations, &settings());
        assert_eq!(
            extents.claims,
            [
                claim(0, 0.0, 100.0, 0, None),
                // 1.5 km for sure, then to the midpoint (4 km) if the two agree.
                claim(1, 0.0, 1500.0, 0, None),
                claim(1, 1500.0, 4000.0, 0, Some(1)),
                claim(1, 6500.0, 8000.0, 1, None),
                claim(1, 4000.0, 6500.0, 1, Some(0)),
            ]
        );
    }

    #[test]
    fn a_gap_beyond_the_agreeing_cap_is_never_filled() {
        let path = path(&[100.0, 10_500.0, 100.0]);
        let stations = [station(&path, 0, 100.0), station(&path, 1, 10_600.0)];
        let extents = chain_extents(&path, &stations, &settings());
        assert!(extents.claims.iter().all(|claim| claim.partner.is_none()));
        assert_eq!(
            extents.claims[1..3],
            [
                claim(1, 0.0, 1500.0, 0, None),
                claim(1, 9000.0, 10_500.0, 1, None)
            ]
        );
        // A gap of exactly the cap is filled.
        let path = self::path(&[100.0, 10_000.0, 100.0]);
        let stations = [station(&path, 0, 100.0), station(&path, 1, 10_100.0)];
        let extents = chain_extents(&path, &stations, &settings());
        assert_eq!(
            extents
                .claims
                .iter()
                .filter(|claim| claim.partner.is_some())
                .count(),
            2
        );
    }

    #[test]
    fn a_broken_path_joins_nothing() {
        // Three stations; the path breaks between the second and the third.
        let mut path = path(&[1000.0, 1000.0, 5000.0, 1000.0]);
        path[3].piece = 1;
        let stations = [
            station(&path, 0, 500.0),
            station(&path, 1, 1500.0),
            station(&path, 2, 7500.0),
        ];
        let extents = chain_extents(&path, &stations, &settings());
        assert_eq!(extents.dropped, [(2, DropReason::Isolated)]);
        assert_eq!(extents.gaps[1].path_m, None);
        assert!(!extents.gaps[1].joined);
        // The second station goes no farther forward than the end of its own edge,
        // and nothing is conditional on the third.
        assert_eq!(
            extents.claims,
            [
                claim(0, 0.0, 500.0, 0, None),
                claim(0, 500.0, 1000.0, 0, None),
                claim(1, 0.0, 500.0, 1, None),
                claim(1, 500.0, 1000.0, 1, None),
            ]
        );
    }

    #[test]
    fn a_gap_whose_length_contradicts_its_mileposts_joins_nothing() {
        let path = path(&[1000.0, 6000.0, 1000.0]);
        let mut stations = [station(&path, 0, 500.0), station(&path, 1, 7500.0)];
        // The mileposts say 2 km; the path is 7 km.
        stations[1].milepost_m = 2500.0;
        let extents = chain_extents(&path, &stations, &settings());
        assert!(extents.claims.is_empty());
        assert_eq!(
            extents.dropped,
            [(0, DropReason::Isolated), (1, DropReason::Isolated)]
        );
        // Within the tolerance (400 m, or a quarter of the milepost distance), it joins.
        stations[1].milepost_m = 500.0 + 7000.0 / 1.2;
        let extents = chain_extents(&path, &stations, &settings());
        assert!(extents.dropped.is_empty());
    }

    #[test]
    fn stations_out_of_order_along_the_path_join_nothing() {
        let path = path(&[1000.0, 1000.0]);
        let stations = [station(&path, 0, 1500.0), station(&path, 1, 500.0)];
        let extents = chain_extents(&path, &stations, &settings());
        assert!(extents.claims.is_empty());
        assert_eq!(extents.dropped.len(), 2);
    }

    #[test]
    fn edges_off_the_road_are_never_claimed() {
        let mut path = path(&[1000.0, 1000.0, 1000.0]);
        path[1].claimable = false;
        let stations = [station(&path, 0, 500.0), station(&path, 1, 2500.0)];
        let extents = chain_extents(&path, &stations, &settings());
        assert!(extents.claims.iter().all(|claim| claim.edge != 1));
        assert_eq!(extents.claims.len(), 4);
    }

    #[test]
    fn an_end_station_stops_at_the_end_of_its_edge_or_its_reach() {
        // The last station is 2 km from the end of a long edge: capped at the reach.
        let path = path(&[1000.0, 4000.0]);
        let stations = [station(&path, 0, 500.0), station(&path, 1, 3000.0)];
        let extents = chain_extents(&path, &stations, &settings());
        assert_eq!(
            extents.claims.last(),
            Some(&claim(1, 2000.0, 3500.0, 1, None))
        );
    }
}
