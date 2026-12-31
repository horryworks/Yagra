// SPDX-License-Identifier: AGPL-3.0-only
//! Whether a text holds a secret: the one place that decides (ADR-297 decision 1).
//!
//! One set of shapes for everything that leaves a deployment or is shown without its secrets: core's
//! support bundle, a poller's log and device reads, what a person types into a support request, and the
//! device-configuration redaction (`yagra-core`'s `mcp/config_text.rs`).
//!
//! What stays with the caller is **which values are secret here**: core knows its environment and
//! its credential store, a poller knows its working set. They hand those in as literals.
//!
//! 🚨 Nothing here returns, prints or stores the matched text. [`SecretScan::check`] answers with
//! the name of a rule, and [`SecretScan`] has no `Debug`.

/// A value shorter than this is never looked for as a literal.
///
/// A short value occurs by chance in ordinary text: a lab `POSTGRES_PASSWORD=yagra` is in every
/// path and table name, and the community `public` is an English word. Looking for one would drop
/// every file every time. Counted rather than hidden — see [`SecretScan::literal_counts`].
pub const MIN_SECRET_LEN: usize = 8;

/// A shape: the name a manifest publishes for it, and whether a text holds one.
type Shape = (&'static str, fn(&str) -> bool);

/// Every shape, in the order they are asked. One table, so the rules a reader is told about are the
/// rules that ran.
const SHAPES: [Shape; 4] = [
    ("a PEM private key block", contains_private_key_block),
    ("a Yagra personal access token (yat_…)", contains_api_token),
    (
        "a URL carrying user:password@ userinfo",
        contains_url_password,
    ),
    (
        "a stored password hash or encrypted password",
        contains_encrypted_password,
    ),
];

/// One value that must appear nowhere.
struct Literal {
    /// The value, and its JSON-escaped spelling when that differs: a log line is JSON, so a
    /// password holding a quote or a backslash is written there with extra characters.
    needles: Vec<String>,
    /// The rule named when it is found.
    rule: &'static str,
}

/// The values and shapes to look for.
#[derive(Default)]
pub struct SecretScan {
    literals: Vec<Literal>,
    /// The rule of each set of values handed in, whether or not it held one long enough.
    sets: Vec<&'static str>,
    skipped_short: usize,
}

impl SecretScan {
    /// A scan that knows the shapes and no values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Also look for each of `values`, naming `rule` when one is found. An empty value is the
    /// absence of a secret and is ignored; one under [`MIN_SECRET_LEN`] is counted, not enforced.
    #[must_use]
    pub fn with_literals(
        mut self,
        rule: &'static str,
        values: impl IntoIterator<Item = String>,
    ) -> Self {
        self.sets.push(rule);
        let mut values: Vec<String> = values.into_iter().filter(|v| !v.is_empty()).collect();
        values.sort_unstable();
        values.dedup();
        for value in values {
            if value.len() < MIN_SECRET_LEN {
                self.skipped_short += 1;
                continue;
            }
            let escaped = serde_json::to_string(&value)
                .ok()
                .map(|s| s[1..s.len() - 1].to_owned())
                .filter(|s| *s != value);
            let mut needles = vec![value];
            needles.extend(escaped);
            self.literals.push(Literal { needles, rule });
        }
        self
    }

    /// Everything this scan looks for, by name.
    #[must_use]
    pub fn rules(&self) -> Vec<&'static str> {
        self.sets
            .iter()
            .copied()
            .chain(SHAPES.iter().map(|(name, _)| *name))
            .collect()
    }

    /// How many values are enforced, and how many were declined as too short. **Read as a pair**:
    /// `0 / 0` means there was nothing to look for, `0 / 2` means the strongest rule did not run.
    #[must_use]
    pub fn literal_counts(&self) -> (usize, usize) {
        (self.literals.len(), self.skipped_short)
    }

    /// Scan one file. `Some(rule)` names the rule that fired, never the matched text.
    ///
    /// Values first: a shape can only describe a leak somebody imagined, a value catches one
    /// arriving through a path nobody did.
    #[must_use]
    pub fn check(&self, bytes: &[u8]) -> Option<&'static str> {
        let text = String::from_utf8_lossy(bytes);
        if let Some(hit) = self
            .literals
            .iter()
            .find(|l| l.needles.iter().any(|n| text.contains(n.as_str())))
        {
            return Some(hit.rule);
        }
        SHAPES
            .iter()
            .find(|(_, holds)| holds(&text))
            .map(|(name, _)| *name)
    }

    /// Scan an SNMP object identifier. A string index is spelled out in it, one arc per character,
    /// so a table indexed by a community holds the community in the OID and not in any value.
    #[must_use]
    pub fn check_oid(&self, oid: &[u32]) -> Option<&'static str> {
        let text: Vec<u8> = oid.iter().map(|&a| u8::try_from(a).unwrap_or(0)).collect();
        self.check(&text)
    }
}

