// SPDX-License-Identifier: AGPL-3.0-only
//! Notification channels + routing rules (Phase A).
//!
//! A **channel** is a place alerts can be delivered (webhook/email); its connection config is
//! a secret, sealed with the same envelope cipher + KEK as credentials (ADR-018) — only
//! ciphertext is stored and the API never returns it. A **routing rule** selects which alerts
//! (by severity) fan out to which channels. The live snapshot is loaded into the [`Notifier`]
//! periodically (like thresholds) so edits take effect without a restart.
//!
//! [`Notifier`]: crate::alerts::Notifier

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;
use yagra_common::Severity;
use yagra_secrets::EnvelopeCipher;

use crate::alerts::notify_render::ChannelTemplate;
use yagra_base::sealed_row::{sealed_from_row, BindSealed};
use yagra_base::secrets::Kek;

/// A delivery channel kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Webhook,
    Email,
    /// PagerDuty Events API v2 — native fire/resolve lifecycle via `dedup_key`.
    /// (snake_case would derive `pager_duty`; the wire/DB token is `pagerduty`.)
    #[serde(rename = "pagerduty")]
    PagerDuty,
    /// Jira Service Management Alerts (Opsgenie-compatible) — dedup/close via `alias`.
    Jsm,
}

yagra_base::stored_enum::token_enum!(ChannelKind, [
    Webhook => "webhook",
    Email => "email",
    PagerDuty => "pagerduty",
    Jsm => "jsm",
]);

/// The (secret) connection config for a channel — sealed at rest, never returned by the API.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChannelConfig {
    Webhook {
        url: String,
    },
    Email {
        host: String,
        #[serde(default)]
        port: Option<u16>,
        from: String,
        to: String,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        pass: Option<String>,
    },
    /// PagerDuty Events API v2. `routing_key` is the integration key (a secret).
    /// `api_url` overrides the default US endpoint (EU: `https://events.eu.pagerduty.com/v2/enqueue`);
    /// allowed hosts are pinned at the API edge (`validate_channel_config`).
    #[serde(rename = "pagerduty")]
    PagerDuty {
        routing_key: String,
        #[serde(default)]
        api_url: Option<String>,
    },
    /// JSM Alerts / Opsgenie-compatible API. `api_url` is the integration base
    /// (e.g. `https://api.atlassian.com/jsm/ops/integration/v2`); `api_key` is the
    /// GenieKey (a secret).
    Jsm {
        api_url: String,
        api_key: String,
    },
}

/// The kind alone: every variant holds a secret, the webhook's inside its URL.
impl std::fmt::Debug for ChannelConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChannelConfig::{:?}(<redacted>)", self.kind())
    }
}

impl ChannelConfig {
    /// The kind this config is for (must match the channel's declared kind).
    #[must_use]
    pub fn kind(&self) -> ChannelKind {
        match self {
            ChannelConfig::Webhook { .. } => ChannelKind::Webhook,
            ChannelConfig::Email { .. } => ChannelKind::Email,
            ChannelConfig::PagerDuty { .. } => ChannelKind::PagerDuty,
            ChannelConfig::Jsm { .. } => ChannelKind::Jsm,
        }
    }
}

/// Channel metadata for the API — never the secret config.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ChannelSummary {
    pub id: Uuid,
    pub name: String,
    pub kind: ChannelKind,
    pub enabled: bool,
    /// Template for the notification subject. Absent means Yagra's built-in wording is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject_template: Option<String>,
    /// Template for the notification body. Absent means Yagra's built-in format is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_template: Option<String>,
    /// Whether the template's line breaks and indentation around its tags are layout rather than
    /// text to send (ADR-199). `false` when the channel has no template.
    pub template_free_layout: bool,
}

/// A channel with its config decrypted — core-side only, for building live delivery channels.
/// (Only enabled channels are loaded, so there's no `enabled` flag here.)
#[derive(Debug, Clone)]
pub struct OpenChannel {
    pub id: Uuid,
    /// The channel's name, kept on each delivery-log row (ADR-269 decision 4).
    pub name: String,
    pub config: ChannelConfig,
    /// The operator's subject/body override (ADR-039). Empty = the built-in format.
    pub template: ChannelTemplate,
}

/// A routing rule: enabled alerts at `severity` or above (None = any; ADR-277 Inc.2) whose node
/// is inside one of `group_ids` and/or carries one or all of `tags` (`tag_match`, then `join`;
/// both empty = every node) fan out to `channel_ids`.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct RoutingRule {
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    /// The lowest severity the rule takes: it takes this one and every one above it (`warning`
    /// takes warning, critical and unreachable). `null` = every alert. Rules are first-match, so a
    /// lower rule above a higher one that shares its nodes takes the higher one's alerts first —
    /// `GET /routing-coverage` names those pairs in `taken_first`.
    pub severity: Option<Severity>,
    /// The node must carry one of these (or every one, by `tag_match`) among its effective labels -
    /// its own plus the ones its folders supply, minus the ones it refuses (ADR-259). Empty means
    /// every node, and a
    /// subject that is not a node (a poller pool, a Meraki organization) matches only an empty
    /// list. Compared exactly, case included, the way a node's own labels are stored.
    pub tags: Vec<String>,
    /// Folders the node must be inside, at any depth (ADR-262 decision 1). With both this and
    /// `tags` empty the rule covers every node. A folder that no longer exists reaches nothing. A
    /// subject that is not a node matches only a rule that names neither.
    #[serde(default)]
    pub group_ids: Vec<Uuid>,
    /// How `group_ids` and `tags` combine when the rule names both (ADR-262 decision 10): `or` (a
    /// node inside one of the folders or carrying one of the tags) or `and` (both). Absent = `or`.
    #[serde(default)]
    pub join: crate::alerts::applies_to::Join,
    /// How the `tags` combine among themselves (ADR-267): `any` (a node carrying one of them) or
    /// `all` (a node carrying every one). Absent = `any`.
    #[serde(default)]
    pub tag_match: crate::alerts::applies_to::TagMatch,
    pub channel_ids: Vec<Uuid>,
    /// When the rule is open (ADR-262 decision 3). Absent = always.
    #[serde(default)]
    pub when: RuleWhen,
    /// The rule sends nowhere: while it is the first open rule that matches, an alert is held until
    /// another rule decides (ADR-262 decision 14). Its `channel_ids` are then not read. Absent =
    /// false.
    #[serde(default)]
    pub hold: bool,
    /// What the rule does while its hours are closed (ADR-266): `next_rule` passes the alert on to
    /// the rules below and the catch-all, `hold` keeps it back until a rule that sends opens. A
    /// rule that is always open never reads it. Absent = `next_rule`.
    #[serde(default)]
    pub when_closed: WhenClosed,
}

