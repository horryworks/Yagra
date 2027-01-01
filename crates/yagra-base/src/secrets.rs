// SPDX-License-Identifier: AGPL-3.0-only
//! Credential store: encrypted monitoring credentials at rest (ADR-018, Workstream D).
//!
//! Secrets are sealed with [`yagra_secrets`] envelope encryption (per-secret DEK under a
//! KEK) and only ciphertext + wrapped DEK are persisted. The KEK is loaded once from a mounted
//! file (`YAGRA_KEK_FILE`) and shared by every envelope store; with **no file configured** we fall
//! back to an ephemeral dev key (logged loudly — secrets won't survive a restart, which is correct
//! for local dev only), but a file that is configured and unreadable **stops startup** rather than
//! booting on a key that cannot open anything already stored. The API never returns a secret value;
//! `secret()` exists for core-side credential resolution (used when SNMP polling lands).

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;
use yagra_common::HttpAuth;
use yagra_secrets::{key_provider_from_file, EnvelopeCipher, StaticKeyProvider};

use crate::sealed_row::{sealed_from_row, BindSealed};

/// The shared KEK handle every envelope-encrypted store is built with.
pub type Kek = Arc<StaticKeyProvider>;

/// Credential metadata returned by the API — never includes the secret value.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct CredentialSummary {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    /// How many **nodes** reference this credential. Counted at list time from
    /// `nodes.credential_id`. Deleting the credential clears those bindings (`ON DELETE SET NULL`).
    ///
    /// ⚠️ Nodes only, and the name predates the two fields below: `0` here used to read as
    /// "unused" for a Meraki key that three organizations were being polled with.
    pub used_by: i64,
    /// How many Meraki organizations are polled with it (ADR-164 Inc.6).
    ///
    /// 🚨 Not a binding that can be cleared: `meraki_orgs.credential_id` is `NOT NULL … ON DELETE
    /// RESTRICT`, so while this is above zero the delete is refused with `409 credential_in_use`.
    pub used_by_meraki_orgs: i64,
    /// How many NetBox servers are read with it. Refuses the delete exactly as the field above
    /// does (`netbox_servers.credential_id`, the same constraint).
    pub used_by_netbox_servers: i64,
    /// How many Yagra Census servers are read with it (ADR-286). Refuses the delete the same way
    /// (`census_servers.credential_id`, the same constraint).
    pub used_by_census_servers: i64,
    /// How many cloud-managed organizations are read with it (ADR-299). Refuses the delete the same
    /// way (`cloud_orgs.credential_id`, the same constraint).
    pub used_by_cloud_orgs: i64,
    /// How many nodes switched on for config backup try this login (ADR-205 Inc.6): those naming
    /// it in their own order, and, for a CLI login, those with no order of their own, which try
    /// every CLI login. A node switched off tries nothing and is not counted.
    ///
    /// Like `used_by`, not a refusal: a deleted login is dropped from an order when it is read.
    pub used_by_config_backups: i64,
    /// Whether an authentication server (TACACS+ or RADIUS) checks the login, so that every device
    /// shares the account and its failed logins are counted across all of them; `false` when each
    /// device checks it itself. `null` for every kind but `cli_login`.
    pub server_auth: Option<bool>,
}

/// What [`CredentialStore::delete`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialDelete {
    Deleted,
    NotFound,
    /// An integration still holds it: a Meraki or other cloud organization, a NetBox or a Census
    /// server. Those references are `ON DELETE RESTRICT` — an integration with no key is not a state
    /// any of those tables can express — so PostgreSQL refused, and nothing was removed.
    InUse,
}

/// Credential kind for SNMP v3 USM parameters (the secret is a [`SnmpV3Secret`] JSON doc).
/// Any other kind's secret is treated as an opaque string (e.g. `snmp_v2c` community).
pub const KIND_SNMP_V3: &str = "snmp_v3";

/// The sealed JSON shape of an `snmp_v3` credential. Field tokens mirror the bus check
/// (`SnmpV3Check`): `security_level` ∈ noauth|auth|authpriv; protocols are lowercase
/// tokens (`sha256`, `aes128`, …). Validated at the API edge on create and parsed again
/// at schedule time — never logged.
///
/// # Why this is still its own struct after ADR-084
///
/// ADR-084 folded eleven copies of these six fields into [`yagra_common::SnmpV3Auth`], and this is
/// the **one copy deliberately left standing**. The others were all in-flight shapes — a job on
/// the bus, parameters handed to a walker — where the only contract is "core wrote it, a poller
/// reads it back". This one is a **storage** shape: it is what a credential decrypts to, so its
/// deserializer is the last thing between an encrypted blob written by some earlier version and a
/// scheduler that will poll with the result. Folding it would put the at-rest format and the
/// on-the-wire format on one type, and a change made for one reason would then land on the other.
/// The failure mode is not symmetric either: get the wire wrong and one rollout stumbles; get this
/// wrong and **every v3 credential stops parsing, so every v3 node silently stops being polled**.
///
/// It also carries validation the wire shape must not have — [`Self::parse`] refuses a document
/// whose `security_level` does not match the keys present. A bus check has to accept whatever an
/// N-1 core sent; a stored credential does not.
///
/// So the copy stays, and [`Self::auth`] is the single crossing point between the two.
#[derive(Clone, Deserialize)]
pub struct SnmpV3Secret {
    pub user: String,
    pub security_level: String,
    #[serde(default)]
    pub auth_protocol: Option<String>,
    #[serde(default)]
    pub auth_key: Option<String>,
    #[serde(default)]
    pub priv_protocol: Option<String>,
    #[serde(default)]
    pub priv_key: Option<String>,
}

yagra_common::redacted_debug!(SnmpV3Secret {
    hide: [auth_key, priv_key],
    show: [user, security_level, auth_protocol, priv_protocol],
});

impl SnmpV3Secret {
    /// The USM credentials this document carries, in the shape the bus and the transport speak.
    ///
    /// The **only** place the stored form crosses into the wire form (ADR-084). Before it existed
    /// the same six-line copy sat in each of the eight `build_snmp_v3_*_check` builders, so adding
    /// a USM field meant editing eight call sites that no compiler compared with each other.
    ///
    /// Clones: the caller owns a job it is about to publish, and this type is behind a shared
    /// handle. ⚠️ **The result holds plaintext passphrases — never log it.**
    #[must_use]
    pub fn auth(&self) -> yagra_common::SnmpV3Auth {
        // Destructured, not field-accessed: a seventh field on either side has to be routed here
        // by hand rather than silently dropped on the way to the poller — which would present as
        // "v3 polling authenticates with the wrong parameters", with every test green.
        let Self {
            user,
            security_level,
            auth_protocol,
            auth_key,
            priv_protocol,
            priv_key,
        } = self;
        yagra_common::SnmpV3Auth {
            user: user.clone(),
            security_level: security_level.clone(),
            auth_protocol: auth_protocol.clone(),
            auth_key: auth_key.clone(),
            priv_protocol: priv_protocol.clone(),
            priv_key: priv_key.clone(),
        }
    }

    /// Parse and structurally validate a v3 secret document. `Err` carries a static
    /// description only — never any field content.
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let secret: Self =
            serde_json::from_slice(bytes).map_err(|_| "not a valid SNMPv3 JSON document")?;
        if secret.user.trim().is_empty() {
            return Err("user must not be empty");
        }
        match secret.security_level.as_str() {
            "noauth" => {}
            "auth" => {
                if secret.auth_key.as_deref().unwrap_or("").is_empty() {
                    return Err("auth level requires an auth passphrase");
                }
            }
            "authpriv" => {
                if secret.auth_key.as_deref().unwrap_or("").is_empty() {
                    return Err("authpriv level requires an auth passphrase");
                }
                if secret.priv_key.as_deref().unwrap_or("").is_empty() {
                    return Err("authpriv level requires a privacy passphrase");
                }
            }
            _ => return Err("security_level must be noauth, auth, or authpriv"),
        }
        Ok(secret)
    }
}

