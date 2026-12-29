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

impl From<Finished> for Ready {
    fn from(f: Finished) -> Self {
        let contents = contents_of(&f.files);
        Self {
            archive: f.archive,
            logs_from: logs_from(&contents),
            contents,
            notices: f.notices,
            device: None,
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
    /// When core discards it.
    pub expires_at: Option<DateTime<Utc>>,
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
    task: Option<tokio::task::AbortHandle>,
}

impl Drop for Slot {
    /// Dropping the slot is the one way work stops, so replacing, discarding and expiring a file
    /// cannot leave a task running behind it.
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// The one place a support file lives.
#[derive(Clone, Default)]
pub struct SupportFiles {
    slot: Arc<Mutex<Option<Slot>>>,
}

/// Somebody else's file is being made.
#[derive(Debug, PartialEq, Eq)]
pub struct Busy;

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
                .is_some_and(|s| matches!(s.phase, Phase::Making(..)) && s.by != by)
            {
                return Err(Busy);
            }
            *slot = Some(Slot {
                id,
                kind,
                by: by.to_owned(),
                asked_on,
                phase: Phase::Making(SupportStep::Collecting, None),
                task: None,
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
            }
        }
        Some(v)
    }

    /// The finished archive and its name. `None` when there is none to download.
    #[must_use]
    pub fn archive(&self, id: Uuid) -> Option<(String, Arc<Ready>)> {
        let slot = self.slot();
        let s = slot.as_ref().filter(|s| s.id == id)?;
        match &s.phase {
            Phase::Ready { ready, .. } => Some((s.filename(), ready.clone())),
            Phase::Making(..) | Phase::Failed(_) => None,
        }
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

impl Slot {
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
fn receipt_of(id: Uuid) -> String {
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
        Ready {
            archive: b"gz".to_vec(),
            contents: Vec::new(),
            notices: Vec::new(),
            logs_from: None,
            device: None,
        }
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
        assert!(files.archive(v.id).is_none(), "nothing to download yet");
        let done = settled(&files, v.id).await;
        assert_eq!(done.state, SupportFileState::Ready);
        let name = done.filename.expect("it has a name");
        assert!(name.contains(&done.receipt), "{name}");
        assert_eq!(files.archive(v.id).unwrap().1.archive, b"gz");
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
