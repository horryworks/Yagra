// SPDX-License-Identifier: AGPL-3.0-only
//! Publishing a support request with its sender's own GitHub account (ADR-300 decisions 23-25).
//!
//! GitHub's device flow: core asks for a short code, the person enters it on GitHub and agrees, and
//! core is given a token that acts for them. No secret of ours is involved, so nothing here has to
//! be hidden in a product everyone can read.
//!
//! The token is limited to one repository and to its issues. It lives in core's memory only, is
//! never logged, and is dropped once the issue is posted.

use crate::support_files::SupportFileKind;
use crate::support_send::{SupportText, Token};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use yagra_base::http::{client, read_json, Redirects, Unread};

/// The GitHub App "Yagra NMS". Public by design: it names the app and proves nothing.
const CLIENT_ID: &str = "Iv23liI9iUVV0I1KWCTy";
const REPOSITORY: &str = "horryworks/Yagra";
/// The same repository, as the token is limited to it.
const REPOSITORY_ID: &str = "1263078491";

const TIMEOUT: Duration = Duration::from_secs(20);
/// What GitHub adds to the wait when it is asked too often.
const SLOWER: u64 = 5;
/// How far GitHub's clock and ours may disagree when a posted issue is looked for.
const SKEW: chrono::Duration = chrono::Duration::minutes(5);

/// Why GitHub did not do it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubFailure {
    /// GitHub could not be reached, or did not answer properly. The issue may still be there;
    /// trying again looks for it first.
    Unreachable,
    /// The person declined on GitHub.
    Denied,
    /// The code ran out, or GitHub no longer takes the permission: it has to be given again.
    Expired,
    /// GitHub answered with a refusal, most often because this account may not post here. Core's log
    /// has the status or the code.
    Refused,
}

/// What the person enters on GitHub, and what core asks with meanwhile.
pub struct Code {
    pub user_code: String,
    device_code: Token,
    interval: u64,
    expires_in: u64,
}

#[cfg(test)]
impl Code {
    pub(crate) fn for_test(user_code: &str) -> Self {
        Self {
            user_code: user_code.to_owned(),
            device_code: Token::stored(String::new()),
            interval: 0,
            expires_in: 0,
        }
    }
}

/// The account that agreed, and the token that acts for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub login: String,
    pub token: Token,
}

/// An issue that was posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    pub number: u64,
    pub url: String,
}

/// One issue to post.
pub struct Post {
    pub kind: SupportFileKind,
    pub text: SupportText,
    pub account: Account,
    /// When it was first tried. It may have arrived then with only the answer lost.
    pub tried: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct CodeAnswer {
    device_code: String,
    user_code: String,
    expires_in: u64,
    interval: u64,
}
#[derive(Deserialize)]
struct TokenAnswer {
    access_token: Option<String>,
    error: Option<String>,
    interval: Option<u64>,
}
#[derive(Deserialize)]
struct User {
    login: String,
}
#[derive(Deserialize)]
struct Issue {
    number: u64,
    html_url: String,
    title: String,
    body: Option<String>,
    created_at: DateTime<Utc>,
}

/// GitHub, as core talks to it.
#[derive(Clone)]
pub struct Github {
    site: String,
    api: String,
    http: reqwest::Client,
}

impl Default for Github {
    fn default() -> Self {
        Self::at("https://github.com", "https://api.github.com")
    }
}

impl Github {
    /// GitHub at other addresses, for a test.
    #[must_use]
    pub fn at(site: &str, api: &str) -> Self {
        Self {
            site: site.to_owned(),
            api: api.to_owned(),
            http: client(TIMEOUT, Redirects::None),
        }
    }

    /// Ask for a code to enter on GitHub.
    ///
    /// # Errors
    /// Why there is none.
    pub async fn code(&self) -> Result<Code, GithubFailure> {
        let form = [("client_id", CLIENT_ID)];
        let a: CodeAnswer = self.form("login/device/code", &form).await?;
        Ok(Code {
            user_code: a.user_code,
            device_code: Token::stored(a.device_code),
            // GitHub names the pause. None at all would ask it without a stop.
            interval: a.interval.max(1),
            expires_in: a.expires_in,
        })
    }

    /// Wait until the person has answered on GitHub.
    ///
    /// # Errors
    /// They declined, or the code ran out.
    pub async fn wait(&self, code: Code) -> Result<Account, GithubFailure> {
        let limit = Duration::from_secs(code.expires_in);
        tokio::time::timeout(limit, self.ask_until_answered(code))
            .await
            .unwrap_or(Err(GithubFailure::Expired))
    }