/// Credential kind for a Cisco Meraki Dashboard API key (the secret is a [`MerakiApiSecret`] JSON
/// doc holding **only** the key). The `org_id` binding lives on the `meraki_orgs` row, not in the
/// sealed secret, so one credential can back many orgs (an MSP/admin key spanning orgs). Read-only:
/// the key is inlined into a collect job at dispatch time and never logged.
pub const KIND_MERAKI_API: &str = "meraki_api";

/// Credential kind for a NetBox API token (ADR-100). The secret is a [`NetboxTokenSecret`] JSON doc
/// holding **only** the token; which NetBox it belongs to is the `netbox_servers` row, the same
/// split [`KIND_MERAKI_API`] makes — so one token can back several server rows if an operator wants
/// separate sync cadences against one deployment.
///
/// ⚠️ **The CA certificate is deliberately not in here.** `netbox_servers.ca_cert_pem` is public-key
/// material, and sealing it would mean an operator could not read back what they pasted, for no
/// security gain. What must never be echoed is this token.
pub const KIND_NETBOX_TOKEN: &str = "netbox_token";

/// Credential kind for a Yagra Census API token (ADR-286). Same sealed shape as a NetBox token —
/// `{"token": …}`, read through [`NetboxTokenSecret::parse`] — but its own kind, so a Census token
/// is never offered where a NetBox one is asked for, and the scheme it is sent with (`Bearer`, not
/// NetBox's `Token`) follows from the kind rather than from the row that happens to hold it.
pub const KIND_CENSUS_TOKEN: &str = "census_token";

/// Credential kind for a Juniper Mist API token (ADR-299). Same sealed shape as a NetBox token,
/// read through [`NetboxTokenSecret::parse`]. One kind per cloud service, so a token saved for one
/// can never be opened to be sent to another ([`cloud_token_kind`]).
pub const KIND_MIST_API: &str = "mist_api";

/// The credential kind that holds a cloud service's token.
#[must_use]
pub const fn cloud_token_kind(provider: yagra_common::cloud::CloudProvider) -> &'static str {
    match provider {
        yagra_common::cloud::CloudProvider::Mist => KIND_MIST_API,
    }
}

/// The sealed JSON shape of a `netbox_token` credential: just the token. Validated at the API edge
/// on create and parsed again at sync time; `Err` carries a static description only — never the
/// token bytes.
#[derive(Clone, Deserialize)]
pub struct NetboxTokenSecret {
    pub token: String,
}

impl NetboxTokenSecret {
    /// Parse and structurally validate a NetBox token secret document. `Err` carries a static
    /// description only — never any field content (the token must never be echoed).
    ///
    /// 🚨 **The token comes back trimmed** (ADR-178 decision 6). Every reader goes through here, and
    /// not every writer trims: `api/netbox.rs` does, but a token rotated through the Credentials
    /// REST route was sealed as sent, so a pasted trailing newline reached NetBox as part of the
    /// token and every sync failed with "NetBox refused the API token".
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let secret: Self =
            serde_json::from_slice(bytes).map_err(|_| "not a valid NetBox token JSON document")?;
        let token = secret.token.trim();
        if token.is_empty() {
            return Err("token must not be empty");
        }
        Ok(Self {
            token: token.to_owned(),
        })
    }
}

/// The sealed JSON shape of a `meraki_api` credential: just the API key. Validated at the API edge
/// on create and parsed again at schedule time; `Err` carries a static description only — never the
/// key bytes.
#[derive(Clone, Deserialize)]
pub struct MerakiApiSecret {
    pub api_key: String,
}

impl MerakiApiSecret {
    /// Parse and structurally validate a Meraki API secret document. `Err` carries a static
    /// description only — never any field content (the key must never be echoed).
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let secret: Self =
            serde_json::from_slice(bytes).map_err(|_| "not a valid Meraki API JSON document")?;
        if secret.api_key.trim().is_empty() {
            return Err("api_key must not be empty");
        }
        Ok(secret)
    }
}

/// Credential kind for HTTP auth on a URL monitor (the secret is an [`HttpAuth`] JSON doc).
///
/// One kind with an internal `scheme` discriminator, mirroring how `snmp_v3` carries
/// `security_level` — three separate kinds would triple the kind list, the kind filter and the
/// per-kind form for no gain.
pub const KIND_HTTP_AUTH: &str = "http_auth";

/// Legacy credential kind that predates [`KIND_HTTP_AUTH`].
///
/// It has been creatable in the UI since the credentials page shipped and was consumed by nothing —
/// an operator could store one and it would never be used by anything. Rather than leave the orphan
/// (or migrate rows), a URL monitor accepts it as a bearer token: the stored bytes *are* the token,
/// which is what an operator storing an "API token" meant. New credentials should use
/// [`KIND_HTTP_AUTH`], which can also express Basic and custom headers.
pub const KIND_API_TOKEN: &str = "api_token";

/// Credential kind for signing in to a device's command line over SSH or telnet (ADR-210 stage 2).
/// The secret is a [`CliLoginSecret`] JSON document. Read by the config-backup source alone, which
/// hands it to the bundled oxidized; nothing polls with it.
///
/// ⚠️ **Never an SNMP credential.** `scheduler::dispatch::resolve_snmp_auth` refuses this kind by
/// name, because it otherwise reads any non-v3 secret as a community — which would put a login
/// password on the wire in an SNMP GET.
pub const KIND_CLI_LOGIN: &str = "cli_login";

/// The sealed JSON shape of a `cli_login` credential. `enable` is the privileged-mode password a
/// Cisco-style device asks for after the login; absent when the account lands privileged.
///
/// `username` may be empty: a device whose lines check a password alone (Cisco `login` +
/// `password` on the vty) asks for no user name over telnet and ignores the one SSH must send.
/// It is handed to oxidized as `""`, never left out — a missing key would fall back to the
/// `username` in oxidized's own config.
#[derive(Clone, Deserialize)]
pub struct CliLoginSecret {
    #[serde(default)]
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub enable: Option<String>,
}

impl CliLoginSecret {
    /// Parse and structurally validate a CLI login document. `Err` carries a static description
    /// only — never any field content.
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let mut secret: Self =
            serde_json::from_slice(bytes).map_err(|_| "not a valid CLI login JSON document")?;
        if secret.password.is_empty() {
            return Err("password must not be empty");
        }
        // A blank user name is "none", so the device is never sent a line of spaces.
        if secret.username.trim().is_empty() {
            secret.username.clear();
        }
        // An empty enable is "none", so a form that always sends the field cannot store a blank
        // password the device would then be sent.
        if secret.enable.as_deref().is_some_and(str::is_empty) {
            secret.enable = None;
        }
        Ok(secret)
    }

    /// Refuse a login that would send the device more than one line. oxidized types each field and
    /// presses Enter, so the text after a line feed reaches the device as a command, and Yagra
    /// offers no free-text command to a device anywhere (ADR-222).
    ///
    /// Asked when a login is saved, never by [`Self::parse`]: a login stored before this existed
    /// keeps working and can still be read back.
    pub fn check_single_line(&self) -> Result<(), &'static str> {
        let fields = [
            self.username.as_str(),
            self.password.as_str(),
            self.enable.as_deref().unwrap_or_default(),
        ];
        if fields.iter().any(|f| f.chars().any(char::is_control)) {
            return Err("a field must not contain a line break or another control character");
        }
        Ok(())
    }
}

