//! The public face of the search: queries, runs, and the reusable router.

use std::sync::Arc;

use crate::error::{QueryError, SearchError};
use crate::ids::{Direction, LaneRef, Time};
use crate::journey::{Journey, JourneyEnds, trace_journey};
use crate::profile::{self, Profile, ProfileEntry, ProfileOptions};
use crate::raptor::clock_of;
use crate::raptor::labels::Labels;
use crate::raptor::search::{self, MAX_TRIPS, SearchInput, Seeding};
use crate::raptor::seated;
use crate::snapshot::Snapshot;
use crate::stop_table::{RouteFilter, StopTable};
use crate::timetable::INFINITY;
use crate::transfer::TransferSearch;

/// What a profile or search is asked.
///
/// A query pins one snapshot: all of its searches read the same real-time state,
/// and the journeys it returns refer to that snapshot's lanes.
#[derive(Debug, Clone)]
pub struct TransitQuery<'a> {
    /// The pinned timetable state.
    pub snapshot: Arc<Snapshot>,
    /// Seconds from the origin to each stop.
    pub access: &'a StopTable,
    /// Seconds from each stop to the target.
    pub egress: &'a StopTable,
    /// Which routes may be ridden.
    pub filter: RouteFilter,
    /// The most trips a journey may use; at most [`MAX_TRIPS`].
    pub max_trips: u8,
}

impl TransitQuery<'_> {
    pub(crate) fn validate(&self) -> Result<(), QueryError> {
        if self.max_trips == 0 || self.max_trips > MAX_TRIPS {
            return Err(QueryError::MaxTrips(self.max_trips));
        }
        for table in [self.access, self.egress] {
            if table.stop_count() != self.snapshot.stop_count() {
                return Err(QueryError::StopTableSize {
                    expected: self.snapshot.stop_count(),
                    got: table.stop_count(),
                });
            }
        }
        Ok(())
    }

    fn input<'b>(&'b self, direction: Direction, bounds: &'b [i32]) -> SearchInput<'b> {
        let (seeding, target) = match direction {
            Direction::Forward => (self.access, self.egress),
            Direction::Backward => (self.egress, self.access),
        };
        SearchInput {
            snapshot: &self.snapshot,
            filter: self.filter,
            seeding: Seeding::Table(seeding),
            target,
            max_trips: self.max_trips,
            bounds,
        }
    }

    /// The tables its journeys' ends were searched with.
    pub(crate) fn ends(&self) -> JourneyEnds<'_> {
        JourneyEnds {
            snapshot: &self.snapshot,
            access: Some(self.access),
            egress: self.egress,
        }
    }
}

/// A trip the rider is on, and where on it they are, for a search from the ride
/// ([`Router::on_board`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnBoard {
    /// The trip's lane, in the query's pinned snapshot.
    pub lane: LaneRef,
    /// The trip's row within the lane, as a [`crate::Ride`]'s.
    pub row: u32,
    /// Where a journey's first ride, on this trip, is said to board.
    ///
    /// The search doesn't read it, but for the ride it begins each journey with: a position
    /// the rider has passed, such as the stop the vehicle left last.
    pub board_position: u32,
    /// The first position the rider can still get off at: the next stop the vehicle reaches.
    /// Every position from it on that lets a rider off is a stop the rider can leave it at.
    pub first_alight: u32,
}

/// What a search from a ride is asked: journeys from a trip the rider is already on.
///
/// Every later stop of the trip is a possible start, at the time the trip reaches it,
/// and staying on to it costs nothing more: each journey begins with a ride on the trip,
/// which isn't a trip more than the journey would take from that stop.
#[derive(Debug, Clone)]
pub struct OnBoardQuery<'a> {
    /// The pinned timetable state, whose times for the trip are the ones used.
    pub snapshot: Arc<Snapshot>,
    /// The ride the rider is on.
    pub ride: OnBoard,
    /// Seconds from each stop to the target.
    pub egress: &'a StopTable,
    /// Which routes may be ridden after the rider's own, and where it lets them off.
    pub filter: RouteFilter,
    /// The most trips a journey may take after the rider's own; at most [`MAX_TRIPS`],
    /// and zero for none, so only getting off and going on foot.
    pub max_further_trips: u8,
}

