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
use chrono::{DateTime, Utc};
use data_encoding::{BASE64, BASE64URL_NOPAD};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;
use yagra_base::http::{client, read_json, Redirects, Unread};
use yagra_common::secret_scan::{contains_private_key_block, SecretScan};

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
///
/// Also what acts for a person on GitHub: like this one it is never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// # Errors
    /// [`SealError`] when the system gives no random bytes.
    pub fn new() -> Result<Self, SealError> {
        let mut raw = [0_u8; 32];
        SystemRandom::new().fill(&mut raw)?;
        Ok(Self(BASE64URL_NOPAD.encode(&raw)))
    }

    /// A token that was stored.
    #[must_use]
    pub fn stored(text: String) -> Self {
        Self(text)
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

/// A request in words.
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

/// Written in place of a line that held a secret.
const TAKEN_OUT: &str = "[a line that held a password or a key was taken out]";

/// What stands for words that could not be checked at all.
const UNCHECKED: &str = "[left out: a credential stored in Yagra could not be read, so this text could not be checked for it]";

impl Outline {
    /// The same words without the secrets `scan` knows. They leave as plain text, unlike the file,
    /// and somebody describing a problem may paste a password into it.
    ///
    /// Without a scan that knows every stored credential no word is sent. The sealed file still
    /// carries them, so a deployment whose credentials are unreadable can still report just that.
    #[must_use]
    pub fn without_secrets(mut self, scan: Option<&SecretScan>) -> Self {
        let Some(scan) = scan else {
            let facts = self.text.facts.iter_mut().chain(&mut self.private_facts);
            for s in [&mut self.text.title, &mut self.text.body]
                .into_iter()
                .chain(facts.map(|f| &mut f.value))
            {
                *s = UNCHECKED.to_owned();
            }
            self.group_key = None;
            self.language = None;
            return self;
        };
        // The title is the body's first line cut short, and half a password is not recognised.
        let title = self.text.title.as_str();
        let mut lines = self.text.body.lines();
        if lines.any(|l| l.trim().starts_with(title) && scan.check(l.as_bytes()).is_some()) {
            self.text.title = TAKEN_OUT.to_owned();
        }
        let facts = self.text.facts.iter_mut().chain(&mut self.private_facts);
        for s in [&mut self.text.title, &mut self.text.body]
            .into_iter()
            .chain(facts.map(|f| &mut f.value))
        {
            take_out(s, scan);
        }
        let clean = |s: &String| scan.check(s.as_bytes()).is_none();
        self.group_key = self.group_key.filter(clean);
        self.language = self.language.filter(clean);
        self
    }
}

fn take_out(s: &mut String, scan: &SecretScan) {
    let holds = |s: &str| scan.check(s.as_bytes()).is_some();
    if !holds(s) {
        return;
    }
    let lines: Vec<&str> = s
        .lines()
        .map(|l| if holds(l) { TAKEN_OUT } else { l })
        .collect();
    let left = lines.join("\n");
    // A private key is many lines and only two of them say so; another secret may span two.
    *s = if contains_private_key_block(s) || holds(&left) {
        TAKEN_OUT.to_owned()
    } else {
        left
    };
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
    /// What may be published, once a developer lets it through. The words are its sender's own
    /// and may differ from what the developers are told. `None` keeps the request private.
    pub public: Option<SupportText>,
    /// Its sender publishes it themselves, so the developers are not asked to.
    pub by_sender: bool,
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
            public: choices.public.as_ref().filter(|_| !choices.by_sender),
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

/// What was said about a request, where it stands, and whether everyone can read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportConversation {
    /// Absent when the developers' server did not say.
    pub state: Option<SupportTicketState>,
    pub public: SupportPublic,
    /// Where everyone reads it. Present when `public` is `published`.
    pub public_url: Option<String>,
    /// Oldest first.
    pub messages: Vec<SupportMessage>,
}

/// Where a request stands with the developers, as of the last few minutes. Requests for the same
/// device stand together, so a closed one can open again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportTicketState {
    Open,
    Closed,
}

/// Whether everyone can read a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportPublic {
    /// Its sender did not ask for it.
    No,
    /// The developers have not let it through yet.
    Waiting,
    Published,
}

/// One message about a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SupportMessage {
    pub id: i64,
    pub sender: SupportMessageSender,
    pub text: String,
    pub at: DateTime<Utc>,
}

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportMessageSender {
    Developer,
    /// Somebody at this deployment.
    User,
}

/// Why the replies could not be asked for, or a message did not arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskFailure {
    /// The intake could not be reached, or something else answered in its place.
    Unreachable,
    /// It no longer has the request.
    Gone,
    /// It takes no more messages about this request.
    MessageLimit,
    Refused,
    /// The token of the request could not be read here.
    Internal,
}

/// The conversation as the intake writes it. A word this build does not know came from a newer one.
#[derive(Deserialize)]
struct Thread {
    state: Option<String>,
    public: String,
    public_url: Option<String>,
    messages: Vec<Said>,
}
#[derive(Deserialize)]
struct Said {
    id: i64,
    sender: String,
    text: String,
    created_at: i64,
}

