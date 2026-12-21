//! The `secret_assignment` detector and the credential-key rule of the JSON
//! scrub: a value assigned to a name that holds a credential is redacted
//! whatever comes before the credential word in the name (`DB_PASSWORD`,
//! `service.token`, `githubToken`, `--api-key`), in every form an assignment is
//! written in, and ordinary prose about tokens and passwords is left alone.
//!
//! Every value is joined at run time from parts that are no secret's shape, so
//! that no committed file holds one (see `fixtures/README.md`).

use cvc_core::privacy::{scrub, scrub_json, validate_sanitized_json, PreparedPolicy};
use regex::Regex;

const MARKER: &str = "[CVC_REDACTED:v1:secret_assignment:";

/// A value of no known shape, `length` characters long.
fn value(length: usize) -> String {
    ["q7Lm", "x2Rp", "9vTn", "k4Wd"].concat().repeat(4)[..length].to_owned()
}

/// Names that hold a credential and have something before the credential
/// word, with each separator and in each case.
const NAMES: &[&str] = &[
    "SERVICE_TOKEN",
    "DB_PASSWORD",
    "X_SECRET",
    "db.password",
    "service-token",
    "githubToken",
    "Client_Secret",
    "MYSQL_PWD",
    "smtp_passwd",
    "OPENAI_API_KEY",
    "openai.apikey",
    "x-api-key",
    "AWS_SECRET_ACCESS_KEY",
    "storage_access_key",
    "SSH_PRIVATE_KEY",
    "DJANGO_SECRET_KEY",
    "GCP_CREDENTIALS",
    "service.credential",
    "BASIC_AUTH",
    "proxy-authorization",
    "key_passphrase",
    "X-Api-Token",
];

fn assert_redacted(text: &str, secret: &str) -> String {
    let scrubbed = scrub(text).unwrap();
    assert!(!scrubbed.contains(secret), "{text:?} -> {scrubbed:?}");
    // `proxy-authorization: …` is the `authorization` detector's.
    assert!(
        scrubbed.contains("[CVC_REDACTED:v1:"),
        "{text:?} -> {scrubbed:?}"
    );
    // Scrubbing again changes nothing.
    assert_eq!(scrub(&scrubbed).unwrap(), scrubbed, "{text:?}");
    scrubbed
}