/// Whether the text holds a PEM private key block, of any kind.
///
/// Also the refusal both pasted-certificate columns owe (the WebUI's chain, NetBox's CA): those
/// columns are plaintext and readable through the API.
#[must_use]
pub fn contains_private_key_block(text: &str) -> bool {
    text.contains("PRIVATE KEY-----")
}

/// Whether the text holds something shaped like a Yagra API token: the `yat_` prefix followed by
/// enough token characters to be a real one rather than the prose word.
fn contains_api_token(text: &str) -> bool {
    text.match_indices("yat_").any(|(i, _)| {
        text[i + 4..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .count()
            >= 16
    })
}

/// Where the userinfo of the URL inside `token` starts and ends (the end is its `@`), or `None`
/// when it carries none. `token` holds no whitespace.
///
/// The end is the **last** `@` after `://`, not the last one before the first `/`: a password may
/// hold a `/` itself, and stopping there would leave it standing. A path that happens to hold an
/// `@` is taken for userinfo as well, which is the safe direction.
#[must_use]
pub fn url_userinfo(token: &str) -> Option<(usize, usize)> {
    let start = token.find("://")? + 3;
    let at = token[start..].rfind('@')?;
    Some((start, start + at))
}

/// Whether the text holds a URL that carries a password.
///
/// A password follows a `:` that comes before any `/`, `?` or `#`: `https://host/a:b@c` is a path,
/// `https://user@host` is a name alone, and neither is worth losing a file over.
fn contains_url_password(text: &str) -> bool {
    text.match_indices("://").any(|(i, _)| {
        let rest = &text[i..];
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '"')
            .unwrap_or(rest.len());
        url_userinfo(&rest[..end]).is_some_and(|(s, e)| {
            let userinfo = &rest[s..e];
            let head = userinfo.find(['/', '?', '#']).unwrap_or(userinfo.len());
            userinfo[..head].contains(':')
        })
    })
}

/// Whether `token` is shaped like a stored hash or an encrypted secret, whatever word precedes it:
/// crypt (`$1$`, `$5$`, `$6$`), Cisco type 8/9 (`$8$`, `$9$`), Comware (`$h$`, `$c$`), Huawei's
/// wrapped cipher text (`%^%#…`, `%$%$…`, `@%@%…`).
#[must_use]
pub fn looks_encrypted(token: &str) -> bool {
    let t = token.trim_matches(|c: char| c == '"' || c == '\'' || c == ';');
    if ["%^%#", "%$%$", "@%@%", "%@%@"]
        .iter()
        .any(|p| t.starts_with(p))
    {
        return true;
    }
    let Some(rest) = t.strip_prefix('$') else {
        return false;
    };
    match rest.find('$') {
        Some(n) => (1..=3).contains(&n) && rest[..n].bytes().all(|b| b.is_ascii_alphanumeric()),
        None => false,
    }
}