/// Credential kind for pushing config backups to a Git repository (ADR-210 stage 4 decision 30).
/// The secret is a [`GitRemoteSecret`] JSON document. An integration key: never revealed, never
/// polled with, and read only by `GET /internal/oxidized/push`, which hands it to the bundled
/// oxidized for one push.
pub const KIND_GIT_REMOTE: &str = "git_remote";

/// Whether `kind` is a credential this deployment knows is not SNMP: a device login, an HTTP login
/// or token, an integration key. The SNMP readers (`scheduler::dispatch::resolve_snmp_auth`, the
/// discovery sweep) read any other non-v3 secret as a v2c community and send it in the clear in
/// every GET, so each of these is refused there by name. A kind nobody knows is left as it was.
#[must_use]
pub fn is_never_snmp(kind: &str) -> bool {
    [
        KIND_CLI_LOGIN,
        KIND_GIT_REMOTE,
        KIND_MERAKI_API,
        KIND_NETBOX_TOKEN,
        KIND_CENSUS_TOKEN,
        KIND_MIST_API,
        KIND_HTTP_AUTH,
        KIND_API_TOKEN,
    ]
    .contains(&kind)
}

/// The sealed JSON shape of a `git_remote` credential: an HTTPS token with the user name it is
/// presented as, or the private half of an SSH key Yagra generated (OpenSSH PEM form).
///
/// No `#[serde(other)]` variant, deliberately: one document holds one secret, so a variant a newer
/// core wrote fails only that secret's [`GitRemoteSecret::parse`]. An older core then answers the
/// push script "nothing to push" and logs it — pushes pause until it is upgraded, and nothing is
/// lost, since every version stays in oxidized's own repository.
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "auth", rename_all = "snake_case")]
pub enum GitRemoteSecret {
    HttpsToken { username: String, token: String },
    SshKey { private_key: String },
}

// By hand, so a debug print of one can never carry the token or the key.
impl std::fmt::Debug for GitRemoteSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HttpsToken { username, .. } => f
                .debug_struct("HttpsToken")
                .field("username", username)
                .finish_non_exhaustive(),
            Self::SshKey { .. } => f.debug_struct("SshKey").finish_non_exhaustive(),
        }
    }
}

impl GitRemoteSecret {
    /// Parse and structurally validate a Git destination secret. `Err` carries a static
    /// description only — never any field content.
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let secret: Self = serde_json::from_slice(bytes)
            .map_err(|_| "not a valid Git destination JSON document")?;
        match &secret {
            Self::HttpsToken { username, token } => {
                if username.trim().is_empty() {
                    return Err("username must not be empty");
                }
                if token.trim().is_empty() {
                    return Err("token must not be empty");
                }
            }
            Self::SshKey { private_key } => {
                if !private_key.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
                    return Err("private_key must be an OpenSSH private key");
                }
            }
        }
        Ok(secret)
    }
}

/// Parse a sealed credential into the [`HttpAuth`] a poll job carries.
///
/// `Err` carries a static description only — never any field content, since the message reaches
/// the operator through the API and the log.
pub fn parse_http_auth(kind: &str, bytes: &[u8]) -> Result<HttpAuth, &'static str> {
    if kind == KIND_API_TOKEN {
        let token = std::str::from_utf8(bytes).map_err(|_| "api_token is not valid UTF-8")?;
        if token.trim().is_empty() {
            return Err("api_token must not be empty");
        }
        return Ok(HttpAuth::Bearer {
            token: token.to_owned(),
        });
    }
    if kind != KIND_HTTP_AUTH {
        return Err("credential kind cannot be used for HTTP authentication");
    }
    let auth: HttpAuth =
        serde_json::from_slice(bytes).map_err(|_| "not a valid http_auth JSON document")?;
    match &auth {
        HttpAuth::Basic { username, password } => {
            if username.is_empty() || password.is_empty() {
                return Err("basic auth needs both a username and a password");
            }
        }
        HttpAuth::Bearer { token } => {
            if token.trim().is_empty() {
                return Err("bearer auth needs a token");
            }
        }
        HttpAuth::Header { name, value } => {
            if !is_valid_header_name(name) {
                return Err("header name must be a valid HTTP token and not a reserved header");
            }
            if value.trim().is_empty() {
                return Err("header auth needs a value");
            }
        }
    }
    Ok(auth)
}

/// Whether `name` is a header a URL monitor may set.
///
/// Rejects anything that is not an RFC 7230 token, plus the headers whose meaning the probe owns:
/// setting `Host` retargets the request, `Authorization` collides with the Basic/Bearer schemes,
/// and hop-by-hop headers belong to the connection rather than the request.
#[must_use]
pub fn is_valid_header_name(name: &str) -> bool {
    const RESERVED: [&str; 8] = [
        "host",
        "authorization",
        "connection",
        "content-length",
        "transfer-encoding",
        "upgrade",
        "te",
        "trailer",
    ];
    if name.is_empty() || name.len() > 64 {
        return false;
    }
    if RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Load the key-encryption-key provider from `YAGRA_KEK_FILE`, or fall back to an ephemeral dev key
/// when the variable is unset. Loaded **once** and shared (via `Arc`) by every envelope-encrypted
/// store — credentials, notification channels, forwarding destinations, OIDC, LLM config — so they
/// genuinely all use one KEK.
///
/// **A configured-but-unreadable KEK is a hard error, not a fallback.** Substituting a random key
/// there let core start and serve traffic while every stored credential was silently undecryptable:
/// the deployment looked healthy, and the damage only surfaced the next time something tried to use
/// a credential. Failing to start is loud, immediate, and recoverable. This is the same rule
/// `token::load_session_key` already applies to the session key.
pub fn load_key_provider() -> anyhow::Result<Arc<StaticKeyProvider>> {
    key_provider_from_env(std::env::var("YAGRA_KEK_FILE").ok())
}

/// The decision behind [`load_key_provider`], split from the environment read so it is testable
/// without mutating process-wide state.
pub fn key_provider_from_env(path: Option<String>) -> anyhow::Result<Arc<StaticKeyProvider>> {
    let Some(path) = path.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()) else {
        tracing::warn!(
            "YAGRA_KEK_FILE not set — using EPHEMERAL dev KEK (credentials will not \
             survive a restart; set a mounted KEK file for real use)"
        );
        return Ok(Arc::new(StaticKeyProvider::single(
            rand::random::<[u8; 32]>(),
        )));
    };
    // `SecretError` carries a path and an io reason or a byte length — never key material — so it
    // is safe to surface in the startup error.
    let provider = key_provider_from_file(Path::new(&path))
        .with_context(|| format!("load KEK from {path}"))?;
    tracing::info!(%path, "loaded KEK from mounted file");
    Ok(Arc::new(provider))
}

/// What [`CredentialStore::set_order`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOrder {
    /// The order was replaced.
    Done,
    /// The ids did not name exactly the stored credentials; nothing was written.
    Mismatch,
}

/// PostgreSQL-backed, envelope-encrypted credential store.
pub struct CredentialStore {
    pool: PgPool,
    cipher: EnvelopeCipher<Kek>,
}