impl From<Thread> for SupportConversation {
    fn from(t: Thread) -> Self {
        // It becomes a link on a page, so it is one to where the issues are or it is nothing.
        let public_url = t
            .public_url
            .filter(|u| u.starts_with("https://github.com/"));
        let message = |m: Said| {
            Some(SupportMessage {
                id: m.id,
                sender: match m.sender.as_str() {
                    "developer" => SupportMessageSender::Developer,
                    "user" => SupportMessageSender::User,
                    _ => return None,
                },
                text: m.text,
                at: DateTime::from_timestamp(m.created_at, 0)?,
            })
        };
        Self {
            state: match t.state.as_deref() {
                Some("open") => Some(SupportTicketState::Open),
                Some("closed") => Some(SupportTicketState::Closed),
                _ => None,
            },
            public: match t.public.as_str() {
                "published" => SupportPublic::Published,
                "waiting" => SupportPublic::Waiting,
                _ => SupportPublic::No,
            },
            public_url,
            messages: t.messages.into_iter().filter_map(message).collect(),
        }
    }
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
        answered::<Taken>(sent).await?;
        Ok(())
    }

    /// What was said about a request that was handed in.
    ///
    /// # Errors
    /// Why it is not known.
    pub async fn thread(&self, id: Uuid, token: &Token) -> Result<SupportConversation, AskFailure> {
        let ask = self.ask.get(format!("{}/v1/requests/{id}", self.base));
        let sent = ask.bearer_auth(token.expose()).send().await;
        Ok(answered::<Thread>(sent).await?.into())
    }

    /// Add to what was said.
    ///
    /// # Errors
    /// Why it did not arrive.
    pub async fn say(
        &self,
        id: Uuid,
        token: &Token,
        text: &str,
    ) -> Result<SupportConversation, AskFailure> {
        let sent = self
            .ask
            .post(format!("{}/v1/requests/{id}/messages", self.base))
            .bearer_auth(token.expose())
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await;
        Ok(answered::<Thread>(sent).await?.into())
    }
}

/// Why there is no answer.
enum NoAnswer {
    /// The intake could not be reached, or something else answered in its place.
    Nobody,
    /// It said no, with this code.
    No(String),
}

impl From<NoAnswer> for SupportSendFailure {
    fn from(why: NoAnswer) -> Self {
        let NoAnswer::No(code) = why else {
            return Self::Unreachable;
        };
        match code.as_str() {
            "daily_limit" => Self::DailyLimit,
            "full" => Self::Full,
            "file_too_large" => Self::TooLarge,
            "internal" => Self::Unreachable,
            _ => Self::Refused,
        }
    }
}

impl From<NoAnswer> for AskFailure {
    fn from(why: NoAnswer) -> Self {
        let NoAnswer::No(code) = why else {
            return Self::Unreachable;
        };
        match code.as_str() {
            "not_found" => Self::Gone,
            "message_limit" => Self::MessageLimit,
            "internal" => Self::Unreachable,
            _ => Self::Refused,
        }
    }
}

