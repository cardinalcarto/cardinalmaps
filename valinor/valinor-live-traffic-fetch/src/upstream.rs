//! Requests to providers.
//!
//! A provider's URL and headers carry its credential, so nothing here may put either into
//! an error or a log line. `ureq`'s own errors can hold a URL (`BadUri`, for one),
//! so they are reduced to a fixed kind and never displayed.

use core::time::Duration;

use thiserror::Error;
use valinor_live_traffic::Request;

/// The longest a response may be. The largest today is under half a megabyte.
pub const MAX_BODY_BYTES: u64 = 32 * 1024 * 1024;
/// The longest one request may take, body included.
const TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest wait for a response's head, once the request is sent.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

/// Why a request gave no body. Never holds the URL or a header.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum FetchError {
    /// The provider answered, and not with 200.
    #[error("get a response: HTTP {0}")]
    Status(u16),
    /// The request didn't complete; the kind is one of a fixed few (`timeout`, `connect`).
    #[error("get a response: {0}")]
    Transport(&'static str),
}

impl FetchError {
    /// The HTTP status, if the provider answered.
    pub const fn status(&self) -> Option<u16> {
        match self {
            Self::Status(status) => Some(*status),
            Self::Transport(_) => None,
        }
    }

    /// Whether the provider refused (403) or throttled (429) the request:
    /// the cases in which asking again soon makes things worse.
    pub const fn refused(&self) -> bool {
        matches!(self, Self::Status(403 | 429))
    }
}

/// Something that answers requests: the network, or a test's stand-in.
pub trait Upstream: Send + Sync {
    /// The body of the response to a GET of `request`.
    ///
    /// # Errors
    ///
    /// Fails unless the response is a complete 200 of at most [`MAX_BODY_BYTES`].
    fn get(&self, request: &Request) -> Result<Vec<u8>, FetchError>;
}

/// What kind of failure a `ureq` error is, without its text.
pub fn kind(error: &ureq::Error) -> &'static str {
    match error {
        ureq::Error::Timeout(_) => "timeout",
        ureq::Error::HostNotFound => "dns",
        ureq::Error::ConnectionFailed => "connect",
        ureq::Error::Io(_) => "io",
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::Pem(_) => "tls",
        ureq::Error::BodyExceedsLimit(_) => "too_large",
        ureq::Error::BadUri(_) => "bad_uri",
        ureq::Error::Http(_) | ureq::Error::Protocol(_) => "protocol",
        ureq::Error::TooManyRedirects | ureq::Error::RedirectFailed => "redirect",
        _ => "other",
    }
}

/// An agent with this fetcher's timeouts and name, which follows no redirects
/// and leaves judging the status to its caller.
pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        // A redirect would carry the provider's credential to wherever it points.
        // None of the providers redirects, so one is a fault: it surfaces as its 3xx status.
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(concat!("cardinal-live-traffic/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent()
}

/// The network.
pub struct Http {
    agent: ureq::Agent,
}

impl Http {
    pub fn new() -> Self {
        Self { agent: agent() }
    }
}

impl Upstream for Http {
    fn get(&self, request: &Request) -> Result<Vec<u8>, FetchError> {
        let mut builder = self.agent.get(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        let mut response = builder
            .call()
            .map_err(|error| FetchError::Transport(kind(&error)))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(FetchError::Status(status));
        }
        response
            .body_mut()
            .with_config()
            .limit(MAX_BODY_BYTES)
            .read_to_vec()
            .map_err(|error| FetchError::Transport(kind(&error)))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// Serves one canned response, and returns the request it got.
    fn serve_once(response: &'static [u8]) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
        let address = listener.local_addr().expect("an address");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a connection");
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut buffer).expect("a request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            stream.write_all(response).expect("a response sent");
            String::from_utf8_lossy(&request).into_owned()
        });
        (format!("http://{address}"), server)
    }

    #[test]
    fn a_200_gives_its_body_and_the_request_carries_its_headers() {
        let (base, server) =
            serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n[1,2,3]");
        let request = Request::get(format!("{base}/feed?AccessCode=hunter2"))
            .header("X-Test-Key", "s3cret".to_owned());
        assert_eq!(Http::new().get(&request), Ok(b"[1,2,3]".to_vec()));
        let sent = server.join().expect("the server").to_ascii_lowercase();
        assert!(
            sent.starts_with("get /feed?accesscode=hunter2 http/1.1\r\n"),
            "{sent}"
        );
        assert!(sent.contains("x-test-key: s3cret\r\n"), "{sent}");
        let agent = format!(
            "user-agent: cardinal-live-traffic/{}\r\n",
            env!("CARGO_PKG_VERSION")
        );
        assert!(sent.contains(&agent), "{sent}");
    }

    #[test]
    fn other_statuses_are_errors_that_name_only_the_status() {
        for (response, status, refused) in [
            (&b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..], 429, true),
            (b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", 403, true),
            (b"HTTP/1.1 500 Oops\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", 500, false),
            (b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n", 204, false),
            // A redirect is not followed: it would take the credential with it.
            (b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", 302, false),
        ] {
            let (base, server) = serve_once(response);
            let error = Http::new()
                .get(&Request::get(format!("{base}/feed?AccessCode=hunter2")))
                .expect_err("an error");
            server.join().expect("the server");
            assert_eq!(error, FetchError::Status(status));
            assert_eq!(error.status(), Some(status));
            assert_eq!(error.refused(), refused);
            assert!(!error.to_string().contains("hunter2"));
        }
    }

    #[test]
    fn a_truncated_body_is_an_error() {
        let (base, server) =
            serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 700\r\nConnection: close\r\n\r\n[1,2");
        let error = Http::new()
            .get(&Request::get(format!("{base}/feed")))
            .expect_err("an error");
        server.join().expect("the server");
        assert!(matches!(error, FetchError::Transport(_)), "{error:?}");
    }

    #[test]
    fn transport_errors_never_show_the_url() {
        // Nothing listens on port 9 of localhost.
        let request = Request::get("http://127.0.0.1:9/feed?AccessCode=hunter2".to_owned());
        let error = Http::new().get(&request).expect_err("an error");
        assert!(matches!(error, FetchError::Transport(_)));
        assert_eq!(error.status(), None);
        let shown = format!("{error} {error:?}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("127.0.0.1"),
            "{shown}"
        );

        // A URL that ureq rejects outright comes back in ureq's own error text:
        // the reason for `kind`.
        let bad = Request::get("not a url?AccessCode=hunter2".to_owned());
        let error = Http::new().get(&bad).expect_err("an error");
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}
