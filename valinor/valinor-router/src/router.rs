//! The stage chain in one process: what mainline's whole server does for a request.

use crate::config::RouterConfig;
use crate::pool::WorkspacePool;
use crate::tiles::{OpenError, TileSets};
use http::{Method, StatusCode};
use illuvatar::Odin;
use self_cell::self_cell;
use std::path::Path;
use valhalla_graphtile::graph_tile::BuildId;
use valhalla_graphtile::tile_provider::GraphTileProviderError;
use valhalla_proto::Api;
use valhalla_proto::options::Action;
use valhalla_response::{ERROR_CONTENT_TYPE, ErrorCode, ValhallaError};
use valinor_loki::{ConnectivityMap, HttpOutcome, Loki, handle_request_at};
use valinor_meili::Workspace as MeiliWorkspace;
use valinor_thor::Thor;
use valinor_tyr::front::HttpRequest;
use valinor_tyr::tyr::{self, GPX_CONTENT_DISPOSITION, GPX_CONTENT_TYPE, Response};

/// A response, as mainline's server sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// The status: 200, or the error's status.
    pub status: StatusCode,
    /// The `Content-Type`.
    pub content_type: &'static str,
    /// The `Content-Disposition`, which mainline sends only for GPX (an attachment).
    pub content_disposition: Option<&'static str>,
    /// The body.
    pub body: Vec<u8>,
}

impl HttpResponse {
    fn ok(response: Response) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: response.content_type,
            content_disposition: (response.content_type == GPX_CONTENT_TYPE)
                .then_some(GPX_CONTENT_DISPOSITION),
            body: response.body,
        }
    }

    /// An error, serialized from the request as it was when it failed
    /// (its format picks the body), as mainline's workers serialize errors.
    fn error(error: &ValhallaError, api: &mut Api) -> Self {
        Self {
            status: error.http_status(),
            content_type: ERROR_CONTENT_TYPE,
            content_disposition: None,
            body: error.serialize(api),
        }
    }
}

/// A request was interrupted, so there is no response to send
/// (as mainline's workers send nothing for an interrupted request).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("handle the request: it was interrupted")]
pub struct Interrupted;

/// Loki and Thor, borrowing the tile sets the router owns.
struct Stages<'a> {
    loki: Loki<&'a TileSets>,
    thor: Thor<&'a TileSets>,
}

self_cell!(
    /// The tile sets and the stages that borrow them.
    ///
    /// The stages read tiles through plain references (see [`crate::tiles::TileRef`]),
    /// so they borrow the sets rather than share them through an `Arc`.
    struct Chain {
        owner: TileSets,
        #[covariant]
        dependent: Stages,
    }
);

/// Valhalla's whole server in one process: the front, Loki, Thor, Odin, and Tyr.
///
/// It is [`Send`] and [`Sync`]: one router serves every thread.
/// Each request runs on its caller's thread; Loki, Odin, and Tyr hold nothing per request,
/// and path searches and map matches take a workspace from a bounded pool
/// (see [`RouterConfig::workspaces`]).
pub struct Router {
    chain: Chain,
    odin: Odin,
    workspaces: WorkspacePool,
    /// Map matching's workspaces, as many as path search's.
    match_workspaces: WorkspacePool<MeiliWorkspace>,
}

impl Router {
    /// Opens a router over tile sets: mainline `build_extract` tarballs or tile directories,
    /// which serve as one tile set (any of them can supply a tile).
    ///
    /// The sets must come from one build; see [`crate::tiles`] for the check.
    /// # Errors
    ///
    /// See [`OpenError`].
    pub fn open<P: AsRef<Path>>(config: RouterConfig, tile_sets: &[P]) -> Result<Self, OpenError> {
        Self::open_for_build(config, tile_sets, None)
    }

    /// [`Router::open`], for tiles of a known build (see [`TileSets::open_for_build`]):
    /// a tile directory may have no tiles yet.
    ///
    /// # Errors
    ///
    /// See [`OpenError`].
    pub fn open_for_build<P: AsRef<Path>>(
        config: RouterConfig,
        tile_sets: &[P],
        build: Option<BuildId>,
    ) -> Result<Self, OpenError> {
        Self::open_with_traffic(config, tile_sets, build, None)
    }

