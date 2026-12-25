//! Access and egress stop tables, and the route filter: the per-profile inputs to a search.

use crate::error::BuildError;
use crate::ids::{Seconds, StopId};
use crate::timetable::{
    INFINITY, RULE_DROP_OFF, RULE_PICKUP, RULE_WHEELCHAIR_SHIFT, RouteAttributes, StopRules,
};
use crate::zeroed::ZeroedArray;

/// Time-independent costs between one end of a journey and every reachable stop.
///
/// A table is computed once per profile and shared by its forward and backward searches.
/// Access is seconds from the origin to each stop; egress is seconds from each stop to the target.
///
/// A table must cover every stop riders could use:
/// the search does not walk between the access table and the first boarding,
/// or between the last alighting and the egress table.
///
/// # Performance
///
/// The costs are by stop, over every stop of the snapshot, but in a [`ZeroedArray`]: a table
/// holds memory only for the pages of the stops it reaches, and making one fills nothing.
/// [`Self::reset`] empties a table for another query by clearing only the stops it reached.
#[derive(Debug)]
pub struct StopTable {
    /// By stop: the cost, XOR [`INFINITY`], so that a cell never written (zero) reads as
    /// [`INFINITY`], unreachable. Read through [`Costs`].
    costs: ZeroedArray<i32>,
    /// The reachable stops, each once. Their costs live in `costs`,
    /// so relaxing a stop's cost repeatedly takes constant time each.
    reachable: Vec<StopId>,
}

/// A table's costs by stop, as the route scan reads them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Costs<'a>(&'a [i32]);

impl Costs<'_> {
    /// The cost at a stop's index; unreachable stops are [`INFINITY`], above every real cost.
    ///
    /// # Panics
    ///
    /// If the index is past the table's stops.
    #[inline]
    pub(crate) fn at(self, index: usize) -> i32 {
        self.0[index] ^ INFINITY
    }

    /// As [`Self::at`], but [`INFINITY`] past the table's stops.
    #[inline]
    pub(crate) fn at_or_infinity(self, index: usize) -> i32 {
        self.0.get(index).map_or(INFINITY, |&cost| cost ^ INFINITY)
    }
}

impl StopTable {
    /// An empty table for a snapshot of `stop_count` stops.
    ///
    /// Use the snapshot's [`crate::Snapshot::stop_count`], which counts overlay stops.
    ///
    /// # Panics
    ///
    /// If the system refuses to map the address range (address space, not memory).
    pub fn new(stop_count: usize) -> Self {
        let mut table = Self {
            costs: ZeroedArray::new(),
            reachable: Vec::new(),
        };
        table.costs.resize(stop_count);
        table
    }

    /// Empties the table and makes it a table of `stop_count` stops, as [`Self::new`] would,
    /// writing only the cells of the stops it reached.
    ///
    /// Those cells are cleared at the table's old length, before it is resized, so a table of
    /// more stops (a spare from a snapshot with an overlay's new stops) resets for fewer.
    ///
    /// # Panics
    ///
    /// As [`Self::new`], if the table grows past what it has mapped.
    pub fn reset(&mut self, stop_count: usize) {
        for &stop in &self.reachable {
            *self.costs.get_mut(stop.index()) = 0;
        }
        self.reachable.clear();
        self.costs.resize(stop_count);
    }

    /// Empties the table, and gives its memory back: its pages to the system, and its list of
    /// reachable stops. It keeps its stop count.
    pub fn release(&mut self) {
        self.costs.release();
        self.reachable = Vec::new();
    }

    /// Bytes of memory the table holds: the pages of costs written since it was mapped or
    /// released, and the list of reachable stops.
    pub fn resident_bytes(&self) -> usize {
        self.costs.resident_bytes() + self.reachable.capacity() * size_of::<StopId>()
    }

    /// Sets a stop's cost, keeping the smaller if it is set twice.
    ///
    /// # Errors
    ///
    /// If the stop isn't in this table.
    pub fn set(&mut self, stop: StopId, cost: Seconds) -> Result<(), BuildError> {
        let index = stop.index();
        if index >= self.costs.len() {
            return Err(BuildError::UnknownStopId(stop));
        }
        let slot = self.costs.get_mut(index);
        let old = *slot ^ INFINITY;
        if old == INFINITY {
            self.reachable.push(stop);
        }
        *slot = old.min(cost.as_i32()) ^ INFINITY;
        Ok(())
    }

