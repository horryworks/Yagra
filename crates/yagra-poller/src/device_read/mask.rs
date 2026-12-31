// SPDX-License-Identifier: AGPL-3.0-only
//! What is taken out of a device's answers before they leave this poller (ADR-297 stage 4).
//!
//! Two different things, in this order:
//!
//! 1. **A row holding a credential is left out.** Any value holding one this poller polls with, or
//!    shaped like a secret, by the workspace's one scan; and any value that *is* this device's own
//!    credential, however short it is, which that scan cannot enforce.
//! 2. **Names, addresses and serial numbers are replaced.** The same value always becomes the same
//!    replacement wherever it is recognized, so a table that refers to another one by address still does.
//!
//! ⚠️ **The second is a best effort and nothing may call it complete.** A maker's range holds text
//! nobody here has seen, and a customer's name in it looks like any other word.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

use regex::Regex;
use yagra_common::secret_scan::SecretScan;
use yagra_transport::{RawRow, RawValue};

/// Finds the rows that must not be sent at all.
pub(super) struct Secrets {
    /// Every credential this poller polls with, and the shapes of a secret.
    scan: SecretScan,
    /// This device's own credentials, compared with the whole value.
    own: Vec<Vec<u8>>,
}

impl Secrets {
    pub(super) fn new(all: Vec<String>, own: Vec<String>) -> Self {
        Self {
            scan: SecretScan::new().with_literals("a device credential", all),
            own: own
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(String::into_bytes)
                .collect(),
        }
    }

    pub(super) fn in_row(&self, row: &RawRow) -> bool {
        if self.in_oid(&row.oid) {
            return true;
        }
        // One may name a row of a table, index and all.
        if let RawValue::ObjectId(v) = &row.value {
            return self.in_oid(v);
        }
        let (RawValue::OctetString(v) | RawValue::Opaque(v)) = &row.value else {
            return false;
        };
        let trimmed = trim(v);
        self.own.iter().any(|o| o == trimmed) || self.scan.check(v).is_some()
    }

    fn in_oid(&self, oid: &[u32]) -> bool {
        self.scan.check_oid(oid).is_some() || self.own.iter().any(|o| spelled_in_index(oid, o))
    }
}

/// Whether an index of `oid` is exactly `word`: behind its length, or up to the end. A short word
/// stands inside a longer index by chance.
fn spelled_in_index(oid: &[u32], word: &[u8]) -> bool {
    (MIN_COLUMN_ARCS..oid.len()).any(|i| {
        oid.get(i..i + word.len()).is_some_and(|arcs| {
            arcs.iter().zip(word).all(|(a, b)| *a == u32::from(*b))
                && (oid[i - 1] as usize == word.len() || i + word.len() == oid.len())
        })
    })
}

fn trim(v: &[u8]) -> &[u8] {
    let blank = |b: &u8| b.is_ascii_whitespace() || *b == 0;
    let from = v.iter().position(|b| !blank(b)).unwrap_or(v.len());
    let to = v.iter().rposition(|b| !blank(b)).map_or(from, |i| i + 1);
    &v[from..to]
}

/// What a column is known to hold.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Identity {
    Name,
    Place,
    Contact,
    Serial,
    /// Words a person wrote about a port or a part. Replaced where it stands and not looked for
    /// elsewhere: it is as likely to be `uplink` as a customer.
    Remark,
}

/// The columns whose whole value identifies the device, its owner or what it is connected to.
const IDENTITY_COLUMNS: &[(&[u32], Identity)] = &[
    (&[1, 3, 6, 1, 2, 1, 1, 4], Identity::Contact),
    (&[1, 3, 6, 1, 2, 1, 1, 5], Identity::Name),
    (&[1, 3, 6, 1, 2, 1, 1, 6], Identity::Place),
    (&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 18], Identity::Remark),
    (&[1, 3, 6, 1, 2, 1, 47, 1, 1, 1, 1, 11], Identity::Serial),
    (&[1, 3, 6, 1, 2, 1, 47, 1, 1, 1, 1, 14], Identity::Remark),
    (&[1, 3, 6, 1, 2, 1, 47, 1, 1, 1, 1, 15], Identity::Remark),
    (
        &[1, 3, 6, 1, 4, 1, 2011, 5, 25, 188, 1, 1],
        Identity::Serial,
    ),
    (&[1, 3, 6, 1, 4, 1, 2636, 3, 1, 3], Identity::Serial),
    (
        &[1, 3, 6, 1, 4, 1, 2636, 3, 40, 1, 4, 1, 1, 1, 2],
        Identity::Serial,
    ),
    (&[1, 3, 6, 1, 4, 1, 22610, 2, 4, 1, 6, 2], Identity::Serial),
    // The access points of a wireless controller.
    (
        &[1, 3, 6, 1, 4, 1, 2011, 6, 139, 13, 3, 3, 1, 2],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 2011, 6, 139, 13, 3, 3, 1, 4],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 2011, 6, 139, 13, 3, 3, 1, 5],
        Identity::Place,
    ),
    (&[1, 3, 6, 1, 4, 1, 14179, 1, 1, 1, 4], Identity::Serial),
    (&[1, 3, 6, 1, 4, 1, 14179, 2, 2, 1, 1, 3], Identity::Name),
    (&[1, 3, 6, 1, 4, 1, 14179, 2, 2, 1, 1, 4], Identity::Place),
    (&[1, 3, 6, 1, 4, 1, 14179, 2, 2, 1, 1, 17], Identity::Serial),
    (&[1, 3, 6, 1, 4, 1, 14179, 2, 2, 1, 1, 30], Identity::Place),
    (
        &[1, 3, 6, 1, 4, 1, 9, 9, 513, 1, 1, 1, 1, 5],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 9, 9, 513, 1, 1, 1, 1, 49],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 9, 9, 513, 1, 10, 2, 1, 1],
        Identity::Place,
    ),
    // Aruba: the controller, its access points and its networks, then the same of Instant.
    (&[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 1, 1, 1], Identity::Name),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 1, 1, 12],
        Identity::Serial,
    ),
    (&[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 2], Identity::Name),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 9],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 11],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 16, 1, 6],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 16, 1, 14],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 29],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 3, 1, 1],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 3],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 4],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 6],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 14],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 24],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 25],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 26],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 27],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 28],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 29],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 30],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 32],
        Identity::Place,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 42],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 5, 1, 16],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 7, 1, 2],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 8, 1, 1],
        Identity::Name,
    ),
    (&[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 1, 2], Identity::Name),
    (&[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 1, 3], Identity::Name),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 1, 7, 1, 2],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 2, 1, 1, 2],
        Identity::Name,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 2, 1, 1, 4],
        Identity::Serial,
    ),
    (
        &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 2, 3, 1, 3],
        Identity::Name,
    ),
];