impl OnBoardQuery<'_> {
    fn validate(&self) -> Result<(), QueryError> {
        if self.max_further_trips > MAX_TRIPS {
            return Err(QueryError::MaxTrips(self.max_further_trips));
        }
        if self.egress.stop_count() != self.snapshot.stop_count() {
            return Err(QueryError::StopTableSize {
                expected: self.snapshot.stop_count(),
                got: self.egress.stop_count(),
            });
        }
        let ride = self.ride;
        let lane = self.snapshot.lane(ride.lane).ok_or(QueryError::OnBoard)?;
        if ride.row >= lane.trip_count
            || ride.board_position >= ride.first_alight
            || ride.first_alight >= lane.stop_count
        {
            return Err(QueryError::OnBoard);
        }
        Ok(())
    }

    fn input(&self) -> SearchInput<'_> {
        SearchInput {
            snapshot: &self.snapshot,
            filter: self.filter,
            seeding: Seeding::OnBoard(self.ride),
            target: self.egress,
            max_trips: self.max_further_trips,
            bounds: &[],
        }
    }

    /// When the trip reaches the first stop the rider can get off at, on the window clock:
    /// no journey boards anything sooner.
    fn earliest(&self) -> Option<i32> {
        let event =
            self.snapshot
                .lane_event(self.ride.lane, self.ride.row, self.ride.first_alight)?;
        Some(event.arrival.into_inner())
    }
}

/// The best way to reach a search's target using up to some number of trips.
///
/// A forward search reports arrival times, a backward search reports departure times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundResult {
    /// The number of trips.
    pub trips: u8,
    /// The arrival (forward) or departure (backward) at the end of the journey.
    pub time: Time,
}

/// A finished search, from which journeys can be read.
#[derive(Debug)]
pub struct SearchRun<'r, S: TransferSearch> {
    query: &'r TransitQuery<'r>,
    labels: &'r Labels<S::Parent>,
    transfers: &'r S,
    direction: Direction,
}

impl<S: TransferSearch> SearchRun<'_, S> {
    /// The trip counts at which the search improved on the target.
    ///
    /// # Performance
    ///
    /// Reads the search's labels without allocating beyond the returned vector.
    pub fn results(&self) -> Vec<RoundResult> {
        round_results(self.labels, self.direction)
    }

    /// The journey with this number of trips, if the search improved the target with that many.
    pub fn journey(&self, trips: u8) -> Option<Journey<S::Walk>> {
        trace_journey(self.query.ends(), self.labels, self.direction, trips)
            .map(|journey| journey.resolve_walks(|parent| self.transfers.walk(parent)))
    }
}

pub(crate) fn round_results<P: Copy>(labels: &Labels<P>, direction: Direction) -> Vec<RoundResult> {
    let mut out = Vec::new();
    for (trips, target) in labels.targets().iter().enumerate() {
        if !target.improved || target.time >= INFINITY {
            continue;
        }
        let real = match direction {
            Direction::Forward => clock_of::<false>(target.time),
            Direction::Backward => clock_of::<true>(target.time),
        };
        let (Ok(time), Ok(trips)) = (Time::try_new(real), u8::try_from(trips)) else {
            continue;
        };
        out.push(RoundResult { trips, time });
    }
    out
}

/// The label memory a router keeps between queries unless told otherwise:
/// see [`Router::set_max_label_bytes`].
pub const DEFAULT_MAX_LABEL_BYTES: usize = 256 * 1024 * 1024;

/// Runs transit searches, reusing its memory between them.
///
/// Holds the two sets of labels and the transfer search.
/// One router serves one thread; keep one per worker.
#[derive(Debug)]
pub struct Router<S: TransferSearch> {
    pub(crate) transfers: S,
    pub(crate) forward: Labels<S::Parent>,
    pub(crate) backward: Labels<S::Parent>,
    max_label_bytes: usize,
}

impl<S: TransferSearch> Router<S> {
    /// A router over a transfer search.
    pub fn new(transfers: S) -> Self {
        Self {
            transfers,
            forward: Labels::new(),
            backward: Labels::new(),
            max_label_bytes: DEFAULT_MAX_LABEL_BYTES,
        }
    }

    /// Bytes of memory both directions' labels hold.
    ///
    /// The labels span every stop of the snapshot and every round of the query, but only
    /// the pages searches have written hold memory: about the stops they reached, since the
    /// labels were last released. They are kept between searches, so a search over stops an
    /// earlier one reached costs no new memory.
    #[must_use]
    pub fn label_bytes(&self) -> usize {
        self.forward.bytes() + self.backward.bytes()
    }

