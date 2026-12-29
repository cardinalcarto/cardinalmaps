//! The access policy is authenticated with MLS, outside the Loro document.
//! Membership changes, policies and the document share one ordered cursor.
use crate::{
    document::{Change, Contents, Document, Edit, Item, valid_name},
    group::{self, Saved, Session},
    invite::{Grant, Link},
    valid_hex,
    wire::{
        Applicant, Event, Header, MAX_BYTES, Mode, Reason, Role, Status, decode, encode,
        snapshot_aad,
    },
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sharing_identity::Identity;
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub role: Role,
    pub name: String,
    /// Creation, join request or most recent profile operation.
    pub op: String,
    pub leaving: bool,
}
impl Member {
    fn new(role: Role, op: &str) -> Self {
        Self {
            role,
            name: String::new(),
            op: op.into(),
            leaving: false,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Policy {
    pub members: BTreeMap<String, Member>,
    pub invites: BTreeMap<String, Grant>,
}

impl Policy {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.members
                .values()
                .any(|m| !m.leaving && m.role.can_manage()),
            "map needs an admin"
        );
        for (id, m) in &self.members {
            ensure!(valid_hex(id, 64) && valid_hex(&m.op, 32));
            ensure!(m.name.is_empty() || valid_name(&m.name));
        }
        ensure!(self.invites.len() <= 1 || self.link().is_none());
        for (id, grant) in &self.invites {
            ensure!(valid_hex(id, 32) && self.admin(&grant.issuer));
            grant.validate()?;
        }
        Ok(())
    }

    /// Legacy grants stay readable for log replay but have all expired.
    pub fn link(&self) -> Option<&str> {
        self.invites
            .iter()
            .find_map(|(id, grant)| (grant.mode == Mode::Shared).then_some(id.as_str()))
    }

    pub fn admin(&self, who: &str) -> bool {
        self.members
            .get(who)
            .is_some_and(|m| m.role.can_manage() && !m.leaving)
    }

    pub fn other_admin(&self, who: &str) -> bool {
        self.members.keys().any(|id| id != who && self.admin(id))
    }

    pub fn authorize(&self, sender: &str, header: &Header) -> Result<()> {
        let member = self.members.get(sender).context("unknown sender")?;
        ensure!(!member.leaving);
        // A Leave is a request for a peer to rotate the MLS epoch. Until it
        // does, the departing installation still holds decryption keys.
        if !matches!(header, Header::Remove { .. } | Header::Leave) {
            ensure!(!self.members.values().any(|m| m.leaving));
        }
        match header {
            Header::Edit => ensure!(member.role.can_edit()),
            Header::Profile => {}
            Header::Leave => ensure!(!member.role.can_manage() || self.other_admin(sender)),
            _ => ensure!(member.role.can_manage()),
        }
        match header {
            Header::Admit {
                target, request, ..
            } => {
                ensure!(
                    valid_hex(request, 32)
                        && valid_hex(target, 64)
                        && !self.members.contains_key(target)
                );
            }
            Header::Role { target, .. } | Header::Remove { target } => {
                ensure!(self.members.contains_key(target));
                ensure!(target != sender, "use leave to resign");
            }
            Header::Link {
                invite, previous, ..
            } => {
                ensure!(self.link() == previous.as_deref());
                ensure!(valid_hex(invite, 32) && !self.invites.contains_key(invite))
            }
            Header::Invite { invite, mode, .. } => {
                ensure!(*mode != Mode::Shared && self.link().is_none());
                ensure!(valid_hex(invite, 32) && !self.invites.contains_key(invite))
            }
            Header::Revoke { invite } => ensure!(self.invites.contains_key(invite)),
            _ => {}
        }
        Ok(())
    }

    fn apply(&mut self, sender: &str, op: &str, header: &Header, payload: Payload) -> Result<()> {
        match (header, payload) {
            (Header::Profile, Payload::Profile(name)) => {
                let m = self.members.get_mut(sender).context("unknown member")?;
                m.name = name;
                m.op = op.into();
            }
            (
                Header::Link {
                    invite, verifier, ..
                }
                | Header::Invite {
                    invite, verifier, ..
                },
                Payload::Invite(nonce),
            ) => {
                let mode = if let Header::Invite { mode, .. } = header {
                    *mode
                } else {
                    self.invites.clear();
                    Mode::Shared
                };
                self.invites.insert(
                    invite.clone(),
                    Grant {
                        issuer: sender.into(),
                        op: op.into(),
                        mode,
                        nonce,
                        verifier: verifier.clone(),
                    },
                );
            }
            (Header::Revoke { invite }, Payload::Policy) => {
                self.invites.remove(invite);
            }
            (Header::Role { target, role }, Payload::Policy) => {
                let m = self.members.get_mut(target).context("unknown target")?;
                ensure!(!m.leaving);
                m.role = *role;
            }
            (
                Header::Admit {
                    target,
                    request,
                    role,
                },
                Payload::Policy,
            ) => {
                self.members
                    .insert(target.clone(), Member::new(*role, request));
            }
            (Header::Remove { target }, Payload::Policy) => {
                self.members.remove(target);
            }
            (Header::Leave, Payload::Policy) => {
                self.members
                    .get_mut(sender)
                    .context("unknown member")?
                    .leaving = true;
            }
            _ => bail!("unexpected map control message"),
        }
        self.invites.retain(|_, g| {
            self.members
                .get(&g.issuer)
                .is_some_and(|m| m.role.can_manage() && !m.leaving)
        });
        self.validate()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Shared {
    pub policy: Policy,
    pub doc: Document,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Replica {
    pub seq: u64,
    pub session: Saved,
    pub shared: Shared,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
    pub op: String,
    pub command: Command,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Command {
    Edit {
        edit: Edit,
        delta: Vec<u8>,
    },
    Profile(String),
    Invite {
        invite: String,
        grant: Grant,
    },
    Revoke(String),
    Admit {
        applicant: Applicant,
        role: Role,
    },
    Decline(String),
    Role {
        target: String,
        role: Role,
    },
    Remove(String),
    Leave,
    Close,
    Report {
        op: String,
        reason: Reason,
    },
    // Append to preserve the postcard tags of existing offline work.
    ReportMap {
        reason: Reason,
        details: String,
    },
    Link {
        invite: String,
        previous: Option<String>,
        grant: Grant,
    },
}

impl Command {
    /// Blocking must not withdraw a demotion or removal.
    pub fn grant_target(&self) -> Option<&str> {
        match self {
            Self::Admit { applicant, .. } => Some(&applicant.applicant),
            Self::Role {
                target,
                role: Role::Admin,
            } => Some(target),
            _ => None,
        }
    }

    pub fn is_report(&self) -> bool {
        matches!(self, Self::Report { .. } | Self::ReportMap { .. })
    }
}

#[derive(Serialize, Deserialize)]
enum Payload {
    Policy,
    Invite([u8; 32]),
    Profile(String),
    Edit(Vec<u8>),
    Snapshot(Shared),
}

impl Payload {
    fn encode(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_allocvec(&(1u8, self))?)
    }
    fn decode(data: &[u8]) -> Result<Self> {
        let ((v, content), rest): ((u8, Self), _) = postcard::take_from_bytes(data)?;
        ensure!(v == 1 && rest.is_empty());
        Ok(content)
    }
}

impl Replica {
    pub fn create(
        map: &str,
        who: &Identity,
        op: &str,
        title: String,
        name: String,
    ) -> Result<Self> {
        let id = who.id();
        let mut policy = Policy::default();
        policy.members.insert(
            id.clone(),
            Member {
                name,
                ..Member::new(Role::Admin, op)
            },
        );
        policy.validate()?;
        Ok(Self {
            seq: 0,
            session: Session::create(map, who)?.save()?,
            shared: Shared {
                policy,
                doc: Document::fresh(&Contents {
                    title: Item::new(title, &id, op),
                    places: vec![],
                    lists: vec![],
                })?,
            },
        })
    }

    pub fn join(
        link: &Link,
        request: &str,
        applicant: &str,
        pending: &Saved,
        status: Status,
    ) -> Result<Self> {
        let Status::Admitted {
            seq,
            welcome,
            snapshot,
            sender,
            role,
        } = status
        else {
            bail!("no Welcome")
        };
        let map = &link.map;
        ensure!(seq > 0 && sender != applicant);
        // A pre-upgrade request may already have been admitted when the app
        // was updated. Preserve its original role check for that Welcome.
        match link.mode {
            Mode::Viewer => ensure!(role == Role::Viewer),
            Mode::Admin => ensure!(role == Role::Admin),
            Mode::Request | Mode::Shared => {}
        }
        let mut session = pending.join(map, &decode(&welcome)?)?;
        let aad = snapshot_aad(map, seq, request, applicant, role)?;
        let Payload::Snapshot(shared) =
            Payload::decode(&session.read(&sender, &aad, &decode(&snapshot)?)?)?
        else {
            bail!("missing initial state")
        };
        shared.policy.validate()?;
        shared.doc.contents()?;
        session.verify_roster(map, shared.policy.members.keys().cloned())?;
        ensure!(shared.policy.admin(&sender));
        ensure!(shared.policy.members.get(applicant) == Some(&Member::new(role, request)));
        let grant = shared
            .policy
            .invites
            .get(&link.invite)
            .context("missing invitation")?;
        ensure!(link.authenticates(grant), "unexpected map");
        Ok(Self {
            seq,
            session: session.save()?,
            shared,
        })
    }

    pub fn validate_applicant(
        &self,
        map: &str,
        applicant: &Applicant,
    ) -> Result<(openmls::prelude::KeyPackage, Option<String>)> {
        let grant = self
            .shared
            .policy
            .invites
            .get(&applicant.invite)
            .context("revoked invitation")?;
        ensure!(grant.mode == Mode::Shared);
        let bytes = grant.check(map, applicant)?;
        let package = group::validate_package(map, &applicant.applicant, &bytes)?;
        let name = package
            .extensions()
            .unknown(group::REQUEST_PROFILE)
            .map(|preview| grant.open_profile(map, applicant, &preview.0))
            .transpose()?;
        Ok((package, name))
    }

    /// Build the exact ciphertext to retry and a tentative replica for a
    /// successful append. Advance the sending ratchet even on stale writes.
    /// None means a queued applicant no longer passes validation. No message
    /// was constructed and no MLS state was changed in that case.
    pub fn prepare(&mut self, map: &str, sender: &str, job: &Job) -> Result<Option<(Self, Value)>> {
        let op = &job.op;
        let (header, payload) = match &job.command {
            Command::Edit { delta, .. } => (Header::Edit, Payload::Edit(delta.clone())),
            Command::Profile(name) => (Header::Profile, Payload::Profile(name.clone())),
            Command::Link {
                invite,
                previous,
                grant,
            } => (
                Header::Link {
                    invite: invite.clone(),
                    previous: previous.clone(),
                    verifier: grant.verifier.clone(),
                },
                Payload::Invite(grant.nonce),
            ),
            Command::Invite { .. } | Command::Revoke(_) => bail!("obsolete link operation"),
            Command::Role { target, role } => (
                Header::Role {
                    target: target.clone(),
                    role: *role,
                },
                Payload::Policy,
            ),
            Command::Leave => (Header::Leave, Payload::Policy),
            Command::Admit { applicant, role } => (
                Header::Admit {
                    request: applicant.request.clone(),
                    target: applicant.applicant.clone(),
                    role: *role,
                },
                Payload::Policy,
            ),
            Command::Remove(target) => (
                Header::Remove {
                    target: target.clone(),
                },
                Payload::Policy,
            ),
            Command::Report { .. }
            | Command::ReportMap { .. }
            | Command::Decline(_)
            | Command::Close => bail!("not an append"),
        };
        self.shared.policy.authorize(sender, &header)?;
        let mut next = self.clone();
        next.seq += 1;
        let aad = header.aad(map, next.seq, op)?;
        let mut session = self.session.open(map)?;
        let body;
        let mut extra = None;
        let old = match &job.command {
            Command::Admit { applicant, role } => {
                let Ok((package, _)) = self.validate_applicant(map, applicant) else {
                    return Ok(None);
                };
                let (prior, commit, welcome) = session.admit(&aad, package)?;
                body = commit;
                next.shared.policy.apply(sender, op, &header, payload)?;
                next.shared.doc = Document::fresh(&self.shared.doc.contents()?)?;
                let state = Payload::Snapshot(next.shared.clone()).encode()?;
                let snapshot = session.send(
                    &snapshot_aad(
                        map,
                        next.seq,
                        &applicant.request,
                        &applicant.applicant,
                        *role,
                    )?,
                    &state,
                )?;
                ensure!(snapshot.len() <= MAX_BYTES && welcome.len() <= MAX_BYTES);
                extra = Some((welcome, snapshot));
                prior
            }
            Command::Remove(target) => {
                let (prior, commit) = session.remove(&aad, target)?;
                body = commit;
                next.shared.policy.apply(sender, op, &header, payload)?;
                prior
            }
            _ => {
                body = session.send(&aad, &payload.encode()?)?;
                match payload {
                    Payload::Edit(delta) => {
                        next.shared.doc.apply(&delta, sender, op)?;
                    }
                    _ => next.shared.policy.apply(sender, op, &header, payload)?,
                }
                session.save()?
            }
        };
        let mut append = header.append(map, self.seq, op, &body)?;
        if let Some((welcome, snapshot)) = extra {
            append["welcome"] = encode(&welcome).into();
            append["snapshot"] = encode(&snapshot).into();
        }
        next.session = session.save()?;
        self.session = old;
        Ok(Some((next, append)))
    }

    /// Validate before publishing this replica. A caller applies pages to a
    /// scratch copy and persists the whole page together with the new cursor.
    /// Return the authenticated edit and its effect on the confirmed tree.
    pub fn apply(&mut self, map: &str, event: &Event) -> Result<Option<(Vec<u8>, Change)>> {
        let Event {
            seq,
            op,
            sender,
            header,
            snapshot,
            ..
        } = event;
        ensure!(*seq == self.seq + 1);
        self.shared.policy.authorize(sender, header)?;
        let mut session = self.session.open(map)?;
        let aad = header.aad(map, *seq, op)?;
        let mut keep_ratchet = true;
        let mut change = None;
        match header {
            Header::Profile | Header::Leave => {
                // Only an authenticated request by this exact member can
                // take this path. A bad name or malformed ciphertext cannot
                // disable everyone else's map. A signed Leave always asks
                // to remove the signer, even if their MLS state was lost.
                let bytes = event.member_ciphertext(map)?;
                let content = session
                    .read(sender, &aad, &bytes)
                    .and_then(|b| Payload::decode(&b));
                match (header, content) {
                    (Header::Profile, Ok(Payload::Profile(name)))
                        if name.is_empty() || valid_name(&name) =>
                    {
                        self.shared
                            .policy
                            .apply(sender, op, header, Payload::Profile(name))?;
                    }
                    (Header::Leave, content) => {
                        keep_ratchet = matches!(content, Ok(Payload::Policy));
                        self.shared
                            .policy
                            .apply(sender, op, header, Payload::Policy)?;
                    }
                    _ => keep_ratchet = false,
                }
            }
            Header::Admit { target, .. } | Header::Remove { target } => {
                session.commit(
                    sender,
                    &aad,
                    &decode(&event.body)?,
                    target,
                    matches!(header, Header::Admit { .. }),
                )?;
                self.shared
                    .policy
                    .apply(sender, op, header, Payload::Policy)?;
                session.verify_roster(map, self.shared.policy.members.keys().cloned())?;
                if let Header::Admit { request, role, .. } = header {
                    let encrypted = decode(snapshot.as_deref().context("missing snapshot")?)?;
                    let aad = snapshot_aad(map, *seq, request, target, *role)?;
                    let Payload::Snapshot(state) =
                        Payload::decode(&session.read(sender, &aad, &encrypted)?)?
                    else {
                        bail!("expected snapshot")
                    };
                    ensure!(state.policy == self.shared.policy);
                    ensure!(state.doc.contents()? == self.shared.doc.contents()?);
                    self.shared.doc = state.doc;
                }
            }
            _ => {
                let payload =
                    Payload::decode(&session.read(sender, &aad, &decode(&event.body)?)?)?;
                if let Payload::Edit(delta) = payload {
                    ensure!(matches!(header, Header::Edit));
                    let applied = self.shared.doc.apply(&delta, sender, op)?;
                    change = Some((delta, applied));
                } else {
                    self.shared.policy.apply(sender, op, header, payload)?;
                }
            }
        }
        if keep_ratchet {
            self.session = session.save()?;
        }
        self.seq = *seq;
        Ok(change)
    }
}
