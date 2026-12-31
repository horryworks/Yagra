// SPDX-License-Identifier: AGPL-3.0-only
//! The one support file core is making or holding (ADR-297 decision 6).
//!
//! The Support screen makes a file, shows what is in it, and only then downloads it, so the
//! finished archive has to wait somewhere. It waits here: in this core's memory, one at a time, for
//! [`KEEP`]. Nothing is written to disk or to the database, so a core restart loses it and the
//! screen makes it again - the archive holds logs and the audit trail, and a second copy lying on a
//! volume is a thing to protect that nobody needs.

use crate::device_request::DeviceOutcome;
use crate::support_bundle::{Finished, ManifestFile, Notice};
use crate::support_github::{Account, Code, GithubFailure, Post, Posted};
use crate::support_send::{Outline, SealError, SupportSendFailure, SupportText, Token};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use uuid::Uuid;

/// How long a finished file is kept for download.
pub const KEEP: Duration = Duration::from_secs(30 * 60);

/// What a support file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportFileKind {
    /// Something in Yagra went wrong.
    Problem,
    /// A device should be monitored better.
    Device,
}

yagra_base::stored_enum::token_enum!(SupportFileKind, [
    Problem => "problem",
    Device => "device",
]);

impl SupportFileKind {
    /// The word in the file's name.
    fn file_word(self) -> &'static str {
        match self {
            Self::Problem => "report",
            Self::Device => "device",
        }
    }
}

/// What is being done right now, in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportStep {
    /// Reading the state of Yagra.
    Collecting,
    /// The poller is reading the device.
    ReadingDevice,
    /// Waiting for the remote pollers' logs.
    PollerLogs,
    /// Looking for secret values, then compressing.
    Checking,
}

/// Why no file was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportFailure {
    /// The node is not monitored over SNMP.
    NoSnmp,
    /// No running poller has the node.
    NoPoller,
    /// The node's poller is of a version that cannot read a device through.
    PollerTooOld,
    /// The node's poller did not answer, or stopped answering.
    PollerSilent,
    /// The device did not answer.
    NoAnswer,
    /// The device refused the credential.
    Rejected,
    /// A credential stored in Yagra could not be read, so the answers cannot be checked for it.
    CredentialsUnreadable,
    /// Core could not assemble the archive. Its log says why.
    Internal,
}

/// Which part of the file an entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportSection {
    /// What the person entered, and the summary that may be made public.
    Input,
    /// The one node the report is about.
    Node,
    /// What the device answers.
    Device,
    /// Alerts and the notifications sent for them.
    Alerts,
    /// Config backup.
    ConfigBackup,
    /// The monitoring configuration.
    Config,
    /// The state of Yagra itself.
    Yagra,
    /// The audit log.
    Audit,
    /// The logs of core and the pollers.
    Logs,
}

/// The section a path in the archive belongs to. Everything nobody sorted is Yagra's own state.
fn section_of(path: &str) -> SupportSection {
    match path.split('/').next().unwrap_or_default() {
        "report.json" | "request.json" | "public.json" => SupportSection::Input,
        "node" => SupportSection::Node,
        "device" => SupportSection::Device,
        "alerts" => SupportSection::Alerts,
        "config-backup" => SupportSection::ConfigBackup,
        "config" => SupportSection::Config,
        "audit" => SupportSection::Audit,
        "logs" => SupportSection::Logs,
        _ => SupportSection::Yagra,
    }
}

/// One file inside the archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportFileEntry {
    /// Its path in the archive.
    pub path: String,
    pub section: SupportSection,
    /// Its size before compression.
    pub bytes: u64,
}

/// A finished archive and what the screen says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub archive: Vec<u8>,
    pub contents: Vec<SupportFileEntry>,
    pub notices: Vec<Notice>,
    /// The first hour the carried core log covers. `None` when it carries none.
    pub logs_from: Option<DateTime<Utc>>,
    /// How reading the device went. `None` when the file is not about a device.
    pub device: Option<DeviceOutcome>,
    /// What the file is about, in the words it is sent with.
    pub outline: Outline,
}

/// The entries of a finished bundle, sorted by section.
fn contents_of(files: &[ManifestFile]) -> Vec<SupportFileEntry> {
    let mut out: Vec<SupportFileEntry> = files
        .iter()
        .map(|f| SupportFileEntry {
            path: f.path.clone(),
            section: section_of(&f.path),
            bytes: f.bytes as u64,
        })
        .collect();
    out.sort_by_key(|e| e.section);
    out
}

