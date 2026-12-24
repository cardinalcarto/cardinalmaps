//! The costing interface Loki and Thor call (mainline's virtual `DynamicCost` methods),
//! and building a costing from a request's options (mainline's `CostFactory`).

use alloc::sync::Arc;

use enumset::EnumSet;
use thiserror::Error;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::predicted_speeds::{
    FlowSource, LIVE_SPEED_FADE_SECONDS, LiveBlend, select_speed_live,
};
use valhalla_graphtile::graph_tile::{
    DirectedEdge, GraphTile, GraphTileDecodingError, NodeInfo, SectionDecodingError,
};
use valhalla_graphtile::tile_provider::{GraphTileProvider, GraphTileProviderError};
use valhalla_graphtile::traffic_tile::TrafficSpeed;
use valhalla_proto::Costing as CostingProto;
use valhalla_proto::costing::Type as CostingType;

use crate::auto::AutoCost;
use crate::bicycle::BicycleCost;
use crate::control_scales::ControlScales;
use crate::cost::{Cost, InternalTurn};
use crate::dynamic::{CURRENT_FLOW_MASK, DisallowMask, DynamicCost, EdgeAccess, TimeContext};
use crate::label::Label;
use crate::nocost::NoCost;
use crate::pedestrian::PedestrianCost;
use crate::speed_profile::SpeedProfile;
use crate::time_info::TimeInfo;

/// An error from a costing.
#[derive(Debug, Error)]
pub enum CostingError {
    /// The costing exists in mainline but isn't implemented here yet.
    #[error("build {0:?} costing: not implemented")]
    NotImplemented(CostingType),
    /// The request's costing type isn't one mainline defines.
    #[error("build costing: unknown costing type {0}")]
    UnknownCosting(i32),
    /// An edge has a predicted speed flag, but its tile has no usable profile for it.
    #[error("read the predicted speed of edge {0}: the tile has no profile for it")]
    MissingSpeedProfile(GraphId),
    /// A tile section costing reads (such as levels) is corrupt.
    #[error("read tile data: {0}")]
    Section(#[from] SectionDecodingError),
    /// An edge's info (which pedestrian costing reads at elevators) is corrupt.
    #[error("read edge info: {0}")]
    EdgeInfo(#[from] GraphTileDecodingError),
    /// A tile costing needs couldn't be read.
    #[error("read a tile: {0}")]
    Tile(#[from] GraphTileProviderError),
    /// An edge costing needs isn't where its graph ID says.
    #[error("find edge {0}")]
    MissingEdge(GraphId),
    /// A node costing needs isn't where its graph ID says.
    #[error("find node {0}")]
    MissingNode(GraphId),
}

/// An edge's cost and where its speed came from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeCostResult {
    /// The cost and elapsed time of traversing the whole edge.
    pub cost: Cost,
    /// The speed sources used (mainline's `flow_sources`); empty for the edge's default speed.
    ///
    /// Thor sets [`Label::has_measured_speed`] when this isn't empty.
    pub flow_sources: EnumSet<FlowSource>,
}

/// The costing interface (mainline's `DynamicCost` virtual methods).
///
/// Implementations are monomorphized: Loki and Thor can be generic over a costing
/// (as with [`AutoCost`]), or use [`AnyCosting`], which dispatches with a `match`.
///
/// Times: `time` for access (a [`TimeContext`]) is a moment in a time zone, for timed
/// restrictions; `time` for edge costs (mainline's [`TimeInfo`]) gives the local time of week
/// the edge is entered, for predicted speeds, and how far from now that is, which fades live
/// traffic out of the speed; `seconds_of_week` for transitions is the time of week alone.
/// All are absent ([`TimeInfo::INVALID`]) for routes without a time.
///
/// Live traffic: speeds and closures come from the tile
/// ([`GraphTile::live_speed`]), and apply only when the costing's flow mask has the current
/// flow (which the front removes from requests without a time) and, for speeds, the edge has
/// a time. A record is read each time it is needed, and another process may change it between
/// reads: the checks and costs of one request can see different states of an edge.
pub trait Costing {
    /// The shared state (mainline's `DynamicCost` base class).
    fn base(&self) -> &DynamicCost;

    /// The shared state, for Thor to adjust (passes, hierarchy limits, and so on).
    fn base_mut(&mut self) -> &mut DynamicCost;

    /// Whether the edge may be entered from `pred` (mainline's `Allowed`).
    ///
    /// This checks access, U-turns, simple turn restrictions, the costing's own rules,
    /// and the edge's access restrictions at `time`.
    /// It doesn't check complex restrictions; see [`DynamicCost::restricted`].
    ///
    /// # Performance
    ///
    /// This runs for every edge a search considers. It allocates nothing.
    fn allowed<T: GraphTile, L: Label>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        pred: &L,
        time: TimeContext,
        access: &mut EdgeAccess,
    ) -> bool;

    /// Whether an edge may be used in a reverse search (mainline's `AllowedReverse`).
    ///
    /// `edge` is the edge the reverse search expands to, `opp_edge` (with `opp_edge_id`,
    /// in `tile`) is its opposing edge, which is the direction of travel,
    /// and `pred` is the label of the edge the search came from.
    ///
    /// # Performance
    ///
    /// As for [`allowed`](Self::allowed).
    #[expect(clippy::too_many_arguments, reason = "mainline's signature")]
    fn allowed_reverse<T: GraphTile, L: Label>(
        &self,
        edge: &DirectedEdge,
        pred: &L,
        opp_edge: &DirectedEdge,
        opp_edge_id: GraphId,
        tile: &T,
        time: TimeContext,
        access: &mut EdgeAccess,
    ) -> bool;

    /// The cost of the whole edge (mainline's `EdgeCost`).
    ///
    /// # Errors
    ///
    /// Fails if the edge has a predicted speed flag but the tile has no profile for it.
    ///
    /// # Performance
    ///
    /// This runs for every edge a search expands to. It allocates nothing.
    fn edge_cost<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<EdgeCostResult, CostingError>;

    /// As [`edge_cost`](Self::edge_cost), when the caller has the node the edge leaves in `tile`.
    /// In a reverse search this is the far node, where the opposing edge starts.
    ///
    /// # Errors
    ///
    /// As for [`edge_cost`](Self::edge_cost).
    ///
    /// # Performance
    ///
    /// A regional speed profile can use the node directly, saving a binary search per edge.
    #[inline]
    fn edge_cost_from<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        _start: &NodeInfo,
        time: &TimeInfo,
    ) -> Result<EdgeCostResult, CostingError> {
        self.edge_cost(edge, edge_id, tile, time)
    }

