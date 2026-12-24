//! Auto costing (mainline's `AutoCost` in `src/sif/autocost.cc`).

use alloc::sync::Arc;
use std::sync::LazyLock;

use enumset::{EnumSet, enum_set};
use valhalla_graphtile::graph_tile::predicted_speeds::FlowSource;
use valhalla_graphtile::graph_tile::{
    AccessRestriction, AccessRestrictionType, DirectedEdge, GraphTile, HovType, NodeInfo, TurnType,
};
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valhalla_graphtile::{Access, GraphId, RoadUse, Surface};
use valhalla_proto::Costing as CostingProto;
use valhalla_proto::costing::options::{
    HasAlleyFactor, HasHeight, HasLength, HasUseHighways, HasUseTolls, HasWeight, HasWidth,
    ValinorControlDelays,
};

use crate::Costing;
use crate::control_delay::{
    CONTROL_DELAYS, ControlDelayMode, ControlledMovement, DelaySlot, Movement, controlled_movement,
};
use crate::control_scales::ControlScales;
use crate::cost::{
    Cost, DENSITY_FACTOR, DISABLE_FIXED_SPEED, InternalTurn, MAX_HIGHWAY_BIAS_FACTOR,
    TRANS_DENSITY_FACTOR, TravelMode, speed_factor,
};
use crate::costing::{
    CongestionSpeeds, CostingError, EdgeCostResult, edge_speed, edge_speed_without_live,
    partial_from_full,
};
use crate::dynamic::{
    BaseSetup, CURRENT_FLOW_MASK, DEFAULT_FLOW_MASK, DisallowMask, DynamicCost, EdgeAccess,
    LabelPred, TimeContext, TransitionPred, get, has_bit, options_of, road_use, stop_impact,
    tile_is_closed, turn_type,
};
use crate::label::Label;
use crate::speed_profile::SpeedProfile;
use crate::time_info::TimeInfo;

// Turn costs (`kTC*` in autocost.cc).
const TC_STRAIGHT: f32 = 0.5;
const TC_SLIGHT: f32 = 0.75;
const TC_FAVORABLE: f32 = 1.0;
const TC_FAVORABLE_SHARP: f32 = 1.5;
const TC_CROSSING: f32 = 2.0;
const TC_UNFAVORABLE: f32 = 2.5;
const TC_UNFAVORABLE_SHARP: f32 = 3.5;
const TC_REVERSE: f32 = 9.5;
const TC_RAMP: f32 = 1.5;
const TC_ROUNDABOUT: f32 = 0.5;

/// How much to favor turn channels (`kTurnChannelFactor`).
const TURN_CHANNEL_FACTOR: f32 = 0.6;

/// Turn costs by turn type, driving on the right (`kRightSideTurnCosts`).
const RIGHT_SIDE_TURN_COSTS: [f32; 8] = [
    TC_STRAIGHT,
    TC_SLIGHT,
    TC_FAVORABLE,
    TC_FAVORABLE_SHARP,
    TC_REVERSE,
    TC_UNFAVORABLE_SHARP,
    TC_UNFAVORABLE,
    TC_SLIGHT,
];
/// Turn costs by turn type, driving on the left (`kLeftSideTurnCosts`).
const LEFT_SIDE_TURN_COSTS: [f32; 8] = [
    TC_STRAIGHT,
    TC_SLIGHT,
    TC_UNFAVORABLE,
    TC_UNFAVORABLE_SHARP,
    TC_REVERSE,
    TC_FAVORABLE_SHARP,
    TC_FAVORABLE,
    TC_SLIGHT,
];

