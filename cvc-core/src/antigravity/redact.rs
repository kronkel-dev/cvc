//! Environment values of credential-named variables are not recorded.
//!
//! An agent's shell carries the environment it was started with, and a
//! command that prints its environment puts every value into the command's
//! output, which the transcript keeps. The shared scrubber finds a value by
//! the shape of a known credential, or where it is assigned to a
//! credential-named name; a value of no known shape that is printed alone
//! (`echo $NAME`) is not one it finds.
//!
//! So before the seal scrubs anything, the planner replaces such values in
//! every text it records (the stimulus, the response, the reasoning, tool
//! arguments, tool and model names), in two passes:
//!
//! 1. **By name.** A name is credential-named when it ends, after `_` or
//!    `-`, in `token`, `secret`, `password`, `passwd`, `api_key`,
//!    `access_key` or `private_key`, in any letter case and with `-` or `_`
//!    inside the last two. The value that follows such a name is replaced,
//!    whatever the dump's format: `NAME=v`, `NAME="v"`, `NAME := v`,
//!    `NAME: v`, `"NAME": "v"` (also inside a JSON string, with escaped
//!    quotes), `"NAME" => "v"` and `'NAME' => 'v'`, `[NAME] => v`,
//!    `NAME   v` (a table of names and values), a `Name : NAME` line
//!    followed by `Value : v`, and `--name v` or `--name=v`. Terminal colour
//!    sequences are taken out of a text before it is matched, so that a
//!    highlighted name is still found.
//! 2. **By value.** Every value found by name anywhere in what is planned
//!    (and every value the caller adds, such as the values of the
//!    credential-named variables in the ingest's own environment) is then
//!    replaced wherever else it appears, so that a value printed alone
//!    (`echo $NAME`) is not recorded either. Only values of at least
//!    [`MIN_LEARNED`] characters are replaced this way.
//!
//! The name and the punctuation stay, so that what the command did can
//! still be read; the value becomes [`WITHHELD`]. The seal's scrub that
//! follows can then redact such an assignment, name and all, as it does any
//! other. This errs towards replacing too much: any text that looks like
//! such an assignment loses its value.
use regex::Regex;
use serde_json::Value;
use std::borrow::Cow;
use std::sync::OnceLock;

/// What stands in for a value that is not recorded. It has no white space,
/// quote or separator in it, so replacing again leaves it as it is.
pub const WITHHELD: &str = "[cvc:credential-value-not-recorded]";
/// The shortest value replaced wherever it appears (the second pass).
pub const MIN_LEARNED: usize = 8;

/// A credential-named name, as a pattern.
const NAME: &str =
    r"[a-z0-9_-]*[_-](?:token|secret|password|passwd|api[_-]key|access[_-]key|private[_-]key)";

/// A name, then its separator, then where its value starts: the value
/// itself is cut by [`value_end`].
fn assignment() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(&format!(
            r#"(?i)(?:^|[^a-z0-9_-])(?P<name>{NAME})(?:\\?["']|\])?(?:[ \t]*(?:=>|:=|=|:)[ \t]*|[ \t]+)(?P<quote>\\?["'])?"#
        ))
        .expect("the assignment pattern is valid")
    })
}

/// A `Name : NAME` line followed by a `Value : v` line (PowerShell's
/// `Format-List`).
fn listed() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(&format!(
            r"(?i)(?:^|[^a-z0-9_-])(?P<name>{NAME})[ \t]*\r?\n[ \t]*value[ \t]*:[ \t]*"
        ))
        .expect("the list pattern is valid")
    })
}

fn credential_name() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(&format!(r"(?i)^{NAME}$")).expect("the name pattern is valid"))
}

fn ansi() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])")
            .expect("the ANSI pattern is valid")
    })
}

/// Whether `name` is credential-named (see the module docs).
pub fn is_credential_name(name: &str) -> bool {
    credential_name().is_match(name.trim_start_matches('-'))
}

/// `text` without terminal control sequences.
fn without_ansi(text: &str) -> Cow<'_, str> {
    if text.contains('\x1b') {
        ansi().replace_all(text, "")
    } else {
        Cow::Borrowed(text)
    }
}

/// Where the value that starts at `start` of `text` ends.
fn value_end(text: &str, start: usize, quote: &str) -> usize {
    let rest = &text[start..];
    let length = if quote.is_empty() {
        rest.find(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';' | '}' | ')' | '\\')
        })
        .unwrap_or(rest.len())
    } else {
        // The closing quote, escaped as the opening one was.
        let closing = quote;
        rest.find(closing)
            .into_iter()
            .chain(rest.find(['\n', '\r']))
            .min()
            .unwrap_or(rest.len())
    };
    start + length
}