    /// [`Router::open_for_build`], with a live traffic extract (if one is given)
    /// for live speeds and closures: a mainline traffic extract made for these tiles,
    /// which another process updates in place (see [`TileSets::with_traffic`]).
    /// [`RouterConfig::traffic_max_age_secs`] applies to it.
    ///
    /// Without an extract nothing reads live traffic, whatever the config names.
    ///
    /// # Errors
    ///
    /// See [`OpenError`].
    pub fn open_with_traffic<P: AsRef<Path>>(
        config: RouterConfig,
        tile_sets: &[P],
        build: Option<BuildId>,
        traffic_extract: Option<&Path>,
    ) -> Result<Self, OpenError> {
        let mut sets = TileSets::open_for_build(tile_sets, build)?;
        if let Some(traffic) = traffic_extract {
            sets = sets.with_traffic(traffic, config.traffic_max_age_secs)?;
        }
        let connectivity = ConnectivityMap::new(sets.tile_ids());
        let last_modified = sets.last_modified();
        let live_traffic = sets.has_live_traffic();
        let retention = config.thor.retention;
        let control_delays = config.control_delays;
        let (loki, thor) = (config.loki, config.thor);
        let chain = Chain::new(sets, |sets| Stages {
            loki: Loki::new(loki, sets, Some(connectivity))
                .with_tileset_last_modified(last_modified)
                .with_live_traffic(live_traffic)
                .with_control_delays(control_delays),
            thor: Thor::new(thor, sets),
        });
        Ok(Self {
            chain,
            odin: config.odin,
            workspaces: WorkspacePool::new(config.workspaces.get(), retention),
            match_workspaces: WorkspacePool::new(config.workspaces.get(), ()),
        })
    }

    /// The tile sets.
    #[inline]
    pub fn tiles(&self) -> &TileSets {
        self.chain.borrow_owner()
    }

    /// Makes tiles that arrived in the tile directories since the router was opened
    /// (or last refreshed) available to routes: [`TileSets::refresh`],
    /// then Loki's connectivity map rebuilt over the tiles there now,
    /// so that a location in a new tile isn't refused as unconnected (error 170).
    ///
    /// Call it once new tile files are in place. It is safe while requests run;
    /// a request that is running may or may not see the new tiles.
    ///
    /// # Performance
    ///
    /// This reads every directory of the tile directories (but opens no tiles).
    ///
    /// # Errors
    ///
    /// Fails if a tile directory can't be read; the tiles are refreshed anyway,
    /// and the old connectivity map stays.
    pub fn refresh_tiles(&self) -> Result<(), GraphTileProviderError> {
        let tiles = self.tiles();
        tiles.refresh();
        let connectivity = ConnectivityMap::new(tiles.current_tile_ids()?);
        self.chain
            .borrow_dependent()
            .loki
            .replace_connectivity(connectivity);
        Ok(())
    }

    /// Answers a `route` request body (Valhalla JSON, as Ferrostar's request generator makes it),
    /// as `POST /route` would.
    pub fn route(&self, body: &[u8]) -> HttpResponse {
        self.post(b"/route", body)
    }

    /// Answers a `trace_route` request body (Valhalla JSON: a trace to map match into a route),
    /// as `POST /trace_route` would.
    pub fn trace_route(&self, body: &[u8]) -> HttpResponse {
        self.post(b"/trace_route", body)
    }

    /// Answers a `trace_attributes` request body (Valhalla JSON: a trace to map match,
    /// answered with the matched edges' and points' attributes),
    /// as `POST /trace_attributes` would.
    pub fn trace_attributes(&self, body: &[u8]) -> HttpResponse {
        self.post(b"/trace_attributes", body)
    }

    /// Answers a Valhalla JSON body as a `POST` to `target` would.
    fn post(&self, target: &[u8], body: &[u8]) -> HttpResponse {
        self.handle(&HttpRequest {
            method: &Method::POST,
            target,
            content_type: Some(b"application/json"),
            body,
        })
    }

    /// Answers an HTTP request as mainline's server does: every action Loki and Thor serve,
    /// and mainline's errors for the rest (in the request's format).
    pub fn handle(&self, request: &HttpRequest<'_>) -> HttpResponse {
        match self.handle_interruptible(request, &|| false) {
            Ok(response) => response,
            // `never` never interrupts.
            Err(Interrupted) => HttpResponse::error(
                &ValhallaError::new(ErrorCode::ThorUnknown),
                &mut Api::default(),
            ),
        }
    }

