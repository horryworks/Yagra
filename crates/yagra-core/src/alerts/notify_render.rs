// SPDX-License-Identifier: AGPL-3.0-only
//! Rendering an operator's notification template (ADR-039).
//!
//! A channel may override the subject and/or the body that Yagra sends. The override is a
//! minijinja template evaluated against [`AlertFacts`] — the flat, declared variable set in
//! `yagra-common` — and nothing else.
//!
//! **The one rule that outranks the feature: a broken template must never eat a notification.**
//! Alerting is the last line, and a typo in a template silently swallowing an outage page is worse
//! than having no template feature at all. So [`render_with_fallback`] never fails: whatever goes
//! wrong, the caller gets the built-in text it passed in and a [`TemplateFailure`] to count. That
//! is also why the built-in form is a plain `format!` in `alerts/notify.rs` and *not* itself a template —
//! a fallback that runs through the same engine is not a fallback.
//!
//! **Two guards, catching different things.** [`validate`] rejects a template that does not compile,
//! at save time, with a typed 400 — the operator is standing right there and can fix it. The
//! runtime fallback catches what save time cannot: a template stored by an older core, a filter
//! that errors only on certain data, an output that only gets too large for some alerts, and a JSON
//! body that only becomes invalid when a node name contains a quote.
//!
//! **The engine is fenced by its feature list, not by trust.** No loader is registered and
//! `loader`/`multi_template` are compiled out, so `{% include %}` does not exist; `fuel` bounds
//! execution because the render is a synchronous call on the notify worker where a wall-clock
//! timeout is not expressible. See the `minijinja` entry in the workspace `Cargo.toml`.

use minijinja::{AutoEscape, Environment, UndefinedBehavior};
use yagra_common::AlertFacts;

use crate::alerts::notifications::ChannelKind;

/// Longest rendered subject accepted, in characters. A subject is a headline; past this it is not
/// one, and every downstream channel truncates it anyway.
pub(crate) const MAX_SUBJECT_CHARS: usize = 512;
/// Longest rendered body accepted, in characters. Comfortably above any hand-written notification
/// and far below anything that would strain a vendor endpoint.
pub(crate) const MAX_BODY_CHARS: usize = 64_000;
/// Execution budget for one render. Legitimate subject/body templates use a few hundred steps; a
/// runaway loop exhausts this in milliseconds and falls back.
const RENDER_FUEL: u64 = 50_000;

/// A channel's optional overrides. `None` on a field means "use the built-in form for it".
///
/// The two are independent on purpose — overriding only the subject is a common and reasonable
/// thing to want, and it should not require restating the body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelTemplate {
    /// Template for the notification subject / summary line.
    pub subject: Option<String>,
    /// Template for the notification body / payload.
    pub body: Option<String>,
    /// Whether the line breaks and indentation around the template's tags are layout for the
    /// person reading it rather than text to send (ADR-199 decision 4) — see [`lay_out`].
    pub free_layout: bool,
}

impl ChannelTemplate {
    /// Whether this channel overrides nothing, and so needs no rendering at all.
    #[must_use]
    pub fn is_builtin(&self) -> bool {
        self.subject.is_none() && self.body.is_none()
    }
}

/// Which field a failure happened on. Both are reported, because falling back is per-field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateField {
    /// The subject / summary line.
    Subject,
    /// The body / payload.
    Body,
}

impl TemplateField {
    /// Stable token, used in the API error and as a metric label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            TemplateField::Subject => "subject",
            TemplateField::Body => "body",
        }
    }
}

/// Why a template could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateFailure {
    /// Which of the two fields failed.
    pub field: TemplateField,
    /// What went wrong.
    pub kind: FailureKind,
    /// Operator-facing detail. This is the operator's own template, so the engine's message
    /// (including the offending line) is exactly what they need and reveals nothing else.
    pub message: String,
}

/// The class of failure — also the `reason` label on the error counter, so the four are worth
/// keeping distinct: they point at four different mistakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The template does not parse.
    Compile,
    /// It parsed but evaluation failed (bad filter, attribute on undefined, fuel exhausted).
    Render,
    /// It rendered, but past the size cap.
    TooLarge,
    /// It rendered, but the channel needs JSON and the result is not JSON.
    NotJson,
}

impl FailureKind {
    /// Stable token for the metric label and the API response.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            FailureKind::Compile => "compile",
            FailureKind::Render => "render",
            FailureKind::TooLarge => "too_large",
            FailureKind::NotJson => "not_json",
        }
    }
}