/// The value spans `text` assigns to credential-named names.
fn spans(text: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for regex in [assignment(), listed()] {
        for captures in regex.captures_iter(text) {
            let whole = captures.get(0).expect("a match has a whole");
            let quote = captures.name("quote").map_or("", |quote| quote.as_str());
            let end = value_end(text, whole.end(), quote);
            if end > whole.end() && &text[whole.end()..end] != WITHHELD {
                found.push((whole.end(), end));
            }
        }
    }
    found.sort();
    found
}

/// Replaces credential values in texts: by name, then every value it has
/// learned, wherever it appears.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// Longest first, so that a value inside another is not replaced first.
    values: Vec<String>,
}

impl Redactor {
    /// Learns every value `text` assigns to a credential-named name.
    pub fn learn_text(&mut self, text: &str) {
        let text = without_ansi(text);
        for (start, end) in spans(&text) {
            self.learn_value(&text[start..end]);
        }
    }

    /// Learns every value `value` holds under a credential-named key, and
    /// every value its strings assign by name.
    pub fn learn_json(&mut self, value: &Value) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    match value {
                        Value::String(text) if is_credential_name(key) => self.learn_value(text),
                        Value::Number(number) if is_credential_name(key) => {
                            self.learn_value(&number.to_string())
                        }
                        other => self.learn_json(other),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| self.learn_json(item)),
            Value::String(text) => self.learn_text(text),
            _ => {}
        }
    }

    /// Learns `value` itself, when it is long enough to be replaced alone.
    pub fn learn_value(&mut self, value: &str) {
        let value = value.trim();
        if value.chars().count() >= MIN_LEARNED
            && value != WITHHELD
            && !self.values.iter().any(|v| v == value)
        {
            self.values.push(value.to_owned());
            self.values
                .sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        }
    }

    /// `text` with every credential value replaced by [`WITHHELD`].
    pub fn text(&self, text: &str) -> String {
        let text = without_ansi(text);
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        for (start, end) in spans(&text) {
            if start < copied {
                continue;
            }
            out.push_str(&text[copied..start]);
            out.push_str(WITHHELD);
            copied = end;
        }
        out.push_str(&text[copied..]);
        for value in &self.values {
            if out.contains(value.as_str()) {
                out = out.replace(value.as_str(), WITHHELD);
            }
        }
        out
    }

    /// `value` with every string replaced as [`Self::text`] does, and the
    /// value of every credential-named key replaced by [`WITHHELD`].
    pub fn json(&self, value: Value) -> Value {
        match value {
            Value::Object(fields) => Value::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| {
                        let value = if is_credential_name(&key)
                            && !matches!(value, Value::Null | Value::Bool(_))
                            && !matches!(&value, Value::String(text) if text.is_empty())
                        {
                            Value::String(WITHHELD.to_owned())
                        } else {
                            self.json(value)
                        };
                        (self.text(&key), value)
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(|v| self.json(v)).collect()),
            Value::String(string) => Value::String(self.text(&string)),
            other => other,
        }
    }
}

/// `text` with every value assigned to a credential-named name replaced
/// (the first pass alone).
pub fn text(text: &str) -> Cow<'_, str> {
    let redacted = Redactor::default().text(text);
    if redacted == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(redacted)
    }
}

/// `value` as [`Redactor::json`] gives it, from the first pass alone.
pub fn json(value: Value) -> Value {
    Redactor::default().json(value)
}

