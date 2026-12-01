// SPDX-License-Identifier: AGPL-3.0-only
//! Alert severity.
//!
//! Severity is *ordered* — `Info < Warning < Critical < Unreachable` — so callers can compare,
//! take the max across grouped alerts, or filter "at least Warning". Kept distinct
//! from [`crate::state::NodeState`]: a state machine drives *what* a node is doing;
//! severity ranks *how bad* a resulting alert is.
//!
//! `Unreachable` is the top (ADR-277, user decision 2026-12-01): a node that does not answer at
//! all. Only the liveness alert carries it ([`crate::state::NodeState::severity`]); a threshold
//! has two levels and can never produce it.

use serde::{Deserialize, Serialize};
use std::fmt;

/// How serious an alert is. Variants are declared low → high so the derived
/// `Ord` ranks `Unreachable` above `Critical` above `Warning` above `Info`.
///
/// 🚨 **A new variant goes at the end only if it is the new top.** The order is the ranking, the
/// OpenAPI enum lists the variants in this order, and the WebUI's `SEVERITIES` array mirrors it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Informational — noteworthy but not a problem.
    Info,
    /// Warning — degraded or approaching a threshold.
    Warning,
    /// Critical — a hard failure or breached critical threshold.
    Critical,
    /// Unreachable — the node does not answer at all (its liveness check failed, ADR-277).
    Unreachable,
}

impl Severity {
    /// Every severity, low → high.
    ///
    /// ⚠️ The length is part of the type, so forgetting a new variant here still compiles and
    /// `from_token` then never parses it. `all_lists_every_variant_in_rank_order` pins the list.
    pub const ALL: [Severity; 4] = [
        Severity::Info,
        Severity::Warning,
        Severity::Critical,
        Severity::Unreachable,
    ];

    /// Stable lowercase string for labels, API payloads, and logs.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
            Severity::Unreachable => "unreachable",
        }
    }

    /// Whether a notification routing rule naming `self` takes an alert of `alert` severity
    /// (ADR-277 decision 3, user decision).
    ///
    /// A rule takes its own severity, and a `Critical` rule also takes `Unreachable`: before
    /// ADR-277 a node that stopped answering raised a `Critical` alert, so every "critical goes to
    /// PagerDuty" rule written until then was written to page for it. An `Unreachable` rule takes
    /// only `Unreachable`, so an operator who wants node-down somewhere else puts that rule above
    /// the critical one (rules are first-match). `Warning` and `Info` take only themselves.
    ///
    /// The one place this is decided: delivery, the held-notification release and the coverage
    /// preview all ask it, so the three cannot disagree about where an alert goes.
    #[must_use]
    pub const fn routes_to(&self, alert: Severity) -> bool {
        match self {
            Severity::Critical => matches!(alert, Severity::Critical | Severity::Unreachable),
            Severity::Info => matches!(alert, Severity::Info),
            Severity::Warning => matches!(alert, Severity::Warning),
            Severity::Unreachable => matches!(alert, Severity::Unreachable),
        }
    }

    /// The inverse of [`Self::as_str`]: an exact token, or `None`.
    ///
    /// Callers differ in what an unrecognised token means — a stored value degrades, an operator's
    /// input is rejected — so this answers only "is it one of ours" and leaves that decision where
    /// it belongs. What it removes is the *token list* being written out again at each of those
    /// sites, which is the part that drifts.
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_lists_every_variant_in_rank_order() {
        // The pinned list `ALL` cannot pin by itself: a variant missing from it compiles, and the
        // round-trip test below only walks `ALL`. Written out once, by hand, on purpose.
        assert_eq!(
            Severity::ALL.map(|s| s.as_str()),
            ["info", "warning", "critical", "unreachable"]
        );
        for pair in Severity::ALL.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{:?} must rank below {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn unreachable_is_the_top_severity() {
        // ADR-277 decision 1 (user): Unreachable > Critical > Warning > Info.
        assert!(Severity::Unreachable > Severity::Critical);
        assert_eq!(Severity::ALL.into_iter().max(), Some(Severity::Unreachable));
    }

    #[test]
    fn a_critical_rule_also_takes_unreachable_and_nothing_else_widens() {
        // Accepted side first: a `routes_to` that refused everything would pass the refusals.
        assert!(Severity::Critical.routes_to(Severity::Critical));
        assert!(Severity::Critical.routes_to(Severity::Unreachable));
        assert!(Severity::Unreachable.routes_to(Severity::Unreachable));
        assert!(Severity::Warning.routes_to(Severity::Warning));
        assert!(Severity::Info.routes_to(Severity::Info));
        // An unreachable rule is narrow, and nothing below critical reaches up or down.
        assert!(!Severity::Unreachable.routes_to(Severity::Critical));
        assert!(!Severity::Critical.routes_to(Severity::Warning));
        assert!(!Severity::Warning.routes_to(Severity::Critical));
        assert!(!Severity::Warning.routes_to(Severity::Unreachable));
        assert!(!Severity::Info.routes_to(Severity::Warning));
    }

    #[test]
    fn severity_orders_low_to_high() {
        assert!(Severity::Info < Severity::Warning);
        assert!(Severity::Warning < Severity::Critical);
        assert!(Severity::Critical < Severity::Unreachable);
        // `max` is how grouped alerts roll up to a single headline severity.
        assert_eq!(
            [Severity::Info, Severity::Critical, Severity::Warning]
                .into_iter()
                .max(),
            Some(Severity::Critical)
        );
    }

    #[test]
    fn severity_serializes_as_stable_lowercase() {
        assert_eq!(
            serde_json::to_string(&Severity::Critical).unwrap(),
            "\"critical\""
        );
        assert_eq!(Severity::Warning.to_string(), "warning");
    }

    #[test]
    fn every_variant_round_trips_through_its_token_and_through_serde() {
        // `as_str` and serde's `rename_all` are two spellings of the same tokens; the DB columns
        // and the API payloads use one each, so they have to agree.
        for s in Severity::ALL {
            assert_eq!(Severity::from_token(s.as_str()), Some(s));
            assert_eq!(
                serde_json::to_string(&s).unwrap(),
                format!("\"{}\"", s.as_str())
            );
        }
        assert_eq!(Severity::from_token("nope"), None);
        // Exact match only — normalizing is the caller's decision, not this function's.
        assert_eq!(Severity::from_token("Critical"), None);
    }
}
