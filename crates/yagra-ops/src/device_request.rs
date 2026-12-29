// SPDX-License-Identifier: AGPL-3.0-only
//! What a device support request says about a device (ADR-297 stage 4): the values somebody wants
//! monitored, the recording of what the device answers, and whether the one is in the other.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use yagra_bus::DeviceReadStop;
use yagra_common::secret_scan::SecretScan;

/// A value somebody wants monitored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceValue {
    CpuPercent,
    MemoryPercent,
    Temperature,
    PowerSupply,
    Fan,
}

/// One of them, with what the device's own screen shows for it now.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WantedValue {
    pub value: DeviceValue,
    /// What the device's own screen shows, as it is written there.
    pub shown: Option<String>,
}

/// Whether what the screen shows is among the answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueMatch {
    /// The same number is in the answers. It may be another reading that happens to be equal.
    Found,
    /// It is not. The reading may also have changed since.
    NotFound,
    /// Nothing to compare: no number was entered, or one so small that it is everywhere.
    Unchecked,
}

/// One wanted value and the outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct MatchedValue {
    pub value: DeviceValue,
    pub shown: Option<String>,
    pub result: ValueMatch,
    /// Where the number is, at most [`MAX_PLACES`]. For the maintainers; not part of the API.
    #[serde(skip)]
    pub places: Vec<String>,
}

/// Why the device was not read through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceReadEnd {
    /// The size limit was reached.
    Rows,
    /// The time limit was reached.
    Time,
    /// Part of the device did not answer.
    Silent,
}

impl From<DeviceReadStop> for DeviceReadEnd {
    fn from(s: DeviceReadStop) -> Self {
        match s {
            DeviceReadStop::Rows => Self::Rows,
            DeviceReadStop::Time => Self::Time,
            DeviceReadStop::Silent | DeviceReadStop::Other => Self::Silent,
        }
    }
}

/// How reading the device went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DeviceOutcome {
    /// Values carried.
    pub rows: u32,
    /// Why it ended early. Absent when the device was read through.
    pub stopped: Option<DeviceReadEnd>,
    /// Values left out for holding a secret.
    pub left_out: u32,
    /// Whether the wider range was read.
    pub wide: bool,
    pub values: Vec<MatchedValue>,
}

/// How many places one value's number is listed at.
pub const MAX_PLACES: usize = 50;
/// A number below this is in every device many times over.
const MIN_COMPARED: f64 = 2.0;
/// The scales a reading is commonly sent at.
const SCALES: [f64; 4] = [1.0, 10.0, 100.0, 1000.0];

/// The answers of one device, in the format a simulated agent serves.
pub struct Recording {
    /// `(oid, type, value)`, in OID order, each OID once.
    rows: Vec<(Vec<u32>, String, String)>,
}

