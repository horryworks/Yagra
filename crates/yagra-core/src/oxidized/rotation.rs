// SPDX-License-Identifier: AGPL-3.0-only
//! Trying a node's CLI logins one after another and remembering the one that works, without
//! locking anything out (ADR-210 stage 3, decisions 17-23).
//!
//! The judgement is [`next_step`], which is pure and takes the time as an argument: given a node's
//! candidates, where it is in its pass through them and every recent attempt, it says which login
//! to try now, or until when to wait. The leader loop at the bottom ([`run_rotation_loop`]) acts on
//! it and waits; `POST …/config-backup/fetch` asks it which login is next and tries that one at
//! once ([`login_to_force`]) — a person's press is not held back by the limits (decision 25), and
//! what it spends counts against the loop's.
//!
//! The limits are a node's scan mode's ([`limits_of`], the user's three speeds, decision 27): how
//! long after a failure the next try waits, how many failed logins one device may see in its
//! window, how many failures of one login the whole fleet may spend in an hour — that one protects
//! an account a TACACS+ or RADIUS server shares between many devices, so it is the strictest mode
//! among the nodes that try the login, and a login each device checks itself has none
//! ([`login_caps`]) — and how long a device that does not answer
//! is dialled before the node gives up. A candidate a limit holds back is waited for, never
//! skipped: skipping it would spend another failure at the same device on a login that is further
//! down the list.
//!
//! Only Yagra starts a login with a candidate nobody has confirmed: such a node carries its login
//! in oxidized's node list only while a fetch Yagra asked for is outstanding, and is parked the
//! rest of the time (`source::source_nodes`), so no fetch Yagra did not ask for can spend an
//! attempt the limits did not allow. A node whose login works is not this loop's: the scheduled
//! run fetches it (`schedule.rs`, stage 6), and the two take turns ([`Turns`]).
//!
//! 🚨 **oxidized's node list is never re-read while a fetch is out** ([`may_reload`]). oxidized
//! 0.37 rebuilds every node object on a reload and does not carry the running mark across
//! (`Nodes#update_nodes` copies `last` and `stats` only), and `/node/next` has already set `last` to
//! nothing — so a node being fetched reads as never fetched and a second job starts with whatever
//! login the list now holds. Measured on a lab deployment: one fetch-now, two logins, and the
//! second one's result recorded against the wrong login. So a reload asks [`may_reload`] first,
//! and this loop starts its batch only when nothing is out. ⚠️ One reload does not wait: the
//! status loop reloads anyway after two skipped ticks (`status::MAX_SKIPPED_RELOADS`), so that a
//! node switched off or a login taken away still reaches oxidized while fetches keep coming. A
//! fetch out at that moment may run a second time — the price of that guarantee, taken knowingly.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use uuid::Uuid;
use yagra_base::config_backup::{
    Attempt, AttemptOutcome, BackupInput, BackupTarget, ConfigBackupRepo, LoginFailure, Protocol,
    Reach, Rotation, ScanMode,
};
use yagra_base::secrets::{CredentialStore, KIND_CLI_LOGIN};
use yagra_common::{NodeId, NodeState};

use crate::alerts::AlertManager;

use super::client::OxidizedClient;
use super::relay::Relay;
use super::source::{readiness, Readiness};

/// The window the fleet-wide limit on one login counts over, in every mode.
pub(crate) const WINDOW: chrono::TimeDelta = chrono::TimeDelta::hours(1);

/// One scan mode's limits (decision 27).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// The least time between a failed login and the next try at the same device.
    pub gap: chrono::TimeDelta,
    /// Failed logins one device may see in [`Limits::node_window`].
    pub node_cap: usize,
    pub node_window: chrono::TimeDelta,
    /// Failures of one login across the fleet in [`WINDOW`].
    pub login_cap: usize,
    /// How long a device that did not answer is left before the same login is tried again. No
    /// login was attempted, so nothing is counted; this only keeps a dead device from being dialled
    /// all the time.
    pub unreachable_retry: chrono::TimeDelta,
    /// How long a device may go on not answering before the node stops trying, until monitoring
    /// sees the device back ([`next_step`]).
    pub give_up: chrono::TimeDelta,
}

/// The limits of a scan mode. A mode this core does not know is held to the most careful one.
#[must_use]
pub(crate) const fn limits_of(mode: ScanMode) -> Limits {
    use chrono::TimeDelta as D;
    match mode {
        ScanMode::Rapid => Limits {
            gap: D::minutes(1),
            node_cap: 10,
            node_window: D::hours(1),
            login_cap: 30,
            unreachable_retry: D::minutes(10),
            give_up: D::hours(6),
        },
        ScanMode::Normal => Limits {
            gap: D::minutes(10),
            node_cap: 3,
            node_window: D::hours(1),
            login_cap: 5,
            unreachable_retry: D::hours(1),
            give_up: D::hours(24),
        },
        ScanMode::Slow | ScanMode::Unknown => Limits {
            gap: D::hours(1),
            node_cap: 3,
            node_window: D::hours(24),
            login_cap: 2,
            unreachable_retry: D::hours(6),
            give_up: D::hours(72),
        },
    }
}

/// The fleet-wide cap on each login: the smallest of the caps of every node that has it among its
/// candidates, so a login shared by a rapid node and a slow one is held to the slow one's. A login in
/// `local` has none ([`UNCAPPED`]): each device keeps that account for itself, so a failure at one
/// locks nothing at another (ADR-240 decision 20).
#[must_use]
pub(crate) fn login_caps(
    nodes: &[(Vec<Uuid>, ScanMode)],
    local: &HashSet<Uuid>,
) -> HashMap<Uuid, usize> {
    let mut caps: HashMap<Uuid, usize> = HashMap::new();
    for (cands, mode) in nodes {
        let cap = limits_of(*mode).login_cap;
        for c in cands {
            caps.entry(*c)
                .and_modify(|v| *v = (*v).min(cap))
                .or_insert(cap);
        }
    }
    for c in local {
        if let Some(cap) = caps.get_mut(c) {
            *cap = UNCAPPED;
        }
    }
    caps
}
/// How long a requested fetch may stay unanswered before it is counted as [`AttemptOutcome::Lost`].
/// oxidized's own time limit for one fetch is five minutes (`config::render`'s `timelimit`).
pub(crate) const REQUEST_TIMEOUT: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

/// How often the leader looks for a node whose next login is due.
const TICK: Duration = Duration::from_secs(60);
/// The nodes one batch starts of those no fleet-wide cap holds back ([`OpenTry`]): what one login's
/// cap lets through at the normal pace.
const OPEN_BATCH: usize = 5;
/// The fleet-wide cap of a login that has none.
const UNCAPPED: usize = usize::MAX;
/// Ticks between two prunes of old attempts.
const PRUNE_EVERY: u32 = 60;

/// The logins a node tries, in order: its own order when a person saved one (a login since deleted
/// or no longer a CLI login dropped), otherwise every CLI login in the try order.
#[must_use]
pub(crate) fn candidates(order: Option<&[Uuid]>, cli_logins: &[Uuid]) -> Vec<Uuid> {
    match order {
        Some(order) => {
            let mut seen = HashSet::new();
            order
                .iter()
                .copied()
                .filter(|id| cli_logins.contains(id) && seen.insert(*id))
                .collect()
        }
        None => cli_logins.to_vec(),
    }
}

/// What a node should do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Hand this login to oxidized, over this protocol, and fetch.
    Fetch(Uuid, Protocol),
    /// Try this login over this protocol, but not before then.
    Wait {
        credential: Uuid,
        protocol: Protocol,
        until: DateTime<Utc>,
    },
    /// Every candidate failed in this pass. Nothing is tried until the pass is restarted.
    Exhausted,
    /// There is no CLI login to try.
    NoCandidate,
}

/// When `failures` (ascending by time, all within `window` of now) next leave room under `limit`:
/// the moment the oldest one that keeps it full leaves the window.
fn room_at(
    failures: &[DateTime<Utc>],
    limit: usize,
    window: chrono::TimeDelta,
) -> Option<DateTime<Utc>> {
    if failures.len() < limit {
        return None;
    }
    Some(failures[failures.len() - limit] + window)
}

/// The earliest moment `credential` may be tried at this node, under the node's `limits` and the
/// login's fleet-wide `login_cap`.
fn allowed_at(
    credential: Uuid,
    limits: &Limits,
    login_cap: usize,
    node_attempts: &[Attempt],
    fleet_recent: &[Attempt],
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    let node_since = now - limits.node_window;
    let mut at_node: Vec<DateTime<Utc>> = node_attempts
        .iter()
        .filter(|a| a.outcome.is_login_failure() && a.at > node_since)
        .map(|a| a.at)
        .collect();
    at_node.sort();
    [
        Some(now),
        at_node.last().map(|t| *t + limits.gap),
        room_at(&at_node, limits.node_cap, limits.node_window),
        login_hold(credential, login_cap, fleet_recent, now).map(|h| h.until),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(now)
}

/// When the fleet-wide cap on `credential` next leaves room for a try; `None` when it does now.
fn login_hold(
    credential: Uuid,
    login_cap: usize,
    fleet_recent: &[Attempt],
    now: DateTime<Utc>,
) -> Option<LoginHold> {
    let since = now - WINDOW;
    let mut of_login: Vec<DateTime<Utc>> = fleet_recent
        .iter()
        .filter(|a| {
            a.credential_id == Some(credential) && a.outcome.is_login_failure() && a.at > since
        })
        .map(|a| a.at)
        .collect();
    of_login.sort();
    room_at(&of_login, login_cap, WINDOW).map(|until| LoginHold {
        until,
        failures: of_login.len(),
    })
}

/// A login the fleet-wide cap holds back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LoginHold {
    /// When the cap leaves room for one more try.
    pub until: DateTime<Utc>,
    /// Its failures across the fleet in the last [`WINDOW`].
    pub failures: usize,
}

/// When a person sent this node on past the limits, while its search still goes on (ADR-240 decision
/// 18). From then the fleet-wide cap on one login does not hold it; the device's own limits do.
fn lifted_at(rotation: &Rotation, candidates: &[Uuid]) -> Option<DateTime<Utc>> {
    rotation
        .limit_lifted_at
        .filter(|_| !settled(rotation, candidates))
}

/// Whether the try a person asked for has not been made yet, so it waits for no limit at all.
/// `last` is the node's newest attempt.
fn first_try_due(rotation: &Rotation, last: Option<&Attempt>) -> bool {
    rotation
        .limit_lifted_at
        .is_some_and(|t| last.is_none_or(|a| a.at < t))
}

/// Whether a node a person sent on waits only for its turn: the loop starts one batch at a time.
#[must_use]
pub(crate) fn waits_its_turn(
    rotation: &Rotation,
    candidates: &[Uuid],
    last: Option<&Attempt>,
    now: DateTime<Utc>,
) -> bool {
    lifted_at(rotation, candidates).is_some()
        && first_try_due(rotation, last)
        && !in_flight(rotation.requested_at, now)
}

/// Why a node's next try waits (ADR-240 decision 17). Said on the screen, because a search that
/// waits for another device's failures otherwise reads as one that has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WaitReason {
    /// The login has failed as often in the last hour as it may across every device.
    LoginLimit,
    /// The device has seen a failed login too recently, or too many of them.
    DeviceLimit,
    /// The device did not answer.
    NoAnswer,
    /// A person cancelled the last fetch.
    Cancelled,
    /// The try is due, and starts once the fetches of other devices have ended.
    OtherBackup,
}

