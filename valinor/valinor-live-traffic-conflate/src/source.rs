//! Where documents come from: an http(s) URL prefix, or a local directory.
//!
//! A source holds the manifest at `<prefix>/manifest.json` and each document at the key the
//! manifest gives it. The conflator asks for a document at most once per the manifest's
//! `interval_s` for it (the fetcher refreshes it no more often), with a conditional request
//! where the server gave a validator, so an unchanged document costs no transfer.

use core::time::Duration;
use std::path::PathBuf;
use std::time::Instant;
use thiserror::Error;
use valinor_live_traffic::{
    Document, DocumentError, MANIFEST_KEY, Manifest, ManifestDocument, ManifestError,
};

/// The largest body read, in bytes. A document is a few hundred kilobytes.
const MAX_BODY_BYTES: u64 = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the manifest is asked for again.
const MANIFEST_INTERVAL: Duration = Duration::from_secs(300);

/// Fetching from a source failed.
#[derive(Debug, Error)]
pub enum SourceError {
    #[error("read {path}: {source}")]
    File {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("fetch {url}: {source}")]
    Http {
        url: String,
        #[source]
        source: Box<ureq::Error>,
    },
    #[error("fetch {url}: status {status}")]
    Status { url: String, status: u16 },
    #[error("use the document key {0:?}: keys are relative paths without `..`")]
    Key(String),
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("use the document at {key}: it is {provider}/{feed}, not the manifest's {expected}")]
    WrongDocument {
        key: String,
        provider: String,
        feed: String,
        expected: String,
    },
}

/// The result of asking for something that may not have changed.
#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    Body {
        bytes: Vec<u8>,
        /// The server's validator for the body, for the next conditional request.
        etag: Option<String>,
    },
    /// The server says the body is the one `etag` names.
    NotModified,
}

/// A place documents are published.
pub enum Source {
    /// A directory laid out like the published prefix.
    Directory(PathBuf),
    /// An http(s) URL prefix, without a trailing slash.
    Http { prefix: String, agent: ureq::Agent },
}

impl Source {
    /// A source from what the command line gives: a URL prefix if it starts with `http://`
    /// or `https://`, else a directory.
    pub fn new(location: &str) -> Self {
        if location.starts_with("http://") || location.starts_with("https://") {
            let agent = ureq::Agent::config_builder()
                .timeout_global(Some(TIMEOUT))
                .timeout_connect(Some(CONNECT_TIMEOUT))
                .timeout_recv_response(Some(RESPONSE_TIMEOUT))
                .max_redirects(3)
                // Statuses are judged here: a 304 is an answer, not an error.
                .http_status_as_error(false)
                .user_agent(concat!(
                    "cardinal-live-traffic-conflate/",
                    env!("CARGO_PKG_VERSION")
                ))
                .build()
                .new_agent();
            Self::Http {
                prefix: location.trim_end_matches('/').to_owned(),
                agent,
            }
        } else {
            Self::Directory(PathBuf::from(location))
        }
    }

    /// Gets the object at a key, unless it is still the one `etag` names.
    ///
    /// # Errors
    ///
    /// Fails if the key isn't a plain relative path, or the object can't be read
    /// (a missing file, a timeout, a status other than 200 or 304, a body over the size limit).
    pub fn get(&self, key: &str, etag: Option<&str>) -> Result<Fetched, SourceError> {
        // Keys come from a manifest, which is remote data: they may not leave the prefix.
        let plain = !key.is_empty()
            && !key.starts_with('/')
            && !key.contains('\\')
            && key
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..");
        if !plain {
            return Err(SourceError::Key(key.to_owned()));
        }
        match self {
            Self::Directory(directory) => {
                let path = directory.join(key);
                match std::fs::read(&path) {
                    Ok(bytes) => Ok(Fetched::Body { bytes, etag: None }),
                    Err(source) => Err(SourceError::File { path, source }),
                }
            }
            Self::Http { prefix, agent } => {
                let url = format!("{prefix}/{key}");
                let http = |source: ureq::Error| SourceError::Http {
                    url: url.clone(),
                    source: Box::new(source),
                };
                let mut request = agent.get(&url);
                if let Some(etag) = etag {
                    request = request.header("If-None-Match", etag);
                }
                let mut response = request.call().map_err(http)?;
                match response.status().as_u16() {
                    200 => {
                        let etag = response
                            .headers()
                            .get("etag")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned);
                        let bytes = response
                            .body_mut()
                            .with_config()
                            .limit(MAX_BODY_BYTES)
                            .read_to_vec()
                            .map_err(http)?;
                        Ok(Fetched::Body { bytes, etag })
                    }
                    304 if etag.is_some() => Ok(Fetched::NotModified),
                    status => Err(SourceError::Status { url, status }),
                }
            }
        }
    }
}

