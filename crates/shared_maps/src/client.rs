//! Offline edits are applied to a projection of the acknowledged document.
//! A network turn never holds the store open across an HTTP request.
use crate::{
    document::{Document, Edit, Place, valid_name},
    group::{Saved, key_package},
    invite::Link,
    lists::ListEdit,
    replica::{Command, Job, Replica},
    sync::Turn,
    valid_hex,
    vault::Vault,
    visibility::Visibility,
    wire::{Applicant, Reason, Role, new_id},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sharing_identity::Identity;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    path::Path,
};

/// Restrictions for a single local action, never persisted or sent to peers.
#[derive(Clone, Copy, Default)]
pub struct ActionOptions {
    /// A free user has a place limit and cannot grant admin access.
    pub free_place_limit: Option<usize>,
    /// Revoke any previous delivery consent before saving local work.
    pub local_only: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ActionLimit {
    GrantAdmin,
    Places,
}

impl fmt::Display for ActionLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::GrantAdmin => "granting admin access requires Premium",
            Self::Places => "shared map place limit exceeded",
        })
    }
}

impl std::error::Error for ActionLimit {}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Create {
        title: String,
        name: String,
    },
    Join {
        fragment: String,
        name: String,
    },
    Cancel,
    Rename {
        title: String,
        expected_op: Option<String>,
    },
    Add {
        list: Option<String>,
        place: Place,
    },
    AddMany {
        list: Option<String>,
        places: Vec<Place>,
    },
    Update {
        list: Option<String>,
        place: Place,
        expected_op: Option<String>,
    },
    Delete {
        list: Option<String>,
        id: String,
        expected_op: Option<String>,
    },
    Move {
        list: Option<String>,
        id: String,
        before: Option<String>,
        expected_op: Option<String>,
    },
    CreateList {
        parent: Option<String>,
        name: String,
    },
    RenameList {
        id: String,
        name: String,
        expected_op: Option<String>,
    },
    MoveList {
        id: String,
        parent: Option<String>,
    },
    DeleteList {
        id: String,
    },
    MovePlace {
        id: String,
        list: Option<String>,
        to: Option<String>,
        expected_op: Option<String>,
    },
    Invite {},
    ResetLink {
        invite: String,
    },
    Approve {
        request: String,
        role: Role,
    },
    Decline {
        request: String,
    },
    SetRole {
        target: String,
        role: Role,
        expected_op: Option<String>,
    },
    Remove {
        target: String,
        expected_op: Option<String>,
    },
    Leave,
    Close,
    DiscardDraft,
    Profile {
        name: String,
    },
    Report {
        op: String,
        reason: Reason,
    },
    ReportMap {
        reason: Reason,
        #[serde(default)]
        details: String,
    },
    Visible {
        list: Option<String>,
        place: Option<String>,
        show: bool,
    },
    Acknowledge,
    Forget,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Joining {
    pub link: Link,
    pub applicant: Applicant,
    pub session: Saved,
    pub name: String,
    pub sent: bool,
    pub acknowledged: bool,
    pub cancel: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(crate) enum End {
    Declined,
    Revoked,
    Removed,
    Left,
    Cancelled,
    Closed,
    Expired,
    Conflict,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Phase {
    Creating(String),
    Joining(Box<Joining>),
    Active,
    End(End),
    // Appended to preserve the indices in existing postcard records.
    Removed(Removal),
    // Older postcard records cannot read extra fields in Removal. A new
    // variant keeps already-saved drafts and pending reports readable.
    RemovedWithLists(Removal, Vec<String>),
    // A rejected report can outlive the map. Retain just the count until
    // acknowledged, without changing the layout of saved active maps.
    ActiveWithFailedReports(usize),
    EndWithFailedReports(End, usize),
}

/// Only the user's own final, unsent values survive a removal. No previous
/// versions, shared document, MLS state or invitation capabilities.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Removal {
    title: Option<String>,
    places: Vec<Place>,
    reports: usize,
    pub failed_reports: usize,
}

/// This must survive an unknown POST outcome. Never encrypt a retry using
/// restored sender keys, even when the app was killed during the request.
#[derive(Serialize, Deserialize)]
pub(crate) struct Attempt {
    // An append is always nonempty JSON. Empty means only its outcome may
    // be queried. Keep the original postcard layout and the speculative
    // replica in case the service accepted the append before cancellation.
    pub body: Vec<u8>,
    pub next: Replica,
}

impl Attempt {
    pub fn withdrawing(&self) -> bool {
        self.body.is_empty()
    }

    pub fn withdraw(&mut self) -> bool {
        let changed = !self.withdrawing();
        self.body.clear();
        changed
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    pub phase: Phase,
    pub replica: Option<Replica>,
    pub staged: Option<Attempt>,
    pub jobs: VecDeque<Job>,
    // Read pre-upgrade per-issuer secrets in their original postcard slot.
    legacy_links: BTreeMap<String, Link>,
    pub waiting: Vec<Applicant>,
    pub visibility: Visibility,
    pub discarded: bool,
}

pub(crate) enum History {
    Unchanged,
    Merged,
    Fresh,
}

/// An unsuccessful insertion can leave a different place at the same
/// (list, POI) address. Later offline edits belong to the missing copy.
#[derive(Default)]
struct MissingCopies(BTreeSet<(Option<String>, String)>);

impl MissingCopies {
    fn replay(
        &mut self,
        doc: &mut Document,
        edit: &mut Edit,
        author: &str,
        op: &str,
        discarded: &mut bool,
    ) -> Result<Option<Vec<u8>>> {
        let (parent, action) = edit.scoped();
        let key = |id: &str| (parent.map(str::to_owned), id.to_owned());
        let source = match action {
            Edit::Update(p) => Some(&p.id),
            Edit::Delete(id) | Edit::Move { id, .. } | Edit::Relocate { id, .. } => Some(id),
            _ => None,
        };
        let delta = if source.is_some_and(|id| self.0.contains(&key(id))) {
            None
        } else {
            doc.edit(edit, author, op).unwrap_or(None)
        };
        let mut inserted = |address, success: bool| {
            if success {
                self.0.remove(&address);
            } else {
                self.0.insert(address);
            }
        };
        match action {
            Edit::Relocate { id, to } => inserted((to.clone(), id.clone()), delta.is_some()),
            Edit::Add(place) => inserted(key(&place.id), delta.is_some()),
            Edit::AddMany(places) => {
                // A batch may have added only a subset. Do not bring skipped
                // copies back on another replay, even after a later deletion.
                let added: BTreeSet<_> = if delta.is_some() {
                    doc.contents()?
                        .places
                        .into_iter()
                        .filter(|p| p.author == author && p.op == op)
                        .map(|p| p.value.id)
                        .collect()
                } else {
                    BTreeSet::new()
                };
                for place in places {
                    inserted(key(&place.id), added.contains(&place.id));
                }
                if added.len() != places.len() {
                    *discarded = true;
                    let kept = places
                        .iter()
                        .filter(|p| added.contains(&p.id))
                        .cloned()
                        .collect();
                    *edit = Edit::AddMany(kept).in_list(parent.map(str::to_owned));
                }
            }
            _ => {}
        }
        Ok(delta)
    }
}

impl Record {
    pub fn new(phase: Phase, replica: Option<Replica>) -> Self {
        Self {
            phase,
            replica,
            staged: None,
            jobs: VecDeque::new(),
            legacy_links: BTreeMap::new(),
            waiting: vec![],
            visibility: Visibility::Hidden,
            discarded: false,
        }
    }

    pub fn end(&mut self, end: End) {
        let phase = match self.phase {
            Phase::ActiveWithFailedReports(count) => Phase::EndWithFailedReports(end, count),
            _ => Phase::End(end),
        };
        *self = Self::new(phase, None);
    }

    fn failed_reports(&self) -> usize {
        match self.phase {
            Phase::ActiveWithFailedReports(count) => count,
            _ => 0,
        }
    }

    pub fn removed(&mut self, who: &str) {
        let failed = self.failed_reports();
        if self.jobs.is_empty() && !self.discarded && failed == 0 {
            self.end(End::Removed);
            return;
        }
        let mut work = Removal::default();
        let mut list_names = Vec::new();
        let edits: BTreeSet<_> = self
            .jobs
            .iter()
            .filter(|job| matches!(job.command, Command::Edit { .. }))
            .map(|job| &job.op)
            .collect();
        // Recover the final projection, not values since deleted or replaced.
        // An unreadable projection must never keep the old group accessible.
        if !edits.is_empty()
            && let Ok(doc) = self.projection(who).and_then(|doc| doc.contents())
        {
            if doc.title.author == who && edits.contains(&doc.title.op) {
                work.title = Some(doc.title.value);
            }
            // Never keep the path or names other members gave to a list.
            list_names = doc
                .lists
                .into_iter()
                .map(|list| list.title)
                .filter(|title| title.author == who && edits.contains(&title.op))
                .map(|title| title.value)
                .collect();
            work.places = doc
                .places
                .into_iter()
                .filter(|item| item.author == who && edits.contains(&item.op))
                .map(|item| item.value)
                .collect();
        }
        let mut reports = std::mem::take(&mut self.jobs);
        let count = reports.len();
        reports.retain(|job| job.command.is_report());
        work.failed_reports = failed;
        work.reports = failed + reports.len();
        let discarded = self.discarded || count != reports.len();
        let phase = if list_names.is_empty() {
            Phase::Removed(work)
        } else {
            Phase::RemovedWithLists(work, list_names)
        };
        *self = Self::new(phase, None);
        self.discarded = discarded;
        self.jobs = reports;
    }

    fn can_replace(&self) -> bool {
        match &self.phase {
            Phase::End(_) => true,
            Phase::Removed(work) => {
                self.jobs.is_empty()
                    && work.failed_reports == 0
                    && work.title.is_none()
                    && work.places.is_empty()
            }
            _ => false,
        }
    }

    pub fn active(&self) -> Result<&Replica> {
        self.replica.as_ref().context("not a member")
    }

    pub fn projection(&self, who: &str) -> Result<Document> {
        let mut doc = self.active()?.shared.doc.clone();
        for job in &self.jobs {
            if let Command::Edit { delta, .. } = &job.command {
                doc.apply(delta, who, &job.op)?;
            }
        }
        Ok(doc)
    }

    pub fn enqueue(&mut self, command: Command) -> Result<()> {
        self.jobs.push_back(Job {
            op: new_id()?,
            command,
        });
        Ok(())
    }

    pub fn exiting(&self) -> bool {
        self.jobs
            .iter()
            .any(|j| matches!(j.command, Command::Leave | Command::Close))
    }

    pub fn deleting(&self) -> bool {
        // No further jobs can be queued once an exit is pending.
        self.jobs
            .back()
            .is_some_and(|job| matches!(job.command, Command::Close))
    }

    pub fn handled(&self, request: &str) -> bool {
        self.jobs.iter().any(|j| match &j.command {
            Command::Admit { applicant, .. } => applicant.request == request,
            Command::Decline(r) => r == request,
            _ => false,
        })
    }

    /// A pending replacement supersedes the old link immediately in this
    /// installation's UI and queue, even before the server acknowledges it.
    fn link(&self) -> Option<(&str, bool)> {
        self.jobs
            .iter()
            .find_map(|job| match &job.command {
                Command::Link { invite, .. } => Some((invite.as_str(), true)),
                _ => None,
            })
            .or_else(|| {
                self.replica
                    .as_ref()?
                    .shared
                    .policy
                    .link()
                    .map(|id| (id, false))
            })
    }

    pub fn allowed(&self, applicant: &Applicant, blocked: &BTreeSet<String>) -> bool {
        // Everyone uses the same URL. A request is an interaction with
        // the applicant regardless of which editor last reset the link.
        !blocked.contains(&applicant.applicant) && self.current_request(applicant)
    }

    pub fn current_request(&self, applicant: &Applicant) -> bool {
        self.link() == Some((&applicant.invite, false))
            && self
                .replica
                .as_ref()
                .is_some_and(|r| !r.shared.policy.members.contains_key(&applicant.applicant))
    }

    /// A block cancels outgoing interactions, even if the installation
    /// unblocks the person before the next network turn.
    fn apply_blocks(&mut self, blocked: &BTreeSet<String>) -> bool {
        if let Phase::Joining(join) = &mut self.phase {
            if join.cancel || !blocked.contains(&join.link.issuer) {
                return false;
            }
            if join.sent {
                join.cancel = true;
            } else {
                self.end(End::Cancelled);
            }
            return true;
        }
        let mut changed = false;
        let mut staged = self.staged.as_mut();
        self.jobs.retain(|job| {
            // Only the first job can already be on the wire.
            let attempt = staged.take();
            if !job
                .command
                .grant_target()
                .is_some_and(|id| blocked.contains(id))
            {
                return true;
            }
            if let Some(attempt) = attempt {
                changed |= attempt.withdraw();
                return true;
            }
            changed = true;
            false
        });
        changed
    }

    /// An admission intentionally starts a fresh Loro history so new members
    /// cannot retrieve old values. Replay unsent user actions at that
    /// boundary or if a concurrent edit makes a delta exceed the map limit.
    /// Normally the original causal Loro updates still apply.
    /// Return the projection when rebuilt so layers can reuse that work.
    pub fn reconcile(&mut self, who: &str, mut history: History) -> Result<Option<Document>> {
        let replica = self.replica.as_ref().context("not a member")?;
        let p = &replica.shared.policy;
        let member = p.members.get(who).context("no local membership")?;
        let mut doc = replica.shared.doc.clone();
        let mut keep = VecDeque::new();
        let mut missing = MissingCopies::default();
        for mut job in std::mem::take(&mut self.jobs) {
            let valid = match &mut job.command {
                Command::Profile(_) | Command::Report { .. } | Command::ReportMap { .. } => true,
                Command::Leave => p.other_admin(who),
                Command::Close => p.admin(who),
                Command::Edit { delta, edit } if member.role.can_edit() => {
                    // Concurrent work may push a previously valid local
                    // addition over the map limit. In that case the delta and
                    // all its dependents need rebasing, just like a new
                    // generation. Never strand an unreadable projection.
                    if matches!(history, History::Merged)
                        && doc.merge(delta, who, &job.op, edit.destination()).is_err()
                    {
                        history = History::Fresh;
                    }
                    if matches!(history, History::Fresh) {
                        match missing.replay(&mut doc, edit, who, &job.op, &mut self.discarded)? {
                            Some(bytes) => {
                                *delta = bytes;
                                true
                            }
                            None => false,
                        }
                    } else {
                        true
                    }
                }
                _ if !p.admin(who) => false,
                Command::Admit { applicant, .. } => {
                    p.link() == Some(applicant.invite.as_str())
                        && !p.members.contains_key(&applicant.applicant)
                }
                Command::Role { target, role } => p
                    .members
                    .get(target)
                    .is_some_and(|m| !m.leaving && m.role != *role),
                Command::Invite { .. } | Command::Revoke(_) => false,
                // Another editor won a concurrent first share or reset. Use
                // that link instead of invalidating it on our next retry.
                Command::Link { previous, .. } => p.link() == previous.as_deref(),
                Command::Remove(target) => p.members.contains_key(target),
                _ => true,
            };
            if valid {
                keep.push_back(job);
            } else if matches!(
                job.command,
                Command::Edit { .. } | Command::Leave | Command::Close
            ) {
                self.discarded = true;
            }
        }
        self.jobs = keep;
        self.legacy_links.clear();
        self.waiting.retain(|a| {
            p.admin(who)
                && p.link() == Some(a.invite.as_str())
                && !p.members.contains_key(&a.applicant)
        });
        let rebuilt = !matches!(history, History::Unchanged) || !member.role.can_edit();
        Ok(rebuilt.then_some(doc))
    }
}

pub struct Client {
    pub(crate) vault: Vault,
    pub(crate) identity: Identity,
    pub(crate) who: String,
    pub(crate) blocked: BTreeSet<String>,
    pub(crate) turns: BTreeMap<String, Turn>,
    refresh_all: bool,
}

impl Client {
    pub fn open(path: &Path, seed: &[u8]) -> Result<Self> {
        let seed: &[u8; 64] = seed.try_into()?;
        let identity = Identity::from_seed(seed);
        Ok(Self {
            vault: Vault::open(path, seed)?,
            who: identity.id(),
            identity,
            blocked: BTreeSet::new(),
            turns: BTreeMap::new(),
            refresh_all: true,
        })
    }

    pub fn set_blocked(&mut self, blocked: Vec<String>) -> Result<()> {
        self.refresh_all = true;
        self.blocked = blocked
            .into_iter()
            .filter(|s| *s != self.who && valid_hex(s, 64))
            .collect();
        if self.blocked.is_empty() {
            return Ok(());
        }
        for id in self.vault.ids()? {
            // An unreadable record cannot sync. Keep it isolated as in
            // take_updates(), but propagate any failure to save a cancellation.
            let Ok(mut record) = self.vault.read::<Record>(&id) else {
                continue;
            };
            if record.apply_blocks(&self.blocked) {
                self.vault.write(&id, &record)?;
            }
        }
        Ok(())
    }

    pub fn installation(&self) -> &str {
        &self.who
    }

    /// The installation's preferred name and whether the user has already
    /// seen the name warning. This preference is local to the installation.
    pub fn profile(&self) -> Result<(String, bool)> {
        self.vault.profile()
    }

    pub fn save_profile(&self, name: &str, accepted: bool) -> Result<()> {
        ensure!(valid_name(name));
        self.vault.save_profile(name, accepted)
    }

    pub fn preview(&self, fragment: &str) -> Result<Value> {
        let link = Link::parse(fragment)?;
        Ok(
            json!({"map":link.map,"issuer":link.issuer,"blocked":self.blocked.contains(&link.issuer)}),
        )
    }

    /// Only return the URL on a deliberate share or copy by an editor.
    /// Keep it out of ordinary map views, the delivery log and notifications.
    pub fn fragment(&self, map: &str, invite: &str) -> Result<String> {
        let record: Record = self.vault.read(map)?;
        let policy = &record.active()?.shared.policy;
        ensure!(policy.admin(&self.who) && !record.exiting());
        ensure!(record.link() == Some((invite, false)), "link unavailable");
        Link::from_grant(map, invite, &policy.invites[invite])?.fragment()
    }

    pub fn act(&mut self, map: &str, action: Action) -> Result<String> {
        self.act_with_options(map, action, ActionOptions::default())
    }

    /// Limit new local edits only. Receiving and replaying queued edits must
    /// work even if the caller's entitlement has since changed.
    pub fn act_with_options(
        &mut self,
        map: &str,
        action: Action,
        options: ActionOptions,
    ) -> Result<String> {
        match action {
            Action::Create { title, name } => {
                let id = new_id()?;
                let op = new_id()?;
                let replica = Replica::create(&id, &self.identity, &op, title, name)?;
                self.vault
                    .write(&id, &Record::new(Phase::Creating(op), Some(replica)))?;
                return Ok(id);
            }
            Action::Join { fragment, name } => {
                let link = Link::parse(&fragment)?;
                let id = link.map.clone();
                ensure!(name.is_empty() || valid_name(&name));
                ensure!(link.issuer != self.who && !self.blocked.contains(&link.issuer));
                if self.vault.ids()?.contains(&id) {
                    let old: Record = self.vault.read(&id)?;
                    ensure!(old.can_replace(), "map or unsent work still present");
                }
                let preview = link.seal_profile(&self.who, &name)?;
                let (session, package) = key_package(&id, &self.identity, preview)?;
                let applicant = link.request(&self.identity, &package)?;
                let join = Joining {
                    link,
                    applicant,
                    name,
                    session,
                    sent: false,
                    acknowledged: false,
                    cancel: false,
                };
                self.vault
                    .write(&id, &Record::new(Phase::Joining(Box::new(join)), None))?;
                return Ok(id);
            }
            _ => {}
        }
        let mut record: Record = self.vault.read(map)?;
        let mut result = map.to_string();
        match action {
            Action::DiscardDraft => {
                // Until Create is acknowledged the only possible remote
                // state is an empty map ID and its owner. Never discard
                // active membership or race a Create still in flight.
                ensure!(matches!(record.phase, Phase::Creating(_)));
                ensure!(!self.turns.contains_key(map));
                record.end(End::Closed);
            }
            Action::Forget => {
                ensure!(matches!(
                    record.phase,
                    Phase::End(_)
                        | Phase::EndWithFailedReports(..)
                        | Phase::Removed(_)
                        | Phase::RemovedWithLists(..)
                ));
                self.turns.remove(map);
                self.vault.forget(map)?;
                return Ok(result);
            }
            Action::Cancel => {
                let Phase::Joining(join) = &mut record.phase else {
                    bail!("not joining")
                };
                if join.sent {
                    join.cancel = true;
                } else {
                    record.end(End::Cancelled);
                }
            }
            Action::Visible { list, place, show } => {
                let doc = record.projection(&self.who)?.contents()?;
                record
                    .visibility
                    .set(&doc, list.as_deref(), place.as_deref(), show)?;
            }
            Action::Profile { name } if let Phase::Joining(join) = &mut record.phase => {
                // The signed preview stays as submitted. Publish the latest
                // profile on admission, including after a restart.
                ensure!(valid_name(&name) && !join.cancel);
                join.name = name;
            }
            Action::Acknowledge => {
                record.discarded = false;
                if matches!(record.phase, Phase::ActiveWithFailedReports(_)) {
                    record.phase = Phase::Active;
                }
            }
            _ => {
                ensure!(!record.exiting());
                if matches!(action, Action::Invite {})
                    && let Some((id, _)) = record.link()
                {
                    ensure!(record.active()?.shared.policy.admin(&self.who));
                    return Ok(id.into());
                }
                let op = new_id()?;
                if let Some(command) =
                    self.command(map, &mut record, &op, action, options.free_place_limit)?
                {
                    // Validate membership, the pending request and any revision
                    // first. A stale promotion must not send anyone to checkout.
                    if options.free_place_limit.is_some()
                        && matches!(
                            command,
                            Command::Admit {
                                role: Role::Admin,
                                ..
                            } | Command::Role {
                                role: Role::Admin,
                                ..
                            }
                        )
                    {
                        bail!(ActionLimit::GrantAdmin);
                    }
                    if let Command::Link { invite, .. } = &command {
                        result = invite.clone();
                    } else if matches!(
                        &command,
                        Command::Edit {
                            edit: Edit::Lists(ListEdit::Create { .. }),
                            ..
                        }
                    ) {
                        result = op.clone();
                    }
                    record.jobs.push_back(Job { op, command });
                }
            }
        }
        // A rejected edit must leave the earlier service's consent intact.
        // An accepted local edit must lose it before the new outbox is durable.
        if options.local_only {
            self.vault.clear_delivery(map)?;
        }
        self.vault.write(map, &record)?;
        Ok(result)
    }

    fn command(
        &self,
        map: &str,
        record: &mut Record,
        op: &str,
        action: Action,
        place_limit: Option<usize>,
    ) -> Result<Option<Command>> {
        let p = &record.active()?.shared.policy;
        let me = p.members.get(&self.who).context("unknown member")?;
        ensure!(!me.leaving);
        let (edit, expected_op) = match action {
            Action::Rename { title, expected_op } => (Edit::Rename(title), expected_op),
            Action::Add { place, list } => (Edit::Add(place).in_list(list), None),
            Action::AddMany { places, list } => (Edit::AddMany(places).in_list(list), None),
            Action::Update {
                place,
                list,
                expected_op,
            } => (Edit::Update(place).in_list(list), expected_op),
            Action::Delete {
                id,
                list,
                expected_op,
            } => (Edit::Delete(id).in_list(list), expected_op),
            Action::Move {
                id,
                before,
                list,
                expected_op,
            } => (Edit::Move { id, before }.in_list(list), expected_op),
            Action::MovePlace {
                id,
                list,
                to,
                expected_op,
            } => (Edit::Relocate { id, to }.in_list(list), expected_op),
            Action::CreateList { name, parent } => {
                (Edit::Lists(ListEdit::Create { name, parent }), None)
            }
            Action::RenameList {
                id,
                name,
                expected_op,
            } => (Edit::Lists(ListEdit::Rename { id, name }), expected_op),
            Action::MoveList { id, parent } => (Edit::Lists(ListEdit::Move { id, parent }), None),
            Action::DeleteList { id } => (Edit::Lists(ListEdit::Delete { id }), None),
            Action::Profile { name } => {
                ensure!(name.is_empty() || valid_name(&name));
                return Ok(Some(Command::Profile(name)));
            }
            Action::ReportMap { reason, details } => {
                let details = details.trim();
                ensure!(crate::document::valid_text(details, 4096, true));
                return Ok(Some(Command::ReportMap {
                    reason,
                    details: details.to_owned(),
                }));
            }
            Action::Report { op, reason } => {
                ensure!(valid_hex(&op, 32));
                let doc = record.active()?.shared.doc.contents()?;
                ensure!(
                    doc.title.op == op
                        || doc.lists.iter().any(|list| list.title.op == op)
                        || doc.places.iter().any(|p| p.op == op)
                        || p.members.values().any(|m| m.op == op)
                        || record.waiting.iter().any(|a| a.request == op)
                );
                return Ok(Some(Command::Report { op, reason }));
            }
            Action::Leave => {
                ensure!(p.other_admin(&self.who), "another admin is needed");
                return Ok(Some(Command::Leave));
            }
            action => {
                ensure!(me.role.can_manage());
                return Ok(Some(match action {
                    Action::Invite {} | Action::ResetLink { .. } => {
                        let previous = if let Action::ResetLink { invite } = action {
                            ensure!(record.link() == Some((&invite, false)), "link changed");
                            Some(invite)
                        } else {
                            None
                        };
                        let (link, grant) = Link::create(map, &self.who, op)?;
                        Command::Link {
                            invite: link.invite,
                            previous,
                            grant,
                        }
                    }
                    Action::Approve { request, role } => {
                        ensure!(!record.handled(&request));
                        let applicant = record
                            .waiting
                            .iter()
                            .find(|a| a.request == request)
                            .context("unknown request")?;
                        ensure!(record.allowed(applicant, &self.blocked));
                        Command::Admit {
                            applicant: applicant.clone(),
                            role,
                        }
                    }
                    Action::Decline { request } => {
                        ensure!(
                            !record.handled(&request)
                                && record.waiting.iter().any(|a| a.request == request)
                        );
                        Command::Decline(request)
                    }
                    Action::SetRole {
                        target,
                        role,
                        expected_op,
                    } => {
                        ensure!(target != self.who);
                        ensure!(role == Role::Viewer || !self.blocked.contains(&target));
                        let m = p.members.get(&target).context("unknown member")?;
                        ensure!(!m.leaving && m.role != role);
                        // The member may have changed while the confirmation
                        // dialog was open. Once queued, a profile change alone
                        // must not cancel a demotion.
                        ensure!(expected_op.is_none_or(|op| op == m.op));
                        Command::Role { target, role }
                    }
                    Action::Remove {
                        target,
                        expected_op,
                    } => {
                        ensure!(target != self.who);
                        let m = p.members.get(&target).context("unknown member")?;
                        ensure!(expected_op.is_none_or(|op| op == m.op));
                        Command::Remove(target)
                    }
                    Action::Close => Command::Close,
                    _ => bail!("invalid command"),
                }));
            }
        };
        ensure!(me.role.can_edit());
        let mut doc = record.projection(&self.who)?;
        let before =
            (expected_op.is_some() || !self.blocked.is_empty() || record.visibility.is_custom())
                .then(|| doc.contents())
                .transpose()?;
        // A sheet may stay open across a sync. The same POI can now be
        // a different copy. Check the exact displayed revision here, before
        // queuing anything, even if the UI hasn't received its update yet.
        if let (Some(expected), Some(contents)) = (expected_op, &before) {
            let (parent, change) = edit.scoped();
            let current = match change {
                Edit::Rename(_) => Some(&contents.title.op),
                Edit::Lists(ListEdit::Rename { id, .. }) => contents
                    .lists
                    .iter()
                    .find(|l| l.id == *id)
                    .map(|l| &l.title.op),
                Edit::Update(Place { id, .. })
                | Edit::Delete(id)
                | Edit::Move { id, .. }
                | Edit::Relocate { id, .. } => contents
                    .places
                    .iter()
                    .find(|p| p.list.as_deref() == parent && p.value.id == *id)
                    .map(|p| &p.op),
                _ => None,
            };
            ensure!(current == Some(&expected), "item changed");
        }
        if let Some(contents) = &before
            && !self.blocked.is_empty()
        {
            let (parent, change) = edit.scoped();
            let hidden = |id: &str| {
                contents.places.iter().any(|item| {
                    item.value.id == id
                        && item.list.as_deref() == parent
                        && self.blocked.contains(&item.author)
                })
            };
            match change {
                // A bulk copy skips existing places, including hidden ones.
                Edit::Rename(_) | Edit::Lists(_) | Edit::AddMany(_) => {}
                Edit::InList(..) => bail!("unexpected nested edit"),
                Edit::Relocate { id, .. } => ensure!(!hidden(id)),
                Edit::Add(place) | Edit::Update(place) => ensure!(!hidden(&place.id)),
                Edit::Delete(id) => ensure!(!hidden(id)),
                Edit::Move { id, before } => {
                    ensure!(!hidden(id) && !before.as_deref().is_some_and(hidden))
                }
            }
        }
        let Some(delta) = doc.edit(&edit, &self.who, op)? else {
            // A single-place form can include a new note. Don't tell it
            // the save succeeded if another copy just took this slot.
            ensure!(!matches!(edit.scoped().1, Edit::Add(_)), "duplicate place");
            return Ok(None);
        };
        let (parent, change) = edit.scoped();
        let copying = matches!(change, Edit::AddMany(_));
        // Allow individual deletions until a large map is back under the
        // limit. For every other edit count the actual projected copies,
        // including hidden authors, before saving the delta or visibility.
        let limit = place_limit.filter(|_| !matches!(change, Edit::Delete(_)));
        if limit.is_none() && !copying && !record.visibility.is_custom() {
            return Ok(Some(Command::Edit { edit, delta }));
        }
        let after = doc.contents()?;
        if limit.is_some_and(|max| after.places.len() > max) {
            bail!(ActionLimit::Places);
        }
        if let Some(before) = before {
            record.visibility.follow(&before, &after, &self.blocked);
        }
        let edit = if copying {
            // Queue exactly what the import added. A later admission
            // can rebuild history after a skipped duplicate was deleted.
            let added = after
                .places
                .into_iter()
                .filter(|item| item.op == op && item.author == self.who)
                .map(|item| item.value)
                .collect();
            Edit::AddMany(added).in_list(parent.map(str::to_owned))
        } else {
            edit
        };
        Ok(Some(Command::Edit { edit, delta }))
    }

    /// Single consumer. Send the whole projection at startup and whenever
    /// blocking changes, then just the maps written since the previous call.
    /// A forgotten map has a null value. Empty polls do no further disk I/O.
    pub fn take_updates(&mut self) -> Result<BTreeMap<String, Option<Value>>> {
        let (changed, deleted) = self.vault.take_changes(self.refresh_all)?;
        self.refresh_all = false;
        let mut updates = BTreeMap::new();
        for id in changed {
            let view = self
                .view(&id)
                .unwrap_or_else(|_| json!({"id":id,"state":"unavailable"}));
            updates.insert(id, Some(view));
        }
        updates.extend(deleted.into_iter().map(|id| (id, None)));
        Ok(updates)
    }

    pub fn view(&self, map: &str) -> Result<Value> {
        let record: Record = self.vault.read(map)?;
        match &record.phase {
            Phase::End(end) => return Ok(json!({"id":map,"state":end})),
            Phase::EndWithFailedReports(end, count) => {
                return Ok(json!({"id":map,"state":end,"reports":count,
                    "failedReports":count,"needsDismissal":true}));
            }
            Phase::Removed(work) | Phase::RemovedWithLists(work, _) => {
                let list_names: &[String] = match &record.phase {
                    Phase::RemovedWithLists(_, names) => names,
                    _ => &[],
                };
                return Ok(json!({
                    "id":map, "state":"removed", "pending":record.jobs.len(),
                    "discarded":record.discarded, "needsDismissal":!record.can_replace(),
                    "draftTitle":work.title, "draftPlaces":work.places, "draftLists":list_names,
                    "reports":work.reports, "failedReports":work.failed_reports,
                }));
            }
            Phase::Joining(join) => {
                return Ok(json!({"id":map,"state":"joining",
                "joiningName":join.name,"request":join.applicant.request,
                "requestName":join.link.submitted_profile(&join.applicant).ok().flatten(),
                "issuer":join.link.issuer,"sent":join.acknowledged,"cancel":join.cancel}));
            }
            _ => {}
        }
        let replica = record.active()?;
        let p = &replica.shared.policy;
        let me = p.members.get(&self.who).context("unknown member")?;
        let admin = p.admin(&self.who);
        let doc = record.projection(&self.who)?.contents()?;
        let states = record.visibility.states(&doc, &self.blocked);
        let title = (!self.blocked.contains(&doc.title.author)).then_some(&doc.title);
        let lists: Vec<_> = doc
            .lists
            .iter()
            .map(|list| {
                let title = (!self.blocked.contains(&list.title.author)).then_some(&list.title);
                json!({"id":list.id,"parent":list.parent,"title":title,
                    "visible":states[&Some(list.id.as_str())]})
            })
            .collect();
        let places: Vec<_> = doc
            .places
            .iter()
            .filter(|item| !self.blocked.contains(&item.author))
            .map(|item| {
                let mut place = json!(item);
                place["visible"] = record.visibility.shown(item).into();
                place
            })
            .collect();
        let members:Vec<_>=p.members.iter().map(|(id,m)|{
            let blocked=self.blocked.contains(id);
            let name=if blocked{""}else if id==&self.who {
                record.jobs.iter().rev().find_map(|j|if let Command::Profile(n)=&j.command{Some(n.as_str())}else{None}).unwrap_or(&m.name)
            }else{&m.name};
            json!({"id":id,"name":name,"role":m.role,"op":m.op,"blocked":blocked,"leaving":m.leaving})
        }).collect();
        let link = record
            .link()
            .filter(|_| admin && !record.exiting())
            .map(|(id, pending)| json!({"id":id,"pending":pending}));
        let requests: Vec<_> = record
            .waiting
            .iter()
            .filter(|a| admin && record.allowed(a, &self.blocked) && !record.handled(&a.request))
            .filter_map(|a| {
                let (_, name) = replica.validate_applicant(map, a).ok()?;
                Some(json!({"request":a.request,"id":a.applicant,"name":name}))
            })
            .collect();
        let unpublished = matches!(record.phase, Phase::Creating(_));
        let state = if record.deleting() {
            "deleting"
        } else if record.exiting() {
            "leaving"
        } else if unpublished {
            "creating"
        } else {
            "active"
        };
        Ok(json!({"id":map,"state":state,
            "unpublished":unpublished,
            "title":title,"lists":lists,"places":places,"members":members,"link":link,"requests":requests,"role":me.role,
            "canLeave":p.other_admin(&self.who),"canClose":admin && !record.exiting(),"visible":states[&None],
            "pending":record.jobs.len(),"discarded":record.discarded,"failedReports":record.failed_reports()}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_unreadable_map_does_not_prevent_blocking_on_another() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut client = Client::open(dir.path(), &[1; 64])?;
        let unreadable = "0".repeat(32);
        client.vault.write(&unreadable, &0xffu8)?;
        let issuer = Identity::from_seed(&[2; 64]);
        let map = new_id()?;
        let (link, _) = Link::create(&map, &issuer.id(), &new_id()?)?;
        client.act(
            "",
            Action::Join {
                fragment: link.fragment()?,
                name: String::new(),
            },
        )?;
        drop(client);

        let mut client = Client::open(dir.path(), &[1; 64])?;
        client.set_blocked(vec![issuer.id()])?;
        let updates = client.take_updates()?;
        assert_eq!(
            updates[&unreadable].as_ref().unwrap()["state"],
            "unavailable"
        );
        assert_eq!(updates[&map].as_ref().unwrap()["state"], "cancelled");
        assert!(client.begin(&unreadable).is_err());
        assert!(client.begin(&map)?.is_none());
        Ok(())
    }

    #[test]
    fn discard_cannot_race_a_create_or_erase_active_membership() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut client = Client::open(dir.path(), &[1; 64])?;
        let map = client.act(
            "",
            Action::Create {
                title: "Lunch".into(),
                name: String::new(),
            },
        )?;
        assert_eq!(client.begin(&map)?.unwrap().path, "/v1/maps/create");
        assert!(client.act(&map, Action::DiscardDraft).is_err());
        client.receive(&map, 200, br#"{"head":0}"#)?;
        client.receive(&map, 200, br#"{"requests":[]}"#)?;
        assert!(client.act(&map, Action::DiscardDraft).is_err());
        assert_eq!(client.view(&map)?["state"], "active");
        Ok(())
    }

    #[test]
    fn expired_join_requests_release_the_slot_without_reposting() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = Client::open(dir.path(), &[2; 64])?;
        let map = new_id()?;
        let issuer = Identity::from_seed(&[1; 64]);
        let (link, _) = Link::create(&map, &issuer.id(), &new_id()?)?;
        let (session, package) = crate::group::key_package_with_lifetime(
            &map,
            &app.identity,
            openmls::prelude::Lifetime::init(1, 2),
            None,
        )?;
        let applicant = link.request(&app.identity, &package)?;
        for (sent, acknowledged) in [(false, false), (true, false), (true, true)] {
            let join = Joining {
                link: link.clone(),
                applicant: applicant.clone(),
                session: session.clone(),
                name: String::new(),
                sent,
                acknowledged,
                cancel: false,
            };
            let r = Record::new(Phase::Joining(Box::new(join)), None);
            app.vault.write(&map, &r)?;
            let request = app.begin(&map)?;
            if sent {
                let cancel = request.unwrap();
                assert_eq!(cancel.path, "/v1/maps/cancel");
                // A 409 means an editor admitted us while we were away.
                // Fetch the Welcome without scheduling a Leave afterwards.
                let conflict = serde_json::to_vec(&json!({
                    "status":409, "request":hex::encode(cancel.id)
                }))?;
                let next = app.receive(&map, 409, &conflict)?.unwrap();
                assert_eq!(next.path, "/v1/maps/status");
                assert_eq!(app.view(&map)?["cancel"], false);

                // Without an earlier approval the cancellation succeeds.
                app.vault.write(&map, &r)?;
                app.begin(&map)?;
                assert!(app.receive(&map, 200, b"{}")?.is_none());
            } else {
                assert!(request.is_none());
            }
            assert_eq!(app.view(&map)?["state"], "expired");
            assert!(app.vault.read::<Record>(&map)?.can_replace());
        }
        Ok(())
    }

    #[test]
    fn an_expired_approval_cannot_block_subsequent_offline_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut client = Client::open(dir.path(), &[1; 64])?;
        let map = client.act(
            "",
            Action::Create {
                title: "Lunch".into(),
                name: String::new(),
            },
        )?;
        // Model the state when reconnecting after a queued request's
        // KeyPackage has expired. The link proof and identity are genuine.
        let (link, grant) = Link::create(&map, &client.who, &new_id()?)?;
        let bob = Identity::from_seed(&[2; 64]);
        let (_, package) = crate::group::key_package_with_lifetime(
            &map,
            &bob,
            openmls::prelude::Lifetime::init(1, 2),
            None,
        )?;
        let applicant = link.request(&bob, &package)?;
        let carol = Identity::from_seed(&[3; 64]);
        let (_, current) = key_package(&map, &carol, None)?;
        let active = link.request(&carol, &current)?;
        let mut record: Record = client.vault.read(&map)?;
        record.phase = Phase::Active;
        record
            .replica
            .as_mut()
            .unwrap()
            .shared
            .policy
            .invites
            .insert(link.invite, grant);
        record.waiting.push(applicant.clone());
        client.vault.write(&map, &record)?;
        client.act(
            &map,
            Action::Approve {
                request: applicant.request,
                role: Role::Viewer,
            },
        )?;
        client.act(
            &map,
            Action::Rename {
                title: "Dinner".into(),
                expected_op: None,
            },
        )?;
        client.begin(&map)?;
        let msg = client
            .receive(&map, 200, br#"{"head":0,"events":[]}"#)?
            .unwrap();
        assert_eq!(msg.path, "/v1/maps/append");
        let view = client.view(&map)?;
        assert_eq!(view["discarded"], true);
        assert_eq!(view["requests"], json!([]));
        assert_eq!(view["pending"], 1);
        let waiting = client.receive(&map, 200, br#"{"seq":1}"#)?.unwrap();
        assert_eq!(waiting.path, "/v1/maps/waiting");
        let view = client.view(&map)?;
        assert_eq!(view["members"].as_array().unwrap().len(), 1);
        assert_eq!(view["pending"], 0);
        // Even an applicant who never reconnects must not permanently
        // consume one of the map's pending request slots.
        // Blocking both people must hide the live request and retire only
        // the expired one. Other editors can still approve Carol.
        client.set_blocked(vec![bob.id(), carol.id()])?;
        let request = serde_json::to_vec(&json!({"requests": [active, record.waiting[0]]}))?;
        let decline = client.receive(&map, 200, &request)?.unwrap();
        assert_eq!(decline.path, "/v1/maps/decline");
        assert!(client.receive(&map, 200, b"{}")?.is_none());
        assert!(client.vault.read::<Record>(&map)?.waiting.is_empty());
        assert_eq!(view["title"]["value"], "Dinner");
        Ok(())
    }

    #[test]
    fn stale_forms_cannot_overwrite_or_move_a_replacement_copy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut client = Client::open(dir.path(), &[1; 64])?;
        let map = client.act(
            "",
            Action::Create {
                title: "Weekend".into(),
                name: String::new(),
            },
        )?;
        let list = client.act(
            &map,
            Action::CreateList {
                name: "Saturday".into(),
                parent: None,
            },
        )?;
        let place =
            json!({"id":"poi:3","name":"Park","lat":1.0,"lon":2.0,"note":"First","emoji":""});
        let add = json!({"action":"add","place":place,"list":list});
        client.act(&map, serde_json::from_value(add.clone())?)?;
        let original = client.view(&map)?["places"][0]["op"].clone();
        let delete = json!({"action":"delete","id":"poi:3","list":list,"expected_op":original});
        client.act(&map, serde_json::from_value(delete.clone())?)?;
        client.act(&map, serde_json::from_value(add)?)?;
        let fresh = client.view(&map)?;
        assert_ne!(fresh["places"][0]["op"], original);
        for action in [
            delete,
            json!({"action":"add","place":place,"list":list}),
            json!({"action":"move_place","id":"poi:3","list":list,"expected_op":original}),
            json!({"action":"move","id":"poi:3","list":list,"expected_op":original}),
            json!({"action":"update","place":place,"list":list,"expected_op":original}),
            json!({"action":"rename_list","id":list,"name":"Friday","expected_op":original}),
            json!({"action":"rename","title":"Friday","expected_op":original}),
        ] {
            assert!(client.act(&map, serde_json::from_value(action)?).is_err());
        }
        assert_eq!(client.view(&map)?, fresh);
        Ok(())
    }

    #[test]
    fn place_limit_counts_hidden_places_and_pending_copies_before_queuing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut client = Client::open(dir.path(), &[1; 64])?;
        let map = client.act(
            "",
            Action::Create {
                title: "Weekend".into(),
                name: String::new(),
            },
        )?;
        let place = |id: &str| Place {
            id: id.into(),
            name: "Park".into(),
            lat: 1.0,
            lon: 2.0,
            note: String::new(),
            emoji: String::new(),
        };
        let author = "b".repeat(64);
        let mut record: Record = client.vault.read(&map)?;
        let doc = &mut record.replica.as_mut().unwrap().shared.doc;
        doc.edit(&Edit::Add(place("hidden")), &author, &new_id()?)?;
        client.vault.write(&map, &record)?;
        client.set_blocked(vec![author])?;

        let copy = |list| Action::AddMany {
            list,
            places: vec![place("hidden"), place("second"), place("second")],
        };
        // The hidden duplicate and the repeat in this batch are skipped.
        let free = ActionOptions {
            free_place_limit: Some(2),
            local_only: false,
        };
        client.act_with_options(&map, copy(None), free)?;
        let list = client.act_with_options(
            &map,
            Action::CreateList {
                name: "Saturday".into(),
                parent: None,
            },
            free,
        )?;
        let before = client.view(&map)?;
        assert_eq!(before["places"].as_array().unwrap().len(), 1);
        client.take_updates()?;
        for action in [
            Action::Add {
                list: None,
                place: place("third"),
            },
            copy(Some(list)),
        ] {
            let err = client.act_with_options(&map, action, free).unwrap_err();
            assert_eq!(err.downcast_ref(), Some(&ActionLimit::Places));
            assert_eq!(client.view(&map)?, before);
            assert!(client.take_updates()?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn concurrent_additions_at_capacity_cannot_strand_later_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut client = Client::open(dir.path(), &[1; 64])?;
        let map = client.act(
            "",
            Action::Create {
                title: "Dinner".into(),
                name: String::new(),
            },
        )?;
        let place = |i: usize| Place {
            id: i.to_string(),
            name: format!("Shop {i}"),
            lat: 1.0,
            lon: 1.0,
            note: String::new(),
            emoji: String::new(),
        };
        client.act(
            &map,
            Action::AddMany {
                list: None,
                places: (1..=crate::document::LIMIT).map(place).collect(),
            },
        )?;
        client.act(
            &map,
            Action::Rename {
                title: "Lunch".into(),
                expected_op: None,
            },
        )?;
        let mut record: Record = client.vault.read(&map)?;
        let doc = &mut record.replica.as_mut().unwrap().shared.doc;
        doc.edit(&Edit::Add(place(0)), &"b".repeat(64), &new_id()?)?;
        record.reconcile(&client.who, History::Merged)?;
        assert!(record.discarded);
        assert_eq!(record.jobs.len(), 1);
        let contents = record.projection(&client.who)?.contents()?;
        assert_eq!(contents.title.value, "Lunch");
        assert_eq!(contents.places.len(), 1);
        assert_eq!(contents.places[0].value, place(0));
        Ok(())
    }
}
