//! End-to-end HTTP handler tests with isolated real PostgreSQL databases.
//! Run with a disposable DATABASE_URL and cargo test -- --include-ignored.
mod bucket;

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use delivery_service::{Delivery, Limits, MAX_PAYLOAD, Storage};
use ml_dsa::{Keypair, MlDsa65, Seed, Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sharing_identity::{Identity, PUBLIC_LEN, SIGNATURE_LEN};
use sqlx::PgPool;
use tower::ServiceExt;

const MAP: &str = "1234567890abcdef1234567890abcdef";
const PACKAGE: &[u8] = b"opaque signed KeyPackage";

fn id(n: u64) -> String {
    format!("{n:032x}")
}
fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}
fn signing_key(n: u8) -> SigningKey<MlDsa65> {
    SigningKey::from_seed(&Seed::try_from([n; 32].as_slice()).unwrap())
}

struct Client {
    router: Router,
    identity: Identity,
    id: String,
}

impl Client {
    fn new(service: &Arc<Delivery>, seed: u8) -> Self {
        let identity = Identity::from_seed(&[seed; 64]);
        Self {
            router: service.router(),
            id: identity.id(),
            identity,
        }
    }

    fn sign(&self, action: &str, data: Value, stale: bool) -> Vec<u8> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let stamp = u64::try_from(now.as_millis()).unwrap();
        let mut body = (if stale { 0 } else { stamp }).to_be_bytes().to_vec();
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        body.extend_from_slice(&nonce);
        body.extend(serde_json::to_vec(&data).unwrap());
        let path = format!("/v1/maps/{action}\n");
        let signatures = self.identity.sign(
            b"cardinal.place/maps/auth/v1\0",
            &[path.as_bytes(), &body].concat(),
        );
        [self.identity.public(), &signatures, &body].concat()
    }

    async fn raw(&self, action: &str, bytes: Vec<u8>) -> axum::response::Response {
        let request = Request::post(format!("/v1/maps/{action}"))
            .header("content-type", "application/octet-stream")
            .body(Body::from(bytes))
            .unwrap();
        self.router.clone().oneshot(request).await.unwrap()
    }

    async fn send(&self, action: &str, bytes: Vec<u8>, expected: u16) -> Value {
        let rejection = matches!(expected, 403 | 404 | 409 | 410).then(|| {
            let offset = PUBLIC_LEN + SIGNATURE_LEN + 8;
            let tag = Sha256::new()
                .chain_update(&bytes[..PUBLIC_LEN])
                .chain_update(&bytes[offset..offset + 16])
                .finalize();
            json!({"status":expected,"request":hex::encode(tag)})
        });
        let result = self.raw(action, bytes).await;
        assert_eq!(result.headers()["cache-control"], "private, no-store");
        assert_eq!(
            result.status(),
            StatusCode::from_u16(expected).unwrap(),
            "{action}"
        );
        let body = to_bytes(result.into_body(), 32 * 1024 * 1024)
            .await
            .unwrap();
        if expected == 200 {
            serde_json::from_slice(&body).unwrap()
        } else if let Some(receipt) = rejection {
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), receipt);
            Value::Null
        } else {
            assert!(body.is_empty());
            Value::Null
        }
    }

    async fn post(&self, action: &str, body: Value, expected: u16) -> Value {
        self.send(action, self.sign(action, body, false), expected)
            .await
    }

    async fn create(&self) {
        assert_eq!(self.post("create", create(), 200).await, json!({"head":0}));
    }

    async fn append(&self, expected: i64, op: u64, fields: Value, status: u16) {
        let response = self
            .post("append", event(expected, op, fields), status)
            .await;
        if status == 200 {
            assert_eq!(response, json!({"seq":expected+1}));
        }
    }

    async fn invite(
        &self,
        expected: i64,
        op: u64,
        invite: u64,
        previous: Option<u64>,
    ) -> SigningKey<MlDsa65> {
        let key = signing_key(u8::try_from(invite).unwrap());
        self.append(
            expected,
            op,
            json!({
                "kind":"link","invite":id(invite),"previous":previous.map(id),
                "verifier":b64(&key.verifying_key().encode()),
            }),
            200,
        )
        .await;
        key
    }

    fn join(&self, invite: u64, request: u64, key: &SigningKey<MlDsa65>) -> Value {
        let signed = [
            b"cardinal.place/maps/join/v1\0".as_slice(),
            MAP.as_bytes(),
            id(invite).as_bytes(),
            id(request).as_bytes(),
            self.id.as_bytes(),
            PACKAGE,
        ]
        .concat();
        json!({"map":MAP,"invite":id(invite),"request":id(request),
            "package":b64(PACKAGE),"proof":b64(&key.sign(&signed).encode())})
    }

    async fn status(&self, request: u64, status: u16) -> Value {
        self.post("status", req(request), status).await
    }

    async fn fetch(&self, after: u64, status: u16) -> Value {
        self.post("fetch", json!({"map":MAP,"after":after}), status)
            .await
    }

    fn admit(&self, request: u64, role: &str) -> Value {
        json!({"kind":"admit","request":id(request),"target":self.id,"role":role,
               "welcome":b64(b"recipient-only Welcome"),"snapshot":b64(b"fresh snapshot")})
    }
}

fn create() -> Value {
    json!({"map":MAP,"op":id(0)})
}
fn req(n: u64) -> Value {
    json!({"map":MAP,"request":id(n)})
}
fn edit() -> Value {
    json!({"kind":"edit"})
}
fn event(expected: i64, op: u64, mut fields: Value) -> Value {
    fields["map"] = json!(MAP);
    fields["expected"] = json!(expected);
    fields["op"] = json!(id(op));
    if fields.get("body").is_none() {
        fields["body"] = json!(b64(b"opaque ciphertext"));
    }
    fields
}

