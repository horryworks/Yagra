// SPDX-License-Identifier: AGPL-3.0-only
//! Live NATS implementation of the [`Bus`] seam (ADR-007).
//!
//! This is the production core⇄poller transport. It is an I/O adapter (needs a running
//! NATS server), so it is feature-gated (`nats`) and exercised in deployment rather than
//! unit tests — the message contract itself is tested in [`crate::messages`] and the
//! poll loop against [`crate::InMemoryBus`].
//!
//! Wire format is JSON (version-tolerant per ADR-017). Jobs are published per poller
//! pool subject and pollers consume them with a **queue group** so each job is delivered
//! to exactly one poller (load-balanced), while results fan in on a single subject.

use crate::bus::{
    Bus, BusError, DeviceReadBus, DiscoveryBus, LogBus, PeerBus, RelayBus, SyncBus, UpgradeBus,
};
use crate::messages::{
    AuthRevoke, CollectPart, DeviceReadChunk, DeviceReadRequest, DiscoveryCancel, DiscoveryJob,
    DiscoveryResult, EventMsg, FlowBatch, HeartbeatMsg, PollJob, PollResult, PollerLogChunk,
    PollerLogRequest, PollerUpgradeMsg, RawFlowDatagram, RelayFrame, SyncMsg, SyncRequest,
};
use crate::subjects;
use async_nats::Client;
use async_trait::async_trait;
use futures::stream::{Stream, StreamExt};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Default poller pool for the single-pool MVP (ADR-009). Multi-pool dispatch routes by
/// `Node::pool` later; today every job lands on this subject and the wildcard catches it.
pub const DEFAULT_POOL: &str = "default";

/// Queue group name shared by all pollers so jobs load-balance across them.
pub const POLLER_QUEUE: &str = "pollers";

/// Install `ring` as this **process's** default rustls crypto provider. Call it once, at startup.
///
/// 🚨 Both `ring` and `aws-lc-rs` end up enabled in this dependency graph (the workspace
/// `Cargo.toml` says so at length), so rustls installs no default of its own and **any library that
/// builds a `ClientConfig` on our behalf panics the first time it tries.** Every call site this
/// workspace owns names the provider explicitly instead — see `yagra-base/src/tls.rs` — but
/// `async_nats`'s `add_root_certificates` builds its own, and so does `lettre`'s SMTP TLS. Those
/// have no call site to fix, so the answer has to be process-wide.
///
/// Measured on a lab deployment, 2026-08-25 (ADR-065 Inc.5 bug 3): the first `tls://` bus URL this
/// product has ever run with put core into a crash loop **three seconds after the WebUI reported
/// the switch had succeeded**. Nothing before that point exercises this — the single-node bus is
/// plaintext, and every test builds an `InMemoryBus`.
///
/// ⚠️ Deliberately **not** solved by handing `async_nats` a config of ours through
/// `tls_client_config`: with that set it also loads the platform certificate store and fails the
/// connection if the store errors, which is a new way for the bus to not come up. Installing the
/// provider leaves its existing behaviour — pin the given CA, ignore system roots — exactly as it
/// was.
///
/// Idempotent, and silent when a provider is already installed: both binaries call it and a second
/// install is not a condition worth reporting.
pub fn install_tls_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Strip any `user:pass@` userinfo from a NATS URL before it reaches a log line or error
/// message. The remote-poller path carries credentials in the URL (`tls://user:pass@host:4222`,
/// ADR-020), and those must never be logged (security.md). `tls://poller:secret@host:4222` →
/// `tls://host:4222`; a URL without userinfo is returned unchanged. Display-only, best-effort.
///
/// Public because the support bundle (ADR-045) carries connection URLs and must redact them by the
/// **same** rule — a second implementation of "where does the userinfo end" is exactly the kind of
/// near-copy that drifts into leaking one (extensibility §3). If a third consumer appears, this and
/// [`split_userinfo_password`] belong in `yagra-common` next to `host_ip`.
pub fn redact_url(url: &str) -> String {
    // Only the authority (between `://` and the first `/`, `?` or `#`) can hold userinfo.
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (Some(s), r),
        None => (None, url),
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    // Userinfo runs up to the last `@` in the authority; the rest is host[:port].
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    match scheme {
        Some(s) => format!("{s}://{host}{tail}"),
        None => format!("{host}{tail}"),
    }
}

/// Split a NATS URL into `(url_without_userinfo, password)`. Mirrors [`redact_url`]'s authority
/// parsing but also returns the password so the poller can re-supply it explicitly alongside its own
/// id as the username (ADR-030). `tls://poller:secret@host:4222` → (`tls://host:4222`, `Some("secret")`);
/// a URL with no userinfo (single-node plaintext) → (unchanged, `None`).
///
/// Public for the same reason as [`redact_url`], plus one of its own: the support bundle's
/// fail-closed scan needs the *literal* password so it can prove that exact string appears nowhere
/// in the archive, which is a stronger check than any pattern.
pub fn split_userinfo_password(url: &str) -> (String, Option<String>) {
    let (clean, _, password) = split_userinfo(url);
    (clean, password)
}

/// Split a NATS URL into `(url_without_userinfo, user, password)`.
///
/// 🚨 **The credentials in a NATS URL are ours to apply, not the client library's.** `async_nats`
/// 0.49 builds its `CONNECT` from `ConnectOptions` alone — `ServerAddr::username()` and
/// `password()` exist and the connector never calls them. So a URL of the form
/// `tls://core:secret@nats:4222` handed straight to `connect()` authenticates as **nobody**, and
/// the server answers `authentication error`. Measured on a lab deployment, 2026-08-25: core
/// retried that forever against a bus whose password it was holding all along.
///
/// This is the single parser both callers share, so "where does the userinfo end" has one answer
/// and the redaction in [`redact_url`] cannot disagree with what was actually sent.
pub fn split_userinfo(url: &str) -> (String, Option<String>, Option<String>) {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (Some(s), r),
        None => (None, url),
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let (userinfo, host) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        // A `user:pass` pair. Split at the FIRST colon: the username cannot contain one, and a
        // password may (`redact_url`'s tests carry `poller:a:b@host`).
        Some(ui) => match ui.split_once(':') {
            Some((u, p)) => (Some(u.to_owned()), Some(p.to_owned())),
            // Userinfo with no colon is a bare username, which NATS treats as a token. Reported so
            // the caller can decide; no call site uses it today.
            None => (Some(ui.to_owned()), None),
        },
        None => (None, None),
    };
    let clean = match scheme {
        Some(s) => format!("{s}://{host}{tail}"),
        None => format!("{host}{tail}"),
    };
    (clean, user, password)
}

