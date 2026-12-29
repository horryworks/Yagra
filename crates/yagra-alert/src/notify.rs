// SPDX-License-Identifier: AGPL-3.0-only
//! Notification dispatch: dedup + retry over pluggable channels.
//!
//! Yagra forwards a *clean* alert signal to external tools — escalation/on-call live there
//! (ADR-015). This module owns the quality gate around delivery: it **dedups** so a still-active
//! alert is not re-sent, and **retries with backoff** on transient channel failure. The actual
//! email/Webhook transport is a [`NotifyChannel`] implementation (an I/O adapter); the dispatcher
//! and its policy are pure and tested against a fake channel.

use crate::alert::{Alert, DedupKey};
use async_trait::async_trait;
use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;
use yagra_common::Severity;

/// A rendered notification ready to hand to a channel. Content is templated upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// Identity for dedup (same key = same alert).
    pub dedup_key: DedupKey,
    /// Severity headline.
    pub severity: Severity,
    /// Short human summary (subject line).
    pub summary: String,
    /// Rendered payload (JSON/text) for the channel.
    pub payload: String,
    /// The subject node's effective labels (ADR-135), for the channels that carry them in a field
    /// of their own: PagerDuty's `custom_details` and JSM's native `tags`.
    ///
    /// ⚠️ **Beside the payload rather than inside it.** The payload is whatever the operator's
    /// template produced — or the built-in alert JSON — and rewriting it here would mean editing
    /// text somebody else authored. These go into the *envelope* each vendor already provides.
    /// Empty for a poller-pool alert, and on a deployment with neither vendor configured.
    ///
    /// Already resolved when it gets here: the node's own labels plus everything its inventory
    /// folder chain supplies, minus what it excludes (ADR-135 inc. 2).
    pub tags: Vec<String>,
    /// Facts about the alert as `(key, value)` pairs, for the channel that has a field for them:
    /// JSM's `details` ("extra properties", ADR-194). Beside the payload for the reason `tags` is.
    /// Empty when nothing was resolved.
    pub details: Vec<(String, String)>,
    /// The subject node's page in Yagra's WebUI (ADR-260), for the channel that has a field for a
    /// link of its own: PagerDuty's `client_url`. Beside the payload for the reason `tags` is.
    /// `None` when no WebUI address is set, or when the subject is not a node.
    pub link: Option<String>,
}

impl Notification {
    /// Build a notification for an alert with a pre-rendered summary/payload and no tags.
    ///
    /// Tag-carrying callers use [`Self::with_tags`]; this stays the plain constructor so the
    /// dispatcher's own tests are not made to care about a field they do not exercise.
    #[must_use]
    pub fn for_alert(
        alert: &Alert,
        summary: impl Into<String>,
        payload: impl Into<String>,
    ) -> Self {
        Self {
            dedup_key: alert.dedup_key(),
            severity: alert.severity,
            summary: summary.into(),
            payload: payload.into(),
            tags: Vec::new(),
            details: Vec::new(),
            link: None,
        }
    }

    /// The same notification carrying the subject node's labels.
    #[must_use]
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    /// The same notification carrying the alert's facts as key/value pairs (ADR-194).
    #[must_use]
    pub fn with_details(mut self, details: Vec<(String, String)>) -> Self {
        self.details = details;
        self
    }

    /// The same notification carrying a link to its subject in Yagra's WebUI (ADR-260).
    #[must_use]
    pub fn with_link(mut self, link: Option<String>) -> Self {
        self.link = link;
        self
    }
}

/// A delivery channel (email, Webhook/PagerDuty/JSM, …). Implementations are I/O adapters.
#[async_trait]
pub trait NotifyChannel: Send + Sync {
    /// Attempt one delivery. Returning `Err` triggers the dispatcher's retry policy.
    async fn deliver(&self, notification: &Notification) -> Result<(), NotifyError>;

    /// Deliver a resolve for a previously-fired notification. Channels with no lifecycle
    /// concept (webhook, email) keep this default, which sends nothing and says so;
    /// incident-style channels (PagerDuty, JSM) override it to close the remote incident.
    ///
    /// "Nothing to send" is an answer rather than an `Ok(())`, because the dispatcher records
    /// what a channel did: a resolve read as delivered put a `Delivered · 0 ms` row on the
    /// delivery log for every recovery a webhook never heard about.
    async fn deliver_resolve(
        &self,
        _notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        Ok(ResolveSent::NothingToSend)
    }