impl Ready {
    /// A finished archive and what it is about, checked with what the archive was checked with.
    #[must_use]
    pub fn new(f: Finished, outline: Outline) -> Self {
        let contents = contents_of(&f.files);
        Self {
            archive: f.archive,
            logs_from: logs_from(&contents),
            contents,
            notices: f.notices,
            device: None,
            outline: outline.without_secrets(f.scan.as_ref()),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(archive: Vec<u8>, outline: Outline) -> Self {
        Self {
            archive,
            contents: Vec::new(),
            notices: Vec::new(),
            logs_from: None,
            device: None,
            outline,
        }
    }
}

/// The hour of the oldest core log in the archive, read from its name
/// (`logs/yagra-core.2026-08-16-10.log`).
fn logs_from(contents: &[SupportFileEntry]) -> Option<DateTime<Utc>> {
    contents
        .iter()
        .filter_map(|e| {
            let stamp = e
                .path
                .strip_prefix("logs/yagra-core.")?
                .strip_suffix(".log")?;
            chrono::NaiveDateTime::parse_from_str(&format!("{stamp}-00"), "%Y-%m-%d-%H-%M").ok()
        })
        .min()
        .map(|t| t.and_utc())
}

/// A support file: being made, ready, or failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportFile {
    pub id: Uuid,
    /// The receipt number: also in the file's name and inside it, to talk about it by.
    pub receipt: String,
    pub kind: SupportFileKind,
    pub state: SupportFileState,
    /// What is being done. Present while `state` is `making`.
    pub step: Option<SupportStep>,
    /// How many values the device has given so far. Present while `step` is `reading_device`.
    pub rows_read: Option<u32>,
    /// Why there is no file. Present when `state` is `failed`.
    pub failure: Option<SupportFailure>,
    /// The name the download has. Present when `state` is `ready`, like everything below.
    pub filename: Option<String>,
    /// The size of the download, compressed.
    pub bytes: Option<u64>,
    /// What is in it. Empty until it is ready.
    pub contents: Vec<SupportFileEntry>,
    /// What had to be left out this time. Empty when everything was read.
    pub notices: Vec<Notice>,
    /// The first hour the carried core log covers. Absent when no core log is carried.
    pub logs_from: Option<DateTime<Utc>>,
    /// How reading the device went. Present when `state` is `ready` and `kind` is `device`.
    pub device: Option<DeviceOutcome>,
    /// What its sender may publish: the title and the body, to be changed or not, and the facts as they are. Present when `state` is `ready`.
    pub text: Option<SupportText>,
    /// Whether it has been downloaded. It cannot be sent before: whoever sends it looks at it first.
    pub downloaded: bool,
    /// How sending it to the developers goes. Absent until it is sent.
    pub send: Option<SupportSend>,
    /// The sender's permission to post on GitHub for them. Absent until it is asked for, and again
    /// once the issue is posted.
    pub github: Option<SupportGithub>,
    /// How posting the issue with the sender's own account goes. Present once `send` is `sent`,
    /// when they asked for it.
    pub issue: Option<SupportIssue>,
    /// When core discards it.
    pub expires_at: Option<DateTime<Utc>>,
}

/// How sending a file goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportSend {
    pub state: SupportSendState,
    /// Why it did not arrive. Present when `state` is `failed`; it can be sent again.
    pub failure: Option<SupportSendFailure>,
}

/// Whether the file has arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportSendState {
    Sending,
    Sent,
    Failed,
}

impl SupportSend {
    fn of(result: Option<Result<(), SupportSendFailure>>) -> Self {
        let (state, failure) = match result {
            None => (SupportSendState::Sending, None),
            Some(Ok(())) => (SupportSendState::Sent, None),
            Some(Err(why)) => (SupportSendState::Failed, Some(why)),
        };
        Self { state, failure }
    }
}

/// Permission to post on GitHub for the person at the screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportGithub {
    pub state: SupportGithubState,
    /// What to enter at `https://github.com/login/device`. Present while `state` is `waiting`.
    pub user_code: Option<String>,
    /// The account that agreed. Present when `state` is `allowed`.
    pub account: Option<String>,
    /// Why there is no permission. Present when `state` is `failed`.
    pub failure: Option<GithubFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportGithubState {
    Waiting,
    Allowed,
    Failed,
}

/// How posting an issue goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportIssue {
    pub state: SupportIssueState,
    /// Present when `state` is `posted`, like `url`.
    pub number: Option<u64>,
    pub url: Option<String>,
    /// Why it is not on GitHub. Present when `state` is `failed`; it can be tried again.
    pub failure: Option<GithubFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportIssueState {
    Posting,
    Posted,
    Failed,
}

impl SupportIssue {
    fn of(result: Option<Result<Posted, GithubFailure>>) -> Self {
        let (state, at, failure) = match result {
            None => (SupportIssueState::Posting, None, None),
            Some(Ok(at)) => (SupportIssueState::Posted, Some(at), None),
            Some(Err(why)) => (SupportIssueState::Failed, None, Some(why)),
        };
        let (number, url) = at.map(|a| (a.number, a.url)).unzip();
        Self {
            state,
            number,
            url,
            failure,
        }
    }
}

/// A task that stops when whatever holds it goes.
struct Task(tokio::task::AbortHandle);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The permission being asked for, or given. Only `by` can use it.
struct Permission {
    /// Tells one asking from the next.
    nth: Uuid,
    by: Uuid,
    now: Permitted,
    task: Option<Task>,
}

enum Permitted {
    Waiting(String),
    Allowed(Account),
    Failed(GithubFailure),
}

/// The issue to post with the sender's own account, once the file has arrived.
struct OwnIssue {
    by: Uuid,
    text: SupportText,
    tried: Option<DateTime<Utc>>,
    now: SupportIssue,
    task: Option<Task>,
}

/// Sending the file: the token stays the same when it is sent again, which is what makes that one
/// request.
struct Sending {
    token: Token,
    now: SupportSend,
    task: Option<tokio::task::AbortHandle>,
}

/// Whether the file can be downloaded yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportFileState {
    Making,
    Ready,
    Failed,
}

