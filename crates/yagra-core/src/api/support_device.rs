// SPDX-License-Identifier: AGPL-3.0-only
//! Making a device support request (ADR-297 stage 4): what somebody wants monitored on one device,
//! and what that device answers.
//!
//! The device is read by the poller that has it ([`yagra_ops::device_reads`]); the route is in
//! [`super::support`]. Nothing here names the node: the file says what the device is, never which
//! one.

use super::error::{ApiError, ApiResult};
use super::support::{
    facts, json_file, not_assembled, outline, ClientInfo, PublicDevice, PublicSummary,
};
use super::{AdminState, ApiState};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;
use yagra_base::repo::NodeWithNotes;
use yagra_bus::DeviceReadRefusal;
use yagra_common::{DeviceClass, NodeId};
use yagra_ops::device_reads::NoRead;
use yagra_ops::device_request::{DeviceOutcome, DeviceValue, Recording};
use yagra_ops::support_bundle::{self, BundleBuilder};
use yagra_ops::support_files::{Ready, SupportFailure, SupportFileKind, SupportStep, Ticket};
use yagra_ops::support_send::Outline;

/// The longest maker and the longest model, in characters.
const MAX_NAME_CHARS: usize = 100;
/// The longest free text, in characters.
const MAX_OTHER_CHARS: usize = 1000;

/// What to monitor on one device, as the person who wants it says it.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct DeviceRequest {
    /// The device: a node that is monitored over SNMP.
    node_id: uuid::Uuid,
    /// What kind of device it is.
    device_class: DeviceClass,
    /// Its maker, in the person's own words: Yagra may not know it. 1 to 100 characters.
    vendor: String,
    /// Its model, when the person knows it. At most 100 characters.
    model: Option<String>,
    /// The values to monitor, when some matter more than others. A value named twice counts once.
    #[serde(default)]
    wanted: Vec<DeviceValue>,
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
    device_class: DeviceClass,
    vendor: &'a str,
    model: Option<&'a str>,
    wanted: &'a [DeviceValue],
    other: Option<&'a str>,
    wide: bool,
    client: Option<&'a ClientInfo>,
}

/// The word for a value, as a developer reads it.
const fn value_name(v: DeviceValue) -> &'static str {
    match v {
        DeviceValue::CpuPercent => "CPU",
        DeviceValue::MemoryPercent => "Memory",
        DeviceValue::Temperature => "Temperature",
        DeviceValue::PowerSupply => "Power supply",
        DeviceValue::Fan => "Fan",
    }
}

