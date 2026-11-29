// SPDX-License-Identifier: AGPL-3.0-only
//! Yagra-discovery — the *pure* half of device discovery: `sysDescr` identification and the
//! Credential Finder's probe rate limiter.
//!
//! Despite the name, the discovery **sweep** is not here — it lives in `yagra-poller`
//! (`discovery.rs`), because it needs sockets. Nor is the classifier: profile suggestion is owned
//! authoritatively by `yagra-core`'s `Classifier` (`sysObjectID`/`sysDescr` rules, operator-
//! editable), over the rule table seeded from `yagra-common`. What this crate holds is the logic
//! that must stay I/O-free and unit-testable:
//!
//!  - [`identify`] — best-effort vendor/model extraction from free-form, untrusted `sysDescr`,
//!    used only to pre-fill the operator's import form.
//!  - `credential_finder` — the per-device rate limiter for the **Credential Finder**, which
//!    probes candidate credentials to find the one a device accepts. Enforced by the poller's
//!    sweep; rate limiting is what keeps probing from tripping device account lockout.
//!  - [`os_version`] — where each OS family keeps its version and how to read it out of what an
//!    identity probe returned (ADR-138). The poller asks it which OIDs to read and what they mean;
//!    core asks it only to [`os_version::sanitize`] what arrived.
//!  - [`serial`] — which of ENTITY-MIB's rows hold the device's serial number, and the cap on it
//!    (ADR-147). The poller walks the two columns it names; core asks it only to [`serial::sanitize`].
//!  - [`normalize_sys_object_id`] / [`sanitize_sys_descr`] — what a node keeps of the two values the
//!    classification rules match on, so they can be re-run on a node that already exists (ADR-140).
//!    Applied by the poller and again by core, which cannot assume which poller sent them.

mod credential_finder;
pub mod os_version;
pub mod serial;
pub mod text;

pub use credential_finder::{AttemptDecision, CredentialProbeLimiter, LimiterConfig};

/// Vendor/model extracted from a device's SNMP `sysDescr` (best-effort, case-insensitive). Both
/// fields are optional — `sysDescr` is free-form, untrusted device text, so this is a heuristic to
/// pre-fill the operator's import form, not an authority. `vendor` and `model` are stored as
/// descriptive node metadata (never TSDB labels). Profile suggestion is *not* done here — the core
/// `Classifier` resolves it authoritatively from `sysObjectID` (and `sysDescr` rules).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// Maker / manufacturer (e.g. "Huawei", "Cisco"), if recognised.
    pub vendor: Option<String>,
    /// Model / product token (e.g. "USG6000", "C2960"), if one is confidently extractable.
    pub model: Option<String>,
}

/// The tokens a Huawei model starts with. A constant so the `identify` branch stays on one line,
/// which `classification.rs::every_vendor_identify_can_name_is_a_vendor_a_rule_can_name` reads.
const HUAWEI_MODEL_PREFIXES: &[&str] = &["usg", "ar", "ne", "ce", "s", "ac", "airengine"];

/// Identify a device from its SNMP `sysDescr`: maker + a best-effort model token (vendor/model
/// only — profile suggestion is the core `Classifier`'s job). Vendor detection is a conservative
/// keyword match; model extraction only fires for a token that begins with a known vendor prefix
/// immediately followed by a digit (so a wrong model is never invented from arbitrary words).
/// Everything here is editable by the operator on import.
#[must_use]
pub fn identify(sysdescr: &str) -> DeviceIdentity {
    let d = sysdescr.to_ascii_lowercase();
    // (vendor, model-token prefixes to look for).
    let (vendor, prefixes): (Option<&str>, &[&str]) =
        // First, and matched with its case: `, ACOS ` is A10's own spelling, and the model before
        // it has no prefix to look for (`vThunder` has no digit) — see `acos_model`.
        if sysdescr.contains(ACOS_MARK) {
            (Some("A10 Networks"), &[])
        } else if d.contains("huawei") || d.contains("vrp") || d.contains("usg") {
            // `ac` and `airengine` are its wireless controllers (`Huawei AC6508`), which no other
            // prefix matched, so they stored no model at all (ADR-147 Inc.8 decision 33).
            (Some("Huawei"), HUAWEI_MODEL_PREFIXES)
        } else if is_hp_provision(&d) {
            // ADR-273: "HP J9776A 2530-24G Switch, revision YA.16.02.0012, ...". The model is the
            // HP product number, `J` and four digits and a letter.
            (Some("HP"), &["j"])
        } else if d.contains("cisco") || d.contains("ios") {
            (Some("Cisco"), &["ws-c", "isr", "asr", "nexus", "c"])
        } else if d.contains("juniper") || d.contains("junos") {
            (Some("Juniper"), &["mx", "ex", "srx", "qfx"])
        } else if d.contains("arista") {
            (Some("Arista"), &["dcs", "ccs"])
        } else if d.contains("mikrotik") || d.contains("routeros") {
            (Some("MikroTik"), &[])
        } else if d.contains("ubiquiti") || d.contains("edgeos") || d.contains("unifi") {
            (Some("Ubiquiti"), &[])
        } else if d.contains("fortinet") || d.contains("fortigate") {
            (Some("Fortinet"), &["fg", "fgt"])
        } else if d.contains("paloalto") || d.contains("pan-os") {
            (Some("Palo Alto"), &["pa"])
        } else {
            (None, &[])
        };
    let yunshan = (vendor == Some("Huawei"))
        .then(|| yunshan_model(sysdescr))
        .flatten();
    let acos = (vendor == Some("A10 Networks"))
        .then(|| acos_model(sysdescr))
        .flatten();
    DeviceIdentity {
        vendor: vendor.map(str::to_owned),
        model: yunshan
            .or(acos)
            .or_else(|| extract_model(sysdescr, prefixes)),
    }
}