/// What a routing rule with hours does while they are closed (ADR-266 decision 1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WhenClosed {
    /// Passed over: the next open rule below it decides, or the catch-all (ADR-262 decision 14).
    #[default]
    NextRule,
    /// The alert is held here, and sent when a rule that sends opens if it is still open then.
    Hold,
}

impl WhenClosed {
    /// The stored flag (`routing_rules.hold_when_closed`).
    #[must_use]
    pub const fn is_hold(self) -> bool {
        matches!(self, Self::Hold)
    }

    /// Read the stored flag.
    #[must_use]
    pub const fn from_hold(hold: bool) -> Self {
        if hold {
            Self::Hold
        } else {
            Self::NextRule
        }
    }
}

/// When a new rule keeps an alert back instead of sending it (ADR-262 decision 14, ADR-266).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuleHolding {
    /// While its hours are open, the rule sends nowhere and holds (a holding rule).
    pub while_open: bool,
    /// What it does while its hours are closed.
    pub when_closed: WhenClosed,
}

/// What an edit of a routing rule writes (ADR-193). `None` keeps what the rule has: a client that
/// predates a field must not change it by saving (ADR-259 decision 9, ADR-262).
#[derive(Debug, Clone, Copy)]
pub struct RuleEdit<'a> {
    pub name: &'a str,
    pub severity: Option<Severity>,
    pub tags: Option<&'a [String]>,
    pub group_ids: Option<&'a [Uuid]>,
    pub join: Option<crate::alerts::applies_to::Join>,
    pub tag_match: Option<crate::alerts::applies_to::TagMatch>,
    pub channel_ids: &'a [Uuid],
    pub when: Option<&'a RuleWhen>,
    pub hold: Option<bool>,
    pub when_closed: Option<WhenClosed>,
}

/// Which nodes a new routing rule names (ADR-262 decisions 1 and 10, ADR-267).
#[derive(Debug, Clone, Copy)]
pub struct RuleTarget<'a> {
    pub tags: &'a [String],
    pub group_ids: &'a [Uuid],
    pub join: crate::alerts::applies_to::Join,
    pub tag_match: crate::alerts::applies_to::TagMatch,
}

#[cfg(test)]
impl<'a> RuleTarget<'a> {
    /// Folders or tags, the way every rule before ADR-262 decision 10 joined them.
    #[must_use]
    pub const fn or(tags: &'a [String], group_ids: &'a [Uuid]) -> Self {
        Self {
            tags,
            group_ids,
            join: crate::alerts::applies_to::Join::Or,
            tag_match: crate::alerts::applies_to::TagMatch::Any,
        }
    }
}

/// Whether a routing rule is open always, only inside its window, or only outside it
/// (ADR-262 decision 3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WhenMode {
    #[default]
    Always,
    During,
    Outside,
}

impl WhenMode {
    /// The stored number (`routing_rules.when_mode`).
    #[must_use]
    pub const fn as_i16(self) -> i16 {
        match self {
            Self::Always => 0,
            Self::During => 1,
            Self::Outside => 2,
        }
    }

    /// Read a stored number. Anything the CHECK would refuse (a hand edit, a newer core) reads as
    /// `Always`: a rule that sends too often is a nuisance, one that never sends is an outage
    /// nobody hears about.
    #[must_use]
    pub const fn from_i16(n: i16) -> Self {
        match n {
            1 => Self::During,
            2 => Self::Outside,
            _ => Self::Always,
        }
    }
}

/// When a routing rule is open: always, or inside / outside a weekly window read in the node's own
/// zone (ADR-262 decision 3). The window is ISO weekdays (1 = Monday .. 7 = Sunday) and minutes
/// after local midnight; a start later than the end spans midnight and belongs to the day it opens
/// on, and equal start and end means the whole of each listed day - the rules ADR-226's schedules
/// kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RuleWhen {
    #[serde(default)]
    pub mode: WhenMode,
    #[serde(default)]
    pub days: Vec<u8>,
    #[serde(default)]
    pub start_minute: u16,
    #[serde(default)]
    pub end_minute: u16,
}

impl RuleWhen {
    /// The window, ready to be asked about one local time.
    #[must_use]
    pub fn window(&self) -> crate::alerts::delivery_hours::Window {
        crate::alerts::delivery_hours::Window::from_parts(
            &self.days,
            self.start_minute,
            self.end_minute,
        )
    }

    /// Whether the rule is open at minute `minute` of ISO weekday `day`, local time.
    #[must_use]
    pub fn open_at(&self, day: u8, minute: u16) -> bool {
        match self.mode {
            WhenMode::Always => true,
            WhenMode::During => self.window().open_at(day, minute),
            WhenMode::Outside => !self.window().open_at(day, minute),
        }
    }
}

