//! Authorization is serialized with the event it protects. The service
//! checks routing metadata. Clients also verify the actual MLS message,
//! application roles and sender before applying anything.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Postgres, Transaction};

use crate::{
    Delivery, Error, MAX_PAYLOAD, Result,
    auth::{self, Signed},
    limits::Write,
    random_id,
    wire::{
        self, Append, Close, Event, Fetch, Join, OperationId, Report, RequestId, Waiting, binary,
        encoded, id, installation, parse,
    },
};

const PENDING_LIMIT: i64 = 64;
const PACKAGE_LIMIT: usize = 128 * 1024;
const PAGE_BYTES: i64 = 2 * 1024 * 1024;
const MEMBER_ENVELOPE_LIMIT: usize = 32 * 1024;

#[derive(sqlx::FromRow)]
struct Member {
    role: String,
    admitted: i64,
    removed: bool,
    leaving: bool,
}

impl Member {
    fn require_admin(&self) -> Result<()> {
        if self.role == "admin" && !self.leaving {
            Ok(())
        } else {
            Err(Error::Forbidden)
        }
    }
}

async fn membership_record(db: &mut PgConnection, map: &str, who: &str) -> Result<Member> {
    sqlx::query_as::<_, Member>(
        "SELECT role, admitted, removed, leaving FROM members WHERE map = $1 AND installation = $2",
    )
    .bind(id(map)?)
    .bind(installation(who)?)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Forbidden)
}

async fn member(db: &mut PgConnection, map: &str, who: &str) -> Result<Member> {
    let current = membership_record(db, map, who).await?;
    if current.removed {
        return Err(Error::Gone);
    }
    Ok(current)
}

#[derive(sqlx::FromRow)]
struct MapState {
    head: i64,
    closed: bool,
}

impl MapState {
    fn open_head(&self) -> Result<i64> {
        if self.closed {
            Err(Error::Gone)
        } else {
            Ok(self.head)
        }
    }
}

async fn lock(db: &mut PgConnection, map: &str) -> Result<MapState> {
    sqlx::query_as("SELECT head, closed FROM maps WHERE id = $1 FOR UPDATE")
        .bind(id(map)?)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Missing)
}

async fn replay(
    db: &mut PgConnection,
    signed: &Signed,
    map: &str,
    op: &str,
    action: &str,
) -> Result<Option<i64>> {
    let row = sqlx::query_scalar::<_, i64>(
        "SELECT CASE WHEN map = $2 AND sender = $3 AND action = $4 AND digest = $5
                     THEN coalesce(seq, 0) ELSE -1 END
         FROM operations WHERE op = $1",
    )
    .bind(id(op)?)
    .bind(map)
    .bind(&signed.actor)
    .bind(action)
    .bind(signed.digest.as_slice())
    .fetch_optional(db)
    .await?;
    if row == Some(-1) {
        Err(Error::Conflict)
    } else {
        Ok(row)
    }
}

async fn record(
    db: &mut PgConnection,
    signed: &Signed,
    map: &str,
    op: &str,
    action: &str,
    seq: Option<i64>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO operations (op, map, sender, action, digest, seq) VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(id(op)?)
    .bind(map)
    .bind(&signed.actor)
    .bind(action)
    .bind(signed.digest.as_slice())
    .bind(seq)
    .execute(db)
    .await?;
    Ok(())
}

impl Delivery {
    pub(super) async fn dispatch(&self, action: &str, signed: &Signed) -> Result<Value> {
        let body = signed.payload();
        match action {
            "create" => self.create(signed, parse(body)?).await,
            "close" => self.close(signed, parse(body)?).await,
            "append" => self.append(signed, parse(body)?).await,
            "withdraw" => self.withdraw(&signed.actor, parse(body)?).await,
            "fetch" => self.fetch(&signed.actor, parse(body)?).await,
            "join" => self.join(signed, parse(body)?).await,
            "waiting" => self.waiting(&signed.actor, parse(body)?).await,
            "decline" => self.decline(&signed.actor, parse(body)?).await,
            "cancel" => self.cancel(&signed.actor, parse(body)?).await,
            "status" => self.status(&signed.actor, parse(body)?).await,
            "report" => self.report(&signed.actor, parse(body)?).await,
            _ => Err(Error::Missing),
        }
    }

