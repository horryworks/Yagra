// SPDX-License-Identifier: AGPL-3.0-only
//! Sending a support file to the developers (ADR-300).
//!
//! Core sends, not the browser: the file is already here, the WebUI's content security policy keeps
//! forbidding every other host, and the token that reads the replies never reaches a page.
//!
//! The file is sealed for the developers before it leaves, so the intake that stores it cannot read
//! it. The form of the request and of the sealed file is `CONTRACT.md` in the intake's repository;
//! every product of the family uses the same one.

use crate::support_files::SupportFileKind;
use data_encoding::{BASE64, BASE64URL_NOPAD};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;
use yagra_base::http::{client, Redirects};

/// Where requests go. Not a setting: a deployment that must not send switches it off, and one that
/// could be pointed elsewhere could be pointed at somebody else.
pub const INTAKE: &str = "https://support.yagra.dev";
/// The largest sealed file the intake takes.
pub const MAX_FILE_BYTES: usize = 50 * 1024 * 1024;
/// How long a small request may take.
const ASK_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the file may take. Fifty megabytes over one megabit per second is seven minutes.
const FILE_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Which of the developers' keys the file is sealed for, and its public half.
const KEY_ID: u8 = 1;
const RECIPIENT: &str =
    "BIjx6m9CGF2nb1kPuv7e4MjxRxlyhx7NdEKiloPA7Iv034nxMI0zba4NO5PzlUpoKs+FhhLgKKUvG4QyG4tm8Fw=";

const MAGIC: &[u8] = b"YSUP\x01";
const POINT: usize = 65;
/// What stands before the encrypted part: the magic with its version, the key id, a public key.
const HEADER: usize = MAGIC.len() + 1 + POINT;
/// How much larger a sealed file is than the file.
pub const SEAL_BYTES: usize = HEADER + 16;

/// The key and the nonce, taken from one derivation.
struct KeyAndNonce;
impl KeyType for KeyAndNonce {
    fn len(&self) -> usize {
        44
    }
}

/// The system could not give random bytes, or a key was refused.
#[derive(Debug, thiserror::Error)]
#[error("the file could not be sealed")]
pub struct SealError;

impl From<ring::error::Unspecified> for SealError {
    fn from(_: ring::error::Unspecified) -> Self {
        Self
    }
}

/// The key and nonce both sides derive from the agreed secret.
fn derive(shared: &[u8], once: &[u8], recipient: &[u8]) -> Result<([u8; 32], [u8; 12]), SealError> {
    let info = [b"yagra-support-file v1".as_slice(), once, recipient];
    let mut out = [0_u8; 44];
    Salt::new(HKDF_SHA256, &[])
        .extract(shared)
        .expand(&info, KeyAndNonce)?
        .fill(&mut out)?;
    let (mut key, mut nonce) = ([0_u8; 32], [0_u8; 12]);
    key.copy_from_slice(&out[..32]);
    nonce.copy_from_slice(&out[32..]);
    Ok((key, nonce))
}

/// Seal `file` for the holder of `recipient`'s private half.
fn seal_for(file: &[u8], recipient: &[u8], key_id: u8) -> Result<Vec<u8>, SealError> {
    let rng = SystemRandom::new();
    let once = EphemeralPrivateKey::generate(&ECDH_P256, &rng)?;
    let once_public = once.compute_public_key()?;
    let (key, nonce) = agree_ephemeral(
        once,
        &UnparsedPublicKey::new(&ECDH_P256, recipient),
        |shared| derive(shared, once_public.as_ref(), recipient),
    )??;
    let mut out = Vec::with_capacity(file.len() + SEAL_BYTES);
    out.extend_from_slice(MAGIC);
    out.push(key_id);
    out.extend_from_slice(once_public.as_ref());
    out.extend_from_slice(file);
    let (header, body) = out.split_at_mut(HEADER);
    let tag = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key)?).seal_in_place_separate_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(&*header),
        body,
    )?;
    out.extend_from_slice(tag.as_ref());
    Ok(out)
}

