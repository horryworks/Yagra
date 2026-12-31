// SPDX-License-Identifier: AGPL-3.0-only
//! Sending a support file to the developers, and the requests already sent (ADR-300).
//!
//! The file is made and held by [`super::support`]; the sealing and the sending are
//! [`yagra_ops::support_send`] and [`yagra_ops::support_requests`]. Core sends, never the browser,
//! and only when somebody presses the button.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, Caller};
use super::support::{no_such_file, SupportAccess, MAX_TITLE_CHARS};
use super::{AdminState, ApiState};
use axum::{
    extract::Path,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use yagra_ops::support_bundle::env_scan;
use yagra_ops::support_files::{NoPost, NoSend, Own, SupportFile, SupportFiles};
use yagra_ops::support_requests::{Parcel, SupportRequest, SupportSender};
use yagra_ops::support_send::{AskFailure, Choices, SupportConversation, SupportText};

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    send_support_file,
    ask_support_github,
    drop_support_github,
    post_support_issue,
    list_support_requests,
    get_support_conversation,
    add_support_message
))]
pub(super) struct Doc;

/// The routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/system/support-files/:id/send",
            post(send_support_file),
        )
        .route(
            "/api/v1/system/support-files/:id/github",
            post(ask_support_github).delete(drop_support_github),
        )
        .route(
            "/api/v1/system/support-files/:id/issue",
            post(post_support_issue),
        )
        .route(
            "/api/v1/system/support-requests",
            get(list_support_requests),
        )
        .route(
            "/api/v1/system/support-requests/:id",
            get(get_support_conversation),
        )
        .route(
            "/api/v1/system/support-requests/:id/messages",
            post(add_support_message),
        )
}

/// The longest address the intake takes, in characters.
const MAX_CONTACT_CHARS: usize = 254;
/// The longest body the intake takes, in characters.
const MAX_BODY_CHARS: usize = 8000;

/// Who the public issue is posted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SupportPublisher {
    /// The sender, with their own GitHub account, as soon as the file has arrived.
    Sender,
    /// The developers of Yagra, after they looked at it.
    Developers,
}

/// What the sender lets everyone read, in their own words.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct SupportPublicText {
    /// 1 to 200 characters.
    title: String,
    /// At most 8000 characters.
    body: String,
    publisher: SupportPublisher,
}

impl SupportPublicText {
    fn check(self) -> ApiResult<Self> {
        let (title, body) = (self.title.trim().to_owned(), self.body.trim().to_owned());
        if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS || title.contains('\n') {
            return Err(ApiError::bad_request(
                "invalid_title",
                format!("title must be one line of 1 to {MAX_TITLE_CHARS} characters"),
            ));
        }
        if body.chars().count() > MAX_BODY_CHARS {
            return Err(ApiError::bad_request(
                "invalid_body",
                format!("body must be at most {MAX_BODY_CHARS} characters"),
            ));
        }
        Ok(Self {
            title,
            body,
            publisher: self.publisher,
        })
    }
}

/// What the sender chooses beside the file.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct SupportSendRequest {
    /// The title and the body that may be published, with the facts in the file's `text`. Absent
    /// to keep the request private. The file and the address are never published.
    public: Option<SupportPublicText>,
    /// An email address to answer to. The answer also comes back to the Support screen.
    contact: Option<String>,
}

impl SupportSendRequest {
    /// The words to publish and the address, tidied. They get the checks the intake makes, so that
    /// a wrong one is said at the form.
    fn check(self) -> ApiResult<(Option<SupportPublicText>, Option<String>)> {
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
        let public = self.public.map(SupportPublicText::check).transpose()?;
        Ok((public, contact))
    }
}

fn is_address(s: &str) -> bool {
    s.chars().count() <= MAX_CONTACT_CHARS
        && !s.contains(char::is_whitespace)
        && s.split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('@'))
}

/// What talks to the developers, unless this deployment may not.
fn sender_of(admin: &AdminState) -> ApiResult<Arc<SupportSender>> {
    if !admin.support_sender.enabled {
        return Err(ApiError::conflict(
            "support_send_off",
            "sending is switched off by YAGRA_ENABLE_SUPPORT_SEND",
        ));
    }
    Ok(admin.support_sender.clone())
}