/// How far a stored "next try" may lie past the moment worked out afresh and still be the same one:
/// PostgreSQL keeps microseconds, and a try is counted from when it started until it has ended.
const SAME_MOMENT: chrono::TimeDelta = chrono::TimeDelta::seconds(1);

/// Why `credential` waits until `until` at a node whose newest attempt ended as `last`.
/// `hold` is the fleet-wide cap on that login; the latest limit is the one that holds the try back.
#[must_use]
pub(crate) fn wait_reason(
    until: DateTime<Utc>,
    hold: Option<LoginHold>,
    last: Option<AttemptOutcome>,
) -> WaitReason {
    if hold.is_some_and(|h| h.until + SAME_MOMENT >= until) {
        return WaitReason::LoginLimit;
    }
    match last {
        Some(AttemptOutcome::Unreachable) => WaitReason::NoAnswer,
        Some(AttemptOutcome::Cancelled) => WaitReason::Cancelled,
        _ => WaitReason::DeviceLimit,
    }
}

/// Every login its fleet-wide cap holds back now.
pub(crate) async fn login_holds(
    repo: &ConfigBackupRepo,
    creds: &CredentialStore,
    logins: &[Uuid],
    now: DateTime<Utc>,
) -> anyhow::Result<HashMap<Uuid, LoginHold>> {
    let fleet = fleet_recent(repo, now).await?;
    let caps = login_caps(
        &candidate_sets(&repo.targets().await?, logins),
        &creds.local_cli_logins().await?,
    );
    Ok(caps
        .into_iter()
        .filter_map(|(c, cap)| login_hold(c, cap, &fleet, now).map(|h| (c, h)))
        .collect())
}

/// One node's side of [`next_step`]: what it may try, how, and what it has tried.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NodeSearch<'a> {
    /// From [`candidates`].
    pub candidates: &'a [Uuid],
    /// Which protocols each of them may go over.
    pub reach: Reach<'a>,
    pub rotation: &'a Rotation,
    /// The node's own attempts, newest first.
    pub attempts: &'a [Attempt],
}

/// Whether an attempt's outcome came from the device answering over the protocol it went over.
const fn device_answered(outcome: AttemptOutcome) -> bool {
    match outcome {
        AttemptOutcome::Success | AttemptOutcome::AuthFailed | AttemptOutcome::Other => true,
        AttemptOutcome::Unreachable
        | AttemptOutcome::Cancelled
        | AttemptOutcome::Lost
        | AttemptOutcome::Unknown => false,
    }
}

/// The protocol a pass starts on. A token a newer core wrote is never sent to oxidized
/// (`source.rs`); SSH is the harmless answer for a step nothing will act on.
fn first_protocol(input: BackupInput) -> Protocol {
    input.protocol(None).unwrap_or(Protocol::Ssh)
}

/// What failed in the current pass, against which protocols each login may go over.
#[derive(Debug, Clone, Copy)]
struct Pass<'a> {
    reach: Reach<'a>,
    candidates: &'a [Uuid],
    failures: &'a [LoginFailure],
}

impl Pass<'_> {
    /// The protocol an attempt went over; one recorded before ADR-242 went over the node's own.
    fn over(self, recorded: Option<Protocol>) -> Protocol {
        recorded.unwrap_or(first_protocol(self.reach.input))
    }

    /// Whether `login` has failed over `protocol`.
    fn failed_over(self, login: Uuid, protocol: Protocol) -> bool {
        self.failures
            .iter()
            .any(|f| f.credential_id == login && self.over(f.input) == protocol)
    }

    /// The first login telnet may be tried with that has not failed over it.
    fn telnet_left(self) -> Option<Uuid> {
        self.candidates.iter().copied().find(|c| {
            self.reach.allows(*c, Protocol::Telnet) && !self.failed_over(*c, Protocol::Telnet)
        })
    }

    /// The first login SSH may be tried with that has not failed at all.
    fn ssh_left(self) -> Option<Uuid> {
        self.candidates.iter().copied().find(|c| {
            self.reach.allows(*c, Protocol::Ssh)
                && !self.failures.iter().any(|f| f.credential_id == *c)
        })
    }

    /// The first login kept off telnet that has not failed over SSH.
    fn ssh_only_left(self) -> Option<Uuid> {
        self.candidates.iter().copied().find(|c| {
            !self.reach.allows(*c, Protocol::Telnet) && !self.failed_over(*c, Protocol::Ssh)
        })
    }
}

/// The login a pass tries next and the protocol it goes over; `None` when the pass is over.
/// `last` is how the node's newest attempt ended.
///
/// The search goes through every login SSH may be tried with, then through every login telnet may be
/// tried with (ADR-242 decisions 9 and 11). It is on telnet as soon as telnet has reached the
/// device, whether or not SSH got through the list; the logins kept off telnet are then tried over
/// SSH at the end. A port that does not connect once the other protocol has done its part is a
/// closed one, not a silent device, and ends the pass.
fn untried(
    pass: Pass<'_>,
    last: Option<(Option<Protocol>, AttemptOutcome)>,
) -> Option<(Uuid, Protocol)> {
    let closed = |p: Protocol| {
        last.is_some_and(|(over, o)| pass.over(over) == p && o == AttemptOutcome::Unreachable)
    };
    let telnet = pass.telnet_left().map(|c| (c, Protocol::Telnet));
    // Only an outcome the device itself gave counts; a fetch nobody heard back from (`Lost`), or
    // one a newer core named (`Unknown`), says nothing about whether telnet answers.
    let telnet_answers = pass
        .failures
        .iter()
        .any(|f| pass.over(f.input) == Protocol::Telnet && device_answered(f.outcome));
    if telnet_answers {
        return telnet.or_else(|| {
            pass.ssh_only_left()
                .filter(|_| !closed(Protocol::Ssh))
                .map(|c| (c, Protocol::Ssh))
        });
    }
    if let Some(c) = pass.ssh_left() {
        return Some((c, Protocol::Ssh));
    }
    // With no login for SSH, telnet that does not connect is all there is to know about the device:
    // it is silent, and is asked again.
    let ssh_had_its_part = pass
        .candidates
        .iter()
        .any(|c| pass.reach.allows(*c, Protocol::Ssh));
    telnet.filter(|_| !(ssh_had_its_part && closed(Protocol::Telnet)))
}

/// Whether `a` still says something about the device: a silence from before monitoring saw it gone
/// and back does not (ADR-242 decision 12).
#[must_use]
pub(crate) fn still_says(rotation: &Rotation, a: &Attempt) -> bool {
    a.outcome != AttemptOutcome::Unreachable
        || rotation.came_back_at.is_none_or(|back| a.at >= back)
}

/// The login a node still looking for one tries next, and over which protocol. `None` for a node
/// whose login works, where nothing is being looked for, and once the pass is over: while it is
/// `Some`, a refusal is a step of the search rather than its end.
#[must_use]
pub(crate) fn next_login(
    rotation: &Rotation,
    reach: Reach<'_>,
    candidates: &[Uuid],
    failures: &[LoginFailure],
    last: Option<&Attempt>,
) -> Option<(Uuid, Protocol)> {
    if settled(rotation, candidates) {
        return None;
    }
    let pass = Pass {
        reach,
        candidates,
        failures,
    };
    let last = last.filter(|a| still_says(rotation, a));
    untried(pass, last.map(|a| (a.input, a.outcome)))
}

/// How far a node's search for its login has got in the current pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LoginTally {
    /// The logins it tries over the protocol it is on; every one once nothing is left to try.
    pub total: usize,
    /// Those that have failed. While the search goes through them again over telnet, those that
    /// have failed over telnet.
    pub failed: usize,
    /// Every one was tried and the device refused each. `false` when one of them failed another
    /// way, because that one may be right, and while there is one left to try.
    pub all_refused: bool,
}

/// What a node tries next, from [`next_login`], and how far its search has got.
///
/// A pass that ended on a port that does not connect is over for every login: the ones only that
/// port was left for never fail by themselves, and count as failed here. Without that the pass
/// reads as one still short of its end, on a device that went silent.
#[must_use]
pub(crate) fn progress(
    rotation: &Rotation,
    reach: Reach<'_>,
    candidates: &[Uuid],
    failures: &[LoginFailure],
    last: Option<&Attempt>,
) -> (Option<(Uuid, Protocol)>, LoginTally) {
    let next = next_login(rotation, reach, candidates, failures, last);
    let mut tally = tally(reach, candidates, failures, next);
    let ended_on_closed_port = next.is_none()
        && reach.input != BackupInput::Unknown
        && !settled(rotation, candidates)
        && last.is_some_and(|a| a.outcome == AttemptOutcome::Unreachable);
    if ended_on_closed_port {
        tally.failed = tally.total;
    }
    (next, tally)
}

/// `failures` is what failed in the pass, `next` what [`next_login`] answered. A login no longer
/// among the candidates counts for nothing.
#[must_use]
pub(crate) fn tally(
    reach: Reach<'_>,
    candidates: &[Uuid],
    failures: &[LoginFailure],
    next: Option<(Uuid, Protocol)>,
) -> LoginTally {
    let pass = Pass {
        reach,
        candidates,
        failures,
    };
    let on = next.map(|(_, p)| p);
    let tried: Vec<Uuid> = candidates
        .iter()
        .copied()
        .filter(|c| on.is_none_or(|p| reach.allows(*c, p)))
        .collect();
    let count = tried
        .iter()
        .filter(|c| match on {
            Some(Protocol::Telnet) => pass.failed_over(**c, Protocol::Telnet),
            Some(Protocol::Ssh) | None => failures.iter().any(|f| f.credential_id == **c),
        })
        .count();
    LoginTally {
        total: tried.len(),
        failed: count,
        all_refused: next.is_none()
            && count > 0
            && count == candidates.len()
            && !failures.iter().any(|f| {
                candidates.contains(&f.credential_id) && f.outcome != AttemptOutcome::AuthFailed
            }),
    }
}

