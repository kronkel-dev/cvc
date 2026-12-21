//! The Antigravity transcript parser and planner (public issue 202), against
//! the synthetic fixtures in `fixtures/antigravity/` (see its README for
//! where their shapes come from). Each scenario's plan is pinned by a golden,
//! `<scenario>.plan.json` beside it; `CVC_UPDATE_GOLDENS=1` rewrites them.
use cvc_core::antigravity::redact::WITHHELD;
use cvc_core::antigravity::transcript::Encoding;
use cvc_core::antigravity::{self, AntigravityError, TranscriptWindow};
use cvc_core::harness::candidate::{
    CaptureCandidate, ConversationRole, Finality, PartKind, Plan, PlanInput,
};
use cvc_core::harness::cursor::JsonlCursor;
use cvc_core::harness::HarnessId;
use cvc_core::models::ToolStatus;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// The worktree every fixture is planned against. The planner reads no
/// file, so it need not exist.
const ROOT: &str = "/fixture/worktree";
const AGY_DATA: &str = "/fixture/agy-data";
/// What `__COMMIT_SHORT__` becomes.
const COMMIT: &str = "abc1234";
const CONVERSATION: &str = "antigravity:00000000-0000-4000-8000-000000000001";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/antigravity")
}

fn record(scenario: &str) -> Vec<u8> {
    fs::read_to_string(fixtures().join(scenario))
        .unwrap()
        .replace("__WORKTREE__", ROOT)
        .replace("__AGY_DATA__", AGY_DATA)
        .replace("__COMMIT_SHORT__", COMMIT)
        .into_bytes()
}

fn role_of(scenario: &str) -> ConversationRole {
    if scenario.contains(".child.") {
        ConversationRole::Subagent
    } else {
        ConversationRole::Root
    }
}

fn input(finality: Finality, role: ConversationRole) -> PlanInput<'static> {
    PlanInput {
        harness: HarnessId::Antigravity,
        conversation_id: CONVERSATION,
        worktree_root: Path::new(ROOT),
        finality,
        role,
        own_history_start: None,
    }
}

fn window(bytes: &[u8], start: u64, from: &JsonlCursor, encoding: Encoding) -> TranscriptWindow {
    TranscriptWindow::parse(bytes, start, from, encoding, false).unwrap()
}

fn plan_whole(bytes: &[u8], finality: Finality, role: ConversationRole) -> Plan<JsonlCursor> {
    antigravity::plan(
        &window(bytes, 0, &JsonlCursor::start("transcript"), Encoding::Full),
        &input(finality, role),
    )
}

fn candidate_json(c: &CaptureCandidate) -> Value {
    json!({
        "key": c.key,
        "id": c.id.to_string(),
        "parent": c.parent.as_ref().map(ToString::to_string),
        "timestamp": c.timestamp.to_rfc3339(),
        "author": format!("{:?}", c.author),
        "stimulus": c.stimulus.iter().map(|p| json!({
            "kind": p.kind.shape_name(),
            "name": p.name,
            "is_error": p.is_error,
            "text": p.text,
        })).collect::<Vec<_>>(),
        "model": c.model_name,
        "reasoning": c.reasoning.as_ref().map(|r| json!({
            "kind": format!("{:?}", r.kind),
            "text": r.text,
        })),
        "response": c.response,
        "tools": c.tools.iter().map(|t| json!({
            "protocol": t.protocol.as_str(),
            "name": t.name,
            "arguments": t.arguments,
            "status": format!("{:?}", t.status),
        })).collect::<Vec<_>>(),
        "context": c.context.iter().map(|i| i.file_path.clone()).collect::<Vec<_>>(),
        "commit_candidates": c.commit_candidates,
        "unrecorded": c.unrecorded,
        "start": format!("{:?}", c.start),
    })
}

/// The plan as a canonical document, for the goldens.
fn render(plan: &Plan<JsonlCursor>) -> Value {
    json!({
        "candidates": plan.candidates.iter().map(candidate_json).collect::<Vec<_>>(),
        "pending": plan.pending,
        "resume": {
            "byte_offset": plan.resume.byte_offset,
            "carry_extra": plan.resume.carry.extra,
        },
        "first_prompt": plan.first_prompt,
        "drift": {
            "placeholders": plan.drift.placeholders,
            "skipped": plan.drift.skipped,
            "malformed_lines": plan.drift.malformed_lines,
        },
    })
}

