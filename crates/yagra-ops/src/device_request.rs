// SPDX-License-Identifier: AGPL-3.0-only
//! What a device support request says about a device (ADR-297 stage 4): the values somebody wants
//! monitored, and the recording of what the device answers.

use serde::{Deserialize, Serialize};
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
}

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
}
