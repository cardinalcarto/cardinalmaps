//! One signed HTTP exchange at a time, controlled by the app's offline mode.
//! The transport may stop at any point and call begin() again after recovery.
use crate::{
    client::{Attempt, Client, End, History, Phase, Record},
    document::{Change, Document, Edit},
    replica::{Command, Job, Replica},
    valid_hex,
    wire::{Header, Page, Request, Role, Status, Waiting, check_append, decode, new_id},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};

fn expired_package(error: &anyhow::Error) -> bool {
    use openmls::{prelude::KeyPackageVerifyError, treesync::errors::LifetimeError};
    matches!(
        error.downcast_ref::<KeyPackageVerifyError>(),
        Some(KeyPackageVerifyError::LifetimeError(
            LifetimeError::Expired { .. }
        ))
    )
}

// A place's content and author travel together. A move changes only its
// list, preserving (operation, POI). Match pending actions to the copy
// they originally targeted before a fresh history loses that distinction.
fn follow_places(jobs: &mut VecDeque<Job>, change: &Change, discarded: &mut bool) -> bool {
    if !jobs
        .iter()
        .any(|j| matches!(j.command, Command::Edit { .. }))
    {
        return false;
    }
    let mut occupied = HashSet::new();
    let mut unchanged = HashMap::new();
    for p in &change.after.places {
        if occupied.insert((p.list.clone(), p.value.id.clone())) {
            unchanged.insert((&p.op, &p.value.id), &p.list);
        }
    }
    // Keys are the locations seen by the offline editor. Values give the
    // current location and whether a new note was written at that location.
    let mut copies = HashMap::new();
    for p in &change.before.places {
        let key = (p.list.clone(), p.value.id.clone());
        if let Some(&to) = unchanged.get(&(&p.op, &p.value.id)) {
            copies.entry(key).or_insert((to.clone(), false));
        } else if occupied.contains(&key) {
            copies.entry(key).or_insert((p.list.clone(), true));
        }
    }

    let mut replay = false;
    jobs.retain_mut(|job| {
        let Command::Edit { edit, .. } = &mut job.command else {
            return true;
        };
        let (parent, action) = edit.scoped();
        let key = |id: &str| (parent.map(str::to_owned), id.to_owned());
        // Only a successful insertion can be the target of later local
        // edits. A conflicting copy at this address belongs to someone else.
        let mut add = |id: &str| {
            let dest = key(id);
            if !occupied.insert(dest.clone()) {
                replay = true;
                *discarded = true;
                return false;
            }
            copies.insert(dest, (parent.map(str::to_owned), false));
            true
        };
        let id = match action {
            Edit::Add(place) => return add(&place.id),
            Edit::AddMany(places) => {
                let kept: Vec<_> = places.iter().filter(|p| add(&p.id)).collect();
                if kept.is_empty() {
                    return false;
                }
                if kept.len() != places.len() {
                    *edit = Edit::AddMany(kept.into_iter().cloned().collect())
                        .in_list(parent.map(str::to_owned));
                }
                return true;
            }
            Edit::Relocate { id, .. } | Edit::Delete(id) | Edit::Move { id, .. } => id,
            Edit::Update(place) => &place.id,
            _ => return true,
        };
        let source = key(id);
        let Some((actual, edited)) = copies.get(&source).cloned() else {
            replay = true;
            *discarded |= !matches!(action, Edit::Delete(_));
            return false;
        };
        let here = (actual.clone(), id.clone());
        match action {
            Edit::Relocate { to, .. } => {
                copies.remove(&source);
                let dest = (to.clone(), id.clone());
                if dest == here {
                    copies.insert(dest, (to.clone(), edited));
                    replay = true;
                    return false;
                }
                if !occupied.insert(dest.clone()) {
                    replay = true;
                    *discarded = true;
                    return false;
                }
                copies.insert(dest, (to.clone(), false));
                occupied.remove(&here);
                // Regenerate the move with the current note and its author.
                replay |= edited;
            }
            Edit::Delete(_) => {
                copies.remove(&source);
                occupied.remove(&here);
            }
            _ => {}
        }
        if actual.as_deref() != parent {
            replay = true;
            // A reorder refers to a neighbor in the old list.
            if matches!(action, Edit::Move { .. }) {
                return false;
            }
            *edit = action.clone().in_list(actual);
        }
        true
    });
    replay
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Create,
    Join,
    Status,
    Cancel { expired: bool },
    Fetch,
    Append,
    Withdraw,
    Waiting,
    Decline,
    Report,
    Close,
}