enum Phase {
    Making(SupportStep, Option<u32>),
    Ready {
        ready: Arc<Ready>,
        expires_at: DateTime<Utc>,
    },
    Failed(SupportFailure),
}

struct Slot {
    id: Uuid,
    kind: SupportFileKind,
    /// Who asked. Another person's unfinished file is not replaced.
    by: String,
    /// The day it was asked for, where the person who asked is.
    asked_on: NaiveDate,
    phase: Phase,
    /// The finished archive was handed out.
    downloaded: bool,
    task: Option<tokio::task::AbortHandle>,
    sending: Option<Sending>,
    permission: Option<Permission>,
    issue: Option<OwnIssue>,
}

impl Drop for Slot {
    /// Dropping the slot is the one way work stops, so replacing, discarding and expiring a file
    /// cannot leave a task running behind it.
    fn drop(&mut self) {
        let sending = self.sending.as_mut().and_then(|s| s.task.take());
        for task in [self.task.take(), sending].into_iter().flatten() {
            task.abort();
        }
    }
}

/// The one place a support file lives.
#[derive(Clone, Default)]
pub struct SupportFiles {
    slot: Arc<Mutex<Option<Slot>>>,
}

/// The file held cannot be replaced: somebody else's is being made, or one is on its way.
#[derive(Debug, PartialEq, Eq)]
pub struct Busy;

/// Why sending did not start.
#[derive(Debug, PartialEq, Eq)]
pub enum NoSend {
    /// There is no finished file with this id.
    Gone,
    /// Nobody has downloaded it, so nobody can have looked at it.
    NotDownloaded,
    /// It is being sent, or has been.
    Already,
    /// The system gave no random bytes.
    NoToken,
}

/// Why an issue is not being posted.
#[derive(Debug, PartialEq, Eq)]
pub enum NoPost {
    /// There is no file with this id that arrived and has an issue to post.
    Gone,
    /// It is being posted, or has been.
    Already,
    /// This person has given no permission on GitHub, or it is no longer good.
    NotAllowed,
}

/// The words somebody publishes with their own account.
pub struct Own {
    /// Who they are here.
    pub by: Uuid,
    pub text: SupportText,
}

impl From<SealError> for NoSend {
    fn from(_: SealError) -> Self {
        Self::NoToken
    }
}

