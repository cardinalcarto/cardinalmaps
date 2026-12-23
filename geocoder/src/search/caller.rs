//! Adapted from OpenGeocode af53fce, src/http/server.rs (Apache-2.0).
//! See third_party/open-geocode.
//! OG's place ranker uses the caller's country and surrounding areas.
//! The HTTP server builds this context privately in caller_at. Use the
//! same reverse lookups and record IDs here, on the shared pack.
use anyhow::Result;
use open_geocode::{
    pack::Reader,
    record::Layer,
    reverse::{GeocodeOptions, PackReverseGeocoder},
    search::Caller,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

pub(super) struct Callers {
    reverse: PackReverseGeocoder,
    cache: Mutex<HashMap<[u64; 2], Arc<Caller>>>,
}

impl Callers {
    pub(super) fn new(pack: Arc<Reader>) -> Result<Self> {
        Ok(Self {
            reverse: PackReverseGeocoder::from_pack(pack)?,
            cache: Mutex::default(),
        })
    }

    pub(super) fn at(&self, pack: &Reader, focus: Option<[f64; 2]>) -> Result<Arc<Caller>> {
        let Some([lon, lat]) = focus else {
            return Ok(Arc::default());
        };
        let key = [lon.to_bits(), lat.to_bits()];
        let cache = || {
            self.cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if let Some(caller) = cache().get(&key) {
            return Ok(caller.clone());
        }

        let mut caller = Caller::default();
        for layer in [None, Some(Layer::Neighbourhood), Some(Layer::Locality)] {
            let options = GeocodeOptions {
                layer,
                ..GeocodeOptions::at(lon, lat)
            };
            let Some(hit) = self.reverse.reverse(options)?.result else {
                continue;
            };
            let boundary = hit
                .primary_record_id
                .map(|row| pack.boundary_context(row))
                .transpose()?
                .flatten();
            let parents = boundary.iter().flat_map(|context| {
                context
                    .admin_context
                    .entries()
                    .iter()
                    .map(|area| area.record_id)
            });
            for id in hit
                .primary_record_id
                .into_iter()
                .chain(parents)
                .chain(hit.evidence.context_record_ids)
            {
                if caller.country.is_none() {
                    caller.country = pack.country_code(id);
                }
                if !caller.areas.contains(&id) {
                    caller.areas.push(id);
                }
            }
        }
        let caller = Arc::new(caller);
        // Same bound as OG's HTTP caller cache. Never hold the lock
        // across a reverse lookup on a cold pack.
        let mut entries = cache();
        if entries.len() >= 4096 {
            entries.clear();
        }
        entries.insert(key, caller.clone());
        Ok(caller)
    }
}