/// Whether the text holds a token [`looks_encrypted`] recognises with a body long enough to be
/// one, so a stray `$1$` in a message template is not taken for a hash.
fn contains_encrypted_password(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '=' | ':' | ','))
        .any(|t| t.len() >= 4 + MIN_SECRET_LEN && looks_encrypted(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "a test secret";

    fn holding(values: &[&str]) -> SecretScan {
        SecretScan::new().with_literals(RULE, values.iter().map(|v| (*v).to_owned()))
    }

    #[test]
    fn a_value_is_caught_wherever_it_appears() {
        let scan = holding(&["hunter2-correct-horse"]);
        assert_eq!(
            scan.check(b"{\"detail\":\"connect failed for hunter2-correct-horse\"}"),
            Some(RULE)
        );
        assert_eq!(scan.check(b"{\"detail\":\"connect failed\"}"), None);
    }

    /// A log line is JSON, so a quote or a backslash in a password is written escaped there.
    #[test]
    fn a_value_is_caught_in_its_json_spelling_too() {
        let secret = r#"pa"ss\word-1"#;
        let scan = holding(&[secret]);
        let line = serde_json::json!({ "message": format!("tried {secret}") }).to_string();
        assert!(!line.contains(secret), "the fixture must be escaped");
        assert_eq!(scan.check(line.as_bytes()), Some(RULE));
        assert_eq!(scan.check(secret.as_bytes()), Some(RULE));
        assert_eq!(scan.literal_counts(), (1, 0), "one value, counted once");
    }

    #[test]
    fn a_short_value_is_counted_and_not_enforced() {
        let scan = holding(&["public", "", "public", "long-enough"]);
        assert_eq!(scan.literal_counts(), (1, 1));
        assert_eq!(scan.check(b"a public interface went down"), None);
    }

    #[test]
    fn every_shape_is_caught() {
        let scan = SecretScan::new();
        for (text, says) in [
            ("-----BEGIN PRIVATE KEY-----\nMIIE", "PEM"),
            (
                "Authorization: Bearer yat_A1b2C3d4E5f6G7h8J9k0",
                "personal access token",
            ),
            ("postgres://yagra:s3cretpw@postgres:5432/yagra", "userinfo"),
            // A password holding the characters that usually end a host.
            ("postgres://yagra:s3/cr?et@postgres:5432/yagra", "userinfo"),
            ("{\"url\":\"redis://:s3cretpw@cache:6379\"}", "userinfo"),
            (
                "enable secret 9 $9$abcdefgh$ijklmnopqrstuv",
                "encrypted password",
            ),
            (
                "{\"line\":\"cipher %^%#abcdefghijkl%^%#\"}",
                "encrypted password",
            ),
        ] {
            let hit = scan.check(text.as_bytes());
            assert!(hit.is_some_and(|r| r.contains(says)), "{text}: {hit:?}");
        }
    }

    /// Ordinary text that must survive: a check that fires on these gets switched off.
    #[test]
    fn ordinary_text_is_left_alone() {
        let scan = SecretScan::new();
        for benign in [
            "postgres://postgres:5432/yagra",
            "https://example.com/a:b@c?x=y",
            "https://user@example.com/",
            "{\"msg\":\"mail from ops:team@example.com queued\"}",
            "{\"url\":\"http://10.0.0.1:8080/x\",\"by\":\"ops@example.com\"}",
            "the yat_ prefix identifies a personal access token",
            "yat_short",
            "{\"detail\":\"the private key file is not mounted\"}",
            "costs $5$ or so",
            "replace with $1$2",
            "^foo$|^bar$",
        ] {
            assert_eq!(scan.check(benign.as_bytes()), None, "{benign}");
        }
    }

    #[test]
    fn the_userinfo_runs_to_the_last_at_sign() {
        let token = "ftp://u:a/b@c@host/x";
        let (s, e) = url_userinfo(token).expect("carries one");
        assert_eq!(&token[s..e], "u:a/b@c");
        assert_eq!(url_userinfo("https://host/x"), None);
    }
}