/// A document of the manifest, as last fetched.
pub struct Feed {
    pub entry: ManifestDocument,
    /// The last document fetched, if any fetch succeeded.
    pub document: Option<Document>,
    etag: Option<String>,
    /// When the document was last asked for.
    asked: Option<Instant>,
    /// Whether the last request failed.
    pub failing: bool,
}

/// The manifest and its documents, kept up to date by polling.
pub struct Feeds {
    source: Source,
    documents: Vec<Feed>,
    manifest_asked: Option<Instant>,
}

impl Feeds {
    /// Nothing fetched yet.
    pub fn new(source: Source) -> Self {
        Self {
            source,
            documents: Vec::new(),
            manifest_asked: None,
        }
    }

    /// The documents, as last fetched.
    pub fn feeds(&self) -> &[Feed] {
        &self.documents
    }

    /// Fetches whatever is due: the manifest every few minutes,
    /// and each document at most once per its `interval_s`.
    ///
    /// A document that can't be fetched or read keeps the one before it
    /// (the conflator stops using it once it is too old), and is logged.
    /// Returns how many documents changed.
    ///
    /// # Errors
    ///
    /// Fails only if there is no manifest at all yet and it can't be fetched:
    /// later failures keep the last manifest.
    pub fn poll(&mut self) -> Result<usize, SourceError> {
        let now = Instant::now();
        let manifest_due = self
            .manifest_asked
            .is_none_or(|asked| now.duration_since(asked) >= MANIFEST_INTERVAL);
        if manifest_due {
            match self.fetch_manifest() {
                Ok(manifest) => {
                    self.manifest_asked = Some(now);
                    self.adopt(manifest);
                }
                Err(error) if self.manifest_asked.is_none() => return Err(error),
                Err(error) => {
                    self.manifest_asked = Some(now);
                    tracing::warn!("keeping the last manifest: failed to {error}");
                }
            }
        }
        let mut changed = 0;
        for feed in &mut self.documents {
            let interval = Duration::from_secs(feed.entry.interval_s);
            if feed
                .asked
                .is_some_and(|asked| now.duration_since(asked) < interval)
            {
                continue;
            }
            feed.asked = Some(now);
            match fetch_document(&self.source, &feed.entry, feed.etag.as_deref()) {
                Ok(Some((document, etag))) => {
                    feed.failing = false;
                    feed.etag = etag;
                    if feed.document.as_ref() != Some(&document) {
                        changed += 1;
                    }
                    feed.document = Some(document);
                }
                Ok(None) => feed.failing = false,
                Err(error) => {
                    feed.failing = true;
                    tracing::warn!(
                        "keeping the last {}/{} until it expires: failed to {error}",
                        feed.entry.provider,
                        feed.entry.feed
                    );
                }
            }
        }
        Ok(changed)
    }

    fn fetch_manifest(&self) -> Result<Manifest, SourceError> {
        match self.source.get(MANIFEST_KEY, None)? {
            Fetched::Body { bytes, .. } => Ok(Manifest::from_json(&bytes)?),
            // Not asked conditionally, so never answered so.
            Fetched::NotModified => Err(SourceError::Status {
                url: MANIFEST_KEY.to_owned(),
                status: 304,
            }),
        }
    }