/// `entPhysicalModelName`: the maker wrote it, so a device's name found in it is the model's name.
const MODEL_COLUMN: &[u32] = &[1, 3, 6, 1, 2, 1, 47, 1, 1, 1, 1, 13];

/// The shortest value that is looked for inside other values. Shorter ones occur by chance.
const MIN_LOOKED_FOR: usize = 4;
/// The shortest one that is digits only.
const MIN_DIGITS: usize = 8;
/// Where an OID's index can start: no column of a table is named by fewer arcs.
const MIN_COLUMN_ARCS: usize = 9;
/// The shortest run of characters in an index that is read as a name.
const MIN_INDEX_TEXT: usize = 6;

/// Values nobody chose, so replacing them everywhere would only damage the recording.
const COMMON_WORDS: &[&str] = &[
    "none",
    "null",
    "unknown",
    "default",
    "localhost",
    "switch",
    "router",
    "firewall",
    "n/a",
    "not specified",
    "public",
    "private",
];

/// Replaces what identifies the device and its owner, the same way each time.
#[derive(Default)]
pub(super) struct Masker {
    /// Lower-cased value -> replacement, longest first.
    known: Vec<(Vec<u8>, String)>,
    /// The ones among them that are also the model's name. They tell nobody apart, so they are
    /// replaced in the columns that hold a name and nowhere else.
    also_model: Vec<Vec<u8>>,
    counts: HashMap<&'static str, usize>,
    /// Words of the device's own description that name its maker or model.
    keep: Vec<String>,
    v4: HashMap<Ipv4Addr, Ipv4Addr>,
    v6: HashMap<Ipv6Addr, Ipv6Addr>,
    macs: HashMap<[u8; 6], [u8; 6]>,
    /// The replacements in `macs`. One read again must not change twice.
    issued: HashSet<[u8; 6]>,
    index_names: HashMap<Vec<u8>, Vec<u8>>,
}

impl Masker {
    /// `address` is the one the device is polled at.
    pub(super) fn new(address: IpAddr) -> Self {
        let mut m = Self::default();
        m.address(address);
        m
    }

    /// Learn from a range that was read, before any row of it is replaced: a name that turns up in
    /// an early row may only be recognisable by a later one.
    pub(super) fn learn(&mut self, rows: &[RawRow]) {
        for row in rows {
            if row.oid.starts_with(&[1, 3, 6, 1, 2, 1, 1, 1]) {
                if let RawValue::OctetString(v) = &row.value {
                    let is = yagra_discovery::identify(&String::from_utf8_lossy(v));
                    self.keep = [is.vendor, is.model]
                        .into_iter()
                        .flatten()
                        .map(|s| s.to_lowercase())
                        .collect();
                }
            }
        }
        for row in rows.iter().filter(|r| r.oid.starts_with(MODEL_COLUMN)) {
            if let RawValue::OctetString(v) = &row.value {
                let model = v.to_ascii_lowercase();
                let names = self.known.iter().filter(|(k, to)| {
                    to.starts_with("name-") && !self.also_model.contains(k) && holds(&model, k)
                });
                let names: Vec<Vec<u8>> = names.map(|(k, _)| k.clone()).collect();
                self.also_model.extend(names);
            }
        }
        for row in rows {
            match (&row.value, identity_of(&row.oid)) {
                (RawValue::OctetString(v), Some(what)) if what != Identity::Remark => {
                    self.learn_identity(v, what);
                }
                (RawValue::OctetString(v) | RawValue::Opaque(v), None) => {
                    self.octets(v.clone());
                }
                (RawValue::IpAddress(a), _) => {
                    self.ipv4(*a);
                }
                _ => {}
            }
        }
    }