impl Step {
    fn path(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Join => "join",
            Self::Status => "status",
            Self::Cancel { .. } => "cancel",
            Self::Fetch => "fetch",
            Self::Append => "append",
            Self::Withdraw => "withdraw",
            Self::Waiting => "waiting",
            Self::Decline => "decline",
            Self::Report => "report",
            Self::Close => "close",
        }
    }

    /// The complete set of fields allowed to leave the vault. Select these
    /// from the queued operation, never from arbitrary UI JSON or a view.
    /// The only free text here is the reporter's own explanation.
    fn payload<'a>(self, map: &str, r: &'a Record) -> Result<Cow<'a, [u8]>> {
        fn id(s: &str) -> Result<&str> {
            ensure!(valid_hex(s, 32), "invalid routing identifier");
            Ok(s)
        }
        let map = id(map)?;
        let job = || r.jobs.front().context("missing queued operation");
        let fields = match self {
            Self::Append => {
                let body = &r.staged.as_ref().context("missing staged operation")?.body;
                check_append(map, r.active()?.seq, &job()?.op, body)
                    .map_err(|_| anyhow::anyhow!("invalid queued MLS envelope"))?;
                return Ok(Cow::Borrowed(body));
            }
            Self::Create => {
                let Phase::Creating(op) = &r.phase else {
                    bail!("missing creation")
                };
                json!({"map":map,"op":id(op)?})
            }
            Self::Join | Self::Status | Self::Cancel { .. } => {
                let Phase::Joining(join) = &r.phase else {
                    bail!("missing join request")
                };
                let a = &join.applicant;
                let request = id(&a.request)?;
                if matches!(self, Self::Join) {
                    ensure!(join.link.map == map && join.link.invite == a.invite);
                    // A profile preview must still open with this invitation.
                    join.link.submitted_profile(a)?;
                    ensure!(decode(&a.proof)?.len() == 3309);
                    json!({"map":map,"request":request,"invite":id(&a.invite)?,"package":a.package,"proof":a.proof})
                } else {
                    json!({"map":map,"request":request})
                }
            }
            Self::Fetch => json!({"map":map,"after":r.active()?.seq}),
            Self::Waiting => json!({"map":map}),
            Self::Withdraw => json!({"map":map,"op":id(&job()?.op)?}),
            Self::Close => json!({"map":map,"op":id(&job()?.op)?,"expected":r.active()?.seq}),
            Self::Decline => {
                let Command::Decline(request) = &job()?.command else {
                    bail!("missing decline")
                };
                json!({"map":map,"request":id(request)?})
            }
            Self::Report => {
                let job = job()?;
                match &job.command {
                    Command::Report { op, reason } => {
                        json!({"map":map,"op":id(op)?,"reason":reason})
                    }
                    Command::ReportMap { reason, details } => {
                        let mut fields =
                            json!({"map":map,"submission":id(&job.op)?,"reason":reason});
                        if !details.is_empty() {
                            fields["details"] = json!(details);
                        }
                        fields
                    }
                    _ => bail!("missing report"),
                }
            }
        };
        Ok(Cow::Owned(serde_json::to_vec(&fields)?))
    }
}

#[derive(Default)]
pub(crate) struct Turn {
    step: Option<Step>,
    request_id: [u8; 32],
    fetched: bool,
    checked: bool,
    conflicts: u8,
    rejected_at: Option<(u64, String)>,
}

impl Client {
    /// Only one transport can own a turn for a particular map. The caller
    /// serializes begin/receive pairs and abandons a turn on transport error.
    pub fn begin(&mut self, map: &str) -> Result<Option<Request>> {
        self.turns.remove(map);
        let record: Record = self.vault.read(map)?;
        self.next(map, record, Turn::default())
    }