impl CredentialStore {
    /// Build the store on the process-wide KEK loaded at startup ([`load_key_provider`]).
    pub fn new(pool: PgPool, kek: Kek) -> Self {
        Self {
            pool,
            cipher: EnvelopeCipher::new(kek),
        }
    }

    /// Seal and store a new credential; returns its id. The plaintext is encrypted before
    /// it touches the database and is never logged. It goes to the end of the try order
    /// (ADR-205 Inc.2) through the column's default (migration 0150), which is why the INSERT does
    /// not name `try_order`: a writer that did would need the column to exist. `server_auth` is left
    /// to its default (migration 0208) for the same reason.
    pub async fn create(&self, name: &str, kind: &str, secret: &[u8]) -> anyhow::Result<Uuid> {
        self.insert(&self.pool, name, kind, secret).await
    }

    /// [`create`](Self::create), saying whether an authentication server checks the login. One
    /// transaction, so a login a server can lock is never stored as one it cannot.
    pub async fn create_with(
        &self,
        name: &str,
        kind: &str,
        secret: &[u8],
        server_auth: bool,
    ) -> anyhow::Result<Uuid> {
        let mut tx = self.pool.begin().await?;
        let id = self.insert(&mut *tx, name, kind, secret).await?;
        sqlx::query("UPDATE credentials SET server_auth = $2 WHERE id = $1")
            .bind(id)
            .bind(server_auth)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn insert(
        &self,
        db: impl sqlx::PgExecutor<'_>,
        name: &str,
        kind: &str,
        secret: &[u8],
    ) -> anyhow::Result<Uuid> {
        let sealed = self
            .cipher
            .seal(secret)
            .map_err(|e| anyhow::anyhow!("seal credential: {e}"))?;
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO credentials \
             (id, name, kind, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(name)
        .bind(kind)
        .bind_sealed(&sealed)
        .execute(db)
        .await?;
        Ok(id)
    }

    /// The CLI logins each device checks by itself, whose failures are not counted across the fleet
    /// (ADR-240 decision 20).
    pub async fn local_cli_logins(&self) -> anyhow::Result<HashSet<Uuid>> {
        let ids: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM credentials WHERE kind = $1 AND NOT server_auth")
                .bind(KIND_CLI_LOGIN)
                .fetch_all(&self.pool)
                .await?;
        Ok(ids.into_iter().collect())
    }

    /// One credential's kind; `None` when there is no such credential.
    pub async fn kind_of(&self, id: Uuid) -> anyhow::Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT kind FROM credentials WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// The ids of every credential of one kind, in the try order [`Self::list`] uses. For a
    /// caller that needs only which logins exist: `list` also counts each credential's users,
    /// which scans `nodes` once per credential.
    pub async fn ids_of_kind(&self, kind: &str) -> anyhow::Result<Vec<Uuid>> {
        let rows = sqlx::query(
            "SELECT id FROM credentials WHERE kind = $1 ORDER BY try_order, created_at, id",
        )
        .bind(kind)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(|r| Ok(r.try_get("id")?)).collect()
    }

    /// Credential metadata (no secret values), in the try order (ADR-205 Inc.2) — the order
    /// Discovery starts from and every credential picker lists.
    pub async fn list(&self) -> anyhow::Result<Vec<CredentialSummary>> {
        // One scalar subquery per referencing table rather than three LEFT JOINs under one GROUP
        // BY: joined together they multiply (3 nodes × 2 organizations counts 6 of each).
        let rows = sqlx::query(
            "SELECT c.id, c.name, c.kind, c.server_auth, \
               (SELECT count(*) FROM nodes n WHERE n.credential_id = c.id) AS used_by, \
               (SELECT count(*) FROM meraki_orgs m WHERE m.credential_id = c.id) \
                 AS used_by_meraki_orgs, \
               (SELECT count(*) FROM netbox_servers s WHERE s.credential_id = c.id) \
                 AS used_by_netbox_servers, \
               (SELECT count(*) FROM census_servers s WHERE s.credential_id = c.id) \
                 AS used_by_census_servers, \
               (SELECT count(*) FROM cloud_orgs o WHERE o.credential_id = c.id) \
                 AS used_by_cloud_orgs, \
               (SELECT count(*) FROM node_config_backup b WHERE b.enabled \
                  AND (c.id = ANY(b.login_order) \
                       OR (b.login_order IS NULL AND c.kind = $1))) \
                 AS used_by_config_backups \
             FROM credentials c ORDER BY c.try_order, c.created_at, c.id",
        )
        .bind(KIND_CLI_LOGIN)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let kind: String = row.try_get("kind")?;
                let server_auth: bool = row.try_get("server_auth")?;
                Ok(CredentialSummary {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    server_auth: (kind == KIND_CLI_LOGIN).then_some(server_auth),
                    kind,
                    used_by: row.try_get("used_by")?,
                    used_by_meraki_orgs: row.try_get("used_by_meraki_orgs")?,
                    used_by_netbox_servers: row.try_get("used_by_netbox_servers")?,
                    used_by_census_servers: row.try_get("used_by_census_servers")?,
                    used_by_cloud_orgs: row.try_get("used_by_cloud_orgs")?,
                    used_by_config_backups: row.try_get("used_by_config_backups")?,
                })
            })
            .collect()
    }