    fn learn_identity(&mut self, value: &[u8], what: Identity) {
        let Ok(value) = std::str::from_utf8(trim(value)) else {
            return;
        };
        match what {
            Identity::Name => {
                // `sw-01.example.com` is also written without its domain, and the domain is on
                // every other device of the same owner.
                let (host, domain) = value.split_once('.').unwrap_or((value, ""));
                let host = self.look_for(host, "name");
                let domain = self.look_for(domain, "domain");
                if let (Some(h), Some(d)) = (host, domain) {
                    self.add(value, format!("{h}.{d}"));
                }
            }
            Identity::Place => {
                self.look_for(value, "place");
            }
            Identity::Contact => {
                self.look_for(value, "contact");
            }
            Identity::Serial => {
                self.look_for(value, "serial");
            }
            Identity::Remark => {}
        }
    }

    /// Look for `value` everywhere from now on. `None` when it is one that occurs by chance.
    fn look_for(&mut self, value: &str, word: &'static str) -> Option<String> {
        let lower = value.to_lowercase();
        let digits = value.bytes().all(|b| b.is_ascii_digit());
        if value.len() < if digits { MIN_DIGITS } else { MIN_LOOKED_FOR }
            || COMMON_WORDS.contains(&lower.as_str())
            || self.keep.contains(&lower)
        {
            return None;
        }
        if let Some((_, to)) = self.known.iter().find(|(k, _)| k == lower.as_bytes()) {
            return Some(to.clone());
        }
        let to = self.next(word);
        self.add(value, to.clone());
        Some(to)
    }

    fn add(&mut self, value: &str, to: String) {
        let lower = value.to_lowercase().into_bytes();
        if self.known.iter().any(|(k, _)| *k == lower) {
            return;
        }
        self.known.push((lower, to));
        self.known.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    }

    fn next(&mut self, word: &'static str) -> String {
        let n = self.counts.entry(word).or_default();
        *n += 1;
        format!("{word}-{n}")
    }

    /// The row as it may leave this poller.
    pub(super) fn apply(&mut self, row: RawRow) -> RawRow {
        let value = match (row.value, identity_of(&row.oid)) {
            (RawValue::OctetString(v), Some(what)) => {
                RawValue::OctetString(self.identity(&v, what))
            }
            (RawValue::OctetString(v), None) => RawValue::OctetString(self.octets(v)),
            (RawValue::Opaque(v), _) => RawValue::Opaque(self.octets(v)),
            (RawValue::IpAddress(a), _) => RawValue::IpAddress(self.ipv4(a)),
            // One may name a row of a table, index and all.
            (RawValue::ObjectId(v), _) => RawValue::ObjectId(self.index(v)),
            (other, _) => other,
        };
        RawRow {
            oid: self.index(row.oid),
            value,
        }
    }

    /// A column known to identify something: its whole value goes, whatever it is.
    fn identity(&mut self, value: &[u8], what: Identity) -> Vec<u8> {
        let bare = trim(value);
        if bare.is_empty() {
            return value.to_vec();
        }
        let lower = String::from_utf8_lossy(bare).to_lowercase().into_bytes();
        if let Some((_, to)) = self.known.iter().find(|(k, _)| *k == lower) {
            return to.clone().into_bytes();
        }
        let word = match what {
            Identity::Name => "name",
            Identity::Place => "place",
            Identity::Contact => "contact",
            Identity::Serial => "serial",
            Identity::Remark => "remark",
        };
        self.next(word).into_bytes()
    }

    fn octets(&mut self, v: Vec<u8>) -> Vec<u8> {
        if let Some(to) = self.binary(&v) {
            return to;
        }
        let v = self.words(v);
        match std::str::from_utf8(&v) {
            Ok(s) => self.text(s).into_bytes(),
            // Another encoding. An address in it is still written in ASCII, so each byte stands for
            // one character and goes back as it came.
            Err(_) => {
                let s: String = v.iter().map(|&b| char::from(b)).collect();
                let s = self.text(&s);
                s.chars()
                    .map(u8::try_from)
                    .collect::<Result<_, _>>()
                    .unwrap_or(v)
            }
        }
    }

    /// A MAC or an address carried as its bytes. Printable text of the same length is not one.
    fn binary(&mut self, v: &[u8]) -> Option<Vec<u8>> {
        if v.iter().all(|b| (0x20..0x7f).contains(b)) {
            return None;
        }
        if let Ok(mac) = <[u8; 6]>::try_from(v) {
            return Some(self.mac(mac).to_vec());
        }
        if let Ok(a) = <[u8; 4]>::try_from(v) {
            // Four bytes are as often a set of flags, so only an address nobody routes counts, and
            // one that was written as an address somewhere else.
            let a = Ipv4Addr::from(a);
            let shared = matches!(a.octets(), [100, 64..=127, ..]);
            return (a.is_private() || shared || self.v4.contains_key(&a))
                .then(|| self.ipv4(a).octets().to_vec());
        }
        if let Ok(a) = <[u8; 16]>::try_from(v) {
            let a = Ipv6Addr::from(a);
            let first = a.segments()[0];
            let used = first & 0xe000 == 0x2000 || first & 0xfe00 == 0xfc00 || first == 0xfe80;
            return used.then(|| self.ipv6(a).octets().to_vec());
        }
        None
    }