    fn request(
        &mut self,
        map: &str,
        mut turn: Turn,
        step: Step,
        record: &Record,
    ) -> Result<Option<Request>> {
        let request = Request::sign(&self.identity, step.path(), &step.payload(map, record)?)?;
        turn.step = Some(step);
        turn.request_id = request.id;
        self.turns.insert(map.to_owned(), turn);
        Ok(Some(request))
    }

    fn next(&mut self, map: &str, mut r: Record, turn: Turn) -> Result<Option<Request>> {
        ensure!(turn.conflicts <= 4, "too many concurrent changes");
        let step = match &mut r.phase {
            Phase::End(_) | Phase::EndWithFailedReports(..) => return Ok(None),
            Phase::Removed(_) | Phase::RemovedWithLists(..) => {
                if r.jobs.is_empty() {
                    return Ok(None);
                }
                Step::Report
            }
            Phase::Creating(_) => Step::Create,
            Phase::Joining(join) => {
                let a = &join.applicant;
                let blocked = self.blocked.contains(&join.link.issuer);
                // A request can expire offline, before its first upload
                // or after a response went missing. Cancellation is safe
                // in the latter case: an existing admission returns 409.
                let expired = !join.cancel
                    && !blocked
                    && crate::group::validate_package(map, &a.applicant, &decode(&a.package)?)
                        .is_err_and(|error| expired_package(&error));
                if (blocked || expired) && !join.sent {
                    r.end(if expired {
                        End::Expired
                    } else {
                        End::Cancelled
                    });
                    self.vault.write(map, &r)?;
                    return Ok(None);
                }
                let cancel = join.cancel || blocked || expired;
                if join.acknowledged || cancel {
                    let cancel = cancel && !matches!(turn.step, Some(Step::Cancel { .. }));
                    if cancel {
                        Step::Cancel { expired }
                    } else {
                        Step::Status
                    }
                } else {
                    if !join.sent {
                        join.sent = true;
                        self.vault.write(map, &r)?;
                    }
                    Step::Join
                }
            }
            Phase::Active | Phase::ActiveWithFailedReports(_) => {
                // A previously accepted Commit cannot be decrypted by its
                // sender. Resolve any uncertain append BEFORE reading the log.
                if let Some(attempt) = &r.staged {
                    let job = r.jobs.front().context("missing staged operation")?;
                    let stale = matches!(&job.command, Command::Admit { applicant, .. }
                        if r.active()?.validate_applicant(map, applicant).is_err());
                    if attempt.withdrawing()
                        || r.deleting()
                        || stale
                        || self.withdrawn(&r, &job.command)
                    {
                        if r.staged.as_mut().is_some_and(Attempt::withdraw) {
                            self.vault.write(map, &r)?;
                        }
                        return self.request(map, turn, Step::Withdraw, &r);
                    }
                    return self.request(map, turn, Step::Append, &r);
                }
                if r.deleting() {
                    // Never publish an outstanding approval or edit on the
                    // way to deletion. Resolve any in-flight append above
                    // before changing the front of the queue.
                    let count = r.jobs.len();
                    r.jobs
                        .retain(|j| matches!(j.command, Command::Close) || j.command.is_report());
                    if r.jobs.len() != count {
                        self.vault.write(map, &r)?;
                    }
                    // Retry a possibly acknowledged close before fetching.
                    // A fetch would give 410 even if our own close succeeded.
                    // The service checks the head and current admin role.
                    if turn.step.is_none() && r.jobs.len() == 1 {
                        return self.outbound(map, r, turn);
                    }
                }
                if turn.fetched {
                    return self.outbound(map, r, turn);
                }
                Step::Fetch
            }
        };
        self.request(map, turn, step, &r)
    }