    async fn ask_until_answered(&self, code: Code) -> Result<Account, GithubFailure> {
        let mut every = code.interval;
        loop {
            tokio::time::sleep(Duration::from_secs(every)).await;
            let form = [
                ("client_id", CLIENT_ID),
                ("device_code", code.device_code.expose()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("repository_id", REPOSITORY_ID),
            ];
            // One lost answer is not the end of it: the code is good until it runs out.
            let Ok(a) = self
                .form::<TokenAnswer>("login/oauth/access_token", &form)
                .await
            else {
                continue;
            };
            if let Some(token) = a.access_token {
                return self.account(Token::stored(token)).await;
            }
            match a.error.as_deref() {
                Some("authorization_pending") => {}
                Some("slow_down") => every = a.interval.unwrap_or(every + SLOWER).max(every),
                Some("access_denied") => return Err(GithubFailure::Denied),
                Some("expired_token") => return Err(GithubFailure::Expired),
                other => {
                    tracing::warn!(code = other, "support issue: GitHub gave no permission");
                    return Err(GithubFailure::Refused);
                }
            }
        }
    }

    async fn account(&self, token: Token) -> Result<Account, GithubFailure> {
        let user: User = self.api(self.http.get(self.url("user")), &token).await?;
        Ok(Account {
            login: user.login,
            token,
        })
    }

    /// Post an issue, unless an earlier try already did.
    ///
    /// # Errors
    /// Why it is not there.
    pub async fn post(&self, p: &Post) -> Result<Posted, GithubFailure> {
        let body = body_of(p.kind, &p.text);
        if let Some(tried) = p.tried {
            if let Some(there) = self.find(p, &body, tried - SKEW).await? {
                return Ok(there);
            }
        }
        let ask = self
            .http
            .post(self.url(&format!("repos/{REPOSITORY}/issues")))
            .json(&serde_json::json!({ "title": p.text.title, "body": body }));
        let made: Issue = self.api(ask, &p.account.token).await?;
        Ok(made.into())
    }

    /// The issue an earlier try left: this account's, with the same words, no older than that try.
    async fn find(
        &self,
        p: &Post,
        body: &str,
        since: DateTime<Utc>,
    ) -> Result<Option<Posted>, GithubFailure> {
        let ask = self
            .http
            .get(self.url(&format!("repos/{REPOSITORY}/issues")))
            .query(&[
                ("creator", p.account.login.as_str()),
                ("state", "all"),
                ("sort", "created"),
                ("direction", "desc"),
                ("per_page", "30"),
            ]);
        let recent: Vec<Issue> = self.api(ask, &p.account.token).await?;
        let plain = |s: &str| s.replace("\r\n", "\n").trim_end().to_owned();
        Ok(recent
            .into_iter()
            .find(|i| {
                i.created_at >= since
                    && i.title == p.text.title
                    && plain(i.body.as_deref().unwrap_or_default()) == plain(body)
            })
            .map(Into::into))
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.api)
    }

    async fn form<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, &str)],
    ) -> Result<T, GithubFailure> {
        let ask = self
            .http
            .post(format!("{}/{path}", self.site))
            .header("Accept", "application/json")
            .form(form);
        answer(ask).await
    }

    async fn api<T: serde::de::DeserializeOwned>(
        &self,
        ask: reqwest::RequestBuilder,
        token: &Token,
    ) -> Result<T, GithubFailure> {
        let ask = ask
            .bearer_auth(token.expose())
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        answer(ask).await
    }
}

impl From<Issue> for Posted {
    fn from(i: Issue) -> Self {
        Self {
            number: i.number,
            url: i.html_url,
        }
    }
}

/// GitHub's answer. The log gets the status and never what was sent or received: either may hold a
/// token.
async fn answer<T: serde::de::DeserializeOwned>(
    ask: reqwest::RequestBuilder,
) -> Result<T, GithubFailure> {
    let lost = |e: reqwest::Error| {
        tracing::warn!(error = %e.without_url(), "support issue: GitHub did not answer");
        GithubFailure::Unreachable
    };
    let resp = ask.send().await.map_err(lost)?;
    let status = resp.status();
    if status.is_success() {
        return read_json(resp).await.map_err(|e| match e {
            Unread::Lost(e) => lost(e),
            Unread::Odd => {
                tracing::warn!("support issue: GitHub's answer could not be read");
                GithubFailure::Unreachable
            }
        });
    }
    tracing::warn!(%status, "support issue: GitHub said no");
    Err(match status.as_u16() {
        401 => GithubFailure::Expired,
        429 | 500..=599 => GithubFailure::Unreachable,
        _ => GithubFailure::Refused,
    })
}

