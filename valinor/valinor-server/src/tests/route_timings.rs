//! End-to-end route timings on a shared router, excluding HTTP and startup.
//!
//! ```shell
//! VALINOR_PLANET_TILES=/path/to/tiles.tar VALINOR_SPEED_PROFILE=/path/to/priors.sqfs \
//!   cargo test --release -p valinor-server long_route_timings -- --ignored --nocapture
//! ```
//!
//! Omit the profile to measure routing without historical traffic.
//! The first request may fault pages in. Later requests share the same tiles and workspaces.

use core::num::NonZeroUsize;
use serde_json::json;
use std::env;
use std::sync::Arc;
use std::thread;
use std::time::Instant;
use valinor_router::{Router, RouterConfig};

use crate::profile_source::{self, Fetcher, Location};

#[test]
#[ignore = "timing test requiring planet tiles and a release build"]
fn long_route_timings() {
    let tiles = env::var_os("VALINOR_PLANET_TILES").expect("set VALINOR_PLANET_TILES");
    let mut config = RouterConfig::default();
    config.loki.service_limits.max_alternates = 10;
    config.loki.service_defaults.minimum_reachability = 250;
    config.loki.service_limits.max_reachability = 250;
    config.workspaces = NonZeroUsize::new(4).unwrap();
    if let Some(path) = env::var_os("VALINOR_SPEED_PROFILE") {
        let profile = profile_source::load(&Location::Path(path.into()), &Fetcher::new(1 << 28))
            .expect("load the speed profile");
        config
            .thor
            .speed_profile
            .store(Some(Arc::new(profile.profile)));
    }
    let router = Router::open(config, &[tiles]).unwrap();
    for (name, lat, lon, alternates) in [
        ("Seattle", 47.668, -122.38, 3),
        ("Spokane", 47.6588, -117.426, 3),
        ("San Francisco", 37.775, -122.418, 3),
        ("New York", 40.725, -73.996, 3),
        ("New York", 40.725, -73.996, 10),
    ] {
        let body = serde_json::to_vec(&json!({
            "locations": [{"lat": 47.6062, "lon": -122.3321}, {"lat": lat, "lon": lon}],
            "costing": "auto", "alternates": alternates, "prioritize_bidirectional": true,
            "date_time": {"type": 1, "value": "2026-12-09T17:30"},
            "format": "osrm", "valinor_leg_details": true,
            "voice_instructions": true, "banner_instructions": true,
            "filters": {"action": "include", "attributes": [
                "shape_attributes.speed", "shape_attributes.speed_limit", "shape_attributes.time",
                "shape_attributes.length", "shape_attributes.congestion"
            ]}
        }))
        .unwrap();
        let start = Instant::now();
        let reference = router.route(&body);
        let first = start.elapsed();
        assert!(
            reference.status.is_success(),
            "{name}: {}",
            reference.status
        );
        let timed = || {
            let start = Instant::now();
            let answer = router.route(&body);
            let elapsed = start.elapsed();
            assert!(answer == reference, "unstable response for {name}");
            elapsed
        };
        let mut warm = core::array::from_fn::<_, 5, _>(|_| timed());
        warm.sort_unstable();
        let start = Instant::now();
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(timed);
            }
        });
        println!(
            "Seattle to {name}, {alternates} alternates requested: first {first:?}, \
             warm median {:?}, four concurrent requests in {:?}",
            warm[2],
            start.elapsed()
        );
    }
}