/// What this process has moved over the bus since it started, in message-payload bytes (ADR-137).
///
/// 🚨 **Not `async_nats::Client::statistics()`, deliberately.** async-nats 0.49 adds to `out_bytes`
/// twice for every publish — once when the message is queued, again when it reaches the socket — so
/// it reads about double what was sent, and the Yagra health page subtracts this from the interface
/// total. Its `in_bytes` is honest, but a receive side with no trustworthy send side is nothing to
/// subtract.
///
/// Payload only: no NATS protocol framing, TCP/IP or TLS, so a few percent under what the same
/// messages cost on the wire. Traffic that does not travel through [`NatsBus`]'s own methods — core's
/// Auth Callout responder, which holds [`NatsBus::client`] — is not counted either, and belongs under
/// "other" because it is not traffic with a poller.
#[derive(Debug, Default)]
pub struct BusBytes {
    rx: AtomicU64,
    tx: AtomicU64,
}

impl BusBytes {
    /// `(received, sent)` payload bytes since the process started.
    #[must_use]
    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.rx.load(Ordering::Relaxed),
            self.tx.load(Ordering::Relaxed),
        )
    }

    fn add_rx(&self, n: usize) {
        self.rx
            .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    fn add_tx(&self, n: usize) {
        self.tx
            .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
    }
}

/// The subjects the broker has refused this connection a subscription to, since it last connected
/// (ADR-210 stage 5 decision 52).
///
/// A subscribe returns `Ok` whatever the broker thinks of it: the refusal arrives later, as a
/// server error naming the subject, and nothing else in the client hears it. So a poller that
/// subscribed to a subject its account does not grant kept claiming the capability that subject
/// serves, and core kept sending into a subscription that did not exist — measured on a lab
/// deployment whose broker ran an allow-list two days old. Forgotten on every (re)connect, when the
/// client subscribes again and the broker answers again.
#[derive(Debug, Default)]
pub struct RefusedSubscriptions(std::sync::Mutex<std::collections::HashSet<String>>);

impl RefusedSubscriptions {
    /// Whether the broker refused `subject` since the connection was last made.
    #[must_use]
    pub fn contains(&self, subject: &str) -> bool {
        self.0.lock().is_ok_and(|s| s.contains(subject))
    }

    fn record(&self, subject: String) {
        if let Ok(mut s) = self.0.lock() {
            s.insert(subject);
        }
    }

    fn clear(&self) {
        if let Ok(mut s) = self.0.lock() {
            s.clear();
        }
    }

    /// Hear the client's connection events. Returns the callback `ConnectOptions` takes.
    fn listen(self: Arc<Self>) -> impl Fn(async_nats::Event) -> std::future::Ready<()> {
        move |event| {
            match event {
                async_nats::Event::Connected => self.clear(),
                async_nats::Event::ServerError(async_nats::ServerError::Other(msg)) => {
                    if let Some(subject) = refused_subscription(&msg) {
                        tracing::warn!(%subject, "the bus refused a subscription");
                        self.record(subject);
                    }
                }
                async_nats::Event::Disconnected
                | async_nats::Event::LameDuckMode
                | async_nats::Event::Draining
                | async_nats::Event::Closed
                | async_nats::Event::SlowConsumer(_)
                | async_nats::Event::ServerError(_)
                | async_nats::Event::ClientError(_) => {}
            }
            std::future::ready(())
        }
    }
}

/// The subject a broker's `Permissions Violation for Subscription to "…"` names, or `None` for any
/// other error.
fn refused_subscription(msg: &str) -> Option<String> {
    let (_, rest) = msg.split_once("Permissions Violation for Subscription to ")?;
    let subject = rest.trim().trim_matches(|c| c == '"' || c == '\'');
    let subject = subject.split(['"', ' ']).next()?;
    (!subject.is_empty()).then(|| subject.to_owned())
}

/// A [`Bus`] over NATS.
pub struct NatsBus {
    client: Client,
    job_subject: String,
    /// Counted in [`Self::publish_json`] and [`decoded`] — the only place a payload leaves and the
    /// only place one arrives.
    bytes: Arc<BusBytes>,
    /// What the broker refused this connection a subscription to.
    refused: Arc<RefusedSubscriptions>,
}

impl NatsBus {
    /// Connect to NATS at `url` (e.g. `nats://nats:4222`), no TLS root CA — the single-node /
    /// plaintext MVP path. Delegates to [`Self::connect_opts`].
    pub async fn connect(url: &str) -> Result<Self, BusError> {
        Self::connect_opts(url, None).await
    }

    /// Connect to NATS at `url` with an optional TLS root CA (`ca_file`) to pin the server
    /// certificate — the remote-poller path, where credentials cross a trust boundary and TLS is
    /// mandatory (security.md / ADR-020). Authentication is written in the URL
    /// (`nats://user:pass@host`) and **applied here**: see [`split_userinfo`] for why the URL alone
    /// is not enough. With `ca_file = None` and no userinfo this is the plaintext single-node
    /// connection, which presents no credential at all.
    pub async fn connect_opts(
        url: &str,
        ca_file: Option<&std::path::Path>,
    ) -> Result<Self, BusError> {
        let refused = Arc::new(RefusedSubscriptions::default());
        let mut opts = async_nats::ConnectOptions::new().event_callback(refused.clone().listen());
        if let Some(ca) = ca_file {
            opts = opts.add_root_certificates(ca.to_path_buf());
        }
        let (clean_url, user, password) = split_userinfo(url);
        if let (Some(u), Some(p)) = (user, password) {
            opts = opts.user_and_password(u, p);
        }
        let client = opts
            .connect(&clean_url)
            .await
            .map_err(|e| BusError::Publish(format!("nats connect {}: {e}", redact_url(url))))?;
        tracing::info!(url = %redact_url(url), tls = ca_file.is_some(), "connected to NATS bus");
        Ok(Self {
            client,
            job_subject: subjects::jobs_for_pool(DEFAULT_POOL),
            bytes: Arc::default(),
            refused,
        })
    }