/// Which login a node tries next, over which protocol, and when.
///
/// - `node`: its candidates (from [`candidates`]), its row, its own attempts, and its setting.
///   `reach` is the node's setting. A fixed input ([`BackupInput::Ssh`], [`BackupInput::Telnet`])
///   is the protocol of every attempt; the automatic search ([`BackupInput::SshThenTelnet`]) picks
///   one per attempt (ADR-242), and never one a login is kept off (decision 11).
///   Its attempts are newest first, reaching back at least to the start of its pass.
/// - `fleet_recent`: every attempt in the fleet in the last [`WINDOW`], the node's included.
/// - `limits`: the node's scan mode's; `caps`: each login's fleet-wide cap ([`login_caps`]), the
///   node's own `login_cap` for a login missing from it.
///
/// A login remembered as working is tried again as long as it is still a candidate, over the
/// protocol it worked over. Otherwise the first candidate that has not failed since the pass began
/// is tried — after a device that did not answer, the same one again after
/// `limits.unreachable_retry`, until it has not answered for `limits.give_up`, when the node stops
/// as if every login had failed.
///
/// Once monitoring saw the device gone and back (`Rotation::came_back_at`, ADR-242 decision 12), what
/// did not answer before that says nothing about it any more: the pass goes on at once, with the
/// logins the device refused still counted as failed, and `limits.give_up` counts from there.
///
/// The automatic search starts a pass over SSH. When SSH does not connect, the same login is tried
/// over telnet next (the first one telnet may be tried with, for a login kept off it), with no extra
/// wait: nothing was refused, so nothing is spent. When telnet does
/// not connect either, the device is treated as silent and the next try is SSH again. A login SSH
/// refused moves on to the next login over SSH; once SSH has failed every login, the pass goes
/// through them again over telnet ([`untried`]), inside the same limits. Once telnet has reached
/// the device in this pass, the rest of the pass stays on telnet.
#[must_use]
pub(crate) fn next_step(
    node: &NodeSearch<'_>,
    fleet_recent: &[Attempt],
    limits: &Limits,
    caps: &HashMap<Uuid, usize>,
    now: DateTime<Utc>,
) -> Step {
    let NodeSearch {
        candidates,
        reach,
        rotation,
        attempts: node_attempts,
    } = *node;
    if candidates.is_empty() {
        return Step::NoCandidate;
    }
    let first = first_protocol(reach.input);
    let lifted = lifted_at(rotation, candidates);
    let decide = |credential: Uuid, protocol: Protocol, not_before: Option<DateTime<Utc>>| {
        if lifted.is_some() && first_try_due(rotation, node_attempts.first()) {
            return Step::Fetch(credential, protocol);
        }
        let cap = match lifted {
            Some(_) => UNCAPPED,
            None => caps.get(&credential).copied().unwrap_or(limits.login_cap),
        };
        let until = allowed_at(credential, limits, cap, node_attempts, fleet_recent, now)
            .max(not_before.unwrap_or(now));
        if until <= now {
            Step::Fetch(credential, protocol)
        } else {
            Step::Wait {
                credential,
                protocol,
                until,
            }
        }
    };
    if rotation.login_confirmed {
        if let Some(c) = rotation.credential_id.filter(|c| candidates.contains(c)) {
            let protocol = reach.protocol(c, rotation.try_input).unwrap_or(first);
            return decide(c, protocol, None);
        }
    }
    let round = rotation.round_started_at;
    let in_round: Vec<&Attempt> = node_attempts
        .iter()
        .filter(|a| round.is_none_or(|r| a.at >= r))
        .filter(|a| still_says(rotation, a))
        .collect();
    let failures: Vec<LoginFailure> = in_round
        .iter()
        .filter(|a| a.outcome.is_login_failure())
        .filter_map(|a| {
            Some(LoginFailure {
                credential_id: a.credential_id?,
                outcome: a.outcome,
                input: a.input,
            })
        })
        .collect();
    let pass = Pass {
        reach,
        candidates,
        failures: &failures,
    };
    let next = untried(pass, in_round.first().map(|a| (a.input, a.outcome)));
    if let Some(last) = in_round.first() {
        // A person cancelled the last fetch (stage 5 decision 56): the same login again, after the
        // interval a silent device gets, so a cancel is not undone a minute later by the rotation.
        // It is no evidence about the device, so it neither counts towards giving up nor moves on.
        if last.outcome == AttemptOutcome::Cancelled {
            if let Some(c) = last.credential_id.filter(|c| candidates.contains(c)) {
                let protocol = reach
                    .protocol(c, Some(pass.over(last.input)))
                    .unwrap_or(first);
                return decide(c, protocol, Some(last.at + limits.unreachable_retry));
            }
        }
        if last.outcome == AttemptOutcome::Unreachable {
            // The oldest of the run of "did not answer" this pass ends with.
            let since = in_round
                .iter()
                .take_while(|a| a.outcome == AttemptOutcome::Unreachable)
                .last()
                .map_or(last.at, |a| a.at);
            // "Try now" starts the wait for a silent device again.
            let since = lifted.map_or(since, |t| since.max(t));
            if now - since >= limits.give_up {
                return Step::Exhausted;
            }
            if let Some(c) = last.credential_id.filter(|c| candidates.contains(c)) {
                if pass.over(last.input) == Protocol::Ssh {
                    // SSH did not connect: telnet next, as soon as the limits allow.
                    let telnet = Some(c)
                        .filter(|c| reach.allows(*c, Protocol::Telnet))
                        .or_else(|| pass.telnet_left());
                    if let Some(t) = telnet {
                        return decide(t, Protocol::Telnet, None);
                    }
                }
                // Not `c`: a telnet try on behalf of a login kept off telnet went with another
                // login, one SSH may have refused already.
                return match next {
                    Some((n, protocol)) => {
                        decide(n, protocol, Some(last.at + limits.unreachable_retry))
                    }
                    None => Step::Exhausted,
                };
            }
        }
    }
    match next {
        Some((c, protocol)) => decide(c, protocol, None),
        None => Step::Exhausted,
    }
}

/// The login a person's "fetch now" tries: the one [`next_step`] would try, now, whatever the
/// limits say (stage 3 decision 25, the user's: "try at once, forced"). The limits hold back only
/// the leader's automatic rotation; the forced attempt is recorded like any other and counts
/// against it. `None` when there is nothing to try.
#[must_use]
pub(crate) const fn login_to_force(step: Step) -> Option<(Uuid, Protocol)> {
    match step {
        Step::Fetch(credential, protocol)
        | Step::Wait {
            credential,
            protocol,
            ..
        } => Some((credential, protocol)),
        Step::Exhausted | Step::NoCandidate => None,
    }
}

/// How an oxidized hook event ended, from its `OX_EVENT` and `OX_ERR_TYPE`. `None` for an event
/// that is not the end of a fetch.
///
/// The error types were measured on a lab deployment against an SSH server and a telnet server
/// with a wrong password, an address nothing answers on, and a closed port:
/// `Net::SSH::AuthenticationFailed`, `Oxidized::PromptUndetect` (telnet: the device only asks for
/// the login again), `Net::SSH::ConnectionTimeout` and `Errno::ECONNREFUSED`.
#[must_use]
pub(crate) fn classify(event: &str, err_type: &str) -> Option<AttemptOutcome> {
    match event {
        "node_success" => Some(AttemptOutcome::Success),
        "node_fail" => Some(match err_type.trim() {
            t if t.ends_with("AuthenticationFailed") => AttemptOutcome::AuthFailed,
            "Net::SSH::ConnectionTimeout"
            | "Errno::ECONNREFUSED"
            | "Errno::EHOSTUNREACH"
            | "Errno::ENETUNREACH" => AttemptOutcome::Unreachable,
            _ => AttemptOutcome::Other,
        }),
        _ => None,
    }
}

/// The CLI logins, in the try order of Credentials & secrets.
pub(crate) async fn cli_logins(creds: &CredentialStore) -> anyhow::Result<Vec<Uuid>> {
    creds.ids_of_kind(KIND_CLI_LOGIN).await
}

/// Whether a node has a login that works and is still one of its candidates, so oxidized's own
/// schedule fetches it and the rotation leaves it alone. A working login that was deleted, re-sealed
/// as another kind or taken out of the node's order is not: the node is parked without it, and the
/// rotation moves on to the next candidate.
#[must_use]
pub(crate) fn settled(rotation: &Rotation, candidates: &[Uuid]) -> bool {
    rotation.login_confirmed
        && rotation
            .credential_id
            .is_some_and(|c| candidates.contains(&c))
}

/// Whether a fetch Yagra asked for at `requested_at` is still outstanding.
#[must_use]
pub(crate) fn in_flight(requested_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    requested_at.is_some_and(|t| t > now - REQUEST_TIMEOUT)
}

/// What one node's next step is, read from the stores. `None` when the node is not configured or
/// not ready.
pub(crate) async fn step_of(
    repo: &ConfigBackupRepo,
    creds: &CredentialStore,
    relay: &Relay,
    node: Uuid,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<Step>> {
    let Some((cfg, rotation)) = repo.get_with_rotation(node).await? else {
        return Ok(None);
    };
    let logins = cli_logins(creds).await?;
    let cands = candidates(cfg.login_order.as_deref(), &logins);
    let platform = repo.platform(node).await?;
    let moved = repo.address_changed(node).await?;
    if readiness(
        Some(&cfg),
        &platform,
        !cands.is_empty(),
        moved,
        &relay.route(node),
    ) != Readiness::Ready
    {
        return Ok(None);
    }
    let node_attempts = repo.attempts_of(node, ATTEMPTS_PER_NODE).await?;
    let fleet = fleet_recent(repo, now).await?;
    let caps = login_caps(
        &candidate_sets(&repo.targets().await?, &logins),
        &creds.local_cli_logins().await?,
    );
    Ok(Some(next_step(
        &NodeSearch {
            candidates: &cands,
            reach: cfg.reach(),
            rotation: &rotation,
            attempts: &node_attempts,
        },
        &fleet,
        &limits_of(cfg.scan_mode),
        &caps,
        now,
    )))
}

/// Every configured node's candidates and scan mode, for [`login_caps`].
fn candidate_sets(targets: &[BackupTarget], logins: &[Uuid]) -> Vec<(Vec<Uuid>, ScanMode)> {
    targets
        .iter()
        .map(|t| {
            (
                candidates(t.config.login_order.as_deref(), logins),
                t.config.scan_mode,
            )
        })
        .collect()
}

/// Every attempt in the last [`WINDOW`] plus every fetch still out, which the limits count as if it
/// will fail.
pub(crate) async fn fleet_recent(
    repo: &ConfigBackupRepo,
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<Attempt>> {
    let mut all = repo.attempts_since(now - WINDOW).await?;
    all.extend(repo.outstanding(now - REQUEST_TIMEOUT).await?);
    Ok(all)
}

/// Whether oxidized's node list may be read again now: only while no fetch is out anywhere. See the
/// module doc for what a reload during a fetch does.
pub(crate) async fn may_reload(
    repo: &ConfigBackupRepo,
    now: DateTime<Utc>,
) -> anyhow::Result<bool> {
    Ok(!repo.any_outstanding(now - REQUEST_TIMEOUT).await?)
}

/// How many of a node's own attempts are read to find what its pass has tried and what its window
/// holds. More than two days of the fastest mode's ten failures an hour, since a pass may go
/// through every login twice (SSH, then telnet).
const ATTEMPTS_PER_NODE: i64 = 600;

/// A login due at a node that no fleet-wide cap holds back: a person sent the node on, or the device
/// checks the login itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenTry {
    node: Uuid,
    credential: Uuid,
    protocol: Protocol,
    /// The node's newest attempt.
    last: Option<DateTime<Utc>>,
}

/// The tries one batch starts, of those no cap thins out. The node longest without a try goes first,
/// so that those due a second try do not keep taking the batch from one still waiting for its first.
fn next_batch(mut open: Vec<OpenTry>) -> Vec<OpenTry> {
    open.sort_by_key(|t| (t.last, t.node));
    open.truncate(OPEN_BATCH);
    open
}

/// Whether monitoring sees a node there, from its liveness; `None` when that says neither. A node in
/// a maintenance window counts as gone, because nobody can tell whether it is off: the end of the
/// window is then its return.
const fn present(liveness: Option<NodeState>) -> Option<bool> {
    match liveness {
        Some(NodeState::Ok | NodeState::Warning | NodeState::Critical) => Some(true),
        Some(NodeState::Unreachable | NodeState::Maintenance) => Some(false),
        Some(NodeState::Unknown) | None => None,
    }
}

/// The nodes still looking for a login that monitoring newly sees gone, and those it sees back.
fn presence_changes(
    targets: &[BackupTarget],
    logins: &[Uuid],
    liveness: impl Fn(Uuid) -> Option<NodeState>,
) -> (Vec<Uuid>, Vec<Uuid>) {
    let (mut down, mut back) = (Vec::new(), Vec::new());
    for t in targets {
        let cands = candidates(t.config.login_order.as_deref(), logins);
        if settled(&t.rotation, &cands) {
            continue;
        }
        match (present(liveness(t.node_id)), t.rotation.seen_down) {
            (Some(false), false) => down.push(t.node_id),
            (Some(true), true) => back.push(t.node_id),
            (Some(false), true) | (Some(true), false) | (None, _) => {}
        }
    }
    (down, back)
}

/// What one look did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// The logins that were due were started, or none was.
    Done,
    /// A login is due, and a fetch this loop did not start is out: it takes a turn to start one.
    Held,
}