impl DeviceRequest {
    /// What the developers are told in words. The device's own model number (`sysObjectID`) is what
    /// puts the requests for one model on one ticket.
    fn outline(&self, device: &PublicDevice<'_>) -> Outline {
        let class = self.device_class.as_str().replace('_', " ");
        let model = self.model.as_deref().or(device.model);
        let title = match model {
            Some(m) => format!("{} {m} ({class})", self.vendor),
            None => format!("{} ({class})", self.vendor),
        };
        let wanted: Vec<_> = self.wanted.iter().copied().map(value_name).collect();
        let body = [wanted.join(", "), self.other.clone().unwrap_or_default()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let public = facts([
            ("Maker", Some(&*self.vendor)),
            ("Model", model),
            ("Kind", Some(&*class)),
            ("SNMP model number", device.sys_object_id),
            ("OS", device.os_version),
            ("Yagra", Some(env!("CARGO_PKG_VERSION"))),
        ]);
        let mut o = outline(&title, body, public, Vec::new(), self.client.as_ref());
        o.group_key = device
            .sys_object_id
            .filter(|s| s.len() <= 200)
            .map(str::to_owned);
        o
    }

    /// Tidy the entered text, and refuse one that is too long or does not say whose device it is.
    fn tidy(&mut self) -> ApiResult<()> {
        let mut seen: Vec<DeviceValue> = Vec::new();
        self.wanted.retain(|w| {
            let first = !seen.contains(w);
            seen.push(*w);
            first
        });
        for text in [&mut self.model, &mut self.other] {
            *text = text
                .take()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
        }
        self.vendor = self.vendor.trim().to_owned();
        if self.vendor.is_empty() || self.vendor.chars().count() > MAX_NAME_CHARS {
            return Err(ApiError::bad_request(
                "invalid_vendor",
                format!("vendor must be 1 to {MAX_NAME_CHARS} characters"),
            ));
        }
        for (text, max, code, what) in [
            (&self.model, MAX_NAME_CHARS, "invalid_model", "model"),
            (&self.other, MAX_OTHER_CHARS, "invalid_other", "other"),
        ] {
            if text.as_ref().is_some_and(|s| s.chars().count() > max) {
                return Err(ApiError::bad_request(
                    code,
                    format!("{what} must be at most {max} characters"),
                ));
            }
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
        };
        let receipt = ticket.receipt();
        let device = PublicDevice {
            vendor: node.node.vendor.as_deref(),
            model: node.node.model.as_deref(),
            sys_object_id: recording.sys_object_id(),
            os_version: node.os_version.as_deref(),
        };
        let outline = req.outline(&device);
        let mut b = BundleBuilder::for_device();
        for f in [
            json_file(
                "request.json",
                "What the person who asked entered",
                &Entered {
                    device_class: req.device_class,
                    vendor: &req.vendor,
                    model: req.model.as_deref(),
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
            ..Ready::new(made, outline)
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

    fn request(vendor: &str, model: Option<&str>, other: Option<&str>) -> DeviceRequest {
        DeviceRequest {
            node_id: uuid::Uuid::nil(),
            device_class: DeviceClass::Switch,
            vendor: vendor.to_owned(),
            model: model.map(str::to_owned),
            wanted: Vec::new(),
            other: other.map(str::to_owned),
            wide: false,
            client: None,
        }
    }

    /// The maker is all that has to be written: the easier it is to ask, the more people do.
    #[test]
    fn a_request_names_the_maker_and_nothing_else_is_needed() {
        let long = "x".repeat(MAX_OTHER_CHARS + 1);
        let name = &long[..=MAX_NAME_CHARS];
        for (mut req, want) in [
            (request("Example", None, None), None),
            (request("Example", Some("100"), Some("fan speed")), None),
            (request(" ", None, None), Some("invalid_vendor")),
            (request(name, None, None), Some("invalid_vendor")),
            (request("Example", Some(name), None), Some("invalid_model")),
            (request("Example", None, Some(&long)), Some("invalid_other")),
        ] {
            assert_eq!(req.tidy().err().map(|e| e.code()), want);
        }
        let mut req = request(" Example ", Some(" "), Some(" \n"));
        req.wanted = vec![DeviceValue::Fan, DeviceValue::Fan];
        req.tidy().unwrap();
        assert_eq!(
            (req.vendor.as_str(), req.model, req.other),
            ("Example", None, None)
        );
        assert_eq!(req.wanted, [DeviceValue::Fan]);
    }

    #[test]
    fn a_request_is_told_by_what_the_device_is() {
        let mut req = request("Example", None, Some("VPN sessions"));
        req.wanted = vec![DeviceValue::CpuPercent, DeviceValue::Fan];
        let device = |oid| PublicDevice {
            vendor: Some("Other name"),
            model: Some("EX-2400"),
            sys_object_id: oid,
            os_version: None,
        };
        let o = req.outline(&device(Some("1.3.6.1.4.1.99999.1")));
        assert_eq!(o.text.title, "Example EX-2400 (switch)");
        assert_eq!(o.text.body, "CPU, Fan\n\nVPN sessions");
        assert_eq!(o.group_key.as_deref(), Some("1.3.6.1.4.1.99999.1"));
        assert!(!format!("{o:?}").contains(&req.node_id.to_string()));
        // A device that does not say what it is stands on its own ticket.
        assert_eq!(req.outline(&device(None)).group_key, None);
    }

    /// A node nobody polls ends with the reason, at once and through the router.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_without_a_poller_is_a_reason_and_not_a_wait(pool: sqlx::PgPool) {
        const FILES: &str = "/api/v1/system/support-files";
        let st = live_state(pool).await;
        let token = tests_support::token(&st, Role::Admin);
        let body = |node: &str| serde_json::json!({ "kind": "device", "node_id": node, "device_class": "switch", "vendor": "Example" });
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
