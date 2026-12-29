//! The service sees routing information and opaque MLS messages. All
//! authorization is checked again by the recipient before applying a change.
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{group, valid_hex};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sharing_identity::{Identity, PUBLIC_LEN, SIGNATURE_LEN, fingerprint, verify};

pub const MAX_BYTES: usize = 8 << 20;
const AUTH: &[u8] = b"cardinal.place/maps/auth/v1\0";
const MEMBER_ENVELOPE_LIMIT: usize = 32 * 1024;

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut r = [0u8; N];
    getrandom::fill(&mut r).map_err(|_| anyhow::anyhow!("device randomness unavailable"))?;
    Ok(r)
}

pub fn new_id() -> Result<String> {
    Ok(hex::encode(random::<16>()?))
}

pub fn encode(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn decode(s: &str) -> Result<Vec<u8>> {
    ensure!(s.len() <= MAX_BYTES * 4 / 3 + 4);
    let bytes = B64.decode(s)?;
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_BYTES);
    Ok(bytes)
}

pub struct Request {
    pub path: String,
    pub bytes: Vec<u8>,
    pub(crate) id: [u8; 32],
}

impl Request {
    pub fn sign(identity: &Identity, action: &str, json: &[u8]) -> Result<Self> {
        let path = format!("/v1/maps/{action}");
        let time = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        let nonce = random::<16>()?;
        let id = Sha256::new()
            .chain_update(identity.public())
            .chain_update(nonce)
            .finalize()
            .into();
        let body = [&time.to_be_bytes()[..], &nonce, json].concat();
        let sig = identity.sign(AUTH, &[path.as_bytes(), b"\n", &body].concat());
        let bytes = [identity.public(), &sig, &body].concat();
        ensure!(bytes.len() <= 32 << 20);
        Ok(Self { path, bytes, id })
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Viewer,
}

impl Role {
    pub fn can_edit(self) -> bool {
        self == Self::Admin
    }
    pub fn can_manage(self) -> bool {
        self == Self::Admin
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    // Keep the original tags for saved maps and pre-upgrade MLS events.
    Request,
    Viewer,
    Admin,
    // One request-only link, recoverable from an encrypted group grant.
    Shared,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Header {
    Edit,
    Profile,
    Link {
        invite: String,
        previous: Option<String>,
        verifier: String,
    },
    // Historical headers must serialize exactly as originally authenticated.
    Invite {
        invite: String,
        mode: Mode,
        verifier: String,
    },
    Revoke {
        invite: String,
    },
    Admit {
        request: String,
        target: String,
        role: Role,
    },
    Role {
        target: String,
        role: Role,
    },
    Remove {
        target: String,
    },
    Leave,
}

impl Header {
    pub fn aad(&self, map: &str, seq: u64, op: &str) -> Result<Vec<u8>> {
        ensure!(valid_hex(op, 32));
        // Canonical typed header, not arbitrary JSON supplied by the service.
        Ok(Sha256::digest(serde_json::to_vec(&(
            "cardinal.maps.v1",
            map,
            seq,
            op,
            self,
        ))?)
        .to_vec())
    }

    pub fn append(&self, map: &str, expected: u64, op: &str, body: &[u8]) -> Result<Value> {
        ensure!(body.len() <= MAX_BYTES);
        let mut v = serde_json::to_value(self)?;
        v["map"] = json!(map);
        v["expected"] = json!(expected);
        v["op"] = json!(op);
        v["body"] = json!(encode(body));
        Ok(v)
    }
}

pub fn snapshot_aad(
    map: &str,
    seq: u64,
    request: &str,
    target: &str,
    role: Role,
) -> Result<Vec<u8>> {
    Ok(Sha256::digest(serde_json::to_vec(&(
        "cardinal.maps.join.v1",
        map,
        seq,
        request,
        target,
        role,
    ))?)
    .to_vec())
}

/// Validate the exact bytes that are about to be signed, including retries
/// staged by an older client. Avoid rebuilding the request, since the
/// delivery service uses its digest for idempotency. The large fields borrow
/// from the queue and are decoded one at a time.
pub fn check_append(map: &str, expected: u64, op: &str, bytes: &[u8]) -> Result<()> {
    #[derive(Deserialize)]
    struct Append<'a> {
        map: &'a str,
        expected: u64,
        op: &'a str,
        body: &'a str,
        welcome: Option<&'a str>,
        snapshot: Option<&'a str>,
        #[serde(flatten)]
        metadata: Value,
    }

    let pending: Append<'_> = serde_json::from_slice(bytes)?;
    ensure!(
        valid_hex(map, 32)
            && pending.map == map
            && pending.op == op
            && pending.expected == expected
    );
    let seq = expected.checked_add(1).context("invalid sequence")?;
    let header = Header::deserialize(&pending.metadata)?;
    // A typed projection alone can silently ignore additional fields.
    ensure!(serde_json::to_value(&header)? == pending.metadata);
    let commit = matches!(header, Header::Admit { .. } | Header::Remove { .. });
    group::check_outgoing(
        map,
        &header.aad(map, seq, op)?,
        &decode(pending.body)?,
        commit,
    )?;

    match header {
        Header::Admit {
            request,
            target,
            role,
        } => {
            ensure!(valid_hex(&request, 32) && valid_hex(&target, 64));
            let aad = snapshot_aad(map, seq, &request, &target, role)?;
            group::check_outgoing(
                map,
                &aad,
                &decode(pending.snapshot.context("missing snapshot")?)?,
                false,
            )?;
            return group::check_welcome(&decode(pending.welcome.context("missing Welcome")?)?);
        }
        Header::Link {
            invite,
            previous,
            verifier,
        } => {
            ensure!(valid_hex(&invite, 32) && previous.as_ref().is_none_or(|p| valid_hex(p, 32)));
            ensure!(decode(&verifier)?.len() == 1952);
        }
        Header::Role { target, .. } | Header::Remove { target } => ensure!(valid_hex(&target, 64)),
        Header::Edit | Header::Profile | Header::Leave => {}
        Header::Invite { .. } | Header::Revoke { .. } => bail!("obsolete link operation"),
    }
    ensure!(pending.snapshot.is_none() && pending.welcome.is_none());
    Ok(())
}

#[derive(Deserialize)]
pub struct Event {
    pub seq: u64,
    pub op: String,
    pub sender: String,
    pub body: String,
    pub snapshot: Option<String>,
    #[serde(flatten)]
    pub header: Header,
}

impl Event {
    /// For the only two messages a viewer can post, check the original
    /// transport envelope against the MLS-bound installation. Freshness here
    /// is the authenticated log position, not the sender's wall clock.
    pub fn member_ciphertext(&self, map: &str) -> Result<Vec<u8>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Append {
            map: String,
            expected: u64,
            op: String,
            kind: String,
            body: String,
        }
        let envelope = decode(&self.body)?;
        ensure!(envelope.len() > PUBLIC_LEN + SIGNATURE_LEN + 24);
        ensure!(envelope.len() <= MEMBER_ENVELOPE_LIMIT);
        let (public, rest) = envelope.split_at(PUBLIC_LEN);
        let (signatures, signed) = rest.split_at(SIGNATURE_LEN);
        ensure!(fingerprint(public) == self.sender);
        ensure!(verify(
            AUTH,
            public,
            &[b"/v1/maps/append\n".as_slice(), signed].concat(),
            signatures
        ));
        let append: Append = serde_json::from_slice(&signed[24..])?;
        ensure!(append.expected.checked_add(1) == Some(self.seq));
        ensure!(append.map == map && append.op == self.op);
        ensure!(matches!(
            (&self.header, append.kind.as_str()),
            (Header::Profile, "profile") | (Header::Leave, "leave")
        ));
        decode(&append.body).context("invalid member message")
    }
}

#[derive(Deserialize)]
pub struct Page {
    pub head: u64,
    pub events: Vec<Event>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Applicant {
    pub invite: String,
    pub request: String,
    pub applicant: String,
    pub package: String,
    pub proof: String,
}

#[derive(Deserialize)]
pub struct Waiting {
    pub requests: Vec<Applicant>,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Status {
    Pending,
    Cancelled,
    Declined,
    Revoked,
    Admitted {
        seq: u64,
        welcome: String,
        snapshot: String,
        sender: String,
        role: Role,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Consent,
    Impersonation,
    Offensive,
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;
    use sharing_identity::Identity;

    #[test]
    fn outgoing_edits_allow_only_the_routing_header_and_private_mls_message() -> Result<()> {
        let map = new_id()?;
        let op = new_id()?;
        let mut session = group::Session::create(&map, &Identity::from_seed(&[7; 64]))?;
        let header = Header::Edit;
        let content = b"an offline note";
        let private = session.send(&header.aad(&map, 4, &op)?, content)?;
        let mut fields = header.append(&map, 3, &op, &private)?;
        let check = |fields: &Value| check_append(&map, 3, &op, &serde_json::to_vec(fields)?);
        check(&fields)?;
        fields["note"] = json!("an offline note");
        assert!(check(&fields).is_err());
        fields.as_object_mut().unwrap().remove("note");
        fields["body"] = json!(encode(content));
        assert!(check(&fields).is_err());
        let wrong_aad = session.send(b"an offline note", content)?;
        fields["body"] = json!(encode(&wrong_aad));
        assert!(check(&fields).is_err());
        Ok(())
    }

    #[test]
    fn admission_requires_a_private_commit_snapshot_and_mls_welcome() -> Result<()> {
        let map = new_id()?;
        let op = new_id()?;
        let request = new_id()?;
        let target = Identity::from_seed(&[2; 64]);
        let mut session = group::Session::create(&map, &Identity::from_seed(&[1; 64]))?;
        let header = Header::Admit {
            request: request.clone(),
            target: target.id(),
            role: Role::Viewer,
        };
        let (_, bytes) = group::key_package(&map, &target, None)?;
        let package = group::validate_package(&map, &target.id(), &bytes)?;
        let (_, commit, welcome) = session.admit(&header.aad(&map, 1, &op)?, package)?;
        let aad = snapshot_aad(&map, 1, &request, &target.id(), Role::Viewer)?;
        let snapshot = session.send(&aad, b"initial map contents")?;
        let mut fields = header.append(&map, 0, &op, &commit)?;
        fields["welcome"] = json!(encode(&welcome));
        fields["snapshot"] = json!(encode(&snapshot));
        let check = |fields: &Value| check_append(&map, 0, &op, &serde_json::to_vec(fields)?);
        check(&fields)?;
        fields["snapshot"] = json!(encode(&welcome));
        assert!(check(&fields).is_err());
        fields["snapshot"] = json!(encode(&snapshot));
        fields["welcome"] = json!(encode(&snapshot));
        assert!(check(&fields).is_err());
        Ok(())
    }
}