    /// The cost of turning from `pred` onto `edge` at `node` (mainline's `TransitionCost`).
    ///
    /// `tile` holds `edge`; `provider` gives the predecessor's tile when a costing needs it
    /// (pedestrian elevators count the levels between the two edges).
    /// `edge_destonly` is [`EdgeAccess::edge_destonly`] from the access check.
    ///
    /// # Errors
    ///
    /// Fails if a tile the costing needs can't be read.
    ///
    /// # Performance
    ///
    /// This runs for every edge a search expands to.
    /// Only transitions at elevators read another tile.
    fn transition_cost<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        edge: &DirectedEdge,
        tile: &T,
        node: &NodeInfo,
        pred: &L,
        provider: &P,
        edge_destonly: bool,
    ) -> Result<Cost, CostingError>;

    /// The cost of a transition in a reverse search (mainline's `TransitionCostReverse`).
    ///
    /// `idx` is the local index (at `node`) of the edge the reverse search expands to,
    /// `opp_edge` is that edge's opposing edge, `opp_pred_edge` the opposing edge
    /// of the predecessor (whose turn data is read), and `pred` the predecessor's label.
    /// `tile` holds `node` and `opp_edge`.
    ///
    /// # Errors
    ///
    /// As for [`transition_cost`](Self::transition_cost).
    #[expect(clippy::too_many_arguments, reason = "mainline's signature")]
    fn transition_cost_reverse<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        idx: u8,
        node: &NodeInfo,
        opp_edge: &DirectedEdge,
        opp_pred_edge: &DirectedEdge,
        pred: &L,
        tile: &T,
        provider: &P,
        has_measured_speed: bool,
        internal_turn: InternalTurn,
        opp_edge_destonly: bool,
    ) -> Result<Cost, CostingError>;

    /// [`transition_cost`](Self::transition_cost) at a local time of week
    /// (`seconds_of_week`, as for [`edge_cost`](Self::edge_cost)), a Valinor extension.
    ///
    /// Mainline's transition costs don't depend on the time, and neither do any here
    /// unless a Valinor costing option asks for it (auto's `valinor_control_delays`),
    /// so by default this ignores the time.
    /// Callers that know the time should call this rather than `transition_cost`.
    ///
    /// # Errors
    ///
    /// As for [`transition_cost`](Self::transition_cost).
    #[expect(
        clippy::too_many_arguments,
        reason = "mainline's signature, and the time"
    )]
    #[inline]
    fn transition_cost_at<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        edge: &DirectedEdge,
        tile: &T,
        node: &NodeInfo,
        pred: &L,
        provider: &P,
        edge_destonly: bool,
        seconds_of_week: Option<u32>,
    ) -> Result<Cost, CostingError> {
        let _ = seconds_of_week;
        self.transition_cost(edge, tile, node, pred, provider, edge_destonly)
    }

    /// [`transition_cost_reverse`](Self::transition_cost_reverse) at a local time of week,
    /// as [`transition_cost_at`](Self::transition_cost_at) is to `transition_cost`.
    ///
    /// # Errors
    ///
    /// As for [`transition_cost`](Self::transition_cost).
    #[expect(
        clippy::too_many_arguments,
        reason = "mainline's signature, and the time"
    )]
    #[inline]
    fn transition_cost_reverse_at<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        idx: u8,
        node: &NodeInfo,
        opp_edge: &DirectedEdge,
        opp_pred_edge: &DirectedEdge,
        pred: &L,
        tile: &T,
        provider: &P,
        has_measured_speed: bool,
        internal_turn: InternalTurn,
        opp_edge_destonly: bool,
        seconds_of_week: Option<u32>,
    ) -> Result<Cost, CostingError> {
        let _ = seconds_of_week;
        self.transition_cost_reverse(
            idx,
            node,
            opp_edge,
            opp_pred_edge,
            pred,
            tile,
            provider,
            has_measured_speed,
            internal_turn,
            opp_edge_destonly,
        )
    }

    /// Loki's edge filter: whether a location may correlate to the edge
    /// (mainline's `Allowed(edge, tile, disallow_mask)`).
    ///
    /// `edge_id` is the edge's ID in `tile`, for its live traffic record:
    /// costings that drive filter out edges closed by live traffic,
    /// unless the request lets closures through (`filter_closures`) and `disallow` doesn't
    /// have [`DisallowMask::CLOSURE`].
    fn edge_filter<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        disallow: DisallowMask,
    ) -> bool;

    /// Whether the edge is closed by live traffic, as far as this costing cares
    /// (mainline's virtual `IsClosed`): see [`DynamicCost::is_closed`].
    /// Costings that don't drive (pedestrian, bicycle) are never closed out of a road.
    #[inline]
    fn is_closed<T: GraphTile>(&self, edge_id: GraphId, tile: &T) -> bool {
        self.base().is_closed(edge_id, tile)
    }

    /// Whether the node may be passed through (mainline's `Allowed(node)`), also Loki's node filter.
    #[inline]
    fn node_allowed(&self, node: &NodeInfo) -> bool {
        self.base().node_allowed(node)
    }

    /// Seconds per meter for the A* heuristic (mainline's `AStarCostFactor`).
    fn astar_cost_factor(&self) -> f32;

    /// Whether a failed search may be retried with relaxed limits (mainline's `AllowMultiPass`).
    fn allow_multi_pass(&self) -> bool {
        false
    }

    /// The costing's vehicle or pedestrian type (mainline's `travel_type`).
    fn travel_type(&self) -> u8 {
        0
    }

    /// The speeds that say how congested an edge is at a time, for a costing that tells its
    /// paths' congestion (Valinor's; mainline's costings tell none), or `None`, the default,
    /// for one that doesn't: see [`CongestionSpeeds`].
    ///
    /// # Errors
    ///
    /// As for [`edge_cost`](Self::edge_cost).
    #[inline]
    fn congestion_speeds<T: GraphTile>(
        &self,
        _edge: &DirectedEdge,
        _edge_id: GraphId,
        _tile: &T,
        _time: &TimeInfo,
    ) -> Result<Option<CongestionSpeeds>, CostingError> {
        Ok(None)
    }

    /// The seconds of control delay this costing charges for leaving `approach` onto `edge`
    /// at a local time of week (a signal's or a stop sign's; see [`crate::control_delay`]),
    /// or `None`, the default, where it charges none: the costing has no control delays,
    /// or the node isn't controlled for the approach.
    ///
    /// The arguments are [`transition_cost_at`](Self::transition_cost_at)'s:
    /// `node` is the intersection where `approach` ends and `edge` starts, and `tile` holds
    /// `edge`. It is the part of that transition's seconds that is the control's.
    ///
    /// # Errors
    ///
    /// As for [`transition_cost`](Self::transition_cost).
    #[inline]
    fn control_delay<T: GraphTile, P: GraphTileProvider>(
        &self,
        _approach: &DirectedEdge,
        _node: &NodeInfo,
        _edge: &DirectedEdge,
        _tile: &T,
        _provider: &P,
        _seconds_of_week: Option<u32>,
    ) -> Result<Option<f32>, CostingError> {
        Ok(None)
    }

    /// The cost of a whole edge without a time (mainline's time-free `EdgeCost` overload).
    ///
    /// # Errors
    ///
    /// As for [`edge_cost`](Self::edge_cost).
    #[inline]
    fn edge_cost_untimed<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
    ) -> Result<EdgeCostResult, CostingError> {
        self.edge_cost(edge, edge_id, tile, &TimeInfo::INVALID)
    }

    /// The cost of the fraction of an edge from `start` to `end`,
    /// with the user's cost factors over that fraction (mainline's `PartialEdgeCost`).
    ///
    /// `factor_edge` is the edge whose user cost factors apply:
    /// mainline passes the edge's ID when path search starts or ends on it,
    /// and an invalid ID (`None`) when it recosts a path, which applies none.
    ///
    /// # Errors
    ///
    /// As for [`edge_cost`](Self::edge_cost).
    #[expect(clippy::too_many_arguments, reason = "mainline's signature")]
    fn partial_edge_cost<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        factor_edge: Option<GraphId>,
        tile: &T,
        time: &TimeInfo,
        start: f32,
        end: f32,
    ) -> Result<EdgeCostResult, CostingError>;
}

