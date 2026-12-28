//! Loopback S3-style path addressing with separate test credentials and
//! conditional creates. Simulate a lost PUT response after an object landed.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};
use delivery_service::{BucketStore, Storage};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use url::Url;

#[derive(Default)]
pub struct PausedPayload {
    pub started: Notify,
    pub release: Notify,
    pub report_received: Notify,
}

#[derive(Default)]
pub struct Data {
    pub objects: BTreeMap<String, Vec<u8>>,
    pub reject_put: BTreeSet<String>,
    pub reject_delete: bool,
    pub pause: Option<Arc<PausedPayload>>,
    pub uploads: usize,
    pub lose_ack: bool,
    pub corrupt_reads: bool,
}

type Shared = Arc<Mutex<Data>>;

pub struct Fixture {
    url: Url,
    pub data: Shared,
    task: JoinHandle<()>,
}

impl Fixture {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let data = Shared::default();
        let router = Router::new()
            .route("/{*key}", any(serve))
            .with_state(data.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { url, data, task }
    }

    pub fn storage(&self, threshold: usize) -> Storage {
        let bucket = |name: &str| {
            BucketStore::new(
                self.url.clone(),
                name.into(),
                "auto".into(),
                false,
                format!("{name}-test"),
                "fixture-secret".into(),
            )
            .unwrap()
        };
        Storage::new(
            threshold,
            Some(bucket("objects")),
            Some(bucket("moderation")),
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    State(data): State<Shared>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    let report = path.starts_with("/moderation/voices/map-reports/");
    let bucket = if report { "moderation" } else { "objects" };
    assert!(report || path.starts_with("/objects/maps/payloads/"));
    let params: BTreeMap<_, _> =
        url::form_urlencoded::parse(uri.query().unwrap().as_bytes()).collect();
    assert_eq!(params["X-Amz-Algorithm"], "AWS4-HMAC-SHA256");
    assert_eq!(params["X-Amz-Signature"].len(), 64);
    assert!(params["X-Amz-Credential"].starts_with(&format!("{bucket}-test/")));
    assert_eq!(params["X-Amz-Expires"], "120");
    let pause = data.lock().unwrap().pause.clone();
    if let Some(pause) = pause
        && method == Method::PUT
    {
        if report {
            pause.report_received.notify_one();
        } else {
            pause.started.notify_one();
            pause.release.notified().await;
        }
    }
    let mut data = data.lock().unwrap();
    match method {
        Method::PUT => {
            data.uploads += 1;
            if data.reject_put.contains(path) {
                return StatusCode::FORBIDDEN.into_response();
            }
            if report {
                assert_eq!(headers["if-none-match"], "*");
                assert!(params["X-Amz-SignedHeaders"].contains("if-none-match"));
                if data.objects.contains_key(path) {
                    return StatusCode::PRECONDITION_FAILED.into_response();
                }
            }
            if let Some(old) = data.objects.insert(path.into(), body.to_vec()) {
                assert_eq!(old, body.to_vec(), "a retry must be byte-identical");
            }
            if data.lose_ack {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else {
                StatusCode::OK.into_response()
            }
        }
        Method::DELETE if !report => {
            if data.reject_delete {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            data.objects.remove(path);
            StatusCode::NO_CONTENT.into_response()
        }
        Method::GET if !report => {
            let Some(mut bytes) = data.objects.get(path).cloned() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if data.corrupt_reads {
                bytes[0] ^= 1;
            }
            bytes.into_response()
        }
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}
