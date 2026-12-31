// SPDX-License-Identifier: AGPL-3.0-only
//! The requests this deployment sent to the developers (ADR-300), and sending one.
//!
//! A row is written once the intake has taken the request, so every row is something to ask about.
//! It keeps what was written and the token that reads the replies, both sealed. The file is not kept.

use crate::support_files::{receipt_of, Ready, SupportFileKind};
use crate::support_github::{Github, GithubFailure, Post, Posted};
use crate::support_send::{
    seal, AskFailure, Choices, Envelope, FileNote, Intake, SupportConversation, SupportSendFailure,
    Token, MAX_FILE_BYTES, SEAL_BYTES,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, Row};
use std::sync::Arc;
use uuid::Uuid;
use yagra_base::sealed_row::{sealed_from_row, sealed_from_row_opt, BindSealed};
use yagra_base::secrets::Kek;
use yagra_secrets::EnvelopeCipher;

/// How long the intake keeps a request. After it there is nothing to ask about.
const KEPT_DAYS: i32 = 365;

/// One request that was sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportRequest {
    pub id: Uuid,
    /// The receipt number, the same as the support file's.
    pub receipt: String,
    pub kind: SupportFileKind,
    pub title: String,
    /// What it said. Absent for one sent without a text, for one sent before core kept it, and when
    /// the stored text cannot be decrypted.
    pub body: Option<String>,
    /// Its sender agreed that the text may be published.
    pub public: bool,
    /// The GitHub issue its sender posted with their own account. Absent when they did not.
    pub issue_url: Option<String>,
    /// Whether the file arrived. False while it is on its way, and when it never did.
    pub file_sent: bool,
    /// Who sent it.
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

/// The `support_requests` table.
pub struct SupportRequestRepo {
    pool: PgPool,
    cipher: EnvelopeCipher<Kek>,
}

impl SupportRequestRepo {
    #[must_use]
    pub fn new(pool: PgPool, kek: Kek) -> Self {
        Self {
            pool,
            cipher: EnvelopeCipher::new(kek),
        }
    }