/// What a costing says of an edge's speed at a time, for the congestion numbers of a trip
/// (`shape_attributes.congestion`; see "Modelled congestion" in `docs/routing.md`).
///
/// An edge is congested by how far [`kph`](Self::kph) is below
/// [`basis_kph`](Self::basis_kph), and by its share of the control delays charged after it
/// ([`Costing::control_delay`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CongestionSpeeds {
    /// The speed the costing gives the edge at the time, in km/h: the speed it costs it at.
    pub kph: u32,
    /// The speed that is no congestion at all, in km/h: the edge's default speed
    /// (what the costing would take with no speed data for any time, and no live traffic),
    /// under the same limits as [`kph`](Self::kph), so that a slow vehicle isn't congestion.
    pub basis_kph: u32,
}

/// Picks an edge's speed as mainline's `GraphTile::GetSpeed` does, live traffic included,
/// or with a [`SpeedProfile`] filling in the speeds the edge lacks (Valinor's; auto only,
/// so never for trucks), into which live traffic blends as it does into the edge's own.
///
/// `seconds_from_now` is how far from now the edge is passed
/// ([`TimeInfo::live_fade_seconds`]; 0 where mainline leaves it at its default).
///
/// # Errors
///
/// Fails if the edge has a predicted speed flag but the tile has no profile for it.
///
/// # Performance
///
/// The edge's live traffic record is read only when it can apply:
/// with a time, the current flow in the mask, and less than an hour from now.
#[expect(
    clippy::too_many_arguments,
    reason = "mainline's inputs, and the profile"
)]
#[inline]
pub(crate) fn edge_speed<T: GraphTile>(
    tile: &T,
    edge: &DirectedEdge,
    edge_id: GraphId,
    flow_mask: u8,
    seconds_of_week: Option<u32>,
    seconds_from_now: u64,
    start: Option<&NodeInfo>,
    profile: Option<&SpeedProfile>,
) -> Result<(u32, EnumSet<FlowSource>), CostingError> {
    let mask = EnumSet::<FlowSource>::from_repr_truncated(flow_mask);
    let index = usize::try_from(edge_id.feature_index()).unwrap_or(usize::MAX);
    let predicted = |seconds| {
        tile.get_predicted_speed(index, seconds)
            .ok_or(CostingError::MissingSpeedProfile(edge_id))
    };
    let live = if seconds_of_week.is_some()
        && mask.contains(FlowSource::Current)
        && seconds_from_now < u64::from(LIVE_SPEED_FADE_SECONDS)
    {
        live_record(tile, edge_id)
    } else {
        None
    };
    let selected = match profile {
        Some(profile) => profile.select_speed(
            tile,
            edge,
            edge_id,
            start,
            mask,
            seconds_of_week,
            LiveBlend::of(live, mask, seconds_of_week.is_some(), seconds_from_now),
            predicted,
        )?,
        None => select_speed_live(
            edge,
            mask,
            seconds_of_week.map(u64::from),
            false,
            live,
            seconds_from_now,
            predicted,
        )?,
    };
    Ok((selected.kph, selected.flow_sources))
}