/// The issue's text. The words are quoted, so nothing in them mentions, links or closes anything.
/// The last line tells the repository which label to put on it: only somebody who may write there
/// can set one.
fn body_of(kind: SupportFileKind, text: &SupportText) -> String {
    let mut parts = Vec::new();
    if !text.body.trim().is_empty() {
        let mut fence = "```".to_owned();
        while text.body.contains(&fence) {
            fence.push('`');
        }
        parts.push(format!("{fence}text\n{}\n{fence}", text.body));
    }
    if !text.facts.is_empty() {
        let cell = |s: &str| {
            let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("`{}`", line.replace('`', "'").replace('|', "\\|"))
        };
        let rows = text
            .facts
            .iter()
            .map(|f| format!("| {} | {} |", cell(&f.name), cell(&f.value)));
        let head = ["| | |".to_owned(), "|---|---|".to_owned()];
        parts.push(head.into_iter().chain(rows).collect::<Vec<_>>().join("\n"));
    }
    parts.push(format!("<!-- yagra-support: {} -->", kind.as_str()));
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support_send::SupportFact;
    use yagra_base::httpfake::{serve, Seen};

    async fn github(
        replies: &[(u16, &str)],
    ) -> (Github, std::sync::Arc<std::sync::Mutex<Vec<Seen>>>) {
        let replies = replies.iter().map(|(s, b)| (*s, (*b).to_owned())).collect();
        let (addr, seen) = serve(replies).await;
        let at = format!("http://{addr}");
        (Github::at(&at, &at), seen)
    }

    const CODE: &str =
        r#"{"device_code":"dev-secret","user_code":"WDJB-MJHT","expires_in":900,"interval":0}"#;
    const PENDING: &str = r#"{"error":"authorization_pending"}"#;
    const GIVEN: &str = r#"{"access_token":"ghu_secret","token_type":"bearer"}"#;

    fn post(tried: Option<DateTime<Utc>>) -> Post {
        Post {
            kind: SupportFileKind::Problem,
            text: SupportText {
                title: "it broke".into(),
                body: "see ``` and @someone".into(),
                facts: vec![SupportFact::new("Area", "a|b`c\nd")],
            },
            account: Account {
                login: "alice".into(),
                token: Token::stored("ghu_secret".into()),
            },
            tried,
        }
    }

    #[tokio::test]
    async fn permission_is_waited_for_and_limited_to_one_repository() {
        let (g, seen) = github(&[
            (200, CODE),
            (200, PENDING),
            (502, "<html>"),
            (200, GIVEN),
            (200, r#"{"login":"alice"}"#),
        ])
        .await;
        let code = g.code().await.unwrap();
        assert_eq!(code.user_code, "WDJB-MJHT");
        let account = g.wait(code).await.unwrap();
        assert_eq!(account.login, "alice");
        assert!(!format!("{account:?}").contains("ghu_secret"));
        let seen = seen.lock().unwrap();
        assert!(seen[1]
            .body
            .contains(&format!("repository_id={REPOSITORY_ID}")));
        assert!(seen[4].head.contains("Bearer ghu_secret"));
    }

    #[tokio::test]
    async fn no_permission_says_why() {
        for (error, want) in [
            ("access_denied", GithubFailure::Denied),
            ("expired_token", GithubFailure::Expired),
            ("device_flow_disabled", GithubFailure::Refused),
        ] {
            let said = format!(r#"{{"error":"{error}"}}"#);
            let (g, _) = github(&[(200, CODE), (200, &said)]).await;
            let code = g.code().await.unwrap();
            assert_eq!(g.wait(code).await, Err(want), "{error}");
        }
        // Nobody answers before the code runs out.
        let short = CODE.replace("900", "0");
        let (g, _) = github(&[(200, &short), (200, PENDING)]).await;
        let code = g.code().await.unwrap();
        assert_eq!(g.wait(code).await, Err(GithubFailure::Expired));
    }

    #[test]
    fn the_words_cannot_leave_their_quote() {
        let p = post(None);
        assert_eq!(
            body_of(p.kind, &p.text),
            "````text\nsee ``` and @someone\n````\n\n| | |\n|---|---|\n| `Area` | `a\\|b'c d` |\n\n\
             <!-- yagra-support: problem -->"
        );
    }

    fn issue(number: u64, body: &str, at: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "number": number, "html_url": format!("https://github.com/{REPOSITORY}/issues/{number}"),
            "title": "it broke", "body": body, "created_at": at,
        })
    }

    #[tokio::test]
    async fn a_try_whose_answer_was_lost_is_found_and_not_repeated() {
        let now = Utc::now();
        let p = post(Some(now));
        let body = body_of(p.kind, &p.text);
        let old = issue(1, &body, now - chrono::Duration::days(1));
        let there = issue(3, &body.replace('\n', "\r\n"), now);
        let list = serde_json::json!([issue(4, "another", now), there, old]).to_string();
        let (g, seen) = github(&[(200, &list)]).await;
        assert_eq!(g.post(&p).await.unwrap().number, 3);
        assert_eq!(seen.lock().unwrap().len(), 1);

        // Not there: posted. Not known: not posted.
        let made = issue(5, &body, now).to_string();
        let list = serde_json::json!([old]).to_string();
        let (g, seen) = github(&[(200, &list), (201, &made)]).await;
        assert_eq!(g.post(&p).await.unwrap().number, 5);
        assert_eq!(seen.lock().unwrap()[1].method, "POST");
        let (g, seen) = github(&[(503, "")]).await;
        assert_eq!(g.post(&p).await, Err(GithubFailure::Unreachable));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_refusal_is_told_from_a_permission_that_ran_out() {
        for (status, want) in [
            (401, GithubFailure::Expired),
            (403, GithubFailure::Refused),
            (404, GithubFailure::Refused),
            (502, GithubFailure::Unreachable),
        ] {
            let (g, _) = github(&[(status, "{}")]).await;
            assert_eq!(g.post(&post(None)).await, Err(want), "{status}");
        }
    }
}