#[test]
fn a_prefixed_credential_name_is_redacted_in_every_assignment_form() {
    let secret = value(12);
    for name in NAMES {
        let flag = name.to_ascii_lowercase().replace(['_', '.'], "-");
        let forms = [
            format!("{name}={secret}"),
            format!("{name} = {secret}"),
            format!("{name}: {secret}"),
            format!("{name}:{secret}"),
            format!("{name} := {secret}"),
            format!("{name} => {secret}"),
            format!(r#""{name}"=>"{secret}""#),
            format!(r#":{name} => "{secret}""#),
            format!("[{name}] => {secret}"),
            format!("    [{name}] => {secret}\n    [next] => 1"),
            format!("['{name}'] => '{secret}'"),
            format!(r#"{name}="{secret}""#),
            format!("{name}='{secret}'"),
            format!(r#""{name}": "{secret}""#),
            format!(r#"{{"{name}":"{secret}","other":1}}"#),
            format!("'{name}': '{secret}'"),
            format!("{name}:\n  {secret}"),
            format!("export {name}={secret}"),
            format!(r#"export {name}="{secret}""#),
            format!("--{flag}={secret}"),
            format!("--{flag} {secret}"),
            format!(r#"--{flag} "{secret}""#),
            format!("https://example.invalid/cb?{name}={secret}&state=1"),
            // JSON text inside a JSON string, as a tool's output often is.
            format!(r#"{{\"{name}\": \"{secret}\"}}"#),
        ];
        for text in &forms {
            assert_redacted(text, &secret);
        }
    }
}

#[test]
fn the_text_around_an_assignment_is_kept() {
    let secret = value(16);
    let scrubbed = assert_redacted(
        &format!("run export SERVICE_TOKEN={secret} and then deploy"),
        &secret,
    );
    assert!(scrubbed.starts_with("run export [CVC_REDACTED:v1:secret_assignment:"));
    assert!(scrubbed.ends_with("] and then deploy"), "{scrubbed}");
    let scrubbed = assert_redacted(&format!("cli login --api-key {secret} --verbose"), &secret);
    assert!(scrubbed.starts_with("cli login --[CVC_REDACTED:v1:secret_assignment:"));
    assert!(scrubbed.ends_with("] --verbose"), "{scrubbed}");
}

#[test]
fn a_quoted_value_with_spaces_is_redacted_whole() {
    let words = ["correct", "horse", "battery", "staple"];
    let phrase = words.join(" ");
    for text in [
        format!(r#"DB_PASSWORD="{phrase}""#),
        format!(r#""db_password": "{phrase}""#),
        format!("--db-password '{phrase}'"),
    ] {
        let scrubbed = assert_redacted(&text, &phrase);
        for word in words {
            assert!(!scrubbed.contains(word), "{text:?} -> {scrubbed:?}");
        }
    }
}

#[test]
fn the_minimum_value_length_is_kept() {
    for name in ["SERVICE_TOKEN", "DB_PASSWORD", "token", "password"] {
        let short = format!("{name}={}", value(7));
        assert_eq!(scrub(&short).unwrap(), short);
        let flag = format!(
            "--{} {}",
            name.to_ascii_lowercase().replace('_', "-"),
            value(7)
        );
        assert_eq!(scrub(&flag).unwrap(), flag);
        assert_redacted(&format!("{name}={}", value(8)), &value(8));
    }
}

#[test]
fn the_unprefixed_names_are_still_redacted() {
    let secret = value(10);
    for name in [
        "secret", "password", "token", "api_key", "api-key", "apikey",
    ] {
        assert_redacted(&format!("{name}={secret}"), &secret);
        assert_redacted(&format!("{name}: {secret}"), &secret);
    }
}

#[test]
fn prose_about_credentials_is_left_alone() {
    for text in [
        "the token is valid",
        "The service token is valid for an hour.",
        "Rotate the DB_PASSWORD before the release, then restart.",
        "Set SERVICE_TOKEN in the environment and restart the worker.",
        "the password field is required for every account",
        "Pass the API key as an argument, never in a file.",
        "max_tokens=128000000",
        "TOKEN_COUNT=123456789",
        "tokenizer=whitespace-and-punctuation",
        "author: someone-else-entirely",
        "authored=yesterday-afternoon",
        "credentials_file=/etc/service/credentials.json",
        "--token-file /var/run/service/token",
        "--no-auth --verbose-logging",
        "--password-stdin < password.txt",
        "self.token_count = 1234567890",
    ] {
        assert_eq!(scrub(text).unwrap(), text, "{text:?}");
    }
}

#[test]
fn markers_written_by_other_detectors_stay_whole() {
    // Marker kinds such as `github_token` and `aws_access_key` end in a
    // credential word, and a marker's id follows a colon. A marker the scrub
    // writes is never read as an assignment, by the same scrub or a later one.
    let github = ["gh", "p_", &"A1b2C3d4E5".repeat(4)[..36]].concat();
    let aws = ["AK", "IA", "ABCDEFGHIJKLMNOP"].concat();
    let slack = ["xo", "xb-", "1234567890-abcdefghij"].concat();
    let whole = Regex::new(
        r"^\[CVC_REDACTED:v1:[a-z_]+:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\]$",
    )
    .unwrap();
    for (secret, kind) in [
        (&github, "github_token"),
        (&aws, "aws_access_key"),
        (&slack, "slack_token"),
    ] {
        let scrubbed = scrub(secret).unwrap();
        assert!(whole.is_match(&scrubbed), "{scrubbed}");
        assert!(scrubbed.contains(&format!(":{kind}:")), "{scrubbed}");
        assert_eq!(scrub(&scrubbed).unwrap(), scrubbed);
        // After a name, the secret is gone and every marker is whole.
        let scrubbed = scrub(&format!("SERVICE_TOKEN={secret} next")).unwrap();
        assert!(!scrubbed.contains(secret.as_str()), "{scrubbed}");
        let (head, tail) = scrubbed.split_at(scrubbed.find(' ').unwrap());
        assert_eq!(tail, " next");
        assert!(
            whole.is_match(head) || whole.is_match(&head["SERVICE_TOKEN=".len()..]),
            "{scrubbed}"
        );
        assert_eq!(scrub(&scrubbed).unwrap(), scrubbed);
    }
}

#[test]
fn a_marker_after_a_name_is_not_rewritten_by_a_later_scrub() {
    let marker = scrub(&["gh", "p_", &"A1b2C3d4E5".repeat(4)[..36]].concat()).unwrap();
    // Enough markers that a staged one is eight characters or more.
    let text = (0..150)
        .map(|_| format!("token={marker}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(scrub(&text).unwrap(), text);
}

#[test]
fn json_values_under_prefixed_credential_keys_are_replaced() {
    let secret = value(9);
    let input = serde_json::json!({
        "DB_PASSWORD": "plain words only",
        "serviceToken": secret,
        "nested": {"X-Api-Key": secret, "client_secret": [secret]},
        "GCP_CREDENTIALS": {"inner": secret},
        "basic_auth": secret,
        "AWS_SECRET_ACCESS_KEY": secret,
        "max_tokens": "4096",
        "input_tokens": "1234567890",
        "author": "someone-else",
        "tokenizer": "words",
    })
    .to_string();
    for scrubbed in [
        scrub_json(&input).unwrap(),
        PreparedPolicy::built_ins_only().scrub_json(&input).unwrap(),
    ] {
        assert!(!scrubbed.contains(&secret), "{scrubbed}");
        assert!(!scrubbed.contains("plain words only"), "{scrubbed}");
        let parsed: serde_json::Value = serde_json::from_str(&scrubbed).unwrap();
        for key in [
            "DB_PASSWORD",
            "serviceToken",
            "basic_auth",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(
                parsed[key].as_str().unwrap().starts_with(MARKER),
                "{key}: {scrubbed}"
            );
        }
        assert!(parsed["nested"]["X-Api-Key"]
            .as_str()
            .unwrap()
            .starts_with(MARKER));
        assert!(parsed["nested"]["client_secret"][0]
            .as_str()
            .unwrap()
            .starts_with(MARKER));
        assert!(parsed["GCP_CREDENTIALS"]["inner"]
            .as_str()
            .unwrap()
            .starts_with(MARKER));
        assert_eq!(parsed["max_tokens"], "4096");
        assert_eq!(parsed["input_tokens"], "1234567890");
        assert_eq!(parsed["author"], "someone-else");
        assert_eq!(parsed["tokenizer"], "words");
        validate_sanitized_json(&scrubbed).unwrap();
    }
    assert!(validate_sanitized_json(&input).is_err());
}

/// Terminal colour codes as `grep --color` and `ls --color` print them.
fn colour(text: &str) -> String {
    format!("\u{1b}[01;31m\u{1b}[K{text}\u{1b}[m\u{1b}[K")
}

#[test]
fn colour_codes_in_or_around_a_name_do_not_hide_an_assignment() {
    let secret = value(12);
    for text in [
        // Around the whole name, and the value in another colour.
        format!("{}={}", colour("DB_PASSWORD"), colour(&secret)),
        // Inside the name, as a search for `pass` colours it.
        format!("DB_{}WORD={secret}", colour("PASS")),
        format!("SERVICE_TO{}KEN: {secret}", colour("")),
        // Between the name and its value.
        format!("export SERVICE_TOKEN\u{1b}[0m=\u{1b}[32m{secret}\u{1b}[0m"),
        format!("--api-{} {secret}", colour("key")),
        format!(r#""{}": "{secret}""#, colour("client_secret")),
    ] {
        assert_redacted(&text, &secret);
    }
    // The codes before and after an assignment are kept.
    let text = format!("\u{1b}[1mstep\u{1b}[0m DB_PASSWORD={secret}\u{1b}[0m done");
    let scrubbed = assert_redacted(&text, &secret);
    assert!(scrubbed.starts_with("\u{1b}[1mstep\u{1b}[0m [CVC_REDACTED:v1:secret_assignment:"));
    assert!(scrubbed.ends_with("]\u{1b}[0m done"), "{scrubbed:?}");
    // Coloured text with no secret is left as it is.
    for text in [
        colour("error: the token is valid"),
        format!("{} is set", colour("DB_PASSWORD")),
        format!("{}  {}", colour("SERVICE_TOKEN"), colour("short")),
    ] {
        assert_eq!(scrub(&text).unwrap(), text, "{text:?}");
    }
}

#[test]
fn a_powershell_environment_table_row_is_redacted() {
    let secret = value(14);
    for newline in ["\n", "\r\n"] {
        let table = [
            "",
            "Name                           Value",
            "----                           -----",
            "ComputerName                   build-agent-7",
            &format!("DB_PASSWORD                    {secret}"),
            &format!("  SERVICE_TOKEN                {secret}   "),
            "TEMP                           C:\\Windows\\Temp",
            "",
        ]
        .join(newline);
        let scrubbed = assert_redacted(&table, &secret);
        assert_eq!(scrubbed.matches(MARKER).count(), 2, "{scrubbed:?}");
        for kept in [
            "Name                           Value",
            "ComputerName                   build-agent-7",
            "TEMP                           C:\\Windows\\Temp",
        ] {
            assert!(
                scrubbed.contains(&format!("{kept}{newline}")),
                "{scrubbed:?}"
            );
        }
        assert_eq!(scrubbed.matches(newline).count(), 7, "{scrubbed:?}");
    }
}

#[test]
fn a_powershell_format_list_entry_is_redacted() {
    let secret = value(14);
    for newline in ["\n", "\r\n"] {
        let list = [
            "",
            "Name  : ComputerName",
            "Value : build-agent-7",
            "",
            "Name  : DB_PASSWORD",
            &format!("Value : {secret}"),
            "",
            "Key   : serviceToken",
            &format!("Value : {secret}"),
            "",
        ]
        .join(newline);
        let scrubbed = assert_redacted(&list, &secret);
        assert_eq!(scrubbed.matches(MARKER).count(), 2, "{scrubbed:?}");
        assert!(scrubbed.contains("Name  : ComputerName"), "{scrubbed:?}");
        assert!(scrubbed.contains("Value : build-agent-7"), "{scrubbed:?}");
    }
    // A short value, and a value under another name, are kept.
    for text in [
        "Name  : DB_PASSWORD\nValue : short",
        "Name  : HOME_DIRECTORY\nValue : C:\\Users\\Public",
    ] {
        assert_eq!(scrub(text).unwrap(), text, "{text:?}");
    }
}

#[test]
fn escaped_json_inside_json_is_redacted() {
    let secret = value(11);
    let inner = serde_json::json!({ "DB_PASSWORD": secret, "X-Api-Token": secret }).to_string();
    let outer = serde_json::json!({ "output": inner }).to_string();
    assert!(outer.contains(r#"{\"DB_PASSWORD\":\""#), "{outer}");
    // As JSON, and as text that is not JSON.
    for scrubbed in [scrub_json(&outer).unwrap(), scrub(&outer).unwrap()] {
        assert!(!scrubbed.contains(&secret), "{scrubbed}");
        serde_json::from_str::<serde_json::Value>(&scrubbed).unwrap();
    }
}

#[test]
fn table_and_list_shapes_in_prose_and_code_are_left_alone() {
    for text in [
        "Credentials  are rotated every ninety days.",
        "password  reset was requested",
        "    AuthToken   string `json:\"auth_token\"`",
        "Name  : DB_PASSWORD\nType  : String",
        r#""max_tokens" => 128000000"#,
        "[token_count] => 1234567890",
        "the token => is valid",
        // Usage texts.
        "      --api-key <API_KEY>      The key to sign in with",
        "      --service-token [SERVICE_TOKEN]",
        "  auth        Sign in and out of the service",
    ] {
        assert_eq!(scrub(text).unwrap(), text, "{text:?}");
    }
}