    /// The learned names inside a longer value, as whole words.
    fn words(&self, v: Vec<u8>) -> Vec<u8> {
        let mut v = v;
        for (from, to) in &self.known {
            if v.len() < from.len() || self.also_model.contains(from) {
                continue;
            }
            let lower = v.to_ascii_lowercase();
            let mut out = Vec::with_capacity(v.len());
            let mut i = 0;
            while i < v.len() {
                let end = i + from.len();
                if word_at(&lower, from, i) {
                    out.extend_from_slice(to.as_bytes());
                    i = end;
                } else {
                    out.push(v[i]);
                    i += 1;
                }
            }
            v = out;
        }
        v
    }

    /// Addresses, MACs and mail addresses written out in text.
    fn text(&mut self, s: &str) -> String {
        let s = yagra_common::mail_mask::mask_mail(s);
        let s = replace(mac_re(), &s, |m| {
            let hex: String = m.chars().filter(char::is_ascii_hexdigit).collect();
            let mut mac = [0u8; 6];
            for (i, b) in mac.iter_mut().enumerate() {
                *b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
            }
            // Twelve digits with nothing between them are as often a number of another kind.
            if m.len() == 12 && !self.macs.contains_key(&mac) {
                return None;
            }
            let mut digits = self
                .mac(mac)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
                .chars()
                .collect::<Vec<_>>()
                .into_iter();
            Some(
                m.chars()
                    .map(|c| {
                        if c.is_ascii_hexdigit() {
                            digits.next().unwrap_or(c)
                        } else {
                            c
                        }
                    })
                    .collect(),
            )
        });
        let s = replace(v4_re(), &s, |m| {
            Some(self.ipv4(m.parse().ok()?).to_string())
        });
        replace(v6_re(), &s, |m| {
            Some(self.ipv6(m.parse().ok()?).to_string())
        })
    }

    /// An index that spells out an address or MAC seen in a value, or a name.
    fn index(&mut self, mut oid: Vec<u32>) -> Vec<u32> {
        let byte = |a: &u32| u8::try_from(*a).ok();
        for i in MIN_COLUMN_ARCS..oid.len() {
            if let Some(w) = oid.get(i..i + 16) {
                let w: Option<Vec<u8>> = w.iter().map(byte).collect();
                if let Some(to) = w
                    .and_then(|w| <[u8; 16]>::try_from(w).ok())
                    .and_then(|a| self.v6.get(&Ipv6Addr::from(a)))
                {
                    for (arc, b) in oid[i..].iter_mut().zip(to.octets()) {
                        *arc = u32::from(b);
                    }
                }
            }
            if let Some(w) = oid.get(i..i + 6) {
                let w: Option<Vec<u8>> = w.iter().map(byte).collect();
                if let Some(to) = w
                    .and_then(|w| <[u8; 6]>::try_from(w).ok())
                    .and_then(|m| self.macs.get(&m))
                {
                    for (arc, b) in oid[i..].iter_mut().zip(to) {
                        *arc = u32::from(*b);
                    }
                }
            }
            if let Some(w) = oid.get(i..i + 4) {
                let w: Option<Vec<u8>> = w.iter().map(byte).collect();
                if let Some(to) = w
                    .and_then(|w| <[u8; 4]>::try_from(w).ok())
                    .and_then(|a| self.v4.get(&Ipv4Addr::from(a)))
                {
                    for (arc, b) in oid[i..].iter_mut().zip(to.octets()) {
                        *arc = u32::from(b);
                    }
                }
            }
        }
        let printable = |a: &u32| (0x20..0x7f).contains(a);
        let mut i = MIN_COLUMN_ARCS;
        while i < oid.len() {
            let run = oid[i..].iter().take_while(|a| printable(a)).count();
            if run >= MIN_INDEX_TEXT {
                let text: Vec<u8> = oid[i..i + run].iter().filter_map(byte).collect();
                let letters = text.iter().filter(|b| b.is_ascii_alphabetic()).count();
                if letters * 2 >= run {
                    let n = self.index_names.len() + 1;
                    let to = self.index_names.entry(text).or_insert_with(|| {
                        // The same length, because the length is an arc of its own in front of it.
                        format!("x{n:0width$}", width = run - 1).into_bytes()
                    });
                    for (arc, b) in oid[i..i + run].iter_mut().zip(to.iter()) {
                        *arc = u32::from(*b);
                    }
                }
            }
            i += run.max(1);
        }
        oid
    }

    fn address(&mut self, a: IpAddr) {
        match a {
            IpAddr::V4(a) => {
                self.ipv4(a);
            }
            IpAddr::V6(a) => {
                self.ipv6(a);
            }
        }
    }

