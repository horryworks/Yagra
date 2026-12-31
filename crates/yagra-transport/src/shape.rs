// SPDX-License-Identifier: AGPL-3.0-only
//! The shape of what a cloud service answered (ADR-299 decision 14): field names, types, counts and
//! the values of a few named fields. It goes into a problem report, so that a service nobody here can
//! connect to can be compared with its specification.
//!
//! 🚨 **It must hold nothing that says whose network it is.** Two rules, both allow-lists:
//!
//! * **A value is kept only for a field the caller names** ([`Keep`]), and then only as a short word
//!   or a range of numbers. Of every other field there is the type and the count.
//! * **A name is kept only when it is a field's name.** An object can be keyed by a port, a MAC or a
//!   name somebody chose, so below a row's own fields a name outside the specification becomes `*`.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

/// How a named field's values are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// Each different short word, counted.
    Word,
    /// The smallest and the largest.
    Number,
    /// A Unix time in seconds: how long ago it was.
    Age,
}

/// What one read of a service came back with.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ReadShape {
    /// Which read it was, with no id in it.
    pub read: &'static str,
    /// `ok`, or the token of the failure.
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub millis: u64,
    pub bytes: usize,
    /// What the service's paging headers said, when it sent them.
    pub header_total: Option<usize>,
    pub header_limit: Option<usize>,
    /// Rows on the one page that was read, by what kind of row each is.
    pub rows: BTreeMap<String, RowsShape>,
}

/// The rows of one kind.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct RowsShape {
    pub count: usize,
    pub fields: BTreeMap<String, FieldShape>,
}

/// One field, over every row that has it.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct FieldShape {
    /// How often it was each JSON type. A row without the field counts in none.
    pub types: BTreeMap<&'static str, usize>,
    /// The most items a list or an object of this field held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub most_items: Option<usize>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub words: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// Seconds before the read: the median, then the largest of the freshest 95 %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_secs: Option<[i64; 2]>,
    #[serde(skip)]
    ages: Vec<i64>,
}

/// How deep a row is followed.
const MAX_DEPTH: usize = 6;
/// The most fields one kind of row is described by.
const MAX_FIELDS: usize = 2_000;
/// The most different words one field keeps.
const MAX_WORDS: usize = 40;

/// Describes rows.
pub(crate) struct Describer<'a> {
    /// The specification's field names.
    pub known: &'a dyn Fn(&str) -> bool,
    /// What to keep of the field at a path. `*` and `[]` never match a named field.
    pub keep: &'a dyn Fn(&str) -> Option<Keep>,
    pub now_unix: i64,
}

