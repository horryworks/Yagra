// SPDX-License-Identifier: AGPL-3.0-only
//! Sending a support file to the developers, and the requests already sent (ADR-300).
//!
//! The file is made and held by [`super::support`]; the sealing and the sending are
//! [`yagra_ops::support_send`] and [`yagra_ops::support_requests`]. Core sends, never the browser,
//! and only when somebody presses the button.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, Caller};
use super::support::{no_such_file, SupportAccess};
use super::ApiState;
use axum::{
    extract::Path,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use yagra_ops::support_files::{NoSend, SupportFile};
use yagra_ops::support_requests::{Parcel, SupportRequest};
use yagra_ops::support_send::Choices;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(send_support_file, list_support_requests))]
pub(super) struct Doc;

/// The routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/system/support-files/:id/send",
            post(send_support_file),
        )
        .route(
            "/api/v1/system/support-requests",
            get(list_support_requests),
        )
}

/// The longest address the intake takes, in characters.
const MAX_CONTACT_CHARS: usize = 254;

/// What the sender chooses beside the file.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct SupportSendRequest {
    /// Whether the file's `text` may be published. The file and the address never are.
    public: bool,
    /// An email address to answer to. The answer also comes back to the Support screen.
    contact: Option<String>,
}

impl SupportSendRequest {
    /// The choices, tidied. The address gets the check the intake makes, so that a wrong one is
    /// said at the form.
    fn choices(self) -> ApiResult<Choices> {
        let contact = self
            .contact
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        if contact.as_deref().is_some_and(|c| !is_address(c)) {
            return Err(ApiError::bad_request(
                "invalid_contact",
                "contact must be an email address",
            ));
        }
        Ok(Choices {
            public: self.public,
            contact,
        })
    }
}

fn is_address(s: &str) -> bool {
    s.chars().count() <= MAX_CONTACT_CHARS
        && !s.contains(char::is_whitespace)
        && s.split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('@'))
}