async fn service(pool: PgPool) -> Arc<Delivery> {
    Delivery::new(pool, Storage::new(MAX_PAYLOAD, None, None).unwrap())
        .await
        .unwrap()
}

async fn limited_service(pool: &PgPool) -> Arc<Delivery> {
    Delivery::with_limits(
        pool.clone(),
        Storage::new(MAX_PAYLOAD, None, None).unwrap(),
        Limits {
            maps_per_day: 1,
            reports_per_day: 1,
            upload_mib_per_day: 32,
            ..Limits::default()
        },
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn server_verifies_the_exact_migrated_schema_without_applying_changes(pool: PgPool) {
    let serve = || {
        Delivery::from_migrated(
            pool.clone(),
            Storage::new(MAX_PAYLOAD, None, None).unwrap(),
            Limits::default(),
        )
    };
    assert!(serve().await.is_err());
    delivery_service::MIGRATIONS.run(&pool).await.unwrap();
    serve().await.unwrap();
    // Simulate an interrupted migration. Verify mode must fail startup and
    // leave the receipt for the migration job to resolve.
    sqlx::query("UPDATE _sqlx_migrations SET success = false WHERE version = 1")
        .execute(&pool)
        .await
        .unwrap();
    assert!(serve().await.is_err());
    let success: bool =
        sqlx::query_scalar("SELECT success FROM _sqlx_migrations WHERE version = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!success);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn map_allowance_is_atomic_across_processes_and_preserves_retries(pool: PgPool) {
    let a = Client::new(&limited_service(&pool).await, 1);
    let restarted = Client::new(&limited_service(&pool).await, 1);
    let other = json!({"map":id(2),"op":id(3)});
    let (first, second) = tokio::join!(
        a.raw("create", a.sign("create", create(), false)),
        restarted.raw("create", restarted.sign("create", other.clone(), false)),
    );
    let (accepted, refused, response) = if first.status() == StatusCode::OK {
        (create(), other, second)
    } else {
        assert_eq!(second.status(), StatusCode::OK);
        (other, create(), first)
    };
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let delay = response.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!((1..=86_400).contains(&delay));
    assert!(
        to_bytes(response.into_body(), 1024)
            .await
            .unwrap()
            .is_empty()
    );
    restarted.post("create", accepted, 200).await;
    let b = Client::new(&limited_service(&pool).await, 2);
    b.post("create", refused, 200).await;
    let counts: Vec<i64> = sqlx::query_scalar("SELECT maps FROM delivery_daily_usage")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(counts, [1, 1]);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn upload_allowance_counts_accepted_bytes_and_keeps_removals_available(pool: PgPool) {
    let app = limited_service(&pool).await;
    let owner = Client::new(&app, 1);
    let viewer = Client::new(&app, 2);
    owner.create().await;
    let key = owner.invite(0, 1, 91, None).await;
    let join = viewer.join(91, 2, &key);
    let size = viewer.sign("join", join.clone(), false).len() as i64;
    viewer.post("join", join.clone(), 200).await;
    viewer.post("join", join, 200).await;
    let used: i64 =
        sqlx::query_scalar("SELECT uploads FROM delivery_daily_usage WHERE installation = $1")
            .bind(&viewer.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(used, size);
    owner.append(1, 3, viewer.admit(2, "viewer"), 200).await;
    // Simulate the last few KiB of this day's budget. An exact retry
    // still succeeds and a refused write has no partial effect.
    let last = owner.sign("append", event(2, 4, edit()), false).len() as i64;
    sqlx::query("UPDATE delivery_daily_usage SET uploads = $1 WHERE installation = $2")
        .bind((32i64 << 20) - last)
        .bind(&owner.id)
        .execute(&pool)
        .await
        .unwrap();
    owner.append(2, 4, edit(), 200).await;
    owner.append(2, 4, edit(), 200).await;
    owner.append(3, 5, edit(), 429).await;
    assert_eq!(owner.fetch(3, 200).await, json!({"head":3,"events":[]}));
    let report = json!({"map":MAP,"submission":id(92),"reason":"other","details":"typed by me"});
    owner.post("report", report.clone(), 200).await;
    owner.post("report", report, 200).await;
    owner
        .post(
            "report",
            json!({"map":MAP,"op":id(2),"reason":"other"}),
            429,
        )
        .await;
    let cases: i64 = sqlx::query_scalar("SELECT count(*) FROM reports")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(cases, 1);
    owner
        .append(3, 6, json!({"kind":"remove","target":viewer.id}), 200)
        .await;
    viewer.fetch(3, 410).await;
    sqlx::query("UPDATE delivery_daily_usage SET day = day - 1")
        .execute(&pool)
        .await
        .unwrap();
    owner.append(4, 7, edit(), 200).await;
    owner
        .post("close", json!({"map":MAP,"op":id(8),"expected":5}), 200)
        .await;
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn both_signatures_path_clock_and_nonces(pool: PgPool) {
    let app = service(pool).await;
    let a = Client::new(&app, 1);
    let bytes = a.sign("create", create(), false);
    for offset in [0, 32, 1984, 1984 + 64, bytes.len() - 1] {
        let mut tampered = bytes.clone();
        tampered[offset] ^= 1;
        a.send("create", tampered, 401).await;
    }
    a.send("fetch", bytes.clone(), 401).await;
    a.send("create", vec![0; 20], 401).await;
    a.send("create", a.sign("create", create(), true), 401)
        .await;
    a.send("create", bytes.clone(), 200).await;
    a.send("create", bytes, 401).await;
    a.create().await;
    Client::new(&app, 8).post("create", create(), 409).await;
    a.post("create", json!({"map":"SHORT","op":id(27)}), 400)
        .await;
    a.post("create", json!({"map":MAP,"op":id(27)}), 409).await;
    a.post("fetch", json!({"map":MAP,"after":-1}), 400).await;
    a.append(0, 1, json!({"kind":"edit","role":"admin"}), 400)
        .await;
    a.append(0, 1, json!({"kind":"edit","body":"="}), 400).await;
    a.append(0, 1, json!({"kind":"edit","body":""}), 400).await;
    a.append(0, 1, edit(), 200).await;
    a.append(0, 1, edit(), 200).await;
    a.append(0, 1, json!({"kind":"profile"}), 409).await;
    a.append(0, 2, edit(), 409).await;
    a.append(1, 2, edit(), 200).await;
    a.append(0, 1, edit(), 200).await;
    a.create().await;
    let page = a.fetch(0, 200).await;
    assert_eq!(page["head"], 2);
    assert_eq!(
        page["events"][0],
        json!({
            "op":id(1),"kind":"edit","seq":1,"sender":a.id,"body":b64(b"opaque ciphertext")
        })
    );
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn admission_roles_removal_and_reentry(pool: PgPool) {
    let app = service(pool).await;
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    let c = Client::new(&app, 3);
    a.create().await;
    let invitation = a.invite(0, 1, 91, None).await;
    let join = b.join(91, 11, &invitation);
    c.post("join", join.clone(), 403).await;
    let mut tampered = join.clone();
    tampered["package"] = json!(b64(b"substitution"));
    b.post("join", tampered, 403).await;
    b.post("join", join.clone(), 200).await;
    b.post("join", join.clone(), 200).await;
    b.post("join", b.join(91, 13, &invitation), 409).await;
    b.fetch(0, 403).await;
    assert_eq!(b.status(11, 200).await, json!({"state":"pending"}));
    c.status(11, 403).await;
    b.post("waiting", json!({"map":MAP}), 403).await;
    b.post("decline", req(11), 403).await;
    assert_eq!(
        a.post("waiting", json!({"map":MAP}), 200).await,
        json!({"requests":[{"invite":id(91),"request":id(11),"applicant":b.id,
            "package":join["package"],"proof":join["proof"]}]})
    );
    a.append(1, 2, c.admit(11, "admin"), 409).await;
    let mut invalid = b.admit(11, "admin");
    invalid["welcome"] = json!("invalid=");
    a.append(1, 2, invalid, 400).await;
    assert_eq!(b.status(11, 200).await["state"], "pending");
    a.append(1, 2, b.admit(11, "admin"), 200).await;
    assert_eq!(
        b.status(11, 200).await,
        json!({"state":"admitted","role":"admin","seq":2,
        "sender":a.id,"welcome":b64(b"recipient-only Welcome"),"snapshot":b64(b"fresh snapshot")})
    );
    let feed = a.fetch(1, 200).await;
    assert!(feed["events"][0].get("welcome").is_none());
    assert_eq!(feed["events"][0]["snapshot"], b64(b"fresh snapshot"));
    assert_eq!(b.fetch(0, 200).await, json!({"head":2,"events":[]}));
    a.post("decline", req(11), 409).await;
    a.append(2, 3, b.admit(11, "viewer"), 409).await;
    let replacement = b.invite(2, 3, 92, Some(91)).await;
    c.post("join", c.join(92, 12, &replacement), 200).await;
    a.append(3, 4, c.admit(12, "owner"), 400).await;
    a.append(3, 4, c.admit(12, "viewer"), 200).await;
    c.append(4, 5, edit(), 403).await;
    c.append(
        4,
        5,
        json!({"kind":"role","target":c.id,"role":"admin"}),
        403,
    )
    .await;
    c.post("waiting", json!({"map":MAP}), 403).await;
    c.append(
        4,
        5,
        json!({"kind":"profile","body":b64(&[1; 32 * 1024])}),
        413,
    )
    .await;
    let profile = c.sign("append", event(4, 5, json!({"kind":"profile"})), false);
    c.send("append", profile.clone(), 200).await;
    assert_eq!(a.fetch(4, 200).await["events"][0]["body"], b64(&profile));
    b.append(
        5,
        6,
        json!({"kind":"role","target":a.id,"role":"viewer"}),
        200,
    )
    .await;
    a.append(6, 7, edit(), 403).await;
    b.append(
        6,
        7,
        json!({"kind":"role","target":b.id,"role":"viewer"}),
        409,
    )
    .await;
    b.append(6, 7, json!({"kind":"leave"}), 409).await;
    b.append(6, 7, json!({"kind":"remove","target":b.id}), 409)
        .await;
    c.append(6, 7, json!({"kind":"leave"}), 200).await;
    b.append(7, 8, edit(), 409).await;
    a.append(7, 8, json!({"kind":"profile"}), 409).await;
    c.fetch(6, 410).await;
    c.status(12, 410).await;
    b.append(7, 8, json!({"kind":"remove","target":c.id}), 200)
        .await;
    c.fetch(0, 410).await;
    c.status(12, 410).await;
    // A stale member picker must not signal that the acting editor lost
    // access. The target can have left, or never have joined this map.
    for target in [&c.id, &"0".repeat(64)] {
        b.append(8, 9, json!({"kind":"remove","target":target}), 409)
            .await;
        b.append(
            8,
            9,
            json!({"kind":"role","target":target,"role":"admin"}),
            409,
        )
        .await;
    }
    b.append(8, 9, edit(), 200).await;
    c.post("join", c.join(92, 14, &replacement), 200).await;
    b.append(9, 10, c.admit(14, "viewer"), 200).await;
    c.status(12, 410).await;
    assert_eq!(c.status(14, 200).await["seq"], 10);
    assert_eq!(c.fetch(0, 200).await, json!({"head":10,"events":[]}));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_editors_and_invite_decisions(pool: PgPool) {
    // Distinct service instances exercise database locking rather than a
    // process-local queue. Both editors are allowed to decide on this link.
    let app = service(pool.clone()).await;
    let second = service(pool.clone()).await;
    let a = Client::new(&app, 1);
    let b = Client::new(&second, 2);
    let c = Client::new(&app, 3);
    let d = Client::new(&second, 4);
    a.create().await;
    let invite = a.invite(0, 1, 91, None).await;
    b.post("join", b.join(91, 11, &invite), 200).await;
    a.append(1, 2, b.admit(11, "admin"), 200).await;
    // A first share raced another editor or a reset named an outdated link.
    // Neither may replace the live link, even with the correct log head.
    let verifier = b64(&invite.verifying_key().encode());
    for previous in [None, Some(id(90))] {
        b.append(
            2,
            3,
            json!({"kind":"link","invite":id(92),
            "previous":previous,"verifier":verifier}),
            409,
        )
        .await;
    }
    for mode in ["viewer", "admin", "request"] {
        a.append(
            2,
            3,
            json!({"kind":"invite","invite":id(92),
            "mode":mode,"verifier":verifier}),
            400,
        )
        .await;
    }
    let key = a.invite(2, 3, 92, Some(91)).await;
    c.post("join", c.join(92, 12, &key), 200).await;
    let one = event(3, 4, c.admit(12, "viewer"));
    let two = event(3, 5, c.admit(12, "admin"));
    let (x, y) = tokio::join!(
        a.raw("append", a.sign("append", one.clone(), false)),
        b.raw("append", b.sign("append", two.clone(), false)),
    );
    let (winner, accepted, role) = match (x.status().as_u16(), y.status().as_u16()) {
        (200, 409) => (&a, one, "viewer"),
        (409, 200) => (&b, two, "admin"),
        statuses => panic!("one commit must win: {statuses:?}"),
    };
    assert_eq!(c.status(12, 200).await["sender"], winner.id);
    assert_eq!(c.status(12, 200).await["role"], role);
    b.append(4, 6, edit(), 200).await;
    assert_eq!(winner.post("append", accepted, 200).await, json!({"seq":4}));
    assert_eq!(a.fetch(0, 200).await["events"].as_array().unwrap().len(), 5);
    a.append(5, 7, c.admit(12, "viewer"), 409).await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events WHERE welcome IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    d.post("join", d.join(92, 13, &key), 200).await;
    b.post("decline", req(13), 200).await;
    a.post("decline", req(13), 200).await;
    assert_eq!(d.status(13, 200).await, json!({"state":"declined"}));
    a.append(5, 7, d.admit(13, "admin"), 409).await;
    d.post("join", d.join(92, 14, &key), 200).await;
    // A failed replacement rolls back the cancellation as well.
    b.append(
        5,
        7,
        json!({"kind":"link","invite":id(91),
        "previous":id(92),"verifier":verifier}),
        409,
    )
    .await;
    assert_eq!(d.status(14, 200).await["state"], "pending");
    b.invite(5, 7, 93, Some(92)).await;
    assert_eq!(d.status(14, 200).await, json!({"state":"revoked"}));
    d.post("join", d.join(92, 15, &key), 410).await;
    a.append(6, 8, d.admit(14, "viewer"), 409).await;
    assert_eq!(
        a.post("waiting", json!({"map":MAP}), 200).await,
        json!({"requests":[]})
    );
    assert_eq!(c.fetch(4, 200).await["head"], 6);
    let (first, retry) = tokio::join!(
        a.post("append", event(6, 8, edit()), 200),
        a.post("append", event(6, 8, edit()), 200),
    );
    assert_eq!(first, retry);
    assert_eq!(first["seq"], 7);
    assert_eq!(a.fetch(6, 200).await["events"].as_array().unwrap().len(), 1);
}

async fn make_retries_due(pool: &PgPool) {
    // Advance the durable schedules without sleeping for the retry intervals.
    sqlx::raw_sql(
        "UPDATE payloads SET next_attempt = now() - interval '1 minute' WHERE retry_seconds > 0;
         UPDATE reports SET next_attempt = now() - interval '1 minute' WHERE retry_seconds > 0;",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn assert_queue_health(pool: &PgPool, pending: i64, retrying: i64, ready: i64) {
    let counts: Vec<(String, i64, i64, i64, bool)> = sqlx::query_as(
        "SELECT queue, pending, retrying, ready, oldest_overdue > interval '0'
         FROM delivery_outbox_health ORDER BY queue",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let expected = ["payloads", "reports"]
        .map(|queue| (queue.to_owned(), pending, retrying, ready, ready > 0));
    assert_eq!(counts, expected);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL and loopback"]
async fn incoming_reports_do_not_wait_for_a_slow_payload_upload(pool: PgPool) {
    use std::time::Duration;
    use tokio::time::timeout;

    let fixture = bucket::Fixture::start().await;
    let pause = Arc::new(bucket::PausedPayload::default());
    fixture.data.lock().unwrap().pause = Some(pause.clone());
    let app = Delivery::new(pool, fixture.storage(4)).await.unwrap();
    let client = Client::new(&app, 1);
    client.create().await;
    client.append(0, 1, edit(), 200).await;
    let worker = tokio::spawn(app.run_outbox());
    timeout(Duration::from_secs(5), pause.started.notified())
        .await
        .unwrap();
    client
        .post(
            "report",
            json!({"map":MAP,"op":id(1),"reason":"other"}),
            200,
        )
        .await;
    let received = timeout(Duration::from_secs(4), pause.report_received.notified()).await;
    pause.release.notify_one();
    worker.abort();
    let _ = worker.await;
    received.expect("moderation should progress while the payload store is blocked");
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL and loopback"]
async fn rejected_keys_do_not_block_either_outbox(pool: PgPool) {
    let fixture = bucket::Fixture::start().await;
    let app = Delivery::new(pool.clone(), fixture.storage(4))
        .await
        .unwrap();
    let client = Client::new(&app, 1);
    client.create().await;
    let report = |op| json!({"map": MAP, "op": id(op), "reason":"other"});
    client.append(0, 1, edit(), 200).await;
    client.post("report", report(1), 200).await;
    let object: String = sqlx::query_scalar("SELECT object_key FROM payloads")
        .fetch_one(&pool)
        .await
        .unwrap();
    let case: String = sqlx::query_scalar("SELECT id FROM reports")
        .fetch_one(&pool)
        .await
        .unwrap();
    let blocked = [
        format!("/objects/{object}"),
        format!("/moderation/voices/map-reports/{case}"),
    ];
    fixture
        .data
        .lock()
        .unwrap()
        .reject_put
        .extend(blocked.clone());
    client.append(1, 2, edit(), 200).await;
    client.post("report", report(2), 200).await;

    assert_queue_health(&pool, 2, 0, 2).await;
    assert!(app.flush().await.is_err());
    assert_queue_health(&pool, 1, 1, 0).await;
    {
        let data = fixture.data.lock().unwrap();
        assert_eq!(data.objects.len(), 2, "both later items should land");
        assert!(blocked.iter().all(|path| !data.objects.contains_key(path)));
    }
    assert_eq!(
        client.fetch(0, 200).await["events"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Public health checks reveal no private queue information.
    let health = app
        .router()
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert!(to_bytes(health.into_body(), 16).await.unwrap().is_empty());

    let restarted = Delivery::new(pool.clone(), fixture.storage(4))
        .await
        .unwrap();
    restarted.flush().await.unwrap();
    assert_eq!(fixture.data.lock().unwrap().uploads, 4);
    make_retries_due(&pool).await;
    assert_queue_health(&pool, 1, 1, 1).await;
    assert!(restarted.flush().await.is_err());
    let delays: Vec<i32> = sqlx::query_scalar(
        "SELECT retry_seconds FROM payloads WHERE retry_seconds > 0
         UNION ALL SELECT retry_seconds FROM reports WHERE retry_seconds > 0",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(delays, [10, 10]);

    fixture.data.lock().unwrap().reject_put.clear();
    make_retries_due(&pool).await;
    restarted.flush().await.unwrap();
    assert_queue_health(&pool, 0, 0, 0).await;
    let data = fixture.data.lock().unwrap();
    assert_eq!(data.objects.len(), 4);
    assert!(blocked.iter().all(|path| data.objects.contains_key(path)));
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL and loopback"]
async fn map_reports_only_contain_volunteered_text_and_do_not_target_an_editor(pool: PgPool) {
    let fixture = bucket::Fixture::start().await;
    let app = Delivery::new(pool.clone(), fixture.storage(1024))
        .await
        .unwrap();
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    a.create().await;
    let invite = a.invite(0, 1, 91, None).await;
    b.post("join", b.join(91, 11, &invite), 200).await;
    let details = "Repeated unwanted changes.\nPlease investigate.";
    let report = json!({"map":MAP,"submission":id(30),"reason":"other","details":details});
    b.post("report", report.clone(), 403).await;
    a.append(1, 2, b.admit(11, "viewer"), 200).await;
    for (field, value) in [
        ("details", json!("🌻".repeat(1025))),
        ("details", json!("NUL\0")),
        ("details", json!("Escape\u{1b}")),
        ("details", json!("Bidi\u{202e}")),
        ("details", json!({"note":"no"})),
        ("op", json!(id(3))),
        ("subject", json!(a.id)),
        ("name", json!("private")),
        ("key", json!("secret")),
        ("note", json!("private")),
        ("submission", json!("invalid")),
        ("reporter", json!(a.id)),
        ("reason", json!("free text")),
    ] {
        let mut bad = report.clone();
        bad[field] = value;
        b.post("report", bad, 400).await;
    }
    b.post("report", report.clone(), 200).await;
    b.post("report", report.clone(), 200).await;
    let cases = sqlx::query_as::<_, (String, Value)>("SELECT id, submission FROM reports")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(cases.len(), 1);
    let (case, submission) = &cases[0];
    assert_eq!(
        submission,
        &json!({"kind":"map","id":case,"op":id(0),"target":"map",
        "reporter":b.id,"reason":"other","at":submission["at"],"details":details})
    );
    app.flush().await.unwrap();
    let sent: bool = sqlx::query_scalar("SELECT submission IS NULL FROM reports")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(sent);
    {
        let data = fixture.data.lock().unwrap();
        let object = &data.objects[&format!("/moderation/voices/map-reports/{case}")];
        assert_eq!(
            &serde_json::from_slice::<Value>(object).unwrap(),
            submission
        );
    }
    b.post("report", report, 200).await;
    b.post(
        "report",
        json!({"map":MAP,"submission":id(31),"reason":"consent"}),
        200,
    )
    .await;
    let other: Value =
        sqlx::query_scalar("SELECT submission FROM reports WHERE submission IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(other.get("details").is_none());
    assert_eq!(other["reason"], "consent");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM reports")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
    b.post(
        "report",
        json!({"map":MAP,"submission":id(32),"reason":"other","details":"\\".repeat(4096)}),
        200,
    )
    .await;
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL and loopback"]
async fn threshold_retry_and_metadata_only_reports(pool: PgPool) {
    let fixture = bucket::Fixture::start().await;
    let app = Delivery::new(pool.clone(), fixture.storage(4))
        .await
        .unwrap();
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    a.create().await;
    a.append(0, 1, json!({"kind":"edit","body":b64(b"1234")}), 200)
        .await;
    a.append(1, 2, json!({"kind":"edit","body":b64(b"12345")}), 200)
        .await;
    let invite = a.invite(2, 3, 91, None).await;
    b.post("join", b.join(91, 11, &invite), 200).await;
    let report = json!({"map":MAP,"op":id(2),"reason":"offensive"});
    b.post("report", report.clone(), 403).await;
    a.append(3, 4, b.admit(11, "viewer"), 200).await;
    for field in [
        "details",
        "key",
        "subject",
        "reporter",
        "displayName",
        "body",
    ] {
        let mut extra = report.clone();
        extra[field] = json!("private");
        b.post("report", extra, 400).await;
    }
    b.post(
        "report",
        json!({"map":MAP,"op":id(37),"reason":"other"}),
        404,
    )
    .await;
    b.post("report", json!({"map":MAP,"op":id(2),"reason":"text"}), 400)
        .await;
    b.post("report", report.clone(), 200).await;
    b.post("report", report.clone(), 200).await;
    let (case_id, submission) =
        sqlx::query_as::<_, (String, Value)>("SELECT id,submission FROM reports")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        submission,
        json!({
            "kind":"map","id":case_id,"op":id(2),"reason":"offensive",
            "reporter":b.id,"subject":a.id,"at":submission["at"],
        })
    );
    assert!(submission["at"].as_u64().unwrap() > 0);
    // A long outage must not eat the retry window for a delivered case.
    sqlx::query("UPDATE reports SET received = now() - interval '2 days'")
        .execute(&pool)
        .await
        .unwrap();
    fixture.data.lock().unwrap().lose_ack = true;
    assert!(app.flush().await.is_err());
    assert_eq!(fixture.data.lock().unwrap().uploads, 7);
    assert_eq!(a.fetch(0, 200).await["events"][1]["body"], b64(b"12345"));
    // An interrupted background upload is recovered by a different process.
    let restarted = Delivery::new(pool.clone(), fixture.storage(4))
        .await
        .unwrap();
    fixture.data.lock().unwrap().lose_ack = false;
    make_retries_due(&pool).await;
    restarted.flush().await.unwrap();
    let inline =
        sqlx::query_scalar::<_, Vec<u8>>("SELECT body FROM payloads WHERE body IS NOT NULL")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(inline, vec![b"1234".to_vec()]);
    let sent: bool = sqlx::query_scalar(
        "SELECT submission IS NULL AND received >= now() - interval '1 day' FROM reports",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(sent);
    {
        let data = fixture.data.lock().unwrap();
        let case = &data.objects[&format!("/moderation/voices/map-reports/{case_id}")];
        assert_eq!(serde_json::from_slice::<Value>(case).unwrap(), submission);
        // Five external MLS messages and one package plus one report.
        assert_eq!(data.objects.len(), 7);
        assert_eq!(data.uploads, 14);
        for key in data.objects.keys() {
            assert!(!key.contains(MAP));
            assert!(!key.contains(&a.id));
            assert!(!key.contains(&b.id));
        }
    }
    let a = Client::new(&restarted, 1);
    let b = Client::new(&restarted, 2);
    assert_eq!(
        b.status(11, 200).await["welcome"],
        b64(b"recipient-only Welcome")
    );
    assert_eq!(a.fetch(0, 200).await["events"][1]["body"], b64(b"12345"));
    b.post("report", report, 200).await;
    restarted.flush().await.unwrap();
    assert_eq!(fixture.data.lock().unwrap().uploads, 14);
    fixture.data.lock().unwrap().corrupt_reads = true;
    a.fetch(0, 503).await;
    fixture.data.lock().unwrap().corrupt_reads = false;
    // Reports do not suspend a member or block further editing.
    a.append(4, 5, edit(), 200).await;
    assert_eq!(b.fetch(4, 200).await["head"], 5);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn offline_reports_stop_at_the_reporters_removal(pool: PgPool) {
    let app = service(pool.clone()).await;
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    let c = Client::new(&app, 3);
    a.create().await;
    let link = a.invite(0, 1, 91, None).await;
    b.post("join", b.join(91, 11, &link), 200).await;
    a.append(1, 2, b.admit(11, "viewer"), 200).await;
    a.append(2, 3, edit(), 200).await;
    c.post("join", c.join(91, 12, &link), 200).await;
    let report = |op| json!({"map":MAP,"op":id(op),"reason":"consent"});
    c.post("report", report(3), 403).await;
    a.append(3, 4, json!({"kind":"remove","target":b.id}), 200)
        .await;
    a.append(4, 5, edit(), 200).await;

    b.fetch(0, 410).await;
    b.append(5, 6, edit(), 410).await;
    b.post("report", report(3), 200).await;
    b.post("report", report(3), 200).await;
    // Neither the removal, a later operation, an unadmitted request nor
    // a missing operation can be distinguished by a former member.
    for op in [4, 5, 12, 99] {
        b.post("report", report(op), 410).await;
    }
    a.append(5, 6, c.admit(12, "viewer"), 200).await;
    b.post("report", report(12), 410).await;
    a.append(6, 7, json!({"kind":"remove","target":c.id}), 200)
        .await;
    a.post("close", json!({"map":MAP,"op":id(8),"expected":7}), 200)
        .await;
    // Map creation and profile admission are both reportable from an
    // initial snapshot. Their existing IDs still work after closure.
    c.post("report", report(0), 200).await;
    c.post("report", report(11), 200).await;
    c.fetch(0, 410).await;
    let reports: i64 = sqlx::query_scalar("SELECT count(*) FROM reports")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(reports, 3);
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pagination_and_report_attribution(pool: PgPool) {
    let app = service(pool.clone()).await;
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    a.create().await;
    let key = a.invite(0, 1, 91, None).await;
    b.post("join", b.join(91, 11, &key), 200).await;
    a.post(
        "report",
        json!({"map":MAP,"op":id(11),"reason":"impersonation"}),
        200,
    )
    .await;
    let subject = sqlx::query_scalar::<_, String>("SELECT submission->>'subject' FROM reports")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(subject, b.id);
    a.append(1, 2, b.admit(11, "admin"), 200).await;
    b.post(
        "report",
        json!({"map":MAP,"op":id(0),"reason":"consent"}),
        200,
    )
    .await;
    let large = vec![0u8; 2 * 1024 * 1024 + 1];
    a.append(2, 3, json!({"kind":"edit","body":b64(&large)}), 200)
        .await;
    a.append(3, 4, edit(), 200).await;
    let first = a.fetch(0, 200).await;
    assert_eq!(first["head"], 4);
    assert_eq!(first["events"].as_array().unwrap().len(), 2);
    let second = a.fetch(2, 200).await;
    assert_eq!(second["events"].as_array().unwrap().len(), 1);
    assert_eq!(second["events"][0]["seq"], 3);
    assert_eq!(
        second["events"][0]["body"].as_str().unwrap().len(),
        b64(&large).len()
    );
    assert_eq!(a.fetch(3, 200).await["events"][0]["seq"], 4);
    assert_eq!(a.fetch(4, 200).await, json!({"head":4,"events":[]}));
    a.fetch(5, 409).await;
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn authority_change_closes_issued_links_atomically(pool: PgPool) {
    let app = service(pool).await;
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    let c = Client::new(&app, 3);
    let d = Client::new(&app, 4);
    a.create().await;
    let keep = a.invite(0, 1, 91, None).await;
    b.post("join", b.join(91, 11, &keep), 200).await;
    a.append(1, 2, b.admit(11, "admin"), 200).await;
    c.post("join", c.join(91, 12, &keep), 200).await;
    a.append(2, 3, c.admit(12, "viewer"), 200).await;
    c.post(
        "report",
        json!({"map":MAP,"op":id(11),"reason":"other"}),
        200,
    )
    .await;
    let first = b.invite(3, 4, 92, Some(91)).await;
    d.post("join", d.join(92, 13, &first), 200).await;
    c.post(
        "report",
        json!({"map":MAP,"op":id(13),"reason":"other"}),
        403,
    )
    .await;
    b.append(
        4,
        5,
        json!({"kind":"role","target":b.id,"role":"viewer"}),
        409,
    )
    .await;
    a.append(
        4,
        5,
        json!({"kind":"role","target":b.id,"role":"viewer"}),
        200,
    )
    .await;
    assert_eq!(d.status(13, 200).await["state"], "revoked");
    a.append(5, 6, d.admit(13, "admin"), 409).await;
    d.post("join", d.join(92, 14, &first), 410).await;
    a.append(
        5,
        6,
        json!({"kind":"role","target":b.id,"role":"admin"}),
        200,
    )
    .await;
    d.post("join", d.join(92, 14, &first), 410).await;
    let second = b.invite(6, 7, 93, None).await;
    d.post("join", d.join(93, 14, &second), 200).await;
    b.append(7, 8, json!({"kind":"leave"}), 200).await;
    b.fetch(7, 410).await;
    b.status(11, 410).await;
    assert_eq!(d.status(14, 200).await["state"], "revoked");
    a.append(
        8,
        9,
        json!({"kind":"role","target":b.id,"role":"viewer"}),
        409,
    )
    .await;
    b.append(8, 9, edit(), 403).await;
    b.post("waiting", json!({"map":MAP}), 403).await;
    a.append(8, 9, json!({"kind":"remove","target":b.id}), 200)
        .await;
    b.post("join", b.join(91, 15, &keep), 410).await;
    let next = a.invite(9, 10, 95, None).await;
    b.post("join", b.join(95, 15, &next), 200).await;
    a.append(10, 20, b.admit(15, "admin"), 200).await;
    let third = b.invite(11, 21, 94, Some(95)).await;
    d.post("join", d.join(94, 16, &third), 200).await;
    a.append(12, 22, json!({"kind":"remove","target":b.id}), 200)
        .await;
    assert_eq!(d.status(16, 200).await["state"], "revoked");
    b.post("join", b.join(94, 17, &third), 410).await;
    let last = a.invite(13, 23, 96, None).await;
    d.post("join", d.join(96, 18, &last), 200).await;
    assert_eq!(d.status(18, 200).await["state"], "pending");
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_is_private_and_races_admission(pool: PgPool) {
    let app = service(pool.clone()).await;
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    let key = {
        a.create().await;
        a.invite(0, 1, 91, None).await
    };
    let join = b.join(91, 11, &key);
    b.post("join", join.clone(), 200).await;
    a.post("cancel", req(11), 403).await;
    b.post("cancel", req(11), 200).await;
    b.post("cancel", req(11), 200).await;
    b.post("join", join, 200).await;
    assert_eq!(b.status(11, 200).await, json!({"state":"cancelled"}));
    assert_eq!(
        a.post("waiting", json!({"map":MAP}), 200).await,
        json!({"requests":[]})
    );
    a.append(1, 2, b.admit(11, "admin"), 409).await;
    b.post("join", b.join(91, 12, &key), 200).await;
    a.post("decline", req(12), 200).await;
    b.post("cancel", req(12), 200).await;
    assert_eq!(b.status(12, 200).await, json!({"state":"declined"}));
    b.post("join", b.join(91, 13, &key), 200).await;
    let (admit, cancel) = tokio::join!(
        a.raw(
            "append",
            a.sign("append", event(1, 2, b.admit(13, "admin")), false)
        ),
        b.raw("cancel", b.sign("cancel", req(13), false)),
    );
    match (admit.status().as_u16(), cancel.status().as_u16()) {
        (200, 409) => {
            b.post("cancel", req(13), 409).await;
            assert_eq!(b.status(13, 200).await["state"], "admitted");
            assert_eq!(b.fetch(2, 200).await["head"], 2);
        }
        (409, 200) => {
            assert_eq!(b.status(13, 200).await, json!({"state":"cancelled"}));
            b.fetch(0, 403).await;
            assert_eq!(a.fetch(0, 200).await["head"], 1);
        }
        statuses => panic!("cancellation and admission must be mutually exclusive: {statuses:?}"),
    }
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL and loopback"]
async fn deletion_retries_object_cleanup_without_touching_other_maps_or_reports(pool: PgPool) {
    let bucket = bucket::Fixture::start().await;
    let app = Delivery::new(pool.clone(), bucket.storage(4))
        .await
        .unwrap();
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    a.create().await;

    let other = id(90);
    a.post("create", json!({"map":other,"op":id(91)}), 200)
        .await;
    let mut unrelated = event(0, 92, edit());
    unrelated["map"] = json!(other);
    a.post("append", unrelated, 200).await;
    let link = a.invite(0, 1, 77, None).await;
    b.post("join", b.join(77, 11, &link), 200).await;
    a.append(1, 2, b.admit(11, "viewer"), 200).await;
    b.post(
        "report",
        json!({"map": MAP, "op": id(0), "reason":"other"}),
        200,
    )
    .await;
    app.flush().await.unwrap();
    // PUT a new edit successfully but lose its acknowledgement. Another
    // edit is still staged, and a third one lives entirely in PostgreSQL.
    bucket.data.lock().unwrap().lose_ack = true;
    a.append(2, 3, edit(), 200).await;
    assert!(app.flush().await.is_err());
    a.append(3, 4, edit(), 200).await;
    a.append(4, 5, json!({"kind":"edit","body":b64(b"tiny")}), 200)
        .await;
    let uploads = {
        let mut data = bucket.data.lock().unwrap();
        data.lose_ack = false;
        data.reject_delete = true;
        data.uploads
    };

    a.post("close", json!({"map":MAP, "op":id(6), "expected":5}), 200)
        .await;
    b.fetch(0, 410).await;
    assert!(app.flush().await.is_err());
    let pending: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(body), count(*) FILTER (WHERE deleting),
                count(*) FILTER (WHERE retry_seconds > 0) FROM payloads",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pending, (0, 7, 7));
    // The new worker sees durable cleanup jobs, including one for the
    // object that never reached the bucket. None turn back into uploads.
    bucket.data.lock().unwrap().reject_delete = false;
    let restarted = Delivery::new(pool.clone(), bucket.storage(4))
        .await
        .unwrap();
    make_retries_due(&pool).await;
    restarted.flush().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM payloads")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let page = a.post("fetch", json!({"map":other,"after":0}), 200).await;
    assert_eq!(page["events"][0]["body"], b64(b"opaque ciphertext"));
    let data = bucket.data.lock().unwrap();
    assert_eq!(data.uploads, uploads);
    assert_eq!(data.objects.len(), 2);
    assert!(
        data.objects
            .keys()
            .any(|key| key.starts_with("/moderation/"))
    );
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn an_editor_can_delete_for_everyone_and_reports_survive(pool: PgPool) {
    let app = service(pool.clone()).await;
    let a = Client::new(&app, 1);
    let b = Client::new(&app, 2);
    let c = Client::new(&app, 3);
    a.create().await;
    let key = a.invite(0, 1, 91, None).await;
    b.post("join", b.join(91, 11, &key), 200).await;
    c.post("join", c.join(91, 12, &key), 200).await;
    a.append(1, 2, b.admit(11, "viewer"), 200).await;
    b.post("cancel", req(11), 409).await;
    b.post(
        "report",
        json!({"map":MAP,"op":id(0),"reason":"other"}),
        200,
    )
    .await;
    let close = |head| json!({"map":MAP,"op":id(5),"expected":head});
    b.post("close", close(2), 403).await;
    c.post("close", close(2), 403).await;
    a.append(
        2,
        3,
        json!({"kind":"role","target":b.id,"role":"admin"}),
        200,
    )
    .await;
    a.append(3, 4, edit(), 200).await;
    b.post("close", close(3), 409).await;
    assert_eq!(b.fetch(0, 200).await["head"], 4);
    assert_eq!(c.status(12, 200).await["state"], "pending");
    let (first, retry) = tokio::join!(
        b.post("close", close(4), 200),
        b.post("close", close(4), 200),
    );
    assert_eq!(first, json!({}));
    assert_eq!(retry, first);
    a.post("close", json!({"map":MAP,"expected":4,"op":id(6)}), 410)
        .await;
    a.fetch(0, 410).await;
    b.fetch(4, 410).await;
    b.post("waiting", json!({"map":MAP}), 410).await;
    a.append(4, 6, edit(), 410).await;
    a.post("create", create(), 410).await;
    b.status(11, 410).await;
    assert_eq!(c.status(12, 200).await, json!({"state":"revoked"}));
    c.post("cancel", req(12), 200).await;
    c.post("join", c.join(91, 13, &key), 410).await;
    let preserved = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        "SELECT (SELECT head FROM maps WHERE closed),
                (SELECT count(*) FROM events),
                (SELECT count(*) FROM reports),
                (SELECT count(*) FROM invites WHERE NOT revoked)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(preserved, (4, 4, 1, 0));
    let cleared: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT FROM payloads)
            AND NOT EXISTS (SELECT FROM requests WHERE proof IS NOT NULL OR package IS NOT NULL)
            AND NOT EXISTS (SELECT FROM invites WHERE verifier IS NOT NULL)
            AND NOT EXISTS (SELECT FROM events WHERE body IS NOT NULL OR welcome IS NOT NULL
                            OR snapshot IS NOT NULL OR fields ? 'verifier')
            AND NOT EXISTS (SELECT FROM members WHERE NOT removed)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(cleared);
    // Active members can still send previously queued reports, including
    // for the last edit. Pending applicants are not reportable after closure.
    for (op, expected) in [(4, 200), (11, 200), (12, 410), (5, 410)] {
        a.post(
            "report",
            json!({"map":MAP,"op":id(op),"reason":"other"}),
            expected,
        )
        .await;
    }
}