/// The edge's speed without live traffic, for mainline's `SpeedPenalty`:
/// `GetSpeed(edge, flow_mask & ~kCurrentFlowMask, second_of_week)`.
///
/// # Errors
///
/// As for [`edge_speed`].
#[inline]
pub(crate) fn edge_speed_without_live<T: GraphTile>(
    tile: &T,
    edge: &DirectedEdge,
    edge_id: GraphId,
    flow_mask: u8,
    seconds_of_week: Option<u32>,
    start: Option<&NodeInfo>,
    profile: Option<&SpeedProfile>,
) -> Result<u32, CostingError> {
    let (kph, _) = edge_speed(
        tile,
        edge,
        edge_id,
        flow_mask & !CURRENT_FLOW_MASK,
        seconds_of_week,
        0,
        start,
        profile,
    )?;
    Ok(kph)
}

/// The live traffic record of an edge of `tile` (mainline's `tile->trafficspeed(edge)`),
/// or `None` if it has none.
#[inline]
pub(crate) fn live_record<T: GraphTile>(tile: &T, edge_id: GraphId) -> Option<TrafficSpeed> {
    tile.live_speed(u32::try_from(edge_id.feature_index()).ok()?)
}

/// A costing chosen at run time, dispatched with a `match` (no virtual calls).
#[derive(Clone, Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "costings are built once per request"
)]
pub enum AnyCosting {
    Auto(AutoCost),
    Pedestrian(PedestrianCost),
    Bicycle(BicycleCost),
    /// `"costing": "none"`, which Loki uses for `locate` without a costing.
    None(NoCost),
}