    fn ipv4(&mut self, a: Ipv4Addr) -> Ipv4Addr {
        let bits = u32::from(a);
        let mask = bits.leading_ones() + bits.trailing_zeros() == 32 && bits.leading_ones() >= 8;
        if a.is_unspecified() || a.is_loopback() || a.is_multicast() || mask || ours_v4(a) {
            return a;
        }
        // 198.18.0.0/15, the range set aside for test equipment.
        let n = u32::try_from(self.v4.len() + 1).unwrap_or(1) & 0x1_ffff;
        *self
            .v4
            .entry(a)
            .or_insert_with(|| Ipv4Addr::from(0xc612_0000 + n))
    }

    fn ipv6(&mut self, a: Ipv6Addr) -> Ipv6Addr {
        if a.is_unspecified() || a.is_loopback() || a.is_multicast() || ours_v6(a) {
            return a;
        }
        let n = self.v6.len() as u128 + 1;
        *self
            .v6
            .entry(a)
            .or_insert_with(|| Ipv6Addr::from((0x2001_0db8_u128 << 96) + n))
    }

    /// The first half says who made the part, which is worth keeping; the second half is the part.
    fn mac(&mut self, m: [u8; 6]) -> [u8; 6] {
        if m == [0; 6] || m == [0xff; 6] || self.issued.contains(&m) {
            return m;
        }
        let n = self.macs.len() + 1;
        let to = *self.macs.entry(m).or_insert_with(|| {
            let [_, .., a, b, c] = n.to_be_bytes();
            [m[0], m[1], m[2], a, b, c]
        });
        self.issued.insert(to);
        to
    }
}

/// Whether `word` stands in `v` at `i`, as a whole word.
fn word_at(v: &[u8], word: &[u8], i: usize) -> bool {
    let end = i + word.len();
    v.get(i..end) == Some(word)
        && (i == 0 || !v[i - 1].is_ascii_alphanumeric())
        && v.get(end).is_none_or(|b| !b.is_ascii_alphanumeric())
}

fn holds(v: &[u8], word: &[u8]) -> bool {
    (0..v.len()).any(|i| word_at(v, word, i))
}

/// An address this module made. Text can be looked at more than once, and must not change twice.
fn ours_v4(a: Ipv4Addr) -> bool {
    matches!(a.octets(), [198, 18 | 19, ..])
}

fn ours_v6(a: Ipv6Addr) -> bool {
    a.segments()[..2] == [0x2001, 0x0db8]
}

fn identity_of(oid: &[u32]) -> Option<Identity> {
    IDENTITY_COLUMNS
        .iter()
        .find(|(column, _)| oid.starts_with(column))
        .map(|(_, what)| *what)
}

/// Replace each match that stands on its own: not part of a longer word or number, and not a
/// version. `to` may decline one, and so may either rule.
///
/// The search goes on one character after a match that was declined, not behind it: in
/// `MAC:00:1b:…` the first thing shaped like a MAC starts inside the label, and the real one would
/// be stepped over with it.
fn replace(re: &Regex, s: &str, mut to: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let (mut copied, mut from) = (0, 0);
    while let Some(m) = re.find_at(s, from) {
        let replaced = if stands_alone(&s[..m.start()], &s[m.end()..]) {
            to(m.as_str())
        } else {
            None
        };
        if let Some(new) = replaced {
            out.push_str(&s[copied..m.start()]);
            out.push_str(&new);
            copied = m.end();
            from = m.end();
        } else {
            // Each pattern starts with an ASCII character.
            from = m.start() + 1;
        }
    }
    out.push_str(&s[copied..]);
    out
}

/// Whether what stands between these two is a whole address, and not one called a version.
///
/// A colon before it does not join it to anything: it ends a label (`ip:10.1.2.3`), and a longer
/// address was already matched from its own start.
fn stands_alone(before: &str, after: &str) -> bool {
    let digit = |c: char| c.is_ascii_digit();
    let joined = before.ends_with(|c: char| c.is_ascii_alphanumeric())
        || before.strip_suffix('.').is_some_and(|b| b.ends_with(digit))
        || after.starts_with(|c: char| c.is_ascii_alphanumeric())
        || after
            .strip_prefix('.')
            .is_some_and(|a| a.starts_with(digit));
    let before = before.trim_end_matches([' ', ':', '=']);
    // The whole word: `server` ends in one of these too.
    let word = before
        .rfind(|c: char| !c.is_ascii_alphabetic())
        .map_or(before, |i| &before[i..])
        .trim_start_matches(|c: char| !c.is_ascii_alphabetic());
    let version = ["version", "release", "ver", "rev", "revision", "firmware"]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w));
    !joined && !version
}

fn compiled(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| {
        // Three constants, each matched by a test below.
        #[allow(clippy::unwrap_used)]
        Regex::new(pattern).unwrap()
    })
}

fn mac_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    compiled(
        &RE,
        r"(?i)[0-9a-f]{2}(?::[0-9a-f]{2}){5}|[0-9a-f]{2}(?:-[0-9a-f]{2}){5}|[0-9a-f]{4}(?:[.-][0-9a-f]{4}){2}|[0-9a-f]{12}",
    )
}

fn v4_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    compiled(&RE, r"[0-9]{1,3}(?:\.[0-9]{1,3}){3}")
}