/// Refuse words that hold a secret, or that cannot be checked for one.
async fn refuse_secrets(admin: &AdminState, words: &[&str]) -> ApiResult<()> {
    let stored = admin.creds.secret_literals().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "read stored credentials",
            "the text could not be checked for stored credentials",
        )
    })?;
    let scan = env_scan().with_literals("a stored credential", stored);
    if words.iter().any(|w| scan.check(w.as_bytes()).is_some()) {
        return Err(ApiError::bad_request(
            "text_holds_secret",
            "text holds a password, a token or a key",
        ));
    }
    Ok(())
}

/// Send a finished support file to the developers.
///
/// The file must have been downloaded: whoever sends it is to have looked at it. It is sealed for them first, so nothing on the way can read it. Poll the file for `send`: whether
/// it has arrived. One that did not can be sent again, and is still one request. With `publisher`
/// `sender` the issue is posted after that; `issue` says how it went.
#[utoipa::path(
    post, path = "/api/v1/system/support-files/{id}/send", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    request_body = SupportSendRequest,
    responses(
        (status = 202, description = "On its way", body = SupportFile),
        (status = 400, description = "`contact` is not an email address, or what is to be published is empty, too long or holds a secret", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit, or the caller is an API token", body = super::error::ErrorBody),
        (status = 404, description = "There is no finished file with this id", body = super::error::ErrorBody),
        (status = 409, description = "It has not been downloaded (`support_not_downloaded`), the caller gave no permission on GitHub (`github_not_allowed`), it is being sent or has been, or `YAGRA_ENABLE_SUPPORT_SEND` is off", body = super::error::ErrorBody),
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
    let sender = sender_of(&admin)?;
    let (public, contact) = req.check()?;
    if let Some(p) = &public {
        refuse_secrets(&admin, &[&p.title, &p.body]).await?;
    }
    let files = &admin.support_files;
    let by_sender = public
        .as_ref()
        .is_some_and(|p| p.publisher == SupportPublisher::Sender);
    if by_sender && !files.is_permitted(id, session.user_id) {
        return Err(not_allowed());
    }
    let shown = files
        .view(id)
        .and_then(|f| f.text)
        .ok_or_else(no_such_file)?;
    let public = public.map(|p| SupportText {
        title: p.title,
        body: p.body,
        facts: shown.facts,
    });
    let own = public.clone().filter(|_| by_sender).map(|text| Own {
        by: session.user_id,
        text,
    });
    let (held, poster) = (files.clone(), sender.clone());
    let arrived = move || {
        if by_sender {
            // Refused only when the permission was dropped meanwhile, which the file then says.
            let _ = start_posting(&held, poster, id, session.user_id);
        }
    };
    files
        .send(
            id,
            own,
            |o| async move {
                let choices = Choices {
                    public,
                    by_sender,
                    contact,
                };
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
            },
            arrived,
        )
        .map(|f| (StatusCode::ACCEPTED, Json(f)))
        .map_err(|e| match e {
            NoSend::Gone => no_such_file(),
            NoSend::NotDownloaded => ApiError::conflict(
                "support_not_downloaded",
                "download the file and look at it before sending it",
            ),
            NoSend::Already => ApiError::conflict(
                "support_already_sent",
                "this file is being sent or has been sent",
            ),
            NoSend::NoToken => ApiError::internal("this file could not be sent"),
        })
}

fn not_allowed() -> ApiError {
    ApiError::conflict("github_not_allowed", "give the permission on GitHub first")
}

fn start_posting(
    files: &SupportFiles,
    sender: Arc<SupportSender>,
    id: uuid::Uuid,
    by: uuid::Uuid,
) -> Result<SupportFile, NoPost> {
    files.post(id, by, |p| async move { sender.publish(id, p).await })
}

/// Ask GitHub for permission to post an issue for the person at the screen.
///
/// `github.user_code` in the answer is to be entered at `https://github.com/login/device`. Poll the
/// file for `github`: whether they agreed. The permission is for the issues of Yagra's own
/// repository, only the account that asked can use it, and core forgets it once the issue is posted.
#[utoipa::path(
    post, path = "/api/v1/system/support-files/{id}/github", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    responses(
        (status = 202, description = "Waiting for the person to agree", body = SupportFile),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit, or the caller is an API token", body = super::error::ErrorBody),
        (status = 404, description = "There is no finished file with this id", body = super::error::ErrorBody),
        (status = 409, description = "`YAGRA_ENABLE_SUPPORT_SEND` is off", body = super::error::ErrorBody),
        (status = 502, description = "GitHub gave no code", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn ask_support_github(
    _guard: SupportAccess,
    admin: Admin,
    Caller(session): Caller,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<(StatusCode, Json<SupportFile>)> {
    let sender = sender_of(&admin)?;
    if admin
        .support_files
        .view(id)
        .is_none_or(|f| f.text.is_none())
    {
        return Err(no_such_file());
    }
    let code =
        sender.github.code().await.map_err(|_| {
            ApiError::bad_gateway("github_unreachable", "GitHub could not be reached")
        })?;
    admin
        .support_files
        .ask_permission(id, session.user_id, code, |code| async move {
            sender.github.wait(code).await
        })
        .map(|f| (StatusCode::ACCEPTED, Json(f)))
        .ok_or_else(no_such_file)
}

/// Stop waiting for the permission on GitHub, or forget one that was given.
#[utoipa::path(
    delete, path = "/api/v1/system/support-files/{id}/github", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    responses(
        (status = 204, description = "Forgotten"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit, or the caller is an API token", body = super::error::ErrorBody),
        (status = 404, description = "Core does not hold the file", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn drop_support_github(
    _guard: SupportAccess,
    admin: Admin,
    _: Caller,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<StatusCode> {
    if admin.support_files.drop_permission(id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_such_file())
    }
}

/// Post the issue again, after it failed. The file is not sent again.
///
/// An earlier try whose answer was lost is looked for first, so there is one issue.
#[utoipa::path(
    post, path = "/api/v1/system/support-files/{id}/issue", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    responses(
        (status = 202, description = "Being posted", body = SupportFile),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit, or the caller is an API token", body = super::error::ErrorBody),
        (status = 404, description = "There is no file with this id that was sent with an issue to post", body = super::error::ErrorBody),
        (status = 409, description = "The caller gave no permission on GitHub (`github_not_allowed`), it is being posted or has been (`support_already_posted`), or `YAGRA_ENABLE_SUPPORT_SEND` is off", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn post_support_issue(
    _guard: SupportAccess,
    admin: Admin,
    Caller(session): Caller,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<(StatusCode, Json<SupportFile>)> {
    let sender = sender_of(&admin)?;
    start_posting(&admin.support_files, sender, id, session.user_id)
        .map(|f| (StatusCode::ACCEPTED, Json(f)))
        .map_err(|e| match e {
            NoPost::Gone => no_such_file(),
            NoPost::Already => ApiError::conflict(
                "support_already_posted",
                "this issue is being posted or has been posted",
            ),
            NoPost::NotAllowed => not_allowed(),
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

fn not_known(why: AskFailure) -> ApiError {
    match why {
        AskFailure::Unreachable => ApiError::bad_gateway(
            "support_unreachable",
            "the developers' server could not be reached",
        ),
        AskFailure::Gone => ApiError::not_found(
            "support_request_not_found",
            "this request is not known, or is no longer kept",
        ),
        AskFailure::MessageLimit => ApiError::conflict(
            "support_message_limit",
            "no more messages are taken for this request",
        ),
        AskFailure::Refused => ApiError::bad_gateway(
            "support_refused",
            "the developers' server did not take it; core's log says why",
        ),
        AskFailure::Internal => ApiError::internal("this request could not be read"),
    }
}

/// What the developers replied to a request, and what was written back.
///
/// Core has no copy: it asks them each time this is called.
#[utoipa::path(
    get, path = "/api/v1/system/support-requests/{id}", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The request's id")),
    responses(
        (status = 200, description = "The messages, oldest first", body = SupportConversation),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit", body = super::error::ErrorBody),
        (status = 404, description = "There is no such request, or the developers no longer keep it", body = super::error::ErrorBody),
        (status = 409, description = "`YAGRA_ENABLE_SUPPORT_SEND` is off", body = super::error::ErrorBody),
        (status = 502, description = "The developers' server could not be reached (`support_unreachable`), or refused (`support_refused`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn get_support_conversation(
    _guard: SupportAccess,
    admin: Admin,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<SupportConversation>> {
    let sender = sender_of(&admin)?;
    sender.converse(id, None).await.map(Json).map_err(not_known)
}

/// The longest message the intake takes, in characters.
const MAX_MESSAGE_CHARS: usize = 4000;

/// A message to the developers.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct SupportMessageRequest {
    /// 1 to 4000 characters.
    text: String,
}

/// Write to the developers about a request.
///
/// A text that holds a stored credential, a token or a private key is refused.
#[utoipa::path(
    post, path = "/api/v1/system/support-requests/{id}/messages", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The request's id")),
    request_body = SupportMessageRequest,
    responses(
        (status = 200, description = "The messages, with this one", body = SupportConversation),
        (status = 400, description = "`text` is empty, too long, or holds a secret", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit, or the caller is an API token", body = super::error::ErrorBody),
        (status = 404, description = "There is no such request, or the developers no longer keep it", body = super::error::ErrorBody),
        (status = 409, description = "No more messages are taken for this request, or `YAGRA_ENABLE_SUPPORT_SEND` is off", body = super::error::ErrorBody),
        (status = 502, description = "The developers' server could not be reached (`support_unreachable`), or refused (`support_refused`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn add_support_message(
    _guard: SupportAccess,
    admin: Admin,
    // Speaks for a person, as sending does, so an API token cannot.
    _: Caller,
    Path(id): Path<uuid::Uuid>,
    Json(req): Json<SupportMessageRequest>,
) -> ApiResult<Json<SupportConversation>> {
    let sender = sender_of(&admin)?;
    let text = req.text.trim();
    if text.is_empty() || text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(ApiError::bad_request(
            "invalid_text",
            format!("text must be 1 to {MAX_MESSAGE_CHARS} characters"),
        ));
    }
    refuse_secrets(&admin, &[text]).await?;
    sender
        .converse(id, Some(text))
        .await
        .map(Json)
        .map_err(not_known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests_support::{self, live_state, private_state};
    use yagra_common::Role;
    use yagra_ops::support_github::Github;
    use yagra_ops::support_requests::SupportRequestRepo;
    use yagra_ops::support_send::Intake;

    const FILES: &str = "/api/v1/system/support-files";
    const SENT: &str = "/api/v1/system/support-requests";
    const THREAD: &str = r#"{"public":"waiting","public_url":null,"messages":[
        {"id":1,"sender":"developer","text":"try this","created_at":1767052900}]}"#;

    #[test]
    fn an_address_is_checked_and_an_empty_one_is_none() {
        let contact = |c: &str| {
            SupportSendRequest {
                public: None,
                contact: Some(c.to_owned()),
            }
            .check()
            .map(|(_, contact)| contact)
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
    async fn every_route_is_shut_to_the_wrong_caller() {
        let st = private_state();
        let operator = tests_support::token(&st, Role::Operator);
        let send = format!("{FILES}/{}/send", uuid::Uuid::new_v4());
        let one = format!("{SENT}/{}", uuid::Uuid::new_v4());
        let say = format!("{one}/messages");
        let github = send.replace("/send", "/github");
        let issue = send.replace("/send", "/issue");
        for (method, path) in [
            ("POST", &*send),
            ("POST", &github),
            ("DELETE", &github),
            ("POST", &issue),
            ("GET", SENT),
            ("GET", &one),
            ("POST", &say),
        ] {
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
            Github::at(base, base),
            enabled,
            false,
        ));
        st.admin = Some(Arc::new(admin));
        st
    }

    async fn made(st: &ApiState, token: &str) -> String {
        let body = serde_json::json!({
            "kind": "problem",
            "area": "upgrade",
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
        let (addr, seen) = yagra_base::httpfake::serve(vec![
            (201, r#"{"receipt":"A","file":"done"}"#.to_owned()),
            (200, THREAD.to_owned()),
            (200, THREAD.to_owned()),
            (429, r#"{"error":{"code":"message_limit"}}"#.to_owned()),
        ])
        .await;
        let st = state(pool, &format!("http://{addr}"), true).await;
        let token = tests_support::token(&st, Role::Admin);
        let one = made(&st, &token).await;
        let file = until(&st, &token, &one, |v| v["state"] == "ready").await;
        assert_eq!(file["text"]["title"], "the graphs went blank");
        assert!(file["send"].is_null());

        let send = format!("{one}/send");
        let words = |title: &str| {
            serde_json::json!({
                "public": { "title": title, "body": "", "publisher": "developers" }, "contact": "user@example.com",
            })
        };
        // Not before somebody has it to look at, and never with a secret or without a title.
        let (status, v) =
            tests_support::send(&st, "POST", &send, &token, Some(words("blank graphs"))).await;
        assert_eq!(
            (status, &v["error"]["code"]),
            (StatusCode::CONFLICT, &"support_not_downloaded".into())
        );
        let get = format!("{one}/archive");
        let status = tests_support::status_of(st.clone(), "GET", &get, Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        for (title, code) in [
            (" ", "invalid_title"),
            ("two\nlines", "invalid_title"),
            ("-----BEGIN PRIVATE KEY-----", "text_holds_secret"),
        ] {
            let ask = Some(words(title));
            let (status, v) = tests_support::send(&st, "POST", &send, &token, ask).await;
            assert_eq!(
                (status, &v["error"]["code"]),
                (StatusCode::BAD_REQUEST, &code.into())
            );
        }
        assert!(seen.lock().unwrap().is_empty());

        let ask = words(" blank graphs ");
        let (status, v) = tests_support::send(&st, "POST", &send, &token, Some(ask.clone())).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        until(&st, &token, &one, |v| v["send"]["state"] == "sent").await;
        let (status, v) = tests_support::send(&st, "POST", &send, &token, Some(ask)).await;
        assert_eq!(
            (status, &v["error"]["code"]),
            (StatusCode::CONFLICT, &"support_already_sent".into())
        );

        let given: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
        assert_eq!(given["title"], "the graphs went blank");
        assert_eq!(given["public"]["title"], "blank graphs");
        assert_eq!(given["public"]["facts"], file["text"]["facts"]);
        assert_eq!(given["public"]["facts"][0]["value"], "Upgrade");
        assert_eq!(given["contact"], "user@example.com");

        let (status, v) = tests_support::send(&st, "GET", SENT, &token, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["can_send"], true);
        assert_eq!(v["items"][0]["receipt"], file["receipt"]);
        assert_eq!(v["items"][0]["file_sent"], true);
        assert!(!v.to_string().contains("example.com"));

        // The replies, and one back.
        let one = format!("{SENT}/{}", v["items"][0]["id"].as_str().unwrap());
        let (status, v) = tests_support::send(&st, "GET", &one, &token, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["messages"][0]["text"], "try this");
        assert_eq!(v["public"], "waiting");
        let say = format!("{one}/messages");
        let said = |text: String| Some(serde_json::json!({ "text": text }));
        let (status, v) =
            tests_support::send(&st, "POST", &say, &token, said(" it works ".into())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let sent = seen.lock().unwrap().last().unwrap().body.clone();
        assert_eq!(sent, r#"{"text":"it works"}"#);

        // These never leave.
        let before = seen.lock().unwrap().len();
        for (text, code) in [
            (" ".to_owned(), "invalid_text"),
            ("x".repeat(MAX_MESSAGE_CHARS + 1), "invalid_text"),
            (
                "-----BEGIN PRIVATE KEY-----".to_owned(),
                "text_holds_secret",
            ),
        ] {
            let (status, v) = tests_support::send(&st, "POST", &say, &token, said(text)).await;
            assert_eq!(
                (status, &v["error"]["code"]),
                (StatusCode::BAD_REQUEST, &code.into())
            );
        }
        assert_eq!(seen.lock().unwrap().len(), before);

        let (status, v) = tests_support::send(&st, "POST", &say, &token, said("more".into())).await;
        assert_eq!(
            (status, &v["error"]["code"]),
            (StatusCode::CONFLICT, &"support_message_limit".into())
        );
        let other = format!("{SENT}/{}", uuid::Uuid::new_v4());
        let (status, _) = tests_support::send(&st, "GET", &other, &token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// The sender agrees on GitHub, the developers get the file as a private one, and the issue
    /// follows with the sender's token; its address is kept and the developers are told.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_sender_publishes_with_their_own_account(pool: sqlx::PgPool) {
        const URL: &str = "https://github.com/horryworks/Yagra/issues/7";
        let code = r#"{"device_code":"d","user_code":"WDJB-MJHT","expires_in":900,"interval":0}"#;
        let made = serde_json::json!({
            "number": 7, "html_url": URL, "title": "t", "body": null, "created_at": chrono::Utc::now(),
        });
        let (addr, seen) = yagra_base::httpfake::serve(vec![
            (200, code.to_owned()),
            (200, r#"{"access_token":"ghu_secret"}"#.to_owned()),
            (200, r#"{"login":"alice"}"#.to_owned()),
            (201, r#"{"receipt":"A","file":"done"}"#.to_owned()),
            (403, "{}".to_owned()),
            (200, "[]".to_owned()),
            (201, made.to_string()),
            (200, THREAD.to_owned()),
        ])
        .await;
        let st = state(pool, &format!("http://{addr}"), true).await;
        let token = tests_support::token(&st, Role::Admin);
        let one = self::made(&st, &token).await;
        until(&st, &token, &one, |v| v["state"] == "ready").await;
        let get = format!("{one}/archive");
        tests_support::status_of(st.clone(), "GET", &get, Some(&token)).await;

        let (send, github, issue) = (
            format!("{one}/send"),
            format!("{one}/github"),
            format!("{one}/issue"),
        );
        let ask = serde_json::json!({
            "public": { "title": "blank graphs", "body": "b", "publisher": "sender" }, "contact": null,
        });
        let (status, v) = tests_support::send(&st, "POST", &send, &token, Some(ask.clone())).await;
        assert_eq!(
            (status, &v["error"]["code"]),
            (StatusCode::CONFLICT, &"github_not_allowed".into())
        );
        let (status, v) = tests_support::send(&st, "POST", &issue, &token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{v}");

        let (status, v) = tests_support::send(&st, "POST", &github, &token, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        assert_eq!(v["github"]["user_code"], "WDJB-MJHT");
        let v = until(&st, &token, &one, |v| v["github"]["state"] == "allowed").await;
        assert_eq!(v["github"]["account"], "alice");
        assert!(!v.to_string().contains("ghu_secret"));

        let (status, v) = tests_support::send(&st, "POST", &send, &token, Some(ask)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        let v = until(&st, &token, &one, |v| v["issue"]["state"] == "failed").await;
        assert_eq!(v["send"]["state"], "sent");
        assert_eq!(v["issue"]["failure"], "refused");
        let (status, v) = tests_support::send(&st, "POST", &issue, &token, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        let v = until(&st, &token, &one, |v| v["issue"]["state"] == "posted").await;
        assert_eq!(
            (&v["issue"]["number"], &v["issue"]["url"]),
            (&7.into(), &URL.into())
        );
        assert!(v["github"].is_null());
        let (status, _) = tests_support::send(&st, "POST", &issue, &token, None).await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (_, v) = tests_support::send(&st, "GET", SENT, &token, None).await;
        assert_eq!(v["items"][0]["issue_url"], URL);
        let (status, _) = tests_support::send(&st, "DELETE", &github, &token, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let seen = seen.lock().unwrap();
        let given: serde_json::Value = serde_json::from_str(&seen[3].body).unwrap();
        assert!(
            given["public"].is_null(),
            "the developers do not publish it too"
        );
        let posted: serde_json::Value = serde_json::from_str(&seen[6].body).unwrap();
        assert_eq!(posted["title"], "blank graphs");
        assert!(posted["body"].as_str().unwrap().contains("`Upgrade`"));
        assert!(seen[6].head.contains("Bearer ghu_secret"));
        assert!(seen[7].body.contains(URL));
    }

    /// Writing to the developers speaks for a person, so even an Admin's API token cannot.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_api_token_cannot_write_to_the_developers(pool: sqlx::PgPool) {
        let (addr, seen) = yagra_base::httpfake::serve(Vec::new()).await;
        let st = state(pool, &format!("http://{addr}"), true).await;
        let (admin, _) = tests_support::account_token(&st, "fixture-admin", Role::Admin).await;
        let mint = serde_json::json!({ "name": "ci", "role": "admin", "surfaces": ["rest"] });
        let (status, v) =
            tests_support::send(&st, "POST", "/api/v1/api-tokens", &admin, Some(mint)).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        let token = v["token"].as_str().unwrap();
        let id = uuid::Uuid::new_v4();
        for (path, body) in [
            (format!("{FILES}/{id}/send"), serde_json::json!({})),
            (format!("{FILES}/{id}/github"), serde_json::json!({})),
            (format!("{FILES}/{id}/issue"), serde_json::json!({})),
            (
                format!("{SENT}/{id}/messages"),
                serde_json::json!({ "text": "hello" }),
            ),
        ] {
            let (status, v) = tests_support::send(&st, "POST", &path, token, Some(body)).await;
            assert_eq!(
                (status, &v["error"]["code"]),
                (StatusCode::FORBIDDEN, &"session_required".into()),
                "{path}"
            );
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    /// With one stored credential unreadable, the typed words cannot be checked for it, so neither
    /// a request nor a message carries them.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn words_that_cannot_be_checked_are_not_sent(pool: sqlx::PgPool) {
        let (addr, seen) = yagra_base::httpfake::serve(Vec::new()).await;
        let st = state(pool.clone(), &format!("http://{addr}"), true).await;
        sqlx::query(
            "INSERT INTO credentials (id, name, kind, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce) \
             VALUES (gen_random_uuid(), 'broken', 'snmp_v2c', 1, '\\x00', '\\x00', '\\x00', '\\x00')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let token = tests_support::token(&st, Role::Admin);
        let one = made(&st, &token).await;
        let file = until(&st, &token, &one, |v| v["state"] == "ready").await;
        assert!(
            !file["text"].to_string().contains("graphs"),
            "{}",
            file["text"]
        );
        assert!(file["text"]["title"]
            .as_str()
            .unwrap()
            .starts_with("[left out"));

        let say = format!("{SENT}/{}/messages", uuid::Uuid::new_v4());
        let body = serde_json::json!({ "text": "hello" });
        let (status, _) = tests_support::send(&st, "POST", &say, &token, Some(body)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(seen.lock().unwrap().is_empty());
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn nothing_is_sent_when_it_is_switched_off(pool: sqlx::PgPool) {
        let (addr, seen) = yagra_base::httpfake::serve(Vec::new()).await;
        let st = state(pool, &format!("http://{addr}"), false).await;
        let token = tests_support::token(&st, Role::Admin);
        let one = made(&st, &token).await;
        until(&st, &token, &one, |v| v["state"] == "ready").await;
        let ask = serde_json::json!({});
        let (status, v) =
            tests_support::send(&st, "POST", &format!("{one}/send"), &token, Some(ask)).await;
        assert_eq!(
            (status, &v["error"]["code"]),
            (StatusCode::CONFLICT, &"support_send_off".into())
        );
        let (_, v) = tests_support::send(&st, "GET", SENT, &token, None).await;
        assert_eq!(v["can_send"], false);
        let one = format!("{SENT}/{}", uuid::Uuid::new_v4());
        let (status, _) = tests_support::send(&st, "GET", &one, &token, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(seen.lock().unwrap().is_empty());
    }
}