    /// Prepare at most one outbound operation after fetching or for a close,
    /// skipping expired join attempts without delaying the next valid edit.
    fn outbound(&mut self, map: &str, mut r: Record, turn: Turn) -> Result<Option<Request>> {
        let step = loop {
            self.prune_blocked(map, &mut r)?;
            if !r.deleting() && !self.prioritize_departures(map, &mut r)? {
                return Ok(None);
            }
            let Some(job) = r.jobs.front() else {
                if !turn.checked && r.active()?.shared.policy.admin(&self.who) {
                    break Step::Waiting;
                }
                return Ok(None);
            };
            match &job.command {
                Command::Report { .. } | Command::ReportMap { .. } => break Step::Report,
                Command::Close => break Step::Close,
                Command::Decline(_) => break Step::Decline,
                _ => {}
            }
            let replica = r.replica.as_mut().context("no replica")?;
            if let Some((next, append)) = replica.prepare(map, &self.who, job)? {
                r.staged = Some(Attempt {
                    next,
                    body: serde_json::to_vec(&append)?,
                });
                self.vault.write(map, &r)?;
                break Step::Append;
            }
            let Command::Admit { applicant, .. } = &job.command else {
                bail!("unexpected empty append");
            };
            r.waiting.retain(|a| a.request != applicant.request);
            r.jobs.pop_front();
            r.discarded = true;
            self.vault.write(map, &r)?;
        };
        self.request(map, turn, step, &r)
    }

    /// Close the gap between posting a Leave and rotating keys. An admin
    /// must commit the removal ahead of even previously queued offline edits.
    /// Viewers can still leave or send a report while waiting.
    fn prioritize_departures(&mut self, map: &str, r: &mut Record) -> Result<bool> {
        let policy = &r.active()?.shared.policy;
        let Some((id, _)) = policy.members.iter().find(|(_, m)| m.leaving) else {
            return Ok(true);
        };
        if policy.admin(&self.who) {
            let target = id.clone();
            let index = r
                .jobs
                .iter()
                .position(|j| matches!(&j.command, Command::Remove(t) if *t == target));
            let removal = if let Some(i) = index {
                r.jobs.remove(i).unwrap()
            } else {
                crate::replica::Job {
                    op: new_id()?,
                    command: Command::Remove(target),
                }
            };
            r.jobs.push_front(removal);
            // The staged Commit and this job are written atomically by next.
        } else {
            let Some(i) = r
                .jobs
                .iter()
                .position(|j| matches!(j.command, Command::Leave) || j.command.is_report())
            else {
                return Ok(false);
            };
            if i > 0 {
                let safe = r.jobs.remove(i).unwrap();
                r.jobs.push_front(safe);
                self.vault.write(map, r)?;
            }
        }
        Ok(true)
    }

    fn withdrawn(&self, r: &Record, command: &Command) -> bool {
        match command {
            // Resolve uncertain legacy appends once, without sending them again.
            Command::Invite { .. } | Command::Revoke(_) => true,
            Command::Admit { applicant, .. } => !r.allowed(applicant, &self.blocked),
            // Do not grant an intermediate editor role to someone the user
            // has since decided to remove, even on an interrupted sync.
            Command::Role {
                target,
                role: Role::Admin,
            } => {
                self.blocked.contains(target)
                    || r.jobs
                        .iter()
                        .any(|j| matches!(&j.command, Command::Remove(id) if id == target))
            }
            _ => false,
        }
    }

    fn prune_blocked(&mut self, map: &str, r: &mut Record) -> Result<()> {
        let mut changed = false;
        while r
            .jobs
            .front()
            .is_some_and(|j| self.withdrawn(r, &j.command))
        {
            changed = true;
            r.jobs.pop_front();
        }
        if changed {
            self.vault.write(map, r)?;
        }
        Ok(())
    }

