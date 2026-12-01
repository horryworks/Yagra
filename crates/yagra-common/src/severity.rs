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

    /// Whether a notification routing rule naming `self` takes an alert of `alert` severity: a
    /// rule takes its own severity **and every one above it** (ADR-277 Inc.2 decision 12, user
    /// decision). A `Warning` rule takes warning, critical and unreachable; an `Unreachable` rule
    /// takes node-down alone; an `Info` rule takes everything, the same as naming none.
    ///
    /// ⚠️ Rules are first-match (ADR-262 decision 14), so a lower rule placed above a higher one
    /// whose nodes it shares takes the higher one's alerts first. `alerts/rule_time.rs::taken_first`
    /// finds those pairs and the rule list marks them.
    ///
    /// The one place this is decided: delivery, the held-notification release and the coverage
    /// preview all ask it, so the three cannot disagree about where an alert goes.
    #[must_use]
    pub const fn routes_to(&self, alert: Severity) -> bool {
        // `as u8` follows the declaration order, which is the rank (`ALL` pins it).
        alert as u8 >= *self as u8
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
    fn a_rule_takes_its_severity_and_every_one_above_it() {
        // ADR-277 Inc.2 decision 12. Written out pair by pair rather than as `a >= r`, which
        // would only restate the implementation.
        let takes = |rule: Severity| -> Vec<&str> {
            Severity::ALL
                .into_iter()
                .filter(|a| rule.routes_to(*a))
                .map(|a| a.as_str())
                .collect()
        };
        assert_eq!(takes(Severity::Unreachable), ["unreachable"]);
        assert_eq!(takes(Severity::Critical), ["critical", "unreachable"]);
        assert_eq!(
            takes(Severity::Warning),
            ["warning", "critical", "unreachable"]
        );
        assert_eq!(
            takes(Severity::Info),
            ["info", "warning", "critical", "unreachable"]
        );
    }

    /// Core and the WebUI's routing filter (`web/src/pages/ruleSeverity.ts::ruleTakes`) answer
    /// one case table, so the list's "which rules take a critical alert" cannot drift from where
    /// the notifier sends one. A new case goes in the JSON, never in one test.
    #[test]
    fn routes_to_answers_the_case_table_the_webui_filter_shares() {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../web/src/pages/fixtures/ruleSeverity.cases.json"),
        )
        .expect("web/src/pages/fixtures/ruleSeverity.cases.json");
        let doc: serde_json::Value = serde_json::from_str(&text).expect("the case table is JSON");
        let cases = doc["cases"].as_array().expect("a `cases` array");
        assert!(cases.len() >= 20, "only {} cases were read", cases.len());
        for c in cases {
            let alert = Severity::from_token(c["alert"].as_str().expect("an alert token"))
                .expect("a known alert severity");
            let takes = c["takes"].as_bool().expect("`takes` is a bool");
            let answer = match c["rule"].as_str() {
                None => true,
                Some(t) => Severity::from_token(t)
                    .expect("a known rule severity")
                    .routes_to(alert),
            };
            assert_eq!(answer, takes, "{c}");
        }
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