    /// Remember a request the intake has taken, and forget those it no longer keeps. For one sent
    /// again, what its sender chose the last time counts, as it does there.
    async fn add(&self, p: &Parcel) -> anyhow::Result<()> {
        let sealed = self.cipher.seal(p.token.expose().as_bytes())?;
        let body = &p.ready.outline.text.body;
        let sealed_body = self.cipher.seal(body.as_bytes())?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO support_requests (id, kind, title, is_public, created_by, key_id, \
             wrapped_dek, dek_nonce, ciphertext, ct_nonce) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT (id) DO UPDATE SET is_public = EXCLUDED.is_public",
        )
        .bind(p.id)
        .bind(p.kind.as_str())
        .bind(&p.ready.outline.text.title)
        .bind(p.choices.public.is_some())
        .bind(&p.by)
        .bind_sealed(&sealed)
        .execute(&mut *tx)
        .await?;
        if !body.is_empty() {
            sqlx::query(
                "INSERT INTO support_request_texts (request_id, key_id, wrapped_dek, dek_nonce, \
                 ciphertext, ct_nonce) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
            )
            .bind(p.id)
            .bind_sealed(&sealed_body)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "DELETE FROM support_requests WHERE created_at < now() - make_interval(days => $1)",
        )
        .bind(KEPT_DAYS)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn file_sent(&self, id: Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE support_requests SET file_sent = true WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn issue_posted(&self, id: Uuid, url: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE support_requests SET issue_url = $2 WHERE id = $1")
            .bind(id)
            .bind(url)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The token of a request, or `None` when there is no such request.
    async fn token(&self, id: Uuid) -> anyhow::Result<Option<Token>> {
        let row = sqlx::query(
            "SELECT key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce \
             FROM support_requests WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let plain = self.cipher.open(&sealed_from_row(&row)?)?;
        let text = std::str::from_utf8(plain.as_slice())?;
        Ok(Some(Token::stored(text.to_owned())))
    }

    /// Every request sent, newest first.
    ///
    /// # Errors
    /// The database could not be read.
    pub async fn list(&self) -> anyhow::Result<Vec<SupportRequest>> {
        let rows = sqlx::query(
            "SELECT id, kind, title, is_public, issue_url, file_sent, created_by, created_at, \
             t.key_id, t.wrapped_dek, t.dek_nonce, t.ciphertext, t.ct_nonce \
             FROM support_requests LEFT JOIN support_request_texts t ON t.request_id = id \
             ORDER BY created_at DESC, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .filter_map(|r| {
                // A kind this build does not know came from a newer core.
                let kind = r
                    .try_get::<String, _>("kind")
                    .map(|k| SupportFileKind::from_token(&k));
                match kind {
                    Ok(None) => None,
                    Ok(Some(kind)) => Some(self.read_row(r, kind)),
                    Err(e) => Some(Err(e.into())),
                }
            })
            .collect()
    }

    fn read_row(
        &self,
        r: &sqlx::postgres::PgRow,
        kind: SupportFileKind,
    ) -> anyhow::Result<SupportRequest> {
        let id: Uuid = r.try_get("id")?;
        // One text that cannot be opened must not hide every request.
        let body = sealed_from_row_opt(r)?.and_then(|s| match self.cipher.open(&s) {
            Ok(plain) => Some(String::from_utf8_lossy(plain.as_slice()).into_owned()),
            Err(e) => {
                tracing::error!(error = %e, "support request: reading its text failed");
                None
            }
        });
        Ok(SupportRequest {
            id,
            receipt: receipt_of(id),
            kind,
            title: r.try_get("title")?,
            body,
            public: r.try_get("is_public")?,
            issue_url: r.try_get("issue_url")?,
            file_sent: r.try_get("file_sent")?,
            created_by: r.try_get("created_by")?,
            created_at: r.try_get("created_at")?,
        })
    }
}

/// One finished support file on its way to the developers.
pub struct Parcel {
    pub id: Uuid,
    pub kind: SupportFileKind,
    pub filename: String,
    pub ready: Arc<Ready>,
    pub token: Token,
    pub choices: Choices,
    /// Who sends it.
    pub by: String,
}

/// What sends support files, and remembers them.
pub struct SupportSender {
    pub requests: SupportRequestRepo,
    intake: Intake,
    pub github: Github,
    /// `YAGRA_ENABLE_SUPPORT_SEND`: whether this deployment may send at all.
    pub enabled: bool,
    /// This is a development build, so what it sends is a trial.
    lab: bool,
}

impl SupportSender {
    #[must_use]
    pub fn new(
        requests: SupportRequestRepo,
        intake: Intake,
        github: Github,
        enabled: bool,
        lab: bool,
    ) -> Self {
        Self {
            requests,
            intake,
            github,
            enabled,
            lab,
        }
    }

    /// Send one. The same parcel sent again, after any failure, is still one request.
    ///
    /// # Errors
    /// Why it did not arrive.
    pub async fn deliver(&self, p: Parcel) -> Result<(), SupportSendFailure> {
        let internal = |what: &'static str| {
            move |e: anyhow::Error| {
                tracing::error!(error = %e, "support request: {what} failed");
                SupportSendFailure::Internal
            }
        };
        if p.ready.archive.len() + SEAL_BYTES > MAX_FILE_BYTES {
            return Err(SupportSendFailure::TooLarge);
        }
        // Sealing fifty megabytes is not for a runtime thread.
        let ready = p.ready.clone();
        let sealed = tokio::task::spawn_blocking(move || seal(&ready.archive))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|r| r.map_err(anyhow::Error::from))
            .map_err(internal("sealing"))?;
        let file = FileNote {
            name: &p.filename,
            size: sealed.len(),
        };
        let envelope = Envelope::new(p.id, p.kind, &p.ready.outline, &p.choices, self.lab, file);
        let wanted = self.intake.hand_in(&envelope, &p.token).await?;
        self.requests
            .add(&p)
            .await
            .map_err(internal("remembering it"))?;
        if wanted {
            self.intake.hand_in_file(p.id, &p.token, sealed).await?;
        }
        self.requests
            .file_sent(p.id)
            .await
            .map_err(internal("remembering its file"))?;
        tracing::info!(receipt = %receipt_of(p.id), "support request sent");
        Ok(())
    }

    /// Post the issue of a request that has arrived, remember where it is, and tell the developers.
    ///
    /// # Errors
    /// Why it is not on GitHub.
    pub async fn publish(&self, id: Uuid, p: Post) -> Result<Posted, GithubFailure> {
        let at = self.github.post(&p).await?;
        // It is on GitHub now whatever happens next, so neither of these makes it a failure.
        if let Err(e) = self.requests.issue_posted(id, &at.url).await {
            tracing::error!(error = %e, "support issue: remembering it failed");
        }
        let said = format!("Published by its sender: {}", at.url);
        if let Err(why) = self.converse(id, Some(&said)).await {
            tracing::warn!(?why, "support issue: the developers were not told of it");
        }
        tracing::info!(receipt = %receipt_of(id), number = at.number, "support issue posted");
        Ok(at)
    }