    /// Whether no stop is reachable.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.reachable.is_empty()
    }

    /// How many stops the table has room for.
    #[inline]
    pub fn stop_count(&self) -> usize {
        self.costs.len()
    }

    /// The cost at each stop; unreachable stops are above every real cost.
    #[inline]
    pub(crate) fn costs(&self) -> Costs<'_> {
        Costs(&self.costs)
    }

    /// The reachable stops and their costs.
    #[inline]
    pub(crate) fn entries(&self) -> impl Iterator<Item = (StopId, i32)> + '_ {
        let costs = self.costs();
        self.reachable
            .iter()
            .map(move |&stop| (stop, costs.at(stop.index())))
    }

    /// The reachable stops and their costs, in the order they were first reached.
    pub fn reachable(&self) -> impl Iterator<Item = (StopId, Seconds)> + '_ {
        self.entries().filter_map(|(stop, cost)| {
            Seconds::try_new(cost.cast_unsigned())
                .ok()
                .map(|cost| (stop, cost))
        })
    }

    /// The cost at a stop, if it is reachable.
    pub fn cost(&self, stop: StopId) -> Option<Seconds> {
        let cost = self.costs().at_or_infinity(stop.index());
        if cost == INFINITY {
            return None;
        }
        Seconds::try_new(cost.cast_unsigned()).ok()
    }
}

impl Clone for StopTable {
    /// A table of the same stops and costs, which holds only the pages its reachable stops are on.
    fn clone(&self) -> Self {
        let mut table = Self::new(self.stop_count());
        for &stop in &self.reachable {
            *table.costs.get_mut(stop.index()) = self.costs[stop.index()];
        }
        table.reachable.clone_from(&self.reachable);
        table
    }
}

/// Which routes a query may ride, and which stops a rider may use.
///
/// Wheelchair exclusions are decided when a lane is laid out, by the bits of its rule bytes;
/// a query only picks which bits to read, so a non-wheelchair query pays nothing for this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RouteFilter {
    required: RouteAttributes,
    alternative: Option<RouteAttributes>,
    wheelchair: bool,
}

impl RouteFilter {
    /// Every route.
    pub const ALL: Self = Self {
        required: RouteAttributes::NONE,
        alternative: None,
        wheelchair: false,
    };

    /// A rider in a wheelchair: routes not marked inaccessible, and stops not marked inaccessible.
    pub const WHEELCHAIR: Self = Self {
        required: RouteAttributes::WHEELCHAIR_ACCESSIBLE,
        alternative: None,
        wheelchair: true,
    };

    /// Trips allowing bikes, plus buses whose agency publishes no bus bike rules.
    pub const CYCLING_WITH_UNKNOWN_BUS_POLICY: Self = Self {
        required: RouteAttributes::BIKES_ALLOWED,
        alternative: Some(RouteAttributes::BIKES_ASSUMED),
        ..Self::ALL
    };

    /// Trips that allow bikes or have no published policy, for clients
    /// that warn the rider on every kind of transit.
    pub const CYCLING_WITH_UNKNOWN_POLICY: Self = Self {
        required: RouteAttributes::BIKES_ALLOWED,
        alternative: Some(RouteAttributes::BIKES_UNKNOWN),
        ..Self::ALL
    };

    /// Routes that have every one of `required`.
    pub const fn requiring(required: RouteAttributes) -> Self {
        Self {
            required,
            ..Self::ALL
        }
    }

    /// Whether a route with these attributes may be ridden.
    #[inline]
    pub fn allows(self, attributes: RouteAttributes) -> bool {
        attributes.contains(self.required)
            || self
                .alternative
                .is_some_and(|other| attributes.contains(other))
    }

    /// The rules a lane's rule byte gives a rider of this query: its wheelchair copy for a
    /// wheelchair query, which a lane clears where a stop or trip is marked inaccessible.
    #[inline]
    pub(crate) fn stop_rules(self, bits: u8) -> StopRules {
        let shift = if self.wheelchair {
            RULE_WHEELCHAIR_SHIFT
        } else {
            0
        };
        StopRules::decode(bits >> shift)
    }

    /// Whether this query uses the wheelchair rule bits.
    #[cfg(test)]
    pub(crate) fn is_wheelchair(self) -> bool {
        self.wheelchair
    }