/// Whether this channel's body has to be valid JSON.
///
/// Not cosmetic: a webhook body is POSTed verbatim under `content-type: application/json`, and a
/// PagerDuty body is parsed into `payload.custom_details` — where invalid JSON becomes `null`
/// **silently**, which is how an operator ends up with a page carrying no detail and no error.
/// JSM takes the body as a plain `description` string and email as plain text, so neither cares.
#[must_use]
pub fn body_must_be_json(kind: ChannelKind) -> bool {
    match kind {
        ChannelKind::Webhook | ChannelKind::PagerDuty => true,
        ChannelKind::Jsm | ChannelKind::Email => false,
    }
}

/// A sandboxed environment.
///
/// Built per call rather than shared: an `Environment` is cheap, templates here are a few hundred
/// bytes, and a notification is a dedup'd, retried, network-bound event — so compilation is not on
/// any hot path, and a shared environment would need invalidating whenever a template is edited.
fn environment() -> Environment<'static> {
    environment_for(false)
}

/// The environment a field renders in. `json_body` is the body of a channel that sends JSON.
///
/// **There, a string is written JSON-escaped and without quotes** — the inside of a JSON string.
/// A device names its own ports and, through sysName, often its node, so a hand-written
/// `{"summary": "{{ if_name }}"}` without `tojson` let a port named `x","event_action":"resolve`
/// add a key of its own to the payload, and the result was still valid JSON, so nothing refused
/// it. Escaped in place, the same template keeps the value inside the string the operator put it
/// in. A value already marked safe is written as it is: that is what `tojson` returns, so
/// `{{ node_name | tojson }}` still writes a quoted string, and `| safe` stays the explicit way
/// out. A value outside quotes is still invalid JSON and still falls back to the built-in body.
///
/// The escaping is an auto-escape mode of its own, not only a formatter. minijinja marks the text a
/// `{% set %}` block captured as safe only while some escape mode is on; under none it
/// comes back a plain string, and the formatter escaped that text a second time, so
/// `{% set b %}{"n":"{{ node_name }}"}{% endset %}{{ b }}` sent `{\"n\":…` and fell back. An
/// `{% autoescape false %}` scope writes its values as they are, like `| safe`. ⚠️ A filter's result
/// is not safe whatever it was given, so a `{% filter trim %}` block around JSON is escaped again
/// and falls back — it cannot be told apart from `{{ node_name | trim }}`, which must be escaped.
fn environment_for(json_body: bool) -> Environment<'static> {
    let mut env = Environment::new();
    if json_body {
        env.set_auto_escape_callback(|_| JSON_STRING);
        env.set_formatter(|out, state, value| match state.auto_escape() {
            JSON_STRING => match value.as_str() {
                Some(text) if !value.is_safe() => Ok(out.write_str(&json_string_content(text))?),
                // A safe string, a number, a list, none: written as `AutoEscape::None` writes it.
                _ => Ok(write!(out, "{value}")?),
            },
            _ => minijinja::escape_formatter(out, state, value),
        });
    }
    // Lenient: an undefined name renders as empty text, which is what makes an absent fact a
    // usable `{{ value }}` rather than an error. Attribute access on undefined still errors, so a
    // typo like `{{ node.name }}` is caught rather than silently blank.
    env.set_undefined_behavior(UndefinedBehavior::Lenient);
    env.set_fuel(Some(RENDER_FUEL));
    // `{{ threshold | number }}` prints `90`, not `90.0` — the rule the built-in text uses
    // (ADR-197 decision 1). The built-in body template needs it to render byte for byte what the
    // code writes, and an operator who copies that template keeps it.
    env.add_filter("number", crate::alerts::notify_text::fmt_num);
    env
}

/// The escape mode of a JSON channel's body: a string is written as the inside of a JSON string.
const JSON_STRING: AutoEscape = AutoEscape::Custom("json-string");