    /// Add to an incident this channel already holds: more down nodes were rolled up into it
    /// (ADR-270 decision 3). The default sends nothing. Email keeps it, because a second mail per
    /// joining node is the flood the roll-up exists to prevent; PagerDuty keeps it, because its
    /// only way to add to an alert is another `trigger`, which re-opens an incident a person has
    /// already resolved and pages again. JSM and the webhook override it.
    async fn deliver_update(
        &self,
        _notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        Ok(ResolveSent::NothingToSend)
    }
}

/// What a channel did with a resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveSent {
    /// The channel told its far end the incident is over (PagerDuty, JSM).
    Sent,
    /// The channel has nothing to say when an incident ends (webhook, email): no request left.
    NothingToSend,
}

/// Lets a boxed/shared trait object be used directly as the `Dispatcher`'s channel — so a
/// router can keep a `Dispatcher<Arc<dyn NotifyChannel>>` per dynamically-configured channel.
/// Both methods must forward, or a concrete channel's resolve override would be shadowed
/// by the trait default.
#[async_trait]
impl NotifyChannel for std::sync::Arc<dyn NotifyChannel> {
    async fn deliver(&self, notification: &Notification) -> Result<(), NotifyError> {
        (**self).deliver(notification).await
    }

    async fn deliver_resolve(
        &self,
        notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        (**self).deliver_resolve(notification).await
    }

    async fn deliver_update(
        &self,
        notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        (**self).deliver_update(notification).await
    }
}

/// Which of a channel's three calls a delivery makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Fire,
    Resolve,
    Update,
}

/// Errors from a channel.
#[derive(Debug, Error)]
pub enum NotifyError {
    /// Transient or permanent delivery failure, with where it happened (ADR-195).
    #[error("delivery failed: {0}")]
    Delivery(DeliveryFailure),
}

impl NotifyError {
    /// The failure this error carries.
    #[must_use]
    pub fn failure(&self) -> &DeliveryFailure {
        match self {
            Self::Delivery(f) => f,
        }
    }

    /// The failure this error carries, by value.
    #[must_use]
    pub fn into_failure(self) -> DeliveryFailure {
        match self {
            Self::Delivery(f) => f,
        }
    }
}

impl From<DeliveryFailure> for NotifyError {
    fn from(f: DeliveryFailure) -> Self {
        Self::Delivery(f)
    }
}

/// Where a delivery failed (ADR-195 decision 1) - the question an operator asks first: is this
/// Yagra's problem, or the receiving service's?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureSide {
    /// Stopped before anything was sent: the target address was refused, or the request or the
    /// message could not be built.
    Yagra,
    /// Sent, but no answer came back: a timeout, a refused connection, DNS, TLS.
    Network,
    /// The receiving service answered and refused: an HTTP status outside 2xx, an SMTP reply code.
    Remote,
}

/// Whether sending the same notification again later could work (ADR-295 decision 1).
///
/// Said by whoever builds the failure, never worked out from the status afterwards: SMTP and HTTP
/// use the same numbers the other way round (an SMTP 4xx is temporary, an HTTP 4xx mostly is not).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// It would fail the same way: a wrong key or address, a message that cannot be built.
    Never,
    /// It may work once the remote, or the way to it, recovers. `after` is how long the remote
    /// asked to be left alone, when it said.
    Later { after: Option<Duration> },
}

/// One failed delivery attempt, as an operator may read it (ADR-195).
///
/// `message` and `response` must already be free of the channel's secrets: the channel builds
/// them, and the channel is the only party that knows which strings are secret.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct DeliveryFailure {
    /// Where it failed.
    pub side: FailureSide,
    /// The status the remote answered with (HTTP, or the SMTP reply code), when it answered.
    pub status: Option<u16>,
    /// What went wrong, in one line.
    pub message: String,
    /// The start of what the remote answered, when it sent a body.
    pub response: Option<String>,
    /// Whether sending it again later could work.
    pub retry: Retry,
}