impl AnyCosting {
    /// Builds the costing a request's options describe (mainline's `CostFactory::Create`).
    ///
    /// # Errors
    ///
    /// Costings other than auto, pedestrian, and bicycle are [not implemented yet](CostingError::NotImplemented).
    pub fn new(costing: &CostingProto) -> Result<Self, CostingError> {
        let costing_type = CostingType::try_from(costing.r#type)
            .map_err(|_| CostingError::UnknownCosting(costing.r#type))?;
        Ok(match costing_type {
            CostingType::Auto => Self::Auto(AutoCost::new(costing)),
            CostingType::Pedestrian => Self::Pedestrian(PedestrianCost::new(costing)),
            CostingType::Bicycle => Self::Bicycle(BicycleCost::new(costing)),
            CostingType::None => Self::None(NoCost::new(costing)),
            other => return Err(CostingError::NotImplemented(other)),
        })
    }

    /// [`AnyCosting::new`], with auto costing taking speeds the tiles lack from a regional
    /// speed profile (see [`crate::speed_profile`]), if one is given. Other costings ignore it.
    ///
    /// # Errors
    ///
    /// As for [`AnyCosting::new`].
    pub fn with_speed_profile(
        costing: &CostingProto,
        profile: Option<&Arc<SpeedProfile>>,
    ) -> Result<Self, CostingError> {
        let mut costing = Self::new(costing)?;
        if let Self::Auto(auto) = &mut costing {
            auto.set_speed_profile(profile.cloned());
        }
        Ok(costing)
    }

    /// Scales auto costing's `valinor_control_delays` per approach
    /// (see [`crate::control_scales`]), or, with `None`, charges the table as is.
    /// Other costings ignore it.
    #[inline]
    pub fn set_control_scales(&mut self, scales: Option<&Arc<ControlScales>>) {
        if let Self::Auto(auto) = self {
            auto.set_control_scales(scales.cloned());
        }
    }

    /// The costing, with [`AnyCosting::set_control_scales`] applied.
    #[inline]
    #[must_use]
    pub fn with_control_scales(mut self, scales: Option<&Arc<ControlScales>>) -> Self {
        self.set_control_scales(scales);
        self
    }
}

/// Forwards a method to the costing in an [`AnyCosting`].
macro_rules! dispatch {
    ($self:ident, $c:ident => $call:expr) => {
        match $self {
            AnyCosting::Auto($c) => $call,
            AnyCosting::Pedestrian($c) => $call,
            AnyCosting::Bicycle($c) => $call,
            AnyCosting::None($c) => $call,
        }
    };
}

impl Costing for AnyCosting {
    #[inline]
    fn base(&self) -> &DynamicCost {
        dispatch!(self, c => c.base())
    }

    #[inline]
    fn base_mut(&mut self) -> &mut DynamicCost {
        dispatch!(self, c => c.base_mut())
    }

    #[inline]
    fn allowed<T: GraphTile, L: Label>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        pred: &L,
        time: TimeContext,
        access: &mut EdgeAccess,
    ) -> bool {
        dispatch!(self, c => c.allowed(edge, edge_id, tile, pred, time, access))
    }

    #[inline]
    fn allowed_reverse<T: GraphTile, L: Label>(
        &self,
        edge: &DirectedEdge,
        pred: &L,
        opp_edge: &DirectedEdge,
        opp_edge_id: GraphId,
        tile: &T,
        time: TimeContext,
        access: &mut EdgeAccess,
    ) -> bool {
        dispatch!(self, c => c.allowed_reverse(edge, pred, opp_edge, opp_edge_id, tile, time, access))
    }

    #[inline]
    fn edge_cost<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<EdgeCostResult, CostingError> {
        dispatch!(self, c => c.edge_cost(edge, edge_id, tile, time))
    }

    #[inline]
    fn edge_cost_from<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        start: &NodeInfo,
        time: &TimeInfo,
    ) -> Result<EdgeCostResult, CostingError> {
        dispatch!(self, c => c.edge_cost_from(edge, edge_id, tile, start, time))
    }

    #[inline]
    fn transition_cost<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        edge: &DirectedEdge,
        tile: &T,
        node: &NodeInfo,
        pred: &L,
        provider: &P,
        edge_destonly: bool,
    ) -> Result<Cost, CostingError> {
        dispatch!(self, c => c.transition_cost(edge, tile, node, pred, provider, edge_destonly))
    }