    /// Connect as `username`, with `pool` as the connection name. The password (bootstrap secret)
    /// comes from the URL userinfo and is re-supplied explicitly, and the userinfo is stripped so
    /// the explicit credential is the one that travels. On the plaintext single-node bus the URL
    /// has no userinfo, so no credential is presented — behaviour matches [`Self::connect_opts`].
    ///
    /// 🚨 **`username` is a deployment decision and the caller owns it**, because the two shipped
    /// bus configurations want opposite answers:
    ///
    /// * **Auth Callout on (ADR-030)** — the username must be the poller's own id: that is what
    ///   core's callout scopes `yagra.poller.assign.{id}` to, and `nats-server.conf`'s static
    ///   `poller` account is deliberately bypassed.
    /// * **Auth Callout off — the shipped default** — the username must be the literal `poller`
    ///   from the URL, because the static account is the only thing authorizing anything.
    ///
    /// This took the poller's id unconditionally until 2026-08-25, so on the default configuration
    /// it presented its **container hostname** and NATS answered `authentication error - User
    /// "4aeea2381430"` forever (measured on a lab deployment, ADR-065 Inc.5 bug 8). The configuration
    /// file said what should happen — "this static account remains the fallback when callout is
    /// off" — and nothing on this side had ever been told which mode it was in.
    pub async fn connect_opts_identified(
        url: &str,
        ca_file: Option<&std::path::Path>,
        username: &str,
        pool: &str,
    ) -> Result<Self, BusError> {
        let refused = Arc::new(RefusedSubscriptions::default());
        let mut opts = async_nats::ConnectOptions::new()
            .name(pool.to_owned())
            .event_callback(refused.clone().listen());
        if let Some(ca) = ca_file {
            opts = opts.add_root_certificates(ca.to_path_buf());
        }
        let (clean_url, password) = split_userinfo_password(url);
        if let Some(pass) = password {
            opts = opts.user_and_password(username.to_owned(), pass);
        }
        let client = opts
            .connect(&clean_url)
            .await
            .map_err(|e| BusError::Publish(format!("nats connect {}: {e}", redact_url(url))))?;
        tracing::info!(
            url = %redact_url(url),
            tls = ca_file.is_some(),
            // The name presented to the broker, which is the poller's id only under Auth Callout.
            // Logged as what was actually sent, because "authentication error - User \"…\"" is the
            // only other place it appears and it is on the server's side of the wire.
            user = %username,
            pool = %pool,
            "connected to NATS bus (identified)"
        );
        Ok(Self {
            client,
            job_subject: subjects::jobs_for_pool(DEFAULT_POOL),
            bytes: Arc::default(),
            refused,
        })
    }

    /// Drop this connection and open a new one, keeping every subscription (ADR-107 Inc.2).
    ///
    /// The one thing that re-runs **Auth Callout** without restarting the process. A per-poller JWT
    /// is minted once per connection and scoped to one pool, so after core moves a poller the
    /// running connection still holds the old pool's grant and a subscription to the new pool's job
    /// subject would be denied — silently, from the subscriber's side. `async_nats` re-establishes
    /// every existing subscription on the new connection itself, and buffers publishes across the
    /// gap, so the cost is tens of milliseconds and nothing else.
    ///
    /// A no-op in effect on a deployment whose bus does not use the callout: there is no credential
    /// to re-mint, and the caller does not know which configuration it is on.
    ///
    /// # Errors
    /// The client's command channel is closed, i.e. the connection task is already gone.
    pub async fn force_reconnect(&self) -> Result<(), BusError> {
        self.client
            .force_reconnect()
            .await
            .map_err(|e| BusError::Publish(format!("force reconnect: {e}")))
    }

    /// A clone of the underlying NATS client, for control-plane traffic that doesn't fit the [`Bus`]
    /// job/result seam — specifically core's Auth Callout responder, which request-replies on the
    /// NATS system subject `$SYS.REQ.USER.AUTH` (ADR-030). `async_nats::Client` is a cheap Arc handle.
    #[must_use]
    pub fn client(&self) -> Client {
        self.client.clone()
    }

    /// This process's bus traffic since it started — what the Yagra health page draws against the
    /// interface total (ADR-137). A cheap `Arc` clone of the counters the bus itself increments.
    #[must_use]
    pub fn byte_counters(&self) -> Arc<BusBytes> {
        Arc::clone(&self.bytes)
    }

    /// The subjects the broker refused this connection a subscription to (ADR-210 stage 5
    /// decision 52). Taken by the poller's heartbeat, which stops claiming what a refused subject
    /// serves.
    #[must_use]
    pub fn refused_subscriptions(&self) -> Arc<RefusedSubscriptions> {
        Arc::clone(&self.refused)
    }

    /// Encode `value` as JSON, publish it on `subject`, and count the payload once the client has
    /// taken it.
    ///
    /// 🚨 **Every publish goes through here, and a test below holds that on the text** — a publish
    /// that bypassed this would be traffic the page silently files under "other". `what` names the
    /// message in both error texts; `dest` adds where it was going (`("to", poller)`,
    /// `("for pool", pool)`) for the publishes addressed to one.
    async fn publish_json<T: Serialize + Sync>(
        &self,
        subject: String,
        value: &T,
        what: &str,
        dest: Option<(&str, &str)>,
    ) -> Result<(), BusError> {
        let payload = serde_json::to_vec(value)
            .map_err(|e| BusError::Publish(format!("encode {what}: {e}")))?;
        let len = payload.len();
        self.client
            .publish(subject, payload.into())
            .await
            .map_err(|e| match dest {
                Some((prep, to)) => BusError::Publish(format!("publish {what} {prep} {to}: {e}")),
                None => BusError::Publish(format!("publish {what}: {e}")),
            })?;
        self.bytes.add_tx(len);
        Ok(())
    }