    pub fn receive(&mut self, map: &str, status: u16, bytes: &[u8]) -> Result<Option<Request>> {
        let mut turn = self.turns.remove(map).context("not synchronizing")?;
        let step = turn.step.context("no request")?;
        // Generic proxy errors and stale replies must never destroy a
        // replica or consume a pending operation. This checks correlation,
        // not authorship. Only MLS messages can change the shared map.
        if matches!(status, 403 | 404 | 409 | 410) {
            ensure!(bytes.len() <= 256);
            let receipt: Value = serde_json::from_slice(bytes)?;
            ensure!(receipt == json!({"status":status,"request":hex::encode(turn.request_id)}));
        }
        if status == 200
            && matches!(
                step,
                Step::Join | Step::Cancel { .. } | Step::Close | Step::Report | Step::Decline
            )
        {
            ensure!(bytes.len() <= 256 && serde_json::from_slice::<Value>(bytes)? == json!({}));
        }
        let mut r: Record = self.vault.read(map)?;
        if status != 200 {
            match (step, status) {
                (Step::Join | Step::Status | Step::Cancel { .. }, 404 | 410 | 403) => {
                    r.end(End::Revoked)
                }
                // The previous membership may still be waiting for an
                // editor to process a Leave. Only status can confirm a decline.
                (Step::Join, 409) => r.end(End::Conflict),
                // Admission won. A user cancellation still leaves after
                // joining. Expiry alone must not undo an earlier approval.
                (Step::Cancel { .. }, 409) => {}
                (Step::Fetch | Step::Close | Step::Waiting | Step::Withdraw, 410) => {
                    r.removed(&self.who)
                }
                (Step::Append | Step::Close, 403 | 409 | 410) => {
                    // This result is authoritative. Keep the advanced ratchet,
                    // drop only the speculative result, then fetch the winner.
                    if r.staged.take().is_some_and(|a| a.withdrawing()) {
                        // A block arrived while the original POST was in
                        // flight. Its rejection completes the withdrawal.
                        r.jobs.pop_front();
                    } else {
                        let rejected = r.jobs.front().context("missing rejected job")?;
                        turn.rejected_at = Some((r.active()?.seq, rejected.op.clone()));
                    }
                    turn.fetched = false;
                    turn.conflicts += 1;
                }
                (Step::Waiting, 403) => {
                    turn.fetched = false;
                    turn.conflicts += 1;
                }
                (Step::Decline, 403 | 404 | 409 | 410) | (Step::Report, 403 | 404 | 410) => {
                    // Removal can race an in-flight report. Keep it for an
                    // explicit outcome in the removed state.
                    if step == Step::Report && status == 410 && r.replica.is_some() {
                        turn.fetched = false;
                        turn.conflicts += 1;
                        return self.next(map, r, turn);
                    }
                    r.jobs.pop_front();
                    if step == Step::Report {
                        match &mut r.phase {
                            Phase::Removed(work) | Phase::RemovedWithLists(work, _) => {
                                work.failed_reports += 1
                            }
                            Phase::Active => r.phase = Phase::ActiveWithFailedReports(1),
                            Phase::ActiveWithFailedReports(count) => *count += 1,
                            _ => bail!("unexpected report result"),
                        }
                    }
                    turn.fetched = false;
                }
                _ => bail!("delivery unavailable ({status})"),
            }
            self.vault.write(map, &r)?;
            return self.next(map, r, turn);
        }
        ensure!(bytes.len() <= 64 << 20);
        let mut changed = true;
        match step {
            Step::Create => {
                ensure!(serde_json::from_slice::<Value>(bytes)?["head"] == 0);
                r.phase = Phase::Active;
                turn.fetched = true;
            }
            Step::Join => {
                let Phase::Joining(join) = &mut r.phase else {
                    bail!("not joining")
                };
                join.acknowledged = true;
            }
            Step::Cancel { expired } => r.end(if expired {
                End::Expired
            } else {
                End::Cancelled
            }),
            Step::Close if matches!(r.phase, Phase::ActiveWithFailedReports(_)) => {
                r.end(End::Closed)
            }
            Step::Close => {
                self.vault.forget(map)?;
                return Ok(None);
            }
            Step::Status => {
                let Phase::Joining(join) = &r.phase else {
                    bail!("not joining")
                };
                match serde_json::from_slice(bytes)? {
                    Status::Pending => {
                        if !join.cancel && !self.blocked.contains(&join.link.issuer) {
                            return Ok(None);
                        }
                    }
                    Status::Declined => r.end(End::Declined),
                    Status::Revoked => r.end(End::Revoked),
                    Status::Cancelled => r.end(End::Cancelled),
                    status @ Status::Admitted { .. } => {
                        let replica = Replica::join(
                            &join.link,
                            &join.applicant.request,
                            &self.who,
                            &join.session,
                            status,
                        )?;
                        let name = join.name.clone();
                        let exit = join.cancel || self.blocked.contains(&join.link.issuer);
                        r = Record::new(Phase::Active, Some(replica));
                        if exit {
                            r.enqueue(Command::Leave)?;
                        } else if !name.is_empty() {
                            r.enqueue(Command::Profile(name))?;
                        }
                    }
                }
            }
            Step::Fetch => {
                changed = self.events(map, &mut r, &mut turn, serde_json::from_slice(bytes)?)?
            }
            Step::Waiting => {
                turn.checked = true;
                changed = self.waiting(map, &mut r, serde_json::from_slice(bytes)?)?;
            }
            Step::Report | Step::Decline => {
                let job = r.jobs.pop_front().context("missing job")?;
                if let Command::Decline(req) = job.command {
                    r.waiting.retain(|a| a.request != req);
                }
            }
            Step::Append | Step::Withdraw => {
                let attempt = r.staged.take().context("missing attempt")?;
                let ack = serde_json::from_slice::<Value>(bytes)?;
                let seq = ack.get("seq").context("missing sequence")?;
                let job = r.jobs.pop_front().context("missing job")?;
                if step == Step::Withdraw && seq.is_null() {
                    // No append reached the log. Retain the advanced sending
                    // ratchet but discard the speculative membership change.
                    turn.fetched = false;
                } else if *seq != attempt.next.seq {
                    bail!("wrong append sequence");
                } else if matches!(job.command, Command::Leave) {
                    r.end(End::Left);
                } else {
                    r.replica = Some(attempt.next);
                    let history = if matches!(job.command, Command::Admit { .. }) {
                        History::Fresh
                    } else {
                        History::Unchanged
                    };
                    r.reconcile(&self.who, history)?;
                }
            }
        }
        if changed {
            self.vault.write(map, &r)?;
        }
        self.next(map, r, turn)
    }