/// Highway factors by road class (`kHighwayFactor`).
const HIGHWAY_FACTOR: [f32; 8] = [1.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

/// Surface factors by surface (`kSurfaceFactor`).
///
/// Mainline's table has no entry for impassable surfaces and reads past it,
/// which is undefined. Auto never enters an impassable edge ([`Costing::allowed`] rejects them),
/// but Loki's filter lets locations correlate to one, so Thor can cost one at an origin
/// or destination; this treats it like `kPath` (see "Known divergences" in docs/routing.md).
const SURFACE_FACTOR: [f32; 8] = [0.0, 0.0, 0.0, 0.1, 0.2, 0.5, 1.0, 1.0];

/// Auto costing (mainline's `AutoCost`): driving a car,
/// generally by shortest time, with hierarchies that keep routes off residential shortcuts.
#[derive(Clone, Debug)]
pub struct AutoCost {
    base: DynamicCost,
    highway_factor: f32,
    alley_factor: f32,
    toll_factor: f32,
    surface_factor: f32,
    height: f32,
    width: f32,
    length: f32,
    weight: f32,
    /// Valinor's `valinor_control_delays` (see [`crate::control_delay`]), if on.
    control_delays: Option<ControlDelayMode>,
    /// Valinor's regional speed profile (see [`crate::speed_profile`]), if the server has one.
    speed_profile: Option<Arc<SpeedProfile>>,
    /// Valinor's per-approach control-delay scales (see [`crate::control_scales`]),
    /// if the server has them; they only matter with `control_delays` on.
    control_scales: Option<Arc<ControlScales>>,
}

/// A controlled transition and its delay, in seconds.
#[derive(Clone, Copy, Debug)]
struct ControlDelay {
    mode: ControlDelayMode,
    movement: Movement,
    seconds: f32,
}

impl AutoCost {
    /// Auto costing from a request's options (mainline's `CreateAutoCost`).
    pub fn new(costing: &CostingProto) -> Self {
        Self::with_access(costing, enum_set!(Access::Auto | Access::HOV))
    }

    /// Bus costing: auto costing with bus access, as mainline's `BusCost` builds it.
    ///
    /// Requests can't ask for `bus` yet ([`crate::AnyCosting::new`] doesn't build it);
    /// it exists to map-match GTFS shapes, which follow bus-only streets.
    pub fn bus(costing: &CostingProto) -> Self {
        Self::with_access(costing, enum_set!(Access::Bus))
    }

    /// Auto costing with a different access mask (mainline's second constructor argument,
    /// which bus and taxi costings use).
    pub(crate) fn with_access(costing: &CostingProto, access_mask: EnumSet<Access>) -> Self {
        let base = DynamicCost::new(
            costing,
            BaseSetup {
                mode: TravelMode::Drive,
                access_mask,
                penalize_uturns: true,
            },
        );
        let o = options_of(costing);

        let use_highways: f32 = get!(o, has_use_highways, HasUseHighways::UseHighways);
        let highway_factor = if use_highways >= 0.5 {
            let f = 0.5 - use_highways;
            f * f * f
        } else {
            let f = 1.0 - use_highways * 2.0;
            MAX_HIGHWAY_BIAS_FACTOR * (f * f)
        };

        let use_tolls: f32 = get!(o, has_use_tolls, HasUseTolls::UseTolls);
        let toll_factor = if use_tolls < 0.5 {
            4.0 - 8.0 * use_tolls
        } else {
            (0.5 - use_tolls) * 0.03
        };

        let mut cost = Self {
            base,
            highway_factor,
            alley_factor: get!(o, has_alley_factor, HasAlleyFactor::AlleyFactor),
            toll_factor,
            surface_factor: 0.5,
            height: get!(o, has_height, HasHeight::Height),
            width: get!(o, has_width, HasWidth::Width),
            length: get!(o, has_length, HasLength::Length),
            weight: get!(o, has_weight, HasWeight::Weight),
            // No value (options no router's front filled in) reads as off, as mainline costs,
            // and so does an unknown value (from a newer peer).
            control_delays: match o.valinor_control_delays() {
                ValinorControlDelays::Off => None,
                ValinorControlDelays::ByMovement => Some(ControlDelayMode::ByMovement),
                ValinorControlDelays::StraightThrough => Some(ControlDelayMode::StraightThrough),
            },
            speed_profile: None,
            control_scales: None,
        };
        cost.base.include_hot = o.include_hot;
        cost.base.include_hov2 = o.include_hov2;
        cost.base.include_hov3 = o.include_hov3;
        cost
    }

    /// Takes speeds the tiles lack from a regional speed profile (see [`crate::speed_profile`]),
    /// or, with `None`, only from the tiles, as mainline does.
    #[inline]
    pub fn set_speed_profile(&mut self, profile: Option<Arc<SpeedProfile>>) {
        self.speed_profile = profile;
    }

    /// Scales the control delays of `valinor_control_delays` per approach
    /// (see [`crate::control_scales`]), or, with `None`, charges the table as is.
    /// Without `valinor_control_delays` on, they change nothing.
    #[inline]
    pub fn set_control_scales(&mut self, scales: Option<Arc<ControlScales>>) {
        self.control_scales = scales;
    }

    /// Whether HOV rules let the costing onto the edge (mainline's `IsHOVAllowed`).
    #[inline]
    fn is_hov_allowed(&self, edge: &DirectedEdge) -> bool {
        match edge.hov_type() {
            None => true,
            Some(hov) => {
                self.base.include_hov3
                    || (self.base.include_hov2 && hov == HovType::Hov2)
                    || (self.base.include_hot && edge.toll())
            }
        }
    }

    /// Mainline's `ModeSpecificAllowed`: the vehicle's dimensions against the edge's limits
    /// (stored in centimeters or centitonnes).
    #[inline]
    fn mode_allowed(&self, restriction: &AccessRestriction) -> bool {
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            reason = "mainline computes value * 0.01 as a double and converts it to float"
        )]
        let limit = || (restriction.value() as f64 * 0.01) as f32;
        match restriction.restriction_type() {
            Ok(AccessRestrictionType::MaxHeight) => self.height <= limit(),
            Ok(AccessRestrictionType::MaxWidth) => self.width <= limit(),
            Ok(AccessRestrictionType::MaxLength) => self.length <= limit(),
            Ok(AccessRestrictionType::MaxWeight) => self.weight <= limit(),
            _ => true,
        }
    }

    /// The access checks before restrictions, shared by both directions.
    #[inline]
    #[expect(clippy::too_many_arguments, reason = "mainline's inputs")]
    fn rejects<T: GraphTile, L: Label>(
        &self,
        forward: bool,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        pred: &L,
        restricted_turn: bool,
        uturn: bool,
    ) -> bool {
        let b = &self.base;
        !b.is_accessible(edge)
            || (!pred.deadend() && uturn)
            || (restricted_turn && !b.ignore_turn_restrictions)
            || edge.surface() == Surface::Impassable
            || b.is_user_avoid_edge(edge_id)
            || (!b.allow_destination_only && !pred.destonly() && edge.dest_only())
            || (pred.closure_pruning() && b.is_closed(edge_id, tile))
            || (b.exclude_unpaved && !pred.unpaved() && edge.is_unpaved())
            || !self.is_hov_allowed(edge)
            || b.check_exclusions(forward, edge, pred)
    }

    /// The speed an edge has at a time, before the top speed caps it, and the sources it came
    /// from: the request's fixed speed if it has one, or else the tile's, the speed profile's,
    /// and live traffic's, as mainline's `GetSpeed` picks among them.
    #[inline]
    fn speed_at<T: GraphTile>(
        &self,
        start: Option<&NodeInfo>,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<(u32, EnumSet<FlowSource>), CostingError> {
        let b = &self.base;
        if b.fixed_speed == DISABLE_FIXED_SPEED {
            edge_speed(
                tile,
                edge,
                edge_id,
                b.flow_mask,
                time.seconds_of_week(),
                time.live_fade_seconds(),
                start,
                self.speed_profile.as_deref(),
            )
        } else {
            Ok((b.fixed_speed, EnumSet::empty()))
        }
    }

    /// Mainline's `EdgeCost`, applying the user's cost factor for `factor_edge` if given.
    fn edge_cost_inner<T: GraphTile>(
        &self,
        start: Option<&NodeInfo>,
        edge: &DirectedEdge,
        edge_id: GraphId,
        factor_edge: Option<GraphId>,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<EdgeCostResult, CostingError> {
        let b = &self.base;
        let seconds_of_week = time.seconds_of_week();
        let (edge_speed, flow_sources) = self.speed_at(start, edge, edge_id, tile, time)?;
        let final_speed = edge_speed.min(b.top_speed);
        #[expect(clippy::cast_precision_loss, reason = "edge lengths fit in 24 bits")]
        let length = edge.length() as f32;
        let sec = length * speed_factor(final_speed);

        if b.shortest {
            return Ok(EdgeCostResult {
                cost: Cost::new(length, sec),
                flow_sources,
            });
        }

        // The speed penalty judges a live speed by the edge's speed without live traffic
        // (`GetSpeed` again, without the current flow, the truck flag, or the fade).
        let average_edge_speed = if b.penalizes_speed_without_live(flow_sources) {
            edge_speed_without_live(
                tile,
                edge,
                edge_id,
                b.flow_mask,
                seconds_of_week,
                start,
                self.speed_profile.as_deref(),
            )?
        } else {
            edge_speed
        };

        let edge_use = road_use(edge);
        let mut factor = match edge_use {
            RoadUse::Ferry => b.ferry_factor,
            RoadUse::RailFerry => b.rail_ferry_factor,
            _ => DENSITY_FACTOR[usize::from(edge.density() & 0xf)],
        };
        factor += self.highway_factor
            * HIGHWAY_FACTOR[edge.classification().discriminant() as usize]
            + self.surface_factor * SURFACE_FACTOR[edge.surface() as usize]
            + b.speed_penalty(average_edge_speed)
            + f32::from(u8::from(edge.toll())) * self.toll_factor;

        match edge_use {
            RoadUse::Alley => factor *= self.alley_factor,
            RoadUse::Track => factor *= b.track_factor,
            RoadUse::LivingStreet => factor *= b.living_street_factor,
            RoadUse::ServiceRoad => factor *= b.service_factor,
            // Boost only measured speeds.
            RoadUse::TurnChannel
                if !(flow_sources & EnumSet::from_repr_truncated(DEFAULT_FLOW_MASK)).is_empty() =>
            {
                factor *= TURN_CHANNEL_FACTOR;
            }
            _ => {}
        }

        #[expect(
            clippy::cast_possible_truncation,
            reason = "mainline's float *= double"
        )]
        {
            factor = (f64::from(factor) * b.edge_factor(factor_edge)) as f32;
        }
        if b.is_closed(edge_id, tile) {
            // A penalty for traversing a closed edge (where a search starts or ends on one).
            factor *= b.closure_factor;
        }

        Ok(EdgeCostResult {
            cost: Cost::new(
                (sec * b.inv_distance_factor + length * b.distance_factor) * factor,
                sec,
            ),
            flow_sources,
        })
    }

    /// The turn part of a transition (shared by both directions).
    #[expect(clippy::too_many_arguments, reason = "mainline's inputs")]
    #[inline]
    fn turn_cost<P: TransitionPred + ?Sized>(
        &self,
        mut c: Cost,
        idx: u8,
        node: &NodeInfo,
        edge: &DirectedEdge,
        pred: &P,
        pred_opp_local_idx: u8,
        has_measured_speed: bool,
        internal_turn: InternalTurn,
        control: Option<ControlDelay>,
    ) -> Cost {
        let b = &self.base;
        match control {
            None => c.secs += osrm_car_turn_duration(edge, node, pred_opp_local_idx),
            // By movement, a controlled movement other than a U-turn: the control's delay
            // replaces the light penalty, the turn-angle time, and the turn costs by turn type
            // (which depend on the tile's driving side).
            // Shortest routes count only distance in their cost.
            Some(ControlDelay {
                mode: ControlDelayMode::ByMovement,
                movement,
                seconds,
            }) if movement != Movement::Reverse => {
                c.secs += seconds;
                if !b.shortest {
                    c.cost += seconds;
                }
                c.cost *= b.inv_distance_factor;
                return c;
            }
            // A U-turn by movement, and every movement straight through: the turn-angle time
            // and the turn costs stay, with the control's delay in place of the light penalty.
            Some(ControlDelay { seconds, .. }) => {
                #[expect(clippy::cast_possible_truncation, reason = "a small constant")]
                let light = if node.is_traffic_signal() {
                    TRAFFIC_LIGHT_PENALTY as f32
                } else {
                    0.0
                };
                c.secs += osrm_car_turn_duration(edge, node, pred_opp_local_idx) - light + seconds;
                if !b.shortest {
                    c.cost += seconds;
                }
            }
        }

        let stopimpact = stop_impact(edge, idx);
        let turntype = turn_type(edge, idx);
        if stopimpact > 0 && !b.shortest {
            let mut turn_cost =
                if edge.edge_to_right().contains(idx) && edge.edge_to_left().contains(idx) {
                    TC_CROSSING
                } else if node.drive_on_right() {
                    RIGHT_SIDE_TURN_COSTS[turntype as usize]
                } else {
                    LEFT_SIDE_TURN_COSTS[turntype as usize]
                };

            let edge_ramp = road_use(edge) == RoadUse::Ramp;
            let pred_ramp = pred.pred_use() == RoadUse::Ramp;
            if edge_ramp != pred_ramp {
                turn_cost += TC_RAMP;
                if edge.roundabout() {
                    turn_cost += TC_ROUNDABOUT;
                }
            }

            let mut seconds = turn_cost;
            let has_left = matches!(turntype, TurnType::Left | TurnType::SharpLeft);
            let has_right = matches!(turntype, TurnType::Right | TurnType::SharpRight);
            let has_reverse = turntype == TurnType::Reverse;
            let is_turn = has_left || has_right || has_reverse;
            let stopimpact = f32::from(stopimpact);
            if is_turn {
                seconds *= stopimpact;
            }
            DynamicCost::add_uturn_penalty(
                idx,
                node,
                edge,
                has_reverse,
                has_left,
                has_right,
                true,
                internal_turn,
                &mut seconds,
            );
            // Without measured speeds, add the stop impact and density factor.
            if !has_measured_speed {
                if !is_turn {
                    seconds *= stopimpact;
                }
                seconds *= TRANS_DENSITY_FACTOR[usize::from(node.density() & 0xf)];
            }
            c.cost += seconds;
        }

        // Account for the user preferring distance.
        c.cost *= b.inv_distance_factor;
        c
    }
}