    /// What was said about a request; with `text`, after adding that to it.
    ///
    /// # Errors
    /// Why it is not known, or the text did not arrive.
    pub async fn converse(
        &self,
        id: Uuid,
        text: Option<&str>,
    ) -> Result<SupportConversation, AskFailure> {
        let token = self.requests.token(id).await.map_err(|e| {
            tracing::error!(error = %e, "support request: reading its token failed");
            AskFailure::Internal
        })?;
        let token = token.ok_or(AskFailure::Gone)?;
        match text {
            None => self.intake.thread(id, &token).await,
            Some(text) => self.intake.say(id, &token, text).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support_send::{Outline, SupportText};
    use yagra_base::httpfake::serve;

    fn parcel(id: Uuid, token: &Token) -> Parcel {
        let outline = Outline {
            text: SupportText {
                title: "it broke".into(),
                body: "b".into(),
                facts: Vec::new(),
            },
            private_facts: Vec::new(),
            group_key: None,
            language: None,
        };
        Parcel {
            id,
            kind: SupportFileKind::Problem,
            filename: "f.tar.gz".into(),
            ready: Arc::new(Ready::for_test(b"gz".to_vec(), outline)),
            token: token.clone(),
            choices: Choices::default(),
            by: "a".into(),
        }
    }

    async fn sender(pool: PgPool, replies: &[(u16, &str)]) -> SupportSender {
        let replies = replies.iter().map(|(s, b)| (*s, (*b).to_owned())).collect();
        let (addr, _) = serve(replies).await;
        let kek: Kek = Arc::new(yagra_secrets::StaticKeyProvider::single([7; 32]));
        let intake = Intake::at(&format!("http://{addr}"));
        let github = Github::at(&format!("http://{addr}"), &format!("http://{addr}"));
        SupportSender::new(
            SupportRequestRepo::new(pool, kek),
            intake,
            github,
            true,
            false,
        )
    }

    const WANTED: &str = r#"{"receipt":"A","file":"wanted"}"#;
    const DONE: &str = r#"{"receipt":"A","file":"done"}"#;
    const FULL: &str = r#"{"error":{"code":"full","message":"m"}}"#;

    /// Refused: no row. Taken but the file was lost: a row that says so. Sent again: the same row.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_request_is_remembered_once_it_is_taken(pool: PgPool) {
        let (id, token) = (Uuid::new_v4(), Token::new().unwrap());
        let replies = [
            (507, FULL),
            (201, WANTED),
            (502, "<html>"),
            (200, WANTED),
            (200, DONE),
        ];
        let s = sender(pool, &replies).await;

        assert_eq!(
            s.deliver(parcel(id, &token)).await,
            Err(SupportSendFailure::Full)
        );
        assert!(s.requests.list().await.unwrap().is_empty());

        let lost = s.deliver(parcel(id, &token)).await;
        assert_eq!(lost, Err(SupportSendFailure::Unreachable));
        let one = s.requests.list().await.unwrap();
        assert_eq!((one.len(), one[0].file_sent), (1, false));
        assert_eq!(one[0].body.as_deref(), Some("b"));

        let mut again = parcel(id, &token);
        again.choices.public = Some(again.ready.outline.text.clone());
        s.deliver(again).await.unwrap();
        let one = s.requests.list().await.unwrap();
        assert_eq!((one.len(), one[0].file_sent), (1, true));
        assert!(one[0].public, "the last choice counts");

        // The stored token is the one the request was handed in with.
        let read = s.requests.token(id).await.unwrap().unwrap();
        assert_eq!(read.expose(), token.expose());
        assert_eq!(
            (one[0].receipt.as_str(), one[0].created_by.as_str()),
            (&*receipt_of(id), "a")
        );
    }

    /// The token is what reads somebody's replies, so the database holds it sealed.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_token_is_stored_sealed_and_old_requests_go(pool: PgPool) {
        let token = Token::new().unwrap();
        let s = sender(pool.clone(), &[(201, DONE), (201, DONE)]).await;
        let old = Uuid::new_v4();
        s.deliver(parcel(old, &token)).await.unwrap();
        let row = sqlx::query("SELECT * FROM support_requests")
            .fetch_one(&pool)
            .await
            .unwrap();
        let sealed = sealed_from_row(&row).unwrap();
        assert_ne!(sealed.ciphertext, token.expose().as_bytes());
        assert_eq!(
            s.requests.cipher.open(&sealed).unwrap().as_slice(),
            token.expose().as_bytes()
        );

        let text = sqlx::query("SELECT * FROM support_request_texts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_ne!(sealed_from_row(&text).unwrap().ciphertext, b"b");
        sqlx::query("UPDATE support_request_texts SET ciphertext = '\\x00'")
            .execute(&pool)
            .await
            .unwrap();
        let unread = s.requests.list().await.unwrap();
        assert_eq!((unread.len(), unread[0].body.as_deref()), (1, None));

        sqlx::query("UPDATE support_requests SET created_at = now() - interval '366 days'")
            .execute(&pool)
            .await
            .unwrap();
        let new = Uuid::new_v4();
        s.deliver(parcel(new, &token)).await.unwrap();
        let left: Vec<Uuid> = s
            .requests
            .list()
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(left, [new]);
        assert_eq!(s.converse(old, None).await, Err(AskFailure::Gone));
    }
}