    /// Replace the try order with `ids`, first to last (ADR-205 Inc.2).
    ///
    /// `ids` must name every stored credential exactly once. Anything else — one missing, one
    /// extra, one twice — is [`SetOrder::Mismatch`] and changes nothing: the caller read the list
    /// before someone added or deleted a credential, and an order written over that would put the
    /// new one at an arbitrary place. The comparison and the write are one transaction, under a
    /// lock on every row, so a delete or an edit cannot land between them. A **create** can: the
    /// row lock does not cover a row that does not exist yet. That one is harmless — it is not in
    /// `ids`, so the write leaves it at the sequence number its default gave it (migration 0150),
    /// which is above the 1..n written here, and it lists last.
    pub async fn set_order(&self, ids: &[Uuid]) -> anyhow::Result<SetOrder> {
        let mut tx = self.pool.begin().await?;
        let mut stored: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM credentials FOR UPDATE")
            .fetch_all(&mut *tx)
            .await?;
        let mut asked = ids.to_vec();
        stored.sort_unstable();
        asked.sort_unstable();
        if stored != asked {
            return Ok(SetOrder::Mismatch);
        }
        sqlx::query(
            "UPDATE credentials SET try_order = t.ord \
             FROM unnest($1::uuid[]) WITH ORDINALITY AS t(id, ord) \
             WHERE credentials.id = t.id",
        )
        .bind(ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(SetOrder::Done)
    }

    /// Update a credential. The name is always set; `reseal` carries `(kind, secret)` when the
    /// caller is replacing the secret — it is sealed (encrypted) before it touches the database
    /// and never logged, exactly like [`create`](Self::create). When `reseal` is `None` only the
    /// name changes and the sealed secret/kind are left intact (rename-only). `server_auth` `None`
    /// leaves where the login is checked as it is. Returns whether a row matched.
    pub async fn update(
        &self,
        id: Uuid,
        name: &str,
        reseal: Option<(&str, &[u8])>,
        server_auth: Option<bool>,
    ) -> anyhow::Result<bool> {
        let res =
            match reseal {
                Some((kind, secret)) => {
                    let sealed = self
                        .cipher
                        .seal(secret)
                        .map_err(|e| anyhow::anyhow!("seal credential: {e}"))?;
                    sqlx::query(
                        "UPDATE credentials SET name = $2, kind = $3, key_id = $4, \
                     wrapped_dek = $5, dek_nonce = $6, ciphertext = $7, ct_nonce = $8, \
                     server_auth = COALESCE($9, server_auth) WHERE id = $1",
                    )
                    .bind(id)
                    .bind(name)
                    .bind(kind)
                    .bind_sealed(&sealed)
                    .bind(server_auth)
                    .execute(&self.pool)
                    .await?
                }
                None => sqlx::query(
                    "UPDATE credentials SET name = $2, server_auth = COALESCE($3, server_auth) \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(name)
                .bind(server_auth)
                .execute(&self.pool)
                .await?,
            };
        Ok(res.rows_affected() > 0)
    }

    /// Delete a credential.
    ///
    /// The foreign-key refusal is read here rather than pre-checked with a count: a count and a
    /// delete are two statements, and an organization added between them would turn the answer
    /// back into the 500 this replaced (ADR-164 Inc.6).
    pub async fn delete(&self, id: Uuid) -> anyhow::Result<CredentialDelete> {
        let res = sqlx::query("DELETE FROM credentials WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await;
        match res {
            Ok(done) if done.rows_affected() > 0 => Ok(CredentialDelete::Deleted),
            Ok(_) => Ok(CredentialDelete::NotFound),
            Err(sqlx::Error::Database(db)) if db.is_foreign_key_violation() => {
                Ok(CredentialDelete::InUse)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Decrypt a credential's secret in memory along with its `kind`, so the caller can
    /// pick the protocol path (v2c community vs v3 USM doc). Three HTTP readers hand a plaintext
    /// out, each listed in `.claude/rules/security.md` with its guards (ADR-210): `POST
    /// /api/v1/credentials/{id}/reveal` for a signed-in person holding `RevealCredentials`, device
    /// kinds only and audited on every call; and, for the bundled oxidized alone behind its source
    /// token, `GET /internal/oxidized/nodes` (the CLI logins) and `GET /internal/oxidized/push`
    /// (the Git destination's key). A fourth needs its own ADR.
    pub async fn open(&self, id: Uuid) -> anyhow::Result<Option<(String, Vec<u8>)>> {
        let row = sqlx::query(
            "SELECT kind, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce \
             FROM credentials WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let kind: String = row.try_get("kind")?;
        let sealed = sealed_from_row(&row)?;
        let plaintext = self
            .cipher
            .open(&sealed)
            .map_err(|e| anyhow::anyhow!("open credential: {e}"))?;
        Ok(Some((kind, plaintext)))
    }

    /// The secret part of every stored credential, for the support bundle's scan to look for
    /// (ADR-297 decision 3). `Err` when even one cannot be opened: a scan missing a value it
    /// should look for must not pass for a complete one.
    ///
    /// 🚨 Plaintext, for `yagra_common::secret_scan::SecretScan` and nothing else. Never log it,
    /// return it from a handler, or keep it past the bundle it was read for.
    pub async fn secret_literals(&self) -> anyhow::Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT kind, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce FROM credentials",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::new();
        for row in rows {
            let kind: String = row.try_get("kind")?;
            let plaintext = self
                .cipher
                .open(&sealed_from_row(&row)?)
                .map_err(|e| anyhow::anyhow!("open credential: {e}"))?;
            out.extend(literals_in(&kind, &plaintext));
        }
        Ok(out)
    }

    /// Try to unseal **every** stored credential and report which ones the current KEK cannot open.
    ///
    /// This is the "did the restore actually work" check (ADR-040). Losing the KEK is the one
    /// failure a database restore cannot reveal on its own: rows come back, row counts match, the
    /// API answers 200, and yet nothing can be polled because the ciphertext is unreadable. Nothing
    /// short of attempting a decrypt proves otherwise.
    ///
    /// Plaintext is dropped immediately and never returned, logged, or counted by length — the
    /// answer is a boolean per credential and nothing more (security.md).
    pub async fn decrypt_report(&self) -> anyhow::Result<Vec<(Uuid, String, String, bool)>> {
        let rows = sqlx::query(
            "SELECT id, name, kind, key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce \
             FROM credentials ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id: Uuid = row.try_get("id")?;
            let name: String = row.try_get("name")?;
            let kind: String = row.try_get("kind")?;
            let sealed = sealed_from_row(&row)?;
            out.push((id, name, kind, self.cipher.open(&sealed).is_ok()));
        }
        Ok(out)
    }
}

/// The values in one decrypted credential that must never be written out. A user name, a header name
/// and an SNMPv3 security level are not secrets, and a log has to keep saying them.
///
/// A document that does not parse, and a kind this version does not know, are taken whole: the
/// text is then the only thing known about the secret.
fn literals_in(kind: &str, plaintext: &[u8]) -> Vec<String> {
    let parsed: Option<Vec<String>> = match kind {
        KIND_SNMP_V3 => SnmpV3Secret::parse(plaintext).ok().map(|s| {
            let auth = s.auth();
            auth.secret_literals()
                .into_iter()
                .map(str::to_owned)
                .collect()
        }),
        KIND_CLI_LOGIN => CliLoginSecret::parse(plaintext)
            .ok()
            .map(|s| std::iter::once(s.password).chain(s.enable).collect()),
        KIND_MERAKI_API => MerakiApiSecret::parse(plaintext)
            .ok()
            .map(|s| vec![s.api_key]),
        KIND_NETBOX_TOKEN | KIND_CENSUS_TOKEN | KIND_MIST_API => {
            NetboxTokenSecret::parse(plaintext)
                .ok()
                .map(|s| vec![s.token])
        }
        KIND_HTTP_AUTH | KIND_API_TOKEN => parse_http_auth(kind, plaintext)
            .ok()
            .map(|a| vec![a.secret_literal().to_owned()]),
        KIND_GIT_REMOTE => GitRemoteSecret::parse(plaintext).ok().map(|s| match s {
            GitRemoteSecret::HttpsToken { token, .. } => vec![token],
            GitRemoteSecret::SshKey { private_key } => vec![private_key],
        }),
        _ => None,
    };
    parsed.unwrap_or_else(|| vec![String::from_utf8_lossy(plaintext).trim().to_owned()])
}

/// Every table that stores an envelope-sealed secret, in migration order.
///
/// Written down here rather than derived at runtime because `yagra-core verify-secrets` runs
/// against a *restored* database and has to be able to say "eleven tables, N rows, all of them
/// opened" — a scan that discovered its own subject could report success over a table it never
/// looked at, which is the one answer a relocation must not accept (ADR-121 decision 6). It is
/// pinned to `migrations/` by `sealed_tables_match_the_migrations`, so it cannot fall behind.
///
/// The five sealed columns are spelled identically in all of them (`key_id`, `wrapped_dek`,
/// `dek_nonce`, `ciphertext`, `ct_nonce`); only `credentials.key_id` is `BIGINT`, and two tables
/// (`forward_destinations`, `llm_config`) allow the whole set to be NULL, meaning "no secret".
pub const SEALED_TABLES: [&str; 11] = [
    "credentials",
    "notification_channels",
    "oidc_providers",
    "forward_destinations",
    "llm_config",
    "ldap_config",
    "web_tls_config",
    "bus_tls_config",
    "bus_callout_config",
    "support_requests",
    "support_request_texts",
];

/// How many sealed rows one table holds, and how many of them this KEK opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SealedCount {
    pub total: u64,
    pub decryptable: u64,
}

/// The whole answer `yagra-core verify-secrets` prints: per table and in total.
#[derive(Debug, Clone, Default)]
pub struct SealedReport {
    pub tables: Vec<(&'static str, SealedCount)>,
}

impl SealedReport {
    pub fn total(&self) -> u64 {
        self.tables.iter().map(|(_, c)| c.total).sum()
    }

    pub fn decryptable(&self) -> u64 {
        self.tables.iter().map(|(_, c)| c.decryptable).sum()
    }

    /// One line of JSON on stdout — the shape `yagra-relocate.sh` and
    /// `yagra-restore-verify.sh` both read with `sed`, so keep the two top-level keys first.
    pub fn to_json(&self) -> String {
        let per: Vec<String> = self
            .tables
            .iter()
            .map(|(name, c)| {
                format!(
                    "\"{name}\":{{\"total\":{},\"decryptable\":{}}}",
                    c.total, c.decryptable
                )
            })
            .collect();
        format!(
            "{{\"total\":{},\"decryptable\":{},\"tables\":{{{}}}}}",
            self.total(),
            self.decryptable(),
            per.join(",")
        )
    }
}

/// Count the sealed rows in every table of [`SEALED_TABLES`] and how many of them `kek` opens.
///
/// Reads only — it never migrates and never writes, because its caller is pointed at a database
/// that has just been restored on another host and the question is whether the key travelled with
/// it. A row whose sealed columns are NULL (the two all-or-none tables) is not counted at all: it
/// holds no secret, so it can neither be opened nor be evidence that the key is wrong.
pub async fn count_sealed(pool: &PgPool, kek: Kek) -> anyhow::Result<SealedReport> {
    let cipher = EnvelopeCipher::new(kek);
    let mut report = SealedReport::default();
    for table in SEALED_TABLES {
        // The table name is a compile-time literal from the constant above, never input.
        let sql = format!(
            "SELECT key_id, wrapped_dek, dek_nonce, ciphertext, ct_nonce \
             FROM {table} WHERE wrapped_dek IS NOT NULL"
        );
        let rows = sqlx::query(&sql)
            .fetch_all(pool)
            .await
            .with_context(|| format!("read sealed rows from {table}"))?;
        let mut count = SealedCount::default();
        for row in rows {
            count.total += 1;
            // `credentials.key_id` is BIGINT and the others are INTEGER; `sealed_from_row`
            // reads either, so this loop does not branch on the table name.
            let sealed = sealed_from_row(&row)?;
            if cipher.open(&sealed).is_ok() {
                count.decryptable += 1;
            }
        }
        report.tables.push((table, count));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every non-SNMP kind is refused by the SNMP readers; the two SNMP kinds are not.
    #[test]
    fn no_non_snmp_kind_is_read_as_a_community() {
        for kind in [
            KIND_CLI_LOGIN,
            KIND_GIT_REMOTE,
            KIND_MERAKI_API,
            KIND_NETBOX_TOKEN,
            KIND_CENSUS_TOKEN,
            KIND_MIST_API,
            KIND_HTTP_AUTH,
            KIND_API_TOKEN,
        ] {
            assert!(is_never_snmp(kind), "{kind}");
        }
        assert!(!is_never_snmp(KIND_SNMP_V3));
        assert!(!is_never_snmp("snmp_v2c"));
    }

    /// A password-only login (no user name) is a CLI login; a missing password is not.
    #[test]
    fn a_cli_login_may_have_no_user_name_but_needs_a_password() {
        for doc in [
            &br#"{"username":"","password":"pw"}"#[..],
            br#"{"username":"   ","password":"pw"}"#,
            br#"{"password":"pw"}"#,
        ] {
            let s = CliLoginSecret::parse(doc).expect("password-only login");
            assert_eq!(s.username, "");
            assert_eq!(s.password, "pw");
        }
        let s = CliLoginSecret::parse(br#"{"username":"ops","password":"pw","enable":""}"#)
            .expect("full login");
        assert_eq!(s.username, "ops");
        assert_eq!(s.enable, None);
        assert!(CliLoginSecret::parse(br#"{"username":"ops","password":""}"#).is_err());
        assert!(CliLoginSecret::parse(br#"{"username":""}"#).is_err());
    }

    /// Each field is typed at the device followed by Enter, so none may carry a second line.
    #[test]
    fn a_cli_login_field_with_a_control_character_is_not_a_single_line() {
        let check = |doc: &str| {
            CliLoginSecret::parse(doc.as_bytes())
                .expect("a stored login still parses")
                .check_single_line()
        };
        assert!(check(r#"{"username":"ops","password":"p w\"\\é","enable":"e"}"#).is_ok());
        assert!(check(r#"{"password":"pw"}"#).is_ok());
        for doc in [
            r#"{"username":"ops\nreload","password":"pw"}"#,
            r#"{"username":"ops","password":"pw\r\nreload"}"#,
            r#"{"username":"ops","password":"pw","enable":"en\n"}"#,
            r#"{"username":"ops","password":"pw\u0003"}"#,
        ] {
            assert!(check(doc).is_err(), "{doc}");
        }
    }
    use yagra_secrets::KeyProvider;

    /// The regression this whole change exists for: a KEK file that is *configured* but cannot be
    /// read used to log an error and boot on a fresh random key, leaving every stored credential
    /// undecryptable while the deployment looked healthy. It must stop startup instead.
    #[test]
    fn a_configured_but_missing_kek_file_is_an_error() {
        let missing = std::env::temp_dir().join("yagra-no-such-kek-file-9d3f1a");
        // `expect_err` would need `Debug` on the provider, and a key provider must never have one.
        let Err(err) = key_provider_from_env(Some(missing.display().to_string())) else {
            panic!("a missing KEK file must not fall back to an ephemeral key");
        };
        // The path is in the message so an operator can see which file to fix; the error chain
        // carries an io reason, never key material.
        assert!(err.to_string().contains("load KEK from"));
    }

    #[test]
    fn a_kek_file_of_the_wrong_length_is_an_error() {
        let path = std::env::temp_dir().join("yagra-short-kek-9d3f1a.bin");
        std::fs::write(&path, b"too short").unwrap();
        let Err(err) = key_provider_from_env(Some(path.display().to_string())) else {
            panic!("a 9-byte KEK is not an AES-256 key");
        };
        assert!(err.to_string().contains("load KEK from"));
        let _ = std::fs::remove_file(&path);
    }

    /// ADR-178 decision 6: whatever wrote the document, the token that leaves this process is trimmed —
    /// and a document holding only whitespace is still refused rather than trimmed to nothing.
    #[test]
    fn a_netbox_token_is_read_back_trimmed() {
        let s = NetboxTokenSecret::parse(br#"{"token":"  abc123\n"}"#).map(|s| s.token);
        assert_eq!(s.as_deref(), Ok("abc123"));
        assert!(NetboxTokenSecret::parse(br#"{"token":" \n "}"#).is_err());
        assert!(NetboxTokenSecret::parse(br#"{"api_key":"x"}"#).is_err());
    }

    /// Unset stays a warning and an ephemeral key: that is the local-dev path, and `docker-compose.yml`
    /// (dev) sets no `YAGRA_KEK_FILE` at all, so this is what keeps dev byte-identical.
    #[test]
    fn an_unset_kek_still_yields_an_ephemeral_provider() {
        assert!(key_provider_from_env(None).is_ok());
        // A blank value is "unset", not "a file named empty string".
        assert!(key_provider_from_env(Some("   ".to_owned())).is_ok());
    }

    /// The property the shared `Arc` buys, and the one the restore-verification script depends on:
    /// all five envelope stores open each other's seals because there is genuinely one key. Before
    /// this, each store called the loader itself, so on the ephemeral path they got five different
    /// keys while the doc comment claimed they shared one.
    #[test]
    fn two_stores_built_from_one_provider_share_the_key() {
        let kek = key_provider_from_env(None).unwrap();
        let a = EnvelopeCipher::new(kek.clone());
        let b = EnvelopeCipher::new(kek.clone());
        let sealed = a.seal(b"community-string").unwrap();
        let opened = b.open(&sealed).unwrap();
        assert_eq!(opened, b"community-string");
        assert_eq!(kek.active_key_id(), 1);
    }

    #[test]
    fn v3_secret_parses_and_validates_levels() {
        let ok = br#"{"user":"monitor","security_level":"authpriv","auth_protocol":"sha256",
                      "auth_key":"a-pass","priv_protocol":"aes256","priv_key":"p-pass"}"#;
        let parsed = SnmpV3Secret::parse(ok).expect("valid authpriv doc");
        assert_eq!(parsed.user, "monitor");

        // noauth needs no keys.
        assert!(SnmpV3Secret::parse(br#"{"user":"u","security_level":"noauth"}"#).is_ok());

        // Missing passphrases for the declared level are rejected with a static message.
        let err = SnmpV3Secret::parse(br#"{"user":"u","security_level":"auth"}"#)
            .expect_err("auth without passphrase");
        assert!(err.contains("auth passphrase"));
        let err =
            SnmpV3Secret::parse(br#"{"user":"u","security_level":"authpriv","auth_key":"a"}"#)
                .expect_err("authpriv without priv passphrase");
        assert!(err.contains("privacy passphrase"));

        // Garbage and unknown levels are rejected.
        assert!(SnmpV3Secret::parse(b"not json").is_err());
        assert!(SnmpV3Secret::parse(br#"{"user":"u","security_level":"max"}"#).is_err());
        assert!(SnmpV3Secret::parse(br#"{"user":"  ","security_level":"noauth"}"#).is_err());
    }

    #[test]
    fn meraki_secret_requires_non_empty_key() {
        let ok = MerakiApiSecret::parse(br#"{"api_key":"0123deadbeef"}"#).expect("valid key");
        assert_eq!(ok.api_key, "0123deadbeef");
        // Empty / whitespace-only / missing keys are rejected with a static message.
        assert!(MerakiApiSecret::parse(br#"{"api_key":""}"#).is_err());
        assert!(MerakiApiSecret::parse(br#"{"api_key":"   "}"#).is_err());
        assert!(MerakiApiSecret::parse(br#"{}"#).is_err());
        assert!(MerakiApiSecret::parse(b"not json").is_err());
    }

    /// The list must be the schema's, not a memory of it: a table that gains sealed columns and is
    /// missing here is a table `verify-secrets` never looks at, and its silence would read as
    /// "every secret travelled" (ADR-121 decision 6).
    #[test]
    fn sealed_tables_match_the_migrations() {
        use std::collections::BTreeSet;
        use std::path::Path;

        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        let mut declared: BTreeSet<String> = BTreeSet::new();
        for entry in std::fs::read_dir(&dir).expect("migrations/ is readable") {
            let path = entry.expect("a readable directory entry").path();
            if path.extension().is_none_or(|x| x != "sql") {
                continue;
            }
            let sql = std::fs::read_to_string(&path).expect("migration is readable");
            // Whitespace is collapsed for the same reason `sql_tables::vocabulary` collapses it:
            // `CREATE TABLE` and `IF NOT EXISTS` are split across lines in several migrations.
            let flat = sql
                .to_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            for tail in flat.split("create table ").skip(1) {
                let tail = tail.strip_prefix("if not exists ").unwrap_or(tail);
                let name: String = tail
                    .chars()
                    .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
                    .collect();
                // Only this statement's own body counts — the next `create table` starts another.
                if !name.is_empty() && tail[name.len()..].contains("wrapped_dek") {
                    declared.insert(name);
                }
            }
        }
        assert!(
            declared.len() >= 9,
            "only {} tables with sealed columns found in migrations/ — the scan stopped matching, \
             and a scan that sees nothing is indistinguishable from a schema that is fine",
            declared.len()
        );
        let listed: BTreeSet<String> = SEALED_TABLES.iter().map(|t| (*t).to_owned()).collect();
        assert_eq!(
            declared, listed,
            "SEALED_TABLES and migrations/ disagree about which tables hold sealed secrets"
        );
    }

    /// What `yagra-core verify-secrets` answers, against a real database: the right KEK opens what
    /// it sealed, and a substituted one opens nothing while counting the same rows. The second half
    /// is the point — a relocation that lost the KEK must report `decryptable < total`, not an
    /// error and not an empty read.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn count_sealed_separates_the_right_kek_from_a_substituted_one(pool: PgPool) {
        let right: Kek = Arc::new(StaticKeyProvider::single([7u8; 32]));
        let wrong: Kek = Arc::new(StaticKeyProvider::single([8u8; 32]));

        let empty = count_sealed(&pool, right.clone()).await.unwrap();
        assert_eq!(empty.total(), 0, "a migrated database holds no sealed rows");
        assert_eq!(
            empty.tables.len(),
            SEALED_TABLES.len(),
            "every table is reported even when it is empty"
        );

        let store = CredentialStore::new(pool.clone(), right.clone());
        store
            .create("lab-v2c", "snmp_v2c", b"public")
            .await
            .unwrap();

        let ok = count_sealed(&pool, right).await.unwrap();
        assert_eq!((ok.total(), ok.decryptable()), (1, 1));
        assert!(
            ok.to_json().starts_with("{\"total\":1,\"decryptable\":1,"),
            "the two top-level keys come first, because two shell scripts read them with sed: {}",
            ok.to_json()
        );

        let bad = count_sealed(&pool, wrong).await.unwrap();
        assert_eq!(
            (bad.total(), bad.decryptable()),
            (1, 0),
            "the row is still counted; only the opening fails"
        );
    }

    /// Only the secret half of each kind is looked for, so an ordinary user name costs no file.
    #[test]
    fn the_literals_of_a_credential_are_its_secret_half() {
        for (kind, doc, want) in [
            ("snmp_v2c", "community-1", &["community-1"][..]),
            (
                KIND_SNMP_V3,
                r#"{"user":"monitor","security_level":"authpriv","auth_key":"auth-pass","priv_key":"priv-pass"}"#,
                &["auth-pass", "priv-pass"],
            ),
            (
                KIND_CLI_LOGIN,
                r#"{"username":"ops","password":"login-pass","enable":"enable-pass"}"#,
                &["login-pass", "enable-pass"],
            ),
            (KIND_MERAKI_API, r#"{"api_key":"a-key"}"#, &["a-key"]),
            (KIND_NETBOX_TOKEN, r#"{"token":"a-token"}"#, &["a-token"]),
            (KIND_CENSUS_TOKEN, r#"{"token":"a-token"}"#, &["a-token"]),
            (KIND_MIST_API, r#"{"token":"a-token"}"#, &["a-token"]),
            (
                KIND_HTTP_AUTH,
                r#"{"scheme":"basic","username":"ops","password":"web-pass"}"#,
                &["web-pass"],
            ),
            (KIND_API_TOKEN, "a-bearer", &["a-bearer"]),
            (
                KIND_GIT_REMOTE,
                r#"{"auth":"https_token","username":"git","token":"a-token"}"#,
                &["a-token"],
            ),
            // Not parseable, or a kind from a newer version: the text is all that is known.
            (KIND_CLI_LOGIN, "not json", &["not json"]),
            ("from_the_future", "whole text", &["whole text"]),
        ] {
            assert_eq!(literals_in(kind, doc.as_bytes()), want, "{kind}");
        }
    }

    /// A credential that cannot be opened fails the read, so the caller never scans with part of
    /// the list and takes the result for a complete check.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn one_unreadable_credential_fails_the_whole_read(pool: PgPool) {
        let right: Kek = Arc::new(StaticKeyProvider::single([7u8; 32]));
        let wrong: Kek = Arc::new(StaticKeyProvider::single([8u8; 32]));
        let store = CredentialStore::new(pool.clone(), right);
        store.create("a", "snmp_v2c", b"community-1").await.unwrap();
        assert_eq!(store.secret_literals().await.unwrap(), ["community-1"]);

        CredentialStore::new(pool, wrong)
            .create("b", "snmp_v2c", b"community-2")
            .await
            .unwrap();
        let err = store
            .secret_literals()
            .await
            .expect_err("one is sealed by another key");
        assert!(!format!("{err:#}").contains("community"));
    }

    /// The ids of one kind are the ones `list` would give for that kind, in the same order, and
    /// nothing of another kind (the config backup schedule reads its logins this way, ADR-222).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn ids_of_kind_match_the_list_for_that_kind(pool: PgPool) {
        let kek: Kek = Arc::new(StaticKeyProvider::single([5u8; 32]));
        let store = CredentialStore::new(pool, kek);
        store.create("v2c", "snmp_v2c", b"public").await.unwrap();
        let a = store
            .create("cli-a", KIND_CLI_LOGIN, b"secret")
            .await
            .unwrap();
        let b = store
            .create("cli-b", KIND_CLI_LOGIN, b"secret")
            .await
            .unwrap();
        let listed: Vec<Uuid> = store
            .list()
            .await
            .unwrap()
            .into_iter()
            .filter(|c| c.kind == KIND_CLI_LOGIN)
            .map(|c| c.id)
            .collect();
        let ids = store.ids_of_kind(KIND_CLI_LOGIN).await.unwrap();
        assert_eq!(ids, listed);
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&a) && ids.contains(&b));
    }

    /// A new login is not counted across the fleet unless it is said to be checked by a server, and
    /// a change that does not mention it leaves it alone.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_login_says_whether_a_server_checks_it(pool: PgPool) {
        let kek: Kek = Arc::new(StaticKeyProvider::single([5u8; 32]));
        let store = CredentialStore::new(pool, kek);
        let snmp = store.create("v2c", "snmp_v2c", b"public").await.unwrap();
        let a = store.create("cli-a", KIND_CLI_LOGIN, b"s").await.unwrap();
        let b = store
            .create_with("cli-b", KIND_CLI_LOGIN, b"s", true)
            .await
            .unwrap();
        assert_eq!(store.local_cli_logins().await.unwrap(), HashSet::from([a]));
        let listed: std::collections::HashMap<Uuid, Option<bool>> = store
            .list()
            .await
            .unwrap()
            .into_iter()
            .map(|c| (c.id, c.server_auth))
            .collect();
        assert_eq!(listed[&snmp], None);
        assert_eq!(listed[&a], Some(false));
        assert_eq!(listed[&b], Some(true));

        let secret = Some((KIND_CLI_LOGIN, b"t".as_slice()));
        assert!(store.update(b, "cli-b2", None, None).await.unwrap());
        assert!(store.update(b, "cli-b2", secret, None).await.unwrap());
        assert_eq!(store.local_cli_logins().await.unwrap(), HashSet::from([a]));
        assert!(store.update(b, "cli-b2", None, Some(false)).await.unwrap());
        assert!(store.update(a, "cli-a", secret, Some(true)).await.unwrap());
        assert_eq!(store.local_cli_logins().await.unwrap(), HashSet::from([b]));
    }

    /// A CLI login counts the nodes switched on for config backup that try it: those naming it in
    /// their own order, and those with no order, which try every CLI login (ADR-205 Inc.6). A node
    /// switched off tries nothing, and an SNMP credential is never tried by a backup.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_cli_login_counts_the_backups_that_try_it(pool: PgPool) {
        use crate::config_backup::{BackupInput, ConfigBackupRepo, NodeConfigBackup, ScanMode};
        let kek: Kek = Arc::new(StaticKeyProvider::single([6u8; 32]));
        let store = CredentialStore::new(pool.clone(), kek);
        let snmp = store.create("v2c", "snmp_v2c", b"public").await.unwrap();
        let a = store.create("cli-a", KIND_CLI_LOGIN, b"s").await.unwrap();
        let b = store.create("cli-b", KIND_CLI_LOGIN, b"s").await.unwrap();
        let repo = ConfigBackupRepo::new(pool.clone());
        for (n, enabled, order) in [
            (1u8, true, Some(vec![a])),
            (2, true, None),
            (3, false, Some(vec![b])),
            (4, true, Some(vec![b])),
        ] {
            let node = crate::pgtest::node(&pool, &format!("sw-{n:02}"), n, None).await;
            let cfg = NodeConfigBackup {
                enabled,
                login_order: order,
                input: BackupInput::Ssh,
                login_protocols: Vec::new(),
                model_override: Some("ios".to_owned()),
                scan_mode: ScanMode::Normal,
            };
            assert!(repo.put(node, &cfg, true).await.expect("put"));
        }
        let counts: std::collections::HashMap<Uuid, i64> = store
            .list()
            .await
            .unwrap()
            .into_iter()
            .map(|c| (c.id, c.used_by_config_backups))
            .collect();
        // a: its own order on sw-01, every login on sw-02. b: sw-02 and sw-04; sw-03 is off.
        assert_eq!((counts[&a], counts[&b], counts[&snmp]), (2, 2, 0));
    }

    /// A stored nonce of the wrong length — a damaged restore, a hand edit — is reported as a row
    /// that will not open, by all three readers, rather than panicking the one that meets it
    /// (ADR-158 C8). Before the length check `Nonce::from_slice` asserted, so the credentials
    /// health report and `verify-secrets` died on exactly the row they exist to name.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_credential_with_a_corrupt_nonce_is_reported_unopenable(pool: PgPool) {
        let kek: Kek = Arc::new(StaticKeyProvider::single([9u8; 32]));
        let store = CredentialStore::new(pool.clone(), kek.clone());
        let intact = store.create("intact", "snmp_v2c", b"public").await.unwrap();
        let corrupt = store
            .create("corrupt", "snmp_v2c", b"private")
            .await
            .unwrap();
        sqlx::query(
            "UPDATE credentials SET dek_nonce = substring(dek_nonce FROM 1 FOR 11) WHERE id = $1",
        )
        .bind(corrupt)
        .execute(&pool)
        .await
        .unwrap();

        let report = store.decrypt_report().await.unwrap();
        let opens: Vec<(Uuid, bool)> = report.iter().map(|(id, _, _, ok)| (*id, *ok)).collect();
        assert_eq!(opens.len(), 2, "both rows are reported: {opens:?}");
        assert!(opens.contains(&(intact, true)), "{opens:?}");
        assert!(opens.contains(&(corrupt, false)), "{opens:?}");

        assert!(
            store.open(corrupt).await.is_err(),
            "opening the corrupt row is an error"
        );
        assert_eq!(
            store.open(intact).await.unwrap().map(|(_, bytes)| bytes),
            Some(b"public".to_vec())
        );

        let counted = count_sealed(&pool, kek).await.unwrap();
        assert_eq!((counted.total(), counted.decryptable()), (2, 1));
    }
}