    /// Subscribe to poll results — core side. Malformed messages are skipped.
    pub async fn subscribe_results(&self) -> Result<impl Stream<Item = PollResult>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::results())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe results: {e}")))?;
        Ok(decoded::<PollResult>(
            Arc::clone(&self.bytes),
            sub,
            "PollResult",
        ))
    }

    /// Subscribe to **backfilled** poll results — core side (store-and-forward, Phase 3). Plain
    /// `.subscribe()` on the separate backfill subject, mirroring [`Self::subscribe_results`].
    /// Malformed messages are skipped. Only a store-and-forward-aware core subscribes here; an older
    /// core never does, which is what makes a newer poller's backfill degrade safely (dropped, not
    /// alert-flooding).
    pub async fn subscribe_results_backfill(
        &self,
    ) -> Result<impl Stream<Item = PollResult>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::results_backfill())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe results backfill: {e}")))?;
        Ok(decoded::<PollResult>(
            Arc::clone(&self.bytes),
            sub,
            "backfill PollResult",
        ))
    }

    /// Subscribe to passive events — core side (single consumer, no queue group, same as
    /// results). Malformed messages are skipped.
    pub async fn subscribe_events(&self) -> Result<impl Stream<Item = EventMsg>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::events())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe events: {e}")))?;
        Ok(decoded::<EventMsg>(
            Arc::clone(&self.bytes),
            sub,
            "EventMsg",
        ))
    }

    /// Subscribe to edge-aggregated flow batches — core side (ADR-031, single consumer, mirrors
    /// [`Self::subscribe_events`]). Malformed messages are skipped. Only a flow-aware core subscribes
    /// here; an older core never does, so a newer poller's flow batches degrade safely (dropped).
    pub async fn subscribe_flows(&self) -> Result<impl Stream<Item = FlowBatch>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::flows())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe flows: {e}")))?;
        Ok(decoded::<FlowBatch>(
            Arc::clone(&self.bytes),
            sub,
            "FlowBatch",
        ))
    }

    /// Subscribe to verbatim flow datagrams — core side (ADR-034 Increment 2, mirrors
    /// [`Self::subscribe_flows`]). Malformed messages are skipped. Only a forwarding-aware core
    /// subscribes here, so a newer poller's relay degrades safely on an older core (dropped).
    pub async fn subscribe_raw_flows(
        &self,
    ) -> Result<impl Stream<Item = RawFlowDatagram>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::flows_raw())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe raw flows: {e}")))?;
        Ok(decoded::<RawFlowDatagram>(
            Arc::clone(&self.bytes),
            sub,
            "RawFlowDatagram",
        ))
    }

    // ── Core⇄core control plane (ADR-016 Increment 2 — active/active API) ────────────

    /// Subscribe to session-revocation notices from other cores — core side (fan-out, every core
    /// receives every revocation). Malformed messages are skipped. Additive: an N-1 core never
    /// subscribes here, so a revocation simply doesn't reach it live — the durable `auth_revocations`
    /// table it cold-loads on start is the backstop.
    pub async fn subscribe_auth_revoke(&self) -> Result<impl Stream<Item = AuthRevoke>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::auth_revoke())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe auth revoke: {e}")))?;
        Ok(decoded::<AuthRevoke>(
            Arc::clone(&self.bytes),
            sub,
            "AuthRevoke",
        ))
    }

    /// Subscribe to this poller's upgrade commands — poller side (ADR-051). A plain subscribe on a
    /// subject addressed to one poller, like the assignment stream and for the same reason.
    ///
    /// **A build that does not call this receives nothing**, which is the entire N-1 story for the
    /// family: an older poller is not told to upgrade, so it stays put and keeps polling. Malformed
    /// messages are skipped, as everywhere else.
    pub async fn subscribe_poller_upgrades(
        &self,
        poller_id: &str,
    ) -> Result<impl Stream<Item = PollerUpgradeMsg>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::upgrade_for(poller_id))
            .await
            .map_err(|e| BusError::Publish(format!("subscribe poller upgrades: {e}")))?;
        Ok(decoded::<PollerUpgradeMsg>(
            Arc::clone(&self.bytes),
            sub,
            "PollerUpgradeMsg",
        ))
    }

    /// Subscribe to this poller's support-log requests — poller side (ADR-045 Inc.4). A plain
    /// subscribe on a subject addressed to one poller, like the upgrade stream and for the same
    /// reason.
    ///
    /// **A build that does not call this receives nothing**, which is the whole N-1 story for the
    /// family: an older poller is never asked, so core's deadline expires and the bundle records
    /// that site as unrepresented rather than mis-parsing a request it half-understands.
    pub async fn subscribe_poller_log_requests(
        &self,
        poller_id: &str,
    ) -> Result<impl Stream<Item = PollerLogRequest>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::poller_logs_for(poller_id))
            .await
            .map_err(|e| BusError::Publish(format!("subscribe poller log requests: {e}")))?;
        Ok(decoded::<PollerLogRequest>(
            Arc::clone(&self.bytes),
            sub,
            "PollerLogRequest",
        ))
    }

    /// Subscribe to the parts of the large collects this poller is asked for - poller side (ADR-299
    /// Inc.1).
    pub async fn subscribe_collect_parts(
        &self,
        poller_id: &str,
    ) -> Result<impl Stream<Item = CollectPart>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::collect_for(poller_id))
            .await
            .map_err(|e| BusError::Publish(format!("subscribe collect parts: {e}")))?;
        Ok(decoded::<CollectPart>(
            Arc::clone(&self.bytes),
            sub,
            "CollectPart",
        ))
    }

    /// Subscribe to the requests to read one of this poller's own devices - poller side (ADR-297
    /// stage 4).
    pub async fn subscribe_device_read_requests(
        &self,
        poller_id: &str,
    ) -> Result<impl Stream<Item = DeviceReadRequest>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::device_read_for(poller_id))
            .await
            .map_err(|e| BusError::Publish(format!("subscribe device read requests: {e}")))?;
        Ok(decoded::<DeviceReadRequest>(
            Arc::clone(&self.bytes),
            sub,
            "DeviceReadRequest",
        ))
    }

    /// Subscribe to what pollers read from devices - core side (ADR-297 stage 4). One fan-in
    /// subject; the consumer routes by `request_id`.
    pub async fn subscribe_device_read_chunks(
        &self,
    ) -> Result<impl Stream<Item = DeviceReadChunk>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::device_read_reply())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe device read chunks: {e}")))?;
        Ok(decoded::<DeviceReadChunk>(
            Arc::clone(&self.bytes),
            sub,
            "DeviceReadChunk",
        ))
    }

    /// Subscribe to support-log chunks from every poller — core side (ADR-045 Inc.4). One fan-in
    /// subject; the consumer routes by `request_id`, so a chunk for a request that has already
    /// timed out is dropped rather than mis-attributed.
    pub async fn subscribe_poller_log_chunks(
        &self,
    ) -> Result<impl Stream<Item = PollerLogChunk>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::poller_log_reply())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe poller log chunks: {e}")))?;
        Ok(decoded::<PollerLogChunk>(
            Arc::clone(&self.bytes),
            sub,
            "PollerLogChunk",
        ))
    }

    /// Subscribe to this poller's config-backup relay frames — poller side (ADR-210 stage 5). A
    /// build that does not call this is never asked to open a session.
    pub async fn subscribe_relay_to_poller(
        &self,
        poller_id: &str,
    ) -> Result<impl Stream<Item = RelayFrame>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::relay_for(poller_id))
            .await
            .map_err(|e| BusError::Publish(format!("subscribe relay frames: {e}")))?;
        Ok(decoded::<RelayFrame>(
            Arc::clone(&self.bytes),
            sub,
            "RelayFrame",
        ))
    }

    /// Subscribe to relay frames from every poller — core side. The consumer routes by session,
    /// so a frame for a session that has ended is dropped.
    pub async fn subscribe_relay_to_core(
        &self,
    ) -> Result<impl Stream<Item = RelayFrame>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::relay_reply())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe relay replies: {e}")))?;
        Ok(decoded::<RelayFrame>(
            Arc::clone(&self.bytes),
            sub,
            "RelayFrame",
        ))
    }

    /// Subscribe (in a queue group) to discovery jobs — poller side. Malformed messages skipped.
    pub async fn subscribe_discovery_jobs(
        &self,
        queue: &str,
    ) -> Result<impl Stream<Item = DiscoveryJob>, BusError> {
        let sub = self
            .client
            .queue_subscribe(subjects::discovery_jobs(), queue.to_owned())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe discovery jobs: {e}")))?;
        Ok(decoded::<DiscoveryJob>(
            Arc::clone(&self.bytes),
            sub,
            "DiscoveryJob",
        ))
    }

    /// Subscribe to stop-this-sweep commands — poller side (ADR-068 Inc.2).
    ///
    /// **No queue group, unlike the jobs subscriptions above.** A job must go to exactly one poller;
    /// a stop must reach whichever poller took that job, and core does not know which one that was.
    /// So every poller hears every stop and the `scan_id` decides who acts.
    ///
    /// `pool` subscribes the pool-scoped subject; the caller pairs this with a second subscription
    /// on the global one, because a sweep is cancelled on whichever route it was published on.
    pub async fn subscribe_discovery_cancels(
        &self,
        pool: Option<&str>,
    ) -> Result<impl Stream<Item = DiscoveryCancel>, BusError> {
        let subject = pool.map_or_else(subjects::discovery_cancel, |p| {
            subjects::discovery_cancel_for_pool(p)
        });
        let sub = self
            .client
            .subscribe(subject)
            .await
            .map_err(|e| BusError::Publish(format!("subscribe discovery cancels: {e}")))?;
        Ok(decoded::<DiscoveryCancel>(
            Arc::clone(&self.bytes),
            sub,
            "DiscoveryCancel",
        ))
    }

    /// Subscribe to discovery results — core side. Malformed messages skipped.
    pub async fn subscribe_discovery_results(
        &self,
    ) -> Result<impl Stream<Item = DiscoveryResult>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::discovery_results())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe discovery results: {e}")))?;
        Ok(decoded::<DiscoveryResult>(
            Arc::clone(&self.bytes),
            sub,
            "DiscoveryResult",
        ))
    }

    // ── Distributed poller pool (ADR-009/020) — control plane ───────────────────────

    /// Subscribe to poller heartbeats — core side (single consumer, no queue group). Malformed
    /// messages are logged and skipped rather than killing the stream.
    pub async fn subscribe_heartbeats(&self) -> Result<impl Stream<Item = HeartbeatMsg>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::heartbeat())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe heartbeats: {e}")))?;
        Ok(decoded::<HeartbeatMsg>(
            Arc::clone(&self.bytes),
            sub,
            "HeartbeatMsg",
        ))
    }

    /// Subscribe to poller snapshot requests — core side (single consumer, no queue group).
    /// Malformed messages are skipped.
    pub async fn subscribe_sync_requests(
        &self,
    ) -> Result<impl Stream<Item = SyncRequest>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::sync_request())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe sync requests: {e}")))?;
        Ok(decoded::<SyncRequest>(
            Arc::clone(&self.bytes),
            sub,
            "SyncRequest",
        ))
    }

    /// Subscribe to this poller's working-set sync — poller side. A **plain** subscribe (no queue
    /// group): the assignment subject is addressed to one poller, and its single-subject ordering
    /// is what `seq` gap-detection relies on (ADR-020). Malformed messages are skipped.
    pub async fn subscribe_sync(
        &self,
        poller_id: &str,
    ) -> Result<impl Stream<Item = SyncMsg>, BusError> {
        let sub = self
            .client
            .subscribe(subjects::assignment_for(poller_id))
            .await
            .map_err(|e| BusError::Publish(format!("subscribe sync: {e}")))?;
        Ok(decoded::<SyncMsg>(Arc::clone(&self.bytes), sub, "SyncMsg"))
    }

    /// Subscribe (in a queue group) to a specific pool's jobs — poller side. **The only job
    /// subscribe there is**: an all-pools wildcard subscribe (`yagra.jobs.*`) used to exist beside
    /// this and was removed unused, because a poller absorbing another pool's jobs would receive
    /// that pool's plaintext device credentials (ADR-020) and scan the wrong network. A pooled
    /// poller consumes only its own pool's subject so jobs stay local (ADR-009). Malformed messages
    /// are skipped.
    pub async fn subscribe_jobs_for_pool(
        &self,
        pool: &str,
        queue: &str,
    ) -> Result<impl Stream<Item = PollJob>, BusError> {
        let sub = self
            .client
            .queue_subscribe(subjects::jobs_for_pool(pool), queue.to_owned())
            .await
            .map_err(|e| BusError::Publish(format!("subscribe jobs for pool {pool}: {e}")))?;
        Ok(decoded::<PollJob>(Arc::clone(&self.bytes), sub, "PollJob"))
    }

    /// Subscribe (in a queue group) to a specific pool's discovery jobs — poller side. Malformed
    /// messages are skipped.
    pub async fn subscribe_discovery_jobs_for_pool(
        &self,
        pool: &str,
        queue: &str,
    ) -> Result<impl Stream<Item = DiscoveryJob>, BusError> {
        let sub = self
            .client
            .queue_subscribe(subjects::discovery_jobs_for_pool(pool), queue.to_owned())
            .await
            .map_err(|e| {
                BusError::Publish(format!("subscribe discovery jobs for pool {pool}: {e}"))
            })?;
        Ok(decoded::<DiscoveryJob>(
            Arc::clone(&self.bytes),
            sub,
            "DiscoveryJob",
        ))
    }
}