impl SupportFiles {
    fn slot(&self) -> MutexGuard<'_, Option<Slot>> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start making a file with `work`, replacing the one held. `work` gets a [`Ticket`] to say
    /// where it is.
    pub fn start<F, Fut>(
        &self,
        kind: SupportFileKind,
        by: &str,
        asked_on: NaiveDate,
        work: F,
    ) -> Result<SupportFile, Busy>
    where
        F: FnOnce(Ticket) -> Fut,
        Fut: std::future::Future<Output = Result<Ready, SupportFailure>> + Send + 'static,
    {
        let id = Uuid::new_v4();
        {
            let mut slot = self.slot();
            if slot
                .as_ref()
                .is_some_and(|s| s.is_leaving() || s.by != by && s.is_at_work())
            {
                return Err(Busy);
            }
            *slot = Some(Slot {
                id,
                kind,
                by: by.to_owned(),
                asked_on,
                phase: Phase::Making(SupportStep::Collecting, None),
                downloaded: false,
                task: None,
                sending: None,
                permission: None,
                issue: None,
            });
        }
        let ticket = Ticket {
            files: self.clone(),
            id,
        };
        let done = Unfinished(ticket.clone());
        let work = work(ticket);
        let task = tokio::spawn(async move {
            let result = work.await;
            done.0.settle(result);
            tokio::time::sleep(KEEP).await;
            // A file on its way is not taken away from under it.
            while done.0.files.is_at_work(id) {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            done.0.files.discard(id);
        });
        if let Some(s) = self.slot().as_mut().filter(|s| s.id == id) {
            s.task = Some(task.abort_handle());
        }
        Ok(self
            .view(id)
            .unwrap_or_else(|| SupportFile::empty(id, kind)))
    }

    /// The file as the screen shows it, or `None` when it is gone.
    #[must_use]
    pub fn view(&self, id: Uuid) -> Option<SupportFile> {
        let slot = self.slot();
        let s = slot.as_ref().filter(|s| s.id == id)?;
        let mut v = SupportFile::empty(id, s.kind);
        match &s.phase {
            Phase::Making(step, rows) => (v.step, v.rows_read) = (Some(*step), *rows),
            Phase::Failed(why) => {
                (v.state, v.step, v.failure) = (SupportFileState::Failed, None, Some(*why));
            }
            Phase::Ready { ready, expires_at } => {
                (v.state, v.step) = (SupportFileState::Ready, None);
                v.filename = Some(s.filename());
                v.bytes = Some(ready.archive.len() as u64);
                v.contents.clone_from(&ready.contents);
                v.notices.clone_from(&ready.notices);
                v.logs_from = ready.logs_from;
                v.device.clone_from(&ready.device);
                v.expires_at = Some(*expires_at);
                v.text = Some(ready.outline.text.clone());
                v.downloaded = s.downloaded;
                v.send = s.sending.as_ref().map(|s| s.now);
                v.github = s.permission.as_ref().map(Permission::view);
                if s.has_arrived() {
                    v.issue = s.issue.as_ref().map(|i| i.now.clone());
                }
            }
        }
        Some(v)
    }

    fn is_at_work(&self, id: Uuid) -> bool {
        self.slot()
            .as_ref()
            .is_some_and(|s| s.id == id && s.is_at_work())
    }

    /// Wait with `work` for the person `by` to agree on GitHub to `code`. Asking again drops what
    /// was asked before. `None` when there is no finished file with this id.
    pub fn ask_permission<F, Fut>(
        &self,
        id: Uuid,
        by: Uuid,
        code: Code,
        work: F,
    ) -> Option<SupportFile>
    where
        F: FnOnce(Code) -> Fut,
        Fut: std::future::Future<Output = Result<Account, GithubFailure>> + Send + 'static,
    {
        let nth = Uuid::new_v4();
        {
            let mut slot = self.slot();
            let s = slot.as_mut().filter(|s| s.id == id && s.is_ready())?;
            s.permission = Some(Permission {
                nth,
                by,
                now: Permitted::Waiting(code.user_code.clone()),
                task: None,
            });
        }
        let (files, work) = (self.clone(), work(code));
        let task = tokio::spawn(async move {
            let result = work.await;
            files.permission(id, nth, |p| {
                p.now = match result {
                    Ok(account) => Permitted::Allowed(account),
                    Err(why) => Permitted::Failed(why),
                };
            });
        });
        let task = Task(task.abort_handle());
        self.permission(id, nth, |p| p.task = Some(task));
        self.view(id)
    }

    fn permission(&self, id: Uuid, nth: Uuid, f: impl FnOnce(&mut Permission)) {
        let mut slot = self.slot();
        let held = slot.as_mut().filter(|s| s.id == id);
        if let Some(p) = held.and_then(|s| s.permission.as_mut()) {
            if p.nth == nth {
                f(p);
            }
        }
    }

    /// Drop the permission, asked for or given. Whether there is a file with this id.
    pub fn drop_permission(&self, id: Uuid) -> bool {
        let mut slot = self.slot();
        let held = slot.as_mut().filter(|s| s.id == id);
        held.map(|s| s.permission = None).is_some()
    }

    /// Whether `by` may post on GitHub now.
    #[must_use]
    pub fn is_permitted(&self, id: Uuid, by: Uuid) -> bool {
        let slot = self.slot();
        let held = slot.as_ref().filter(|s| s.id == id);
        held.is_some_and(|s| s.account(by).is_some())
    }

    /// Post the issue the file was sent with, using `work`. `by` is the one who gave the
    /// permission. After a failure it can be posted again.
    ///
    /// # Errors
    /// Why it did not start.
    pub fn post<F, Fut>(&self, id: Uuid, by: Uuid, work: F) -> Result<SupportFile, NoPost>
    where
        F: FnOnce(Post) -> Fut,
        Fut: std::future::Future<Output = Result<Posted, GithubFailure>> + Send + 'static,
    {
        let post = {
            let mut slot = self.slot();
            let s = slot.as_mut().filter(|s| s.id == id).ok_or(NoPost::Gone)?;
            if !s.has_arrived() {
                return Err(NoPost::Gone);
            }
            let account = s.account(by);
            let kind = s.kind;
            let i = s.issue.as_mut().ok_or(NoPost::Gone)?;
            if i.task.is_some() && i.now.state != SupportIssueState::Failed
                || i.now.state == SupportIssueState::Posted
            {
                return Err(NoPost::Already);
            }
            let Some(account) = account.filter(|_| i.by == by) else {
                if i.by == by {
                    i.now = SupportIssue::of(Some(Err(GithubFailure::Expired)));
                }
                return Err(NoPost::NotAllowed);
            };
            i.now = SupportIssue::of(None);
            Post {
                kind,
                text: i.text.clone(),
                account,
                tried: i.tried.replace(i.tried.unwrap_or_else(Utc::now)),
            }
        };
        let done = Unposted(self.clone(), id);
        let work = work(post);
        let task = tokio::spawn(async move {
            let result = work.await;
            done.0.posted(id, result);
        });
        if let Some(i) = self.slot().as_mut().and_then(|s| s.issue.as_mut()) {
            i.task = Some(Task(task.abort_handle()));
        }
        self.view(id).ok_or(NoPost::Gone)
    }

    fn posted(&self, id: Uuid, result: Result<Posted, GithubFailure>) {
        let mut slot = self.slot();
        let Some(s) = slot.as_mut().filter(|s| s.id == id) else {
            return;
        };
        let Some(i) = &mut s.issue else { return };
        if i.now.state != SupportIssueState::Posting {
            return;
        }
        // Nothing left to do with the token, or nothing that can be done with it.
        if matches!(result, Ok(_) | Err(GithubFailure::Expired)) {
            s.permission = None;
        }
        i.now = SupportIssue::of(Some(result));
    }

    /// Send the finished file with `work`. After a failure it can be sent again, with the same
    /// token. What `own` holds is kept for [`Self::post`], which `arrived` may call.
    ///
    /// # Errors
    /// Why it did not start.
    pub fn send<F, Fut>(
        &self,
        id: Uuid,
        own: Option<Own>,
        work: F,
        arrived: impl FnOnce() + Send + 'static,
    ) -> Result<SupportFile, NoSend>
    where
        F: FnOnce(Outgoing) -> Fut,
        Fut: std::future::Future<Output = Result<(), SupportSendFailure>> + Send + 'static,
    {
        let outgoing = {
            let mut slot = self.slot();
            let s = slot.as_mut().filter(|s| s.id == id).ok_or(NoSend::Gone)?;
            let Phase::Ready { ready, .. } = &s.phase else {
                return Err(NoSend::Gone);
            };
            if !s.downloaded {
                return Err(NoSend::NotDownloaded);
            }
            let token = match &s.sending {
                Some(old) if old.now.state != SupportSendState::Failed => {
                    return Err(NoSend::Already)
                }
                Some(old) => old.token.clone(),
                None => Token::new()?,
            };
            let outgoing = Outgoing {
                filename: s.filename(),
                kind: s.kind,
                ready: ready.clone(),
                token: token.clone(),
            };
            s.issue = own.map(|o| OwnIssue {
                by: o.by,
                text: o.text,
                tried: None,
                now: SupportIssue::of(None),
                task: None,
            });
            s.sending = Some(Sending {
                token,
                now: SupportSend::of(None),
                task: None,
            });
            outgoing
        };
        let done = Unsent(self.clone(), id);
        let work = work(outgoing);
        let task = tokio::spawn(async move {
            let result = work.await;
            let ok = result.is_ok();
            done.0.sent(id, result);
            if ok {
                arrived();
            }
        });
        if let Some(s) = self.slot().as_mut().filter(|s| s.id == id) {
            if let Some(sending) = &mut s.sending {
                sending.task = Some(task.abort_handle());
            }
        }
        self.view(id).ok_or(NoSend::Gone)
    }

    fn sent(&self, id: Uuid, result: Result<(), SupportSendFailure>) {
        if let Some(s) = self.slot().as_mut().filter(|s| s.id == id) {
            if let Some(sending) = &mut s.sending {
                if sending.now.state == SupportSendState::Sending {
                    sending.now = SupportSend::of(Some(result));
                }
            }
        }
    }

    /// The finished archive and its name, to hand out: from then on it can be sent. `None` when
    /// there is none to download.
    #[must_use]
    pub fn download(&self, id: Uuid) -> Option<(String, Arc<Ready>)> {
        let mut slot = self.slot();
        let s = slot.as_mut().filter(|s| s.id == id)?;
        let ready = match &s.phase {
            Phase::Ready { ready, .. } => ready.clone(),
            Phase::Making(..) | Phase::Failed(_) => return None,
        };
        s.downloaded = true;
        Some((s.filename(), ready))
    }

    /// Stop making it, or throw it away. Whether there was one.
    pub fn discard(&self, id: Uuid) -> bool {
        // Taken out under the lock and dropped after it, so an abort never runs with it held.
        let taken = {
            let mut slot = self.slot();
            if slot.as_ref().is_some_and(|s| s.id == id) {
                slot.take()
            } else {
                None
            }
        };
        taken.is_some()
    }

    fn update(&self, id: Uuid, f: impl FnOnce(&mut Phase)) {
        if let Some(s) = self.slot().as_mut().filter(|s| s.id == id) {
            f(&mut s.phase);
        }
    }
}

/// A finished file, handed to what sends it.
pub struct Outgoing {
    pub filename: String,
    pub kind: SupportFileKind,
    pub ready: Arc<Ready>,
    pub token: Token,
}

/// Marks the posting failed when it ends without a result, which is a panic. The issue may be there,
/// which is what "unreachable" says.
struct Unposted(SupportFiles, Uuid);

impl Drop for Unposted {
    fn drop(&mut self) {
        self.0.posted(self.1, Err(GithubFailure::Unreachable));
    }
}

impl Permission {
    fn view(&self) -> SupportGithub {
        let (state, user_code, account, failure) = match &self.now {
            Permitted::Waiting(code) => {
                (SupportGithubState::Waiting, Some(code.clone()), None, None)
            }
            Permitted::Allowed(a) => (
                SupportGithubState::Allowed,
                None,
                Some(a.login.clone()),
                None,
            ),
            Permitted::Failed(why) => (SupportGithubState::Failed, None, None, Some(*why)),
        };
        SupportGithub {
            state,
            user_code,
            account,
            failure,
        }
    }
}

/// Marks the sending failed when it ends without a result, which is a panic.
struct Unsent(SupportFiles, Uuid);

impl Drop for Unsent {
    fn drop(&mut self) {
        self.0.sent(self.1, Err(SupportSendFailure::Internal));
    }
}

impl Slot {
    fn is_ready(&self) -> bool {
        matches!(self.phase, Phase::Ready { .. })
    }