impl Costing for AutoCost {
    #[inline]
    fn base(&self) -> &DynamicCost {
        &self.base
    }

    #[inline]
    fn base_mut(&mut self) -> &mut DynamicCost {
        &mut self.base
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
        let local = edge.local_edge_index();
        if self.rejects(
            true,
            edge,
            edge_id,
            tile,
            pred,
            has_bit(pred.restrictions(), local),
            pred.opp_local_idx() == local,
        ) {
            return false;
        }
        access.edge_destonly = edge.dest_only();
        self.base.evaluate_restrictions(
            self.base.access_mask,
            edge,
            tile,
            edge_id,
            time,
            access,
            pred.destonly(),
            |r| self.mode_allowed(r),
        )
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
        if self.rejects(
            false,
            opp_edge,
            opp_edge_id,
            tile,
            pred,
            opp_edge.restrictions().contains(pred.opp_local_idx()),
            pred.opp_local_idx() == edge.local_edge_index(),
        ) {
            return false;
        }
        access.edge_destonly = opp_edge.dest_only();
        self.base.evaluate_restrictions(
            self.base.access_mask,
            opp_edge,
            tile,
            opp_edge_id,
            time,
            access,
            pred.destonly(),
            |r| self.mode_allowed(r),
        )
    }

    #[inline]
    fn edge_cost<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<EdgeCostResult, CostingError> {
        self.edge_cost_inner(None, edge, edge_id, Some(edge_id), tile, time)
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
        self.edge_cost_inner(Some(start), edge, edge_id, Some(edge_id), tile, time)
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
        let full = self.edge_cost_inner(None, edge, edge_id, None, tile, time)?;
        Ok(partial_from_full(&self.base, full, factor_edge, start, end))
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
        self.transition_cost_at(edge, tile, node, pred, provider, edge_destonly, None)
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
        let idx = pred.opp_local_idx();
        let pred_view = LabelPred(pred);
        let c = self
            .base
            .base_transition_cost(node, edge, &pred_view, idx, edge_destonly, false);
        let control = if let Some(mode) = self.control_delays {
            let pred_id = pred.edge_id();
            let out_idx = edge.local_edge_index();
            // `tile` holds `edge`, so the node it leaves; the predecessor is usually there too.
            if tile.may_contain_id(pred_id) {
                let approach = tile
                    .get_directed_edge(pred_id)
                    .map_err(|_| CostingError::MissingEdge(pred_id))?;
                control_at_end(
                    mode,
                    self.control_scales.as_deref(),
                    self.speed_profile.as_deref(),
                    node,
                    approach,
                    out_idx,
                    tile,
                    provider,
                    seconds_of_week,
                )?
            } else {
                let approach = provider
                    .with_tile_containing(pred_id, |t| t.get_directed_edge(pred_id).cloned())?
                    .map_err(|_| CostingError::MissingEdge(pred_id))?;
                control_at_end(
                    mode,
                    self.control_scales.as_deref(),
                    self.speed_profile.as_deref(),
                    node,
                    &approach,
                    out_idx,
                    tile,
                    provider,
                    seconds_of_week,
                )?
            }
        } else {
            None
        };
        Ok(self.turn_cost(
            c,
            idx,
            node,
            edge,
            &pred_view,
            idx,
            pred.has_measured_speed(),
            pred.internal_turn(),
            control,
        ))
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
        self.transition_cost_reverse_at(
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
            None,
        )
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
        // Mainline names `opp_edge` "pred" and `opp_pred_edge` "edge" here.
        let c = self.base.base_transition_cost(
            node,
            opp_pred_edge,
            opp_edge,
            idx,
            pred.destonly(),
            opp_edge_destonly,
        );
        // In the direction of travel, `opp_edge` is the approach and `opp_pred_edge` leaves.
        let control = if let Some(mode) = self.control_delays {
            control_at_end(
                mode,
                self.control_scales.as_deref(),
                self.speed_profile.as_deref(),
                node,
                opp_edge,
                opp_pred_edge.local_edge_index(),
                tile,
                provider,
                seconds_of_week,
            )?
        } else {
            None
        };
        Ok(self.turn_cost(
            c,
            idx,
            node,
            opp_pred_edge,
            opp_edge,
            opp_edge.opposing_local_index(),
            has_measured_speed,
            internal_turn,
            control,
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
        let b = &self.base;
        // Closed edges are let through when the request filters closures per location instead
        // (or ignores them) and the caller doesn't rule them out, or when the costing doesn't
        // use the current flow at all. This asks the tile, not `is_closed`:
        // `filter_closures` already says whether the costing ignores closures.
        let allow_closures = (!b.filter_closures && !disallow.contains(DisallowMask::CLOSURE))
            || (b.flow_mask & CURRENT_FLOW_MASK) == 0;
        b.base_edge_filter(edge, disallow)
            && !edge.has_bss_connection()
            && (allow_closures || !tile_is_closed(tile, edge_id))
            && self.is_hov_allowed(edge)
    }

    #[inline]
    fn astar_cost_factor(&self) -> f32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "mainline's float * float(double)"
        )]
        let factor = speed_factor(self.base.top_speed) * self.base.min_linear_cost_factor as f32;
        factor
    }

    #[inline]
    fn allow_multi_pass(&self) -> bool {
        true
    }

    #[inline]
    fn travel_type(&self) -> u8 {
        // VehicleType::kCar
        0
    }

    /// The speed [`edge_cost`](Costing::edge_cost) costs the edge at, against its default
    /// speed: whatever makes the edge slower than that counts as congestion, the speed
    /// profile's priors included. A request's fixed speed is its own basis,
    /// and the top speed caps both, so neither reads as congestion.
    #[inline]
    fn congestion_speeds<T: GraphTile>(
        &self,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<Option<CongestionSpeeds>, CostingError> {
        let b = &self.base;
        let (kph, _) = self.speed_at(None, edge, edge_id, tile, time)?;
        let basis_kph = if b.fixed_speed == DISABLE_FIXED_SPEED {
            u32::from(edge.speed())
        } else {
            b.fixed_speed
        };
        Ok(Some(CongestionSpeeds {
            kph: kph.min(b.top_speed),
            basis_kph: basis_kph.min(b.top_speed),
        }))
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
        let Some(mode) = self.control_delays else {
            return Ok(None);
        };
        let control = control_at_end(
            mode,
            self.control_scales.as_deref(),
            self.speed_profile.as_deref(),
            node,
            approach,
            edge.local_edge_index(),
            tile,
            provider,
            seconds_of_week,
        )?;
        Ok(control.map(|control| control.seconds))
    }
}