/// Decode a subscription's messages, counting every payload into `bytes` on the way (ADR-137).
///
/// Counted **before** decoding: a malformed message still crossed the wire, and the Yagra health
/// page subtracts this counter from the interface total — leaving it out would move those bytes into
/// "other". What does not decode is logged and skipped, as every subscription here always did.
///
/// A free function rather than a method so the stream it returns borrows nothing from the bus.
fn decoded<T: DeserializeOwned>(
    bytes: Arc<BusBytes>,
    sub: async_nats::Subscriber,
    what: &'static str,
) -> impl Stream<Item = T> {
    sub.filter_map(move |msg| {
        bytes.add_rx(msg.payload.len());
        std::future::ready(match serde_json::from_slice::<T>(&msg.payload) {
            Ok(value) => Some(value),
            Err(e) => {
                tracing::warn!(error = %e, "dropping malformed {what} from bus");
                None
            }
        })
    })
}

#[async_trait]
impl Bus for NatsBus {
    async fn publish_job(&self, job: PollJob) -> Result<(), BusError> {
        self.publish_json(self.job_subject.clone(), &job, "job", None)
            .await
    }

    async fn publish_result(&self, result: PollResult) -> Result<(), BusError> {
        self.publish_json(subjects::results(), &result, "result", None)
            .await
    }