    fn has_arrived(&self) -> bool {
        let sending = self.sending.as_ref();
        sending.is_some_and(|s| s.now.state == SupportSendState::Sent)
    }

    /// The GitHub account `by` gave permission for.
    fn account(&self, by: Uuid) -> Option<Account> {
        match &self.permission {
            Some(Permission {
                by: who,
                now: Permitted::Allowed(account),
                ..
            }) if *who == by => Some(account.clone()),
            _ => None,
        }
    }

    /// The file is being made or sent, or its issue posted.
    fn is_at_work(&self) -> bool {
        matches!(self.phase, Phase::Making(..)) || self.is_leaving()
    }

    /// The file is being sent, or its issue posted. Whoever asks, a new file would cut it short.
    fn is_leaving(&self) -> bool {
        self.sending
            .as_ref()
            .is_some_and(|s| s.now.state == SupportSendState::Sending)
            || self.has_arrived()
                && self
                    .issue
                    .as_ref()
                    .is_some_and(|i| i.now.state == SupportIssueState::Posting)
    }

    fn filename(&self) -> String {
        format!(
            "yagra-{}-{}-{}.tar.gz",
            self.kind.file_word(),
            self.asked_on.format("%Y%m%d"),
            receipt_of(self.id)
        )
    }
}

impl SupportFile {
    fn empty(id: Uuid, kind: SupportFileKind) -> Self {
        Self {
            id,
            receipt: receipt_of(id),
            kind,
            state: SupportFileState::Making,
            step: Some(SupportStep::Collecting),
            rows_read: None,
            failure: None,
            filename: None,
            bytes: None,
            contents: Vec::new(),
            notices: Vec::new(),
            logs_from: None,
            device: None,
            text: None,
            downloaded: false,
            send: None,
            github: None,
            issue: None,
            expires_at: None,
        }
    }
}

/// The handle the work reports through.
#[derive(Clone)]
pub struct Ticket {
    files: SupportFiles,
    id: Uuid,
}

impl Ticket {
    #[must_use]
    pub fn receipt(&self) -> String {
        receipt_of(self.id)
    }