/// The values of the credential-named variables in this process's own
/// environment, to be replaced wherever they appear. They are only ever
/// compared with text, never printed or stored.
pub fn environment_values() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            let value = value.into_string().ok()?;
            (is_credential_name(&name) && value.trim().chars().count() >= MIN_LEARNED)
                .then_some(value)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A value joined at run time, so that no credential-shaped string is in
    /// the source.
    fn value() -> String {
        ["0f1e2d3c", "-4b5a-", "6978-8796-", "a5b4c3d2e1f0"].concat()
    }

    fn assert_withheld(input: &str) {
        let redacted = Redactor::default().text(input);
        assert!(!redacted.contains(&value()), "{input:?} -> {redacted:?}");
        assert!(redacted.contains(WITHHELD), "{input:?} -> {redacted:?}");
        // Replacing again changes nothing.
        assert_eq!(Redactor::default().text(&redacted), redacted, "{input:?}");
    }

    #[test]
    fn shell_assignments_lose_their_values() {
        let v = value();
        for input in [
            format!("HOME=/h\nEXAMPLE_SESSION_TOKEN={v}\nPATH=/bin\n"),
            format!("export APP_SECRET=\"{v}\"; ls"),
            format!("declare -x db_password='{v} x'"),
            format!("build_token: {v}\r\n"),
            format!("A_TOKEN={v} B_SECRET={v}"),
            format!("SESSION_TOKEN := {v}"),
        ] {
            assert_withheld(&input);
        }
        assert_eq!(
            text(&format!("A_TOKEN={v} PATH=/bin")),
            format!("A_TOKEN={WITHHELD} PATH=/bin")
        );
    }

    #[test]
    fn structured_dumps_lose_their_values() {
        let v = value();
        for input in [
            format!("{{\"SERVICE_API_KEY\": \"{v}\", \"n\": 1}}"),
            // JSON inside a JSON string.
            format!("{{\\\"SERVICE_API_KEY\\\":\\\"{v}\\\"}}"),
            // Ruby, Perl and PHP.
            format!("{{\"EXAMPLE_TOKEN\"=>\"{v}\"}}"),
            format!("'EXAMPLE_TOKEN' => '{v}',"),
            format!("    [EXAMPLE_TOKEN] => {v}\n"),
        ] {
            assert_withheld(&input);
        }
    }

    #[test]
    fn table_and_list_dumps_lose_their_values() {
        let v = value();
        for input in [
            format!("Name                           Value\n----                           -----\nEXAMPLE_TOKEN                  {v}\nPATH  /bin\n"),
            format!("Name  : EXAMPLE_TOKEN\nValue : {v}\n\nName  : PATH\nValue : /bin\n"),
        ] {
            assert_withheld(&input);
        }
    }

    #[test]
    fn options_hyphenated_names_and_colour_lose_their_values() {
        let v = value();
        for input in [
            format!("tool --session_token {v} --verbose"),
            format!("tool --session-token={v}"),
            format!("X-Session-Token: {v}\r\n"),
            format!("EXAMPLE_\x1b[01;31m\x1b[KTOKEN\x1b[m\x1b[K={v}\n"),
        ] {
            assert_withheld(&input);
        }
    }

    /// A value found by name anywhere is replaced wherever else it appears,
    /// a value printed alone included.
    #[test]
    fn a_learned_value_is_replaced_wherever_it_appears() {
        let v = value();
        let mut redactor = Redactor::default();
        redactor.learn_text(&format!("EXAMPLE_TOKEN={v}"));
        assert_eq!(
            redactor.text(&format!("$ echo $EXAMPLE_TOKEN\n{v}\n")),
            format!("$ echo $EXAMPLE_TOKEN\n{WITHHELD}\n")
        );
        let mut from_json = Redactor::default();
        from_json.learn_json(&json!({"Env": {"DEPLOY_SECRET": v}}));
        assert_eq!(
            from_json.text(&format!("using {v}")),
            format!("using {WITHHELD}")
        );
        // Short values are not learned.
        let mut short = Redactor::default();
        short.learn_text("X_TOKEN=abc");
        assert_eq!(short.text("abc"), "abc");
    }

    #[test]
    fn other_names_and_references_are_left_alone() {
        let v = value();
        for input in [
            format!("PATH={v}"),
            format!("X_TOKENS={v}"),
            format!("TOKENIZER_PATH={v}"),
            "echo $EXAMPLE_TOKEN".to_owned(),
            "EXAMPLE_TOKEN=".to_owned(),
            "no assignment here".to_owned(),
        ] {
            assert_eq!(text(&input), input, "{input:?}");
        }
    }

    #[test]
    fn tool_arguments_lose_credential_values_by_key_and_in_text() {
        let v = value();
        let arguments = json!({
            "CommandLine": format!("EXAMPLE_TOKEN={v} ./run"),
            "Env": {"DEPLOY_SECRET": v, "PLAIN": "kept", "EMPTY_TOKEN": "", "N_TOKEN": 7, "x-api-key": v},
        });
        assert_eq!(
            json(arguments),
            json!({
                "CommandLine": format!("EXAMPLE_TOKEN={WITHHELD} ./run"),
                "Env": {"DEPLOY_SECRET": WITHHELD, "PLAIN": "kept", "EMPTY_TOKEN": "", "N_TOKEN": WITHHELD, "x-api-key": WITHHELD},
            })
        );
    }

    /// The shared scrubber finds such a value where it is assigned, but not
    /// where it is printed alone, which is why the planner learns it first.
    #[test]
    fn the_shared_scrubber_alone_keeps_a_value_printed_alone() {
        let v = value();
        let assigned = format!("EXAMPLE_SESSION_TOKEN={v}");
        let scrubbed = crate::privacy::scrub(&assigned).unwrap();
        assert!(!scrubbed.contains(&v), "{scrubbed}");
        // What the planner replaced, scrubbed again by the seal.
        let sealed = crate::privacy::scrub(&text(&assigned)).unwrap();
        assert!(!sealed.contains(&v), "{sealed}");
        let alone = format!("$ echo $EXAMPLE_SESSION_TOKEN\n{v}\n");
        let scrubbed = crate::privacy::scrub(&alone).unwrap();
        assert!(scrubbed.contains(&v), "{scrubbed}");
        let mut redactor = Redactor::default();
        redactor.learn_text(&assigned);
        assert!(!redactor.text(&alone).contains(&v));
    }
}