/// Seal a support file for the developers.
///
/// # Errors
/// [`SealError`] when the system gives no random bytes.
pub fn seal(file: &[u8]) -> Result<Vec<u8>, SealError> {
    let recipient = BASE64.decode(RECIPIENT.as_bytes()).map_err(|_| SealError)?;
    seal_for(file, &recipient, KEY_ID)
}

/// What proves a request is this deployment's: 32 random bytes. Whoever has it reads the replies.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// # Errors
    /// [`SealError`] when the system gives no random bytes.
    pub fn new() -> Result<Self, SealError> {
        let mut raw = [0_u8; 32];
        SystemRandom::new().fill(&mut raw)?;
        Ok(Self(BASE64URL_NOPAD.encode(&raw)))
    }

    /// The text to seal and store.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(…)")
    }
}

/// One line about a request, as a name and a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportFact {
    pub name: String,
    pub value: String,
}

impl SupportFact {
    #[must_use]
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            value: value.into(),
        }
    }
}

/// A request in words. When the sender makes it public, exactly this is what is published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportText {
    pub title: String,
    pub body: String,
    pub facts: Vec<SupportFact>,
}

/// What a file is about: written when it is made, so what is shown and what is sent are one thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outline {
    pub text: SupportText,
    /// What only the developers are told.
    pub private_facts: Vec<SupportFact>,
    /// Device requests with the same key are one ticket.
    pub group_key: Option<String>,
    /// The language the WebUI is shown in, to answer in.
    pub language: Option<String>,
}

/// The file, as a request announces it.
#[derive(Debug, Serialize)]
pub struct FileNote<'a> {
    pub name: &'a str,
    pub size: usize,
}

/// A request as the intake takes it.
#[derive(Debug, Serialize)]
pub struct Envelope<'a> {
    v: u8,
    id: Uuid,
    product: &'static str,
    product_version: &'static str,
    kind: &'static str,
    title: &'a str,
    body: &'a str,
    facts: Vec<&'a SupportFact>,
    group_key: Option<&'a str>,
    public: Option<&'a SupportText>,
    contact: Option<&'a str>,
    language: Option<&'a str>,
    lab: bool,
    file: FileNote<'a>,
}

/// What the sender chose beside the file.
#[derive(Debug, Clone, Default)]
pub struct Choices {
    /// May the text be published, once a developer lets it through?
    pub public: bool,
    /// Where to write to, for somebody who does not come back to the screen.
    pub contact: Option<String>,
}

impl<'a> Envelope<'a> {
    #[must_use]
    pub fn new(
        id: Uuid,
        kind: SupportFileKind,
        outline: &'a Outline,
        choices: &'a Choices,
        lab: bool,
        file: FileNote<'a>,
    ) -> Self {
        let text = &outline.text;
        Self {
            v: 1,
            id,
            product: "yagra",
            product_version: env!("CARGO_PKG_VERSION"),
            // The contract's word for it.
            kind: match kind {
                SupportFileKind::Problem => "bug",
                SupportFileKind::Device => "device",
            },
            title: &text.title,
            body: &text.body,
            facts: text.facts.iter().chain(&outline.private_facts).collect(),
            group_key: outline.group_key.as_deref(),
            public: choices.public.then_some(text),
            contact: choices.contact.as_deref(),
            language: outline.language.as_deref(),
            lab,
            file,
        }
    }
}

/// Why a file did not arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportSendFailure {
    /// The intake could not be reached, or something else answered in its place.
    Unreachable,
    /// It takes no more today.
    DailyLimit,
    /// It has no room for files at the moment.
    Full,
    /// The file is over the fifty megabytes it takes.
    TooLarge,
    /// It did not take the request. Core's log says why.
    Refused,
    /// Core could not send it. Its log says why.
    Internal,
}

#[derive(Deserialize)]
struct Taken {
    file: String,
}
#[derive(Deserialize)]
struct Problem {
    error: ProblemCode,
}
#[derive(Deserialize)]
struct ProblemCode {
    code: String,
}

/// The intake, as core talks to it.
#[derive(Clone)]
pub struct Intake {
    base: String,
    ask: reqwest::Client,
    file: reqwest::Client,
}

impl Default for Intake {
    fn default() -> Self {
        Self::at(INTAKE)
    }
}