    async fn reader(&self) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.db.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    async fn create(&self, signed: &Signed, OperationId { map, op }: OperationId) -> Result<Value> {
        let mut tx = self.db.begin().await?;
        let new = sqlx::query("INSERT INTO maps (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(id(&map)?)
            .execute(&mut *tx)
            .await?;
        if new.rows_affected() == 0 {
            lock(&mut tx, &map).await?.open_head()?;
            return match replay(&mut tx, signed, &map, &op, "create").await? {
                Some(_) => Ok(json!({"head": 0})),
                None => Err(Error::Conflict),
            };
        }
        self.limits
            .charge(&mut tx, &signed.actor, Write::Map)
            .await?;
        record(&mut tx, signed, &map, &op, "create", Some(0)).await?;
        sqlx::query(
            "INSERT INTO members (map, installation, role, admitted) VALUES ($1, $2, 'admin', 0)",
        )
        .bind(&map)
        .bind(&signed.actor)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(json!({"head": 0}))
    }

    async fn close(&self, signed: &Signed, close: Close) -> Result<Value> {
        let Close { map, op, expected } = close;
        if expected < 0 {
            return Err(Error::Invalid);
        }
        let mut tx = self.db.begin().await?;
        let state = lock(&mut tx, &map).await?;
        if replay(&mut tx, signed, &map, &op, "close").await?.is_some() {
            return Ok(json!({}));
        }
        let head = state.open_head()?;
        member(&mut tx, &map, &signed.actor)
            .await?
            .require_admin()?;
        if expected != head {
            return Err(Error::Conflict);
        }
        record(&mut tx, signed, &map, &op, "close", None).await?;
        // A closed map has no next MLS epoch. Revoke access and retire
        // every payload in the same transaction as the signed close.
        sqlx::query(include_str!("delete_map.sql"))
            .bind(&map)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE members SET removed = true WHERE map = $1 AND NOT removed")
            .bind(&map)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE maps SET closed = true WHERE id = $1")
            .bind(&map)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(json!({}))
    }

    // The sender needs the result of a previous admission or role change
    // without retrying it after a local block. Serialize this with append.
    async fn withdraw(&self, actor: &str, OperationId { map, op }: OperationId) -> Result<Value> {
        let mut tx = self.db.begin().await?;
        lock(&mut tx, &map).await?.open_head()?;
        member(&mut tx, &map, actor).await?;
        let seq = sqlx::query_scalar::<_, i64>(
            "SELECT seq FROM operations WHERE map = $1 AND op = $2 AND sender = $3 AND action = 'append'",
        ).bind(&map).bind(id(&op)?).bind(actor).fetch_optional(&mut *tx).await?;
        if seq.is_none() {
            auth::withdraw(&mut tx, &map, actor, &op).await?;
        }
        tx.commit().await?;
        Ok(json!({"seq": seq}))
    }

    async fn append(&self, signed: &Signed, append: Append) -> Result<Value> {
        let Append {
            map,
            expected,
            op,
            body,
            event,
        } = append;
        if expected < 0 {
            return Err(Error::Invalid);
        }
        let mut tx = self.db.begin().await?;
        let head = lock(&mut tx, &map).await?.open_head()?;
        if let Some(seq) = replay(&mut tx, signed, &map, &op, "append").await? {
            return Ok(json!({"seq": seq}));
        }
        let actor = member(&mut tx, &map, &signed.actor).await?;
        if actor.leaving {
            return Err(Error::Forbidden);
        }
        if !matches!(event, Event::Profile {} | Event::Leave {}) {
            actor.require_admin()?;
        }
        if head != expected {
            return Err(Error::Conflict);
        }
        auth::check_withdrawal(&mut tx, &map, &signed.actor, &op).await?;
        // No more application data until a peer's MLS Remove rotates the
        // keys. Merely denying the leaver a fetch cannot provide this.
        if !matches!(event, Event::Remove { .. } | Event::Leave {})
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM members WHERE map = $1 AND leaving AND NOT removed)",
            )
            .bind(&map)
            .fetch_one(&mut *tx)
            .await?
        {
            return Err(Error::Conflict);
        }
        let seq = head.checked_add(1).ok_or(Error::Conflict)?;
        // A viewer can only set their own name or request their own
        // departure. Preserve the original signed request for these events
        // so peers can attribute even an unreadable ciphertext. No new
        // signature or server signing key is needed.
        let personal = matches!(event, Event::Profile {} | Event::Leave {});
        if personal && signed.envelope.len() > MEMBER_ENVELOPE_LIMIT {
            return Err(Error::Large);
        }
        // A writer at their daily allowance can still end access. A Leave
        // or Remove consumes an existing membership and cannot be repeated.
        if !matches!(event, Event::Leave {} | Event::Remove { .. }) {
            self.limits
                .charge(&mut tx, &signed.actor, Write::Upload(signed.envelope.len()))
                .await?;
        }
        let ciphertext = binary(&body, MAX_PAYLOAD)?;
        let body = if personal {
            signed.envelope.as_ref()
        } else {
            &ciphertext
        };
        let mut welcome_id = None;
        let mut snapshot_id = None;
        match &event {
            Event::Edit {} | Event::Profile {} => {}
            Event::Link {
                invite,
                previous,
                verifier,
            } => {
                let verifier = binary(verifier, 1952)?;
                if verifier.len() != 1952 {
                    return Err(Error::Invalid);
                }
                // Replacing a link requires naming the current one. A stale
                // first share or reset cannot cancel a newer set of requests.
                if let Some(old) = previous {
                    revoke(&mut tx, &map, Revoke::Link(id(old)?)).await?;
                }
                let added = sqlx::query(
                    "INSERT INTO invites (map, invite, mode, verifier, issuer)
                     VALUES ($1,$2,'request',$3,$4) ON CONFLICT DO NOTHING",
                )
                .bind(&map)
                .bind(id(invite)?)
                .bind(verifier)
                .bind(&signed.actor)
                .execute(&mut *tx)
                .await?;
                if added.rows_affected() != 1 {
                    return Err(Error::Conflict);
                }
            }
            Event::Admit {
                request,
                target,
                role,
                welcome,
                snapshot,
            } => {
                admit(&mut tx, &map, seq, request, target, role).await?;
                welcome_id = Some(
                    self.storage
                        .save(&mut tx, &binary(welcome, MAX_PAYLOAD)?)
                        .await?,
                );
                snapshot_id = Some(
                    self.storage
                        .save(&mut tx, &binary(snapshot, MAX_PAYLOAD)?)
                        .await?,
                );
            }
            Event::Role { target, role } => {
                if target == &signed.actor {
                    return Err(Error::Conflict);
                }
                // A stale target conflicts with this change. Keep 403 and
                // 410 for the caller's own access and the map's status.
                let changed = sqlx::query(
                    "UPDATE members SET role = $3 WHERE map = $1 AND installation = $2
                     AND NOT removed AND NOT leaving AND role <> $3",
                )
                .bind(&map)
                .bind(installation(target)?)
                .bind(wire::role(role)?)
                .execute(&mut *tx)
                .await?;
                if changed.rows_affected() != 1 {
                    return Err(Error::Conflict);
                }
                require_admin_left(&mut tx, &map).await?;
                if role == "viewer" {
                    revoke(&mut tx, &map, Revoke::Issuer(target)).await?;
                }
            }
            Event::Remove { target } => {
                // An MLS Commit cannot remove its own sender. A departing
                // member instead posts a leave request for a peer to process.
                if target == &signed.actor {
                    return Err(Error::Conflict);
                }
                let changed = sqlx::query(
                    "UPDATE members SET removed = true
                     WHERE map = $1 AND installation = $2 AND NOT removed",
                )
                .bind(&map)
                .bind(installation(target)?)
                .execute(&mut *tx)
                .await?;
                if changed.rows_affected() != 1 {
                    return Err(Error::Conflict);
                }
                require_admin_left(&mut tx, &map).await?;
                revoke(&mut tx, &map, Revoke::Issuer(target)).await?;
            }
            Event::Leave {} => {
                let changed = sqlx::query(
                    "UPDATE members SET leaving = true WHERE map = $1 AND installation = $2 AND NOT leaving",
                ).bind(&map).bind(&signed.actor).execute(&mut *tx).await?;
                if changed.rows_affected() == 0 {
                    return Err(Error::Conflict);
                }
                require_admin_left(&mut tx, &map).await?;
                revoke(&mut tx, &map, Revoke::Issuer(&signed.actor)).await?;
            }
        }
        let body_id = self.storage.save(&mut tx, body).await?;
        record(&mut tx, signed, &map, &op, "append", Some(seq)).await?;
        sqlx::query(
            "INSERT INTO events (map, seq, fields, body, welcome, snapshot) VALUES ($1,$2,$3,$4,$5,$6)",
        ).bind(&map).bind(seq).bind(sqlx::types::Json(&event)).bind(body_id)
            .bind(welcome_id).bind(snapshot_id).execute(&mut *tx).await?;
        sqlx::query("UPDATE maps SET head = $2 WHERE id = $1")
            .bind(&map)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(json!({"seq": seq}))
    }

    async fn fetch(&self, actor: &str, Fetch { map, after }: Fetch) -> Result<Value> {
        if after < 0 {
            return Err(Error::Invalid);
        }
        let mut tx = self.reader().await?;
        let head = sqlx::query_as::<_, MapState>("SELECT head, closed FROM maps WHERE id = $1")
            .bind(id(&map)?)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Missing)?
            .open_head()?;
        let member = member(&mut tx, &map, actor).await?;
        if member.leaving {
            return Err(Error::Gone);
        }
        if after > head {
            return Err(Error::Conflict);
        }
        #[derive(sqlx::FromRow)]
        struct Item {
            seq: i64,
            op: String,
            sender: String,
            fields: Value,
            body: i64,
            snapshot: Option<i64>,
            size: i64,
        }
        // Query lengths before loading any bytes. An unusually large
        // message can always be delivered alone, so cursors can't get stuck.
        let rows = sqlx::query_as::<_, Item>(
            "SELECT e.seq, o.op, o.sender, e.fields, e.body, e.snapshot,
                    b.size_bytes::bigint + coalesce(s.size_bytes, 0) AS size
             FROM events e JOIN operations o USING (map, seq)
             JOIN payloads b ON b.id = e.body LEFT JOIN payloads s ON s.id = e.snapshot
             WHERE e.map = $1 AND e.seq > $2 ORDER BY e.seq LIMIT 64",
        )
        .bind(&map)
        .bind(after.max(member.admitted))
        .fetch_all(&mut *tx)
        .await?;
        let mut total = 0i64;
        let mut count = 0;
        let mut objects = 0;
        for row in &rows {
            if total + row.size > PAGE_BYTES && count > 0 {
                break;
            }
            total += row.size;
            count += 1;
            objects += 1 + usize::from(row.snapshot.is_some());
        }
        self.traffic.read(actor, total, objects)?;
        let mut events = Vec::with_capacity(count);
        for row in rows.into_iter().take(count) {
            let mut event = row.fields;
            event["seq"] = json!(row.seq);
            event["op"] = Value::String(row.op);
            event["sender"] = Value::String(row.sender);
            event["body"] = Value::String(encoded(&self.storage.read(&mut tx, row.body).await?));
            if let Some(s) = row.snapshot {
                event["snapshot"] = Value::String(encoded(&self.storage.read(&mut tx, s).await?));
            }
            events.push(event);
        }
        tx.commit().await?;
        Ok(json!({"head": head, "events": events}))
    }
}