impl DeliveryFailure {
    /// A failure before anything was sent.
    #[must_use]
    pub fn yagra(message: impl Into<String>) -> Self {
        Self {
            side: FailureSide::Yagra,
            status: None,
            message: message.into(),
            response: None,
            retry: Retry::Never,
        }
    }

    /// A failure on the way to the remote: nothing answered.
    #[must_use]
    pub fn network(message: impl Into<String>) -> Self {
        Self {
            side: FailureSide::Network,
            status: None,
            message: message.into(),
            response: None,
            retry: Retry::Later { after: None },
        }
    }

    /// The remote answered and refused, for good unless [`Self::retry_later`] says otherwise.
    #[must_use]
    pub fn remote(
        status: Option<u16>,
        message: impl Into<String>,
        response: Option<String>,
    ) -> Self {
        Self {
            side: FailureSide::Remote,
            status,
            message: message.into(),
            response,
            retry: Retry::Never,
        }
    }

    /// The same failure, marked as one that may pass; `after` is the wait the remote asked for.
    #[must_use]
    pub fn retry_later(mut self, after: Option<Duration>) -> Self {
        self.retry = Retry::Later { after };
        self
    }

    /// Whether sending it again later could work.
    #[must_use]
    pub fn may_pass(&self) -> bool {
        matches!(self.retry, Retry::Later { .. })
    }
}

/// The longest wait between two attempts of one dispatch that a remote's `Retry-After` can ask for.
/// The wait is spent holding the channel, so a longer one is left to the later retry (ADR-295).
const RETRY_AFTER_MAX: Duration = Duration::from_secs(10);

/// Retry behaviour for a flaky channel.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Total attempts before giving up (>= 1).
    pub max_attempts: u32,
    /// Base backoff; attempt `n` waits `base * 2^(n-1)`.
    pub base_backoff_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_backoff_ms: 500,
        }
    }
}

/// Outcome of dispatching one notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// Delivered (after up to `attempts` tries).
    Delivered { attempts: u32 },
    /// Suppressed as a duplicate of a still-active alert (channel not called).
    Suppressed,
    /// The channel has nothing to send for this event — a resolve on a channel with no incident
    /// to close (webhook, email). Nothing was delivered and nothing failed.
    Skipped,
    /// All retries exhausted without success.
    Failed { attempts: u32 },
}

/// One call to the channel inside a dispatch (ADR-195 decision 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    /// How long the channel took to answer, backoff excluded.
    pub duration: Duration,
    /// Why it failed, or `None` when it succeeded.
    pub failure: Option<DeliveryFailure>,
}

/// What one dispatch did: the outcome, and every call it made to reach it. Empty `attempts` means
/// no request left (a suppressed duplicate, or a resolve the channel had nothing to send for).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchReport {
    pub outcome: DispatchOutcome,
    pub attempts: Vec<Attempt>,
}

impl DispatchReport {
    /// The last failure, which is the one that decided a `Failed` outcome.
    #[must_use]
    pub fn last_failure(&self) -> Option<&DeliveryFailure> {
        self.attempts.iter().rev().find_map(|a| a.failure.as_ref())
    }

    /// Whether this dispatch failed in a way that sending again later may mend (ADR-295).
    #[must_use]
    pub fn worth_retrying(&self) -> bool {
        matches!(self.outcome, DispatchOutcome::Failed { .. })
            && self.last_failure().is_some_and(DeliveryFailure::may_pass)
    }
}

/// Which notification [`Dispatcher::redeliver`] sends again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redelivery {
    /// A fire that did not arrive.
    Fire,
    /// A resolve, or the close of a rolled-up alert, that did not arrive.
    Close,
}

/// What [`Dispatcher::redeliver`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Redelivered {
    /// It was sent once, with this result.
    Sent(DispatchReport),
    /// Something newer has been said about the alert since: nothing was sent and nothing is owed.
    Stale,
    /// Whether it is still owed could not be read. Nothing was sent; ask again later.
    Unknown,
}