fn check_golden(scenario: &str, plan: &Plan<JsonlCursor>) {
    let path = fixtures().join(scenario.replace(".jsonl", ".plan.json"));
    let actual = serde_json::to_string_pretty(&render(plan)).unwrap() + "\n";
    if std::env::var("CVC_UPDATE_GOLDENS").is_ok_and(|value| value == "1") {
        fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "golden {} cannot be read ({error}); run with CVC_UPDATE_GOLDENS=1 to record it",
            path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "the plan of {scenario} changed; if that is intended, run with CVC_UPDATE_GOLDENS=1 and review the diff"
    );
}

const SCENARIOS: &[&str] = &[
    "v1.6.1/simple.transcript_full.jsonl",
    "v1.6.1/tool-commit.transcript_full.jsonl",
    "v1.6.1/subagent-background.parent.transcript_full.jsonl",
    "v1.6.1/subagent-background.child.transcript_full.jsonl",
    "v1.6.1/branch-subagent-commit.parent.transcript_full.jsonl",
    "v1.6.1/branch-subagent-commit.child.transcript_full.jsonl",
    "v1.6.1/worktree-user-hooks.transcript_full.jsonl",
    "v1.6.1/unknown-step.transcript_full.jsonl",
];

#[test]
fn every_scenario_plans_as_its_golden() {
    for scenario in SCENARIOS {
        let bytes = record(scenario);
        check_golden(
            scenario,
            &plan_whole(&bytes, Finality::Final, role_of(scenario)),
        );
    }
}

/// Harness context never reaches a candidate, whatever the scenario.
#[test]
fn harness_context_never_reaches_a_candidate() {
    for scenario in SCENARIOS {
        let rendered = render(&plan_whole(
            &record(scenario),
            Finality::Final,
            role_of(scenario),
        ))
        .to_string();
        for forbidden in [
            "ADDITIONAL_METADATA",
            "The current local time",
            "USER_SETTINGS_CHANGE",
            "Model Selection",
            "Created At:",
            "Completed At:",
            "input_tokens",
            "not actually sent by the user",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "{scenario}: {forbidden:?} reached the plan"
            );
        }
    }
}

#[test]
fn a_tool_response_pairs_results_by_order_and_takes_status_from_exit_codes() {
    let plan = plan_whole(
        &record("v1.6.1/tool-commit.transcript_full.jsonl"),
        Finality::Final,
        ConversationRole::Root,
    );
    let c = &plan.candidates;
    assert_eq!(c.len(), 5);
    assert_eq!(c[0].key.split(':').nth(1), Some("1"));
    assert!(c[0].key.starts_with("step:1:") && c[0].key.len() == "step:1:".len() + 8);
    // The person's prompt, alone: the harness context is counted.
    assert_eq!(c[0].stimulus.len(), 1);
    assert_eq!(c[0].stimulus[0].kind, PartKind::Prompt);
    assert_eq!(plan.drift.skipped["harness_context"], 2);
    // The file read and edited are context items.
    assert_eq!(c[0].context[0].file_path, "util.py");
    assert_eq!(c[1].context[0].file_path, "util.py");
    // Three commands: success, exit 1, exit 128 (the sandbox).
    let statuses: Vec<_> = c[2].tools.iter().map(|t| t.status.clone()).collect();
    assert_eq!(
        statuses,
        [
            ToolStatus::Success,
            ToolStatus::Failure,
            ToolStatus::Failure
        ]
    );
    // Their results are the next response's stimulus, named and flagged.
    let results: Vec<_> = c[3]
        .stimulus
        .iter()
        .map(|p| (p.kind, p.name.as_deref(), p.is_error))
        .collect();
    assert_eq!(
        results,
        [
            (PartKind::ToolResult, Some("run_command"), false),
            (PartKind::ToolResult, Some("run_command"), true),
            (PartKind::ToolResult, Some("run_command"), true),
        ]
    );
    // The failed commit names no commit; the retry does.
    assert!(c[2].commit_candidates.is_empty());
    assert_eq!(c[3].commit_candidates, [COMMIT]);
    // A chain, one response after another.
    for pair in c.windows(2) {
        assert_eq!(pair[1].parent.as_ref(), Some(&pair[0].id));
    }
    assert_eq!(c[0].parent, None);
    assert_eq!(
        plan.first_prompt
            .as_deref()
            .map(|p| p.starts_with("Add a function")),
        Some(true)
    );
}