/// Who may hand oxidized its next fetch: the login search, or the fetches with a login that works
/// (`schedule.rs`: the daily run, the fetches people asked for and the tests of automatic save).
///
/// The search re-reads oxidized's node list, so it can start nothing while a fetch is out. The daily
/// run hands out its next one within seconds of the last, so it left no gap, and a search waited
/// hours for it to end (ADR-240 decision 21). Whoever holds this is the only one handing out.
pub(crate) type Turns = Arc<tokio::sync::Mutex<()>>;

/// How often the search looks whether the fetches still out have ended, while it holds the turn.
const DRAIN_POLL: Duration = Duration::from_secs(2);

/// Wait until no fetch is out. `false` when it could not be read, or a fetch a person asked for keeps
/// coming in: the turn is given back and taken again at the next look.
async fn drained(repo: &ConfigBackupRepo) -> bool {
    let wait = async {
        loop {
            match may_reload(repo, Utc::now()).await {
                Ok(true) => return true,
                Ok(false) => tokio::time::sleep(DRAIN_POLL).await,
                Err(e) => {
                    tracing::warn!(error = %e, "config backup: could not read the fetches still out");
                    return false;
                }
            }
        }
    };
    let limit = REQUEST_TIMEOUT.to_std().unwrap_or(TICK);
    tokio::time::timeout(limit, wait).await.unwrap_or(false)
}

/// One tick of the leader loop: count outstanding fetches nobody answered, then start the next
/// login of every node whose turn it is. `batch` is the nodes this loop started last.
async fn tick(
    client: &OxidizedClient,
    repo: &ConfigBackupRepo,
    creds: &CredentialStore,
    relay: &Relay,
    alerts: &AlertManager,
    batch: &mut HashSet<Uuid>,
) -> Look {
    let now = Utc::now();
    let (targets, logins, local, mut fleet) = match tokio::try_join!(
        repo.targets(),
        cli_logins(creds),
        creds.local_cli_logins(),
        fleet_recent(repo, now)
    ) {
        Ok(read) => read,
        Err(e) => {
            tracing::warn!(error = %e, "config backup: the rotation could not read its state");
            return Look::Done;
        }
    };
    // Written before the nodes are looked at: each one's rotation is read again below.
    let (down, back) = presence_changes(&targets, &logins, |n| {
        // Liveness, not `node_state`: an alert on one of its ports does not make a device gone.
        alerts.node_liveness(NodeId::from(n))
    });
    if !(down.is_empty() && back.is_empty()) {
        if let Err(e) = repo.note_presence(&down, &back, now).await {
            tracing::warn!(error = %e, "config backup: could not note which devices came back");
        }
    }
    // A batch starts only when nothing is out (the rule `may_reload` states, read here off the
    // targets already in hand). Lost fetches are still counted below, and they are what frees a
    // batch whose answer never came.
    let out = |t: &BackupTarget| in_flight(t.rotation.requested_at, now);
    let busy = targets.iter().any(out);
    // Its own last batch is still out: the others get the time until the next look.
    let own_out = targets.iter().any(|t| out(t) && batch.contains(&t.node_id));
    let caps = login_caps(&candidate_sets(&targets, &logins), &local);
    let mut open = Vec::new();
    let mut started = Vec::new();
    for t in targets {
        if t.rotation.requested_at.is_some() && !in_flight(t.rotation.requested_at, now) {
            match repo
                .record_result(t.node_id, AttemptOutcome::Lost, None)
                .await
            {
                Ok(Some(a)) => fleet.push(a),
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(node = %t.node_id, error = %e, "config backup: could not record a lost fetch");
                    continue;
                }
            }
        } else if in_flight(t.rotation.requested_at, now) {
            continue;
        }
        let cands = candidates(t.config.login_order.as_deref(), &logins);
        // A working login is fetched by the scheduled run (`schedule.rs`).
        if own_out || (settled(&t.rotation, &cands) && t.rotation.requested_at.is_none()) {
            continue;
        }
        if readiness(
            Some(&t.config),
            &t.platform,
            !cands.is_empty(),
            t.address_changed,
            &relay.route(t.node_id),
        ) != Readiness::Ready
        {
            continue;
        }
        let node_attempts = match repo.attempts_of(t.node_id, ATTEMPTS_PER_NODE).await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(node = %t.node_id, error = %e, "config backup: could not read attempts");
                continue;
            }
        };
        // Re-read: a lost fetch recorded above changed the rotation.
        let rotation = match repo.get_with_rotation(t.node_id).await {
            Ok(Some((_, r))) => r,
            _ => continue,
        };
        if settled(&rotation, &cands) {
            continue;
        }
        let step = next_step(
            &NodeSearch {
                candidates: &cands,
                reach: t.config.reach(),
                rotation: &rotation,
                attempts: &node_attempts,
            },
            &fleet,
            &limits_of(t.config.scan_mode),
            &caps,
            now,
        );
        let result = match step {
            Step::Fetch(..) if busy => return Look::Held,
            // No cap thins these out, so the batch is kept to a size oxidized gets through before
            // a request counts as lost. The rest wait for the next one.
            Step::Fetch(credential, protocol)
                if rotation.limit_lifted_at.is_some()
                    || caps.get(&credential) == Some(&UNCAPPED) =>
            {
                open.push(OpenTry {
                    node: t.node_id,
                    credential,
                    protocol,
                    last: node_attempts.first().map(|a| a.at),
                });
                Ok(())
            }
            Step::Fetch(credential, protocol) => {
                // Counted as if it will fail, so two nodes due in the same tick cannot both spend
                // the last failure a shared login has left.
                fleet.push(Attempt {
                    node_id: t.node_id,
                    credential_id: Some(credential),
                    outcome: AttemptOutcome::Lost,
                    new_version: None,
                    at: now,
                    input: Some(protocol),
                });
                hand_out(repo, t.node_id, credential, protocol, now, &mut started).await
            }
            Step::Wait { until, .. } => {
                if rotation.next_try_at == Some(until) {
                    Ok(())
                } else {
                    repo.set_next_try(t.node_id, Some(until)).await
                }
            }
            Step::Exhausted | Step::NoCandidate => {
                if rotation.next_try_at.is_none() && rotation.limit_lifted_at.is_none() {
                    Ok(())
                } else {
                    repo.end_search(t.node_id).await
                }
            }
        };
        if let Err(e) = result {
            tracing::warn!(node = %t.node_id, error = %e, "config backup: could not move the rotation on");
        }
    }
    for t in next_batch(open) {
        if let Err(e) = hand_out(repo, t.node, t.credential, t.protocol, now, &mut started).await {
            tracing::warn!(node = %t.node, error = %e, "config backup: could not move the rotation on");
        }
    }
    if started.is_empty() {
        return Look::Done;
    }
    *batch = started.iter().copied().collect();
    for node in start_fetches(client, &started).await {
        if let Err(e) = repo.clear_request(node).await {
            tracing::warn!(%node, error = %e, "config backup: could not withdraw a fetch request");
        }
    }
    Look::Done
}

/// Give a node the login it tries next, and note it as started.
async fn hand_out(
    repo: &ConfigBackupRepo,
    node: Uuid,
    credential: Uuid,
    protocol: Protocol,
    now: DateTime<Utc>,
    started: &mut Vec<Uuid>,
) -> anyhow::Result<()> {
    // `false`: a person's "fetch now" got there first.
    if repo
        .dispatch(node, credential, protocol, now, now - REQUEST_TIMEOUT)
        .await?
    {
        started.push(node);
    }
    Ok(())
}

/// Ask oxidized to re-read its node list (where the nodes just handed a login now appear) and to
/// fetch each of them now. Returns the nodes oxidized was not asked about — the caller withdraws
/// their requests, so an oxidized that did not answer is not later counted as a refused login.
pub(crate) async fn start_fetches(client: &OxidizedClient, nodes: &[Uuid]) -> Vec<Uuid> {
    if let Err(e) = client.reload().await {
        tracing::warn!(error = %e, "config backup: oxidized did not reload for a new login");
        metrics::counter!("yagra_oxidized_errors_total", "op" => "reload").increment(1);
        return nodes.to_vec();
    }
    let mut failed = Vec::new();
    for node in nodes {
        if let Err(e) = client.fetch_now(*node).await {
            tracing::warn!(%node, error = %e, "config backup: oxidized did not queue a fetch");
            metrics::counter!("yagra_oxidized_errors_total", "op" => "next").increment(1);
            failed.push(*node);
        }
    }
    failed
}