/// Whether a lowercased `sysDescr` is an HP ProVision switch's (ADR-273): the `HP J…` banner with
/// its `Switch, revision` (ProCurve, 2530, 2920), a stack's `HP 2920 Switch Stack, revision`
/// (ADR-273 Inc.2), or the old `ProCurve` spelling. Comware says `Comware` and is not one.
fn is_hp_provision(d: &str) -> bool {
    (d.starts_with("hp j") && d.contains("switch, revision"))
        || (d.starts_with("hp ") && d.contains("switch stack, revision"))
        || d.contains("procurve")
}

/// What every A10 ACOS `sysDescr` puts right after the model: `… Gateway TH3040S, ACOS 4.1.4-GR1-P3,`.
const ACOS_MARK: &str = ", ACOS ";

/// The longest model [`acos_model`] takes. A word longer than this is not a model.
const ACOS_MODEL_MAX_CHARS: usize = 64;

/// The model an A10 ACOS device names right before `, ACOS ` (ADR-147 Increment 12, decision 40).
///
/// ACOS answers no ENTITY-MIB at all, so this is where its model is. The cut is LibreNMS's
/// `acos.yaml`, `(?<hardware>\S+( TPS)?), ACOS`: the word before the mark, and the word before that
/// too when the last one is `TPS` (`TH6435 TPS`). No digit is asked for — a virtual appliance names
/// itself `vThunder`. `None` when that word is missing or is not printable ASCII of a model's length,
/// since `sysDescr` is the device's own untrusted text.
fn acos_model(sysdescr: &str) -> Option<String> {
    let (before, _) = sysdescr.split_once(ACOS_MARK)?;
    let mut words = before.split_whitespace().rev();
    let last = words.next()?;
    let model = if last == "TPS" {
        format!("{} TPS", words.next()?)
    } else {
        last.to_owned()
    };
    let printable = model.chars().all(|c| c.is_ascii_graphic() || c == ' ');
    (printable && model.len() <= ACOS_MODEL_MAX_CHARS).then_some(model)
}

/// The model a YunShan OS device names on the last line of its `sysDescr` (ADR-147 Increment 7).
///
/// The second line carries the *software family* in parentheses — `(S5700 V600R022C01SPC500)` on a
/// CloudEngine S5735-L-V2 — and [`extract_model`] takes the first token that looks like a model, so
/// it stored the family. The device's own model is the last line: `HUAWEI CloudEngine S5735-L-V2`.
/// The `CloudEngine ` brand is dropped so the model reads like a VRP switch's (`S5731-S48P4X`).
/// `None` unless the description is YunShan's and that line holds something with a digit in it, so
/// a shape not seen yet falls back to the old rule rather than to an invented model.
fn yunshan_model(sysdescr: &str) -> Option<String> {
    if !sysdescr.contains("YunShan OS") {
        return None;
    }
    let last = sysdescr
        .lines()
        .map(|l| l.trim().trim_matches('"').trim())
        .rfind(|l| !l.is_empty())?;
    let rest = last.strip_prefix("HUAWEI ")?.trim();
    let model = rest.strip_prefix("CloudEngine ").unwrap_or(rest).trim();
    model
        .chars()
        .any(|c| c.is_ascii_digit())
        .then(|| model.to_owned())
}