/// `transcript.jsonl` holds the same steps with every argument re-encoded as
/// a JSON string: read from either file, a response is the same one.
#[test]
fn both_transcript_files_give_the_same_responses() {
    let full = plan_whole(
        &record("v1.6.1/tool-commit.transcript_full.jsonl"),
        Finality::Final,
        ConversationRole::Root,
    );
    let bytes = record("v1.6.1/tool-commit.transcript.jsonl");
    let short = antigravity::plan(
        &window(
            &bytes,
            0,
            &JsonlCursor::start("transcript"),
            Encoding::ArgumentsAsStrings,
        ),
        &input(Finality::Final, ConversationRole::Root),
    );
    let strip = |plan: &Plan<JsonlCursor>| -> Vec<Value> {
        plan.candidates.iter().map(candidate_json).collect()
    };
    assert_eq!(strip(&full), strip(&short));
}

/// Read as the transcript grows, a line at a time, each window from the
/// cursor the previous plan left, the conversation records exactly what one
/// final read of the whole records, with the same stimulus.
#[test]
fn reading_as_the_transcript_grows_records_what_one_read_does() {
    for scenario in SCENARIOS {
        let bytes = record(scenario);
        let role = role_of(scenario);
        let whole = plan_whole(&bytes, Finality::Final, role);
        let ends: Vec<usize> = bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .map(|(at, _)| at + 1)
            .collect();
        let mut cursor = JsonlCursor::start("transcript");
        let mut recorded: Vec<Value> = Vec::new();
        for (n, end) in ends.iter().enumerate() {
            let finality = if n + 1 == ends.len() {
                Finality::Final
            } else {
                Finality::Incremental
            };
            let start = cursor.byte_offset as usize;
            let window = window(&bytes[start..*end], start as u64, &cursor, Encoding::Full);
            let plan = antigravity::plan(&window, &input(finality, role));
            recorded.extend(plan.candidates.iter().map(candidate_json));
            assert!(plan.resume.byte_offset >= cursor.byte_offset, "{scenario}");
            cursor = plan.resume;
        }
        let expected: Vec<Value> = whole.candidates.iter().map(candidate_json).collect();
        assert_eq!(recorded, expected, "{scenario}");
    }
}

#[test]
fn a_response_waiting_for_results_stays_open_until_the_run_is_final() {
    let bytes = record("v1.6.1/tool-commit.transcript_full.jsonl");
    // Up to step 7: response 5 has two of its three results.
    let cut = bytes
        .split(|b| *b == b'\n')
        .take(8)
        .map(|line| line.len() + 1)
        .sum::<usize>();
    let incremental = plan_whole(&bytes[..cut], Finality::Incremental, ConversationRole::Root);
    assert_eq!(incremental.candidates.len(), 2);
    assert_eq!(incremental.pending, 1);
    // The cursor rests on the last recorded response, marked as recorded.
    let line_3 = bytes
        .split(|b| *b == b'\n')
        .take(3)
        .map(|line| line.len() + 1)
        .sum::<usize>() as u64;
    assert_eq!(incremental.resume.byte_offset, line_3);
    assert_eq!(
        incremental.resume.carry.extra,
        Some(json!({"recorded_response": incremental.candidates[1].key}))
    );
    // A cursor that names another response than the line it rests on (the
    // transcript was rewritten there) reads that line as a response.
    let mut stale = incremental.resume.clone();
    stale.carry.extra = Some(json!({"recorded_response": "step:3:00000000"}));
    let start = stale.byte_offset as usize;
    let rewritten = antigravity::plan(
        &window(&bytes[start..cut], start as u64, &stale, Encoding::Full),
        &input(Finality::Incremental, ConversationRole::Root),
    );
    assert_eq!(rewritten.candidates.len(), 1);
    assert_eq!(rewritten.candidates[0].key, incremental.candidates[1].key);
    // Final: the third call never answered, and failed.
    let last = plan_whole(&bytes[..cut], Finality::Final, ConversationRole::Root);
    assert_eq!(last.candidates.len(), 3);
    assert_eq!(last.candidates[2].tools[2].status, ToolStatus::Failure);
}

#[test]
fn an_unknown_step_is_a_counted_placeholder() {
    let plan = plan_whole(
        &record("v1.6.1/unknown-step.transcript_full.jsonl"),
        Finality::Final,
        ConversationRole::Root,
    );
    assert_eq!(plan.drift.placeholders["FUTURE_STEP_KIND"], 1);
    let c = &plan.candidates[0];
    assert_eq!(c.unrecorded, ["FUTURE_STEP_KIND"]);
    assert!(c.stimulus.iter().any(|p| p.text == "[FUTURE_STEP_KIND]"));
    assert!(!render(&plan).to_string().contains("An invented step type"));
}

