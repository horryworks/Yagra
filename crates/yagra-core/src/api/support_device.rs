// SPDX-License-Identifier: AGPL-3.0-only
//! Making a device support request (ADR-297 stage 4): what somebody wants monitored on one device,
//! and what that device answers.
//!
//! The device is read by the poller that has it ([`yagra_ops::device_reads`]); what is in the
//! answers is judged by [`yagra_ops::device_request`]; the route is in [`super::support`]. Nothing
//! here names the node: the file says what the device is, never which one.

use super::error::{ApiError, ApiResult};
use super::support::{json_file, not_assembled, ClientInfo, PublicDevice, PublicSummary};
use super::{AdminState, ApiState};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;
use yagra_base::repo::NodeWithNotes;
use yagra_bus::DeviceReadRefusal;
use yagra_common::NodeId;
use yagra_ops::device_reads::NoRead;
use yagra_ops::device_request::{DeviceOutcome, DeviceValue, Recording, WantedValue};
use yagra_ops::support_bundle::{self, BundleBuilder};
use yagra_ops::support_files::{Ready, SupportFailure, SupportFileKind, SupportStep, Ticket};

/// The longest text for what the device's screen shows, in characters.
const MAX_SHOWN_CHARS: usize = 64;
/// The longest free text, in characters.
const MAX_OTHER_CHARS: usize = 1000;

/// What to monitor on one device, as the person who wants it says it.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct DeviceRequest {
    /// The device: a node that is monitored over SNMP.
    node_id: uuid::Uuid,
    /// The values to monitor. A value named twice counts once.
    #[serde(default)]
    wanted: Vec<WantedValue>,
    /// Anything else to monitor, in the person's own words. At most 1000 characters.
    other: Option<String>,
    /// Also read the rest of the standard range and other makers' ranges.
    #[serde(default)]
    wide: bool,
    /// What the browser says about itself.
    pub(super) client: Option<ClientInfo>,
}

/// The request as it goes into the file: without the node.
#[derive(Serialize)]
struct Entered<'a> {
    wanted: &'a [WantedValue],
    other: Option<&'a str>,
    wide: bool,
    client: Option<&'a ClientInfo>,
}

fn blank_is_none(s: &mut Option<String>) {
    *s = s
        .take()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
}

impl DeviceRequest {
    /// Tidy the entered text, and refuse a request that asks for nothing.
    fn tidy(&mut self) -> ApiResult<()> {
        let mut seen: Vec<DeviceValue> = Vec::new();
        self.wanted.retain(|w| {
            let first = !seen.contains(&w.value);
            seen.push(w.value);
            first
        });
        blank_is_none(&mut self.other);
        for w in &mut self.wanted {
            blank_is_none(&mut w.shown);
            if w.shown
                .as_ref()
                .is_some_and(|s| s.chars().count() > MAX_SHOWN_CHARS)
            {
                return Err(ApiError::bad_request(
                    "invalid_shown",
                    format!("shown must be at most {MAX_SHOWN_CHARS} characters"),
                ));
            }
        }
        if self
            .other
            .as_ref()
            .is_some_and(|s| s.chars().count() > MAX_OTHER_CHARS)
        {
            return Err(ApiError::bad_request(
                "invalid_other",
                format!("other must be at most {MAX_OTHER_CHARS} characters"),
            ));
        }
        if self.wanted.is_empty() && self.other.is_none() {
            return Err(ApiError::bad_request(
                "nothing_wanted",
                "name at least one value to monitor",
            ));
        }
        if let Some(c) = &mut self.client {
            c.cut();
        }
        Ok(())
    }
}

/// Check the request and find its node.
pub(super) async fn check(req: &mut DeviceRequest, admin: &AdminState) -> ApiResult<NodeWithNotes> {
    req.tidy()?;
    admin
        .repo
        .get_node_with_notes(req.node_id)
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "get node", "failed to load the node"))?
        .ok_or_else(|| ApiError::not_found("node_not_found", "the node does not exist"))
}

/// The poller to ask, or why there is none.
fn poller_of(admin: &AdminState, node: NodeId) -> Result<String, SupportFailure> {
    let now = Instant::now();
    let poller = admin
        .coordinator
        .owner_of(node, now)
        .ok_or(SupportFailure::NoPoller)?;
    let caps = admin.coordinator.caps_of(&poller, now).unwrap_or_default();
    if caps.iter().any(|c| c == yagra_bus::CAP_DEVICE_READ) {
        Ok(poller)
    } else {
        Err(SupportFailure::PollerTooOld)
    }
}

