//! The manifest: which documents a fetcher publishes.
//!
//! The fetcher writes it at `<prefix>/manifest.json`, beside the documents,
//! so a conflator finds every provider's feeds without being configured for any:
//!
//! ```json
//! {"format": "valinor_live_traffic_manifest", "version": 1, "documents": [
//!   {"provider": "wsdot", "feed": "flow", "kind": "readings",
//!    "key": "wsdot/flow.json", "interval_s": 90}
//! ]}
//! ```
//!
//! A key is relative to the manifest's own location.
//! `interval_s` is how often the fetcher refreshes the document when all is well:
//! a reader gains nothing by asking more often, and may judge a document stale by it.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::document::Header;
use crate::providers::{FeedKind, Provider};

/// The value of [`Manifest::format`].
pub const MANIFEST_FORMAT: &str = "valinor_live_traffic_manifest";
/// The current [`Manifest::version`].
pub const MANIFEST_VERSION: u32 = 1;
/// The manifest's key, relative to the prefix the documents are published under.
pub const MANIFEST_KEY: &str = "manifest.json";

/// The documents a fetcher publishes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Always [`MANIFEST_FORMAT`].
    pub format: String,
    /// The version of this layout: [`MANIFEST_VERSION`]. Readers reject versions they don't know.
    pub version: u32,
    pub documents: Vec<ManifestDocument>,
}

/// One published document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestDocument {
    /// The document's `provider`.
    pub provider: String,
    /// The document's `feed`.
    pub feed: String,
    /// Which of the document's lists the feed fills.
    pub kind: FeedKind,
    /// Where the document is, relative to the manifest: `<provider>/<feed>.json`.
    pub key: String,
    /// How often the fetcher refreshes the document, in seconds.
    pub interval_s: u64,
}

/// Why a manifest can't be used.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    /// The bytes aren't a manifest's JSON.
    #[error("parse the live traffic manifest: {0}")]
    Json(String),
    /// [`Manifest::format`] isn't [`MANIFEST_FORMAT`].
    #[error("read a manifest whose format is {0:?}, not {MANIFEST_FORMAT:?}")]
    Format(String),
    /// [`Manifest::version`] isn't one this reader knows.
    #[error("read a version {0} manifest (this reader knows version {MANIFEST_VERSION})")]
    Version(u32),
}

/// The key of a provider's feed, relative to the prefix: `<provider>/<feed>.json`.
pub fn document_key(provider: &str, feed: &str) -> String {
    format!("{provider}/{feed}.json")
}

impl Manifest {
    /// The manifest of every feed of `providers`, in their order.
    pub fn of<'a>(providers: impl IntoIterator<Item = &'a dyn Provider>) -> Self {
        let documents = providers
            .into_iter()
            .flat_map(|provider| {
                provider.feeds().iter().map(|feed| ManifestDocument {
                    provider: provider.name().to_owned(),
                    feed: feed.name.to_owned(),
                    kind: feed.kind,
                    key: document_key(provider.name(), feed.name),
                    interval_s: feed.interval.as_secs(),
                })
            })
            .collect();
        Self {
            format: MANIFEST_FORMAT.to_owned(),
            version: MANIFEST_VERSION,
            documents,
        }
    }

    /// Reads a manifest from its JSON, checking its format and version.
    ///
    /// # Errors
    ///
    /// Fails if the bytes aren't a manifest's JSON, or name another format or version.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ManifestError> {
        let json = |error: serde_json::Error| ManifestError::Json(error.to_string());
        let header: Header = serde_json::from_slice(bytes).map_err(json)?;
        if header.format != MANIFEST_FORMAT {
            return Err(ManifestError::Format(header.format));
        }
        if header.version != MANIFEST_VERSION {
            return Err(ManifestError::Version(header.version));
        }
        serde_json::from_slice(bytes).map_err(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::odot::Odot;
    use crate::providers::wsdot::Wsdot;

    fn manifest() -> Manifest {
        let wsdot = Wsdot::new("code".to_owned());
        let odot = Odot::new("key".to_owned());
        Manifest::of([&wsdot as &dyn Provider, &odot])
    }

    #[test]
    fn lists_every_feed_of_every_provider() {
        insta::assert_json_snapshot!(manifest());
    }

    #[test]
    fn round_trips_through_its_json() {
        let manifest = manifest();
        let bytes = serde_json::to_vec(&manifest).expect("JSON");
        assert_eq!(Manifest::from_json(&bytes), Ok(manifest));
    }

    #[test]
    fn reads_the_documented_example() {
        let manifest = Manifest::from_json(
            br#"{"format":"valinor_live_traffic_manifest","version":1,"documents":[
                {"provider":"wsdot","feed":"flow","kind":"readings","key":"wsdot/flow.json",
                 "interval_s":60}]}"#,
        )
        .expect("a manifest");
        assert_eq!(
            manifest.documents,
            vec![ManifestDocument {
                provider: "wsdot".to_owned(),
                feed: "flow".to_owned(),
                kind: FeedKind::Readings,
                key: "wsdot/flow.json".to_owned(),
                interval_s: 60,
            }]
        );
    }

    #[test]
    fn rejects_what_it_does_not_know() {
        assert!(matches!(
            Manifest::from_json(b"[]"),
            Err(ManifestError::Json(_))
        ));
        assert!(matches!(
            Manifest::from_json(b"{}"),
            Err(ManifestError::Json(_))
        ));
        assert_eq!(
            Manifest::from_json(br#"{"format":"valinor_live_traffic","version":1,"documents":[]}"#),
            Err(ManifestError::Format("valinor_live_traffic".to_owned()))
        );
        // A later version is refused by its number, even though its documents wouldn't parse.
        assert_eq!(
            Manifest::from_json(
                br#"{"format":"valinor_live_traffic_manifest","version":2,"documents":"moved"}"#
            ),
            Err(ManifestError::Version(2))
        );
        assert!(matches!(
            Manifest::from_json(
                br#"{"format":"valinor_live_traffic_manifest","version":1,
                    "documents":[{"provider":"x","feed":"y","kind":"speeds","key":"k","interval_s":1}]}"#
            ),
            Err(ManifestError::Json(_))
        ));
    }

    #[test]
    fn keys_are_provider_then_feed() {
        assert_eq!(
            document_key("wsdot", "travel-times"),
            "wsdot/travel-times.json"
        );
    }
}