    /// Gives back both directions' label memory.
    ///
    /// The labels keep their address ranges and read as unreached, so the next search costs
    /// only the pages it writes, as any search does; its results are the same.
    /// No [`SearchRun`] can be alive meanwhile: each one borrows the router.
    pub fn release_labels(&mut self) {
        self.forward.release();
        self.backward.release();
    }

    /// Sets how much label memory ([`Self::label_bytes`]) the router may carry into a query:
    /// a query that starts with more releases it first ([`Self::release_labels`]).
    ///
    /// A router that serves queries all over a large network writes labels for each place
    /// it is asked about; this keeps it to about this much, plus one query's labels.
    /// The default is [`DEFAULT_MAX_LABEL_BYTES`].
    pub fn set_max_label_bytes(&mut self, bytes: usize) {
        self.max_label_bytes = bytes;
    }

    /// Releases the labels if they hold more than [`Self::set_max_label_bytes`] allows.
    /// Called as each query starts; a query's searches share its labels.
    fn trim_labels(&mut self) {
        if self.label_bytes() > self.max_label_bytes {
            self.release_labels();
        }
    }

    /// The transfer search, to reconstruct walks from a journey's parent handles.
    pub fn transfers(&self) -> &S {
        &self.transfers
    }

    /// The transfer search, to bind it to the stops of a query's snapshot before searching.
    pub fn transfers_mut(&mut self) -> &mut S {
        &mut self.transfers
    }