    async fn publish_result_backfill(&self, result: PollResult) -> Result<(), BusError> {
        self.publish_json(
            subjects::results_backfill(),
            &result,
            "backfill result",
            None,
        )
        .await
    }

    async fn publish_event(&self, event: EventMsg) -> Result<(), BusError> {
        self.publish_json(subjects::events(), &event, "event", None)
            .await
    }

    async fn publish_flows(&self, batch: FlowBatch) -> Result<(), BusError> {
        self.publish_json(subjects::flows(), &batch, "flow batch", None)
            .await
    }

    async fn publish_raw_flow(&self, datagram: RawFlowDatagram) -> Result<(), BusError> {
        self.publish_json(subjects::flows_raw(), &datagram, "raw flow datagram", None)
            .await
    }

    fn is_connected(&self) -> bool {
        // async-nats reconnects transparently; this is the only app-visible signal of a live link,
        // and it's what the poller's store-and-forward sink gates buffering on (Phase 3). `Pending`
        // (initial connect / mid-reconnect) counts as not-connected so we buffer rather than trust a
        // publish that would sit in async-nats's pending buffer and be lost on a longer outage.
        self.client.connection_state() == async_nats::connection::State::Connected
    }
}

#[async_trait]
impl SyncBus for NatsBus {
    async fn publish_sync(&self, poller_id: &str, msg: SyncMsg) -> Result<(), BusError> {
        // One subject per poller preserves the ordering seq gap-detection relies on (ADR-020).
        self.publish_json(
            subjects::assignment_for(poller_id),
            &msg,
            "sync",
            Some(("to", poller_id)),
        )
        .await
    }

    async fn publish_heartbeat(&self, hb: HeartbeatMsg) -> Result<(), BusError> {
        self.publish_json(subjects::heartbeat(), &hb, "heartbeat", None)
            .await
    }

    async fn publish_sync_request(&self, req: SyncRequest) -> Result<(), BusError> {
        self.publish_json(subjects::sync_request(), &req, "sync request", None)
            .await
    }

    async fn publish_job_for_pool(&self, pool: &str, job: PollJob) -> Result<(), BusError> {
        self.publish_json(
            subjects::jobs_for_pool(pool),
            &job,
            "job",
            Some(("for pool", pool)),
        )
        .await
    }

    async fn publish_collect_part(&self, part: CollectPart) -> Result<(), BusError> {
        self.publish_json(
            subjects::collect_for(&part.poller_id),
            &part,
            "collect part",
            Some(("to", &part.poller_id)),
        )
        .await
    }

    async fn flush(&self) -> Result<(), BusError> {
        self.client
            .flush()
            .await
            .map_err(|e| BusError::Publish(format!("flush: {e}")))
    }
}

#[async_trait]
impl UpgradeBus for NatsBus {
    async fn publish_poller_upgrade(&self, msg: PollerUpgradeMsg) -> Result<(), BusError> {
        self.publish_json(
            subjects::upgrade_for(&msg.poller_id),
            &msg,
            "poller upgrade",
            Some(("to", &msg.poller_id)),
        )
        .await
    }
}

#[async_trait]
impl LogBus for NatsBus {
    async fn publish_poller_log_request(&self, msg: PollerLogRequest) -> Result<(), BusError> {
        self.publish_json(
            subjects::poller_logs_for(&msg.poller_id),
            &msg,
            "poller log request",
            Some(("to", &msg.poller_id)),
        )
        .await
    }

    async fn publish_poller_log_chunk(&self, msg: PollerLogChunk) -> Result<(), BusError> {
        self.publish_json(subjects::poller_log_reply(), &msg, "poller log chunk", None)
            .await
    }
}

#[async_trait]
impl DeviceReadBus for NatsBus {
    async fn publish_device_read_request(&self, msg: DeviceReadRequest) -> Result<(), BusError> {
        self.publish_json(
            subjects::device_read_for(&msg.poller_id),
            &msg,
            "device read request",
            Some(("to", &msg.poller_id)),
        )
        .await
    }