/// The control delay `mode` charges for leaving `approach`'s end node over local edge
/// `out_idx`, if the node is controlled for the approach (see [`crate::control_delay`]),
/// times the approach's scale where `scales` lists it (see [`crate::control_scales`]).
/// The delay is the compiled-in table's, or where `profile` has a region with its own table
/// at the node, the region's (blended with the compiled-in one across the region's taper),
/// or where its grid has multipliers for the node's tiles, the compiled-in table's times
/// theirs (see [`SpeedProfile::control_delay`]).
///
/// `node` is the same intersection on the level the search is at;
/// its signal flag and the approach's flags rule out most nodes before any lookup.
/// The approach's end node is read from `tile` when it is there, otherwise through `provider`.
#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "the transition's inputs, as costing has them"
)]
fn control_at_end<T: GraphTile, P: GraphTileProvider>(
    mode: ControlDelayMode,
    scales: Option<&ControlScales>,
    profile: Option<&SpeedProfile>,
    node: &NodeInfo,
    approach: &DirectedEdge,
    out_idx: u8,
    tile: &T,
    provider: &P,
    seconds_of_week: Option<u32>,
) -> Result<Option<ControlDelay>, CostingError> {
    if !(node.is_traffic_signal() || approach.has_traffic_signal() || approach.has_stop_sign()) {
        return Ok(None);
    }
    let end = approach.end_node_id();
    // The movement, and where the node is if a regional table may apply.
    let (classified, at): (Option<ControlledMovement>, Option<NodePlace>) =
        if tile.may_contain_id(end) {
            let end_node = tile
                .get_node(end)
                .map_err(|_| CostingError::MissingNode(end))?;
            let m = controlled_movement(provider, tile, end_node, approach, out_idx)?;
            (m, m.and_then(|_| node_place(profile, tile, end_node)))
        } else {
            provider.with_tile_containing(end, |t| match t.get_node(end) {
                Ok(end_node) => controlled_movement(provider, t, end_node, approach, out_idx)
                    .map(|m| (m, m.and_then(|_| node_place(profile, t, end_node))))
                    .map_err(CostingError::from),
                Err(_) => Err(CostingError::MissingNode(end)),
            })??
        };
    let slot = DelaySlot::of_seconds_of_week(seconds_of_week);
    Ok(classified.map(|m| {
        // The compiled-in table's delay, or what the profile makes of it at the node.
        let delay = match profile {
            Some(p) => p.control_delay(at, mode, slot, m, seconds_of_week),
            None => mode.delay(&CONTROL_DELAYS, slot, m),
        };
        // Without scales the delay is the table's exactly (not times 1.0, which is the same).
        let seconds = scales.map_or(delay, |s| delay * s.scale(approach, seconds_of_week));
        ControlDelay {
            mode,
            movement: m.movement,
            seconds,
        }
    }))
}

