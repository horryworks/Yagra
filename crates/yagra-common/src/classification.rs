// SPDX-License-Identifier: AGPL-3.0-only
//! Device classification rules: map a discovered device's SNMP signature to a device
//! profile.
//!
//! Discovery probes each device for `sysObjectID` (the vendor-assigned enterprise OID that
//! authoritatively identifies device type) and the free-form `sysDescr`. A
//! [`ClassificationRule`] maps such a signature to the [`ProfileId`](crate::ids::ProfileId)
//! to suggest on import. Rules are persisted (operator-editable) so new device types are
//! added as data, not code; the [`builtin_classification_rules`] below are only the seed.
//!
//! A rule matches when *all* its present matchers match (a `sysObjectID` prefix AND/or a
//! `sysDescr` regex), so one rule can mean "this vendor AND this NOS". Prefix-bearing rules
//! outrank `sysDescr`-only rules; within that, ascending `priority` wins (the first match).
//! Device-supplied strings are untrusted — matching is read-only and never executes them.

use crate::collection::HPE_PROVISION_PROFILE;
use crate::ids::ProfileId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A persisted rule mapping a device signature to a profile. At least one of
/// `sysobjectid_prefix` / `sysdescr_regex` is set (the DB enforces this with a CHECK).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ClassificationRule {
    /// Stable identity.
    pub id: Uuid,
    /// Evaluation order: ascending, lowest first. Most-specific rules get lower numbers.
    pub priority: i32,
    /// Match when the device's `sysObjectID` starts with this dotted-OID prefix
    /// (e.g. `1.3.6.1.4.1.9.` for Cisco). Authoritative — preferred over `sysDescr`.
    pub sysobjectid_prefix: Option<String>,
    /// Match when the device's `sysDescr` matches this regular expression — a fallback for
    /// devices whose `sysObjectID` isn't covered by a prefix rule.
    pub sysdescr_regex: Option<String>,
    /// The profile to suggest when this rule matches.
    pub profile_id: ProfileId,
    /// Optional vendor/model to pre-fill on the import row (overrides the `sysDescr`
    /// heuristic when set). Descriptive metadata only — never a TSDB label.
    pub vendor: Option<String>,
    /// See `vendor`.
    pub model: Option<String>,
    /// Disabled rules are skipped during classification.
    pub enabled: bool,
}

/// A built-in classification rule, keyed to a built-in profile by name (its stable id is
/// resolved at seed time). Ships the vendor knowledge as seed data; operators extend the
/// set via the persisted [`ClassificationRule`] table without a code change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinClassificationRule {
    pub priority: i32,
    pub sysobjectid_prefix: Option<&'static str>,
    pub sysdescr_regex: Option<&'static str>,
    /// Name of the built-in profile this rule suggests (see [`builtin_profiles`]).
    ///
    /// [`builtin_profiles`]: crate::collection::builtin_profiles
    pub profile_name: &'static str,
    pub vendor: Option<&'static str>,
    pub model: Option<&'static str>,
}