/// `text` as it is written between the quotes of a JSON string (RFC 8259 section 7).
fn json_string_content(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

/// Turn a minijinja error into operator-facing text. The alternate form carries the template line
/// and the offending expression, which is the whole value of the preview endpoint.
fn detail(err: &minijinja::Error) -> String {
    format!("{err:#}")
}

/// Compile-check an operator's template pair without rendering it. Used at save time.
///
/// # Errors
/// Returns the first field that does not parse.
pub fn validate(template: &ChannelTemplate) -> Result<(), TemplateFailure> {
    let env = environment();
    for (field, source) in [
        (TemplateField::Subject, template.subject.as_deref()),
        (TemplateField::Body, template.body.as_deref()),
    ] {
        let Some(source) = source else { continue };
        let source = source_for(template.free_layout, field, source);
        env.template_from_str(&source)
            .map_err(|e| TemplateFailure {
                field,
                kind: FailureKind::Compile,
                message: detail(&e),
            })?;
    }
    Ok(())
}

/// A template written with free layout, turned into the text minijinja renders (ADR-199
/// decision 4). Three rules, applied to the **source**, so a value that contains a line break or
/// leading spaces is sent as it is:
///
/// 1. The indentation at the start of every line is dropped.
/// 2. A line holding nothing but `{% … %}` tags and `{# … #}` comments is dropped with its line
///    break, so a condition can stand on a line of its own and say nothing.
/// 3. In the subject, every other line break is dropped too: a subject is one line.
///
/// Jinja's own `trim_blocks` is not used: it also eats the line break after a tag that ends a line
/// of text (`…{% endif %}` then a newline), so two lines laid out alike would send differently.
///
/// A tag that spans lines is left alone by rule 2 — none of its lines is a whole tag — and the
/// whitespace rule 1 drops inside it is whitespace the tag never cared about.
#[must_use]
pub fn lay_out(source: &str, field: TemplateField) -> String {
    let mut out = String::with_capacity(source.len());
    let mut lines = source.split('\n').peekable();
    while let Some(line) = lines.next() {
        let line = line.trim_end_matches('\r').trim_start_matches([' ', '\t']);
        let last = lines.peek().is_none();
        out.push_str(line);
        if last || only_tags(line) {
            continue;
        }
        if field == TemplateField::Body {
            out.push('\n');
        }
    }
    out
}

/// Whether a line is one or more `{% … %}` / `{# … #}` and nothing else but spaces.
fn only_tags(line: &str) -> bool {
    let mut rest = line.trim();
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        let close = if rest.starts_with("{%") {
            "%}"
        } else if rest.starts_with("{#") {
            "#}"
        } else {
            return false;
        };
        let Some(end) = rest[2..].find(close) else {
            return false;
        };
        rest = rest[2 + end + 2..].trim_start();
    }
    true
}

fn source_for(free_layout: bool, field: TemplateField, source: &str) -> std::borrow::Cow<'_, str> {
    if free_layout {
        std::borrow::Cow::Owned(lay_out(source, field))
    } else {
        std::borrow::Cow::Borrowed(source)
    }
}

/// What a template renders against: the facts, and the labels Yagra derives from them (ADR-199).
/// The two never share a name — `notify_template.rs`'s `keys` checks that.
fn context(facts: &AlertFacts) -> minijinja::Value {
    minijinja::context! {
        ..minijinja::Value::from_serialize(facts),
        ..minijinja::Value::from_serialize(facts.derived())
    }
}

/// Render one field, applying the size cap and the JSON rule.
fn render_field(
    env: &Environment<'static>,
    field: TemplateField,
    source: &str,
    facts: &AlertFacts,
    needs_json: bool,
) -> Result<String, TemplateFailure> {
    let fail = |kind: FailureKind, message: String| TemplateFailure {
        field,
        kind,
        message,
    };
    let out = env.render_str(source, context(facts)).map_err(|e| {
        // A compile error surfaces here too when the template was stored by an older core, or
        // predates a validation rule. Distinguishing the two is worth the branch: "it does not
        // parse" and "it failed on this alert" send an operator to different places.
        let kind = if e.kind() == minijinja::ErrorKind::SyntaxError {
            FailureKind::Compile
        } else {
            FailureKind::Render
        };
        fail(kind, detail(&e))
    })?;

    let cap = match field {
        TemplateField::Subject => MAX_SUBJECT_CHARS,
        TemplateField::Body => MAX_BODY_CHARS,
    };
    let len = out.chars().count();
    if len > cap {
        // Deliberately not truncated. A clipped JSON body is invalid JSON, and a clipped subject
        // is a worse headline than the built-in one — so the built-in form wins outright.
        return Err(fail(
            FailureKind::TooLarge,
            format!("rendered {len} characters; the limit is {cap}"),
        ));
    }

    // Blank is not judged as JSON: the caller keeps the built-in body for it (`render_with_fallback`).
    if needs_json && field == TemplateField::Body && !out.trim().is_empty() {
        if let Err(e) = serde_json::from_str::<serde_json::Value>(&out) {
            return Err(fail(
                FailureKind::NotJson,
                format!(
                    "this channel sends the body as JSON, and the rendered text is not valid \
                     JSON: {e}. Values interpolated into JSON need the `tojson` filter, e.g. \
                     {{{{ node_name | tojson }}}}"
                ),
            ));
        }
    }
    Ok(out)
}

