//! Where documents are published: an S3-compatible bucket, or a directory.
//!
//! Both replace an object whole, so a reader never sees part of a document:
//! S3 by its nature, the directory by writing a temporary file and renaming it.

use core::time::Duration;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;

use rusty_s3::{Bucket, BucketError, Credentials, S3Action, UrlStyle};
use thiserror::Error;
use url::Url;

use crate::upstream;

/// How long a signed request stays valid: far longer than a request may take,
/// with room for a clock that is a little off.
const SIGNED_FOR: Duration = Duration::from_mins(5);
/// How much of an error response is read, looking for S3's error code.
const ERROR_BODY_BYTES: u64 = 4096;

/// Why an object wasn't written. Never holds a URL: a signed one carries its signature.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SinkError {
    /// The file couldn't be written.
    #[error("write the file: {0}")]
    File(io::ErrorKind),
    /// The request didn't complete; the kind is one of a fixed few (`timeout`, `connect`).
    #[error("send the object to storage: {0}")]
    Transport(&'static str),
    /// The store refused the object. `code` is S3's error code, if the response named one.
    #[error("store the object: HTTP {status} {code}")]
    Status { status: u16, code: String },
}

impl SinkError {
    /// The HTTP status, if the store answered.
    pub const fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            Self::File(_) | Self::Transport(_) => None,
        }
    }
}

/// Somewhere objects are written.
pub trait Sink: Send + Sync {
    /// Writes `body` as the JSON object at `key`, replacing any object there,
    /// with the time its content was fetched (Unix seconds) beside it where the store can.
    ///
    /// # Errors
    ///
    /// If the object may not have been written. The object there before is then intact.
    fn put(&self, key: &str, body: &[u8], fetched_at: i64) -> Result<(), SinkError>;
}

/// A directory: each key is a file under it.
///
/// For development machines, and for trying the fetcher without a bucket.
/// The fetch time isn't stored beside the file: it is in the document.
pub struct Directory {
    root: PathBuf,
}

impl Directory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl Sink for Directory {
    fn put(&self, key: &str, body: &[u8], _fetched_at: i64) -> Result<(), SinkError> {
        let file = |error: io::Error| SinkError::File(error.kind());
        let path = self.root.join(key);
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(SinkError::File(io::ErrorKind::InvalidInput));
        };
        fs::create_dir_all(parent).map_err(file)?;
        // In the same directory, so the rename is within one filesystem, and atomic.
        // Named for this process, so two fetchers pointed at one directory by mistake
        // don't write into each other's file.
        let mut temporary = name.to_os_string();
        temporary.push(format!(".tmp-{}", process::id()));
        let temporary = parent.join(temporary);
        let written = write_then_rename(&temporary, &path, body);
        if written.is_err() {
            // Best effort: the failure being reported is the one that matters.
            let _ = fs::remove_file(&temporary);
        }
        written.map_err(file)
    }
}

fn write_then_rename(temporary: &Path, path: &Path, body: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(temporary)?;
    file.write_all(body)?;
    // Without this, a crash soon after the rename could leave an empty file under the
    // final name on some filesystems.
    file.sync_all()?;
    drop(file);
    fs::rename(temporary, path)
}

/// How a bucket is named in its URLs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum BucketUrlStyle {
    /// `https://endpoint/bucket/key`.
    Path,
    /// `https://bucket.endpoint/key`.
    VirtualHost,
}

/// An S3-compatible bucket, written with presigned `PUT` requests.
pub struct S3 {
    bucket: Bucket,
    credentials: Credentials,
    agent: ureq::Agent,
}

impl S3 {
    /// A sink writing to `bucket` at `endpoint` (`https://...`, or `http://...` for a local
    /// test server).
    ///
    /// # Errors
    ///
    /// If the endpoint and bucket can't make a URL.
    pub fn new(
        endpoint: Url,
        style: BucketUrlStyle,
        bucket: String,
        region: String,
        credentials: Credentials,
    ) -> Result<Self, BucketError> {
        let style = match style {
            BucketUrlStyle::Path => UrlStyle::Path,
            BucketUrlStyle::VirtualHost => UrlStyle::VirtualHost,
        };
        Ok(Self {
            bucket: Bucket::new(endpoint, style, bucket, region)?,
            credentials,
            agent: upstream::agent(),
        })
    }
}