    /// Say what is being done now.
    pub fn step(&self, step: SupportStep) {
        self.set(step, None);
    }

    /// Say how many values the device has given so far.
    pub fn rows_read(&self, rows: u32) {
        self.set(SupportStep::ReadingDevice, Some(rows));
    }

    fn set(&self, step: SupportStep, rows: Option<u32>) {
        self.files.update(self.id, |p| {
            if matches!(p, Phase::Making(..)) {
                *p = Phase::Making(step, rows);
            }
        });
    }

    fn settle(&self, result: Result<Ready, SupportFailure>) {
        self.files.update(self.id, |p| {
            *p = match result {
                Ok(ready) => Phase::Ready {
                    ready: Arc::new(ready),
                    expires_at: Utc::now()
                        + chrono::Duration::from_std(KEEP).unwrap_or(chrono::Duration::zero()),
                },
                Err(why) => Phase::Failed(why),
            };
        });
    }
}

/// Marks the file failed when the work ends without a result, which is a panic: the screen would
/// otherwise wait for it for ever.
struct Unfinished(Ticket);

impl Drop for Unfinished {
    fn drop(&mut self) {
        self.0.files.update(self.0.id, |p| {
            if matches!(p, Phase::Making(..)) {
                *p = Phase::Failed(SupportFailure::Internal);
            }
        });
    }
}

/// A receipt number a person can read out: eight characters of the id, in two groups, from an
/// alphabet without the letters that look like digits.
#[must_use]
pub fn receipt_of(id: Uuid) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut n = id.as_u128();
    let mut s = String::with_capacity(9);
    for i in 0..8 {
        if i == 4 {
            s.push('-');
        }
        s.push(char::from(ALPHABET[(n & 31) as usize]));
        n >>= 5;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> NaiveDate {
        Utc::now().date_naive()
    }

    fn ready() -> Ready {
        let text = SupportText {
            title: "t".into(),
            body: "b".into(),
            facts: Vec::new(),
        };
        let outline = Outline {
            text,
            private_facts: Vec::new(),
            group_key: None,
            language: None,
        };
        Ready::for_test(b"gz".to_vec(), outline)
    }

    #[test]
    fn token_and_serde_agree() {
        for k in SupportFileKind::ALL {
            assert_eq!(serde_json::to_value(k).unwrap(), k.as_str());
        }
    }

    /// One press is one sending; a failed one can be sent again and keeps its token, which is what
    /// keeps it one request.
    #[tokio::test]
    async fn a_file_is_sent_once_and_again_only_after_a_failure() {
        let files = SupportFiles::default();
        let v = files
            .start(SupportFileKind::Problem, "a", today(), |_| async {
                Ok(ready())
            })
            .unwrap();
        settled(&files, v.id).await;
        files.download(v.id).unwrap();
        let state = || files.view(v.id).unwrap().send;
        let until = |want: SupportSendState| {
            let state = &state;
            async move {
                for _ in 0..200 {
                    if state().map(|s| s.state) == Some(want) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                panic!("never {want:?}: {:?}", state());
            }
        };
        assert_eq!(state(), None);
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let tokens = Arc::new(Mutex::new(Vec::new()));
        let note = tokens.clone();
        files
            .send(
                v.id,
                None,
                |o| {
                    note.lock().unwrap().push(o.token.expose().to_owned());
                    async move {
                        wait.await.ok();
                        Err(SupportSendFailure::Full)
                    }
                },
                || panic!("it did not arrive"),
            )
            .unwrap();
        let again = files.send(v.id, None, |_| async { Ok(()) }, || ());
        assert_eq!(again, Err(NoSend::Already));
        // Somebody else does not get to replace a file on its way.
        let other = files.start(SupportFileKind::Problem, "b", today(), |_| async {
            Ok(ready())
        });
        assert_eq!(other, Err(Busy));
        // Nor does the person who sends it, from another tab.
        let same = files.start(SupportFileKind::Problem, "a", today(), |_| async {
            Ok(ready())
        });
        assert_eq!(same, Err(Busy));
        go.send(()).unwrap();
        until(SupportSendState::Failed).await;
        assert_eq!(state().unwrap().failure, Some(SupportSendFailure::Full));

        let note = tokens.clone();
        files
            .send(
                v.id,
                None,
                |o| {
                    note.lock().unwrap().push(o.token.expose().to_owned());
                    async { Ok(()) }
                },
                || (),
            )
            .unwrap();
        until(SupportSendState::Sent).await;
        let tokens = tokens.lock().unwrap();
        assert_eq!(tokens[0], tokens[1]);
        assert_eq!(
            files.send(v.id, None, |_| async { Ok(()) }, || ()),
            Err(NoSend::Already)
        );
        assert_eq!(
            files.send(Uuid::new_v4(), None, |_| async { Ok(()) }, || ()),
            Err(NoSend::Gone)
        );
    }

    #[tokio::test]
    async fn a_sending_that_panics_ends_as_a_failure() {
        let files = SupportFiles::default();
        let v = files
            .start(SupportFileKind::Problem, "a", today(), |_| async {
                Ok(ready())
            })
            .unwrap();
        settled(&files, v.id).await;
        files.download(v.id).unwrap();
        files
            .send(v.id, None, |_| async { panic!("broken") }, || ())
            .unwrap();
        for _ in 0..200 {
            if let Some(why) = files.view(v.id).unwrap().send.unwrap().failure {
                assert_eq!(why, SupportSendFailure::Internal);
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never settled");
    }

    fn code() -> Code {
        Code::for_test("WDJB-MJHT")
    }

    fn alice() -> Account {
        Account {
            login: "alice".into(),
            token: Token::stored("t".into()),
        }
    }

    async fn until(files: &SupportFiles, id: Uuid, done: impl Fn(&SupportFile) -> bool) {
        for _ in 0..200 {
            if done(&files.view(id).unwrap()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never: {:?}", files.view(id));
    }

    /// The issue waits for the file, only the person who agreed can post it, a lost answer is
    /// looked for the next time, and the token goes with the issue.
    #[tokio::test]
    async fn an_issue_is_posted_by_the_person_who_agreed_and_once() {
        let files = SupportFiles::default();
        let v = files
            .start(SupportFileKind::Problem, "a", today(), |_| async {
                Ok(ready())
            })
            .unwrap();
        settled(&files, v.id).await;
        files.download(v.id).unwrap();
        let (me, other) = (Uuid::new_v4(), Uuid::new_v4());
        let allow = || files.ask_permission(v.id, me, code(), |_| async { Ok(alice()) });
        assert!(files
            .ask_permission(Uuid::new_v4(), me, code(), |_| async { Ok(alice()) })
            .is_none());
        assert_eq!(
            allow().unwrap().github.unwrap().user_code.as_deref(),
            Some("WDJB-MJHT")
        );
        until(&files, v.id, |v| {
            v.github.as_ref().unwrap().account.as_deref() == Some("alice")
        })
        .await;
        assert!(files.is_permitted(v.id, me) && !files.is_permitted(v.id, other));

        let ok = || {
            Ok(Posted {
                number: 7,
                url: "u".into(),
            })
        };
        assert_eq!(
            files.post(v.id, me, |_| async move { ok() }),
            Err(NoPost::Gone)
        );
        let own = Own {
            by: me,
            text: ready().outline.text,
        };
        let (again, id) = (files.clone(), v.id);
        files
            .send(
                v.id,
                Some(own),
                |_| async { Ok(()) },
                move || {
                    let lost = |p: Post| async move {
                        assert!(p.tried.is_none());
                        Err(GithubFailure::Unreachable)
                    };
                    again.post(id, me, lost).unwrap();
                },
            )
            .unwrap();
        let state = |want| move |v: &SupportFile| v.issue.as_ref().map(|i| i.state) == Some(want);
        until(&files, v.id, state(SupportIssueState::Failed)).await;
        assert!(!files.is_at_work(v.id));

        assert_eq!(
            files.post(v.id, other, |_| async move { ok() }),
            Err(NoPost::NotAllowed)
        );
        let issue = files.view(v.id).unwrap().issue.unwrap();
        assert_eq!(issue.failure, Some(GithubFailure::Unreachable));
        let now = files
            .post(v.id, me, |p| async move {
                assert!(p.tried.is_some());
                ok()
            })
            .unwrap();
        assert_eq!(now.issue.unwrap().state, SupportIssueState::Posting);
        until(&files, v.id, state(SupportIssueState::Posted)).await;
        assert!(
            files.view(v.id).unwrap().github.is_none(),
            "the token is gone"
        );
        assert_eq!(
            files.post(v.id, me, |_| async move { ok() }),
            Err(NoPost::Already)
        );
    }

    /// Asked again, the answer to the first code no longer counts; and one that was dropped is gone.
    #[tokio::test]
    async fn only_the_last_code_counts() {
        let files = SupportFiles::default();
        let v = files
            .start(SupportFileKind::Problem, "a", today(), |_| async {
                Ok(ready())
            })
            .unwrap();
        settled(&files, v.id).await;
        let me = Uuid::new_v4();
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        files.ask_permission(v.id, me, code(), |_| async {
            wait.await.ok();
            Ok(alice())
        });
        files.ask_permission(v.id, me, code(), |_| async { Err(GithubFailure::Denied) });
        go.send(()).ok();
        let failed = |v: &SupportFile| v.github.as_ref().unwrap().failure.is_some();
        until(&files, v.id, failed).await;
        assert!(!files.is_permitted(v.id, me));
        assert!(files.drop_permission(v.id));
        assert!(files.view(v.id).unwrap().github.is_none());
    }

    async fn settled(files: &SupportFiles, id: Uuid) -> SupportFile {
        for _ in 0..200 {
            let v = files.view(id).expect("still held");
            if v.state != SupportFileState::Making {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never settled");
    }

    #[tokio::test]
    async fn a_finished_file_can_be_downloaded_and_then_discarded() {
        let files = SupportFiles::default();
        let v = files
            .start(SupportFileKind::Problem, "a", today(), |t| async move {
                t.step(SupportStep::Checking);
                Ok(ready())
            })
            .unwrap();
        assert_eq!(v.state, SupportFileState::Making);
        assert!(files.download(v.id).is_none(), "nothing to download yet");
        let done = settled(&files, v.id).await;
        assert_eq!(done.state, SupportFileState::Ready);
        let name = done.filename.expect("it has a name");
        assert!(name.contains(&done.receipt), "{name}");
        assert!(!done.downloaded);
        assert_eq!(
            files.send(v.id, None, |_| async { Ok(()) }, || ()),
            Err(NoSend::NotDownloaded)
        );
        assert_eq!(files.download(v.id).unwrap().1.archive, b"gz");
        assert!(files.view(v.id).unwrap().downloaded);
        assert!(files.discard(v.id));
        assert!(!files.discard(v.id), "it is gone");
        assert!(files.view(v.id).is_none());
    }

    /// One person's unfinished file is not taken away by another; their own is replaced, so a
    /// browser that was closed cannot lock them out.
    #[tokio::test]
    async fn an_unfinished_file_is_replaced_only_by_the_person_who_asked() {
        let files = SupportFiles::default();
        let wait = |_t: Ticket| std::future::pending::<Result<Ready, SupportFailure>>();
        let first = files
            .start(SupportFileKind::Problem, "a", today(), wait)
            .unwrap();
        assert_eq!(
            files.start(SupportFileKind::Problem, "b", today(), wait),
            Err(Busy)
        );
        let second = files
            .start(SupportFileKind::Problem, "a", today(), wait)
            .unwrap();
        assert!(files.view(first.id).is_none());
        assert!(files.view(second.id).is_some());
    }

    #[tokio::test]
    async fn work_that_panics_ends_as_a_failure() {
        let files = SupportFiles::default();
        let v = files
            .start(SupportFileKind::Problem, "a", today(), |_| async {
                panic!("broken")
            })
            .unwrap();
        let v = settled(&files, v.id).await;
        assert_eq!(v.failure, Some(SupportFailure::Internal));
    }

    /// Discarding stops the work: the value it holds is dropped.
    #[tokio::test]
    async fn discarding_stops_the_work() {
        let files = SupportFiles::default();
        let held = Arc::new(());
        let inside = held.clone();
        let v = files
            .start(SupportFileKind::Problem, "a", today(), |_| async move {
                let _inside = inside;
                std::future::pending().await
            })
            .unwrap();
        assert!(files.discard(v.id));
        for _ in 0..200 {
            if Arc::strong_count(&held) == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the work is still running");
    }

    #[test]
    fn a_receipt_number_is_short_and_has_no_lookalike_letters() {
        for _ in 0..200 {
            let r = receipt_of(Uuid::new_v4());
            assert_eq!(r.len(), 9);
            assert!(!r.contains(['I', 'L', 'O', 'U']), "{r}");
        }
    }

    #[test]
    fn the_oldest_core_log_says_how_far_back_the_logs_reach() {
        let entry = |path: &str| SupportFileEntry {
            path: path.to_owned(),
            section: SupportSection::Logs,
            bytes: 1,
        };
        let contents = [
            entry("logs/yagra-core.2026-08-16-11.log"),
            entry("logs/yagra-core.2026-08-16-10.log"),
            entry("logs/yagra-poller-edge-1.2026-08-16-08.log"),
        ];
        assert_eq!(
            logs_from(&contents).unwrap().to_rfc3339(),
            "2026-08-16T10:00:00+00:00"
        );
        assert_eq!(logs_from(&contents[2..]), None);
    }

    #[test]
    fn an_entry_goes_under_the_section_its_folder_names() {
        for (path, want) in [
            ("report.json", SupportSection::Input),
            ("public.json", SupportSection::Input),
            ("request.json", SupportSection::Input),
            ("node/identity.json", SupportSection::Node),
            ("device/walk.snmprec", SupportSection::Device),
            ("alerts/active.json", SupportSection::Alerts),
            ("config-backup/status.json", SupportSection::ConfigBackup),
            ("config/bundle.json", SupportSection::Config),
            ("audit/recent.json", SupportSection::Audit),
            ("logs/remote/a.log", SupportSection::Logs),
            ("health/hosts.json", SupportSection::Yagra),
            ("env.json", SupportSection::Yagra),
        ] {
            assert_eq!(section_of(path), want, "{path}");
        }
    }
}