    /// `(can_alight, can_board)` masks of a lane's rule bytes, in a search's direction.
    #[inline]
    pub(crate) fn rule_masks<const BACK: bool>(self) -> (u8, u8) {
        let shift = if self.wheelchair {
            RULE_WHEELCHAIR_SHIFT
        } else {
            0
        };
        let (alight, board) = if BACK {
            (RULE_PICKUP, RULE_DROP_OFF)
        } else {
            (RULE_DROP_OFF, RULE_PICKUP)
        };
        (alight << shift, board << shift)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(s: u32) -> Seconds {
        Seconds::try_new(s).expect("in range")
    }

    #[test]
    fn smaller_cost_wins_and_entries_stay_unique() {
        let mut table = StopTable::new(3);
        table.set(StopId::new(1), secs(50)).expect("set");
        table.set(StopId::new(1), secs(20)).expect("set");
        table.set(StopId::new(1), secs(90)).expect("set");
        assert_eq!(table.cost(StopId::new(1)), Some(secs(20)));
        assert_eq!(table.cost(StopId::new(0)), None);
        assert_eq!(
            table.entries().collect::<Vec<_>>(),
            vec![(StopId::new(1), 20)]
        );
    }

    #[test]
    fn a_planet_sized_table_holds_only_the_pages_of_its_reachable_stops() {
        let stops = 4_300_000;
        let mut table = StopTable::new(stops);
        let empty = table.resident_bytes();
        assert!(empty < 4096, "only the page bitmap: {empty}");
        for (stop, cost) in [(10, 30), (11, 40), (4_000_000, 50)] {
            table.set(StopId::new(stop), secs(cost)).expect("set");
        }
        let held = table.resident_bytes();
        assert!(
            held <= empty + 2 * 4096 + 64 * size_of::<StopId>(),
            "{held} bytes for three stops on two pages"
        );
        assert_eq!(table.stop_count(), stops);
        assert_eq!(table.cost(StopId::new(4_000_000)), Some(secs(50)));
        assert_eq!(table.costs().at(12), INFINITY);
        assert_eq!(table.costs().at_or_infinity(stops), INFINITY);
    }

    #[test]
    fn a_reset_table_is_empty_and_fills_again() {
        let mut table = StopTable::new(1000);
        table.set(StopId::new(1), secs(50)).expect("set");
        table.set(StopId::new(999), secs(5)).expect("set");
        table.reset(1000);
        assert!(table.is_empty());
        assert_eq!(table.cost(StopId::new(1)), None);
        assert!((0..1000).all(|stop| table.costs().at(stop) == INFINITY));
        table.set(StopId::new(1), secs(70)).expect("set");
        assert_eq!(
            table.entries().collect::<Vec<_>>(),
            vec![(StopId::new(1), 70)],
            "the earlier, smaller cost is gone"
        );

        // Shrunk and grown again: no cost of before survives, and stops past the end are refused.
        table.reset(2);
        assert!(table.set(StopId::new(2), secs(1)).is_err());
        assert_eq!(table.cost(StopId::new(1)), None);
        table.reset(100_000);
        assert_eq!(table.stop_count(), 100_000);
        assert!((0..100_000).all(|stop| table.costs().at(stop) == INFINITY));
    }

    /// A spare table can come from a snapshot with more stops than the next query's, as when
    /// an overlay with new stops goes away: resetting it for fewer stops clears the stops it
    /// reached past the new count too.
    #[test]
    fn a_table_of_more_stops_resets_for_fewer() {
        let mut table = StopTable::new(1000);
        table.set(StopId::new(3), secs(5)).expect("set");
        table.set(StopId::new(999), secs(6)).expect("set");
        table.reset(10);
        assert!(table.is_empty());
        assert_eq!(table.stop_count(), 10);
        assert!((0..10).all(|stop| table.costs().at(stop) == INFINITY));
        table.reset(1000);
        assert!((0..1000).all(|stop| table.costs().at(stop) == INFINITY));
    }

    #[test]
    fn a_released_table_holds_nothing_and_fills_again() {
        let mut table = StopTable::new(1_000_000);
        let empty = table.resident_bytes();
        table.set(StopId::new(7), secs(9)).expect("set");
        table.set(StopId::new(900_000), secs(8)).expect("set");
        table.release();
        assert_eq!(table.resident_bytes(), empty);
        assert!(table.is_empty());
        assert_eq!(table.cost(StopId::new(7)), None);
        assert_eq!(table.stop_count(), 1_000_000);
        table.set(StopId::new(900_000), secs(3)).expect("set");
        assert_eq!(table.cost(StopId::new(900_000)), Some(secs(3)));
    }

    #[test]
    fn a_clone_has_the_same_costs() {
        let mut table = StopTable::new(100_000);
        table.set(StopId::new(3), secs(4)).expect("set");
        table.set(StopId::new(99_999), secs(0)).expect("set");
        let copy = table.clone();
        assert_eq!(
            copy.entries().collect::<Vec<_>>(),
            table.entries().collect::<Vec<_>>()
        );
        assert_eq!(copy.stop_count(), table.stop_count());
        assert_eq!(copy.cost(StopId::new(4)), None);
        assert!(
            copy.resident_bytes() <= table.resident_bytes(),
            "only the pages it writes"
        );
    }

    #[test]
    fn out_of_range_stop_is_an_error() {
        let mut table = StopTable::new(1);
        assert_eq!(
            table.set(StopId::new(1), secs(0)),
            Err(BuildError::UnknownStopId(StopId::new(1))),
        );
    }
}