    #[inline]
    fn transition_cost_reverse<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        idx: u8,
        node: &NodeInfo,
        opp_edge: &DirectedEdge,
        opp_pred_edge: &DirectedEdge,
        pred: &L,
        tile: &T,
        provider: &P,
        has_measured_speed: bool,
        internal_turn: InternalTurn,
        opp_edge_destonly: bool,
    ) -> Result<Cost, CostingError> {
        dispatch!(self, c => c.transition_cost_reverse(
            idx, node, opp_edge, opp_pred_edge, pred, tile, provider, has_measured_speed,
            internal_turn, opp_edge_destonly,
        ))
    }

    #[inline]
    fn transition_cost_at<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        edge: &DirectedEdge,
        tile: &T,
        node: &NodeInfo,
        pred: &L,
        provider: &P,
        edge_destonly: bool,
        seconds_of_week: Option<u32>,
    ) -> Result<Cost, CostingError> {
        dispatch!(self, c => c.transition_cost_at(
            edge, tile, node, pred, provider, edge_destonly, seconds_of_week,
        ))
    }

    #[inline]
    fn transition_cost_reverse_at<T: GraphTile, L: Label, P: GraphTileProvider>(
        &self,
        idx: u8,
        node: &NodeInfo,
        opp_edge: &DirectedEdge,
        opp_pred_edge: &DirectedEdge,
        pred: &L,
        tile: &T,
        provider: &P,
        has_measured_speed: bool,
        internal_turn: InternalTurn,
        opp_edge_destonly: bool,
        seconds_of_week: Option<u32>,
    ) -> Result<Cost, CostingError> {
        dispatch!(self, c => c.transition_cost_reverse_at(
            idx, node, opp_edge, opp_pred_edge, pred, tile, provider, has_measured_speed,
            internal_turn, opp_edge_destonly, seconds_of_week,
        ))
    }

    #[inline]
    fn edge_filter<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        disallow: DisallowMask,
    ) -> bool {
        dispatch!(self, c => c.edge_filter(edge, edge_id, tile, disallow))
    }

    #[inline]
    fn is_closed<T: GraphTile>(&self, edge_id: GraphId, tile: &T) -> bool {
        dispatch!(self, c => c.is_closed(edge_id, tile))
    }

    #[inline]
    fn node_allowed(&self, node: &NodeInfo) -> bool {
        dispatch!(self, c => c.node_allowed(node))
    }

    #[inline]
    fn astar_cost_factor(&self) -> f32 {
        dispatch!(self, c => c.astar_cost_factor())
    }

    #[inline]
    fn allow_multi_pass(&self) -> bool {
        dispatch!(self, c => c.allow_multi_pass())
    }

    #[inline]
    fn travel_type(&self) -> u8 {
        dispatch!(self, c => c.travel_type())
    }

    #[inline]
    fn congestion_speeds<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<Option<CongestionSpeeds>, CostingError> {
        dispatch!(self, c => c.congestion_speeds(edge, edge_id, tile, time))
    }

    #[inline]
    fn control_delay<T: GraphTile, P: GraphTileProvider>(
        &self,
        approach: &DirectedEdge,
        node: &NodeInfo,
        edge: &DirectedEdge,
        tile: &T,
        provider: &P,
        seconds_of_week: Option<u32>,
    ) -> Result<Option<f32>, CostingError> {
        dispatch!(self, c => c.control_delay(
            approach,
            node,
            edge,
            tile,
            provider,
            seconds_of_week
        ))
    }

    #[inline]
    fn partial_edge_cost<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        factor_edge: Option<GraphId>,
        tile: &T,
        time: &TimeInfo,
        start: f32,
        end: f32,
    ) -> Result<EdgeCostResult, CostingError> {
        dispatch!(self, c => c.partial_edge_cost(
            edge,
            edge_id,
            factor_edge,
            tile,
            time,
            start,
            end
        ))
    }
}

/// Mainline's `PartialEdgeCost`, given the costing's full edge cost without user factors
/// (computed with an invalid edge ID, so that the factors aren't applied twice).
#[inline]
pub(crate) fn partial_from_full(
    base: &DynamicCost,
    full: EdgeCostResult,
    factor_edge: Option<GraphId>,
    start: f32,
    end: f32,
) -> EdgeCostResult {
    let fraction = (end - start).max(f32::EPSILON);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "mainline multiplies a Cost (floats) by the double factor converted to float"
    )]
    let factor = factor_edge.map_or(1.0, |id| base.partial_edge_factor(id, start, end)) as f32;
    EdgeCostResult {
        cost: full.cost * fraction * factor,
        flow_sources: full.flow_sources,
    }
}