    fn events(&self, map: &str, r: &mut Record, turn: &mut Turn, page: Page) -> Result<bool> {
        // Follow each incoming edit in order. With unsent edits, the user
        // sees a different tree from the confirmed one. Build it once and
        // merge each delta into it instead of replaying the whole outbox
        // for every event in this page.
        let custom = r.visibility.is_custom();
        let mut pending = (custom
            && !page.events.is_empty()
            && r.jobs
                .iter()
                .any(|j| matches!(j.command, Command::Edit { .. })))
        .then(|| r.projection(&self.who))
        .transpose()?;
        let seq = r.active()?.seq;
        ensure!(
            page.head >= seq && (page.head == seq || !page.events.is_empty()),
            "invalid log"
        );
        let mut history = History::Unchanged;
        for event in &page.events {
            ensure!(event.seq <= page.head);
            let replica = r.replica.as_mut().context("no replica")?;
            let mut lost_list = false;
            if let Some((delta, confirmed)) = replica.apply(map, event)? {
                lost_list = confirmed.after.lists.len() < confirmed.before.lists.len();
                if follow_places(&mut r.jobs, &confirmed, &mut r.discarded) {
                    history = History::Fresh;
                }
                // When a move needs replay, or its destination vanished,
                // a speculative Loro merge can show a temporary location.
                // Follow the actual rebased copy below instead.
                let change = match &mut pending {
                    None => Some(confirmed),
                    Some(_) if lost_list || matches!(history, History::Fresh) => None,
                    Some(local) => local.apply(&delta, &event.sender, &event.op).ok(),
                };
                if custom && let Some(change) = change {
                    r.visibility.follow(
                        &change.before.projected(),
                        &change.after.projected(),
                        &self.blocked,
                    );
                }
            }
            match &event.header {
                Header::Role { target, role } => {
                    // A promotion later on this page must not revive a
                    // deletion, approval or edit from before our demotion.
                    if target == &self.who && !role.can_manage() {
                        r.jobs.retain(|job| {
                            if matches!(job.command, Command::Profile(_) | Command::Leave)
                                || job.command.is_report()
                            {
                                return true;
                            }
                            r.discarded = true;
                            false
                        });
                        r.waiting.clear();
                        if let Some(local) = pending.take() {
                            r.visibility.follow(
                                &local.contents()?,
                                &replica.shared.doc.contents()?,
                                &self.blocked,
                            );
                        }
                    } else {
                        // Another editor fulfilled this intent. A later
                        // reversal is a new decision, even on the same page.
                        r.jobs.retain(|job| {
                            !matches!(&job.command,
                            Command::Role { target: who, role: next }
                            if who == target && next == role)
                        });
                    }
                }
                Header::Remove { target } => {
                    // Retire actions for this membership at the authenticated
                    // removal, before a later event on this same page can
                    // admit the installation again. A pending removal has
                    // already succeeded, but a role change is now stale.
                    r.jobs.retain(|job| match &job.command {
                        Command::Role { target: who, .. } if who == target => {
                            r.discarded = true;
                            false
                        }
                        Command::Remove(who) if who == target => false,
                        _ => true,
                    });
                }
                Header::Admit {
                    target, request, ..
                } => {
                    // Another editor has already completed this admission.
                    // Retire local decisions now, even if the applicant is
                    // removed again before we reach the end of the page.
                    r.waiting.retain(|a| a.applicant != *target);
                    r.jobs.retain(|job| match &job.command {
                        Command::Admit { applicant, .. } => applicant.applicant != *target,
                        Command::Decline(id) => id != request,
                        _ => true,
                    });
                    history = History::Fresh;
                }
                Header::Edit if matches!(history, History::Unchanged) => history = History::Merged,
                _ => {}
            }
            // Later events in the same page must see the same copies as
            // they would after a sync boundary here. Ordinary independent
            // changes still need just one reconciliation per page.
            if lost_list || matches!(history, History::Fresh) {
                self.reconcile_projection(r, history, &mut pending)?;
                history = History::Unchanged;
            }
        }
        let seq = r.active()?.seq;
        turn.fetched = seq == page.head;
        if let Some((at, op)) = turn.rejected_at.take()
            && at == seq
            && let Some(rejected) = r.jobs.front().filter(|job| job.op == op)
        {
            // Decline and cancellation are not MLS events. The request can
            // disappear while an editor is preparing its admission. A local
            // block during the fetch may already have retired that exact job.
            if let Command::Admit { applicant, .. } = &rejected.command {
                r.waiting.retain(|a| a.request != applicant.request);
                r.jobs.pop_front();
                return Ok(true);
            }
            bail!("delivery rejected an unchanged operation");
        }
        if page.events.is_empty() {
            return Ok(false);
        }
        self.reconcile_projection(r, history, &mut pending)?;
        Ok(true)
    }