    /// [`Router::handle`], giving up when `interrupt` returns true.
    ///
    /// Path search checks it every 5000 iterations, map matching before and after its
    /// candidate search, and trip building before each leg, as mainline checks its interrupt;
    /// location search and narration (which take milliseconds) don't.
    ///
    /// # Errors
    ///
    /// [`Interrupted`] if the request was interrupted: there is nothing to send.
    pub fn handle_interruptible(
        &self,
        request: &HttpRequest<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<HttpResponse, Interrupted> {
        self.handle_at(request, interrupt, jiff::Timestamp::now())
    }

    /// [`Router::handle_interruptible`] at a time: what "now" is for the request's times,
    /// for live traffic's fading, and for the age of traffic tiles.
    pub(crate) fn handle_at(
        &self,
        request: &HttpRequest<'_>,
        interrupt: &dyn Fn() -> bool,
        now: jiff::Timestamp,
    ) -> Result<HttpResponse, Interrupted> {
        // Traffic tiles' ages are measured from the request's start (if a maximum age is set).
        self.tiles()
            .set_now(u64::try_from(now.as_second()).unwrap_or(0));
        match handle_request_at(&self.chain.borrow_dependent().loki, request, now) {
            HttpOutcome::Forward(mut api) => self.thor_and_odin(&mut api, interrupt, now),
            HttpOutcome::Respond {
                content_type, body, ..
            } => Ok(HttpResponse::ok(Response { content_type, body })),
            HttpOutcome::Error { error, mut api } => Ok(HttpResponse::error(&error, &mut api)),
        }
    }

    /// Thor's worker (`thor_worker_t::work`), then Odin's (`odin_worker_t::work`).
    fn thor_and_odin(
        &self,
        api: &mut Api,
        interrupt: &dyn Fn() -> bool,
        now: jiff::Timestamp,
    ) -> Result<HttpResponse, Interrupted> {
        if interrupt() {
            return Err(Interrupted);
        }
        let action = api.options.as_ref().map_or(0, |o| o.action);
        match Action::try_from(action) {
            Ok(Action::Route) => {
                if let Err(error) = self.path_and_trip(api, interrupt, now) {
                    if interrupt() {
                        return Err(Interrupted);
                    }
                    return Ok(HttpResponse::error(&error, api));
                }
                let response = self
                    .odin
                    .narrate(api)
                    .and_then(|()| tyr::serialize_directions(api));
                Ok(match response {
                    Ok(response) => HttpResponse::ok(response),
                    Err(error) => HttpResponse::error(&error, api),
                })
            }
            Ok(Action::TraceRoute) => {
                let result = {
                    let mut workspace = self.match_workspaces.take();
                    self.chain
                        .borrow_dependent()
                        .thor
                        .trace_route_interruptible(workspace.get(), api, now, interrupt)
                };
                if let Err(error) = result {
                    if interrupt() {
                        return Err(Interrupted);
                    }
                    return Ok(HttpResponse::error(&error, api));
                }
                let response = self
                    .odin
                    .narrate(api)
                    .and_then(|()| tyr::serialize_directions(api));
                Ok(match response {
                    Ok(response) => HttpResponse::ok(response),
                    Err(error) => HttpResponse::error(&error, api),
                })
            }
            // Thor answers trace_attributes itself, as mainline's does.
            Ok(Action::TraceAttributes) => {
                let result = {
                    let mut workspace = self.match_workspaces.take();
                    self.chain
                        .borrow_dependent()
                        .thor
                        .trace_attributes_interruptible(workspace.get(), api, now, interrupt)
                };
                match result {
                    Ok(response) => Ok(HttpResponse::ok(response)),
                    Err(_) if interrupt() => Err(Interrupted),
                    Err(error) => Ok(HttpResponse::error(&error, api)),
                }
            }
            // Thor passes status on to Odin, which serializes it.
            Ok(Action::Status) => Ok(match tyr::serialize_status(api) {
                Ok(response) => HttpResponse::ok(response),
                Err(error) => HttpResponse::error(&error, api),
            }),
            // Mainline's Thor serves these too; 107 is its code for an action
            // it means to support (here: what Valinor doesn't have yet).
            Ok(
                Action::OptimizedRoute
                | Action::SourcesToTargets
                | Action::Isochrone
                | Action::Expansion
                | Action::Centroid,
            ) => Ok(HttpResponse::error(&ErrorCode::NotImplemented.into(), api)),
            // `thor_worker_t::work`: "this should never happen" (Loki forwards nothing else).
            _ => Ok(HttpResponse::error(
                &ErrorCode::ThorUnknownAction.into(),
                api,
            )),
        }
    }

    /// Path search, then trip building, with a workspace from the pool.
    fn path_and_trip(
        &self,
        api: &mut Api,
        interrupt: &dyn Fn() -> bool,
        now: jiff::Timestamp,
    ) -> Result<(), ValhallaError> {
        let thor = &self.chain.borrow_dependent().thor;
        let paths = {
            let mut workspace = self.workspaces.take();
            thor.route_interruptible(workspace.get(), api, now, interrupt)?
        };
        // The workspace is back in the pool: trip building doesn't search.
        thor.build_trip_interruptible(api, &paths, now, interrupt)
    }
}

#[cfg(test)]
mod tests;