    async fn publish_device_read_chunk(&self, msg: DeviceReadChunk) -> Result<(), BusError> {
        self.publish_json(
            subjects::device_read_reply(),
            &msg,
            "device read chunk",
            None,
        )
        .await
    }
}

#[async_trait]
impl RelayBus for NatsBus {
    async fn publish_relay_to_poller(&self, frame: RelayFrame) -> Result<(), BusError> {
        self.publish_json(
            subjects::relay_for(&frame.poller_id),
            &frame,
            "relay frame",
            Some(("to", &frame.poller_id)),
        )
        .await
    }

    async fn publish_relay_to_core(&self, frame: RelayFrame) -> Result<(), BusError> {
        self.publish_json(subjects::relay_reply(), &frame, "relay reply", None)
            .await
    }
}

#[async_trait]
impl DiscoveryBus for NatsBus {
    async fn publish_discovery_job(&self, job: DiscoveryJob) -> Result<(), BusError> {
        self.publish_json(subjects::discovery_jobs(), &job, "discovery job", None)
            .await
    }

    async fn publish_discovery_job_for_pool(
        &self,
        pool: &str,
        job: DiscoveryJob,
    ) -> Result<(), BusError> {
        self.publish_json(
            subjects::discovery_jobs_for_pool(pool),
            &job,
            "discovery job",
            Some(("for pool", pool)),
        )
        .await
    }

    async fn publish_discovery_result(&self, result: DiscoveryResult) -> Result<(), BusError> {
        self.publish_json(
            subjects::discovery_results(),
            &result,
            "discovery result",
            None,
        )
        .await
    }

    async fn publish_discovery_cancel(
        &self,
        pool: Option<&str>,
        msg: DiscoveryCancel,
    ) -> Result<(), BusError> {
        // The route the sweep was published on, so a job that fell back to the global subject is
        // cancelled there — see `subjects::discovery_cancel_for_pool`.
        let subject = pool.map_or_else(subjects::discovery_cancel, |p| {
            subjects::discovery_cancel_for_pool(p)
        });
        self.publish_json(subject, &msg, "discovery cancel", None)
            .await
    }
}