    /// Runs a forward search departing at or after `departure`.
    ///
    /// The journeys it finds use at least one trip, and at most `query.max_trips`.
    ///
    /// # Errors
    ///
    /// If the query is invalid, `interrupt` asks to stop, or a transfer search fails.
    pub fn forward<'r>(
        &'r mut self,
        query: &'r TransitQuery<'r>,
        departure: Time,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<SearchRun<'r, S>, SearchError<S::Error>> {
        query.validate()?;
        self.trim_labels();
        search::run::<false, S>(
            &query.input(Direction::Forward, &[]),
            &mut self.forward,
            departure.into_inner(),
            &mut self.transfers,
            interrupt,
        )?;
        Ok(SearchRun {
            query,
            labels: &self.forward,
            transfers: &self.transfers,
            direction: Direction::Forward,
        })
    }

    /// Runs a backward search arriving at or before `arrival`.
    ///
    /// It is the exact mirror of [`Self::forward`].
    /// The times it reports are the latest departures that can arrive by `arrival`.
    ///
    /// # Errors
    ///
    /// If the query is invalid, `interrupt` asks to stop, or a transfer search fails.
    pub fn backward<'r>(
        &'r mut self,
        query: &'r TransitQuery<'r>,
        arrival: Time,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<SearchRun<'r, S>, SearchError<S::Error>> {
        query.validate()?;
        self.trim_labels();
        search::run::<true, S>(
            &query.input(Direction::Backward, &[]),
            &mut self.backward,
            clock_of::<true>(arrival.into_inner()),
            &mut self.transfers,
            interrupt,
        )?;
        Ok(SearchRun {
            query,
            labels: &self.backward,
            transfers: &self.transfers,
            direction: Direction::Backward,
        })
    }

    /// Computes the profile for departures between `earliest` and `latest`, inclusive.
    ///
    /// # Errors
    ///
    /// If the query or window is invalid, `interrupt` asks to stop, or a transfer search fails.
    pub fn profile(
        &mut self,
        query: &TransitQuery<'_>,
        earliest: Time,
        latest: Time,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<Profile<S::Walk>, SearchError<S::Error>> {
        query.validate()?;
        if earliest > latest {
            return Err(QueryError::EmptyWindow.into());
        }
        self.profile_with(
            query,
            earliest,
            latest,
            ProfileOptions::default(),
            interrupt,
        )
    }

    /// [`Self::profile`], with its optional prunings chosen explicitly.
    ///
    /// Each option leaves every search's results unchanged; they exist to measure and test that.
    ///
    /// # Errors
    ///
    /// If the query or window is invalid, `interrupt` asks to stop, or a transfer search fails.
    pub fn profile_with(
        &mut self,
        query: &TransitQuery<'_>,
        earliest: Time,
        latest: Time,
        options: ProfileOptions,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<Profile<S::Walk>, SearchError<S::Error>> {
        query.validate()?;
        if earliest > latest {
            return Err(QueryError::EmptyWindow.into());
        }
        self.trim_labels();
        profile::run_profile(self, query, earliest, latest, options, interrupt)
    }

    /// Finds the journeys for leaving at `at`, without searching a window of departures.
    ///
    /// There is one per number of trips that arrives sooner than fewer trips can:
    /// the earliest arrival for that many trips, and the latest departure that still makes it.
    /// A rider who misses one of them can ask again one second after its departure.
    ///
    /// # Errors
    ///
    /// If the query is invalid, `interrupt` asks to stop, or a transfer search fails.
    pub fn leave_at(
        &mut self,
        query: &TransitQuery<'_>,
        at: Time,
        options: ProfileOptions,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<Profile<S::Walk>, SearchError<S::Error>> {
        query.validate()?;
        self.trim_labels();
        profile::run_leave_at(self, query, at, options, interrupt)
    }

    /// Finds the journeys from a ride the rider is already on.
    ///
    /// There is one per number of trips that arrives sooner than fewer trips can, each
    /// beginning with a ride on the rider's trip to where they leave it: to stay on to the stop
    /// a journey leaves it at costs nothing more than getting off sooner. Its `trips` count
    /// that ride.
    ///
    /// The journeys are those a forward search finds: each arrives as early as any journey
    /// with that many trips can, and takes the first trip it can at each change.
    /// There is no departure time to make later, so no backward search refines them. Where the
    /// rider changes from the ride to another trip, they stay on the ride to the latest stop
    /// from which they still board that same trip, under the same rules, so the arrival and
    /// the trips are unchanged; a journey that leaves the ride on foot keeps the search's stop.
    ///
    /// # Errors
    ///
    /// If the query is invalid, `interrupt` asks to stop, or a transfer search fails.
    ///
    /// # Performance
    ///
    /// One forward search, seeded by labels at the trip's stops: the route scan is the same
    /// as any search's. Staying seated runs after it, over the journeys alone, with at most one
    /// single-seed transfer search per stop of the ride it tries.
    pub fn on_board(
        &mut self,
        query: &OnBoardQuery<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<Profile<S::Walk>, SearchError<S::Error>> {
        query.validate()?;
        let earliest = query.earliest().ok_or(QueryError::OnBoard)?;
        self.trim_labels();
        search::run::<false, S>(
            &query.input(),
            &mut self.forward,
            earliest,
            &mut self.transfers,
            interrupt,
        )?;
        let ends = JourneyEnds {
            snapshot: &query.snapshot,
            access: None,
            egress: query.egress,
        };
        // Every walk is resolved before staying seated runs transfer searches of its own,
        // which end the handles' lifetimes.
        let mut journeys: Vec<Journey<S::Walk>> = round_results(&self.forward, Direction::Forward)
            .into_iter()
            .filter_map(|result| {
                trace_journey(ends, &self.forward, Direction::Forward, result.trips)
                    .map(|trace| trace.resolve_walks(|parent| self.transfers.walk(parent)))
            })
            .collect();
        seated::stay_seated(
            &query.snapshot,
            query.filter,
            &mut journeys,
            &mut self.transfers,
            interrupt,
        )?;
        let entries = journeys
            .into_iter()
            .map(|journey| ProfileEntry {
                departure: journey.departure,
                arrival: journey.arrival,
                trips: journey.trips,
                journey,
            })
            .collect();
        Ok(Profile { entries })
    }

    pub(crate) fn run_forward(
        &mut self,
        query: &TransitQuery<'_>,
        departure: i32,
        bounds: &[i32],
        interrupt: &dyn Fn() -> bool,
    ) -> Result<(), SearchError<S::Error>> {
        search::run::<false, S>(
            &query.input(Direction::Forward, bounds),
            &mut self.forward,
            departure,
            &mut self.transfers,
            interrupt,
        )
    }

    pub(crate) fn run_backward(
        &mut self,
        query: &TransitQuery<'_>,
        arrival: i32,
        bounds: &[i32],
        interrupt: &dyn Fn() -> bool,
    ) -> Result<(), SearchError<S::Error>> {
        search::run::<true, S>(
            &query.input(Direction::Backward, bounds),
            &mut self.backward,
            clock_of::<true>(arrival),
            &mut self.transfers,
            interrupt,
        )
    }
}
