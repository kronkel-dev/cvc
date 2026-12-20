//! Environment values of credential-named variables are not recorded.
//!
//! An agent's shell carries the environment it was started with, and a
//! command that prints its environment (`env`, `export -p`, a script that
//! dumps `process.env`) puts every value into the command's output, which
//! the transcript keeps. The shared scrubber finds a value by the shape of a
//! known credential, or after a key that is exactly `token`, `secret`,
//! `password` and the like; a variable whose name only ends in one of them
//! (`<SOMETHING>_TOKEN=<value>`) holds a value of no known shape and is not
//! one it finds.
//!
//! So before the seal scrubs anything, the planner replaces the value of
//! every assignment to such a name, in every text it records (the stimulus,
//! the response, the reasoning, tool arguments): `NAME=value`,
//! `NAME="value"`, `NAME: value` and `"NAME": "value"`, where `NAME` ends in
//! `_TOKEN`, `_SECRET`, `_PASSWORD`, `_PASSWD`, `_API_KEY`, `_ACCESS_KEY` or
//! `_PRIVATE_KEY`, in any letter case. The name and the punctuation stay, so
//! that what the command did can still be read; the value becomes
//! [`WITHHELD`]. A tool argument object's key of that form has its value
//! replaced the same way. This errs towards replacing too much: any text
//! that looks like such an assignment loses its value.
use regex::Regex;
use serde_json::Value;
use std::borrow::Cow;
use std::sync::OnceLock;

/// What stands in for a value that is not recorded. It has no white space,
/// quote or separator in it, so replacing again leaves it as it is.
pub const WITHHELD: &str = "[cvc:credential-value-not-recorded]";

/// The suffixes, after an underscore, that make a name credential-named.
const SUFFIXES: &str = "token|secret|password|passwd|api_key|access_key|private_key";

fn assignment() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(&format!(
            r#"(?i)\b[a-z0-9_]*_(?:{SUFFIXES})["']?[ \t]*[=:][ \t]*(?P<quote>["']?)"#
        ))
        .expect("the assignment pattern is valid")
    })
}

fn credential_name() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(&format!(r"(?i)^[a-z0-9_]*_(?:{SUFFIXES})$")).expect("the name pattern is valid")
    })
}

/// Whether `name` is credential-named (see the module docs).
pub fn is_credential_name(name: &str) -> bool {
    credential_name().is_match(name)
}

/// `text` with the value of every assignment to a credential-named variable
/// replaced by [`WITHHELD`].
pub fn text(text: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    for found in assignment().captures_iter(text) {
        let whole = found.get(0).expect("a match has a whole");
        // The name must end where the suffix does: `X_TOKENS=` is not one.
        let quote = found.name("quote").map_or("", |quote| quote.as_str());
        let start = whole.end();
        if start < copied {
            continue;
        }
        let rest = &text[start..];
        let length = match quote.chars().next() {
            Some(quote) => rest.find([quote, '\n', '\r']).unwrap_or(rest.len()),
            None => rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';' | '}' | ')')
                })
                .unwrap_or(rest.len()),
        };
        if length == 0 || &rest[..length] == WITHHELD {
            continue;
        }
        out.push_str(&text[copied..start]);
        out.push_str(WITHHELD);
        copied = start + length;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// `value` with every string redacted as [`text`] does, and the value of
/// every object key that is credential-named replaced by [`WITHHELD`], at
/// any depth.
pub fn json(value: Value) -> Value {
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
                        json(value)
                    };
                    (key, value)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(json).collect()),
        Value::String(string) => Value::String(text(&string).into_owned()),
        other => other,
    }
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

    #[test]
    fn assignments_to_credential_named_variables_lose_their_values() {
        let v = value();
        for (input, expected) in [
            (
                format!("HOME=/h\nEXAMPLE_SESSION_TOKEN={v}\nPATH=/bin\n"),
                format!("HOME=/h\nEXAMPLE_SESSION_TOKEN={WITHHELD}\nPATH=/bin\n"),
            ),
            (
                format!("export APP_SECRET=\"{v}\"; ls"),
                format!("export APP_SECRET=\"{WITHHELD}\"; ls"),
            ),
            (
                format!("declare -x db_password='{v} x'"),
                format!("declare -x db_password='{WITHHELD}'"),
            ),
            (
                format!("{{\"SERVICE_API_KEY\": \"{v}\", \"n\": 1}}"),
                format!("{{\"SERVICE_API_KEY\": \"{WITHHELD}\", \"n\": 1}}"),
            ),
            (
                format!("build_token: {v}\r\n"),
                format!("build_token: {WITHHELD}\r\n"),
            ),
            (
                format!("A_TOKEN={v} B_SECRET={v}"),
                format!("A_TOKEN={WITHHELD} B_SECRET={WITHHELD}"),
            ),
        ] {
            assert_eq!(text(&input), expected, "{input:?}");
            // Replacing again changes nothing.
            assert_eq!(text(&expected), expected);
        }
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
            "Env": {"DEPLOY_SECRET": v, "PLAIN": "kept", "EMPTY_TOKEN": "", "N_TOKEN": 7},
        });
        assert_eq!(
            json(arguments),
            json!({
                "CommandLine": format!("EXAMPLE_TOKEN={WITHHELD} ./run"),
                "Env": {"DEPLOY_SECRET": WITHHELD, "PLAIN": "kept", "EMPTY_TOKEN": "", "N_TOKEN": WITHHELD},
            })
        );
    }

    /// The shared scrubber does not find these by itself, which is why the
    /// planner replaces them first.
    #[test]
    fn the_shared_scrubber_alone_keeps_such_a_value() {
        let input = format!("EXAMPLE_SESSION_TOKEN={}", value());
        let scrubbed = crate::privacy::scrub(&input).unwrap();
        assert!(scrubbed.contains(&value()), "{scrubbed}");
        assert!(!text(&input).contains(&value()));
    }
}