impl Intake {
    /// An intake at another address, for a test.
    #[must_use]
    pub fn at(base: &str) -> Self {
        Self {
            base: base.to_owned(),
            ask: client(ASK_TIMEOUT, Redirects::None),
            file: client(FILE_TIMEOUT, Redirects::None),
        }
    }

    /// Hand the request in. Whether the file is still wanted. Asking again with the same id and
    /// token is one request.
    ///
    /// # Errors
    /// Why it was not taken.
    pub async fn hand_in(
        &self,
        envelope: &Envelope<'_>,
        token: &Token,
    ) -> Result<bool, SupportSendFailure> {
        let sent = self
            .ask
            .post(format!("{}/v1/requests", self.base))
            .bearer_auth(token.expose())
            .json(envelope)
            .send()
            .await;
        Ok(answered::<Taken>(sent).await?.file == "wanted")
    }

    /// Send the sealed file of a request that was handed in.
    ///
    /// # Errors
    /// Why it did not arrive.
    pub async fn hand_in_file(
        &self,
        id: Uuid,
        token: &Token,
        sealed: Vec<u8>,
    ) -> Result<(), SupportSendFailure> {
        let sent = self
            .file
            .put(format!("{}/v1/requests/{id}/file", self.base))
            .bearer_auth(token.expose())
            .body(sealed)
            .send()
            .await;
        answered::<Taken>(sent).await.map(drop)
    }
}