    /// Takes a new manifest, keeping what was fetched for the documents it still lists.
    ///
    /// What was fetched under a key is kept only if the manifest still lists the key for the
    /// same provider, feed and kind: a document was checked against the entry it was fetched
    /// for, and a key moved to another feed starts afresh (its etag too, so that the next
    /// request fetches and checks the document again).
    fn adopt(&mut self, manifest: Manifest) {
        let mut old = core::mem::take(&mut self.documents);
        for entry in manifest.documents {
            let kept = old
                .iter()
                .position(|feed| {
                    feed.entry.key == entry.key
                        && feed.entry.provider == entry.provider
                        && feed.entry.feed == entry.feed
                        && feed.entry.kind == entry.kind
                })
                .map(|index| old.swap_remove(index));
            self.documents.push(match kept {
                Some(feed) => Feed { entry, ..feed },
                None => Feed {
                    entry,
                    document: None,
                    etag: None,
                    asked: None,
                    failing: false,
                },
            });
        }
    }
}

/// Fetches a document, or `None` if it hasn't changed.
fn fetch_document(
    source: &Source,
    entry: &ManifestDocument,
    etag: Option<&str>,
) -> Result<Option<(Document, Option<String>)>, SourceError> {
    match source.get(&entry.key, etag)? {
        Fetched::NotModified => Ok(None),
        Fetched::Body { bytes, etag } => {
            let document = Document::from_json(&bytes)?;
            if document.provider != entry.provider || document.feed != entry.feed {
                return Err(SourceError::WrongDocument {
                    key: entry.key.clone(),
                    provider: document.provider,
                    feed: document.feed,
                    expected: format!("{}/{}", entry.provider, entry.feed),
                });
            }
            Ok(Some((document, etag)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::thread;

    const MANIFEST: &str = r#"{"format":"valinor_live_traffic_manifest","version":1,"documents":[
        {"provider":"wsdot","feed":"flow","kind":"readings","key":"wsdot/flow.json","interval_s":60}]}"#;

    fn document(fetched_at: i64) -> String {
        serde_json::to_string(&Document::new("wsdot", "flow", fetched_at)).unwrap()
    }

    #[test]
    fn a_directory_serves_the_manifest_and_its_documents() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("wsdot")).unwrap();
        std::fs::write(dir.path().join("manifest.json"), MANIFEST).unwrap();
        std::fs::write(dir.path().join("wsdot/flow.json"), document(7)).unwrap();
        let mut feeds = Feeds::new(Source::new(dir.path().to_str().unwrap()));
        assert_eq!(feeds.poll().unwrap(), 1);
        assert_eq!(feeds.feeds().len(), 1);
        assert_eq!(feeds.feeds()[0].document.as_ref().unwrap().fetched_at, 7);

        // Within the document's interval, it isn't read again.
        std::fs::write(dir.path().join("wsdot/flow.json"), document(8)).unwrap();
        assert_eq!(feeds.poll().unwrap(), 0);
        assert_eq!(feeds.feeds()[0].document.as_ref().unwrap().fetched_at, 7);
    }

    #[test]
    fn a_missing_manifest_is_an_error_and_a_missing_document_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let mut feeds = Feeds::new(Source::new(dir.path().to_str().unwrap()));
        assert!(matches!(feeds.poll(), Err(SourceError::File { .. })));
        std::fs::write(dir.path().join("manifest.json"), MANIFEST).unwrap();
        assert_eq!(feeds.poll().unwrap(), 0);
        assert!(feeds.feeds()[0].document.is_none());
        assert!(feeds.feeds()[0].failing);
    }

    #[test]
    fn a_new_manifest_keeps_a_document_only_for_the_same_feed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("wsdot")).unwrap();
        std::fs::write(dir.path().join("manifest.json"), MANIFEST).unwrap();
        std::fs::write(dir.path().join("wsdot/flow.json"), document(7)).unwrap();
        let mut feeds = Feeds::new(Source::new(dir.path().to_str().unwrap()));
        assert_eq!(feeds.poll().unwrap(), 1);
        let manifest = |provider: &str, feed: &str, kind: &str, interval_s: u64| {
            Manifest::from_json(
                format!(
                    r#"{{"format":"valinor_live_traffic_manifest","version":1,"documents":[
                    {{"provider":"{provider}","feed":"{feed}","kind":"{kind}",
                    "key":"wsdot/flow.json","interval_s":{interval_s}}}]}}"#
                )
                .as_bytes(),
            )
            .unwrap()
        };
        let kept = |feeds: &Feeds| {
            let feed = &feeds.feeds()[0];
            [
                feed.document.is_some(),
                feed.asked.is_some(),
                feed.entry.interval_s == 120,
            ]
        };

        // The same feed, refreshed less often: what was fetched is kept.
        feeds.adopt(manifest("wsdot", "flow", "readings", 120));
        assert_eq!(kept(&feeds), [true, true, true]);
        // The key under another feed, kind or provider: nothing is.
        for (provider, feed, kind) in [
            ("wsdot", "alerts", "readings"),
            ("wsdot", "flow", "events"),
            ("odot", "flow", "readings"),
        ] {
            feeds.adopt(manifest("wsdot", "flow", "readings", 120));
            feeds.documents[0].document = Some(Document::new("wsdot", "flow", 7));
            feeds.documents[0].etag = Some("\"7\"".to_owned());
            feeds.documents[0].asked = Some(Instant::now());
            feeds.adopt(manifest(provider, feed, kind, 120));
            assert_eq!(
                kept(&feeds),
                [false, false, true],
                "{provider}/{feed} {kind}"
            );
            assert!(feeds.feeds()[0].etag.is_none());
        }
    }

    #[test]
    fn a_document_under_the_wrong_key_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("wsdot")).unwrap();
        std::fs::write(dir.path().join("manifest.json"), MANIFEST).unwrap();
        let other = serde_json::to_string(&Document::new("wsdot", "alerts", 7)).unwrap();
        std::fs::write(dir.path().join("wsdot/flow.json"), other).unwrap();
        let mut feeds = Feeds::new(Source::new(dir.path().to_str().unwrap()));
        assert_eq!(feeds.poll().unwrap(), 0);
        assert!(feeds.feeds()[0].document.is_none());
    }

    #[test]
    fn keys_may_not_leave_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let source = Source::new(dir.path().to_str().unwrap());
        for key in [
            "../secret",
            "/etc/passwd",
            "a/../../b",
            "",
            "a//b",
            "a\\b",
            "./a",
        ] {
            assert!(
                matches!(source.get(key, None), Err(SourceError::Key(_))),
                "{key}"
            );
        }
    }

    /// Serves canned responses, one connection each, and returns the requests it got.
    fn serve(responses: Vec<String>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                requests.push(String::from_utf8_lossy(&request).into_owned());
                stream.write_all(response.as_bytes()).unwrap();
            }
            requests
        });
        (address, handle)
    }

    fn response(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn http_requests_are_named_and_conditional() {
        let (address, server) = serve(vec![
            response("200 OK", "ETag: \"v1\"\r\n", "hello"),
            response("304 Not Modified", "", ""),
            response("500 Internal Server Error", "", "no"),
        ]);
        let source = Source::new(&format!("{address}/prefix/"));
        assert_eq!(
            source.get("wsdot/flow.json", None).unwrap(),
            Fetched::Body {
                bytes: b"hello".to_vec(),
                etag: Some("\"v1\"".to_owned())
            }
        );
        assert_eq!(
            source.get("wsdot/flow.json", Some("\"v1\"")).unwrap(),
            Fetched::NotModified
        );
        assert!(matches!(
            source.get("wsdot/flow.json", None),
            Err(SourceError::Status { status: 500, .. })
        ));
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /prefix/wsdot/flow.json HTTP/1.1\r\n"));
        let lower = requests[0].to_ascii_lowercase();
        let agent = concat!(
            "user-agent: cardinal-live-traffic-conflate/",
            env!("CARGO_PKG_VERSION"),
            "\r\n"
        );
        assert!(lower.contains(agent), "{lower}");
        assert!(!lower.contains("if-none-match"));
        assert!(
            requests[1]
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1\"\r\n")
        );
    }
}
