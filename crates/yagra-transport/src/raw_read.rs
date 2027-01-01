// SPDX-License-Identifier: AGPL-3.0-only
//! Reading an SNMP tree as the device answers it, one page at a time (ADR-297 stage 4).
//!
//! Every other walk here reduces a value to what a metric or a screen needs, and the wire type is
//! lost on the way. A device support request keeps the answer itself, so that a simulated agent can
//! give it back unchanged. This module is that reader: it asks for the page after an OID and hands
//! over the rows with their types. **Which trees are read, how fast and how far is the caller's**
//! (`yagra-poller`'s `device_read`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use async_trait::async_trait;
use snmp2::{AsyncSession, Oid};
use yagra_common::SnmpCredential;

use crate::snmp_v2c::{
    Binding, BulkResult, ObjectIdentifier, ObjectValue, Snmp2cClient, SnmpClientError,
};
use crate::walk_budget::{ColumnOutcome, SNMP_PORT};
use crate::TransportError;

/// One value, with the type it had on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawValue {
    Integer(i64),
    Counter32(u32),
    Unsigned32(u32),
    TimeTicks(u32),
    Counter64(u64),
    OctetString(Vec<u8>),
    Opaque(Vec<u8>),
    IpAddress(Ipv4Addr),
    ObjectId(Vec<u32>),
}

/// One row of an agent's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRow {
    pub oid: Vec<u32>,
    pub value: RawValue,
}

/// The rows after one OID, in OID order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawPage {
    pub rows: Vec<RawRow>,
    /// The agent has nothing after the last row.
    pub end: bool,
}

/// Why a page did not arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawReadError {
    /// Nothing came back in time.
    Silent,
    /// The agent answered, and not with rows: an error status, a report, a reply that could not be
    /// read. Says which, in words that carry nothing of the device's.
    Complained(&'static str),
}

/// An open conversation with one agent.
#[async_trait]
pub trait RawSnmpSession: Send {
    /// The `max_rows` rows after `after`.
    async fn page_after(&mut self, after: &[u32], max_rows: u32) -> Result<RawPage, RawReadError>;
}

/// Open a conversation. For SNMPv3 this runs engine discovery, so a silent device or a refused
/// user is found here; for v2c nothing is sent yet.
pub(crate) async fn open(
    target: IpAddr,
    credential: &SnmpCredential,
    timeout: Duration,
) -> Result<Box<dyn RawSnmpSession>, TransportError> {
    match credential {
        SnmpCredential::V2c(community) => {
            let addr = SocketAddr::new(target, SNMP_PORT);
            let client = Snmp2cClient::new(addr, community.clone().into_bytes(), timeout)
                .await
                .map_err(|e| TransportError::Io(format!("snmp connect {addr}: {e}")))?;
            Ok(Box::new(V2c(client)))
        }
        SnmpCredential::V3(params) => Ok(Box::new(V3 {
            session: Some(crate::snmp_v3::open_session(target, params, timeout).await?),
            target,
            params: params.clone(),
            timeout,
        })),
    }
}

struct V2c(Snmp2cClient);

#[async_trait]
impl RawSnmpSession for V2c {
    async fn page_after(&mut self, after: &[u32], max_rows: u32) -> Result<RawPage, RawReadError> {
        let cursor =
            ObjectIdentifier::try_from(after).map_err(|()| RawReadError::Complained("position"))?;
        match self.0.get_bulk_or_end(&cursor, max_rows).await {
            Ok(page) => Ok(page_of(page)),
            Err(e) if matches!(crate::snmp::outcome_of(&e), ColumnOutcome::Failed) => {
                Err(RawReadError::Silent)
            }
            Err(e) => Err(RawReadError::Complained(what_of(&e))),
        }
    }
}

struct V3 {
    /// `None` after a page that timed out. The reply may still arrive, and this session would read
    /// it as the answer to the next request (ADR-161), so the next page opens a new one.
    session: Option<AsyncSession>,
    target: IpAddr,
    params: yagra_common::SnmpV3Auth,
    timeout: Duration,
}