#[test]
fn a_subagents_task_is_the_message_its_parent_sent() {
    let plan = plan_whole(
        &record("v1.6.1/subagent-background.child.transcript_full.jsonl"),
        Finality::Final,
        ConversationRole::Subagent,
    );
    let first = &plan.candidates[0].stimulus;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, PartKind::Task);
    assert_eq!(
        first[0].text,
        "Count the lines in notes.txt and reply with just the number."
    );
    assert_eq!(plan.first_prompt, None);
}

#[test]
fn a_parent_names_the_subagents_it_started() {
    let bytes = record("v1.6.1/subagent-background.parent.transcript_full.jsonl");
    let spawns = antigravity::spawns(
        &window(&bytes, 0, &JsonlCursor::start("t"), Encoding::Full),
        &input(Finality::Final, ConversationRole::Root),
    );
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].child, "00000000-0000-4000-8000-000000000302");
    assert_eq!(spawns[0].result_step, 3);
    assert!(spawns[0].response_key.starts_with("step:1:"));
    assert_eq!(spawns[0].workspaces, [format!("file://{ROOT}")]);
    // The background command's result stays RUNNING: its call started it.
    let plan = plan_whole(&bytes, Finality::Final, ConversationRole::Root);
    assert_eq!(plan.candidates[0].tools[0].status, ToolStatus::Success);
    // The child's reply and the command's completion reach the parent as
    // system messages.
    assert_eq!(plan.candidates[2].stimulus[0].kind, PartKind::Meta);
    assert_eq!(plan.candidates[2].stimulus[0].text, "3");

    let bytes = record("v1.6.1/branch-subagent-commit.parent.transcript_full.jsonl");
    let spawns = antigravity::spawns(
        &window(&bytes, 0, &JsonlCursor::start("t"), Encoding::Full),
        &input(Finality::Final, ConversationRole::Root),
    );
    assert_eq!(spawns[0].child, "00000000-0000-4000-8000-000000000402");
    assert_eq!(spawns[0].result_step, 2);
    assert_eq!(
        spawns[0].workspaces,
        [format!(
            "file://{AGY_DATA}/worktrees/00000000-0000-4000-8000-000000000401/subagent-Helper-self-0000abcd"
        )]
    );
}

fn line(value: Value) -> String {
    format!("{value}\n")
}

/// A value of a credential-named variable, joined at run time.
fn credential() -> String {
    ["5e4d3c2b", "-1a0f-", "4e9d-8c7b-", "6a5f4e3d2c1b"].concat()
}

/// Environment values of credential-named variables are not recorded,
/// wherever they appear: a command's output, its arguments, the response.
#[test]
fn credential_named_values_are_not_recorded() {
    let value = credential();
    let name = ["EXAMPLE", "_SESSION", "_TOKEN"].concat();
    let transcript = [
        line(json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nShow the environment.\n</USER_REQUEST>"})),
        line(json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":format!("Setting {name}={value}."),"tool_calls":[{"name":"run_command","args":{"CommandLine":format!("{name}={value} env"),"Env":{(name.clone()):value.clone()}}}]})),
        line(json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":0,"content":format!("Created At: a\nCompleted At: b\nCommand output:\nHOME=/h\r\n{name}={value}\r\nPATH=/bin\r\n")})),
        line(json!({"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Done."})),
    ]
    .concat();
    let plan = plan_whole(
        transcript.as_bytes(),
        Finality::Final,
        ConversationRole::Root,
    );
    let rendered = render(&plan).to_string();
    assert!(!rendered.contains(&value), "{rendered}");
    assert!(rendered.contains(WITHHELD));
    assert!(plan.candidates[1].stimulus[0].text.contains("PATH=/bin"));
}

/// A value named once is replaced wherever else the window shows it, a
/// value printed alone included, and so is a value the reader knows of.
#[test]
fn a_credential_value_is_replaced_wherever_it_appears() {
    let value = credential();
    let other = ["9a8b7c6d", "-5e4f-", "3a2b-1c0d-", "9e8f7a6b5c4d"].concat();
    let name = ["EXAMPLE", "_SESSION", "_TOKEN"].concat();
    let transcript = [
        line(json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"Show it."})),
        line(json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"env; echo $X"}}]})),
        line(json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":0,"content":format!("Command output:\n{name}={value}\n{value}\n{other}\n")})),
        line(json!({"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":format!("The value is {value}, and {other}.")})),
    ]
    .concat();
    let mut window = window(
        transcript.as_bytes(),
        0,
        &JsonlCursor::start("t"),
        Encoding::Full,
    );
    window.withheld = vec![other.clone()];
    let plan = antigravity::plan(&window, &input(Finality::Final, ConversationRole::Root));
    let rendered = render(&plan).to_string();
    assert!(!rendered.contains(&value), "{rendered}");
    assert!(!rendered.contains(&other), "{rendered}");
}