impl Recording {
    /// Read the poller's lines. One that is not a row is dropped.
    ///
    /// Sorted here because the poller reads the maker's range and the standard tables separately,
    /// and a simulated agent needs its file in order.
    #[must_use]
    pub fn parse(lines: &str) -> Self {
        let mut rows: Vec<_> = lines
            .lines()
            .filter_map(|l| {
                let mut parts = l.splitn(3, '|');
                let oid = arcs(parts.next()?)?;
                Some((oid, parts.next()?.to_owned(), parts.next()?.to_owned()))
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows.dedup_by(|b, a| a.0 == b.0);
        Self { rows }
    }

    /// Leave out every row in which `scan` finds a secret. How many there were.
    pub fn without(&mut self, scan: &SecretScan) -> u32 {
        let before = self.rows.len();
        self.rows.retain(|(oid, tag, value)| {
            scan.check_oid(oid).is_none() && scan.check(&bytes_of(tag, value)).is_none()
        });
        u32::try_from(before - self.rows.len()).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn len(&self) -> u32 {
        u32::try_from(self.rows.len()).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        for (oid, tag, value) in &self.rows {
            out.push_str(&dotted(oid));
            for part in [tag, value] {
                out.push('|');
                out.push_str(part);
            }
            out.push('\n');
        }
        out.into_bytes()
    }

    /// The number the device names its model by (`sysObjectID`).
    #[must_use]
    pub fn sys_object_id(&self) -> Option<&str> {
        self.rows
            .iter()
            .find(|(oid, tag, _)| oid[..] == [1, 3, 6, 1, 2, 1, 1, 2, 0] && tag == "6")
            .map(|(_, _, value)| value.as_str())
    }

    /// Whether the number the device's screen shows is among the answers.
    #[must_use]
    pub fn find(&self, wanted: &WantedValue) -> MatchedValue {
        let number = wanted
            .shown
            .as_deref()
            .and_then(|s| numbers(s).next())
            .filter(|n| n.abs() >= MIN_COMPARED);
        let places: Vec<String> = number.map_or_else(Vec::new, |n| {
            self.rows
                .iter()
                .filter(|(_, tag, value)| holds(tag, value, n))
                .take(MAX_PLACES)
                .map(|(oid, _, _)| dotted(oid))
                .collect()
        });
        MatchedValue {
            value: wanted.value,
            shown: wanted.shown.clone(),
            result: match (number, places.is_empty()) {
                (None, _) => ValueMatch::Unchecked,
                (Some(_), true) => ValueMatch::NotFound,
                (Some(_), false) => ValueMatch::Found,
            },
            places,
        }
    }
}

/// Whether an answer is `n`, or text holding it.
fn holds(tag: &str, value: &str, n: f64) -> bool {
    match tag {
        "2" | "66" => value
            .parse::<f64>()
            .is_ok_and(|v| SCALES.iter().any(|s| (v - n * s).abs() < 0.001)),
        "4" => numbers(value).any(|v| (v - n).abs() < 0.001),
        "4x" => {
            numbers(&String::from_utf8_lossy(&bytes_of(tag, value))).any(|v| (v - n).abs() < 0.001)
        }
        // Counters, clocks, addresses and OIDs are never what a screen shows as a level.
        _ => false,
    }
}

/// The numbers written in a text. A dotted version or address is not one.
fn numbers(s: &str) -> impl Iterator<Item = f64> + '_ {
    let mut seen = HashSet::new();
    s.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .map(|w| w.trim_end_matches(['.', '-']))
        .filter_map(|w| w.parse::<f64>().ok())
        .filter(move |n| seen.insert(n.to_bits()))
}

fn arcs(s: &str) -> Option<Vec<u32>> {
    s.split('.').map(|a| a.parse().ok()).collect()
}

fn dotted(oid: &[u32]) -> String {
    oid.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
}

/// A value's own bytes: a type ending in `x` is written in hexadecimal.
fn bytes_of(tag: &str, value: &str) -> Vec<u8> {
    if !tag.ends_with('x') {
        return value.as_bytes().to_vec();
    }
    value
        .as_bytes()
        .chunks(2)
        .filter_map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_is_sorted_by_oid_with_each_oid_once() {
        let r = Recording::parse("1.3.10|2|1\n1.3.9.1|4|a|b\nnot a row\n1.3.10|2|2\n");
        assert_eq!(r.to_bytes(), b"1.3.9.1|4|a|b\n1.3.10|2|1\n");
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn the_model_number_is_read_from_the_recording() {
        let r = Recording::parse("1.3.6.1.2.1.1.2.0|6|1.3.6.1.4.1.9.1.1\n");
        assert_eq!(r.sys_object_id(), Some("1.3.6.1.4.1.9.1.1"));
        assert_eq!(Recording::parse("").sys_object_id(), None);
    }

    /// A login core stores and the poller has never seen, in text and in hexadecimal.
    #[test]
    fn a_row_holding_a_credential_core_knows_is_left_out() {
        let mut r = Recording::parse(
            "1.1|4|the word is swordfish9\n1.2|4x|73776f7264666973683900\n1.3|2|5\n\
             1.4.10.115.119.111.114.100.102.105.115.104.57|2|1\n",
        );
        let scan = SecretScan::new().with_literals("x", ["swordfish9".to_owned()]);
        assert_eq!(
            r.without(&scan),
            3,
            "in a text, in bytes, and spelled out in an index"
        );
        assert_eq!(r.to_bytes(), b"1.3|2|5\n");
    }

    #[test]
    fn a_value_is_found_at_the_scales_a_device_sends_it_at() {
        let r = Recording::parse(
            "1.1|2|385\n1.2|66|42\n1.3|4|Fan 3 at 5400 rpm\n1.4|65|77\n1.5|64|10.0.0.88\n",
        );
        let find = |shown: Option<&str>| {
            r.find(&WantedValue {
                value: DeviceValue::Temperature,
                shown: shown.map(str::to_owned),
            })
        };
        for (shown, want, at) in [
            (Some("38.5 °C"), ValueMatch::Found, vec!["1.1"]),
            (Some("42%"), ValueMatch::Found, vec!["1.2"]),
            (Some("5400"), ValueMatch::Found, vec!["1.3"]),
            // Only a counter holds it, and an address.
            (Some("77"), ValueMatch::NotFound, vec![]),
            (Some("88"), ValueMatch::NotFound, vec![]),
            (Some("OK"), ValueMatch::Unchecked, vec![]),
            (Some("0"), ValueMatch::Unchecked, vec![]),
            (None, ValueMatch::Unchecked, vec![]),
        ] {
            let got = find(shown);
            assert_eq!(
                (got.result, got.places),
                (want, at.into_iter().map(str::to_owned).collect()),
                "{shown:?}"
            );
        }
    }
}