/// What a channel will actually send, and what (if anything) went wrong getting there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// Subject to send.
    pub subject: String,
    /// Body to send.
    pub body: String,
    /// Failures that forced a field back to its built-in form. Empty on the happy path, and also
    /// empty when the channel simply has no override.
    pub failures: Vec<TemplateFailure>,
}

/// Render a channel's overrides, falling back **per field** to the built-in text.
///
/// Per-field rather than all-or-nothing: the two templates are independent, so a typo in the body
/// should not also discard a subject the operator got right. The notification goes out either way —
/// this function has no failure mode that reaches the caller.
#[must_use]
pub fn render_with_fallback(
    template: Option<&ChannelTemplate>,
    facts: &AlertFacts,
    needs_json: bool,
    builtin_subject: &str,
    builtin_body: &str,
) -> Rendered {
    let mut out = Rendered {
        subject: builtin_subject.to_owned(),
        body: builtin_body.to_owned(),
        failures: Vec::new(),
    };
    let Some(template) = template.filter(|t| !t.is_builtin()) else {
        return out;
    };
    let env = environment();
    // A field that renders to nothing keeps the built-in text, and that is not a failure: it is how
    // a template says "the built-in text here". The visual editor writes exactly that for a point in
    // the alert's life the operator left blank while giving another its own text
    // (`{% if event == "resolve" %}...{% else %}{% endif %}`), and an empty subject or body is never
    // what anyone meant to send.
    if let Some(source) = template.subject.as_deref() {
        let source = source_for(template.free_layout, TemplateField::Subject, source);
        match render_field(&env, TemplateField::Subject, &source, facts, false) {
            Ok(s) if s.trim().is_empty() => {}
            Ok(s) => out.subject = s,
            Err(e) => out.failures.push(e),
        }
    }
    if let Some(source) = template.body.as_deref() {
        let source = source_for(template.free_layout, TemplateField::Body, source);
        let body_env = if needs_json {
            environment_for(true)
        } else {
            env
        };
        match render_field(&body_env, TemplateField::Body, &source, facts, needs_json) {
            Ok(s) if s.trim().is_empty() => {}
            Ok(s) => out.body = s,
            Err(e) => out.failures.push(e),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_common::{
        minimal_facts, sample_facts, sample_row_facts, NotifyEvent, TEMPLATE_VARIABLES,
    };

    const BUILTIN_SUBJECT: &str = "node 6f1c9d2a is critical";
    const BUILTIN_BODY: &str = r#"{"builtin":true}"#;

    fn tpl(subject: Option<&str>, body: Option<&str>) -> ChannelTemplate {
        ChannelTemplate {
            free_layout: false,
            subject: subject.map(str::to_owned),
            body: body.map(str::to_owned),
        }
    }

    fn render(t: &ChannelTemplate, needs_json: bool) -> Rendered {
        render_with_fallback(
            Some(t),
            &sample_facts(NotifyEvent::Fire),
            needs_json,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        )
    }

    fn laid_out(subject: Option<&str>, body: Option<&str>) -> ChannelTemplate {
        ChannelTemplate {
            free_layout: true,
            ..tpl(subject, body)
        }
    }

    /// The three rules of free layout (ADR-199), each on its own.
    #[test]
    fn free_layout_drops_indentation_tag_only_lines_and_the_subjects_line_breaks() {
        let body = "{# who #}\n{% if group is defined %}\n    Folder: {{ group }}\n{% endif %}\n\n  Node: {{ node_name }}\n";
        assert_eq!(
            lay_out(body, TemplateField::Body),
            "{# who #}{% if group is defined %}Folder: {{ group }}\n{% endif %}\nNode: {{ node_name }}\n"
        );
        let subject = "{% if event == \"resolve\" %}\n  resolved\n{% else %}\n  {{ node_name }} is {{ state }}\n{% endif %}";
        assert_eq!(
            lay_out(subject, TemplateField::Subject),
            "{% if event == \"resolve\" %}resolved{% else %}{{ node_name }} is {{ state }}{% endif %}"
        );
        // A tag that ends a line of text keeps that line's break: only a line of nothing but tags
        // loses it, which is what Jinja's trim_blocks would get wrong.
        assert_eq!(
            lay_out("a{% if x %}b{% endif %}\nc\n", TemplateField::Body),
            "a{% if x %}b{% endif %}\nc\n"
        );
        // Off, nothing changes: every saved template keeps sending what it sent.
        let r = render(&tpl(Some("  {{ node_name }}\n  x"), None), false);
        assert_eq!(r.subject, "  core-sw-01\n  x");
        let r = render(&laid_out(Some("  {{ node_name }}\n  x"), None), false);
        assert_eq!(r.subject, "core-sw-01x");
    }

    /// The layout is applied to the template, never to what a value holds.
    #[test]
    fn free_layout_leaves_a_values_own_spaces_and_line_breaks_alone() {
        let mut facts = sample_facts(NotifyEvent::Fire);
        facts.group = Some("  Tokyo\n  Rack 3".to_owned());
        let r = render_with_fallback(
            Some(&laid_out(None, Some("  {{ group }}\n"))),
            &facts,
            false,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert!(r.failures.is_empty(), "{:?}", r.failures);
        assert_eq!(r.body, "  Tokyo\n  Rack 3");
    }

    /// A blank template is the built-in whatever the switch says, and a laid-out template that does
    /// not compile is still refused at save time.
    #[test]
    fn free_layout_is_validated_on_the_text_it_renders() {
        assert!(validate(&laid_out(Some("{% if x %}\n  a\n"), None)).is_err());
        assert!(validate(&laid_out(Some("{% if x %}\n  a\n{% endif %}"), None)).is_ok());
    }

    #[test]
    fn no_template_means_the_built_in_text_verbatim() {
        for t in [None, Some(&ChannelTemplate::default())] {
            let r = render_with_fallback(
                t,
                &sample_facts(NotifyEvent::Fire),
                true,
                BUILTIN_SUBJECT,
                BUILTIN_BODY,
            );
            assert_eq!(r.subject, BUILTIN_SUBJECT);
            assert_eq!(r.body, BUILTIN_BODY);
            assert!(r.failures.is_empty());
        }
    }

    #[test]
    fn a_template_interpolates_the_declared_variables() {
        let r = render(
            &tpl(
                Some("{{ severity | upper }}: {{ node_name }} ({{ metric }})"),
                Some("{{ node_name }} at {{ node_address }} — {{ value }} > {{ threshold }}"),
            ),
            false,
        );
        assert_eq!(r.subject, "CRITICAL: core-sw-01 (if_in_util_pct)");
        assert_eq!(
            r.body, "core-sw-01 at 192.0.2.11 — 94.2 > 90.0",
            "numbers must render as numbers"
        );
        assert!(r.failures.is_empty());
    }

    /// The reason minijinja was chosen over a `{{field}}` substituter: operators want wording that
    /// depends on the alert. If this stops working the dependency is not earning its place.
    #[test]
    fn a_template_can_branch_on_the_event_and_the_severity() {
        let source = "{% if event == 'resolve' %}RECOVERED{% elif severity == 'critical' %}\
                      PAGE{% else %}notice{% endif %} {{ node_name }}";
        for (event, want) in [
            (NotifyEvent::Fire, "PAGE core-sw-01"),
            (NotifyEvent::Resolve, "RECOVERED core-sw-01"),
        ] {
            let r = render_with_fallback(
                Some(&tpl(Some(source), None)),
                &sample_facts(event),
                false,
                BUILTIN_SUBJECT,
                BUILTIN_BODY,
            );
            assert_eq!(r.subject, want);
        }
    }

    /// An absent fact has to be *undefined*, not the text `none`. This is the property the
    /// `skip_serializing_if` in `yagra-common` exists for, checked from the engine's side.
    #[test]
    fn an_absent_fact_renders_empty_and_takes_a_default() {
        let r = render_with_fallback(
            Some(&tpl(
                Some("[{{ metric }}] [{{ value | default('n/a') }}] [{% if group %}g{% endif %}]"),
                None,
            )),
            &minimal_facts(NotifyEvent::Fire),
            false,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert_eq!(r.subject, "[] [n/a] []");
        assert!(r.failures.is_empty());
    }

    #[test]
    fn a_template_that_does_not_parse_is_rejected_at_save_time() {
        let err = validate(&tpl(None, Some("{% if severity %}unclosed"))).unwrap_err();
        assert_eq!(err.field, TemplateField::Body);
        assert_eq!(err.kind, FailureKind::Compile);
        assert!(!err.message.is_empty());
        validate(&tpl(Some("{{ node_name }}"), Some("{{ severity }}"))).unwrap();
        // An empty pair is valid — it means "use the built-in form".
        validate(&ChannelTemplate::default()).unwrap();
    }

    /// The load-bearing property of this whole module: whatever the template does, the caller
    /// still has something to send.
    #[test]
    fn a_render_failure_falls_back_to_the_built_in_text() {
        // Parses, then fails at evaluation: attribute access on an undefined name.
        let r = render(&tpl(Some("{{ nope.attr }}"), None), false);
        assert_eq!(r.subject, BUILTIN_SUBJECT, "the notification must still go");
        assert_eq!(r.failures.len(), 1);
        assert_eq!(r.failures[0].kind, FailureKind::Render);
        assert_eq!(r.failures[0].field, TemplateField::Subject);
    }

    /// Falling back is per field, so one typo does not discard the field that was written
    /// correctly.
    #[test]
    fn only_the_field_that_failed_falls_back() {
        let r = render(
            &tpl(Some("ok {{ node_name }}"), Some("{{ nope.attr }}")),
            false,
        );
        assert_eq!(r.subject, "ok core-sw-01");
        assert_eq!(r.body, BUILTIN_BODY);
        assert_eq!(r.failures.len(), 1);
        assert_eq!(r.failures[0].field, TemplateField::Body);
    }

    /// A runaway loop must not hang the notify worker. Bounded by fuel, not by hope.
    #[test]
    fn a_runaway_loop_exhausts_its_fuel_and_falls_back() {
        let r = render(
            &tpl(None, Some("{% for i in range(10000000) %}x{% endfor %}")),
            false,
        );
        assert_eq!(r.body, BUILTIN_BODY);
        assert_eq!(r.failures.len(), 1);
        // Fuel exhaustion is an evaluation failure, not a syntax one.
        assert_eq!(r.failures[0].kind, FailureKind::Render);
    }

    #[test]
    fn an_oversized_render_falls_back_rather_than_truncating() {
        // Few iterations, lots of output per iteration — so this trips the size cap rather than
        // the fuel budget. (The two limits guard different things; see the fuel test.)
        let long = "x".repeat(70);
        let body = format!("{{% for i in range(1000) %}}{long}{{% endfor %}}");
        let r = render(&tpl(None, Some(&body)), false);
        assert_eq!(r.body, BUILTIN_BODY, "a clipped body is worse than none");
        assert_eq!(r.failures[0].kind, FailureKind::TooLarge);

        let r = render(
            &tpl(
                Some("{% for i in range(200) %}0123456789{% endfor %}"),
                None,
            ),
            false,
        );
        assert_eq!(r.subject, BUILTIN_SUBJECT);
        assert_eq!(r.failures[0].kind, FailureKind::TooLarge);
    }

    /// The failure this catches is silent in production today: PagerDuty parses the body into
    /// `custom_details` with `unwrap_or(Null)`, so a body that stops being JSON becomes a page
    /// with no detail and no error anywhere.
    #[test]
    fn a_body_that_is_not_json_falls_back_on_a_json_channel() {
        let r = render(&tpl(None, Some("plain text, not json")), true);
        assert_eq!(r.body, BUILTIN_BODY);
        assert_eq!(r.failures[0].kind, FailureKind::NotJson);
        // …and the same body is fine on a channel that takes text.
        let r = render(&tpl(None, Some("plain text, not json")), false);
        assert_eq!(r.body, "plain text, not json");
        assert!(r.failures.is_empty());
    }

    /// A quote in a value no longer breaks a hand-built JSON body: inside the quotes the operator
    /// wrote, the value is escaped in place, and `tojson` still writes a quoted string of its own.
    #[test]
    fn a_quote_in_a_value_stays_inside_its_json_string() {
        let mut facts = sample_facts(NotifyEvent::Fire);
        facts.node_name = r#"sw"01"#.to_owned();
        let naive = render_with_fallback(
            Some(&tpl(None, Some(r#"{"n":"{{ node_name }}"}"#))),
            &facts,
            true,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert!(naive.failures.is_empty(), "{:?}", naive.failures);
        assert_eq!(naive.body, r#"{"n":"sw\"01"}"#);

        let escaped = render_with_fallback(
            Some(&tpl(None, Some(r#"{"n":{{ node_name | tojson }}}"#))),
            &facts,
            true,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert!(escaped.failures.is_empty());
        assert_eq!(escaped.body, r#"{"n":"sw\"01"}"#);
    }

    /// The defect this escaping exists for: a device names its own ports, and a port name built to
    /// close the string and open a key of its own produced valid JSON, so nothing refused it. It
    /// must arrive as one string value, and the payload must carry exactly the keys the template
    /// wrote.
    #[test]
    fn a_device_supplied_name_cannot_add_a_key_to_a_json_body() {
        let mut facts = sample_facts(NotifyEvent::Fire);
        let hostile = "x\",\"event_action\":\"resolve";
        facts.node_name = hostile.to_owned();
        let r = render_with_fallback(
            Some(&tpl(
                None,
                Some(r#"{"event_action":"trigger","summary":"{{ node_name }}"}"#),
            )),
            &facts,
            true,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert!(r.failures.is_empty(), "{:?}", r.failures);
        let v: serde_json::Value = serde_json::from_str(&r.body).expect("the body is JSON");
        let keys: Vec<&String> = v.as_object().expect("an object").keys().collect();
        assert_eq!(keys, ["event_action", "summary"]);
        assert_eq!(v["event_action"], "trigger");
        assert_eq!(v["summary"], hostile);
    }

    /// Control characters and backslashes are escaped too, so a value carrying a line break sends
    /// instead of falling back.
    #[test]
    fn a_line_break_or_backslash_in_a_value_is_escaped_inside_a_json_string() {
        let mut facts = sample_facts(NotifyEvent::Fire);
        facts.node_name = "a\\b\nc\u{1}".to_owned();
        let r = render_with_fallback(
            Some(&tpl(None, Some(r#"{"n":"{{ node_name }}"}"#))),
            &facts,
            true,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert!(r.failures.is_empty(), "{:?}", r.failures);
        let v: serde_json::Value = serde_json::from_str(&r.body).expect("the body is JSON");
        assert_eq!(v["n"], "a\\b\nc\u{1}");
    }

    /// Text a `{% set %}` block captured has had its values
    /// escaped once already, and is written as it is — escaping it again turned the whole body's
    /// quotes into `\"` and sent the built-in body instead. `| e` and `{% autoescape false %}`
    /// behave as they say.
    #[test]
    fn text_built_inside_the_template_is_not_escaped_twice() {
        let mut facts = sample_facts(NotifyEvent::Fire);
        facts.node_name = r#"sw"01"#.to_owned();
        for source in [
            r#"{% set b %}{"n":"{{ node_name }}"}{% endset %}{{ b }}"#,
            r#"{"n":"{{ node_name | e }}"}"#,
        ] {
            let r = render_with_fallback(
                Some(&tpl(None, Some(source))),
                &facts,
                true,
                BUILTIN_SUBJECT,
                BUILTIN_BODY,
            );
            assert!(r.failures.is_empty(), "{source}: {:?}", r.failures);
            let v: serde_json::Value = serde_json::from_str(&r.body).expect("the body is JSON");
            assert_eq!(v["n"], r#"sw"01"#, "{source}");
        }

        let raw = render_with_fallback(
            Some(&tpl(
                None,
                Some(r#"{% autoescape false %}{"n":{{ node_name }}}{% endautoescape %}"#),
            )),
            &facts,
            true,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert_eq!(raw.failures[0].kind, FailureKind::NotJson);
    }

    /// Only a JSON body is escaped: the subject, and the body of a channel that does not send JSON
    /// (email), are text and carry the value exactly as it is. A value placed outside quotes is
    /// still invalid JSON and still falls back with the `tojson` hint.
    #[test]
    fn only_a_json_body_is_escaped() {
        let mut facts = sample_facts(NotifyEvent::Fire);
        facts.node_name = r#"sw"01"#.to_owned();
        let source = r#"{"n":"{{ node_name }}"}"#;
        let text = render_with_fallback(
            Some(&tpl(Some("{{ node_name }}"), Some(source))),
            &facts,
            false,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert_eq!(text.subject, r#"sw"01"#);
        assert_eq!(text.body, r#"{"n":"sw"01"}"#);

        let json = render_with_fallback(
            Some(&tpl(
                Some("{{ node_name }}"),
                Some(r#"{"n":{{ node_name }}}"#),
            )),
            &facts,
            true,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert_eq!(json.subject, r#"sw"01"#);
        assert_eq!(json.failures[0].kind, FailureKind::NotJson);
        assert!(json.failures[0].message.contains("tojson"));
    }

    /// Nothing outside the declared set is reachable, and reaching for it is not an error either —
    /// it renders empty, so a stale template keeps working with a blanked field rather than
    /// falling back wholesale.
    #[test]
    fn an_undeclared_name_renders_empty_rather_than_failing() {
        let r = render(&tpl(Some("[{{ snmp_community }}]"), None), false);
        assert_eq!(r.subject, "[]");
        assert!(r.failures.is_empty());
    }

    /// Every name the catalogue advertises has to actually resolve; a palette entry that renders
    /// empty would look like a Yagra bug to the operator who clicked it.
    ///
    /// Against the port sample **or** the row sample (ADR-143): `ifindex` and `row_name` are never
    /// on one alert, so no single sample can show both. Every variable must still render without
    /// failing on either.
    #[test]
    fn every_advertised_variable_resolves_against_the_sample() {
        let samples = [
            sample_facts(NotifyEvent::Fire),
            sample_row_facts(NotifyEvent::Fire),
        ];
        for v in TEMPLATE_VARIABLES {
            let source = format!("{{{{ {} }}}}", v.name);
            let mut rendered = false;
            for facts in &samples {
                let r = render_with_fallback(
                    Some(&tpl(Some(&source), None)),
                    facts,
                    false,
                    BUILTIN_SUBJECT,
                    BUILTIN_BODY,
                );
                assert!(
                    r.failures.is_empty(),
                    "`{}` failed to render: {:?}",
                    v.name,
                    r.failures
                );
                rendered |= !r.subject.is_empty();
            }
            assert!(
                rendered,
                "`{}` is advertised but renders empty on both preview samples",
                v.name
            );
        }
    }

    /// The visual editor saves "built-in at fire, own text at resolve" as an `if` whose `else`
    /// arm is empty. Fire must then send the built-in text, never an empty subject or body - and on
    /// a JSON channel the empty body is not a `not_json` failure either.
    #[test]
    fn a_field_that_renders_to_nothing_keeps_the_built_in_text() {
        let branch = r#"{% if event == "resolve" %}recovered{% else %}{% endif %}"#;
        for needs_json in [false, true] {
            let r = render(&tpl(Some(branch), Some(branch)), needs_json);
            assert_eq!(r.subject, BUILTIN_SUBJECT);
            assert_eq!(r.body, BUILTIN_BODY);
            assert!(r.failures.is_empty(), "{:?}", r.failures);
        }
        let r = render(&tpl(Some("  \n "), None), false);
        assert_eq!(r.subject, BUILTIN_SUBJECT);
        // The other arm still renders.
        let r = render_with_fallback(
            Some(&tpl(Some(branch), None)),
            &sample_facts(NotifyEvent::Resolve),
            false,
            BUILTIN_SUBJECT,
            BUILTIN_BODY,
        );
        assert_eq!(r.subject, "recovered");
    }

    /// Only the two channel kinds that put the body into JSON demand it. Exhaustive so a new
    /// channel kind has to answer the question.
    #[test]
    fn the_json_requirement_follows_how_the_channel_carries_the_body() {
        assert!(body_must_be_json(ChannelKind::Webhook));
        assert!(body_must_be_json(ChannelKind::PagerDuty));
        assert!(!body_must_be_json(ChannelKind::Jsm));
        assert!(!body_must_be_json(ChannelKind::Email));
    }

    #[test]
    fn failure_tokens_are_stable_and_distinct() {
        let tokens: Vec<&str> = [
            FailureKind::Compile,
            FailureKind::Render,
            FailureKind::TooLarge,
            FailureKind::NotJson,
        ]
        .iter()
        .map(|k| k.as_str())
        .collect();
        assert_eq!(tokens, ["compile", "render", "too_large", "not_json"]);
        assert_eq!(TemplateField::Subject.as_str(), "subject");
        assert_eq!(TemplateField::Body.as_str(), "body");
    }
}