/// Runs until cancelled. Leader-only, for the reason `status.rs` gives: two cores would each start
/// the same node's next login, spending two attempts where the limits allowed one.
pub(crate) async fn run_rotation_loop(
    client: Arc<OxidizedClient>,
    repo: Arc<ConfigBackupRepo>,
    creds: Arc<CredentialStore>,
    relay: Arc<Relay>,
    alerts: Arc<AlertManager>,
    turns: Turns,
) {
    let mut every = tokio::time::interval(TICK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks = 0u32;
    let mut batch = HashSet::new();
    loop {
        every.tick().await;
        if tick(&client, &repo, &creds, &relay, &alerts, &mut batch).await == Look::Held {
            let _turn = turns.lock().await;
            if drained(&repo).await {
                tick(&client, &repo, &creds, &relay, &alerts, &mut batch).await;
            }
            // A whole period before the next look, so the others always get part of it.
            every.reset();
        }
        ticks = ticks.wrapping_add(1);
        if ticks.is_multiple_of(PRUNE_EVERY) {
            if let Err(e) = repo.prune_attempts().await {
                tracing::warn!(error = %e, "config backup: old attempts were not pruned");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_base::config_backup::LoginProtocol;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-22T10:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    fn minutes(m: i64) -> chrono::TimeDelta {
        chrono::TimeDelta::minutes(m)
    }

    const NODE: Uuid = Uuid::from_u128(1);
    const A: Uuid = Uuid::from_u128(0xa);
    const B: Uuid = Uuid::from_u128(0xb);
    const C: Uuid = Uuid::from_u128(0xc);

    fn attempt(node: Uuid, cred: Uuid, outcome: AttemptOutcome, at: DateTime<Utc>) -> Attempt {
        Attempt {
            node_id: node,
            credential_id: Some(cred),
            outcome,
            new_version: None,
            at,
            input: None,
        }
    }

    /// A node that holds no login to one protocol.
    fn both(input: BackupInput) -> Reach<'static> {
        Reach { input, only: &[] }
    }

    /// [`next_step`] for a node in Normal mode whose logins nobody else limits.
    fn step(
        cands: &[Uuid],
        rot: &Rotation,
        node: &[Attempt],
        fleet: &[Attempt],
        now: DateTime<Utc>,
    ) -> Step {
        next_step(
            &NodeSearch {
                candidates: cands,
                reach: both(BackupInput::Ssh),
                rotation: rot,
                attempts: node,
            },
            fleet,
            &limits_of(ScanMode::Normal),
            &HashMap::new(),
            now,
        )
    }

    fn fresh(round: DateTime<Utc>) -> Rotation {
        Rotation {
            round_started_at: Some(round),
            ..Rotation::default()
        }
    }

    /// Newest first, as `attempts_of` returns them.
    fn newest_first(mut v: Vec<Attempt>) -> Vec<Attempt> {
        v.sort_by_key(|a| std::cmp::Reverse(a.at));
        v
    }

    #[test]
    fn a_node_order_keeps_only_cli_logins_in_its_own_order() {
        let logins = [A, B, C];
        assert_eq!(candidates(None, &logins), vec![A, B, C]);
        let gone = Uuid::from_u128(0xdead);
        assert_eq!(candidates(Some(&[C, gone, A, C]), &logins), vec![C, A]);
        assert!(candidates(Some(&[]), &logins).is_empty());
    }

    /// Five devices refused the login within the hour: a device that has tried nothing waits for the
    /// login, not for itself, and the screen says so.
    #[test]
    fn a_wait_names_the_limit_that_holds_it() {
        let now = t0() + minutes(30);
        let fleet: Vec<Attempt> = (0..5)
            .map(|i| {
                attempt(
                    Uuid::from_u128(100 + i),
                    A,
                    AttemptOutcome::AuthFailed,
                    t0() + minutes(i64::try_from(i).expect("small")),
                )
            })
            .collect();
        let hold = login_hold(A, 5, &fleet, now);
        assert_eq!(
            hold,
            Some(LoginHold {
                until: t0() + WINDOW,
                failures: 5
            })
        );
        let Step::Wait { until, .. } = step(&[A, B], &fresh(t0()), &[], &fleet, now) else {
            panic!("the login has no room");
        };
        assert_eq!(wait_reason(until, hold, None), WaitReason::LoginLimit);
        // The other login has room, so what holds a try of it back is the device.
        assert_eq!(login_hold(B, 5, &fleet, now), None);
        assert_eq!(
            wait_reason(until, None, Some(AttemptOutcome::AuthFailed)),
            WaitReason::DeviceLimit
        );
        // A login with room sooner than the device allows is not the reason either.
        assert_eq!(
            wait_reason(until + minutes(5), hold, Some(AttemptOutcome::Unreachable)),
            WaitReason::NoAnswer
        );
        assert_eq!(
            wait_reason(until, None, Some(AttemptOutcome::Cancelled)),
            WaitReason::Cancelled
        );
    }

    /// "Try now": the next login goes out at once whatever holds it, and from then on only the
    /// device's own limits do, until the search ends.
    #[test]
    fn a_node_sent_on_waits_for_the_device_and_no_longer_for_the_login() {
        let now = t0() + minutes(30);
        let mut fleet: Vec<Attempt> = (0..5)
            .map(|i| {
                attempt(
                    Uuid::from_u128(100 + i),
                    A,
                    AttemptOutcome::AuthFailed,
                    t0(),
                )
            })
            .collect();
        fleet.extend(fleet.clone().into_iter().map(|a| Attempt {
            credential_id: Some(B),
            ..a
        }));
        let sent = Rotation {
            limit_lifted_at: Some(now),
            ..fresh(t0())
        };
        assert_eq!(
            step(&[A, B], &sent, &[], &fleet, now),
            Step::Fetch(A, Protocol::Ssh)
        );
        // A failure just before the press does not hold it either.
        let before = [attempt(
            NODE,
            A,
            AttemptOutcome::AuthFailed,
            now - minutes(1),
        )];
        assert_eq!(
            step(&[A, B], &sent, &before, &fleet, now),
            Step::Fetch(B, Protocol::Ssh)
        );
        // A fails: B waits the device's ten minutes, not the login's hour.
        let refused = [attempt(
            NODE,
            A,
            AttemptOutcome::AuthFailed,
            now + minutes(1),
        )];
        assert_eq!(
            step(&[A, B], &sent, &refused, &fleet, now + minutes(2)),
            Step::Wait {
                credential: B,
                protocol: Protocol::Ssh,
                until: now + minutes(11),
            }
        );
        assert_eq!(
            step(&[A, B], &sent, &refused, &fleet, now + minutes(11)),
            Step::Fetch(B, Protocol::Ssh)
        );
        // Every login failed: the press does not start another pass.
        let both = newest_first(vec![
            attempt(NODE, A, AttemptOutcome::AuthFailed, now + minutes(1)),
            attempt(NODE, B, AttemptOutcome::AuthFailed, now + minutes(12)),
        ]);
        assert_eq!(
            step(&[A, B], &sent, &both, &fleet, now + minutes(30)),
            Step::Exhausted
        );
        assert!(waits_its_turn(&sent, &[A, B], None, now));
        assert!(!waits_its_turn(&sent, &[A, B], refused.first(), now));
        assert!(!waits_its_turn(&fresh(t0()), &[A, B], None, now));
    }

    /// Of the nodes no cap holds back, one not tried yet goes before one due its second try, whatever
    /// their ids, and a batch takes only so many.
    #[test]
    fn nodes_no_cap_holds_back_take_turns_by_their_last_try() {
        let due = |id: u128, last: Option<i64>| OpenTry {
            node: Uuid::from_u128(id),
            credential: A,
            protocol: Protocol::Ssh,
            last: last.map(|m| t0() + minutes(m)),
        };
        let batch = next_batch(vec![
            due(1, Some(2)),
            due(2, Some(1)),
            due(3, None),
            due(4, Some(0)),
            due(5, None),
            due(6, Some(3)),
        ]);
        let order: Vec<u128> = batch.iter().map(|t| t.node.as_u128()).collect();
        assert_eq!(order, [3, 5, 4, 2, 1]);
        assert_eq!(order.len(), OPEN_BATCH);
    }

    /// A login each device checks itself waits for no other device's failures, only for this one's.
    #[test]
    fn a_local_login_is_not_held_by_other_devices() {
        let fleet: Vec<Attempt> = (10..40)
            .map(|n| attempt(Uuid::from_u128(n), A, AttemptOutcome::AuthFailed, t0()))
            .collect();
        let now = t0() + minutes(1);
        let sets = [(vec![A, B], ScanMode::Normal)];
        let at = |local: &HashSet<Uuid>, own: &[Attempt]| {
            next_step(
                &NodeSearch {
                    candidates: &[A, B],
                    reach: both(BackupInput::Ssh),
                    rotation: &fresh(t0()),
                    attempts: own,
                },
                &fleet,
                &limits_of(ScanMode::Normal),
                &login_caps(&sets, local),
                now,
            )
        };
        assert!(matches!(at(&HashSet::new(), &[]), Step::Wait { .. }));
        let local = HashSet::from([A, B]);
        assert_eq!(at(&local, &[]), Step::Fetch(A, Protocol::Ssh));
        let refused = [attempt(NODE, A, AttemptOutcome::AuthFailed, t0())];
        assert_eq!(
            at(&local, &refused),
            Step::Wait {
                credential: B,
                protocol: Protocol::Ssh,
                until: t0() + minutes(10),
            }
        );
    }

    /// A device given up on as silent is dialled again when a person presses.
    #[test]
    fn a_silent_device_is_tried_again_when_sent_on() {
        let day = chrono::TimeDelta::hours(25);
        let silent = newest_first(vec![
            attempt(NODE, A, AttemptOutcome::Unreachable, t0()),
            attempt(NODE, A, AttemptOutcome::Unreachable, t0() + day),
        ]);
        let now = t0() + day + minutes(1);
        assert_eq!(step(&[A], &fresh(t0()), &silent, &[], now), Step::Exhausted);
        let sent = Rotation {
            limit_lifted_at: Some(now),
            ..fresh(t0())
        };
        assert_eq!(
            step(&[A], &sent, &silent, &[], now),
            Step::Fetch(A, Protocol::Ssh)
        );
    }

    /// ADR-242 decision 12: a device given up on as silent is tried again once it is back, and is
    /// given up on again only when it has been silent for as long after that.
    #[test]
    fn a_silent_device_is_tried_again_when_it_comes_back() {
        let day = chrono::TimeDelta::hours(25);
        let refused = attempt(NODE, A, AttemptOutcome::AuthFailed, t0() - minutes(60));
        let silent = newest_first(vec![
            refused.clone(),
            attempt(NODE, B, AttemptOutcome::Unreachable, t0()),
            attempt(NODE, B, AttemptOutcome::Unreachable, t0() + day),
        ]);
        let now = t0() + day + minutes(5);
        let gone = fresh(t0() - minutes(60));
        assert_eq!(step(&[A, B], &gone, &silent, &[], now), Step::Exhausted);
        let back = Rotation {
            came_back_at: Some(now),
            ..gone
        };
        // At once, and not from the top: the login it refused stays refused.
        assert_eq!(
            step(&[A, B], &back, &silent, &[], now),
            Step::Fetch(B, Protocol::Ssh)
        );
        // A return before the newest silence is no reason to dial again.
        let mut after = silent.clone();
        after.insert(0, attempt(NODE, B, AttemptOutcome::Unreachable, now));
        assert!(matches!(
            step(&[A, B], &back, &after, &[], now + minutes(1)),
            Step::Wait { credential: B, .. }
        ));
        after.insert(0, attempt(NODE, B, AttemptOutcome::Unreachable, now + day));
        assert_eq!(
            step(&[A, B], &back, &after, &[], now + day),
            Step::Exhausted
        );
        // Every login refused is not silence: coming back starts nothing.
        let all = newest_first(vec![
            refused,
            attempt(NODE, B, AttemptOutcome::AuthFailed, t0()),
        ]);
        assert_eq!(step(&[A, B], &back, &all, &[], now), Step::Exhausted);
    }

    /// The power went as telnet's turn came, which reads as a closed port and ends the pass: telnet
    /// is tried once more when the device is back.
    #[test]
    fn a_pass_ended_by_a_closed_port_tries_it_again_when_the_device_comes_back() {
        let over = |p, outcome, m| Attempt {
            input: Some(p),
            ..attempt(NODE, A, outcome, t0() + minutes(m))
        };
        let tried = newest_first(vec![
            over(Protocol::Ssh, AttemptOutcome::AuthFailed, 0),
            over(Protocol::Telnet, AttemptOutcome::Unreachable, 10),
        ]);
        let at = |came_back: Option<i64>| {
            next_step(
                &NodeSearch {
                    candidates: &[A],
                    reach: both(BackupInput::SshThenTelnet),
                    rotation: &Rotation {
                        came_back_at: came_back.map(|m| t0() + minutes(m)),
                        ..fresh(t0())
                    },
                    attempts: &tried,
                },
                &[],
                &limits_of(ScanMode::Normal),
                &HashMap::new(),
                t0() + minutes(60),
            )
        };
        assert_eq!(at(None), Step::Exhausted);
        assert_eq!(at(Some(5)), Step::Exhausted, "back before that try");
        assert_eq!(at(Some(50)), Step::Fetch(A, Protocol::Telnet));

        // What the screens say follows what the search does.
        let refused = [failure(A, Protocol::Ssh, AttemptOutcome::AuthFailed)];
        let left = |came_back: Option<i64>| {
            let rot = Rotation {
                came_back_at: came_back.map(|m| t0() + minutes(m)),
                ..fresh(t0())
            };
            let reach = both(BackupInput::SshThenTelnet);
            progress(&rot, reach, &[A], &refused, tried.first()).0
        };
        assert_eq!(left(None), None);
        assert_eq!(left(Some(5)), None);
        assert_eq!(left(Some(50)), Some((A, Protocol::Telnet)));
    }

    /// Only a node still looking for its login is followed, and only a change is written.
    #[test]
    fn a_node_is_marked_gone_once_and_back_once() {
        let target = |n: u128, settled: bool, seen_down: bool| BackupTarget {
            node_id: Uuid::from_u128(n),
            address: std::net::IpAddr::from([192, 0, 2, 1]),
            platform: yagra_base::config_backup::Platform::default(),
            config: yagra_base::config_backup::NodeConfigBackup {
                enabled: true,
                login_order: None,
                input: BackupInput::Ssh,
                login_protocols: Vec::new(),
                model_override: None,
                scan_mode: ScanMode::Normal,
            },
            rotation: Rotation {
                credential_id: settled.then_some(A),
                login_confirmed: settled,
                seen_down,
                ..fresh(t0())
            },
            address_changed: false,
            auto_save: false,
            save_test: None,
            fetch_asked_at: None,
        };
        let targets = [
            target(1, false, false),
            target(2, false, true),
            target(3, true, false),
            target(4, true, true),
        ];
        let ids = |v: &[u128]| v.iter().map(|n| Uuid::from_u128(*n)).collect::<Vec<_>>();
        let changes = |state| presence_changes(&targets, &[A], |_| state);
        assert_eq!(
            changes(Some(NodeState::Unreachable)),
            (ids(&[1]), Vec::new())
        );
        assert_eq!(changes(Some(NodeState::Ok)), (Vec::new(), ids(&[2])));
        assert_eq!(
            changes(Some(NodeState::Unknown)),
            (Vec::new(), Vec::new()),
            "a state that says neither changes nothing"
        );
        assert_eq!(changes(None), (Vec::new(), Vec::new()));
    }

    #[test]
    fn a_window_or_an_outage_is_gone_and_an_unknown_state_is_neither() {
        for (state, want) in [
            (Some(NodeState::Ok), Some(true)),
            (Some(NodeState::Warning), Some(true)),
            (Some(NodeState::Critical), Some(true)),
            (Some(NodeState::Unreachable), Some(false)),
            (Some(NodeState::Maintenance), Some(false)),
            (Some(NodeState::Unknown), None),
            (None, None),
        ] {
            assert_eq!(present(state), want, "{state:?}");
        }
    }

    #[test]
    fn the_next_login_is_the_first_not_failed_and_none_once_one_works() {
        let rot = fresh(t0());
        let refused = |c| failure(c, Protocol::Ssh, AttemptOutcome::AuthFailed);
        let next = |rot: &Rotation, failed: &[LoginFailure]| {
            next_login(rot, both(BackupInput::Ssh), &[A, B], failed, None)
        };
        assert_eq!(next(&rot, &[]), Some((A, Protocol::Ssh)));
        assert_eq!(next(&rot, &[refused(A)]), Some((B, Protocol::Ssh)));
        assert_eq!(next(&rot, &[refused(A), refused(B)]), None);
        let works = Rotation {
            credential_id: Some(A),
            login_confirmed: true,
            ..fresh(t0())
        };
        assert_eq!(next(&works, &[]), None);
    }

    /// Wrong, wrong, right: ten minutes apart, then the third is fetched — and once it is
    /// remembered, it is the one tried.
    #[test]
    fn the_candidates_are_tried_in_turn_ten_minutes_apart() {
        let cands = [A, B, C];
        let start = t0();
        let rot = fresh(start);
        assert_eq!(
            step(&cands, &rot, &[], &[], start),
            Step::Fetch(A, Protocol::Ssh)
        );

        let one = vec![attempt(NODE, A, AttemptOutcome::AuthFailed, start)];
        assert_eq!(
            step(&cands, &rot, &one, &one, start + minutes(1)),
            Step::Wait {
                credential: B,
                protocol: Protocol::Ssh,
                until: start + minutes(10)
            }
        );
        let later = start + minutes(10);
        assert_eq!(
            step(&cands, &rot, &one, &one, later),
            Step::Fetch(B, Protocol::Ssh)
        );

        let two = newest_first(vec![
            one[0].clone(),
            attempt(NODE, B, AttemptOutcome::Other, later),
        ]);
        assert_eq!(
            step(&cands, &rot, &two, &two, later + minutes(10)),
            Step::Fetch(C, Protocol::Ssh)
        );

        let worked = Rotation {
            credential_id: Some(C),
            login_confirmed: true,
            ..rot
        };
        assert_eq!(
            step(&cands, &worked, &two, &two, later + minutes(30)),
            Step::Fetch(C, Protocol::Ssh)
        );
    }

    #[test]
    fn three_failures_in_an_hour_hold_the_device_until_the_first_leaves_the_window() {
        let cands = [A, B, C, Uuid::from_u128(0xd)];
        let start = t0();
        let fails = newest_first(vec![
            attempt(NODE, A, AttemptOutcome::AuthFailed, start),
            attempt(NODE, B, AttemptOutcome::AuthFailed, start + minutes(10)),
            attempt(NODE, C, AttemptOutcome::AuthFailed, start + minutes(20)),
        ]);
        let rot = fresh(start);
        let d = Uuid::from_u128(0xd);
        assert_eq!(
            step(&cands, &rot, &fails, &fails, start + minutes(30)),
            Step::Wait {
                credential: d,
                protocol: Protocol::Ssh,
                until: start + minutes(60)
            }
        );
        assert_eq!(
            step(&cands, &rot, &fails, &fails, start + minutes(61)),
            Step::Fetch(d, Protocol::Ssh)
        );
    }

    /// A shared login that failed five times elsewhere is waited for, not skipped.
    #[test]
    fn a_login_that_failed_across_the_fleet_is_waited_for_not_skipped() {
        let cands = [A, B];
        let start = t0();
        let fleet: Vec<Attempt> = (0..5)
            .map(|i| {
                attempt(
                    Uuid::from_u128(100 + i),
                    A,
                    AttemptOutcome::AuthFailed,
                    start + minutes(i64::try_from(i).expect("small")),
                )
            })
            .collect();
        let rot = fresh(start);
        assert_eq!(
            step(&cands, &rot, &[], &fleet, start + minutes(5)),
            Step::Wait {
                credential: A,
                protocol: Protocol::Ssh,
                until: start + minutes(60)
            }
        );
        assert_eq!(
            step(&cands, &rot, &[], &fleet, start + minutes(60)),
            Step::Fetch(A, Protocol::Ssh)
        );
    }

    #[test]
    fn a_device_that_did_not_answer_is_not_counted_and_keeps_its_login() {
        let cands = [A, B];
        let start = t0();
        // A cancelled fetch waits like a silent one, with the same login, and is no step towards
        // giving up (stage 5 decision 56).
        let cancelled = vec![attempt(NODE, A, AttemptOutcome::Cancelled, start)];
        let rot = Rotation {
            credential_id: Some(A),
            ..Default::default()
        };
        let lim = limits_of(ScanMode::Normal);
        assert_eq!(
            next_step(
                &NodeSearch {
                    candidates: &[A, B],
                    reach: both(BackupInput::Ssh),
                    rotation: &rot,
                    attempts: &cancelled,
                },
                &[],
                &lim,
                &HashMap::new(),
                start + minutes(1)
            ),
            Step::Wait {
                credential: A,
                protocol: Protocol::Ssh,
                until: start + lim.unreachable_retry
            }
        );
        let silent = vec![attempt(NODE, A, AttemptOutcome::Unreachable, start)];
        let rot = fresh(start);
        assert_eq!(
            step(&cands, &rot, &silent, &silent, start + minutes(5)),
            Step::Wait {
                credential: A,
                protocol: Protocol::Ssh,
                until: start + limits_of(ScanMode::Normal).unreachable_retry
            }
        );
        assert_eq!(
            step(
                &cands,
                &rot,
                &silent,
                &silent,
                start + limits_of(ScanMode::Normal).unreachable_retry
            ),
            Step::Fetch(A, Protocol::Ssh)
        );
    }

    #[test]
    fn a_pass_with_every_login_failed_is_over_until_it_restarts() {
        let cands = [A, B];
        let start = t0();
        let fails = newest_first(vec![
            attempt(NODE, A, AttemptOutcome::AuthFailed, start),
            attempt(NODE, B, AttemptOutcome::AuthFailed, start + minutes(10)),
        ]);
        let rot = fresh(start);
        assert_eq!(
            step(&cands, &rot, &fails, &fails, start + minutes(90)),
            Step::Exhausted
        );
        // Restarted: the pass begins after those failures, so A is due again.
        let restarted = fresh(start + minutes(91));
        assert_eq!(
            step(&cands, &restarted, &fails, &fails, start + minutes(91)),
            Step::Fetch(A, Protocol::Ssh)
        );
        assert_eq!(step(&[], &restarted, &[], &[], start), Step::NoCandidate);
    }

    /// A working login refused later (its password changed) starts a pass at that failure, so the
    /// next candidate is tried rather than the same one again.
    #[test]
    fn a_working_login_refused_later_moves_to_the_next_one() {
        let cands = [A, B];
        let start = t0();
        let refused = vec![attempt(NODE, A, AttemptOutcome::AuthFailed, start)];
        let rot = Rotation {
            credential_id: Some(A),
            login_confirmed: false,
            round_started_at: Some(start),
            ..Rotation::default()
        };
        assert_eq!(
            step(&cands, &rot, &refused, &refused, start + minutes(10)),
            Step::Fetch(B, Protocol::Ssh)
        );
    }

    /// An attempt over one protocol, for the automatic search's tests (ADR-242).
    fn over(cred: Uuid, protocol: Protocol, outcome: AttemptOutcome, at: DateTime<Utc>) -> Attempt {
        Attempt {
            input: Some(protocol),
            ..attempt(NODE, cred, outcome, at)
        }
    }

    /// [`next_step`] for a node on the automatic search, in Normal mode.
    fn auto(cands: &[Uuid], rot: &Rotation, node: &[Attempt], now: DateTime<Utc>) -> Step {
        next_step(
            &NodeSearch {
                candidates: cands,
                reach: both(BackupInput::SshThenTelnet),
                rotation: rot,
                attempts: node,
            },
            node,
            &limits_of(ScanMode::Normal),
            &HashMap::new(),
            now,
        )
    }

    /// A pass starts over SSH; SSH that does not connect is followed by the same login over telnet
    /// at once, since nothing was refused.
    #[test]
    fn the_search_starts_on_ssh_and_tries_telnet_when_ssh_does_not_connect() {
        use Protocol::{Ssh, Telnet};
        let start = t0();
        let rot = fresh(start);
        assert_eq!(auto(&[A, B], &rot, &[], start), Step::Fetch(A, Ssh));
        let closed = vec![over(A, Ssh, AttemptOutcome::Unreachable, start)];
        assert_eq!(
            auto(&[A, B], &rot, &closed, start + minutes(1)),
            Step::Fetch(A, Telnet)
        );
    }

    /// Telnet not connecting either means the device is silent: SSH again, after the wait a silent
    /// device gets, and the two runs of silence count towards giving up together.
    #[test]
    fn telnet_not_connecting_either_goes_back_to_ssh_after_the_silent_wait() {
        use Protocol::{Ssh, Telnet};
        let start = t0();
        let rot = fresh(start);
        let lim = limits_of(ScanMode::Normal);
        let both = newest_first(vec![
            over(A, Ssh, AttemptOutcome::Unreachable, start),
            over(A, Telnet, AttemptOutcome::Unreachable, start + minutes(1)),
        ]);
        assert_eq!(
            auto(&[A], &rot, &both, start + minutes(2)),
            Step::Wait {
                credential: A,
                protocol: Ssh,
                until: start + minutes(1) + lim.unreachable_retry
            }
        );
        assert_eq!(
            auto(&[A], &rot, &both, start + lim.give_up),
            Step::Exhausted,
            "silence over either protocol counts from the first"
        );
    }

    fn failure(cred: Uuid, protocol: Protocol, outcome: AttemptOutcome) -> LoginFailure {
        LoginFailure {
            credential_id: cred,
            outcome,
            input: Some(protocol),
        }
    }

    /// Once SSH has failed every login, the pass goes through them again over telnet, inside the
    /// same limits, and ends when telnet has failed them too (ADR-242 decision 9).
    #[test]
    fn telnet_goes_through_every_login_once_ssh_has_failed_them_all() {
        use Protocol::{Ssh, Telnet};
        let start = t0();
        let rot = fresh(start);
        let mut tried = vec![
            over(A, Ssh, AttemptOutcome::AuthFailed, start),
            // Failed another way: SSH did not let it in either.
            over(B, Ssh, AttemptOutcome::Other, start + minutes(10)),
        ];
        let at = |tried: &[Attempt], m: i64| {
            auto(
                &[A, B],
                &rot,
                &newest_first(tried.to_vec()),
                start + minutes(m),
            )
        };
        assert_eq!(
            at(&tried, 11),
            Step::Wait {
                credential: A,
                protocol: Telnet,
                until: start + minutes(20)
            },
            "the device's gap holds between the two"
        );
        assert_eq!(at(&tried, 20), Step::Fetch(A, Telnet));
        tried.push(over(A, Telnet, AttemptOutcome::Other, start + minutes(20)));
        assert_eq!(at(&tried, 90), Step::Fetch(B, Telnet));
        tried.push(over(B, Telnet, AttemptOutcome::Lost, start + minutes(90)));
        assert_eq!(at(&tried, 200), Step::Exhausted);
    }

    /// Telnet that does not connect after SSH refused every login is a closed port: the pass ends
    /// there. Telnet that answered before and then falls silent is waited for, over telnet.
    #[test]
    fn a_closed_telnet_ends_the_pass_and_a_silent_one_is_waited_for() {
        use Protocol::{Ssh, Telnet};
        let start = t0();
        let rot = fresh(start);
        let mut tried = vec![
            over(A, Ssh, AttemptOutcome::AuthFailed, start),
            over(B, Ssh, AttemptOutcome::AuthFailed, start + minutes(10)),
        ];
        let mut closed = tried.clone();
        closed.push(over(
            A,
            Telnet,
            AttemptOutcome::Unreachable,
            start + minutes(20),
        ));
        assert_eq!(
            auto(&[A, B], &rot, &newest_first(closed), start + minutes(21)),
            Step::Exhausted
        );
        tried.push(over(A, Telnet, AttemptOutcome::Other, start + minutes(20)));
        tried.push(over(
            B,
            Telnet,
            AttemptOutcome::Unreachable,
            start + minutes(30),
        ));
        assert_eq!(
            auto(&[A, B], &rot, &newest_first(tried), start + minutes(31)),
            Step::Wait {
                credential: B,
                protocol: Telnet,
                until: start + minutes(90)
            }
        );
    }

    /// "SSH only" ends when SSH has failed every login.
    #[test]
    fn ssh_only_ends_without_telnet_when_every_login_is_refused() {
        let start = t0();
        let refused = vec![over(A, Protocol::Ssh, AttemptOutcome::AuthFailed, start)];
        assert_eq!(
            step(&[A], &fresh(start), &refused, &refused, start + minutes(20)),
            Step::Exhausted
        );
    }

    /// The list counts from zero again on telnet, and says "refused by all" only at the end.
    #[test]
    fn the_tally_starts_again_on_telnet() {
        use Protocol::{Ssh, Telnet};
        let input = both(BackupInput::SshThenTelnet);
        let rot = fresh(t0());
        let read = |failures: &[LoginFailure], last: Option<&Attempt>| {
            let next = next_login(&rot, input, &[A, B], failures, last);
            let t = tally(input, &[A, B], failures, next);
            (next, t.failed, t.all_refused)
        };
        let mut failures = vec![
            failure(A, Ssh, AttemptOutcome::AuthFailed),
            failure(B, Ssh, AttemptOutcome::AuthFailed),
        ];
        assert_eq!(read(&failures, None), (Some((A, Telnet)), 0, false));
        let closed = over(A, Telnet, AttemptOutcome::Unreachable, t0());
        assert_eq!(read(&failures, Some(&closed)), (None, 2, true));
        failures.push(failure(A, Telnet, AttemptOutcome::Other));
        assert_eq!(read(&failures, None), (Some((B, Telnet)), 1, false));
        failures.push(failure(B, Telnet, AttemptOutcome::Other));
        assert_eq!(read(&failures, None), (None, 2, false));
    }

    /// A is kept off telnet and B off SSH; C goes over both.
    fn held() -> [LoginProtocol; 2] {
        [(A, Protocol::Ssh), (B, Protocol::Telnet)].map(|(credential_id, protocol)| LoginProtocol {
            credential_id,
            protocol,
        })
    }

    /// [`next_step`] with the logins of [`held`], in Normal mode.
    fn mixed(cands: &[Uuid], tried: &[Attempt], now: DateTime<Utc>) -> Step {
        next_step(
            &NodeSearch {
                candidates: cands,
                reach: Reach {
                    input: BackupInput::SshThenTelnet,
                    only: &held(),
                },
                rotation: &fresh(t0()),
                attempts: &newest_first(tried.to_vec()),
            },
            &[],
            &limits_of(ScanMode::Normal),
            &HashMap::new(),
            now,
        )
    }

    /// Whatever each try ends as, a login is never handed over a protocol it is kept off, and the
    /// search ends (ADR-242 decision 11).
    #[test]
    fn no_run_of_outcomes_sends_a_login_over_a_protocol_it_is_kept_off() {
        let ends = [
            AttemptOutcome::AuthFailed,
            AttemptOutcome::Other,
            AttemptOutcome::Unreachable,
            AttemptOutcome::Lost,
            AttemptOutcome::Cancelled,
        ];
        let reach = held();
        let reach = Reach {
            input: BackupInput::SshThenTelnet,
            only: &reach,
        };
        for cands in [vec![A, B, C], vec![B, A], vec![A], vec![B]] {
            // Every run of the first five outcomes, then the refusals that end a search.
            for run in 0..ends.len().pow(5) {
                let mut tried: Vec<Attempt> = Vec::new();
                let mut now = t0();
                let mut n = run;
                let mut over_yet = false;
                for i in 0..40 {
                    let (login, protocol) = match mixed(&cands, &tried, now) {
                        Step::Fetch(c, p) => (c, p),
                        Step::Wait {
                            credential,
                            protocol,
                            until,
                        } => {
                            now = until;
                            (credential, protocol)
                        }
                        Step::Exhausted => {
                            over_yet = true;
                            break;
                        }
                        Step::NoCandidate => panic!("there are candidates"),
                    };
                    assert!(cands.contains(&login));
                    assert!(reach.allows(login, protocol), "{login} over {protocol:?}");
                    let end = if i < 5 {
                        ends[n % ends.len()]
                    } else {
                        AttemptOutcome::AuthFailed
                    };
                    n /= ends.len();
                    tried.push(over(login, protocol, end, now));
                    now += minutes(1);
                }
                assert!(over_yet, "{cands:?} run {run} never ends");
            }
        }
    }

    /// SSH goes through the logins it may use, then telnet through its own.
    #[test]
    fn each_protocol_goes_through_its_own_logins() {
        use AttemptOutcome::{AuthFailed, Other};
        use Protocol::{Ssh, Telnet};
        let mut tried = Vec::new();
        let mut now = t0();
        for (login, protocol, end) in [
            (A, Ssh, AuthFailed),
            (C, Ssh, AuthFailed),
            (B, Telnet, Other),
            (C, Telnet, Other),
        ] {
            assert_eq!(mixed(&[A, B, C], &tried, now), Step::Fetch(login, protocol));
            tried.push(over(login, protocol, end, now));
            now += minutes(61);
        }
        assert_eq!(mixed(&[A, B, C], &tried, now), Step::Exhausted);
    }

    /// SSH that does not connect with a login kept off telnet goes to telnet with one that is not;
    /// once telnet has failed its logins, the one kept off it is tried over SSH once more, and SSH
    /// still not connecting ends the pass.
    #[test]
    fn a_login_kept_off_telnet_waits_for_ssh() {
        use AttemptOutcome::{Other, Unreachable};
        use Protocol::{Ssh, Telnet};
        let mut tried = vec![over(A, Ssh, Unreachable, t0())];
        assert_eq!(
            mixed(&[A, B], &tried, t0() + minutes(1)),
            Step::Fetch(B, Telnet)
        );
        tried.push(over(B, Telnet, Other, t0() + minutes(1)));
        assert_eq!(
            mixed(&[A, B], &tried, t0() + minutes(20)),
            Step::Fetch(A, Ssh)
        );
        tried.push(over(A, Ssh, Unreachable, t0() + minutes(20)));
        assert_eq!(mixed(&[A, B], &tried, t0() + minutes(21)), Step::Exhausted);
    }

    /// Telnet is tried with another login when SSH did not connect for one kept off telnet. When
    /// telnet does not connect either, the pass goes back to the login that was waiting, never to
    /// the other one, which SSH had already refused.
    #[test]
    fn a_refused_login_that_stood_in_over_telnet_is_not_sent_over_ssh_again() {
        use AttemptOutcome::{AuthFailed, Unreachable};
        use Protocol::{Ssh, Telnet};
        // C goes over both and A is kept off telnet.
        let mut tried = vec![
            over(C, Ssh, AuthFailed, t0()),
            over(A, Ssh, Unreachable, t0() + minutes(10)),
        ];
        assert_eq!(
            mixed(&[C, A], &tried, t0() + minutes(20)),
            Step::Fetch(C, Telnet)
        );
        tried.push(over(C, Telnet, Unreachable, t0() + minutes(20)));
        assert_eq!(
            mixed(&[C, A], &tried, t0() + minutes(90)),
            Step::Fetch(A, Ssh)
        );
    }

    /// A pass that ended on a closed port counts every login as failed, so the list does not call
    /// the device silent. A login that works, or a pass still going, is counted as it stands.
    #[test]
    fn a_pass_that_ends_on_a_closed_port_has_failed_every_login() {
        use Protocol::{Ssh, Telnet};
        let held = held();
        let reach = Reach {
            input: BackupInput::SshThenTelnet,
            only: &held,
        };
        let cands = [A, B];
        let closed = over(A, Ssh, AttemptOutcome::Unreachable, t0() + minutes(20));
        let failures = [failure(B, Telnet, AttemptOutcome::Other)];
        let (next, t) = progress(&fresh(t0()), reach, &cands, &failures, Some(&closed));
        assert_eq!((next, t.failed, t.total), (None, 2, 2));
        assert!(!t.all_refused);

        let answered = over(B, Telnet, AttemptOutcome::Other, t0() + minutes(1));
        let (next, t) = progress(&fresh(t0()), reach, &cands, &failures, Some(&answered));
        assert_eq!((next, t.failed, t.total), (Some((A, Ssh)), 0, 1));

        let works = Rotation {
            credential_id: Some(B),
            login_confirmed: true,
            ..fresh(t0())
        };
        let (next, t) = progress(&works, reach, &cands, &failures, Some(&closed));
        assert_eq!((next, t.failed, t.total), (None, 1, 2));
    }

    /// The list counts the logins of the protocol the search is on.
    #[test]
    fn the_tally_counts_the_logins_of_the_protocol_it_is_on() {
        use AttemptOutcome::AuthFailed;
        use Protocol::{Ssh, Telnet};
        let held = held();
        let reach = Reach {
            input: BackupInput::SshThenTelnet,
            only: &held,
        };
        let cands = [A, B, C];
        let read = |failures: &[LoginFailure]| {
            let next = next_login(&fresh(t0()), reach, &cands, failures, None);
            let t = tally(reach, &cands, failures, next);
            (next, t.failed, t.total)
        };
        let mut failures = vec![failure(A, Ssh, AuthFailed)];
        assert_eq!(read(&failures), (Some((C, Ssh)), 1, 2));
        failures.push(failure(C, Ssh, AuthFailed));
        assert_eq!(read(&failures), (Some((B, Telnet)), 0, 2));
        failures.push(failure(B, Telnet, AttemptOutcome::Other));
        assert_eq!(read(&failures), (Some((C, Telnet)), 1, 2));
        failures.push(failure(C, Telnet, AttemptOutcome::Other));
        assert_eq!(read(&failures), (None, 3, 3));
    }

    /// A login SSH refused moves on to the next login over SSH; telnet waits until SSH has been
    /// through them all.
    #[test]
    fn a_login_ssh_refused_moves_on_over_ssh() {
        use Protocol::Ssh;
        let start = t0();
        let rot = fresh(start);
        let refused = vec![over(A, Ssh, AttemptOutcome::AuthFailed, start)];
        assert_eq!(
            auto(&[A, B], &rot, &refused, start + minutes(10)),
            Step::Fetch(B, Ssh)
        );
    }

    /// Once telnet has reached the device, the rest of the pass stays on telnet rather than asking
    /// SSH again for every login.
    #[test]
    fn a_pass_that_reached_the_device_over_telnet_stays_on_telnet() {
        use Protocol::{Ssh, Telnet};
        let start = t0();
        let rot = fresh(start);
        let tried = newest_first(vec![
            over(A, Ssh, AttemptOutcome::Unreachable, start),
            over(A, Telnet, AttemptOutcome::Other, start + minutes(1)),
        ]);
        assert_eq!(
            auto(&[A, B], &rot, &tried, start + minutes(11)),
            Step::Fetch(B, Telnet)
        );
        assert_eq!(
            auto(
                &[A, B],
                &fresh(start + minutes(5)),
                &tried,
                start + minutes(11)
            ),
            Step::Fetch(A, Ssh),
            "a new pass starts on SSH again"
        );
    }

    /// A telnet fetch nobody heard back from is no evidence that telnet answers: the pass does not
    /// move to telnet on it.
    #[test]
    fn a_lost_telnet_fetch_does_not_keep_the_pass_on_telnet() {
        use Protocol::{Ssh, Telnet};
        let start = t0();
        let rot = fresh(start);
        let lost = newest_first(vec![
            over(A, Ssh, AttemptOutcome::Unreachable, start),
            over(A, Telnet, AttemptOutcome::Lost, start + minutes(1)),
        ]);
        assert_eq!(
            auto(&[A, B], &rot, &lost, start + minutes(11)),
            Step::Fetch(B, Ssh)
        );
    }

    /// A login that works is fetched over the protocol it worked over.
    #[test]
    fn a_working_login_is_fetched_over_the_protocol_it_worked_over() {
        use Protocol::Telnet;
        let rot = Rotation {
            credential_id: Some(B),
            login_confirmed: true,
            try_input: Some(Telnet),
            ..fresh(t0())
        };
        assert_eq!(auto(&[A, B], &rot, &[], t0()), Step::Fetch(B, Telnet));
    }

    /// "SSH only" never moves to telnet: SSH that does not connect is a silent device.
    #[test]
    fn ssh_only_never_tries_telnet() {
        use Protocol::Ssh;
        let start = t0();
        let rot = fresh(start);
        let closed = vec![over(A, Ssh, AttemptOutcome::Unreachable, start)];
        assert_eq!(
            step(&[A], &rot, &closed, &closed, start + minutes(1)),
            Step::Wait {
                credential: A,
                protocol: Ssh,
                until: start + limits_of(ScanMode::Normal).unreachable_retry
            }
        );
    }

    /// A person's press tries the login a limit is holding back, at once; with nothing left to try
    /// it tries nothing.
    #[test]
    fn fetch_now_forces_the_held_back_login() {
        let until = t0() + minutes(10);
        assert_eq!(
            login_to_force(Step::Fetch(A, Protocol::Ssh)),
            Some((A, Protocol::Ssh))
        );
        assert_eq!(
            login_to_force(Step::Wait {
                credential: B,
                protocol: Protocol::Ssh,
                until
            }),
            Some((B, Protocol::Ssh))
        );
        assert_eq!(login_to_force(Step::Exhausted), None);
        assert_eq!(login_to_force(Step::NoCandidate), None);
    }

    /// Rapid tries a minute after a failure where Normal waits ten and Slow an hour, and Slow's
    /// three failures hold a device for a day.
    #[test]
    fn the_three_modes_wait_their_own_gaps() {
        let cands = [A, B, C, Uuid::from_u128(0xd)];
        let start = t0();
        let one = vec![attempt(NODE, A, AttemptOutcome::AuthFailed, start)];
        let rot = fresh(start);
        let none = HashMap::new();
        let wait = |mode| match next_step(
            &NodeSearch {
                candidates: &cands,
                reach: both(BackupInput::Ssh),
                rotation: &rot,
                attempts: &one,
            },
            &one,
            &limits_of(mode),
            &none,
            start + minutes(1),
        ) {
            Step::Fetch(..) => start + minutes(1),
            Step::Wait { until, .. } => until,
            other => panic!("{other:?}"),
        };
        assert_eq!(wait(ScanMode::Rapid), start + minutes(1));
        assert_eq!(wait(ScanMode::Normal), start + minutes(10));
        assert_eq!(wait(ScanMode::Slow), start + minutes(60));

        let three = newest_first(vec![
            attempt(NODE, A, AttemptOutcome::AuthFailed, start),
            attempt(NODE, B, AttemptOutcome::AuthFailed, start + minutes(60)),
            attempt(NODE, C, AttemptOutcome::AuthFailed, start + minutes(120)),
        ]);
        let slow = next_step(
            &NodeSearch {
                candidates: &cands,
                reach: both(BackupInput::Ssh),
                rotation: &rot,
                attempts: &three,
            },
            &three,
            &limits_of(ScanMode::Slow),
            &none,
            start + minutes(180),
        );
        assert_eq!(
            slow,
            Step::Wait {
                credential: Uuid::from_u128(0xd),
                protocol: Protocol::Ssh,
                until: start + chrono::TimeDelta::hours(24)
            }
        );
        // A mode this core does not know is held to the most careful one.
        assert_eq!(limits_of(ScanMode::Unknown), limits_of(ScanMode::Slow));
    }

    /// A login shared by a rapid node and a slow one is held to the slow one's fleet-wide cap.
    #[test]
    fn a_shared_login_takes_the_strictest_cap() {
        let sets = [
            (vec![A, B], ScanMode::Rapid),
            (vec![A], ScanMode::Slow),
            (vec![C], ScanMode::Normal),
        ];
        let caps = login_caps(&sets, &HashSet::new());
        assert_eq!(caps[&A], limits_of(ScanMode::Slow).login_cap);
        assert_eq!(caps[&B], limits_of(ScanMode::Rapid).login_cap);
        assert_eq!(caps[&C], limits_of(ScanMode::Normal).login_cap);
    }

    /// A device that goes on not answering is given up on after the mode's time, as if every login
    /// had failed.
    #[test]
    fn a_device_silent_for_too_long_is_given_up_on() {
        let cands = [A, B];
        let start = t0();
        let silent = newest_first(vec![
            attempt(NODE, A, AttemptOutcome::Unreachable, start),
            attempt(NODE, A, AttemptOutcome::Unreachable, start + minutes(60)),
        ]);
        let rot = fresh(start);
        assert!(matches!(
            step(&cands, &rot, &silent, &silent, start + minutes(120)),
            Step::Fetch(A, Protocol::Ssh)
        ));
        assert_eq!(
            step(
                &cands,
                &rot,
                &silent,
                &silent,
                start + chrono::TimeDelta::hours(24)
            ),
            Step::Exhausted
        );
    }

    #[test]
    fn the_measured_error_types_are_classified() {
        assert_eq!(classify("node_success", ""), Some(AttemptOutcome::Success));
        assert_eq!(
            classify("node_fail", "Net::SSH::AuthenticationFailed"),
            Some(AttemptOutcome::AuthFailed)
        );
        assert_eq!(
            classify("node_fail", "Oxidized::PromptUndetect"),
            Some(AttemptOutcome::Other)
        );
        for silent in ["Net::SSH::ConnectionTimeout", "Errno::ECONNREFUSED"] {
            assert_eq!(
                classify("node_fail", silent),
                Some(AttemptOutcome::Unreachable)
            );
        }
        assert_eq!(
            classify("node_fail", "Timeout::Error"),
            Some(AttemptOutcome::Other)
        );
        assert_eq!(classify("post_store", ""), None);
    }

    /// A working login that was deleted (its id cleared) or is no longer a candidate does not keep
    /// the node out of the rotation, and the rotation then tries the next candidate.
    #[test]
    fn a_working_login_that_is_gone_does_not_settle_the_node() {
        let worked = Rotation {
            credential_id: Some(A),
            login_confirmed: true,
            round_started_at: Some(t0()),
            ..Rotation::default()
        };
        assert!(settled(&worked, &[A, B]));
        assert!(
            !settled(&worked, &[B]),
            "taken out of the order or re-sealed"
        );
        let deleted = Rotation {
            credential_id: None,
            ..worked.clone()
        };
        assert!(
            !settled(&deleted, &[A, B]),
            "deleted: the column is cleared"
        );
        assert!(!settled(&Rotation::default(), &[A]));
        assert_eq!(
            step(&[B], &worked, &[], &[], t0()),
            Step::Fetch(B, Protocol::Ssh)
        );
        assert_eq!(
            step(&[A, B], &deleted, &[], &[], t0()),
            Step::Fetch(A, Protocol::Ssh)
        );
    }

    #[test]
    fn a_fetch_is_outstanding_for_ten_minutes() {
        let now = t0();
        assert!(!in_flight(None, now));
        assert!(in_flight(Some(now - minutes(9)), now));
        assert!(!in_flight(Some(now - minutes(11)), now));
    }
}