/// The built-in classification rules shipped with Yagra (seeded on startup).
///
/// Rules split a vendor into its NOS/role profiles by combining matchers: a `sysObjectID`
/// **prefix** guards the vendor and a `sysDescr` **regex** AND-ed with it discriminates the
/// NOS/role (the [`Classifier`](crate::classification) requires *all* present matchers to
/// match). Prefix-bearing rules always outrank `sysDescr`-only rules; within that, lower
/// `priority` wins, so Cisco's NX-OS/ASA/IOS-XR/router rules precede the prefix-only Catalyst
/// catch-all. Every `profile_name` must be one of [`builtin_profiles`]. A device that answered
/// SNMP but matched nothing falls back to "Generic SNMP" at the call site. Operators extend
/// this set via the persisted `classification_rules` table without a code change.
///
/// [`builtin_profiles`]: crate::collection::builtin_profiles
#[must_use]
pub fn builtin_classification_rules() -> Vec<BuiltinClassificationRule> {
    // (priority, sysObjectID prefix, sysDescr regex, profile name, vendor). Either matcher may
    // be None, but not both. Enterprise prefixes are IANA-assigned (1.3.6.1.4.1.<n>) and end in
    // '.' so they can't partial-match a longer enterprise number.
    type Row = (
        i32,
        Option<&'static str>,
        Option<&'static str>,
        &'static str,
        Option<&'static str>,
    );
    const RULES: &[Row] = &[
        // ── Cisco: one vendor prefix (9.), NOS/role discriminated by sysDescr (AND), catch-all last ──
        (
            10,
            Some("1.3.6.1.4.1.9.12.3."),
            None,
            "Cisco Nexus switch (NX-OS)",
            Some("Cisco"),
        ),
        (
            20,
            Some("1.3.6.1.4.1.9."),
            Some("(?i)nx-?os|nexus"),
            "Cisco Nexus switch (NX-OS)",
            Some("Cisco"),
        ),
        (
            30,
            Some("1.3.6.1.4.1.9."),
            Some(r"(?i)adaptive security|\bASA\b"),
            "Cisco ASA firewall",
            Some("Cisco"),
        ),
        (
            40,
            Some("1.3.6.1.4.1.9."),
            Some("(?i)ios[ -]?xr"),
            "Cisco IOS-XR router",
            Some("Cisco"),
        ),
        // FTD sorts ahead of the ASA rule (25 < 30): an FTD's sysDescr also carries
        // "ASA Version 9.x", so at 50 the ASA rule claimed every FTD (ADR-140). The pattern names
        // "Threat Defense" rather than "firepower", which an ASA on Firepower hardware may carry.
        // ⚠️ Changing a shipped row needs migration 0114 on running deployments.
        (
            25,
            Some("1.3.6.1.4.1.9."),
            Some(r"(?i)firepower threat defense|\bFTD\b"),
            "Cisco Firepower (FTD)",
            Some("Cisco"),
        ),
        // An AireOS controller's entire sysDescr is "Cisco Controller", a Cisco Business Wireless
        // master AP says "Cisco Business Wireless", and a Catalyst 9800 says "C9800 Software"
        // (ADR-140).
        (
            60,
            Some("1.3.6.1.4.1.9."),
            Some(
                r"(?i)wireless lan controller|\bWLC\b|air-ct|cisco controller|cisco business wireless|\bc9800\b",
            ),
            "Cisco wireless controller",
            Some("Cisco"),
        ),
        // The model number follows the family name directly — "ASR1000 Software", "ASR920
        // Software" — so `\bASR\b` never matched one, and the Catalyst 8000 edge routers say
        // "c8000be" / "c8000aep" (ADR-140). IOS-XR ASRs were already claimed at priority 40.
        (
            70,
            Some("1.3.6.1.4.1.9."),
            Some(r"(?i)\bISR|\bASR|ios[ -]?xe.*router|\bc8000"),
            "Cisco IOS/IOS-XE router",
            Some("Cisco"),
        ),
        (
            80,
            Some("1.3.6.1.4.1.9."),
            None,
            "Cisco Catalyst switch (IOS/IOS-XE)",
            Some("Cisco"),
        ),
        // ── Juniper: role split on sysDescr, EX/QFX catch-all ──
        // Junos puts the model straight into sysDescr — "srx100h2 internet router", "vmx internet
        // router", "mx480" — so a pattern ending in `\b` missed every numbered model and every
        // virtual one (ADR-140).
        (
            100,
            Some("1.3.6.1.4.1.2636."),
            Some(r"(?i)\bv?srx"),
            "Juniper SRX firewall",
            Some("Juniper"),
        ),
        (
            110,
            Some("1.3.6.1.4.1.2636."),
            Some(r"(?i)\bv?mx(\d|\b)|\bptx"),
            "Juniper MX router",
            Some("Juniper"),
        ),
        (
            120,
            Some("1.3.6.1.4.1.2636."),
            None,
            "Juniper EX/QFX switch",
            Some("Juniper"),
        ),
        // ── Huawei: role split, CloudEngine switch catch-all ──
        (
            140,
            Some("1.3.6.1.4.1.2011."),
            Some("(?i)usg|firewall"),
            "Huawei USG firewall",
            Some("Huawei"),
        ),
        // An NE8000 says "NetEngine 8000", which `\bne\d` does not match (ADR-140).
        (
            150,
            Some("1.3.6.1.4.1.2011."),
            Some(r"(?i)\bne\d|\bar\d|router|netengine"),
            "Huawei NE/AR router",
            Some("Huawei"),
        ),
        (
            160,
            Some("1.3.6.1.4.1.2011."),
            None,
            "Huawei CloudEngine switch",
            Some("Huawei"),
        ),
        // ── Single-line vendors (prefix only) ──
        (
            200,
            Some("1.3.6.1.4.1.12356."),
            None,
            "Fortinet FortiGate",
            Some("Fortinet"),
        ),
        (
            210,
            Some("1.3.6.1.4.1.30065."),
            None,
            "Arista EOS switch",
            Some("Arista"),
        ),
        (
            220,
            Some("1.3.6.1.4.1.14988."),
            None,
            "MikroTik RouterOS",
            Some("MikroTik"),
        ),
        (
            230,
            Some("1.3.6.1.4.1.25461."),
            None,
            "Palo Alto PAN-OS firewall",
            Some("Palo Alto"),
        ),
        (
            240,
            Some("1.3.6.1.4.1.2620."),
            None,
            "Check Point firewall",
            Some("Check Point"),
        ),
        (
            250,
            Some("1.3.6.1.4.1.3375."),
            None,
            "F5 BIG-IP",
            Some("F5"),
        ),
        (
            260,
            Some("1.3.6.1.4.1.5951."),
            None,
            "Citrix ADC (NetScaler)",
            Some("Citrix"),
        ),
        // 14823 is Aruba Networks' own enterprise number, which its mobility controllers and
        // Instant APs answer under. Aruba's switches do not: ArubaOS-Switch is HP's 11. and
        // ArubaOS-CX is 47196. (appended below). Until ADR-140 this row said "Aruba/HPE switch".
        (
            270,
            Some("1.3.6.1.4.1.14823."),
            None,
            "Aruba wireless controller",
            Some("Aruba"),
        ),
        (
            280,
            Some("1.3.6.1.4.1.25506."),
            None,
            "Aruba/HPE switch",
            Some("HPE"),
        ),
        (
            290,
            Some("1.3.6.1.4.1.674."),
            None,
            "Dell switch",
            Some("Dell"),
        ),
        (
            300,
            Some("1.3.6.1.4.1.1916."),
            None,
            "Extreme EXOS switch",
            Some("Extreme Networks"),
        ),
        (
            310,
            Some("1.3.6.1.4.1.1991."),
            None,
            "Brocade / Ruckus switch",
            Some("Brocade"),
        ),
        // 25053 is Ruckus Wireless: ZoneDirector, Unleashed and SmartZone. The ICX switches answer
        // under Foundry's 1991. (the row above). Until ADR-140 this row said "Brocade / Ruckus switch".
        (
            320,
            Some("1.3.6.1.4.1.25053."),
            None,
            "Ruckus wireless controller",
            Some("Ruckus"),
        ),
        (
            330,
            Some("1.3.6.1.4.1.6527."),
            None,
            "Nokia SR router",
            Some("Nokia"),
        ),
        // 6486 is Alcatel-Lucent Enterprise — the OmniSwitch line and the OmniAccess WLAN
        // controllers (the longer prefix appended below). Nokia's SR routers are 6527. above.
        // Until ADR-140 this row said "Nokia SR router".
        (
            340,
            Some("1.3.6.1.4.1.6486."),
            None,
            "Alcatel-Lucent OmniSwitch",
            Some("Alcatel-Lucent"),
        ),
        (
            350,
            Some("1.3.6.1.4.1.41112."),
            None,
            "Ubiquiti switch/AP",
            Some("Ubiquiti"),
        ),
        (
            360,
            Some("1.3.6.1.4.1.890."),
            None,
            "Zyxel switch",
            Some("Zyxel"),
        ),
        (
            370,
            Some("1.3.6.1.4.1.4526."),
            None,
            "NETGEAR switch",
            Some("NETGEAR"),
        ),
        (
            380,
            Some("1.3.6.1.4.1.171."),
            None,
            "D-Link switch",
            Some("D-Link"),
        ),
        (
            390,
            Some("1.3.6.1.4.1.11863."),
            None,
            "TP-Link switch",
            Some("TP-Link"),
        ),
        (
            400,
            Some("1.3.6.1.4.1.6876."),
            None,
            "VMware ESXi host",
            Some("VMware"),
        ),
        (
            410,
            Some("1.3.6.1.4.1.6574."),
            None,
            "Synology NAS",
            Some("Synology"),
        ),
        (
            420,
            Some("1.3.6.1.4.1.24681."),
            None,
            "QNAP NAS",
            Some("QNAP"),
        ),
        (
            430,
            Some("1.3.6.1.4.1.789."),
            None,
            "NetApp / generic storage",
            Some("NetApp"),
        ),
        (440, Some("1.3.6.1.4.1.318."), None, "APC UPS", Some("APC")),
        (
            450,
            Some("1.3.6.1.4.1.311."),
            None,
            "Windows server",
            Some("Microsoft"),
        ),
        (
            460,
            Some("1.3.6.1.4.1.8072."),
            None,
            "Linux server (Net-SNMP)",
            Some("Linux"),
        ),
        (
            470,
            Some("1.3.6.1.4.1.2021."),
            None,
            "Linux server (Net-SNMP)",
            Some("Linux"),
        ),
        // ── sysDescr-only fallbacks (evaluated after every prefix rule) ──
        (
            600,
            None,
            Some(r"(?i)\bups\b|battery system"),
            "Generic UPS (RFC1628)",
            None,
        ),
        (
            610,
            None,
            Some("(?i)printer|jetdirect|laserjet"),
            "Network printer",
            None,
        ),
        (
            620,
            None,
            Some("(?i)vmware|esxi"),
            "VMware ESXi host",
            Some("VMware"),
        ),
        (
            630,
            None,
            Some("(?i)windows|microsoft"),
            "Windows server",
            Some("Microsoft"),
        ),
        (
            640,
            None,
            Some(r"(?i)net-snmp|\blinux\b"),
            "Linux server (Net-SNMP)",
            Some("Linux"),
        ),
        (
            650,
            None,
            Some("(?i)juniper|junos"),
            "Juniper EX/QFX switch",
            Some("Juniper"),
        ),
        (
            660,
            None,
            Some("(?i)cisco"),
            "Cisco Catalyst switch (IOS/IOS-XE)",
            Some("Cisco"),
        ),
        // ── Appended post-redesign — kept at array end on purpose ──
        // Seed ids are Uuid::from_u128(BASE + index); inserting mid-array would shift later rule
        // ids and duplicate their rows on reseed. The classifier sorts by `priority`, so array
        // position is irrelevant to evaluation — these slot in by their priority numbers below.
        //
        // Huawei wireless controller (AC/AirEngine): vendor prefix 2011. AND an AC sysDescr, at
        // priority 145 — between USG (140) and the NE/AR router (150) / CloudEngine catch-all (160).
        (
            145,
            Some("1.3.6.1.4.1.2011."),
            Some(r"(?i)airengine|wlan ac|\bac6\d{3}\b|\bwac\b"),
            "Huawei wireless controller",
            Some("Huawei"),
        ),
        // A10 Networks Thunder/AX ADC — single enterprise prefix (PEN 22610), priority 265
        // (alongside the other load balancers F5 250 / Citrix 260).
        (
            265,
            Some("1.3.6.1.4.1.22610."),
            None,
            "A10 Thunder ADC",
            Some("A10 Networks"),
        ),
        // Cisco Meraki (cloud-managed): one enterprise prefix (29671), split MX (security
        // appliance → firewall) vs MS (switch) on the model token in sysDescr (e.g. "Meraki
        // MX67", "Meraki MS220-8P"). No prefix-only catch-all on purpose: other Meraki lines
        // (MR APs, MV cameras) shouldn't fall into MX/MS — they drop to "Generic SNMP" instead.
        (
            480,
            Some("1.3.6.1.4.1.29671."),
            Some(r"(?i)\bMX\d"),
            "Cisco Meraki MX",
            Some("Cisco Meraki"),
        ),
        (
            485,
            Some("1.3.6.1.4.1.29671."),
            Some(r"(?i)\bMS\d"),
            "Cisco Meraki MS switch",
            Some("Cisco Meraki"),
        ),
        // ── ADR-140: gaps found by replaying LibreNMS's 182 test devices ──
        // Each row names the recording that proves it; `yagra-core`'s classifier test replays them.
        //
        // ArubaOS-CX answers under HPE Aruba Networking's 47196, not 14823 (arubaos-cx ×6).
        (
            275,
            Some("1.3.6.1.4.1.47196."),
            None,
            "Aruba/HPE switch",
            Some("Aruba"),
        ),
        // Dell Networking OS (the Force10 line) answers under 6027, not 674 (dnos ×6).
        (
            295,
            Some("1.3.6.1.4.1.6027."),
            None,
            "Dell switch",
            Some("Dell"),
        ),
        // A Dell PowerConnect W controller is an Aruba OEM running ArubaOS under Dell's number
        // (arubaos_powerconnect). 285 sorts it ahead of the 674. Dell-switch catch-all at 290.
        (
            285,
            Some("1.3.6.1.4.1.674.10895."),
            Some(r"(?i)arubaos"),
            "Aruba wireless controller",
            Some("Dell"),
        ),
        // An Alcatel-Lucent OmniAccess WLAN controller runs AOS-W under 6486.800.1.1.2.2.
        // (arubaos_aosw). 335 sorts it ahead of the 6486. OmniSwitch row at 340.
        (
            335,
            Some("1.3.6.1.4.1.6486.800.1.1.2.2."),
            None,
            "Aruba wireless controller",
            Some("Alcatel-Lucent"),
        ),
        // AireOS controllers can still answer under Airespace's 14179 (ciscowlc_2).
        (
            65,
            Some("1.3.6.1.4.1.14179."),
            None,
            "Cisco wireless controller",
            Some("Cisco"),
        ),
        // Eaton/MGE UPSes answer under 705 and say only "Eaton 9PX …" (eaton-mgeups_9pxle).
        (
            445,
            Some("1.3.6.1.4.1.705."),
            None,
            "Generic UPS (RFC1628)",
            Some("Eaton"),
        ),
        // A Ruckus Unleashed AP can report sysObjectID 0.0.0, so only its sysDescr identifies it
        // (ruckuswireless-unleashed_r650).
        (
            615,
            None,
            Some(r"(?i)^ruckus wireless"),
            "Ruckus wireless controller",
            Some("Ruckus"),
        ),
        // ── ADR-273 ──
        // HP ProCurve / ProVision / ArubaOS-Switch (2530, 2920, ...) answer under HP's own 11.,
        // in the switch branch 11.2.3.7.11. (a 2530-24G reports .11.140). Until ADR-273 no rule
        // matched 11. at all and these switches fell to "Generic ping". Comware (25506.) and
        // AOS-CX (47196.) are other OSes and keep "Aruba/HPE switch".
        (
            282,
            Some("1.3.6.1.4.1.11.2.3.7.11."),
            None,
            HPE_PROVISION_PROFILE,
            // "HP", what the device calls itself — not "HPE", which the Comware rule above writes:
            // the VLAN dialect is chosen from the vendor, and the two OSes answer different tables.
            Some("HP"),
        ),
        // ADR-273 Inc.2: a ProVision *stack* (a 2920 pair) answers from the stacking branch
        // 11.2.3.7.8.5. instead (measured `.8.5.3`), so the rule above never reached it. Only that
        // branch, not all of 11.2.3.7.: other HP products live under it and none was measured.
        (
            283,
            Some("1.3.6.1.4.1.11.2.3.7.8.5."),
            None,
            HPE_PROVISION_PROFILE,
            Some("HP"),
        ),
    ];
    RULES
        .iter()
        .map(
            |(priority, prefix, regex, profile_name, vendor)| BuiltinClassificationRule {
                priority: *priority,
                sysobjectid_prefix: *prefix,
                sysdescr_regex: *regex,
                profile_name,
                vendor: *vendor,
                model: None,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::builtin_profiles;

    #[test]
    fn every_builtin_rule_references_an_existing_profile() {
        let profile_names: Vec<&str> = builtin_profiles().into_iter().map(|p| p.name).collect();
        for rule in builtin_classification_rules() {
            assert!(
                profile_names.contains(&rule.profile_name),
                "rule references unknown profile {:?}",
                rule.profile_name
            );
        }
    }

    #[test]
    fn every_builtin_rule_has_at_least_one_matcher() {
        for rule in builtin_classification_rules() {
            assert!(
                rule.sysobjectid_prefix.is_some() || rule.sysdescr_regex.is_some(),
                "rule for {:?} has no matcher",
                rule.profile_name
            );
        }
    }

    #[test]
    fn builtin_oid_prefixes_are_dotted_and_dot_terminated() {
        // A prefix (where present) must be dotted-numeric and end in '.', so it can't
        // partial-match a longer enterprise number (e.g. `...9.` must not also match `...91`).
        for rule in builtin_classification_rules() {
            let Some(p) = rule.sysobjectid_prefix else {
                continue; // sysDescr-only fallback rule
            };
            assert!(p.ends_with('.'), "prefix {p:?} must end with '.'");
            let core = &p[..p.len() - 1];
            assert!(
                !core.is_empty()
                    && core
                        .split('.')
                        .all(|arc| !arc.is_empty() && arc.bytes().all(|b| b.is_ascii_digit())),
                "prefix {p:?} must be dotted-numeric"
            );
        }
    }

    #[test]
    fn builtin_rules_cover_the_major_vendors() {
        // Guard against an accidental deletion: the common vendor classes must stay mapped.
        let profiles: Vec<&str> = builtin_classification_rules()
            .into_iter()
            .map(|r| r.profile_name)
            .collect();
        for expected in [
            "Cisco Catalyst switch (IOS/IOS-XE)",
            "Cisco Nexus switch (NX-OS)",
            "Cisco ASA firewall",
            "Huawei USG firewall",
            "Juniper EX/QFX switch",
            "Fortinet FortiGate",
            "Arista EOS switch",
            "Palo Alto PAN-OS firewall",
            "Linux server (Net-SNMP)",
        ] {
            assert!(profiles.contains(&expected), "missing rule for {expected}");
        }
    }

    #[test]
    fn cisco_rules_share_one_prefix_but_split_by_sysdescr() {
        // The same-vendor split: several Cisco rules share the 9. prefix and differ only by
        // their sysDescr discriminator, with a prefix-only catch-all.
        let cisco: Vec<_> = builtin_classification_rules()
            .into_iter()
            .filter(|r| r.vendor == Some("Cisco") && r.sysobjectid_prefix == Some("1.3.6.1.4.1.9."))
            .collect();
        assert!(
            cisco.iter().filter(|r| r.sysdescr_regex.is_some()).count() >= 4,
            "expected several sysDescr-discriminated Cisco rules"
        );
        assert!(
            cisco.iter().any(|r| r.sysdescr_regex.is_none()),
            "expected a prefix-only Cisco catch-all"
        );
    }

    #[test]
    fn huawei_wac_rule_guards_vendor_and_discriminates_on_sysdescr() {
        // The Huawei WAC rule must AND the 2011. vendor prefix with an AC sysDescr, and sort
        // (by priority) ahead of the Huawei NE/AR router and CloudEngine catch-all rules.
        let rules = builtin_classification_rules();
        let wac = rules
            .iter()
            .find(|r| r.profile_name == "Huawei wireless controller")
            .expect("Huawei WAC rule present");
        assert_eq!(wac.sysobjectid_prefix, Some("1.3.6.1.4.1.2011."));
        assert!(
            wac.sysdescr_regex.is_some(),
            "WAC rule needs a discriminator"
        );
        let cloudengine_prio = rules
            .iter()
            .find(|r| r.profile_name == "Huawei CloudEngine switch")
            .expect("CloudEngine catch-all present")
            .priority;
        assert!(
            wac.priority < cloudengine_prio,
            "WAC must out-prioritise the CloudEngine catch-all"
        );
    }

    #[test]
    fn a10_rule_maps_its_enterprise_prefix() {
        let rules = builtin_classification_rules();
        let a10 = rules
            .iter()
            .find(|r| r.profile_name == "A10 Thunder ADC")
            .expect("A10 rule present");
        assert_eq!(a10.sysobjectid_prefix, Some("1.3.6.1.4.1.22610."));
        assert_eq!(a10.vendor, Some("A10 Networks"));
    }

    #[test]
    fn meraki_rules_split_mx_and_ms_on_sysdescr() {
        // Both Meraki rules share the 29671 prefix and discriminate MX vs MS on the model token
        // in sysDescr — so the same cloud vendor maps to firewall vs switch profiles.
        let rules = builtin_classification_rules();
        let mx = rules
            .iter()
            .find(|r| r.profile_name == "Cisco Meraki MX")
            .expect("Meraki MX rule present");
        let ms = rules
            .iter()
            .find(|r| r.profile_name == "Cisco Meraki MS switch")
            .expect("Meraki MS rule present");
        assert_eq!(mx.sysobjectid_prefix, Some("1.3.6.1.4.1.29671."));
        assert_eq!(ms.sysobjectid_prefix, Some("1.3.6.1.4.1.29671."));
        assert!(
            mx.sysdescr_regex.is_some() && ms.sysdescr_regex.is_some(),
            "both Meraki rules need a model discriminator"
        );
        assert_eq!(mx.vendor, Some("Cisco Meraki"));
    }

    /// ⚠️ Load-bearing — do not tidy away. A rule's seed id is its index in this array
    /// (`SeedRange::ClassificationRules`), and migration 0114 names seven of those ids. Inserting a
    /// rule mid-array re-keys every later rule, and until ADR-140 nothing failed when that happened.
    /// Each row pins (enterprise prefix after `1.3.6.1.4.1.`, profile) at its index; an edit that
    /// changes either is a change to a shipped row and needs a migration like 0114.
    #[test]
    fn the_rule_order_is_the_one_seed_ids_were_issued_for() {
        const EXPECTED: &[(Option<&str>, &str)] = &[
            (Some("9.12.3."), "Cisco Nexus switch (NX-OS)"),
            (Some("9."), "Cisco Nexus switch (NX-OS)"),
            (Some("9."), "Cisco ASA firewall"),
            (Some("9."), "Cisco IOS-XR router"),
            (Some("9."), "Cisco Firepower (FTD)"),
            (Some("9."), "Cisco wireless controller"),
            (Some("9."), "Cisco IOS/IOS-XE router"),
            (Some("9."), "Cisco Catalyst switch (IOS/IOS-XE)"),
            (Some("2636."), "Juniper SRX firewall"),
            (Some("2636."), "Juniper MX router"),
            (Some("2636."), "Juniper EX/QFX switch"),
            (Some("2011."), "Huawei USG firewall"),
            (Some("2011."), "Huawei NE/AR router"),
            (Some("2011."), "Huawei CloudEngine switch"),
            (Some("12356."), "Fortinet FortiGate"),
            (Some("30065."), "Arista EOS switch"),
            (Some("14988."), "MikroTik RouterOS"),
            (Some("25461."), "Palo Alto PAN-OS firewall"),
            (Some("2620."), "Check Point firewall"),
            (Some("3375."), "F5 BIG-IP"),
            (Some("5951."), "Citrix ADC (NetScaler)"),
            (Some("14823."), "Aruba wireless controller"),
            (Some("25506."), "Aruba/HPE switch"),
            (Some("674."), "Dell switch"),
            (Some("1916."), "Extreme EXOS switch"),
            (Some("1991."), "Brocade / Ruckus switch"),
            (Some("25053."), "Ruckus wireless controller"),
            (Some("6527."), "Nokia SR router"),
            (Some("6486."), "Alcatel-Lucent OmniSwitch"),
            (Some("41112."), "Ubiquiti switch/AP"),
            (Some("890."), "Zyxel switch"),
            (Some("4526."), "NETGEAR switch"),
            (Some("171."), "D-Link switch"),
            (Some("11863."), "TP-Link switch"),
            (Some("6876."), "VMware ESXi host"),
            (Some("6574."), "Synology NAS"),
            (Some("24681."), "QNAP NAS"),
            (Some("789."), "NetApp / generic storage"),
            (Some("318."), "APC UPS"),
            (Some("311."), "Windows server"),
            (Some("8072."), "Linux server (Net-SNMP)"),
            (Some("2021."), "Linux server (Net-SNMP)"),
            (None, "Generic UPS (RFC1628)"),
            (None, "Network printer"),
            (None, "VMware ESXi host"),
            (None, "Windows server"),
            (None, "Linux server (Net-SNMP)"),
            (None, "Juniper EX/QFX switch"),
            (None, "Cisco Catalyst switch (IOS/IOS-XE)"),
            (Some("2011."), "Huawei wireless controller"),
            (Some("22610."), "A10 Thunder ADC"),
            (Some("29671."), "Cisco Meraki MX"),
            (Some("29671."), "Cisco Meraki MS switch"),
            (Some("47196."), "Aruba/HPE switch"),
            (Some("6027."), "Dell switch"),
            (Some("674.10895."), "Aruba wireless controller"),
            (Some("6486.800.1.1.2.2."), "Aruba wireless controller"),
            (Some("14179."), "Cisco wireless controller"),
            (Some("705."), "Generic UPS (RFC1628)"),
            (None, "Ruckus wireless controller"),
            (Some("11.2.3.7.11."), HPE_PROVISION_PROFILE),
            (Some("11.2.3.7.8.5."), HPE_PROVISION_PROFILE),
        ];
        let actual: Vec<(Option<&str>, &str)> = builtin_classification_rules()
            .into_iter()
            .map(|r| {
                let prefix = r.sysobjectid_prefix.map(|p| {
                    p.strip_prefix("1.3.6.1.4.1.")
                        .expect("every built-in prefix is under the enterprises arc")
                });
                (prefix, r.profile_name)
            })
            .collect();
        assert_eq!(
            actual, EXPECTED,
            "append new built-in rules; never insert, remove or reorder"
        );
    }
}
