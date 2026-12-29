// SPDX-License-Identifier: AGPL-3.0-only
//! Replacing the mail addresses inside a text somebody else wrote (ADR-297): a mail server's reply,
//! a device's own values. The one place that decides what a mail address looks like.

/// What every mail address becomes.
pub const MASKED: &str = "user@example.com";

fn part_of_address(c: char) -> bool {
    c.is_alphanumeric() || "._%+-@".contains(c)
}

/// Both sides are asked for: some makers write an encrypted password between `%@%@` marks.
fn is_address(who: &str, host: &str) -> bool {
    who.contains(char::is_alphanumeric)
        && !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_alphanumeric() || ".-".contains(c))
}

/// `text` with every mail address replaced by [`MASKED`].
#[must_use]
pub fn mask_mail(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let in_word = part_of_address(c);
        let end = rest
            .find(|c| part_of_address(c) != in_word)
            .unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        // A sentence's full stop is not part of the address before it.
        let word = run.trim_end_matches(['.', '-']);
        match word.rsplit_once('@') {
            Some((who, host)) if is_address(who, host) => {
                out.push_str(MASKED);
                out.push_str(&run[word.len()..]);
            }
            _ => out.push_str(run),
        }
        rest = after;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_address_is_replaced() {
        for (from, to) in [
            (
                "550 5.1.1 <alex.b+x@mail.example.net>: no such user",
                "550 5.1.1 <user@example.com>: no such user",
            ),
            (
                "to a@b.example, c@d.",
                "to user@example.com, user@example.com.",
            ),
            ("root@localhost", "user@example.com"),
            ("100 @ 5 %", "100 @ 5 %"),
            ("%@%@abc", "%@%@abc"),
            ("", ""),
            ("日本語 x@y.example です", "日本語 user@example.com です"),
        ] {
            assert_eq!(mask_mail(from), to, "{from}");
        }
    }
}