    fn reconcile_projection(
        &self,
        r: &mut Record,
        history: History,
        pending: &mut Option<Document>,
    ) -> Result<()> {
        if let (Some(local), Some(reconciled)) = (pending, r.reconcile(&self.who, history)?) {
            // Account for a rebase or edits dropped after a role change.
            let before = local.contents()?;
            let after = reconciled.contents()?;
            if before != after {
                r.visibility.follow(&before, &after, &self.blocked);
            }
            *local = reconciled;
        }
        Ok(())
    }

    fn waiting(&self, map: &str, r: &mut Record, waiting: Waiting) -> Result<bool> {
        let mut pending = vec![];
        let mut expired = false;
        for a in waiting.requests {
            if !r.current_request(&a) || r.handled(&a.request) || r.exiting() {
                continue;
            }
            // One malformed or expired package must not prevent other joins.
            let replica = r.active()?;
            if let Err(error) = replica.validate_applicant(map, &a) {
                // The grant proof has already bound this request ID.
                // Withdraw stale work even if the applicant never returns.
                if expired_package(&error) {
                    r.enqueue(Command::Decline(a.request))?;
                    expired = true;
                }
                continue;
            }
            // A local block hides a current request without deciding for
            // other editors. Expired requests above are stale for everyone.
            if !self.blocked.contains(&a.applicant) {
                pending.push(a);
            }
        }
        let changed = expired || r.waiting != pending;
        r.waiting = pending;
        Ok(changed)
    }
}