/// The intake's answer, or why there is none. The log gets the status and the code, never what was
/// sent or the address with a token in it.
async fn answered<T: serde::de::DeserializeOwned>(
    sent: reqwest::Result<reqwest::Response>,
) -> Result<T, NoAnswer> {
    let nobody = |e: reqwest::Error| {
        tracing::warn!(error = %e.without_url(), "support request: the intake did not answer");
        NoAnswer::Nobody
    };
    let resp = sent.map_err(nobody)?;
    let status = resp.status();
    if status.is_success() {
        return read_json(resp).await.map_err(|e| match e {
            Unread::Lost(e) => nobody(e),
            Unread::Odd => {
                tracing::warn!("support request: the intake's answer could not be read");
                NoAnswer::Nobody
            }
        });
    }
    // A proxy or a sign-in page in between answers too, but not in the intake's words.
    let Ok(Problem { error }) = read_json::<Problem>(resp).await else {
        tracing::warn!(%status, "support request: something else answered for the intake");
        return Err(NoAnswer::Nobody);
    };
    tracing::warn!(%status, code = %error.code, "support request: not taken");
    Err(NoAnswer::No(error.code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_base::httpfake::serve;

    fn typed(title: &str, body: &str, fact: &str) -> Outline {
        Outline {
            text: SupportText {
                title: title.into(),
                body: body.into(),
                facts: vec![SupportFact::new("Model", fact)],
            },
            private_facts: vec![SupportFact::new("Browser", fact)],
            group_key: Some(fact.into()),
            language: Some("en".into()),
        }
    }

    #[test]
    fn a_secret_somebody_typed_does_not_leave_as_plain_text() {
        let scan = SecretScan::new().with_literals("x", ["swordfish9".to_owned()]);
        let clean = |o: Outline| o.without_secrets(Some(&scan));

        let fine = typed("it broke", "it broke\n\nyesterday", "C9300");
        assert_eq!(
            clean(fine.clone()),
            fine,
            "ordinary words are left as they are"
        );

        let body = "it broke\nsnmp uses swordfish9 here\nsince noon";
        let o = clean(typed("it broke", body, "a swordfish9"));
        assert_eq!(o.text.title, "it broke");
        assert_eq!(o.text.body, format!("it broke\n{TAKEN_OUT}\nsince noon"));
        assert_eq!(o.text.facts[0].value, TAKEN_OUT);
        assert_eq!(o.private_facts[0].value, TAKEN_OUT);
        assert_eq!((o.group_key, o.language.as_deref()), (None, Some("en")));

        // The title was cut in the middle of the password.
        let o = clean(typed("use swordf", "use swordfish9", ""));
        assert_eq!((&*o.text.title, &*o.text.body), (TAKEN_OUT, TAKEN_OUT));

        // Its middle lines look like nothing.
        let key = "help\n-----BEGIN PRIVATE KEY-----\nMIIEabc\n-----END PRIVATE KEY-----";
        assert_eq!(clean(typed("help", key, "")).text.body, TAKEN_OUT);

        // With the stored credentials unreadable, nothing can be told apart.
        let o = typed("it broke", "it broke", "C9300").without_secrets(None);
        assert_eq!((&*o.text.title, &*o.text.body), (UNCHECKED, UNCHECKED));
        assert_eq!(o.text.facts[0].value, UNCHECKED);
        assert_eq!(o.private_facts[0].value, UNCHECKED);
        assert_eq!((o.group_key, o.language), (None, None));
    }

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
            by_sender: false,
            public: Some(SupportText {
                title: "in other words".into(),
                ..outline.text.clone()
            }),
            contact: Some("user@example.com".into()),
        });
        assert_eq!(public["contact"], "user@example.com");
        assert_eq!(
            public["title"], "t",
            "the developers are told what was entered"
        );
        assert_eq!(public["public"]["title"], "in other words");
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
    async fn a_conversation_is_read_and_what_is_not_known_is_left_out() {
        let body = r#"{"receipt":"A","created_at":1,"file":"stored","public":"published",
            "public_url":"javascript:alert(1)","messages":[
            {"id":1,"sender":"developer","text":"try this","created_at":1767052900},
            {"id":2,"sender":"robot","text":"x","created_at":1767052901},
            {"id":3,"sender":"user","text":"it works","created_at":1767052902}]}"#;
        let (addr, seen) = serve(vec![(200, body.into()), (200, body.into())]).await;
        let (intake, token) = (Intake::at(&format!("http://{addr}")), Token::new().unwrap());
        let c = intake.thread(Uuid::nil(), &token).await.unwrap();
        assert_eq!((c.public, c.public_url), (SupportPublic::Published, None));
        let who: Vec<_> = c.messages.iter().map(|m| (m.id, m.sender)).collect();
        assert_eq!(
            who,
            [
                (1, SupportMessageSender::Developer),
                (3, SupportMessageSender::User)
            ]
        );
        intake.say(Uuid::nil(), &token, "it works").await.unwrap();
        let seen = seen.lock().unwrap();
        let path = format!("/v1/requests/{}", Uuid::nil());
        assert_eq!((&*seen[0].method, &*seen[0].path), ("GET", &*path));
        assert_eq!(seen[1].path, format!("{path}/messages"));
        assert_eq!(seen[1].body, r#"{"text":"it works"}"#);
        for s in seen.iter() {
            assert!(s.head.contains(&format!("Bearer {}", token.expose())));
        }
    }

    #[test]
    fn a_state_that_is_missing_or_not_known_is_none() {
        let state = |json: &str| {
            let t = format!(r#"{{{json}"public":"no","public_url":null,"messages":[]}}"#);
            SupportConversation::from(serde_json::from_str::<Thread>(&t).unwrap()).state
        };
        assert_eq!(state(r#""state":"open","#), Some(SupportTicketState::Open));
        assert_eq!(
            state(r#""state":"closed","#),
            Some(SupportTicketState::Closed)
        );
        assert_eq!(state(r#""state":"planned","#), None);
        assert_eq!(state(""), None);
    }

    #[tokio::test]
    async fn each_reason_there_is_no_conversation_is_told_apart() {
        use AskFailure as F;
        for (status, body, want) in [
            (404, r#"{"error":{"code":"not_found"}}"#, F::Gone),
            (
                429,
                r#"{"error":{"code":"message_limit"}}"#,
                F::MessageLimit,
            ),
            (400, r#"{"error":{"code":"invalid_request"}}"#, F::Refused),
            (500, r#"{"error":{"code":"internal"}}"#, F::Unreachable),
            (404, "<html>", F::Unreachable),
        ] {
            let (addr, _) = serve(vec![(status, body.into())]).await;
            let intake = Intake::at(&format!("http://{addr}"));
            let got = intake.thread(Uuid::nil(), &Token::new().unwrap()).await;
            assert_eq!(got, Err(want), "{status} {body}");
        }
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