enum Revoke<'a> {
    Link(&'a str),
    Issuer(&'a str),
}

// Revocation is part of the policy event. The map row is still locked,
// so an approval cannot slip between invalidating the link and its requests.
async fn revoke(db: &mut PgConnection, map: &str, which: Revoke<'_>) -> Result<()> {
    let (link, issuer) = match which {
        Revoke::Link(id) => (Some(id), None),
        Revoke::Issuer(id) => (None, Some(id)),
    };
    let changed: bool = sqlx::query_scalar(
        "WITH revoked AS (
            UPDATE invites SET revoked = true
            WHERE map = $1 AND NOT revoked AND
                (invite = $2 OR issuer = $3) RETURNING invite
         ), cancelled AS (
            UPDATE requests SET state = 'revoked' WHERE map = $1 AND state = 'pending'
            AND invite IN (SELECT invite FROM revoked)
         ) SELECT EXISTS (SELECT FROM revoked)",
    )
    .bind(map)
    .bind(link)
    .bind(issuer)
    .fetch_one(db)
    .await?;
    if !changed && link.is_some() {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn require_admin_left(db: &mut PgConnection, map: &str) -> Result<()> {
    let available: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM members WHERE map = $1 AND role = 'admin' AND NOT removed AND NOT leaving)",
    ).bind(map).fetch_one(db).await?;
    if available {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

async fn admit(
    db: &mut PgConnection,
    map: &str,
    seq: i64,
    request: &str,
    target: &str,
    role: &str,
) -> Result<()> {
    let role = wire::role(role)?;
    let changed = sqlx::query(
        "UPDATE requests r SET state = 'admitted', admitted = $4
         FROM invites i
         WHERE r.map = $1 AND r.request = $2 AND r.applicant = $3 AND r.state = 'pending'
           AND i.map = r.map AND i.invite = r.invite AND NOT i.revoked",
    )
    .bind(map)
    .bind(id(request)?)
    .bind(installation(target)?)
    .bind(seq)
    .execute(&mut *db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    let added = sqlx::query(
        "INSERT INTO members (map, installation, role, admitted) VALUES ($1,$2,$3,$4)
         ON CONFLICT (map, installation) DO UPDATE
         SET role = excluded.role, admitted = excluded.admitted, removed = false, leaving = false
         WHERE members.removed",
    )
    .bind(map)
    .bind(target)
    .bind(role)
    .bind(seq)
    .execute(db)
    .await?;
    if added.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

impl Delivery {
    async fn join(&self, signed: &Signed, join: Join) -> Result<Value> {
        let Join {
            map,
            request,
            invite,
            package,
            proof,
        } = join;
        let package = binary(&package, PACKAGE_LIMIT)?;
        let proof = binary(&proof, 3309)?;
        let mut tx = self.db.begin().await?;
        lock(&mut tx, &map).await?.open_head()?;
        if replay(&mut tx, signed, &map, &request, "join")
            .await?
            .is_some()
        {
            return Ok(json!({}));
        }
        auth::check_withdrawal(&mut tx, &map, &signed.actor, &request).await?;
        let (verifier, revoked) = sqlx::query_as::<_, (Vec<u8>, bool)>(
            "SELECT verifier, revoked FROM invites WHERE map = $1 AND invite = $2",
        )
        .bind(&map)
        .bind(id(&invite)?)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Missing)?;
        if revoked {
            return Err(Error::Gone);
        }
        auth::verify_join(
            &verifier,
            &proof,
            &map,
            &invite,
            &request,
            &signed.actor,
            &package,
        )?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM members WHERE map = $1 AND installation = $2 AND NOT removed)",
        ).bind(&map).bind(&signed.actor).fetch_one(&mut *tx).await?;
        if active {
            return Err(Error::Conflict);
        }
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM requests WHERE map = $1 AND state = 'pending'",
        )
        .bind(&map)
        .fetch_one(&mut *tx)
        .await?;
        if pending >= PENDING_LIMIT {
            return Err(Error::Busy);
        }
        self.limits
            .charge(&mut tx, &signed.actor, Write::Upload(signed.envelope.len()))
            .await?;
        record(&mut tx, signed, &map, &request, "join", None).await?;
        let package_id = self.storage.save(&mut tx, &package).await?;
        sqlx::query(
            "INSERT INTO requests (request, map, invite, applicant, package, proof)
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(request)
        .bind(&map)
        .bind(invite)
        .bind(&signed.actor)
        .bind(package_id)
        .bind(proof)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(json!({}))
    }

    async fn waiting(&self, actor: &str, Waiting { map }: Waiting) -> Result<Value> {
        let mut tx = self.reader().await?;
        member(&mut tx, &map, actor).await?.require_admin()?;
        #[derive(sqlx::FromRow)]
        struct WaitingRow {
            invite: String,
            request: String,
            applicant: String,
            package: i64,
            proof: Vec<u8>,
            size_bytes: i32,
        }
        let rows = sqlx::query_as::<_, WaitingRow>(
            "SELECT invite, request, applicant, package, proof, p.size_bytes
             FROM requests r JOIN payloads p ON r.package = p.id
             WHERE r.map = $1 AND r.state = 'pending' ORDER BY package",
        )
        .bind(&map)
        .fetch_all(&mut *tx)
        .await?;
        let total = rows.iter().map(|row| i64::from(row.size_bytes)).sum();
        self.traffic.read(actor, total, rows.len())?;
        let mut requests = Vec::with_capacity(rows.len());
        for row in rows {
            let package = self.storage.read(&mut tx, row.package).await?;
            requests.push(json!({
                "invite": row.invite,
                "request": row.request,
                "applicant": row.applicant,
                "package": encoded(&package),
                "proof": encoded(&row.proof),
            }));
        }
        tx.commit().await?;
        Ok(json!({"requests": requests}))
    }

    async fn decline(&self, actor: &str, RequestId { map, request }: RequestId) -> Result<Value> {
        let mut tx = self.db.begin().await?;
        lock(&mut tx, &map).await?.open_head()?;
        member(&mut tx, &map, actor).await?.require_admin()?;
        let changed = sqlx::query(
            "UPDATE requests SET state = 'declined'
             WHERE map = $1 AND request = $2 AND state IN ('pending', 'declined')",
        )
        .bind(&map)
        .bind(id(&request)?)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() == 0 {
            return Err(Error::Conflict);
        }
        tx.commit().await?;
        Ok(json!({}))
    }

    async fn cancel(&self, actor: &str, RequestId { map, request }: RequestId) -> Result<Value> {
        let mut tx = self.db.begin().await?;
        // A cancelled, declined or revoked request needs no further action,
        // even if the map has closed. An admission has to be undone via MLS.
        lock(&mut tx, &map).await?;
        let Some((applicant, state)) = sqlx::query_as::<_, (String, String)>(
            "SELECT applicant, state FROM requests WHERE map = $1 AND request = $2",
        )
        .bind(&map)
        .bind(id(&request)?)
        .fetch_optional(&mut *tx)
        .await?
        else {
            auth::withdraw(&mut tx, &map, actor, &request).await?;
            tx.commit().await?;
            return Ok(json!({}));
        };
        if applicant != actor {
            return Err(Error::Forbidden);
        }
        if state == "admitted" {
            return Err(Error::Conflict);
        }
        if state == "pending" {
            sqlx::query("UPDATE requests SET state = 'cancelled' WHERE request = $1")
                .bind(request)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(json!({}))
    }

    async fn status(&self, actor: &str, RequestId { map, request }: RequestId) -> Result<Value> {
        let mut tx = self.reader().await?;
        let (state, admitted, applicant) = sqlx::query_as::<_, (String, Option<i64>, String)>(
            "SELECT state, admitted, applicant FROM requests WHERE map = $1 AND request = $2",
        )
        .bind(id(&map)?)
        .bind(id(&request)?)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Missing)?;
        if applicant != actor {
            return Err(Error::Forbidden);
        }
        let Some(seq) = admitted else {
            return Ok(json!({"state": state}));
        };
        // The user may have joined again. An old request cannot fetch a
        // Welcome or snapshot that predates the current admission.
        let current = member(&mut tx, &map, actor).await?;
        if current.leaving || current.admitted != seq {
            return Err(Error::Gone);
        }
        let (sender, role, welcome, snapshot, size) = sqlx::query_as::<_, (String, String, i64, i64, i64)>(
            "SELECT o.sender, e.fields->>'role', e.welcome, e.snapshot, w.size_bytes::bigint + s.size_bytes
             FROM events e JOIN operations o USING (map, seq)
             JOIN payloads w ON w.id = e.welcome JOIN payloads s ON s.id = e.snapshot
             WHERE e.map = $1 AND e.seq = $2",
        )
        .bind(&map)
        .bind(seq)
        .fetch_one(&mut *tx)
        .await?;
        self.traffic.read(actor, size, 2)?;
        let welcome = self.storage.read(&mut tx, welcome).await?;
        let snapshot = self.storage.read(&mut tx, snapshot).await?;
        tx.commit().await?;
        Ok(json!({
            "state": state, "seq": seq, "sender": sender, "role": role,
            "welcome": encoded(&welcome), "snapshot": encoded(&snapshot),
        }))
    }

    async fn report(&self, actor: &str, report: Report) -> Result<Value> {
        let (map, reason) = match &report {
            Report::Operation { map, reason, .. } | Report::Map { map, reason, .. } => {
                (map, reason)
            }
        };
        if !matches!(
            reason.as_str(),
            "consent" | "impersonation" | "offensive" | "other"
        ) {
            return Err(Error::Invalid);
        }
        let mut tx = self.db.begin().await?;
        lock(&mut tx, map).await?;
        let member = membership_record(&mut tx, map, actor).await?;
        let case_id = random_id()?;
        let mut submission = json!({
            "kind": "map", "id": case_id, "reason": reason, "reporter": actor, "at": auth::now_ms()?,
        });
        let hash = Sha256::new().chain_update(actor);
        let dedup = match &report {
            Report::Operation { op, .. } => {
                let subject = report_subject(&mut tx, &member, map, actor, op).await?;
                submission["op"] = json!(op);
                submission["subject"] = json!(subject);
                hash.chain_update(op)
            }
            Report::Map {
                submission: retry_id,
                details,
                ..
            } => {
                // A former member can finish an offline report. Creation
                // always predates membership and identifies the map without
                // assigning blame to its creator or most recent editor.
                if !wire::valid_details(details) {
                    return Err(Error::Invalid);
                }
                let creation = sqlx::query_scalar::<_, String>(
                    "SELECT op FROM operations WHERE map = $1 AND seq = 0",
                )
                .bind(map)
                .fetch_one(&mut *tx)
                .await?;
                submission["op"] = json!(creation);
                submission["target"] = json!("map");
                if !details.trim().is_empty() {
                    submission["details"] = json!(details.trim());
                }
                // Retain no digest of the reporter's text after delivery.
                hash.chain_update(b"map-report")
                    .chain_update(creation)
                    .chain_update(id(retry_id)?)
            }
        }
        .finalize();
        let created = sqlx::query(
            "INSERT INTO reports (id, dedup, submission) VALUES ($1,$2,$3)
             ON CONFLICT (dedup) DO NOTHING",
        )
        .bind(case_id)
        .bind(dedup.as_slice())
        .bind(submission)
        .execute(&mut *tx)
        .await?;
        if created.rows_affected() != 0 {
            self.limits.charge(&mut tx, actor, Write::Report).await?;
        }
        tx.commit().await?;
        Ok(json!({}))
    }
}

async fn report_subject(
    db: &mut PgConnection,
    member: &Member,
    map: &str,
    actor: &str,
    op: &str,
) -> Result<String> {
    // An admitted member's original request identifies their profile
    // until they update it. Only admins can see unaccepted requests.
    // A report queued offline can outlive membership. Require the
    // referenced operation (or admission) to precede the actor's removal
    // from their latest membership. A member still present when the map
    // was deleted may report through its final event. Neither case
    // restores read access.
    let (subject, private_request) = sqlx::query_as::<_, (String, bool)>(
        "SELECT o.sender, coalesce(r.state <> 'admitted', false)
             FROM operations o LEFT JOIN requests r ON r.request = o.op
             WHERE o.map = $1 AND o.op = $2 AND
                (NOT $3 OR coalesce(o.seq, r.admitted) <= coalesce(
                    (SELECT min(e.seq) - 1 FROM events e
                     WHERE e.map = o.map AND e.seq > $4
                       AND e.fields->>'kind' = 'remove' AND e.fields->>'target' = $5),
                    (SELECT head FROM maps WHERE id = o.map AND closed)
                ))",
    )
    .bind(map)
    .bind(id(op)?)
    .bind(member.removed)
    .bind(member.admitted)
    .bind(actor)
    .fetch_optional(db)
    .await?
    .ok_or(if member.removed {
        Error::Gone
    } else {
        Error::Missing
    })?;
    if private_request {
        if member.removed {
            return Err(Error::Gone);
        }
        member.require_admin()?;
    }
    Ok(subject)
}