fn failure_of(e: NoRead) -> SupportFailure {
    match e {
        NoRead::Silent => SupportFailure::PollerSilent,
        NoRead::Refused(why) => match why {
            DeviceReadRefusal::NotAssigned => SupportFailure::NoPoller,
            DeviceReadRefusal::NoSnmp => SupportFailure::NoSnmp,
            DeviceReadRefusal::NoAnswer => SupportFailure::NoAnswer,
            DeviceReadRefusal::Rejected => SupportFailure::Rejected,
            DeviceReadRefusal::Other => SupportFailure::PollerSilent,
        },
    }
}

/// Every credential stored here, to look for in the answers. Without all of them there is no file:
/// the recording is the file, and a poller knows only the credentials it polls with.
async fn stored_secrets(admin: &AdminState) -> Result<Vec<String>, SupportFailure> {
    admin.creds.secret_literals().await.map_err(|e| {
        tracing::warn!(error = %e, "support file: stored credentials unreadable");
        SupportFailure::CredentialsUnreadable
    })
}

/// Have the device read, then put the file together.
pub(super) async fn make(
    st: ApiState,
    admin: Arc<AdminState>,
    node: NodeWithNotes,
    req: DeviceRequest,
    now: DateTime<Utc>,
    ticket: Ticket,
) -> Result<Ready, SupportFailure> {
    let poller = poller_of(&admin, node.node.id)?;
    let reads = st.device_reads.as_ref().ok_or(SupportFailure::NoPoller)?;
    // Before the device is read for minutes. Asked again afterwards rather than held until then.
    stored_secrets(&admin).await?;
    ticket.rows_read(0);
    let read = reads
        .read(&poller, node.node.id, req.wide, |rows| {
            ticket.rows_read(rows);
        })
        .await
        .map_err(failure_of)?;

    ticket.step(SupportStep::Checking);
    let scan = support_bundle::env_scan().with_literals(
        "the secret of a credential stored in this deployment",
        stored_secrets(&admin).await?,
    );
    let metrics =
        super::metrics::node_metric_inventory(&admin, st.store.as_ref(), req.node_id, None)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.message(), "support file: metric inventory unavailable");
            })
            .ok();
    // Sorting, scanning and compressing up to fifty thousand rows is not for a runtime thread.
    tokio::task::spawn_blocking(move || {
        let mut recording = Recording::parse(&read.lines);
        let left_out = read.left_out + recording.without(&scan);
        let outcome = DeviceOutcome {
            rows: recording.len(),
            stopped: read.stopped.map(Into::into),
            left_out,
            wide: req.wide,
            values: req.wanted.iter().map(|w| recording.find(w)).collect(),
        };
        let receipt = ticket.receipt();
        let device = PublicDevice {
            vendor: node.node.vendor.as_deref(),
            model: node.node.model.as_deref(),
            sys_object_id: recording.sys_object_id(),
            os_version: node.os_version.as_deref(),
        };
        let places: Vec<_> = outcome
            .values
            .iter()
            .map(|v| {
                serde_json::json!({
                    "value": v.value, "shown": v.shown, "result": v.result, "found_at": v.places,
                })
            })
            .collect();
        let mut b = BundleBuilder::for_device();
        for f in [
            json_file(
                "request.json",
                "What the person who asked entered",
                &Entered {
                    wanted: &req.wanted,
                    other: req.other.as_deref(),
                    wide: req.wide,
                    client: req.client.as_ref(),
                },
            )?,
            json_file(
                "device/identity.json",
                "What the device is, how reading it went, and what Yagra collects from it today",
                &serde_json::json!({
                    "device": device,
                    "rows": outcome.rows,
                    "stopped": outcome.stopped,
                    "rows_left_out": outcome.left_out,
                    "wide": outcome.wide,
                    "collected_today": metrics.as_ref().map(|m| {
                        m.iter()
                            .map(|m| serde_json::json!({ "metric": m.metric, "status": m.status }))
                            .collect::<Vec<_>>()
                    }),
                }),
            )?,
            json_file(
                "device/values.json",
                "Whether the numbers entered are among the answers, and at which OIDs. A guide \
                 only: another reading can be equal, and a reading changes",
                &places,
            )?,
            json_file(
                "public.json",
                "The only part of this file that may be made public",
                &PublicSummary {
                    receipt: &receipt,
                    kind: SupportFileKind::Device,
                    generated_at: now,
                    yagra_version: env!("CARGO_PKG_VERSION"),
                    device: Some(device),
                },
            )?,
        ] {
            b.add_bytes(&f.path, &f.description, f.bytes);
        }
        b.add_bytes(
            "device/walk.snmprec",
            "What the device answers, one value per line as `oid|type|value`: the format a \
             simulated agent (snmpsim) serves. Names, addresses and serial numbers are replaced",
            recording.to_bytes(),
        );
        let made = b.finish(&scan, now)?;
        tracing::info!(
            bytes = made.archive.len(),
            rows = outcome.rows,
            "device support request made"
        );
        Ok(Ready {
            device: Some(outcome),
            ..Ready::from(made)
        })
    })
    .await
    .map_err(|e| support_bundle::BundleError::Archive(std::io::Error::other(e)))
    .and_then(|r| r)
    .map_err(not_assembled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests_support::{self, live_state};
    use axum::http::StatusCode;
    use yagra_common::Role;

    fn request(wanted: Vec<WantedValue>, other: Option<&str>) -> DeviceRequest {
        DeviceRequest {
            node_id: uuid::Uuid::nil(),
            wanted,
            other: other.map(str::to_owned),
            wide: false,
            client: None,
        }
    }

    fn cpu(shown: &str) -> WantedValue {
        WantedValue {
            value: DeviceValue::CpuPercent,
            shown: Some(shown.to_owned()),
        }
    }

    #[test]
    fn a_request_names_something_to_monitor() {
        let long = "x".repeat(MAX_OTHER_CHARS + 1);
        for (mut req, want) in [
            (request(vec![], None), Some("nothing_wanted")),
            (request(vec![], Some(" \n")), Some("nothing_wanted")),
            (request(vec![], Some(&long)), Some("invalid_other")),
            (
                request(vec![cpu(&long[..MAX_SHOWN_CHARS + 1])], None),
                Some("invalid_shown"),
            ),
            (request(vec![cpu(" ")], None), None),
            (request(vec![], Some("fan speed")), None),
        ] {
            assert_eq!(req.tidy().err().map(|e| e.code()), want);
        }
        let mut twice = request(vec![cpu("5"), cpu("6")], None);
        twice.tidy().unwrap();
        assert_eq!(twice.wanted.len(), 1);
        assert_eq!(twice.wanted[0].shown.as_deref(), Some("5"));
    }

    /// A node nobody polls ends with the reason, at once and through the router.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_without_a_poller_is_a_reason_and_not_a_wait(pool: sqlx::PgPool) {
        const FILES: &str = "/api/v1/system/support-files";
        let st = live_state(pool).await;
        let token = tests_support::token(&st, Role::Admin);
        let body = |node: &str| serde_json::json!({ "kind": "device", "node_id": node, "wanted": [{ "value": "cpu_percent", "shown": "12" }] });
        let missing = uuid::Uuid::new_v4().to_string();
        let (status, _) =
            tests_support::send(&st, "POST", FILES, &token, Some(body(&missing))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, node) = tests_support::send(
            &st,
            "POST",
            "/api/v1/nodes",
            &token,
            Some(serde_json::json!({ "name": "sw-01", "address": "192.0.2.10" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{node}");
        let (status, made) = tests_support::send(
            &st,
            "POST",
            FILES,
            &token,
            Some(body(node["id"].as_str().unwrap())),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{made}");
        assert_eq!(made["kind"], "device");
        let one = format!("{FILES}/{}", made["id"].as_str().unwrap());
        for _ in 0..200 {
            let (_, v) = tests_support::send(&st, "GET", &one, &token, None).await;
            if v["state"] != "making" {
                assert_eq!(v["failure"], "no_poller", "{v}");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("never settled");
    }

    /// A check made with part of the list would be taken for a complete one, so there is no file.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_stored_credential_that_cannot_be_read_is_a_reason(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let admin = st.admin.clone().unwrap();
        assert!(stored_secrets(&admin).await.is_ok());
        let wrong = Arc::new(yagra_secrets::StaticKeyProvider::single([8u8; 32]));
        yagra_base::secrets::CredentialStore::new(pool, wrong)
            .create("b", "snmp_v2c", b"community-2")
            .await
            .unwrap();
        assert_eq!(
            stored_secrets(&admin).await.err(),
            Some(SupportFailure::CredentialsUnreadable)
        );
    }
}