/// Pull a model token out of `sysDescr`: the first whitespace/punctuation-delimited token whose
/// lowercase form starts with one of `prefixes` and has a digit right after the prefix (e.g.
/// "USG6000", "C2960"). Returns it upper-cased. Conservative by design — no match ⇒ `None`.
fn extract_model(sysdescr: &str, prefixes: &[&str]) -> Option<String> {
    if prefixes.is_empty() {
        return None;
    }
    for raw in sysdescr.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        if raw.len() < 2 {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        for p in prefixes {
            if let Some(rest) = lower.strip_prefix(p) {
                if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    return Some(raw.to_ascii_uppercase());
                }
            }
        }
    }
    None
}

/// The longest `sysDescr` a node keeps (ADR-140). RFC 1213 caps it at 255 octets; the margin is for
/// devices that ignore that, and the cap is what stops one from filling a row.
pub const SYS_DESCR_MAX_CHARS: usize = 1024;

/// A `sysObjectID` as the classification rules compare it — dotted decimal such as
/// `1.3.6.1.4.1.9.1.516` — or `None` if what the device sent is not one (ADR-140).
///
/// Surrounding whitespace and net-snmp's leading-dot spelling (`.1.3.6…`) are dropped. Anything else
/// that is not digits and single dots is refused rather than stored, because a rule matches it as a
/// prefix and a mangled value would quietly match nothing. `0.0.0` is kept: some Ruckus APs really
/// answer that, and only their `sysDescr` then identifies them.
#[must_use]
pub fn normalize_sys_object_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let oid = trimmed.strip_prefix('.').unwrap_or(trimmed);
    let valid = !oid.is_empty()
        && oid.len() <= SYS_DESCR_MAX_CHARS
        && oid
            .split('.')
            .all(|arc| !arc.is_empty() && arc.bytes().all(|b| b.is_ascii_digit()));
    valid.then(|| oid.to_owned())
}

/// A `sysDescr` as a node keeps it for the classification rules (ADR-140).
///
/// Control characters are dropped **except** `\r`, `\n` and `\t`: a VRP or YunShan description spans
/// several lines, and a rule may match across them, so flattening it the way
/// [`os_version::sanitize`] does would change what a rule sees. The result is cut at
/// [`SYS_DESCR_MAX_CHARS`] and trimmed; `None` when nothing is left.
#[must_use]
pub fn sanitize_sys_descr(raw: &str) -> Option<String> {
    let kept: String = raw
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
        .take(SYS_DESCR_MAX_CHARS)
        .collect();
    let trimmed = kept.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// The longest `sysName` a node's name follows: SNMPv2-MIB declares it a `DisplayString`, which is
/// at most 255 octets (ADR-208).
pub const SYS_NAME_MAX_CHARS: usize = 255;

/// A `sysName` a node's name may follow (ADR-208), or `None` when it is not one.
///
/// Unlike [`sanitize_sys_descr`] this refuses rather than repairs: a name carrying a control
/// character, or longer than [`SYS_NAME_MAX_CHARS`], is something the device should not be saying,
/// and renaming a node to a cleaned-up version of it would put a name on screen nobody configured.
/// The same goes for an invisible format character — a bidirectional override, a zero-width
/// space or joiner, a line or paragraph separator: on screen it makes a name read as another
/// node's. Trimmed; blank is `None`.
#[must_use]
pub fn sanitize_sys_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let usable = !trimmed.is_empty()
        && trimmed.chars().count() <= SYS_NAME_MAX_CHARS
        && !trimmed
            .chars()
            .any(|c| c.is_control() || is_invisible_format(c));
    usable.then(|| trimmed.to_owned())
}

/// Unicode's format characters (category Cf) and the two separators (Zl, Zp) — the characters that
/// change how the text around them is drawn while drawing nothing themselves. Listed by range
/// rather than through a Unicode-tables crate: the set is small and changes rarely.
fn is_invisible_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

#[cfg(test)]
mod tests {
    use super::{
        identify, normalize_sys_object_id, sanitize_sys_descr, sanitize_sys_name,
        SYS_DESCR_MAX_CHARS, SYS_NAME_MAX_CHARS,
    };