#[async_trait]
impl RawSnmpSession for V3 {
    async fn page_after(&mut self, after: &[u32], max_rows: u32) -> Result<RawPage, RawReadError> {
        let arcs: Vec<u64> = after.iter().map(|&a| u64::from(a)).collect();
        let cursor =
            Oid::from(arcs.as_slice()).map_err(|_| RawReadError::Complained("position"))?;
        let mut session = match self.session.take() {
            Some(s) => s,
            None => crate::snmp_v3::open_session(self.target, &self.params, self.timeout)
                .await
                .map_err(|e| match e {
                    TransportError::HandshakeTimeout(_) => RawReadError::Silent,
                    _ => RawReadError::Complained("session"),
                })?,
        };
        let cursor = [&cursor];
        let asked = tokio::time::timeout(self.timeout, session.getbulk(&cursor, 0, max_rows));
        let answer = match asked.await {
            Err(_) => return Err(RawReadError::Silent),
            // A report PDU, or a reply this session could not verify. The next page opens a new one.
            Ok(Err(e)) => {
                tracing::debug!(error = %e, "snmp v3 page refused");
                return Err(RawReadError::Complained("report or unreadable reply"));
            }
            Ok(Ok(pdu)) if pdu.error_status != 0 => Err(RawReadError::Complained("error status")),
            Ok(Ok(pdu)) => bindings_of(pdu.varbinds)
                .ok_or(RawReadError::Complained("unreadable value"))
                .and_then(|b| {
                    let from = ObjectIdentifier::try_from(after)
                        .map_err(|()| RawReadError::Complained("position"))?;
                    crate::snmp_v2c::bulk_result_or_end(&from, b)
                        .map(page_of)
                        .map_err(|e| RawReadError::Complained(what_of(&e)))
                }),
        };
        // It answered, so it is in step and good for the next page.
        self.session = Some(session);
        answer
    }
}

fn what_of(e: &SnmpClientError) -> &'static str {
    match e {
        SnmpClientError::ErrorStatus(_) => "error status",
        SnmpClientError::Decoding | SnmpClientError::NotAResponse => "unreadable reply",
        SnmpClientError::UnexpectedBindings => "rows out of order",
        SnmpClientError::FailedBinding { .. } => "a row without a value",
        SnmpClientError::Encoding => "position",
        SnmpClientError::TimedOut
        | SnmpClientError::Socket(_)
        | SnmpClientError::Sending(_)
        | SnmpClientError::Receiving(_) => "network",
    }
}

fn bindings_of<'a>(
    varbinds: impl IntoIterator<Item = (Oid<'a>, snmp2::Value<'a>)>,
) -> Option<Vec<(ObjectIdentifier, Binding)>> {
    varbinds
        .into_iter()
        .map(|(name, value)| {
            Some((
                ObjectIdentifier::from_wire(&name)?,
                crate::snmp_v2c::binding_of(&value).ok()?,
            ))
        })
        .collect()
}

fn page_of(page: BulkResult) -> RawPage {
    RawPage {
        rows: page
            .values
            .into_iter()
            .map(|(oid, value)| RawRow {
                oid: oid.into_arcs(),
                value: raw_of(value),
            })
            .collect(),
        end: page.end_of_mib_view,
    }
}

fn raw_of(value: ObjectValue) -> RawValue {
    match value {
        ObjectValue::Integer(v) => RawValue::Integer(v),
        ObjectValue::Counter32(v) => RawValue::Counter32(v),
        ObjectValue::Unsigned32(v) => RawValue::Unsigned32(v),
        ObjectValue::TimeTicks(v) => RawValue::TimeTicks(v),
        ObjectValue::Counter64(v) => RawValue::Counter64(v),
        ObjectValue::String(v) => RawValue::OctetString(v),
        ObjectValue::Opaque(v) => RawValue::Opaque(v),
        ObjectValue::IpAddress(v) => RawValue::IpAddress(v),
        ObjectValue::ObjectId(v) => RawValue::ObjectId(match v.into_arcs() {
            // `0.0`, "nothing to point at", is one zero byte on the wire and comes back as one
            // arc. A simulated agent cannot encode that, and stops answering at the row.
            one if one == [0] => vec![0, 0],
            arcs => arcs,
        }),
    }
}

#[cfg(any(test, feature = "test-util"))]
pub use fake::FakeAgent;