/// Dedups and delivers notifications over a channel, applying the retry policy.
///
/// # This type owns its own serialization, and that is the point (ADR-104)
///
/// Every method takes `&self`: the dedup set is behind a `tokio::sync::Mutex` that is held
/// **across this channel's own delivery**, retries and backoff included. So one dispatcher
/// delivers one notification at a time, in the order callers arrived (tokio's mutex is fair) —
/// which is what makes "a fire is never overtaken by its own resolve" true, and what keeps
/// check-then-deliver-then-record atomic.
///
/// 🚨 **The scope of that lock is one channel and must stay one channel.** Until ADR-104 the
/// serialization came from a mutex over the whole routing snapshot in `yagra-core`, so a wedged
/// vendor endpoint held up every other channel, every other caller, and the 30-second config
/// refresh that applies a routing edit. Holding it here instead buys the same guarantee for a hundredth of
/// the blast radius. Do not "optimize" this into claim-then-deliver with a `std` mutex: releasing
/// the lock across the request is exactly what lets a resolve overtake the fire it resolves.
pub struct Dispatcher<C: NotifyChannel> {
    channel: C,
    policy: RetryPolicy,
    active: tokio::sync::Mutex<HashSet<DedupKey>>,
    /// The last thing this channel did was fail in a way that may pass. While it is set a dispatch
    /// makes one attempt instead of the policy's three: what fails is kept and sent again later
    /// (ADR-295), so the extra attempts would only hold up the one delivery worker.
    failing: AtomicBool,
}

impl<C: NotifyChannel> Dispatcher<C> {
    /// New dispatcher over a channel with a retry policy.
    pub fn new(channel: C, policy: RetryPolicy) -> Self {
        Self {
            channel,
            policy,
            active: tokio::sync::Mutex::new(HashSet::new()),
            failing: AtomicBool::new(false),
        }
    }

    /// Whether the last delivery failed in a way that may pass, with nothing delivered since.
    #[must_use]
    pub fn is_failing(&self) -> bool {
        self.failing.load(Ordering::Relaxed)
    }

    /// Send one notification that did not arrive earlier, once (ADR-295 decision 6).
    ///
    /// `still_owed` is asked **after** this channel's lock is taken, and that is what keeps a
    /// resolve from being overtaken by its own fire: whoever handles the resolve first withdraws
    /// the waiting fire and then asks for this same lock. Either the withdrawal is seen here and
    /// nothing goes out, or the fire is already on its way and the resolve queues behind it.
    ///
    /// One attempt, so the lock is held for one request and never for a wait.
    pub async fn redeliver<F, Fut>(
        &self,
        notification: Notification,
        kind: Redelivery,
        still_owed: F,
    ) -> Redelivered
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Option<bool>> + Send,
    {
        let mut active = self.active.lock().await;
        // Delivered a fire for this alert since: a waiting fire is a duplicate, and a waiting close
        // would end the incident that later fire opened.
        if active.contains(&notification.dedup_key) {
            return Redelivered::Stale;
        }
        match still_owed().await {
            Some(true) => {}
            Some(false) => return Redelivered::Stale,
            None => return Redelivered::Unknown,
        }
        let call = match kind {
            Redelivery::Fire => Call::Fire,
            Redelivery::Close => Call::Resolve,
        };
        let report = self.deliver_attempts(&notification, call, 1).await;
        if call == Call::Fire && matches!(report.outcome, DispatchOutcome::Delivered { .. }) {
            active.insert(notification.dedup_key.clone());
        }
        Redelivered::Sent(report)
    }

    /// Dispatch a notification: suppress duplicates of active alerts, else deliver with retry.
    pub async fn dispatch(&self, notification: Notification) -> DispatchReport {
        let mut active = self.active.lock().await;
        if active.contains(&notification.dedup_key) {
            return DispatchReport {
                outcome: DispatchOutcome::Suppressed,
                attempts: Vec::new(),
            };
        }
        let report = self.deliver_with_retry(&notification, Call::Fire).await;
        if matches!(report.outcome, DispatchOutcome::Delivered { .. }) {
            active.insert(notification.dedup_key.clone());
        }
        report
    }