    #[test]
    fn a_sys_object_id_is_kept_only_as_dotted_decimal() {
        assert_eq!(
            normalize_sys_object_id(" .1.3.6.1.4.1.9.1.516 ").as_deref(),
            Some("1.3.6.1.4.1.9.1.516")
        );
        assert_eq!(normalize_sys_object_id("0.0.0").as_deref(), Some("0.0.0"));
        for bad in [
            "",
            "   ",
            "1.3..6",
            "1.3.6.",
            "SNMPv2-SMI::enterprises.9.1.516",
            "1.3.6\n1",
        ] {
            assert_eq!(normalize_sys_object_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_sys_descr_keeps_its_line_breaks_and_loses_other_controls() {
        let vrp = "Huawei YunShan OS \r\nVersion 1.24.0.1 (USG V600R024C00SPC100)\u{0}\u{7} \r\n";
        assert_eq!(
            sanitize_sys_descr(vrp).as_deref(),
            Some("Huawei YunShan OS \r\nVersion 1.24.0.1 (USG V600R024C00SPC100)")
        );
        assert_eq!(sanitize_sys_descr(" \u{1b}\t\r\n"), None);
        let long = "x".repeat(SYS_DESCR_MAX_CHARS + 10);
        assert_eq!(
            sanitize_sys_descr(&long).map(|s| s.chars().count()),
            Some(SYS_DESCR_MAX_CHARS)
        );
    }

    #[test]
    fn a_sys_name_is_followed_only_when_it_is_a_plain_name() {
        assert_eq!(
            sanitize_sys_name("  sw-01.example.com ").as_deref(),
            Some("sw-01.example.com")
        );
        assert_eq!(sanitize_sys_name("\u{3000}\u{3000}"), None);
        for bad in [
            "",
            "   ",
            "sw\u{1b}01",
            "sw\n01",
            "sw\t01",
            "sw-01\u{202e}10-ws",
            "sw\u{200b}-01",
            "sw\u{2028}01",
            "sw\u{feff}01",
        ] {
            assert_eq!(sanitize_sys_name(bad), None, "{bad:?}");
        }
        let longest = "x".repeat(SYS_NAME_MAX_CHARS);
        assert_eq!(
            sanitize_sys_name(&longest).as_deref(),
            Some(longest.as_str())
        );
        assert_eq!(sanitize_sys_name(&format!("{longest}x")), None);
    }

    /// ADR-147 Inc.8 decision 33: a Huawei wireless controller's `sysDescr` is its model and
    /// nothing else, and no prefix matched it, so the model stayed empty.
    #[test]
    fn a_huawei_wireless_controller_names_its_model() {
        assert_eq!(identify("Huawei AC6508").model.as_deref(), Some("AC6508"));
        assert_eq!(
            identify("Huawei AirEngine9700-M").model.as_deref(),
            Some("AIRENGINE9700-M")
        );
        // A word that merely starts with the letters is not a model: a digit must follow.
        assert_eq!(identify("Huawei access controller").model, None);
    }

    #[test]
    fn identify_extracts_vendor_and_model() {
        let huawei = identify("Huawei Versatile Routing Platform Software VRP USG6000");
        assert_eq!(huawei.vendor.as_deref(), Some("Huawei"));
        assert_eq!(huawei.model.as_deref(), Some("USG6000"));

        let cisco = identify("Cisco IOS Software, C2960 Software, Version 15.0");
        assert_eq!(cisco.vendor.as_deref(), Some("Cisco"));
        assert_eq!(cisco.model.as_deref(), Some("C2960"));

        // A device with no recognised vendor keyword yields nothing.
        assert_eq!(identify("Linux server 5.10 net-snmp").vendor, None);
    }

    /// The three YunShan descriptions in `testdata/os_version_fixtures.json`: the model is the last
    /// line, not the software family in the parentheses (ADR-147 Increment 7).
    #[test]
    fn a_yunshan_model_comes_from_the_last_line_not_the_software_family() {
        for (descr, model) in [
            (
                "\"Huawei YunShan OS
Version 1.22.0.1 (S5700 V600R022C01SPC500) 
Copyright (C) 2021-2022 Huawei Technologies Co., Ltd. 
HUAWEI CloudEngine S5735-L-V2 
\"",
                "S5735-L-V2",
            ),
            (
                "\"Huawei YunShan OS
Version 1.24.0.1 (S6700 V600R024C00SPC100) 
Copyright (C) 2021-2024 Huawei Technologies Co., Ltd. 
HUAWEI CloudEngine S6750-H 
\"",
                "S6750-H",
            ),
            (
                "Huawei YunShan OS 
Version 1.24.0.1 (USG V600R024C00SPC100) 
Copyright (C) 2021-2024 Huawei Technologies Co., Ltd. 
HUAWEI USG6530F-D 
",
                "USG6530F-D",
            ),
        ] {
            let id = identify(descr);
            assert_eq!(id.vendor.as_deref(), Some("Huawei"), "{descr:?}");
            assert_eq!(id.model.as_deref(), Some(model), "{descr:?}");
        }
    }

    /// A last line that names no model falls back to the old rule; VRP never reaches the new one.
    #[test]
    fn a_yunshan_description_without_a_model_line_keeps_the_old_rule() {
        let bare = "Huawei YunShan OS
Version 1.22.0.1 (S5700 V600R022C01SPC500)
HUAWEI
";
        assert_eq!(identify(bare).model.as_deref(), Some("S5700"));
        let vrp = "S5731-S48P4X
Huawei Versatile Routing Platform Software
VRP (R) software, Version 5.170 (S5731 V200R021C10SPC600)
Copyright (C) 2000-2022 HUAWEI TECH Co., Ltd";
        assert_eq!(identify(vrp).model.as_deref(), Some("S5731-S48P4X"));
    }

    /// ADR-147 Increment 12: the A10 descriptions — the two shapes the PoC's five appliances
    /// answered (2026-11-18) and the two LibreNMS recordings in `testdata/os_version_fixtures.json`.
    /// The `TPS` line is written to LibreNMS's pattern, not taken from a recording or a device.
    #[test]
    fn an_a10_names_its_model_right_before_acos() {
        for (descr, model) in [
            (
                "Thunder Series Unified Application Service Gateway TH3040S, ACOS 4.1.4-GR1-P3,",
                "TH3040S",
            ),
            (
                "Thunder Series Unified Application Service Gateway vThunder, ACOS 4.1.4-GR1-P3,",
                "vThunder",
            ),
            (
                "Thunder Series Unified Application Service Gateway TH5630, ACOS 4.1.0-P5,",
                "TH5630",
            ),
            (
                "AX Series Advanced Traffic Manager AXvThunder, ACOS 2.7.2-P4-SP1,",
                "AXvThunder",
            ),
            (
                "Thunder Series Threat Protection System TH6435 TPS, ACOS 3.2.2-P5,",
                "TH6435 TPS",
            ),
        ] {
            let id = identify(descr);
            assert_eq!(id.vendor.as_deref(), Some("A10 Networks"), "{descr:?}");
            assert_eq!(id.model.as_deref(), Some(model), "{descr:?}");
        }
    }

    /// What is not an A10's model is not taken: no word before the mark, a word no model is, and
    /// `acos` spelled any other way, which is not A10's description at all.
    #[test]
    fn an_a10_without_a_model_word_gets_no_model() {
        let bare = identify(", ACOS 4.1.4,");
        assert_eq!(bare.vendor.as_deref(), Some("A10 Networks"));
        assert_eq!(bare.model, None);
        assert_eq!(identify("TPS, ACOS 3.2.2,").model, None);
        let long = format!("Gateway {}, ACOS 4.1.4,", "X".repeat(65));
        assert_eq!(identify(&long).model, None);
        assert_eq!(identify("Gateway TH\u{7}3040S, ACOS 4.1.4,").model, None);
        assert_eq!(identify("Gateway TH3040S, acos 4.1.4,").vendor, None);
    }

    #[test]
    fn identify_reads_an_hp_provision_banner() {
        let hp = identify(
            "HP J9776A 2530-24G Switch, revision YA.16.02.0012, ROM YA.15.19 (/ws/swbuildm/x)",
        );
        assert_eq!(hp.vendor.as_deref(), Some("HP"));
        assert_eq!(hp.model.as_deref(), Some("J9776A"));
        // Comware is another OS, and its banner has no `Switch, revision`.
        let comware = identify(
            "HPE Comware Platform Software, Software Version 7.1.045, Release 3115-US HPE 5130",
        );
        assert_ne!(comware.vendor.as_deref(), Some("HP"));
        // A stack names no `J` product number in its banner (ADR-273 Inc.2); ENTITY-MIB has them.
        let stack =
            identify("HP 2920 Switch Stack, revision WB.16.02.0012, ROM WB.16.03 (/ws/swbuildm/x)");
        assert_eq!(stack.vendor.as_deref(), Some("HP"));
        assert_eq!(stack.model, None);
    }

    #[test]
    fn identify_yields_vendor_without_a_confident_model() {
        // RouterOS has no model-token prefix list → vendor only, no invented model.
        let mt = identify("RouterOS RB750 MikroTik");
        assert_eq!(mt.vendor.as_deref(), Some("MikroTik"));
        assert_eq!(mt.model, None);
    }

    #[test]
    fn identify_is_empty_for_unknown_devices() {
        let unknown = identify("Linux server 5.10 net-snmp");
        assert_eq!(unknown, super::DeviceIdentity::default());
    }
}