impl Describer<'_> {
    /// Add one row.
    pub(crate) fn add(&self, to: &mut RowsShape, row: &Value) {
        to.count += 1;
        match row {
            Value::Object(fields) => {
                for (name, value) in fields {
                    // An answer's own fields are the service's, never named by a person, so one the
                    // specification does not have is worth reading: it is what the report is for.
                    let name = if (self.known)(name) || is_field_name(name) {
                        name
                    } else {
                        "*"
                    };
                    self.field(to, name.to_owned(), value, 1);
                }
            }
            other => self.field(to, "(row)".to_owned(), other, MAX_DEPTH),
        }
    }

    fn field(&self, to: &mut RowsShape, path: String, value: &Value, depth: usize) {
        if !to.fields.contains_key(&path) && to.fields.len() >= MAX_FIELDS {
            return;
        }
        let f = to.fields.entry(path.clone()).or_default();
        *f.types.entry(type_name(value)).or_default() += 1;
        match value {
            Value::Object(o) => f.most_items = f.most_items.max(Some(o.len())),
            Value::Array(a) => f.most_items = f.most_items.max(Some(a.len())),
            scalar => {
                if let Some(keep) = (self.keep)(&path) {
                    self.value(f, keep, scalar);
                }
            }
        }
        if depth >= MAX_DEPTH {
            return;
        }
        match value {
            Value::Object(o) => {
                for (name, v) in o {
                    let name = if (self.known)(name) { name } else { "*" };
                    self.field(to, format!("{path}.{name}"), v, depth + 1);
                }
            }
            Value::Array(items) => {
                for v in items {
                    self.field(to, format!("{path}[]"), v, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn value(&self, f: &mut FieldShape, keep: Keep, value: &Value) {
        let number = match value {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
        .filter(|n: &f64| n.is_finite());
        match keep {
            Keep::Word => {
                let word = match value {
                    Value::Bool(b) => b.to_string(),
                    Value::String(s) if is_word(s) => s.clone(),
                    Value::String(_) => "(other text)".to_owned(),
                    _ => return,
                };
                if f.words.contains_key(&word) || f.words.len() < MAX_WORDS {
                    *f.words.entry(word).or_default() += 1;
                }
            }
            Keep::Number => {
                if let Some(n) = number {
                    f.min = Some(f.min.map_or(n, |m| m.min(n)));
                    f.max = Some(f.max.map_or(n, |m| m.max(n)));
                }
            }
            Keep::Age => {
                if let Some(n) = number {
                    #[allow(clippy::cast_possible_truncation)] // a time in seconds; `as` saturates
                    f.ages.push(self.now_unix.saturating_sub(n as i64));
                }
            }
        }
    }
}

impl RowsShape {
    /// Turn the collected ages into what is reported of them.
    pub(crate) fn finish(&mut self) {
        for f in self.fields.values_mut() {
            f.ages.sort_unstable();
            if let (Some(mid), Some(late)) = (
                f.ages.get(f.ages.len() / 2),
                f.ages.get(f.ages.len().saturating_sub(1) * 95 / 100),
            ) {
                f.age_secs = Some([*mid, *late]);
            }
            f.ages = Vec::new();
        }
    }
}

const fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "text",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

/// `snake_case` holding a letter no hexadecimal number has, which an id or a MAC never is.
fn is_field_name(name: &str) -> bool {
    name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.contains(|c: char| matches!(c, 'g'..='z'))
}

/// A state, a model or a version: short, and neither an IP address nor a MAC.
pub(crate) fn is_word(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' '))
        && s.parse::<std::net::IpAddr>().is_err()
        && yagra_common::mac::parse_typed_mac(s).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shape(rows: &[Value]) -> RowsShape {
        let d = Describer {
            known: &|n| matches!(n, "status" | "port_stat" | "up" | "cpu_util" | "last_seen"),
            keep: &|p| match p {
                "status" => Some(Keep::Word),
                "cpu_util" => Some(Keep::Number),
                "last_seen" => Some(Keep::Age),
                _ => None,
            },
            now_unix: 1_000,
        };
        let mut out = RowsShape::default();
        for r in rows {
            d.add(&mut out, r);
        }
        out.finish();
        out
    }

    #[test]
    fn a_field_is_described_by_its_types_and_only_a_named_ones_values() {
        let s = shape(&[
            json!({"status": "connected", "cpu_util": 5, "last_seen": 990, "name": "ap-secret"}),
            json!({"status": "connected", "cpu_util": "31", "last_seen": 400, "name": null}),
            json!({"status": "x".repeat(41), "newer_field": [1, 2]}),
        ]);
        assert_eq!(s.count, 3);
        let status = &s.fields["status"];
        assert_eq!(
            (status.words["connected"], status.words["(other text)"]),
            (2, 1)
        );
        let cpu = &s.fields["cpu_util"];
        assert_eq!((cpu.min, cpu.max), (Some(5.0), Some(31.0)));
        assert_eq!((cpu.types["number"], cpu.types["text"]), (1, 1));
        assert_eq!(s.fields["last_seen"].age_secs, Some([600, 10]));
        // A field the specification does not have is named, and its value is not.
        assert_eq!(s.fields["newer_field"].most_items, Some(2));
        assert_eq!(s.fields["name"].types["null"], 1);
        assert!(!serde_json::to_string(&s).unwrap().contains("secret"));
    }

    /// A key can be a port, a MAC, a site variable somebody named, or an address.
    #[test]
    fn a_key_that_may_be_somebodys_name_becomes_a_star() {
        let s = shape(&[json!({
            "port_stat": {"ge-0/0/1": {"up": true, "tokyo": 1}, "tokyo_uplink": {"up": false}},
            "aabbccddeeff": 1, "192.0.2.1": 1, "Tokyo": 1,
        })]);
        let names: Vec<&str> = s.fields.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "*",
                "port_stat",
                "port_stat.*",
                "port_stat.*.*",
                "port_stat.*.up"
            ]
        );
        assert_eq!(s.fields["*"].types["number"], 3);
        assert_eq!(s.fields["port_stat.*.up"].types["boolean"], 2);
    }

    #[test]
    fn a_word_is_never_an_address() {
        for no in [
            "192.0.2.1",
            "2001:db8::1",
            "02:00:00:00:00:01",
            "02-00-00-00-00-01",
            "020000000001",
            "a@b",
            "",
        ] {
            assert!(!is_word(no), "{no}");
        }
        assert!(is_word("0.14.29313") && is_word("EX4100-48P"));
    }

    #[test]
    fn a_row_that_is_no_object_and_an_endless_one_are_both_described() {
        let mut deep = json!(1);
        for _ in 0..50 {
            deep = json!({ "up": deep });
        }
        let s = shape(&[json!("text"), deep]);
        assert_eq!(s.fields["(row)"].types["text"], 1);
        assert_eq!(s.fields.len(), 1 + MAX_DEPTH);
    }
}