/// Send a finished support file to the developers.
///
/// It is sealed for them first, so nothing on the way can read it. Poll the file for `send`: whether
/// it has arrived. One that did not can be sent again, and is still one request.
#[utoipa::path(
    post, path = "/api/v1/system/support-files/{id}/send", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    request_body = SupportSendRequest,
    responses(
        (status = 202, description = "On its way", body = SupportFile),
        (status = 400, description = "`contact` is not an email address", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit, or the caller is an API token", body = super::error::ErrorBody),
        (status = 404, description = "There is no finished file with this id", body = super::error::ErrorBody),
        (status = 409, description = "It is being sent or has been, or `YAGRA_ENABLE_SUPPORT_SEND` is off", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn send_support_file(
    _guard: SupportAccess,
    admin: Admin,
    Caller(session): Caller,
    Path(id): Path<uuid::Uuid>,
    Json(req): Json<SupportSendRequest>,
) -> ApiResult<(StatusCode, Json<SupportFile>)> {
    let sender = admin.support_sender.clone();
    if !sender.enabled {
        return Err(ApiError::conflict(
            "support_send_off",
            "sending is switched off by YAGRA_ENABLE_SUPPORT_SEND",
        ));
    }
    let choices = req.choices()?;
    admin
        .support_files
        .send(id, |o| async move {
            sender
                .deliver(Parcel {
                    id,
                    kind: o.kind,
                    filename: o.filename,
                    ready: o.ready,
                    token: o.token,
                    choices,
                    by: session.username,
                })
                .await
        })
        .map(|f| (StatusCode::ACCEPTED, Json(f)))
        .map_err(|e| match e {
            NoSend::Gone => no_such_file(),
            NoSend::Already => ApiError::conflict(
                "support_already_sent",
                "this file is being sent or has been sent",
            ),
            NoSend::NoToken => ApiError::internal("this file could not be sent"),
        })
}

/// The requests sent from this deployment.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct SupportRequests {
    /// Whether this deployment may send at all (`YAGRA_ENABLE_SUPPORT_SEND`).
    can_send: bool,
    /// Newest first. The developers keep a request for a year, and so does this list.
    items: Vec<SupportRequest>,
}

/// The requests sent to the developers from this deployment.
#[utoipa::path(
    get, path = "/api/v1/system/support-requests", tag = "system",
    responses(
        (status = 200, description = "The requests, newest first", body = SupportRequests),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn list_support_requests(
    _guard: SupportAccess,
    admin: Admin,
) -> ApiResult<Json<SupportRequests>> {
    let sender = &admin.support_sender;
    let items = sender.requests.list().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list support requests",
            "failed to load the requests",
        )
    })?;
    Ok(Json(SupportRequests {
        can_send: sender.enabled,
        items,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests_support::{self, live_state, private_state};
    use std::sync::Arc;
    use yagra_common::Role;
    use yagra_ops::support_requests::{SupportRequestRepo, SupportSender};
    use yagra_ops::support_send::Intake;

    const FILES: &str = "/api/v1/system/support-files";
    const SENT: &str = "/api/v1/system/support-requests";

    #[test]
    fn an_address_is_checked_and_an_empty_one_is_none() {
        let contact = |c: &str| {
            SupportSendRequest {
                public: false,
                contact: Some(c.to_owned()),
            }
            .choices()
            .map(|c| c.contact)
        };
        assert_eq!(contact("  ").unwrap(), None);
        assert_eq!(
            contact(" user@example.com ").unwrap().as_deref(),
            Some("user@example.com")
        );
        let long = format!("{}@example.com", "x".repeat(MAX_CONTACT_CHARS));
        for bad in [
            "user",
            "@example.com",
            "user@",
            "a b@example.com",
            "a@b@c",
            &*long,
        ] {
            assert_eq!(contact(bad).unwrap_err().code(), "invalid_contact", "{bad}");
        }
    }

    #[tokio::test]
    async fn both_routes_are_shut_to_the_wrong_caller() {
        let st = private_state();
        let operator = tests_support::token(&st, Role::Operator);
        let send = format!("{FILES}/{}/send", uuid::Uuid::new_v4());
        for (method, path) in [("POST", &*send), ("GET", SENT)] {
            for (token, want) in [
                (None, StatusCode::UNAUTHORIZED),
                (Some(operator.as_str()), StatusCode::FORBIDDEN),
            ] {
                let status = tests_support::status_of(st.clone(), method, path, token).await;
                assert_eq!(status, want, "{method} {path}");
            }
        }
    }

    /// The live fixture with a sender the test supplies: never the real intake.
    async fn state(pool: sqlx::PgPool, base: &str, enabled: bool) -> ApiState {
        let mut st = live_state(pool.clone()).await;
        let kek: yagra_base::secrets::Kek =
            Arc::new(yagra_secrets::StaticKeyProvider::single([7u8; 32]));
        let mut admin = Arc::try_unwrap(st.admin.take().unwrap())
            .unwrap_or_else(|_| panic!("the fixture holds its only copy"));
        admin.support_sender = Arc::new(SupportSender::new(
            SupportRequestRepo::new(pool, kek),
            Intake::at(base),
            enabled,
            false,
        ));
        st.admin = Some(Arc::new(admin));
        st
    }

    async fn made(st: &ApiState, token: &str) -> String {
        let body = serde_json::json!({
            "kind": "problem",
            "what": "the graphs went blank\nafter the upgrade",
            "since": chrono::Utc::now(),
        });
        let (status, v) = tests_support::send(st, "POST", FILES, token, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        format!("{FILES}/{}", v["id"].as_str().unwrap())
    }

    async fn until(
        st: &ApiState,
        token: &str,
        path: &str,
        done: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        for _ in 0..600 {
            let (_, v) = tests_support::send(st, "GET", path, token, None).await;
            if done(&v) {
                return v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("never settled");
    }

    /// Made, sent and listed, through the router; and what the intake was given is what the sender
    /// was shown.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_file_is_sent_and_then_listed(pool: sqlx::PgPool) {
        let (addr, seen) =
            yagra_base::httpfake::serve(vec![(201, r#"{"receipt":"A","file":"done"}"#.to_owned())])
                .await;
        let st = state(pool, &format!("http://{addr}"), true).await;
        let token = tests_support::token(&st, Role::Admin);
        let one = made(&st, &token).await;
        let file = until(&st, &token, &one, |v| v["state"] == "ready").await;
        assert_eq!(file["text"]["title"], "the graphs went blank");
        assert!(file["send"].is_null());

        let send = format!("{one}/send");
        let ask = serde_json::json!({ "public": true, "contact": "user@example.com" });
        let (status, v) = tests_support::send(&st, "POST", &send, &token, Some(ask.clone())).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        until(&st, &token, &one, |v| v["send"]["state"] == "sent").await;
        let (status, v) = tests_support::send(&st, "POST", &send, &token, Some(ask)).await;
        assert_eq!(
            (status, &v["error"]["code"]),
            (StatusCode::CONFLICT, &"support_already_sent".into())
        );

        let given: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
        assert_eq!(given["public"], file["text"]);
        assert_eq!(given["contact"], "user@example.com");

        let (status, v) = tests_support::send(&st, "GET", SENT, &token, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["can_send"], true);
        assert_eq!(v["items"][0]["receipt"], file["receipt"]);
        assert_eq!(v["items"][0]["file_sent"], true);
        assert!(!v.to_string().contains("example.com"));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn nothing_is_sent_when_it_is_switched_off(pool: sqlx::PgPool) {
        let (addr, seen) = yagra_base::httpfake::serve(Vec::new()).await;
        let st = state(pool, &format!("http://{addr}"), false).await;
        let token = tests_support::token(&st, Role::Admin);
        let one = made(&st, &token).await;
        until(&st, &token, &one, |v| v["state"] == "ready").await;
        let ask = serde_json::json!({ "public": false });
        let (status, v) =
            tests_support::send(&st, "POST", &format!("{one}/send"), &token, Some(ask)).await;
        assert_eq!(
            (status, &v["error"]["code"]),
            (StatusCode::CONFLICT, &"support_send_off".into())
        );
        let (_, v) = tests_support::send(&st, "GET", SENT, &token, None).await;
        assert_eq!(v["can_send"], false);
        assert!(seen.lock().unwrap().is_empty());
    }
}