/// The intake's answer, or why there is none. The log gets the status and the code, never what was
/// sent or the address with a token in it.
async fn answered<T: serde::de::DeserializeOwned>(
    sent: reqwest::Result<reqwest::Response>,
) -> Result<T, SupportSendFailure> {
    let unreachable = |e: reqwest::Error| {
        tracing::warn!(error = %e.without_url(), "support request: the intake did not answer");
        SupportSendFailure::Unreachable
    };
    let resp = sent.map_err(unreachable)?;
    let status = resp.status();
    if status.is_success() {
        return resp.json().await.map_err(unreachable);
    }
    // A proxy or a sign-in page in between answers too, but not in the intake's words.
    let Ok(Problem { error }) = resp.json::<Problem>().await else {
        tracing::warn!(%status, "support request: something else answered for the intake");
        return Err(SupportSendFailure::Unreachable);
    };
    tracing::warn!(%status, code = %error.code, "support request: not taken");
    Err(match error.code.as_str() {
        "daily_limit" => SupportSendFailure::DailyLimit,
        "full" => SupportSendFailure::Full,
        "file_too_large" => SupportSendFailure::TooLarge,
        "internal" => SupportSendFailure::Unreachable,
        _ => SupportSendFailure::Refused,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_base::httpfake::serve;

    /// The other side of [`seal_for`], as the developers' tool does it.
    fn open(sealed: &[u8], key: EphemeralPrivateKey, recipient: &[u8]) -> Option<Vec<u8>> {
        let (header, body) = sealed.split_at(HEADER);
        let once = &header[MAGIC.len() + 1..];
        let (key, nonce) =
            agree_ephemeral(key, &UnparsedPublicKey::new(&ECDH_P256, once), |shared| {
                derive(shared, once, recipient)
            })
            .ok()?
            .ok()?;
        let mut body = body.to_vec();
        let plain = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).ok()?)
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(header),
                &mut body,
            )
            .ok()?;
        Some(plain.to_vec())
    }

    fn recipient() -> (EphemeralPrivateKey, Vec<u8>) {
        let key = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public = key.compute_public_key().unwrap().as_ref().to_vec();
        (key, public)
    }

    #[test]
    fn a_sealed_file_opens_with_its_key_and_is_the_file() {
        let (key, public) = recipient();
        let sealed = seal_for(b"the file", &public, 7).unwrap();
        assert_eq!(&sealed[..6], b"YSUP\x01\x07");
        assert_eq!(sealed.len(), 8 + SEAL_BYTES);
        assert!(!sealed.windows(8).any(|w| w == b"the file"));
        assert_eq!(open(&sealed, key, &public).unwrap(), b"the file");
    }

    #[test]
    fn a_changed_header_or_body_does_not_open() {
        for at in [5, HEADER + 1] {
            let (key, public) = recipient();
            let mut sealed = seal_for(b"the file", &public, 1).unwrap();
            sealed[at] ^= 1;
            assert_eq!(open(&sealed, key, &public), None, "byte {at}");
        }
    }

    /// The shipped key is a point the curve accepts, so sealing for it works at all.
    #[test]
    fn the_shipped_key_can_be_sealed_for() {
        assert_eq!(seal(b"x").unwrap().len(), 1 + SEAL_BYTES);
    }

    fn outline() -> Outline {
        Outline {
            text: SupportText {
                title: "t".into(),
                body: "b".into(),
                facts: vec![SupportFact::new("Model", "EX-2400")],
            },
            private_facts: vec![SupportFact::new("Browser", "Firefox")],
            group_key: None,
            language: Some("en".into()),
        }
    }

    #[test]
    fn only_a_request_made_public_carries_a_public_text_and_it_holds_nothing_private() {
        let outline = outline();
        let as_json = |choices: &Choices| {
            let file = FileNote { name: "f", size: 9 };
            let e = Envelope::new(
                Uuid::nil(),
                SupportFileKind::Problem,
                &outline,
                choices,
                false,
                file,
            );
            serde_json::to_value(e).unwrap()
        };
        let private = as_json(&Choices::default());
        assert!(private["public"].is_null());
        assert_eq!(private["facts"].as_array().unwrap().len(), 2);
        let public = as_json(&Choices {
            public: true,
            contact: Some("user@example.com".into()),
        });
        assert_eq!(public["contact"], "user@example.com");
        let shown = public["public"].to_string();
        assert!(shown.contains("EX-2400"));
        assert!(!shown.contains("Firefox") && !shown.contains("example.com"));
    }

    async fn asked(status: u16, body: &str) -> Result<bool, SupportSendFailure> {
        let (addr, _) = serve(vec![(status, body.to_owned())]).await;
        let (outline, choices) = (outline(), Choices::default());
        let file = FileNote { name: "f", size: 9 };
        let e = Envelope::new(
            Uuid::nil(),
            SupportFileKind::Problem,
            &outline,
            &choices,
            false,
            file,
        );
        Intake::at(&format!("http://{addr}"))
            .hand_in(&e, &Token::new().unwrap())
            .await
    }

    #[tokio::test]
    async fn each_answer_is_told_apart() {
        use SupportSendFailure as F;
        let problem = |code: &str| format!(r#"{{"error":{{"code":"{code}","message":"m"}}}}"#);
        assert_eq!(
            asked(201, r#"{"receipt":"A","file":"wanted"}"#).await,
            Ok(true)
        );
        assert_eq!(
            asked(200, r#"{"receipt":"A","file":"done"}"#).await,
            Ok(false)
        );
        for (status, code, want) in [
            (429, "daily_limit", F::DailyLimit),
            (507, "full", F::Full),
            (413, "file_too_large", F::TooLarge),
            (500, "internal", F::Unreachable),
            (400, "invalid_request", F::Refused),
        ] {
            assert_eq!(asked(status, &problem(code)).await, Err(want), "{code}");
        }
        // A sign-in page of a network in between, with either kind of status.
        assert_eq!(asked(200, "<html>").await, Err(F::Unreachable));
        assert_eq!(asked(403, "<html>").await, Err(F::Unreachable));
    }

    #[tokio::test]
    async fn the_token_goes_in_its_header_and_the_file_as_it_is() {
        let (addr, seen) = serve(vec![(200, r#"{"receipt":"A","file":"done"}"#.into())]).await;
        let token = Token::new().unwrap();
        assert_eq!(token.expose().len(), 43);
        assert!(!format!("{token:?}").contains(token.expose()));
        Intake::at(&format!("http://{addr}"))
            .hand_in_file(Uuid::nil(), &token, b"sealed".to_vec())
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].method, "PUT");
        assert_eq!(seen[0].path, format!("/v1/requests/{}/file", Uuid::nil()));
        assert!(seen[0].head.contains(&format!("Bearer {}", token.expose())));
        assert!(seen[0].head.to_lowercase().contains("content-length: 6"));
        assert_eq!(seen[0].body, "sealed");
    }
}