    /// Add to the incident this channel opened for `notification`'s alert (ADR-270 decision 3).
    /// `None` when this channel was never delivered that fire, or was told it closed: there is no
    /// incident here to add to, and no row to record. ⚠️ After a restart that is every channel —
    /// the set is memory only, as [`Self::is_active`] says.
    pub async fn dispatch_update(&self, notification: Notification) -> Option<DispatchReport> {
        let active = self.active.lock().await;
        if !active.contains(&notification.dedup_key) {
            return None;
        }
        // Held across the call like every other delivery, so an update cannot overtake the close
        // of the incident it adds to.
        let report = self.deliver_with_retry(&notification, Call::Update).await;
        drop(active);
        Some(report)
    }

    /// Clear the dedup state and deliver the resolve with the retry policy. The resolve is
    /// delivered even when the key wasn't locally active — core may have restarted since the
    /// fire, and PagerDuty/JSM resolves are idempotent — so a remote incident is never left
    /// dangling open.
    pub async fn dispatch_resolve(&self, notification: Notification) -> DispatchReport {
        let mut active = self.active.lock().await;
        active.remove(&notification.dedup_key);
        self.deliver_with_retry(&notification, Call::Resolve).await
    }

    /// Whether this channel was delivered the fire for `dedup_key` and has not been told it closed.
    ///
    /// What a close asks so that it reaches a channel the fire went to even when the rule that
    /// sent it no longer matches - the node lost the tag the rule names, say (ADR-259 decision 5).
    /// ⚠️ Memory only: after a restart this answers `false` for every key.
    pub async fn is_active(&self, dedup_key: &DedupKey) -> bool {
        self.active.lock().await.contains(dedup_key)
    }

    /// Mark an alert resolved so the next occurrence notifies again.
    ///
    /// Async since ADR-104 only because the set moved behind the delivery lock; it takes no I/O
    /// and waits only for whatever delivery this channel is already doing.
    pub async fn mark_resolved(&self, dedup_key: &DedupKey) {
        self.active.lock().await.remove(dedup_key);
    }

    /// Deliver with the retry policy, keeping every attempt's result (ADR-195 decision 3). The
    /// failure used to be matched as `Err(_)` and dropped here, which is why nothing downstream
    /// could say why a page did not arrive.
    async fn deliver_with_retry(&self, notification: &Notification, call: Call) -> DispatchReport {
        let max = if self.is_failing() {
            1
        } else {
            self.policy.max_attempts.max(1)
        };
        self.deliver_attempts(notification, call, max).await
    }