#[async_trait]
impl PeerBus for NatsBus {
    async fn publish_auth_revoke(&self, msg: AuthRevoke) -> Result<(), BusError> {
        self.publish_json(subjects::auth_revoke(), &msg, "auth revoke", None)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::{
        install_tls_crypto_provider, redact_url, refused_subscription, split_userinfo_password,
        RefusedSubscriptions,
    };

    /// The broker's words, measured against nats-server 2.15.1 refusing a subscription
    /// (2026-10-24): `-ERR 'Permissions Violation for Subscription to "<subject>"'`. The subject is
    /// quoted, and no other error is read as a refused subscription.
    #[test]
    fn a_refused_subscription_is_read_out_of_the_brokers_error() {
        assert_eq!(
            refused_subscription(
                r#"Permissions Violation for Subscription to "yagra.poller.relay.local""#
            )
            .as_deref(),
            Some("yagra.poller.relay.local")
        );
        assert_eq!(
            refused_subscription(
                r#"'Permissions Violation for Subscription to "yagra.poller.relay.local" using queue "q"'"#
            )
            .as_deref(),
            Some("yagra.poller.relay.local")
        );
        assert_eq!(
            refused_subscription(r#"Permissions Violation for Publish to "yagra.results""#),
            None
        );
        assert_eq!(refused_subscription("maximum payload exceeded"), None);
        let refused = RefusedSubscriptions::default();
        refused.record("a.b".to_owned());
        assert!(refused.contains("a.b"));
        refused.clear();
        assert!(!refused.contains("a.b"));
    }

    #[test]
    fn bus_bytes_reports_what_was_added_in_each_direction() {
        let bytes = super::BusBytes::default();
        assert_eq!(bytes.snapshot(), (0, 0));
        bytes.add_rx(1_500);
        bytes.add_tx(40);
        bytes.add_rx(500);
        assert_eq!(bytes.snapshot(), (2_000, 40), "received first, sent second");
    }

    /// 🚨 **Every payload that crosses this bus is counted because each direction has exactly one
    /// door.** The Yagra health page subtracts [`super::BusBytes`] from the interface total
    /// (ADR-137), so a publish or a subscription added beside the two counted helpers would fail
    /// nothing — its bytes would quietly be filed under "other". This module is an I/O adapter no
    /// unit test can drive, so the property is held on the text: the client's publish call and the
    /// stream's `filter_map` each appear exactly once, inside the helper that counts.
    ///
    /// Read through `srcread` with comments dropped: the raw file carries this test, whose needles
    /// would count themselves, and doc comments are free to name the calls.
    #[test]
    fn every_publish_and_every_subscription_goes_through_the_counted_helpers() {
        let src = yagra_common::srcread::code_no_comments_in(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            "src",
            "nats",
        );
        assert_eq!(
            src.matches(".publish(").count(),
            1,
            "a publish outside `publish_json` is bus traffic the health page files under \"other\""
        );
        assert_eq!(
            src.matches("filter_map(").count(),
            1,
            "a subscription outside `decoded` is received bus traffic nobody counts"
        );
        // The floors. Both counts above are also satisfied by a text in which the call sites were
        // never recognised, so prove they were seen: 18 publishes and 17 subscriptions today.
        let publishes = src.matches(".publish_json(").count();
        let subscriptions = src.matches("decoded::<").count();
        assert!(
            publishes >= 18,
            "only {publishes} publish_json call sites seen"
        );
        assert!(
            subscriptions >= 17,
            "only {subscriptions} decoded call sites seen"
        );
    }

    #[test]
    fn splits_userinfo_password_from_url() {
        // The remote form: password extracted, userinfo stripped so an explicit username can win.
        assert_eq!(
            split_userinfo_password("tls://poller:s3cret@nats.example.com:4222"),
            (
                "tls://nats.example.com:4222".to_owned(),
                Some("s3cret".to_owned())
            )
        );
        // Single-node plaintext: no userinfo, no password, URL unchanged.
        assert_eq!(
            split_userinfo_password("nats://nats:4222"),
            ("nats://nats:4222".to_owned(), None)
        );
        // User-only userinfo (no colon) → no password, still stripped.
        assert_eq!(
            split_userinfo_password("nats://user@host:4222"),
            ("nats://host:4222".to_owned(), None)
        );
        // A password containing ':' keeps everything after the first colon.
        assert_eq!(
            split_userinfo_password("tls://poller:a:b@host:4222"),
            ("tls://host:4222".to_owned(), Some("a:b".to_owned()))
        );
    }

    #[test]
    fn redacts_userinfo_credentials() {
        // The remote-poller URL carries a NATS password — it must not survive into a log.
        assert_eq!(
            redact_url("tls://poller:s3cret@nats.example.com:4222"),
            "tls://nats.example.com:4222"
        );
        assert_eq!(
            redact_url("nats://user:pass@host:4222/path?x=1"),
            "nats://host:4222/path?x=1"
        );
    }

    #[test]
    fn passes_through_urls_without_userinfo() {
        assert_eq!(redact_url("nats://nats:4222"), "nats://nats:4222");
        assert_eq!(
            redact_url("tls://nats.example.com:4222"),
            "tls://nats.example.com:4222"
        );
    }

    #[test]
    fn handles_missing_scheme_and_user_only() {
        assert_eq!(redact_url("host:4222"), "host:4222");
        // user-only (no colon) userinfo is still stripped.
        assert_eq!(redact_url("nats://user@host:4222"), "nats://host:4222");
    }

    /// The **username** has to come back out too, because `async_nats` will not read it from the
    /// URL and we have to hand it over ourselves.
    ///
    /// 🚨 The one that cost a day: `ServerAddr::username()`/`password()` exist in async-nats 0.49
    /// and the connector never calls them — `CONNECT` is built from `ConnectOptions` alone. So
    /// `connect(url_with_userinfo)` authenticates as nobody and the server answers
    /// `authentication error` while the caller is holding the right password.
    #[test]
    fn userinfo_yields_both_halves_and_survives_a_password_with_colons() {
        assert_eq!(
            super::split_userinfo("tls://core:s3cret@nats:4222"),
            (
                "tls://nats:4222".to_owned(),
                Some("core".to_owned()),
                Some("s3cret".to_owned())
            )
        );
        // The split is at the FIRST colon: a username cannot contain one, a password may.
        assert_eq!(
            super::split_userinfo("tls://poller:a:b@host:4222"),
            (
                "tls://host:4222".to_owned(),
                Some("poller".to_owned()),
                Some("a:b".to_owned())
            )
        );
        // The single-node plaintext bus presents nothing, and must not start presenting an
        // empty-string credential — NATS rejects that where it accepts no credential at all.
        assert_eq!(
            super::split_userinfo("nats://nats:4222"),
            ("nats://nats:4222".to_owned(), None, None)
        );
        // A bare username (NATS token auth) is reported as a user with no password, so the caller
        // can tell it apart from "no credentials" rather than silently dropping it.
        assert_eq!(
            super::split_userinfo("nats://token@host:4222"),
            (
                "nats://host:4222".to_owned(),
                Some("token".to_owned()),
                None
            )
        );
        // The two-value form stays exactly what its callers already read.
        assert_eq!(
            super::split_userinfo_password("tls://core:s3cret@nats:4222"),
            ("tls://nats:4222".to_owned(), Some("s3cret".to_owned()))
        );
    }

    /// The connect path must actually *apply* what it parsed, and only the source says so —
    /// standing up a NATS server with authorization is not something this suite can do.
    ///
    /// Reads the two connect functions and asserts each hands the credential to `ConnectOptions`.
    /// `connect_opts` had exactly this shape for its whole life and was wrong the whole time: its
    /// doc said "authentication rides in the URL, so there are no extra auth params", which is a
    /// true sentence about NATS and a false one about this client library.
    #[test]
    fn every_connect_path_hands_its_credentials_to_the_client() {
        let src = include_str!("nats.rs");
        let mut checked = 0usize;
        for f in [
            "pub async fn connect_opts(",
            "pub async fn connect_opts_identified(",
        ] {
            let start = src.find(f).unwrap_or_else(|| panic!("{f} is gone"));
            let body = &src[start..];
            let body = &body[..body.find("\n    }").expect("the function is terminated")];
            assert!(
                body.contains("user_and_password("),
                "{f} never calls `user_and_password`, so async-nats sends no credential and the \
                 server answers `authentication error`"
            );
            checked += 1;
        }
        assert_eq!(checked, 2, "both connect paths must be inspected");
    }

    /// A provider gets installed and installing twice is not an error.
    ///
    /// Weak on its own — the assertion that matters is the one below, that both binaries call it —
    /// but it is what proves the ⚠️ in the doc: `install_default()` returning `Err` because another
    /// provider is already there must not become a panic in a process that starts up twice under
    /// one test binary.
    #[test]
    fn installing_the_crypto_provider_is_idempotent() {
        install_tls_crypto_provider();
        install_tls_crypto_provider();
        assert!(
            rustls::crypto::CryptoProvider::get_default().is_some(),
            "no process-level provider after installing one, so every library that builds its own \
             client config still panics"
        );
    }

    /// **Both binaries must call it, and nothing but this notices if one stops.**
    ///
    /// The failure it guards is not a compile error and not a test failure: it is a crash loop on
    /// the one deployment shape that has a `tls://` bus, reported to the operator three seconds
    /// after the WebUI told them the change had succeeded. `yagra-poller` is the worse half — a
    /// remote site's poller is the whole reason the TLS bus exists, and nothing in this workspace
    /// runs one.
    ///
    /// Reads the two `main.rs` files directly rather than through `srcread`, because the claim is
    /// about the startup sequence and not about production text: a call inside a `#[cfg(test)]`
    /// block would be exactly the drift this refuses, and `srcread` would have removed it first.
    #[test]
    fn both_binaries_install_the_crypto_provider_at_startup() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/ is above this crate");
        let mut checked = 0usize;
        for bin in ["yagra-core", "yagra-poller"] {
            let path = root.join(bin).join("src").join("main.rs");
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
            assert!(
                src.contains("install_tls_crypto_provider()"),
                "{bin}'s startup does not install a rustls crypto provider, so the first `tls://` \
                 bus URL it is given panics on connect (ADR-065 Inc.5 bug 3)"
            );
            checked += 1;
        }
        assert_eq!(checked, 2, "both binaries must be inspected, not one");
    }
}