#[cfg(any(test, feature = "test-util"))]
mod fake {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    /// An agent that serves a fixed tree, for the readers above this crate.
    #[derive(Debug, Clone, Default)]
    pub struct FakeAgent {
        pub tree: BTreeMap<Vec<u32>, RawValue>,
        /// Pages asked for after an OID under one of these never arrive.
        pub silent_under: Vec<Vec<u32>>,
        /// A page that starts with a row under one of these is refused at once.
        pub broken_under: Vec<Vec<u32>>,
        /// Every page it was asked for.
        pub asked: Arc<Mutex<Vec<Vec<u32>>>>,
    }

    impl FakeAgent {
        #[must_use]
        pub fn new(rows: impl IntoIterator<Item = (&'static str, RawValue)>) -> Self {
            let arcs = |s: &str| s.split('.').filter_map(|a| a.parse().ok()).collect();
            Self {
                tree: rows.into_iter().map(|(o, v)| (arcs(o), v)).collect(),
                ..Self::default()
            }
        }
    }

    #[async_trait]
    impl RawSnmpSession for FakeAgent {
        async fn page_after(
            &mut self,
            after: &[u32],
            max_rows: u32,
        ) -> Result<RawPage, RawReadError> {
            if let Ok(mut asked) = self.asked.lock() {
                asked.push(after.to_vec());
            }
            if self.silent_under.iter().any(|p| after.starts_with(p)) {
                return Err(RawReadError::Silent);
            }
            let from = (
                std::ops::Bound::Excluded(after.to_vec()),
                std::ops::Bound::Unbounded,
            );
            let rows: Vec<RawRow> = self
                .tree
                .range(from)
                .take(max_rows as usize)
                .map(|(oid, value)| RawRow {
                    oid: oid.clone(),
                    value: value.clone(),
                })
                .collect();
            let bad = |r: &RawRow| self.broken_under.iter().any(|p| r.oid.starts_with(p));
            if rows.first().is_some_and(bad) {
                return Err(RawReadError::Complained("error status"));
            }
            let good = rows.iter().take_while(|r| !bad(r)).count();
            if good < rows.len() {
                return Ok(RawPage {
                    rows: rows.into_iter().take(good).collect(),
                    end: false,
                });
            }
            Ok(RawPage {
                end: rows.len() < max_rows as usize,
                rows,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_to_point_at_keeps_both_its_arcs() {
        let wire = Oid::from(&[0, 0]).unwrap();
        let read = ObjectIdentifier::from_wire(&wire).unwrap();
        assert_eq!(
            raw_of(ObjectValue::ObjectId(read)),
            RawValue::ObjectId(vec![0, 0])
        );
    }

    /// The reason this reader exists: no value changes type on the way.
    #[test]
    fn every_value_keeps_its_wire_type() {
        let oid = |s: &[u32]| ObjectIdentifier::try_from(s).unwrap();
        let page = BulkResult {
            late: false,
            values: [
                (oid(&[1, 3, 1]), ObjectValue::Integer(-3)),
                (oid(&[1, 3, 2]), ObjectValue::Counter32(7)),
                (oid(&[1, 3, 3]), ObjectValue::Unsigned32(7)),
                (oid(&[1, 3, 4]), ObjectValue::TimeTicks(7)),
                (oid(&[1, 3, 5]), ObjectValue::Counter64(u64::MAX)),
                (oid(&[1, 3, 6]), ObjectValue::String(vec![0, 255])),
                (oid(&[1, 3, 7]), ObjectValue::ObjectId(oid(&[1, 3, 6]))),
            ]
            .into_iter()
            .collect(),
            end_of_mib_view: true,
        };
        let got = page_of(page);
        assert!(got.end);
        let values: Vec<RawValue> = got.rows.into_iter().map(|r| r.value).collect();
        assert_eq!(
            values,
            [
                RawValue::Integer(-3),
                RawValue::Counter32(7),
                RawValue::Unsigned32(7),
                RawValue::TimeTicks(7),
                RawValue::Counter64(u64::MAX),
                RawValue::OctetString(vec![0, 255]),
                RawValue::ObjectId(vec![1, 3, 6]),
            ]
        );
    }

    #[tokio::test]
    async fn a_device_that_is_not_there_is_silent_and_not_empty() {
        // Nothing listens on the discard range, so this is a timeout or a refused datagram.
        let c = SnmpCredential::V2c("public".to_owned());
        let mut s = open("127.0.0.1".parse().unwrap(), &c, Duration::from_millis(200))
            .await
            .unwrap();
        assert_eq!(s.page_after(&[1, 3], 5).await, Err(RawReadError::Silent));
    }
}