    /// Up to `max` attempts, and whether the channel is failing after them.
    async fn deliver_attempts(
        &self,
        notification: &Notification,
        call: Call,
        max: u32,
    ) -> DispatchReport {
        let mut attempts = Vec::new();
        for attempt in 1..=max {
            let started = std::time::Instant::now();
            let answer = match call {
                Call::Fire => self.channel.deliver(notification).await.map(|()| None),
                Call::Resolve => self.channel.deliver_resolve(notification).await.map(Some),
                Call::Update => self.channel.deliver_update(notification).await.map(Some),
            };
            let result = match answer {
                // Asked once: a channel with nothing to send has nothing to retry either.
                Ok(Some(ResolveSent::NothingToSend)) => {
                    return DispatchReport {
                        outcome: DispatchOutcome::Skipped,
                        attempts: Vec::new(),
                    };
                }
                Ok(None | Some(ResolveSent::Sent)) => Ok(()),
                Err(e) => Err(e),
            };
            let duration = started.elapsed();
            match result {
                Ok(()) => {
                    self.failing.store(false, Ordering::Relaxed);
                    attempts.push(Attempt {
                        duration,
                        failure: None,
                    });
                    return DispatchReport {
                        outcome: DispatchOutcome::Delivered { attempts: attempt },
                        attempts,
                    };
                }
                Err(e) => {
                    let failure = e.into_failure();
                    let asked = match failure.retry {
                        Retry::Later { after } => after.unwrap_or_default().min(RETRY_AFTER_MAX),
                        Retry::Never => Duration::ZERO,
                    };
                    // A refusal for good came from a remote that is up, so it does not count.
                    self.failing.store(failure.may_pass(), Ordering::Relaxed);
                    attempts.push(Attempt {
                        duration,
                        failure: Some(failure),
                    });
                    if attempt < max {
                        let backoff = self.policy.base_backoff_ms * (1u64 << (attempt - 1));
                        tokio::time::sleep(Duration::from_millis(backoff).max(asked)).await;
                    }
                }
            }
        }
        DispatchReport {
            outcome: DispatchOutcome::Failed { attempts: max },
            attempts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;
    use yagra_common::{CheckId, NodeId, NodeState};

    /// A channel that fails its first `fail_first` calls, then succeeds. Counts calls.
    struct FlakyChannel {
        fail_first: u32,
        calls: Arc<AtomicU32>,
    }

    #[async_trait]
    impl NotifyChannel for FlakyChannel {
        async fn deliver(&self, _n: &Notification) -> Result<(), NotifyError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= self.fail_first {
                Err(DeliveryFailure::network("transient").into())
            } else {
                Ok(())
            }
        }
    }

    fn notification() -> Notification {
        let alert = Alert {
            subject: crate::alert::Subject::Node(NodeId::new()),
            check: CheckId::new(),
            severity: Severity::Critical,
            state: NodeState::Critical,
            at_unix_ms: 0,
            root_cause: None,
            flapping: false,
            metric: "__liveness__".to_string(),
            breach: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        };
        Notification::for_alert(&alert, "node down", "{}")
    }

    fn no_backoff() -> RetryPolicy {
        RetryPolicy {
            max_attempts: 3,
            base_backoff_ms: 0,
        }
    }

    /// A channel that answers updates, counting each kind of call.
    #[derive(Default)]
    struct Updating {
        fires: Arc<AtomicU32>,
        updates: Arc<AtomicU32>,
    }

    #[async_trait]
    impl NotifyChannel for Updating {
        async fn deliver(&self, _n: &Notification) -> Result<(), NotifyError> {
            self.fires.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn deliver_update(&self, _n: &Notification) -> Result<ResolveSent, NotifyError> {
            self.updates.fetch_add(1, Ordering::SeqCst);
            Ok(ResolveSent::Sent)
        }
    }

    /// ADR-270: an update adds to an incident this channel opened, so it goes nowhere before the
    /// fire and nowhere after the close - and the fire's own dedup does not swallow it.
    #[tokio::test]
    async fn an_update_reaches_only_a_channel_holding_the_incident() {
        let ch = Updating::default();
        let (fires, updates) = (ch.fires.clone(), ch.updates.clone());
        let d = Dispatcher::new(ch, no_backoff());
        let n = notification();
        assert!(d.dispatch_update(n.clone()).await.is_none(), "no fire yet");
        d.dispatch(n.clone()).await;
        let report = d
            .dispatch_update(n.clone())
            .await
            .expect("the incident is open");
        assert_eq!(report.outcome, DispatchOutcome::Delivered { attempts: 1 });
        assert!(
            d.dispatch_update(n.clone()).await.is_some(),
            "a second one too"
        );
        assert_eq!(updates.load(Ordering::SeqCst), 2);
        assert_eq!(
            fires.load(Ordering::SeqCst),
            1,
            "an update is not a second fire"
        );
        d.mark_resolved(&n.dedup_key).await;
        assert!(d.dispatch_update(n).await.is_none(), "closed");
    }

    /// A channel that has nothing to send for an update (email) is skipped, not counted delivered.
    #[tokio::test]
    async fn an_update_to_a_channel_with_nothing_to_send_is_skipped() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 0,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        let n = notification();
        d.dispatch(n.clone()).await;
        let report = d.dispatch_update(n).await.expect("the incident is open");
        assert_eq!(report.outcome, DispatchOutcome::Skipped);
        assert!(report.attempts.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "only the fire was sent");
    }

    #[tokio::test]
    async fn delivers_on_first_try() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 0,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        assert_eq!(
            d.dispatch(notification()).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retries_then_succeeds() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 2,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        assert_eq!(
            d.dispatch(notification()).await.outcome,
            DispatchOutcome::Delivered { attempts: 3 }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn gives_up_after_max_attempts() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 99,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        assert_eq!(
            d.dispatch(notification()).await.outcome,
            DispatchOutcome::Failed { attempts: 3 }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// ADR-195 decision 3: the reason each attempt failed reaches the caller, rather than being
    /// matched as `Err(_)` and dropped - which is what left an operator unable to tell whose
    /// problem a missing page was.
    #[tokio::test]
    async fn every_attempt_keeps_why_it_failed() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 2,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        let report = d.dispatch(notification()).await;
        assert_eq!(report.outcome, DispatchOutcome::Delivered { attempts: 3 });
        assert_eq!(report.attempts.len(), 3);
        let sides: Vec<_> = report
            .attempts
            .iter()
            .map(|a| a.failure.as_ref().map(|f| f.side))
            .collect();
        assert_eq!(
            sides,
            vec![Some(FailureSide::Network), Some(FailureSide::Network), None]
        );
        assert_eq!(report.last_failure().unwrap().message, "transient");

        // A suppressed duplicate never called the channel, so it has no attempts to show.
        let again = d.dispatch(notification()).await;
        assert_eq!(again.outcome, DispatchOutcome::Delivered { attempts: 1 });
        let n = notification();
        d.dispatch(n.clone()).await;
        let dup = d.dispatch(n).await;
        assert_eq!(dup.outcome, DispatchOutcome::Suppressed);
        assert!(dup.attempts.is_empty());
    }

    /// A lifecycle-aware channel counting trigger and resolve deliveries separately.
    /// Resolve fails its first `resolve_fail_first` calls to exercise the retry path.
    struct LifecycleChannel {
        triggers: Arc<AtomicU32>,
        resolves: Arc<AtomicU32>,
        resolve_fail_first: u32,
    }

    #[async_trait]
    impl NotifyChannel for LifecycleChannel {
        async fn deliver(&self, _n: &Notification) -> Result<(), NotifyError> {
            self.triggers.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn deliver_resolve(&self, _n: &Notification) -> Result<ResolveSent, NotifyError> {
            let n = self.resolves.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= self.resolve_fail_first {
                Err(DeliveryFailure::network("transient").into())
            } else {
                Ok(ResolveSent::Sent)
            }
        }
    }

    #[tokio::test]
    async fn a_resolve_on_a_deliver_only_channel_is_skipped_not_delivered() {
        // FlakyChannel doesn't override deliver_resolve — the default sends nothing, must not
        // touch the channel's deliver path, and must not be reported as a delivery.
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 99, // deliver would fail; resolve must not call it
                calls: calls.clone(),
            },
            no_backoff(),
        );
        let report = d.dispatch_resolve(notification()).await;
        assert_eq!(report.outcome, DispatchOutcome::Skipped);
        assert!(
            report.attempts.is_empty(),
            "no request left, so no attempt to show"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn resolve_clears_dedup_and_delivers() {
        let triggers = Arc::new(AtomicU32::new(0));
        let resolves = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            LifecycleChannel {
                triggers: triggers.clone(),
                resolves: resolves.clone(),
                resolve_fail_first: 0,
            },
            no_backoff(),
        );
        let n = notification();
        assert_eq!(
            d.dispatch(n.clone()).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        assert_eq!(
            d.dispatch_resolve(n.clone()).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
        // Dedup cleared by the resolve: the next fire pages again.
        assert_eq!(
            d.dispatch(n).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        assert_eq!(triggers.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn resolve_delivers_even_when_not_active() {
        // Core may have restarted since the fire — the resolve still goes out (idempotent
        // on the PagerDuty/JSM side) so remote incidents are never left open.
        let resolves = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            LifecycleChannel {
                triggers: Arc::new(AtomicU32::new(0)),
                resolves: resolves.clone(),
                resolve_fail_first: 0,
            },
            no_backoff(),
        );
        assert_eq!(
            d.dispatch_resolve(notification()).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn resolve_retries_per_policy() {
        let resolves = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            LifecycleChannel {
                triggers: Arc::new(AtomicU32::new(0)),
                resolves: resolves.clone(),
                resolve_fail_first: 2,
            },
            no_backoff(),
        );
        assert_eq!(
            d.dispatch_resolve(notification()).await.outcome,
            DispatchOutcome::Delivered { attempts: 3 }
        );
        assert_eq!(resolves.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn duplicate_active_alert_is_suppressed() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 0,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        let n = notification();
        assert_eq!(
            d.dispatch(n.clone()).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        // Same dedup key again → suppressed, channel not called.
        assert_eq!(
            d.dispatch(n.clone()).await.outcome,
            DispatchOutcome::Suppressed
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // After resolve, it notifies again.
        d.mark_resolved(&n.dedup_key).await;
        assert_eq!(
            d.dispatch(n).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// ADR-295 decision 7: a channel that is failing gets one attempt per new notification, and
    /// the full budget again once something has got through.
    #[tokio::test]
    async fn a_failing_channel_is_tried_once_until_it_delivers() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 4,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        assert!(!d.is_failing());
        let first = d.dispatch(notification()).await;
        assert_eq!(first.outcome, DispatchOutcome::Failed { attempts: 3 });
        assert!(first.worth_retrying());
        assert!(d.is_failing());
        assert_eq!(
            d.dispatch(notification()).await.outcome,
            DispatchOutcome::Failed { attempts: 1 }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert_eq!(
            d.dispatch(notification()).await.outcome,
            DispatchOutcome::Delivered { attempts: 1 }
        );
        assert!(!d.is_failing());
    }

    /// A fire sent again is sent once, joins the dedup set, and is stale from then on; a close is
    /// stale while a later fire's incident is open.
    #[tokio::test]
    async fn a_redelivered_fire_is_deduplicated_like_any_other() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 1,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        let n = notification();
        let again = || async { Some(true) };
        let Redelivered::Sent(report) = d.redeliver(n.clone(), Redelivery::Fire, again).await
        else {
            panic!("owed, so it is sent");
        };
        assert_eq!(report.outcome, DispatchOutcome::Failed { attempts: 1 });
        let Redelivered::Sent(report) = d.redeliver(n.clone(), Redelivery::Fire, again).await
        else {
            panic!("still owed");
        };
        assert_eq!(report.outcome, DispatchOutcome::Delivered { attempts: 1 });
        for kind in [Redelivery::Fire, Redelivery::Close] {
            assert_eq!(
                d.redeliver(n.clone(), kind, again).await,
                Redelivered::Stale
            );
        }
        assert_eq!(
            d.dispatch(n).await.outcome,
            DispatchOutcome::Suppressed,
            "the alert is known to have been delivered"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// Withdrawn, or not known to be owed: the channel is not called.
    #[tokio::test]
    async fn nothing_is_sent_again_unless_it_is_known_to_be_owed() {
        let calls = Arc::new(AtomicU32::new(0));
        let d = Dispatcher::new(
            FlakyChannel {
                fail_first: 0,
                calls: calls.clone(),
            },
            no_backoff(),
        );
        let n = notification();
        assert_eq!(
            d.redeliver(n.clone(), Redelivery::Fire, || async { Some(false) })
                .await,
            Redelivered::Stale
        );
        assert_eq!(
            d.redeliver(n, Redelivery::Fire, || async { None }).await,
            Redelivered::Unknown
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    /// A remote's `Retry-After` is waited between attempts, capped, and never after the last one.
    #[tokio::test(start_paused = true)]
    async fn a_retry_after_is_waited_between_attempts_only() {
        struct Limited;
        #[async_trait]
        impl NotifyChannel for Limited {
            async fn deliver(&self, _n: &Notification) -> Result<(), NotifyError> {
                Err(
                    DeliveryFailure::remote(Some(429), "rate limited (429)", None)
                        .retry_later(Some(Duration::from_secs(3600)))
                        .into(),
                )
            }
        }
        let d = Dispatcher::new(Limited, no_backoff());
        let started = tokio::time::Instant::now();
        d.dispatch(notification()).await;
        assert_eq!(started.elapsed(), RETRY_AFTER_MAX * 2, "between three");
        let started = tokio::time::Instant::now();
        d.dispatch(notification()).await;
        assert_eq!(started.elapsed(), Duration::ZERO, "one attempt, no wait");
    }

    #[test]
    fn a_failure_says_whether_it_may_pass() {
        assert!(!DeliveryFailure::yagra("bad address").may_pass());
        assert!(DeliveryFailure::network("timed out").may_pass());
        let refused = DeliveryFailure::remote(Some(503), "busy", None);
        assert!(!refused.may_pass(), "for good unless the channel says so");
        assert!(refused.retry_later(None).may_pass());
    }
}