fn v6_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    compiled(&RE, r"[0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(oid: &str, value: RawValue) -> RawRow {
        RawRow {
            oid: oid.split('.').map(|a| a.parse().unwrap()).collect(),
            value,
        }
    }

    fn text(oid: &str, s: &str) -> RawRow {
        row(oid, RawValue::OctetString(s.as_bytes().to_vec()))
    }

    fn shown(r: RawRow) -> String {
        match r.value {
            RawValue::OctetString(v) => String::from_utf8(v).unwrap(),
            other => format!("{other:?}"),
        }
    }

    const VENDOR: &str = "1.3.6.1.4.1.2011.9.9.1";

    fn learned() -> Masker {
        let mut m = Masker::new("10.1.2.3".parse().unwrap());
        m.learn(&[
            text(
                "1.3.6.1.2.1.1.1.0",
                "Huawei S5735 Version 5.170.0.1 on sw-east",
            ),
            text("1.3.6.1.2.1.1.4.0", "Alex"),
            text("1.3.6.1.2.1.1.5.0", "sw-east.corp.example.net"),
            text("1.3.6.1.2.1.1.6.0", "Rack 12"),
            text("1.3.6.1.2.1.47.1.1.1.1.11.1", "SER0123456"),
        ]);
        m
    }

    #[test]
    fn a_name_is_replaced_the_same_way_wherever_it_is_written() {
        let mut m = learned();
        assert_eq!(
            shown(m.apply(text("1.3.6.1.2.1.1.5.0", "sw-east.corp.example.net"))),
            "name-1.domain-1"
        );
        assert_eq!(
            shown(m.apply(text(
                "1.3.6.1.2.1.1.1.0",
                "Huawei S5735 Version 5.170.0.1 on sw-east"
            ))),
            "Huawei S5735 Version 5.170.0.1 on name-1",
            "the maker, the model and the version stay"
        );
        assert_eq!(
            shown(m.apply(text(VENDOR, "host=SW-EAST, sn=SER0123456"))),
            "host=name-1, sn=serial-1"
        );
        assert_eq!(
            shown(m.apply(text(VENDOR, "sw-eastern"))),
            "sw-eastern",
            "whole words only"
        );
        assert_eq!(
            shown(m.apply(text("1.3.6.1.2.1.1.4.0", "Alex"))),
            "contact-1"
        );
        assert_eq!(
            shown(m.apply(text("1.3.6.1.2.1.1.6.0", ""))),
            "",
            "nothing stays nothing"
        );
        assert_eq!(
            shown(m.apply(text("1.3.6.1.2.1.31.1.1.1.18.3", "customer A"))),
            "remark-1"
        );
    }

    /// A device named after its maker would otherwise take the maker out of its own description.
    #[test]
    fn a_device_named_after_its_maker_does_not_lose_the_maker() {
        let mut m = Masker::default();
        m.learn(&[
            text("1.3.6.1.2.1.1.1.0", "Huawei Versatile Routing Platform"),
            text("1.3.6.1.2.1.1.5.0", "HUAWEI"),
        ]);
        assert_eq!(shown(m.apply(text(VENDOR, "HUAWEI board"))), "HUAWEI board");
        assert_eq!(
            shown(m.apply(text("1.3.6.1.2.1.1.5.0", "HUAWEI"))),
            "name-1"
        );
    }

    /// Measured on an access point somebody had named after its model.
    #[test]
    fn a_device_named_after_its_model_does_not_lose_the_model() {
        let model = "1.3.6.1.2.1.47.1.1.1.1.13.1";
        let mut m = Masker::default();
        m.learn(&[text("1.3.6.1.2.1.1.5.0", "AP100i")]);
        m.learn(&[text(model, "AIR-AP100I-B-K9")]);
        assert_eq!(
            shown(m.apply(text(model, "AIR-AP100I-B-K9"))),
            "AIR-AP100I-B-K9"
        );
        for _ in 0..2 {
            assert_eq!(
                shown(m.apply(text("1.3.6.1.2.1.1.5.0", "AP100i"))),
                "name-1"
            );
        }
        let mut m = Masker::default();
        m.learn(&[text("1.3.6.1.2.1.1.5.0", "sw-east")]);
        m.learn(&[text(model, "S5735")]);
        assert_eq!(shown(m.apply(text(VENDOR, "on sw-east"))), "on name-1");
    }

    /// A controller writes its access points' names all over its own range.
    #[test]
    fn the_names_of_access_points_are_replaced() {
        let mut m = Masker::default();
        let rows = [
            text("1.3.6.1.4.1.9.9.513.1.1.1.1.5.2.0.94.0.83.1", "ap-east-1"),
            text("1.3.6.1.4.1.9.9.513.1.1.1.1.49.2.0.94.0.83.1", "Room 4"),
            text("1.3.6.1.4.1.9.9.513.4.1.1.1.1.2.0.94.0.83.1", "ap-east-1"),
            text("1.3.6.1.4.1.14179.2.2.1.1.3.2.0.94.0.83.1", "ap-east-1"),
            text(
                "1.3.6.1.4.1.2011.6.139.13.3.3.1.4.2.0.94.0.83.1",
                "ap-east-1",
            ),
        ];
        m.learn(&rows);
        let got: Vec<String> = rows.into_iter().map(|r| shown(m.apply(r))).collect();
        assert_eq!(got, ["name-1", "place-1", "name-1", "name-1", "name-1"]);
    }

    #[test]
    fn addresses_and_macs_are_replaced_in_text_in_bytes_and_in_an_index() {
        let mut m = learned();
        let rows = [
            text(VENDOR, "peer 10.1.2.3 via 192.168.7.9 mask 255.255.255.0"),
            row(VENDOR, RawValue::IpAddress("192.168.7.9".parse().unwrap())),
            row(
                VENDOR,
                RawValue::OctetString(vec![0x00, 0x1b, 0x21, 0xaa, 0xbb, 0xcc]),
            ),
            text(VENDOR, "001b-21aa-bbcc and 00:1B:21:AA:BB:CC"),
            text(VENDOR, "fd12:3456::5 a@b.example"),
        ];
        m.learn(&rows);
        let got: Vec<RawRow> = rows.into_iter().map(|r| m.apply(r)).collect();
        assert_eq!(
            shown(got[0].clone()),
            "peer 198.18.0.1 via 198.18.0.2 mask 255.255.255.0"
        );
        assert_eq!(
            got[1].value,
            RawValue::IpAddress("198.18.0.2".parse().unwrap())
        );
        assert_eq!(
            got[2].value,
            RawValue::OctetString(vec![0x00, 0x1b, 0x21, 0, 0, 1])
        );
        assert_eq!(
            shown(got[3].clone()),
            "001b-2100-0001 and 00:1b:21:00:00:01"
        );
        assert_eq!(shown(got[4].clone()), "2001:db8::1 user@example.com");

        let by_address = m.apply(row(
            "1.3.6.1.4.1.2011.9.9.1.1.192.168.7.9.80",
            RawValue::Integer(1),
        ));
        assert_eq!(by_address.oid[11..], [198, 18, 0, 2, 80]);
        let by_mac = m.apply(row(
            "1.3.6.1.4.1.2011.9.9.1.1.0.27.33.170.187.204",
            RawValue::Integer(1),
        ));
        assert_eq!(by_mac.oid[11..], [0, 27, 33, 0, 0, 1]);
    }

    /// The places an address was not looked for in: an IPv6 one in an index, a value that names a
    /// row, bytes of a type the maker chose, text in another encoding, and a MAC without separators.
    #[test]
    fn an_address_is_replaced_in_the_rarer_places_too() {
        let mut m = learned();
        let v6: Ipv6Addr = "fd12:3456::5".parse().unwrap();
        m.learn(&[
            text(VENDOR, "fd12:3456::5 00:1b:21:aa:bb:cc 100.64.3.4"),
            row(VENDOR, RawValue::IpAddress("203.0.113.9".parse().unwrap())),
        ]);
        let arcs: Vec<String> = v6.octets().iter().map(u8::to_string).collect();
        let to: Vec<u32> = "2001:db8::1"
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets()
            .map(u32::from)
            .to_vec();
        let got = m.apply(row(
            &format!("{VENDOR}.16.{}", arcs.join(".")),
            RawValue::Integer(1),
        ));
        assert_eq!(got.oid[11..], to);

        let named = row(&format!("{VENDOR}.10.1.2.3"), RawValue::Integer(1)).oid;
        let RawValue::ObjectId(got) = m.apply(row(VENDOR, RawValue::ObjectId(named))).value else {
            panic!("the type changed");
        };
        assert_eq!(got[10..], [198, 18, 0, 1]);

        let got = m.apply(row(VENDOR, RawValue::Opaque(b"peer 10.1.2.3".to_vec())));
        assert_eq!(got.value, RawValue::Opaque(b"peer 198.18.0.1".to_vec()));

        let got = m.apply(row(
            VENDOR,
            RawValue::OctetString(b"\x83\x4b ip 10.1.2.3".to_vec()),
        ));
        assert_eq!(
            got.value,
            RawValue::OctetString(b"\x83\x4b ip 198.18.0.1".to_vec())
        );

        assert_eq!(shown(m.apply(text(VENDOR, "001B21AABBCC"))), "001b21000001");
        assert_eq!(shown(m.apply(text(VENDOR, "123456789012"))), "123456789012");

        // Four bytes: a shared address, and a public one that was seen as an address.
        for (bytes, to) in [
            ([100, 64, 3, 4], [198, 18, 0, 2]),
            ([203, 0, 113, 9], [198, 18, 0, 3]),
        ] {
            let got = m.apply(row(VENDOR, RawValue::OctetString(bytes.to_vec())));
            assert_eq!(got.value, RawValue::OctetString(to.to_vec()));
        }
    }

    #[test]
    fn a_label_or_a_word_like_version_does_not_hide_an_address() {
        let mut m = learned();
        for (written, sent) in [
            ("server 192.168.7.9", "server 198.18.0.2"),
            ("Driver 192.168.7.9", "Driver 198.18.0.2"),
            ("ip:192.168.7.9", "ip:198.18.0.2"),
            ("host.192.168.7.9", "host.198.18.0.2"),
            ("::ffff:192.168.7.9", "::ffff:198.18.0.2"),
            ("MAC:00:1b:21:aa:bb:cc", "MAC:00:1b:21:00:00:01"),
            ("ip:fd12:3456::5", "ip:2001:db8::1"),
        ] {
            assert_eq!(shown(m.apply(text(VENDOR, written))), sent);
        }
        for kept in [
            "Version: 10.1.2.4",
            "rev 10.1.2.4",
            "1.3.6.1.4.1.2011.5",
            "é 12:30:59",
        ] {
            assert_eq!(shown(m.apply(text(VENDOR, kept))), kept);
        }
    }

    /// A number or a set of flags that happens to be four or six bytes, and a dotted number that is
    /// not an address, stay as they are.
    #[test]
    fn what_only_looks_like_an_address_stays() {
        let mut m = learned();
        for r in [
            text(VENDOR, "V200R019C10 (1.3.6.1.4.1.2011) 12:30:59"),
            text(VENDOR, "Firmware 10.1.2.4"),
            row(VENDOR, RawValue::OctetString(vec![0x80, 0, 0, 0])),
            row(VENDOR, RawValue::OctetString(vec![0; 6])),
            text(VENDOR, "Fan-01"),
        ] {
            assert_eq!(m.apply(r.clone()).value, r.value);
        }
    }

    #[test]
    fn a_name_spelled_out_in_an_index_keeps_its_length_and_not_its_letters() {
        let mut m = learned();
        let oid = |s: &str| {
            let arcs: Vec<String> = s.bytes().map(|b| b.to_string()).collect();
            format!("1.3.6.1.4.1.2011.9.9.1.{}.{}", s.len(), arcs.join("."))
        };
        let a = m.apply(row(&oid("guestwifi"), RawValue::Integer(1)));
        let b = m.apply(row(&oid("staffwifi"), RawValue::Integer(1)));
        let again = m.apply(row(&oid("guestwifi"), RawValue::Integer(2)));
        assert_eq!(a.oid.len(), 10 + 1 + 9);
        assert_eq!(a.oid[10], 9);
        assert_eq!(a.oid, again.oid);
        assert_ne!(a.oid, b.oid);
        assert_ne!(a.oid[11], u32::from(b'g'));
        let numbers = "1.3.6.1.4.1.2011.9.9.1.40.41.42.43.44.45.46";
        assert_eq!(
            m.apply(row(numbers, RawValue::Integer(1))).oid,
            row(numbers, RawValue::Integer(1)).oid
        );
    }

    /// An access point's name, serial and place, and the controller's own serial.
    #[test]
    fn an_aruba_controller_and_its_access_points_are_named_no_more() {
        let mut m = Masker::default();
        let rows = [
            ("1.3.6.1.4.1.14823.2.2.1.2.1.29.0", "CT0000001"),
            ("1.3.6.1.4.1.14823.2.2.1.5.2.1.4.1.3.1", "lobby-ap-01"),
            ("1.3.6.1.4.1.14823.2.2.1.5.2.1.4.1.6.1", "CN0000002"),
            ("1.3.6.1.4.1.14823.2.2.1.5.2.1.4.1.32.1", "2nd floor, east"),
            ("1.3.6.1.4.1.14823.2.3.3.1.2.1.1.4.1", "CN0000003"),
        ]
        .map(|(oid, v)| text(oid, v));
        m.learn(&rows);
        for r in rows {
            assert_ne!(m.apply(r.clone()).value, r.value, "{:?}", r.oid);
        }
    }

    #[test]
    fn a_row_holding_a_credential_is_found() {
        let s = Secrets::new(
            vec!["another-devices-key".to_owned(), "ro7".to_owned()],
            vec!["ro7".to_owned()],
        );
        for (value, held) in [
            ("ro7", true),
            ("ro7 \0", true),
            ("ro700", false),
            ("x another-devices-key y", true),
            ("https://u:hunter2secret@example.com/", true),
            ("GigabitEthernet0/0/1", false),
        ] {
            assert_eq!(s.in_row(&text(VENDOR, value)), held, "{value}");
        }
        let arcs: Vec<String> = b"another-devices-key".iter().map(u8::to_string).collect();
        assert!(s.in_row(&row(
            &format!("{VENDOR}.{}", arcs.join(".")),
            RawValue::Integer(1)
        )));
        // `ro7`, too short to be looked for everywhere: as a whole index, and not inside one.
        for (index, held) in [
            ("3.114.111.55.1", true),
            ("114.111.55", true),
            ("9.114.111.55.1", false),
        ] {
            let r = row(&format!("{VENDOR}.{index}"), RawValue::Integer(1));
            assert_eq!(s.in_row(&r), held, "{index}");
            let names_it = row(VENDOR, RawValue::ObjectId(r.oid));
            assert_eq!(s.in_row(&names_it), held, "a value that names {index}");
        }
        let none = Secrets::new(Vec::new(), vec![String::new()]);
        assert!(!none.in_row(&text(VENDOR, "")), "no credential is not one");
    }
}