impl Sink for S3 {
    fn put(&self, key: &str, body: &[u8], fetched_at: i64) -> Result<(), SinkError> {
        let fetched_at = fetched_at.to_string();
        let mut action = self.bucket.put_object(Some(&self.credentials), key);
        // Every x-amz-* header of the request must be signed.
        action
            .headers_mut()
            .insert("x-amz-meta-fetched-at", fetched_at.as_str());
        let url = action.sign(SIGNED_FOR);
        let mut response = self
            .agent
            .put(url.as_str())
            .header("x-amz-meta-fetched-at", &fetched_at)
            .header("content-type", "application/json")
            // Readers revalidate every time: a stale document must never pass for a fresh one.
            .header("cache-control", "no-cache")
            .send(body)
            .map_err(|error| SinkError::Transport(upstream::kind(&error)))?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(());
        }
        // S3's error body names a code (`AccessDenied`). Only the code is kept:
        // the rest can repeat the key id and the string that was signed.
        let body = response
            .body_mut()
            .with_config()
            .limit(ERROR_BODY_BYTES)
            .read_to_string()
            .unwrap_or_default();
        Err(SinkError::Status {
            status,
            code: error_code(&body),
        })
    }
}

/// The `<Code>` of an S3 error response, if it has a plain one.
fn error_code(body: &str) -> String {
    body.split_once("<Code>")
        .and_then(|(_, rest)| rest.split_once("</Code>"))
        .map(|(code, _)| code)
        .filter(|code| code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("")
        .to_owned()
}

#[cfg(test)]
pub mod testing {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::*;

    /// A sink in memory: every object written, by key, with its fetch time.
    #[derive(Default)]
    pub struct Memory {
        objects: Mutex<BTreeMap<String, (Vec<u8>, i64)>>,
        puts: Mutex<usize>,
        failures: Mutex<usize>,
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    impl Memory {
        /// Makes the next `n` writes fail.
        pub fn fail_next(&self, n: usize) {
            *lock(&self.failures) = n;
        }

        pub fn object(&self, key: &str) -> Option<(Vec<u8>, i64)> {
            lock(&self.objects).get(key).cloned()
        }

        pub fn keys(&self) -> Vec<String> {
            lock(&self.objects).keys().cloned().collect()
        }

        /// How many writes were tried, failed ones included.
        pub fn puts(&self) -> usize {
            *lock(&self.puts)
        }
    }

    impl Sink for Memory {
        fn put(&self, key: &str, body: &[u8], fetched_at: i64) -> Result<(), SinkError> {
            *lock(&self.puts) += 1;
            let mut failures = lock(&self.failures);
            if *failures > 0 {
                *failures -= 1;
                return Err(SinkError::Status {
                    status: 503,
                    code: "SlowDown".to_owned(),
                });
            }
            lock(&self.objects).insert(key.to_owned(), (body.to_vec(), fetched_at));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    #[test]
    fn a_directory_holds_each_key_as_a_file_and_leaves_no_temporary() {
        let root = tempfile::tempdir().expect("a directory");
        let sink = Directory::new(root.path().join("not/yet/there"));
        sink.put("live-traffic/wsdot/flow.json", b"{\"a\":1}", 1)
            .expect("written");
        sink.put("live-traffic/wsdot/flow.json", b"{\"a\":2}", 2)
            .expect("replaced");
        sink.put("live-traffic/manifest.json", b"{}", 3)
            .expect("written");
        let directory = root.path().join("not/yet/there/live-traffic");
        assert_eq!(
            fs::read(directory.join("wsdot/flow.json")).expect("the file"),
            b"{\"a\":2}"
        );
        assert_eq!(
            fs::read(directory.join("manifest.json")).expect("the file"),
            b"{}"
        );
        let names = |path: &Path| -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(path)
                .expect("a directory")
                .map(|entry| {
                    entry
                        .expect("an entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&directory), vec!["manifest.json", "wsdot"]);
        assert_eq!(names(&directory.join("wsdot")), vec!["flow.json"]);
    }

    #[test]
    fn a_directory_that_cannot_be_written_fails_and_keeps_what_was_there() {
        let root = tempfile::tempdir().expect("a directory");
        let sink = Directory::new(root.path().to_path_buf());
        sink.put("wsdot/flow.json", b"old", 1).expect("written");
        // A directory where the file should go: the rename can't replace it.
        fs::create_dir_all(root.path().join("wsdot/alerts.json")).expect("a directory");
        let error = sink
            .put("wsdot/alerts.json", b"new", 2)
            .expect_err("an error");
        assert!(matches!(error, SinkError::File(_)), "{error:?}");
        assert_eq!(error.status(), None);
        assert_eq!(
            fs::read(root.path().join("wsdot/flow.json")).expect("the file"),
            b"old"
        );
        // And the temporary file is gone.
        let left: Vec<_> = fs::read_dir(root.path().join("wsdot"))
            .expect("a directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }

    /// Serves one canned response, and returns the request it got, head and body.
    fn serve_once(response: &'static [u8]) -> (Url, thread::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
        let address = listener.local_addr().expect("an address");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a connection");
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            let head_end = loop {
                if let Some(at) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    break at + 4;
                }
                let read = stream.read(&mut buffer).expect("a request");
                assert!(read > 0, "the request ended before its head did");
                request.extend_from_slice(&buffer[..read]);
            };
            let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
            let length: usize = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .expect("a content length");
            while request.len() < head_end + length {
                let read = stream.read(&mut buffer).expect("a body");
                assert!(read > 0, "the request ended before its body did");
                request.extend_from_slice(&buffer[..read]);
            }
            stream.write_all(response).expect("a response sent");
            (head, request[head_end..].to_vec())
        });
        let url = format!("http://{address}").parse().expect("a URL");
        (url, server)
    }

    fn s3(endpoint: Url) -> S3 {
        S3::new(
            endpoint,
            BucketUrlStyle::Path,
            "example-bucket".to_owned(),
            "auto".to_owned(),
            Credentials::new("AKIDEXAMPLE", "not-a-real-secret"),
        )
        .expect("a sink")
    }

    #[test]
    fn s3_puts_are_signed_and_carry_the_fetch_time() {
        let (endpoint, server) =
            serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let body = br#"{"format":"valinor_live_traffic"}"#;
        s3(endpoint)
            .put("live-traffic/wsdot/flow.json", body, 1_800_000_000)
            .expect("written");
        let (head, sent) = server.join().expect("the server");
        assert_eq!(sent, body);

        let mut lines = head.lines();
        let request_line = lines.next().expect("a request line");
        let (path, query) = request_line
            .strip_prefix("PUT ")
            .and_then(|rest| rest.strip_suffix(" HTTP/1.1"))
            .and_then(|target| target.split_once('?'))
            .expect("a PUT with a query");
        assert_eq!(path, "/example-bucket/live-traffic/wsdot/flow.json");
        let parameter = |name: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
                .unwrap_or_else(|| panic!("no {name} in {query}"))
        };
        assert_eq!(parameter("X-Amz-Algorithm"), "AWS4-HMAC-SHA256");
        assert!(parameter("X-Amz-Credential").starts_with("AKIDEXAMPLE%2F"));
        assert!(parameter("X-Amz-Credential").ends_with("%2Fauto%2Fs3%2Faws4_request"));
        assert_eq!(parameter("X-Amz-Expires"), "300");
        // The metadata header is among the signed ones, as AWS requires of x-amz-* headers.
        assert_eq!(
            parameter("X-Amz-SignedHeaders"),
            "host%3Bx-amz-meta-fetched-at"
        );
        let signature = parameter("X-Amz-Signature");
        assert_eq!(signature.len(), 64);
        assert!(signature.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!head.contains("not-a-real-secret"));

        let header = |name: &str| {
            lines
                .clone()
                .find_map(|line| {
                    let (header, value) = line.split_once(':')?;
                    header
                        .eq_ignore_ascii_case(name)
                        .then(|| value.trim().to_owned())
                })
                .unwrap_or_else(|| panic!("no {name} header in {head}"))
        };
        assert_eq!(header("x-amz-meta-fetched-at"), "1800000000");
        assert_eq!(header("cache-control"), "no-cache");
        assert_eq!(header("content-type"), "application/json");
        assert_eq!(header("content-length"), body.len().to_string());
        assert_eq!(
            header("user-agent"),
            format!("cardinal-live-traffic/{}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn s3_refusals_keep_only_the_status_and_code() {
        let (endpoint, server) = serve_once(
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 149\r\nConnection: close\r\n\r\n\
              <?xml version=\"1.0\"?><Error><Code>SignatureDoesNotMatch</Code>\
              <AWSAccessKeyId>AKIDEXAMPLE</AWSAccessKeyId><StringToSign>secret-ish</StringToSign></Error>",
        );
        let error = s3(endpoint).put("k.json", b"{}", 1).expect_err("an error");
        server.join().expect("the server");
        assert_eq!(
            error,
            SinkError::Status {
                status: 403,
                code: "SignatureDoesNotMatch".to_owned()
            }
        );
        assert_eq!(error.status(), Some(403));
        assert_eq!(
            error.to_string(),
            "store the object: HTTP 403 SignatureDoesNotMatch"
        );
    }

    #[test]
    fn s3_transport_failures_never_show_the_signed_url() {
        // Nothing listens on port 9 of localhost.
        let sink = s3("http://127.0.0.1:9".parse().expect("a URL"));
        let error = sink.put("k.json", b"{}", 1).expect_err("an error");
        assert!(matches!(error, SinkError::Transport(_)), "{error:?}");
        let shown = format!("{error} {error:?}");
        assert!(
            !shown.contains("X-Amz") && !shown.contains("127.0.0.1"),
            "{shown}"
        );
    }

    #[test]
    fn error_codes_are_plain_or_nothing() {
        assert_eq!(
            error_code("<Error><Code>AccessDenied</Code></Error>"),
            "AccessDenied"
        );
        assert_eq!(error_code("<html>502 Bad Gateway</html>"), "");
        assert_eq!(error_code("<Code>with spaces</Code>"), "");
        assert_eq!(error_code("<Code>unterminated"), "");
        assert_eq!(error_code(""), "");
    }
}