/// A node's tile, and its longitude and latitude.
type NodePlace = (GraphId, (f64, f64));

/// Where a controlled node is, when `profile` may change its control delay (a regional table,
/// or the grid's multipliers); `None` otherwise, without reading the node's place.
#[inline]
fn node_place<T: GraphTile>(
    profile: Option<&SpeedProfile>,
    tile: &T,
    node: &NodeInfo,
) -> Option<NodePlace> {
    profile.filter(|p| p.places_controls()).map(|_| {
        let c = node.coordinate_f64(tile.header().sw_corner());
        (tile.graph_id(), (c.x, c.y))
    })
}

// OSRM's car turn durations (mainline's `sif/osrm_car_duration.h`).
const TURN_PENALTY: f64 = 7.5;
const UTURN_PENALTY: f64 = 20.0;
const TURN_BIAS: f64 = 1.075;
const TURN_BIAS_INV: f64 = 1.0 / TURN_BIAS;
/// The seconds auto costing adds for passing through a node with a traffic signal,
/// whatever the turn (mainline's `traffic_light_penalty`).
///
/// Public so that speed data with signal delay already in it
/// can take this off rather than count the light twice.
pub const TRAFFIC_LIGHT_PENALTY: f64 = 2.0;

/// Turn durations by turn degree (mainline's `lookup_table`).
fn turn_duration_table(right: bool) -> [f64; 360] {
    let mut durations = [0.0; 360];
    for (angle, duration) in durations.iter_mut().enumerate() {
        let angle = i32::try_from(angle).unwrap_or(0);
        let symmetric = f64::from(if angle > 180 { angle - 360 } else { angle });
        *duration = if symmetric >= 0.0 {
            TURN_PENALTY
                / (1.0
                    + (-((13.0 * if right { TURN_BIAS_INV } else { TURN_BIAS }) * symmetric
                        / 180.0
                        - 6.5 * if right { TURN_BIAS } else { TURN_BIAS_INV }))
                    .exp())
        } else {
            TURN_PENALTY
                / (1.0
                    + (-((13.0 * if right { TURN_BIAS } else { TURN_BIAS_INV }) * -symmetric
                        / 180.0
                        - 6.5 * if right { TURN_BIAS_INV } else { TURN_BIAS }))
                    .exp())
        };
    }
    durations
}