/// A rule's days as the column stores them: the ISO weekdays it names, in order, once each.
fn days_column(days: &[u8]) -> Vec<i16> {
    let mut out: Vec<i16> = days
        .iter()
        .filter(|d| (1..=7).contains(*d))
        .map(|d| i16::from(*d))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// A minute of the day as the column stores it, clamped to the day.
fn minute_column(minute: u16) -> i16 {
    i16::try_from(minute.min(1439)).unwrap_or(0)
}

/// Parse a severity DB token (None for NULL/unknown ⇒ matches all severities).
fn parse_severity(s: Option<String>) -> Option<Severity> {
    s.as_deref().and_then(Severity::from_token)
}

/// PostgreSQL-backed store for notification channels + routing rules.
pub struct NotificationRepo {
    pool: PgPool,
    cipher: EnvelopeCipher<Kek>,
}

impl NotificationRepo {
    /// Build the store, reusing the same KEK as the credential store.
    #[must_use]
    pub fn new(pool: PgPool, kek: Kek) -> Self {
        Self {
            pool,
            cipher: EnvelopeCipher::new(kek),
        }
    }

    // ── Channels ──────────────────────────────────────────────────────────────────────

    /// Channel metadata (no secrets).
    ///
    /// Carries the notification template (ADR-039) because it is not a secret and the editor would
    /// otherwise need a per-channel round trip — which would also mean a second read endpoint on
    /// the ledger for something the list already had to fetch a row for.
    pub async fn list_channels(&self) -> anyhow::Result<Vec<ChannelSummary>> {
        let rows = sqlx::query(
            "SELECT id, name, kind, enabled, subject_template, body_template, \
                    template_free_layout \
             FROM notification_channels ORDER BY created_at",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let kind: String = row.try_get("kind")?;
                Ok(ChannelSummary {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    kind: ChannelKind::from_token(&kind).unwrap_or(ChannelKind::Webhook),
                    enabled: row.try_get("enabled")?,
                    subject_template: row.try_get("subject_template")?,
                    body_template: row.try_get("body_template")?,
                    template_free_layout: row.try_get("template_free_layout")?,
                })
            })
            .collect()
    }

    /// Seal and store a new channel; returns its id. The config is encrypted before it
    /// touches the database and is never logged.
    pub async fn create_channel(&self, name: &str, config: &ChannelConfig) -> anyhow::Result<Uuid> {
        let plaintext = serde_json::to_vec(config)?;
        let sealed = self
            .cipher
            .seal(&plaintext)
            .map_err(|e| anyhow::anyhow!("seal channel config: {e}"))?;
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO notification_channels \
             (id, name, kind, enabled, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce) \
             VALUES ($1, $2, $3, true, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(name)
        .bind(config.kind().as_str())
        .bind_sealed(&sealed)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Enable/disable a channel. Returns whether a row changed.
    pub async fn set_channel_enabled(&self, id: Uuid, enabled: bool) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE notification_channels SET enabled = $2 WHERE id = $1")
            .bind(id)
            .bind(enabled)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Delete a channel (and drop it from any rule's channel list and from the catch-all). Returns
    /// whether removed.
    pub async fn delete_channel(&self, id: Uuid) -> anyhow::Result<bool> {
        sqlx::query("UPDATE routing_rules SET channel_ids = array_remove(channel_ids, $1)")
            .bind(id)
            .execute(&self.pool)
            .await?;
        // Left behind, the id would keep the catch-all "set" with nothing to send to, so an alert
        // whose rules are all closed would be routed to nobody instead of held (ADR-262).
        sqlx::query(
            "UPDATE app_settings SET catch_all_channel_ids = array_remove(catch_all_channel_ids, $1)",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        let res = sqlx::query("DELETE FROM notification_channels WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Replace a channel's template override. Returns whether a row changed.
    ///
    /// The pair is replaced wholesale, and `None` on a field restores the built-in format for it —
    /// the dialog owns both fields, so a partial update would leave whichever one the operator
    /// cleared silently in place.
    pub async fn set_channel_template(
        &self,
        id: Uuid,
        template: &ChannelTemplate,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE notification_channels \
             SET subject_template = $2, body_template = $3, template_free_layout = $4 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(template.subject.as_deref())
        .bind(template.body.as_deref())
        .bind(template.free_layout)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// All enabled channels with their config decrypted — core-side, for building the live
    /// delivery snapshot. Channels whose config fails to decrypt are skipped (logged).
    pub async fn list_open_channels(&self) -> anyhow::Result<Vec<OpenChannel>> {
        let rows = sqlx::query(
            "SELECT id, name, enabled, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce, \
                    subject_template, body_template, template_free_layout \
             FROM notification_channels WHERE enabled = true",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::new();
        for row in rows {
            match self.open_row(&row)? {
                Some(open) => out.push(open),
                None => {
                    let id: Uuid = row.try_get("id")?;
                    tracing::warn!(channel = %id, "notification channel config decrypt failed; skipping");
                }
            }
        }
        Ok(out)
    }

    /// One channel with its config decrypted, **enabled or not** - for the test send (ADR-192),
    /// which an operator uses before switching a channel on.
    ///
    /// `Ok(None)` = no such channel. A config that does not decrypt is an `Err`, not a `None`: the
    /// row exists, and answering 404 for it would send the operator looking for the wrong fault.
    pub async fn open_channel(&self, id: Uuid) -> anyhow::Result<Option<OpenChannel>> {
        let Some(row) = sqlx::query(
            "SELECT id, name, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce, \
                    subject_template, body_template, template_free_layout \
             FROM notification_channels WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        match self.open_row(&row)? {
            Some(open) => Ok(Some(open)),
            None => Err(anyhow::anyhow!(
                "notification channel {id}: config decrypt failed"
            )),
        }
    }

    /// Decrypt one `notification_channels` row. `Ok(None)` when the sealed config does not open or
    /// does not parse; the two callers disagree about what that means, so neither is decided here.
    fn open_row(&self, row: &sqlx::postgres::PgRow) -> anyhow::Result<Option<OpenChannel>> {
        let id: Uuid = row.try_get("id")?;
        let name: String = row.try_get("name")?;
        let template = ChannelTemplate {
            free_layout: row.try_get("template_free_layout")?,
            subject: row.try_get("subject_template")?,
            body: row.try_get("body_template")?,
        };
        let sealed = sealed_from_row(row)?;
        Ok(self
            .cipher
            .open(&sealed)
            .ok()
            .and_then(|pt| serde_json::from_slice::<ChannelConfig>(&pt).ok())
            .map(|config| OpenChannel {
                id,
                name,
                config,
                template,
            }))
    }

    // ── Routing rules ─────────────────────────────────────────────────────────────────

    /// All routing rules, in their order (ADR-262 decision 14): the first one that matches an
    /// alert decides where it goes, so this is the order the notifier walks.
    pub async fn list_rules(&self) -> anyhow::Result<Vec<RoutingRule>> {
        let rows = sqlx::query(
            "SELECT id, name, enabled, severity, tags, group_ids, join_and, tags_all, channel_ids, \
             when_mode, days, start_minute, end_minute, hold, hold_when_closed FROM routing_rules \
             ORDER BY position, created_at, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(RoutingRule {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    enabled: row.try_get("enabled")?,
                    severity: parse_severity(row.try_get("severity")?),
                    tags: row.try_get("tags")?,
                    group_ids: row.try_get("group_ids")?,
                    join: crate::alerts::applies_to::Join::from_and(row.try_get("join_and")?),
                    tag_match: crate::alerts::applies_to::TagMatch::from_all(
                        row.try_get("tags_all")?,
                    ),
                    channel_ids: row.try_get("channel_ids")?,
                    when: RuleWhen {
                        mode: WhenMode::from_i16(row.try_get("when_mode")?),
                        days: row
                            .try_get::<Vec<i16>, _>("days")?
                            .into_iter()
                            .filter_map(|d| u8::try_from(d).ok())
                            .collect(),
                        start_minute: u16::try_from(row.try_get::<i16, _>("start_minute")?)
                            .unwrap_or(0),
                        end_minute: u16::try_from(row.try_get::<i16, _>("end_minute")?)
                            .unwrap_or(0),
                    },
                    hold: row.try_get("hold")?,
                    when_closed: WhenClosed::from_hold(row.try_get("hold_when_closed")?),
                })
            })
            .collect()
    }

    /// Create a routing rule. `severity` None ⇒ matches all severities, otherwise that one and
    /// above; a target naming no tag
    /// and no folder ⇒ every node. `holding` says whether it keeps alerts back rather than
    /// sending them while open (ADR-262 decision 14) and while its hours are closed (ADR-266). It
    /// lists last: its position comes from a sequence.
    pub async fn create_rule(
        &self,
        name: &str,
        severity: Option<Severity>,
        target: &RuleTarget<'_>,
        channel_ids: &[Uuid],
        when: &RuleWhen,
        holding: RuleHolding,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO routing_rules (id, name, enabled, severity, tags, group_ids, join_and, \
             channel_ids, when_mode, days, start_minute, end_minute, hold, hold_when_closed, \
             tags_all) \
             VALUES ($1, $2, true, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(id)
        .bind(name)
        .bind(severity.map(|s| s.as_str()))
        .bind(target.tags)
        .bind(target.group_ids)
        .bind(target.join.is_and())
        .bind(channel_ids)
        .bind(when.mode.as_i16())
        .bind(days_column(&when.days))
        .bind(minute_column(when.start_minute))
        .bind(minute_column(when.end_minute))
        .bind(holding.while_open)
        .bind(holding.when_closed.is_hold())
        .bind(target.tag_match.is_all())
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Enable/disable a rule. Returns whether a row changed.
    pub async fn set_rule_enabled(&self, id: Uuid, enabled: bool) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE routing_rules SET enabled = $2 WHERE id = $1")
            .bind(id)
            .bind(enabled)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Replace a rule's name, severity filter, tags (ADR-259), folders (ADR-262) and channels
    /// (ADR-193). `enabled` is left alone: it
    /// has its own switch, and an edit that also re-enabled a rule the operator had parked would
    /// start paging without anyone asking for it. Returns whether a row changed.
    pub async fn update_rule(&self, id: Uuid, edit: &RuleEdit<'_>) -> anyhow::Result<bool> {
        let RuleEdit {
            name,
            severity,
            tags,
            group_ids,
            join,
            tag_match,
            channel_ids,
            when,
            hold,
            when_closed,
        } = *edit;
        // `None` keeps the stored tags and folders: a client that predates them must not widen a
        // rule to every node by saving it (ADR-259, ADR-262). The same for what a closed rule
        // does (ADR-266): a client that predates it must not stop a rule holding by saving it. And
        // for how its tags combine (ADR-267): an older client must not widen an "all" rule.
        let res = sqlx::query(
            "UPDATE routing_rules SET name = $2, severity = $3, tags = COALESCE($4, tags), \
             group_ids = COALESCE($5, group_ids), channel_ids = $6, \
             when_mode = COALESCE($7, when_mode), days = COALESCE($8, days), \
             start_minute = COALESCE($9, start_minute), end_minute = COALESCE($10, end_minute), \
             join_and = COALESCE($11, join_and), hold = COALESCE($12, hold), \
             hold_when_closed = COALESCE($13, hold_when_closed), \
             tags_all = COALESCE($14, tags_all) \
             WHERE id = $1",
        )
        .bind(id)
        .bind(name)
        .bind(severity.map(|s| s.as_str()))
        .bind(tags)
        .bind(group_ids)
        .bind(channel_ids)
        .bind(when.map(|w| w.mode.as_i16()))
        .bind(when.map(|w| days_column(&w.days)))
        .bind(when.map(|w| minute_column(w.start_minute)))
        .bind(when.map(|w| minute_column(w.end_minute)))
        .bind(join.map(crate::alerts::applies_to::Join::is_and))
        .bind(hold)
        .bind(when_closed.map(WhenClosed::is_hold))
        .bind(tag_match.map(crate::alerts::applies_to::TagMatch::is_all))
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// The channels an alert goes to when no rule that matches it is open (ADR-262 decision 4).
    /// Empty before the settings row exists and when none is set.
    pub async fn catch_all(&self) -> anyhow::Result<Vec<Uuid>> {
        let row = sqlx::query("SELECT catch_all_channel_ids FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await?;
        Ok(match row {
            Some(r) => r.try_get("catch_all_channel_ids")?,
            None => Vec::new(),
        })
    }

    /// Replace the catch-all's channels.
    pub async fn set_catch_all(&self, channel_ids: &[Uuid]) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, catch_all_channel_ids) VALUES (TRUE, $1) \
             ON CONFLICT (id) DO UPDATE SET catch_all_channel_ids = $1",
        )
        .bind(channel_ids)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Replace the order of the rules (ADR-262 decision 14). `ids` must name every stored rule
    /// exactly once; `Ok(false)` when it names a different set - a rule was added or deleted since
    /// the caller read the list - and nothing changed. The comparison and the write are one
    /// transaction under a lock on every row, so a delete cannot land between them. A create can,
    /// and is harmless: its sequence default is above the 1..n written here, so it lists last.
    pub async fn set_rule_order(&self, ids: &[Uuid]) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let mut stored: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM routing_rules FOR UPDATE")
            .fetch_all(&mut *tx)
            .await?;
        let mut asked = ids.to_vec();
        stored.sort_unstable();
        asked.sort_unstable();
        if stored != asked {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE routing_rules SET position = t.ord \
             FROM unnest($1::uuid[]) WITH ORDINALITY AS t(id, ord) \
             WHERE routing_rules.id = t.id",
        )
        .bind(ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Delete a rule. Returns whether a row was removed.
    pub async fn delete_rule(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM routing_rules WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printing_a_channel_shows_its_kind_and_no_secret() {
        for json in [
            r#"{"kind":"webhook","url":"https://hook.test/CANARY"}"#,
            r#"{"kind":"email","host":"h","from":"a","to":"b","user":"u","pass":"CANARY"}"#,
            r#"{"kind":"pagerduty","routing_key":"CANARY"}"#,
            r#"{"kind":"jsm","api_url":"https://api.test","api_key":"CANARY"}"#,
        ] {
            let cfg: ChannelConfig = serde_json::from_str(json).expect(json);
            let shown = format!("{cfg:?}");
            assert!(!shown.contains("CANARY"), "{shown}");
            assert!(shown.contains(&format!("{:?}", cfg.kind())), "{shown}");
        }
    }

    #[test]
    fn channel_config_webhook_round_trips_with_kind_tag() {
        let cfg = ChannelConfig::Webhook {
            url: "http://hook.test".to_owned(),
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"kind\":\"webhook\""));
        let back: ChannelConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(back.kind(), ChannelKind::Webhook);
    }

    #[test]
    fn channel_config_email_defaults_optional_fields() {
        // Only required fields present → optional port/user/pass default to None.
        let json = r#"{"kind":"email","host":"smtp.test","from":"a@test","to":"b@test"}"#;
        let cfg: ChannelConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.kind(), ChannelKind::Email);
        match cfg {
            ChannelConfig::Email { port, user, .. } => {
                assert!(port.is_none() && user.is_none());
            }
            _ => panic!("expected email"),
        }
    }

    #[test]
    fn channel_config_pagerduty_and_jsm_round_trip() {
        let pd = ChannelConfig::PagerDuty {
            routing_key: "rk".to_owned(),
            api_url: None,
        };
        let json = serde_json::to_string(&pd).unwrap();
        assert!(json.contains("\"kind\":\"pagerduty\""));
        let back: ChannelConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, pd);
        assert_eq!(back.kind(), ChannelKind::PagerDuty);

        // api_url is optional (defaults at the delivery layer, N-1 tolerant).
        let json = r#"{"kind":"pagerduty","routing_key":"rk"}"#;
        let cfg: ChannelConfig = serde_json::from_str(json).unwrap();
        assert!(matches!(
            cfg,
            ChannelConfig::PagerDuty { api_url: None, .. }
        ));

        let jsm = ChannelConfig::Jsm {
            api_url: "https://api.atlassian.com/jsm/ops/integration/v2".to_owned(),
            api_key: "key".to_owned(),
        };
        let json = serde_json::to_string(&jsm).unwrap();
        assert!(json.contains("\"kind\":\"jsm\""));
        let back: ChannelConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.kind(), ChannelKind::Jsm);

        assert_eq!(
            ChannelKind::from_token("pagerduty"),
            Some(ChannelKind::PagerDuty)
        );
        assert_eq!(ChannelKind::from_token("jsm"), Some(ChannelKind::Jsm));
        assert_eq!(ChannelKind::PagerDuty.as_str(), "pagerduty");
        assert_eq!(ChannelKind::Jsm.as_str(), "jsm");
    }

    #[test]
    fn severity_token_round_trip() {
        assert_eq!(
            parse_severity(Some("critical".to_owned())),
            Some(Severity::Critical)
        );
        assert_eq!(parse_severity(Some("bogus".to_owned())), None);
        assert_eq!(parse_severity(None), None);
        assert_eq!(Severity::Warning.as_str(), "warning");
    }

    // ── Database tests (ADR-114) ───────────────────────────────────────────────────────
    //
    // A channel's config is a secret (a webhook URL, an SMTP password, a PagerDuty routing key),
    // so the first thing these check is that it is not in the row. The rest is the enabled/deleted
    // arithmetic that decides whether a notification is delivered — where every mistake is silent
    // in one direction (nothing arrives) and loud in the other (it arrives from a channel the
    // operator switched off).

    fn a_webhook(url: &str) -> ChannelConfig {
        ChannelConfig::Webhook {
            url: url.to_owned(),
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_channels_config_is_sealed_and_never_comes_back_in_the_metadata(pool: sqlx::PgPool) {
        const SECRET: &str = "https://hooks.example.test/T000/B000/zzTOPSECRETzz";
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let id = repo
            .create_channel("Ops webhook", &a_webhook(SECRET))
            .await
            .expect("create");

        // Nothing on the row carries the URL in the clear. Read as text over every column the
        // table has, so a column added later that happens to hold it fails this rather than
        // shipping quietly.
        let dumped: String = sqlx::query_scalar(
            "SELECT string_agg(notification_channels::text, ' ') FROM notification_channels",
        )
        .fetch_one(&pool)
        .await
        .expect("dump");
        assert!(
            !dumped.contains("zzTOPSECRETzz"),
            "the channel config reached the database in the clear"
        );

        // The metadata list is what the API serves, and it carries no config at all — there is no
        // field on `ChannelSummary` for one, which is the point.
        let listed = repo.list_channels().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].name, "Ops webhook");
        assert_eq!(listed[0].kind, ChannelKind::Webhook);
        assert!(listed[0].enabled, "a new channel is enabled");
        assert_eq!(listed[0].subject_template, None);
        assert_eq!(listed[0].body_template, None);

        // …and the core-side read opens it again, which is what says the seal is reversible with
        // the same key rather than merely opaque.
        let open = repo.list_open_channels().await.expect("open");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, id);
        assert_eq!(open[0].config, a_webhook(SECRET));

        // The declared kind is stored beside the sealed blob, so the list can group and filter
        // without opening anything. It has to be the config's own kind, not a separate argument.
        let jsm = repo
            .create_channel(
                "JSM",
                &ChannelConfig::Jsm {
                    api_url: "https://api.atlassian.test/jsm".into(),
                    api_key: "GenieKey zzALSOSECRETzz".into(),
                },
            )
            .await
            .expect("create");
        let listed = repo.list_channels().await.expect("list");
        assert_eq!(
            listed.iter().map(|c| (c.id, c.kind)).collect::<Vec<_>>(),
            [(id, ChannelKind::Webhook), (jsm, ChannelKind::Jsm)],
            "ordered by created_at"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_switched_off_channel_is_still_listed_and_no_longer_delivers(pool: sqlx::PgPool) {
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let on = repo
            .create_channel("Stays on", &a_webhook("https://a.example.test/hook"))
            .await
            .expect("create");
        let off = repo
            .create_channel("Switched off", &a_webhook("https://b.example.test/hook"))
            .await
            .expect("create");

        assert!(repo.set_channel_enabled(off, false).await.expect("disable"));

        // The editor still shows it — an operator has to be able to switch it back on.
        let listed = repo.list_channels().await.expect("list");
        assert_eq!(
            listed.iter().map(|c| (c.id, c.enabled)).collect::<Vec<_>>(),
            [(on, true), (off, false)]
        );

        // The delivery snapshot does not. `WHERE enabled = true` is the only thing standing
        // between "switched off" and a notification arriving from it anyway.
        let open = repo.list_open_channels().await.expect("open");
        assert_eq!(open.iter().map(|c| c.id).collect::<Vec<_>>(), [on]);

        // …and back on again, because a switch that only travels one way is half a switch.
        assert!(repo.set_channel_enabled(off, true).await.expect("enable"));
        let open = repo.list_open_channels().await.expect("open");
        assert_eq!(open.iter().map(|c| c.id).collect::<Vec<_>>(), [on, off]);

        // An id that is not there reports it rather than reporting success.
        assert!(!repo
            .set_channel_enabled(Uuid::new_v4(), false)
            .await
            .expect("disable"));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn deleting_a_channel_takes_it_out_of_every_rule_that_named_it(pool: sqlx::PgPool) {
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let doomed = repo
            .create_channel("Doomed", &a_webhook("https://a.example.test/hook"))
            .await
            .expect("create");
        let kept = repo
            .create_channel("Kept", &a_webhook("https://b.example.test/hook"))
            .await
            .expect("create");
        let both = repo
            .create_rule(
                "Everything",
                None,
                &RuleTarget::or(&[], &[]),
                &[doomed, kept],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        let only_doomed = repo
            .create_rule(
                "Just the doomed one",
                Some(Severity::Critical),
                &RuleTarget::or(&[], &[]),
                &[doomed],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        repo.set_catch_all(&[doomed, kept])
            .await
            .expect("catch-all");

        assert!(repo.delete_channel(doomed).await.expect("delete"));

        // The catch-all is a third list naming channels (ADR-262). A deleted id left in it keeps it
        // "set" with nothing to send to, so an alert whose rules are closed goes nowhere instead of
        // being held.
        assert_eq!(repo.catch_all().await.expect("catch-all"), vec![kept]);

        // 🚨 This is two statements, and the first one is the one that matters. Without the
        // `array_remove` the rules keep an id that no longer names a channel, and the fan-out then
        // routes an alert to nothing — silently, because a missing channel is indistinguishable
        // from one that delivered.
        let rules = repo.list_rules().await.expect("rules");
        let by_id = |id: Uuid| rules.iter().find(|r| r.id == id).expect("rule");
        assert_eq!(by_id(both).channel_ids, vec![kept]);
        assert!(
            by_id(only_doomed).channel_ids.is_empty(),
            "a rule left pointing at a deleted channel: {:?}",
            by_id(only_doomed).channel_ids
        );

        // The rules themselves survive — deleting a channel is not deleting the routing an
        // operator built around it.
        assert_eq!(rules.len(), 2);
        assert_eq!(repo.list_channels().await.expect("list").len(), 1);
        assert!(!repo.delete_channel(doomed).await.expect("delete"));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_template_override_is_replaced_as_a_pair_not_merged(pool: sqlx::PgPool) {
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let id = repo
            .create_channel("Ops", &a_webhook("https://a.example.test/hook"))
            .await
            .expect("create");

        assert!(repo
            .set_channel_template(
                id,
                &ChannelTemplate {
                    free_layout: true,
                    subject: Some("[{{severity}}] {{node}}".into()),
                    body: Some("{{metric}} = {{value}}".into()),
                },
            )
            .await
            .expect("template"));
        let listed = repo.list_channels().await.expect("list");
        assert_eq!(
            listed[0].subject_template.as_deref(),
            Some("[{{severity}}] {{node}}")
        );
        // Free layout (ADR-199) is stored with the pair and read back by both readers.
        assert!(listed[0].template_free_layout);
        assert!(
            repo.list_open_channels().await.expect("open")[0]
                .template
                .free_layout
        );
        assert_eq!(
            listed[0].body_template.as_deref(),
            Some("{{metric}} = {{value}}")
        );

        // Clearing one field must clear it. The dialog owns both, so a partial update would leave
        // whichever one the operator cleared silently in place and the channel would keep sending
        // wording nobody could find in the editor.
        assert!(repo
            .set_channel_template(
                id,
                &ChannelTemplate {
                    free_layout: false,
                    subject: None,
                    body: Some("only the body now".into()),
                },
            )
            .await
            .expect("template"));
        let listed = repo.list_channels().await.expect("list");
        assert_eq!(listed[0].subject_template, None);
        assert_eq!(
            listed[0].body_template.as_deref(),
            Some("only the body now")
        );

        // The core-side read carries the same pair — the renderer reads it from there, not from
        // the metadata list, so the two must agree.
        let open = repo.list_open_channels().await.expect("open");
        assert_eq!(open[0].template.subject, None);
        assert_eq!(open[0].template.body.as_deref(), Some("only the body now"));
        assert!(!open[0].template.free_layout, "replaced with the pair");
        assert!(!listed[0].template_free_layout);

        assert!(!repo
            .set_channel_template(Uuid::new_v4(), &ChannelTemplate::default())
            .await
            .expect("template"));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_round_trips_including_the_severity_that_means_all(pool: sqlx::PgPool) {
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let a = repo
            .create_channel("A", &a_webhook("https://a.example.test/hook"))
            .await
            .expect("channel");
        let b = repo
            .create_channel("B", &a_webhook("https://b.example.test/hook"))
            .await
            .expect("channel");

        // `None` is stored as NULL and read back as `None`, which the fan-out reads as "any
        // severity". Storing a token for it instead would make the catch-all rule the one rule
        // that matches nothing after a vocabulary change.
        let catch_all = repo
            .create_rule(
                "Everything",
                None,
                &crate::alerts::notifications::RuleTarget::or(&[], &[]),
                &[a, b],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        let criticals = repo
            .create_rule(
                "Criticals only",
                Some(Severity::Critical),
                &RuleTarget::or(&[], &[]),
                &[b],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");

        let rules = repo.list_rules().await.expect("rules");
        assert_eq!(
            rules.iter().map(|r| r.id).collect::<Vec<_>>(),
            [catch_all, criticals],
            "ordered by created_at"
        );
        assert_eq!(rules[0].name, "Everything");
        assert_eq!(rules[0].severity, None);
        assert_eq!(rules[1].severity, Some(Severity::Critical));
        assert!(rules[0].enabled, "a new rule is enabled");

        // The channel list is an array column and it comes back as it was stored.
        //
        // ⚠️ This is a round-trip assertion and **not** an ordering contract, which the first
        // version of this comment claimed. `notify::matched` collects the ids into a
        // `BTreeSet`, so the array's order is discarded before anything is delivered —
        // checked, because a rationale nobody verified is the kind that outlives the code it
        // describes.
        assert_eq!(rules[0].channel_ids, vec![a, b]);
        assert_eq!(rules[1].channel_ids, vec![b]);

        // A rule may name no channel at all: that is how an operator parks one without deleting
        // the severity filter they tuned.
        let parked = repo
            .create_rule(
                "Parked",
                Some(Severity::Info),
                &RuleTarget::or(&[], &[]),
                &[],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        let rules = repo.list_rules().await.expect("rules");
        let last = rules
            .iter()
            .find(|r| r.id == parked)
            .expect("the parked rule");
        assert!(last.channel_ids.is_empty());
        assert_eq!(last.severity, Some(Severity::Info));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn switching_a_rule_off_and_deleting_it_each_say_whether_they_found_it(
        pool: sqlx::PgPool,
    ) {
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let channel = repo
            .create_channel("A", &a_webhook("https://a.example.test/hook"))
            .await
            .expect("channel");
        let rule = repo
            .create_rule(
                "Everything",
                None,
                &RuleTarget::or(&[], &[]),
                &[channel],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        let other = repo
            .create_rule(
                "Criticals",
                Some(Severity::Critical),
                &RuleTarget::or(&[], &[]),
                &[channel],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");

        assert!(repo.set_rule_enabled(rule, false).await.expect("disable"));
        let rules = repo.list_rules().await.expect("rules");
        assert_eq!(
            rules.iter().map(|r| (r.id, r.enabled)).collect::<Vec<_>>(),
            [(rule, false), (other, true)],
            "switching one rule off must not switch its neighbours off"
        );
        assert!(repo.set_rule_enabled(rule, true).await.expect("enable"));
        assert!(repo.list_rules().await.expect("rules")[0].enabled);

        // Both writes report whether they found the row — the API edge turns `false` into a 404,
        // so a statement that always claimed one would make editing a deleted rule look like it
        // worked.
        assert!(!repo
            .set_rule_enabled(Uuid::new_v4(), false)
            .await
            .expect("disable"));

        assert!(repo.delete_rule(rule).await.expect("delete"));
        assert_eq!(
            repo.list_rules()
                .await
                .expect("rules")
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            [other]
        );
        assert!(!repo.delete_rule(rule).await.expect("delete"));
        // …and deleting a rule leaves the channel it named alone. The cascade runs the other way
        // round only (`delete_channel` prunes the rules' arrays).
        assert_eq!(repo.list_channels().await.expect("channels").len(), 1);
    }

    /// ADR-266 decision 2: what a rule does while closed is stored, read back, kept by an edit that
    /// does not name it (a client that predates the field must not stop a rule holding by saving
    /// it), and changed by one that does.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_that_holds_while_closed_keeps_it_through_an_edit_that_omits_it(
        pool: sqlx::PgPool,
    ) {
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let jsm = repo
            .create_channel("JSM", &a_webhook("https://jsm.example.test/hook"))
            .await
            .expect("channel");
        let office = RuleWhen {
            mode: WhenMode::During,
            days: vec![1, 2, 3, 4, 5],
            start_minute: 8 * 60 + 30,
            end_minute: 17 * 60 + 20,
        };
        let held = repo
            .create_rule(
                "Critical 8x5x5",
                Some(Severity::Critical),
                &RuleTarget::or(&["8x5x5".to_owned()], &[]),
                &[jsm],
                &office,
                RuleHolding {
                    while_open: false,
                    when_closed: WhenClosed::Hold,
                },
            )
            .await
            .expect("rule");
        let plain = repo
            .create_rule(
                "Critical",
                Some(Severity::Critical),
                &RuleTarget::or(&[], &[]),
                &[jsm],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        let closed_of = |rules: &[RoutingRule], id: Uuid| {
            rules.iter().find(|r| r.id == id).expect("rule").when_closed
        };
        let rules = repo.list_rules().await.expect("rules");
        assert_eq!(closed_of(&rules, held), WhenClosed::Hold);
        assert_eq!(closed_of(&rules, plain), WhenClosed::NextRule);

        let edit = |when_closed| RuleEdit {
            name: "Critical 8x5x5",
            severity: Some(Severity::Critical),
            tags: None,
            group_ids: None,
            join: None,
            tag_match: None,
            channel_ids: &[],
            when: Some(&office),
            hold: None,
            when_closed,
        };
        // A whole `when` sent without `when_closed` keeps the hold.
        assert!(repo.update_rule(held, &edit(None)).await.expect("update"));
        assert_eq!(
            closed_of(&repo.list_rules().await.expect("rules"), held),
            WhenClosed::Hold
        );
        assert!(repo
            .update_rule(held, &edit(Some(WhenClosed::NextRule)))
            .await
            .expect("update"));
        assert_eq!(
            closed_of(&repo.list_rules().await.expect("rules"), held),
            WhenClosed::NextRule
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn editing_a_rule_replaces_what_it_matches_and_keeps_its_switch(pool: sqlx::PgPool) {
        let repo = NotificationRepo::new(pool.clone(), yagra_base::pgtest::kek());
        let a = repo
            .create_channel("A", &a_webhook("https://a.example.test/hook"))
            .await
            .expect("channel");
        let b = repo
            .create_channel("B", &a_webhook("https://b.example.test/hook"))
            .await
            .expect("channel");
        let rule = repo
            .create_rule(
                "Everything",
                None,
                &crate::alerts::notifications::RuleTarget::or(&[], &[]),
                &[a],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        let other = repo
            .create_rule(
                "Criticals",
                Some(Severity::Critical),
                &RuleTarget::or(&[], &[]),
                &[a],
                &RuleWhen::default(),
                RuleHolding::default(),
            )
            .await
            .expect("rule");
        assert!(repo.set_rule_enabled(rule, false).await.expect("disable"));

        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Warnings",
                    severity: Some(Severity::Warning),
                    tags: None,
                    group_ids: None,
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        let rules = repo.list_rules().await.expect("rules");
        let edited = rules
            .iter()
            .find(|r| r.id == rule)
            .expect("the edited rule");
        assert_eq!(edited.name, "Warnings");
        assert_eq!(edited.severity, Some(Severity::Warning));
        assert_eq!(edited.channel_ids, vec![b]);
        // A parked rule stays parked: an edit that switched it back on would start paging.
        assert!(!edited.enabled);
        let untouched = rules
            .iter()
            .find(|r| r.id == other)
            .expect("the other rule");
        assert_eq!(untouched.name, "Criticals");
        assert_eq!(untouched.channel_ids, vec![a]);

        // Back to "any severity" is a real edit, not a no-op.
        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Warnings",
                    severity: None,
                    tags: None,
                    group_ids: None,
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        let rules = repo.list_rules().await.expect("rules");
        assert_eq!(
            rules.iter().find(|r| r.id == rule).expect("rule").severity,
            None
        );
        assert!(
            rules.iter().all(|r| r.tags.is_empty()),
            "a rule nobody gave tags to reads back as every node"
        );

        // Tags are stored as written (ADR-259); an edit that does not name them keeps them, since
        // a client that predates the field would otherwise widen the rule to every node by saving
        // it; an empty list is a real edit back to every node.
        let tags = vec!["TeamA".to_owned(), "spare parts".to_owned()];
        let tags_of = |rules: &[RoutingRule]| {
            rules
                .iter()
                .find(|r| r.id == rule)
                .expect("rule")
                .tags
                .clone()
        };
        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Warnings",
                    severity: None,
                    tags: Some(&tags),
                    group_ids: None,
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        assert_eq!(tags_of(&repo.list_rules().await.expect("rules")), tags);
        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Renamed",
                    severity: None,
                    tags: None,
                    group_ids: None,
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        assert_eq!(tags_of(&repo.list_rules().await.expect("rules")), tags);
        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Renamed",
                    severity: None,
                    tags: Some(&[]),
                    group_ids: None,
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        assert!(tags_of(&repo.list_rules().await.expect("rules")).is_empty());

        // Folders behave as tags do (ADR-262): stored as written, kept by an edit that does not
        // name them, cleared by an empty list.
        let folders = vec![Uuid::new_v4(), Uuid::new_v4()];
        let folders_of = |rules: &[RoutingRule]| {
            rules
                .iter()
                .find(|r| r.id == rule)
                .expect("rule")
                .group_ids
                .clone()
        };
        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Renamed",
                    severity: None,
                    tags: None,
                    group_ids: Some(&folders),
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        assert_eq!(
            folders_of(&repo.list_rules().await.expect("rules")),
            folders
        );
        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Renamed",
                    severity: None,
                    tags: None,
                    group_ids: None,
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        assert_eq!(
            folders_of(&repo.list_rules().await.expect("rules")),
            folders
        );
        assert!(repo
            .update_rule(
                rule,
                &RuleEdit {
                    name: "Renamed",
                    severity: None,
                    tags: None,
                    group_ids: Some(&[]),
                    join: None,
                    tag_match: None,
                    channel_ids: &[b],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
        assert!(folders_of(&repo.list_rules().await.expect("rules")).is_empty());

        // The API edge turns `false` into a 404.
        assert!(!repo
            .update_rule(
                Uuid::new_v4(),
                &RuleEdit {
                    name: "Nobody",
                    severity: None,
                    tags: None,
                    group_ids: None,
                    join: None,
                    tag_match: None,
                    channel_ids: &[a],
                    when: None,
                    hold: None,
                    when_closed: None,
                }
            )
            .await
            .expect("update"));
    }
}