/// Steps of the earlier generation: a result type per tool, and a shell
/// result's exit code in its text.
#[test]
fn older_result_types_pair_and_report_their_status() {
    let transcript = [
        line(json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"Run two commands."})),
        line(json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[
            {"name":"run_command","args":{"CommandLine":"make"}},
            {"name":"view_file","args":{"AbsolutePath":format!("{ROOT}/src/lib.rs")}},
            {"name":"run_command","args":{"CommandLine":"git commit -m x"}},
        ]})),
        line(json!({"step_index":2,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","content":"Command failed with exit code: 2\nmake: *** error"})),
        line(json!({"step_index":3,"source":"MODEL","type":"VIEW_FILE","status":"DONE","content":"fn main() {}"})),
        line(json!({"step_index":4,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","content":format!("Command completed with exit code: 0\n[main {COMMIT}] x")})),
        line(json!({"step_index":5,"source":"MODEL","type":"CHECKPOINT","status":"DONE","content":"Summary of the work so far."})),
        line(json!({"step_index":6,"source":"MODEL","type":"CONVERSATION_HISTORY","status":"DONE","content":"Earlier conversations."})),
        line(json!({"step_index":7,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Done."})),
    ]
    .concat();
    let plan = plan_whole(
        transcript.as_bytes(),
        Finality::Final,
        ConversationRole::Root,
    );
    let c = &plan.candidates;
    assert_eq!(c.len(), 2);
    let statuses: Vec<_> = c[0].tools.iter().map(|t| t.status.clone()).collect();
    assert_eq!(
        statuses,
        [
            ToolStatus::Failure,
            ToolStatus::Success,
            ToolStatus::Success
        ]
    );
    assert_eq!(c[0].context[0].file_path, "src/lib.rs");
    assert_eq!(c[0].commit_candidates, [COMMIT]);
    let kinds: Vec<_> = c[1].stimulus.iter().map(|p| p.kind).collect();
    assert_eq!(
        kinds,
        [
            PartKind::ToolResult,
            PartKind::ToolResult,
            PartKind::ToolResult,
            PartKind::CompactionSummary
        ]
    );
    assert_eq!(plan.drift.skipped["harness_context"], 1);
    assert!(!render(&plan).to_string().contains("Earlier conversations"));
}

/// A step Antigravity writes again under the same index (a rewind) is
/// another response when it says something else, and the same one when it
/// says the same; within a window, the last line for an index wins.
#[test]
fn a_rewritten_step_is_another_response() {
    let first = json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"First answer."});
    let again = json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T10:00:09Z","content":"First answer."});
    let other = json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Second answer."});
    let key = |value: &Value| {
        plan_whole(
            line(value.clone()).as_bytes(),
            Finality::Final,
            ConversationRole::Root,
        )
        .candidates[0]
            .key
            .clone()
    };
    assert_eq!(key(&first), key(&again));
    assert_ne!(key(&first), key(&other));
    let both = [line(first), line(other.clone())].concat();
    let plan = plan_whole(both.as_bytes(), Finality::Final, ConversationRole::Root);
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].key, key(&other));
    assert_eq!(plan.drift.skipped["superseded-step"], 1);
}

#[test]
fn a_torn_line_is_skipped_and_a_foreign_shape_fails_loudly() {
    let transcript = [
        line(json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Hi"})),
        "{\"step_index\":1,\"source\":\"MO\n".to_owned(),
        line(json!({"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Hello."})),
    ]
    .concat();
    let plan = plan_whole(
        transcript.as_bytes(),
        Finality::Final,
        ConversationRole::Root,
    );
    assert_eq!(plan.drift.malformed_lines, 1);
    assert_eq!(plan.candidates.len(), 1);

    let foreign = line(json!({"type":"session_meta","payload":{"id":"x"}}));
    let error = TranscriptWindow::parse(
        foreign.as_bytes(),
        0,
        &JsonlCursor::start("t"),
        Encoding::Full,
        false,
    )
    .unwrap_err();
    assert!(matches!(error, AntigravityError::Shape { offset: 0, .. }));
    assert!(!error.to_string().contains("session_meta"), "{error}");
}