static LEFT_HAND_TURNS: LazyLock<[f64; 360]> = LazyLock::new(|| turn_duration_table(false));
static RIGHT_HAND_TURNS: LazyLock<[f64; 360]> = LazyLock::new(|| turn_duration_table(true));

/// Mainline's `Turn::GetType` for a turn degree.
fn turn_type_of_degree(degree: u32) -> TurnType {
    match degree % 360 {
        0..=10 | 350..=359 => TurnType::Straight,
        11..=44 => TurnType::SlightRight,
        45..=135 => TurnType::Right,
        136..=159 => TurnType::SharpRight,
        160..=200 => TurnType::Reverse,
        201..=224 => TurnType::SharpLeft,
        225..=315 => TurnType::Left,
        _ => TurnType::SlightLeft,
    }
}

/// Mainline's `OSRMCarTurnDuration`: a port of OSRM's car profile turn function,
/// with a traffic light penalty.
#[inline]
pub(crate) fn osrm_car_turn_duration(
    edge: &DirectedEdge,
    node: &NodeInfo,
    idx_pred_opp: u8,
) -> f32 {
    let mut turn_duration = if node.is_traffic_signal() {
        TRAFFIC_LIGHT_PENALTY
    } else {
        0.0
    };
    let in_heading = (u32::from(node.heading(idx_pred_opp).unwrap_or(0)) + 180) % 360;
    let out_heading = u32::from(node.heading(edge.local_edge_index()).unwrap_or(0));
    // Mainline's `GetTurnDegree`, in unsigned arithmetic.
    let turn_degree = (out_heading.wrapping_sub(in_heading).wrapping_add(360)) % 360;
    let is_u_turn = turn_type_of_degree(turn_degree) == TurnType::Reverse;
    if node.local_edge_count() > 2 || is_u_turn {
        let table = if node.drive_on_right() {
            &*RIGHT_HAND_TURNS
        } else {
            &*LEFT_HAND_TURNS
        };
        turn_duration += table[turn_degree as usize];
        if is_u_turn {
            turn_duration += UTURN_PENALTY;
        }
    }
    #[expect(clippy::cast_possible_truncation, reason = "mainline returns a float")]
    let duration = turn_duration as f32;
    duration
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_degrees_map_like_mainline() {
        assert_eq!(turn_type_of_degree(0), TurnType::Straight);
        assert_eq!(turn_type_of_degree(10), TurnType::Straight);
        assert_eq!(turn_type_of_degree(11), TurnType::SlightRight);
        assert_eq!(turn_type_of_degree(135), TurnType::Right);
        assert_eq!(turn_type_of_degree(136), TurnType::SharpRight);
        assert_eq!(turn_type_of_degree(160), TurnType::Reverse);
        assert_eq!(turn_type_of_degree(200), TurnType::Reverse);
        assert_eq!(turn_type_of_degree(201), TurnType::SharpLeft);
        assert_eq!(turn_type_of_degree(315), TurnType::Left);
        assert_eq!(turn_type_of_degree(349), TurnType::SlightLeft);
        assert_eq!(turn_type_of_degree(350), TurnType::Straight);
    }
}
