//! The Cursor (Grok Build) event reader, transcript parser and planner
//! (public issue 198), against the synthetic fixtures in `fixtures/cursor/`
//! (see its README for where their shapes come from).
//!
//! A scenario's hook events are read with the event reader, spooled per
//! conversation as the hook would spool them, and planned with the
//! conversation's transcript. Each conversation's plan is pinned by a
//! golden, `<scenario>.<role>.plan.json` beside the scenario;
//! `CVC_UPDATE_GOLDENS=1` rewrites them.
use cvc_core::antigravity::redact::WITHHELD;
use cvc_core::cursor::event::{self, EventError, Kind};
use cvc_core::cursor::spool::{self, SpoolLine, SPOOL_VERSION};
use cvc_core::cursor::transcript::{Transcript, TranscriptError};
use cvc_core::cursor::{self, Window};
use cvc_core::harness::candidate::{
    CaptureCandidate, ConversationRole, Finality, PartKind, Plan, PlanInput,
};
use cvc_core::harness::cursor::JsonlCursor;
use cvc_core::harness::HarnessId;
use cvc_core::models::ToolStatus;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// The worktree every fixture is planned against. The planner reads no
/// file, so it need not exist.
const ROOT: &str = "/fixture/worktree";
const GROK_HOME: &str = "/fixture/grok-home";
const SLUG: &str = "fixture-worktree";
/// What `__COMMIT_SHORT__` becomes.
const COMMIT: &str = "abc1234";
/// 2026-12-01T10:00:00Z: a spooled event without a time of its own was
/// received `seq` seconds after it.
const RECEIVED_BASE_MS: i64 = 1_796_119_200_000;

const HEADLESS: &str = "00000000-0000-4000-8000-000000000301";
const PARENT: &str = "00000000-0000-4000-8000-000000000305";
const CHILD: &str = "00000000-0000-4000-8000-000000000318";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cursor")
}

fn text(file: &str) -> String {
    fs::read_to_string(fixtures().join(file))
        .unwrap()
        .replace("__WORKTREE__", ROOT)
        .replace("__GROK_HOME__", GROK_HOME)
        .replace("__PROJECT_SLUG__", SLUG)
        .replace("__COMMIT_SHORT__", COMMIT)
}

/// The hook runs of a `<scenario>.hooks.jsonl`, in order: each run's
/// sequence number and payload.
fn runs(file: &str) -> Vec<(i64, Map<String, Value>)> {
    text(file)
        .lines()
        .map(|line| {
            let run: Value = serde_json::from_str(line).unwrap();
            let Value::Object(payload) = run["stdin"].clone() else {
                panic!("a run's stdin is an object");
            };
            (run["seq"].as_i64().unwrap(), payload)
        })
        .collect()
}

/// The spool lines of `conversation`, as the hook would write them for
/// `runs`: each event in its own conversation's spool, and a subagent's
/// start copied into the subagent's.
fn spooled(runs: &[(i64, Map<String, Value>)], conversation: &str) -> Vec<SpoolLine> {
    let mut lines = Vec::new();
    for (seq, payload) in runs {
        let line = SpoolLine {
            v: SPOOL_VERSION,
            received_ms: RECEIVED_BASE_MS + seq * 1000,
            root: None,
            subagent: false,
            event: event::read(payload).unwrap(),
        };
        if let Kind::SubagentStart(subagent) = &line.event.kind {
            if subagent.child == conversation {
                let mut copy = line.clone();
                copy.subagent = true;
                copy.event.conversation = subagent.child.clone();
                copy.event.generation = None;
                lines.push(copy);
            }
        }
        if line.event.conversation == conversation {
            lines.push(line);
        }
    }
    lines
}

fn bytes(lines: &[SpoolLine]) -> Vec<u8> {
    lines
        .iter()
        .map(spool::render)
        .collect::<String>()
        .into_bytes()
}

fn input(conversation: &str, finality: Finality, role: ConversationRole) -> PlanInput<'_> {
    PlanInput {
        harness: HarnessId::Cursor,
        conversation_id: conversation,
        worktree_root: Path::new(ROOT),
        finality,
        role,
        own_history_start: None,
    }
}

fn window(bytes: &[u8], start: u64, from: &JsonlCursor, transcript: Option<&str>) -> Window {
    let mut window = Window::parse(bytes, start, from).unwrap();
    window.transcript = transcript.map(|file| Transcript::parse(text(file).as_bytes(), 0).unwrap());
    window
}

fn plan(
    lines: &[SpoolLine],
    conversation: &str,
    transcript: Option<&str>,
    finality: Finality,
    role: ConversationRole,
) -> Plan<JsonlCursor> {
    let conversation = format!("cursor:{conversation}");
    cursor::plan(
        &window(&bytes(lines), 0, &JsonlCursor::start("spool"), transcript),
        &input(&conversation, finality, role),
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

fn check_golden(golden: &str, plan: &Plan<JsonlCursor>) {
    let path = fixtures().join(golden);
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
        "the plan pinned by {golden} changed; if that is intended, run with CVC_UPDATE_GOLDENS=1 and review the diff"
    );
}

/// Each conversation of each scenario: its hooks, its id, its transcript,
/// its role and its golden.
const SCENARIOS: &[(&str, &str, &str, ConversationRole, &str)] = &[
    (
        "v2.0.25/headless-shell.hooks.jsonl",
        HEADLESS,
        "v2.0.25/headless-shell.transcript.jsonl",
        ConversationRole::Root,
        "v2.0.25/headless-shell.plan.json",
    ),
    (
        "v2.0.25/commit-subagent-compact.hooks.jsonl",
        PARENT,
        "v2.0.25/commit-subagent-compact.transcript.jsonl",
        ConversationRole::Root,
        "v2.0.25/commit-subagent-compact.parent.plan.json",
    ),
    (
        "v2.0.25/commit-subagent-compact.hooks.jsonl",
        CHILD,
        "v2.0.25/commit-subagent-compact.subagent-dir.transcript.jsonl",
        ConversationRole::Subagent,
        "v2.0.25/commit-subagent-compact.child.plan.json",
    ),
];

#[test]
fn every_scenario_plans_as_its_golden() {
    for (hooks, conversation, transcript, role, golden) in SCENARIOS {
        let lines = spooled(&runs(hooks), conversation);
        check_golden(
            golden,
            &plan(
                &lines,
                conversation,
                Some(transcript),
                Finality::Final,
                *role,
            ),
        );
    }
}

/// What no event reader keeps never reaches a plan.
#[test]
fn unread_payload_fields_never_reach_a_spool_line_or_a_plan() {
    for (hooks, conversation, transcript, role, _) in SCENARIOS {
        let lines = spooled(&runs(hooks), conversation);
        let spool = String::from_utf8(bytes(&lines)).unwrap();
        let rendered = render(&plan(
            &lines,
            conversation,
            Some(transcript),
            Finality::Final,
            *role,
        ))
        .to_string();
        for forbidden in [
            "user_email",
            "permission_mode",
            "permissionMode",
            "content_concise",
            "<timestamp>",
            "available_subagent_types",
        ] {
            assert!(!spool.contains(forbidden), "{hooks}: {forbidden:?} spooled");
            assert!(
                !rendered.contains(forbidden),
                "{hooks}: {forbidden:?} reached the plan"
            );
        }
    }
}

/// Grok's `PostToolUse`, Cursor's `postToolUse` and `afterShellExecution`
/// of one call are one call, and two prompt events of one generation one
/// prompt.
#[test]
fn both_formats_merge_into_one_call_per_id_and_one_prompt_per_generation() {
    let lines = spooled(&runs("v2.0.25/commit-subagent-compact.hooks.jsonl"), PARENT);
    let plan = plan(
        &lines,
        PARENT,
        None,
        Finality::Final,
        ConversationRole::Root,
    );
    let keys: Vec<_> = plan.candidates.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "gen:00000000-0000-4000-8000-000000000306",
            "gen:00000000-0000-4000-8000-000000000315"
        ]
    );
    let first = &plan.candidates[0];
    // Read, `git status`, `ls`, the write and the commit: five calls, of
    // eleven tool events.
    let names: Vec<_> = first.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "read_file",
            "run_terminal_command",
            "run_terminal_command",
            "write",
            "run_terminal_command"
        ]
    );
    let prompts = first
        .stimulus
        .iter()
        .filter(|part| part.kind == PartKind::Prompt)
        .count();
    assert_eq!(prompts, 1);
    assert!(first
        .tools
        .iter()
        .all(|tool| tool.status == ToolStatus::Success));
    assert_eq!(first.commit_candidates, [COMMIT]);
    assert_eq!(first.response.as_deref(), Some("done"));
    assert_eq!(
        first
            .context
            .iter()
            .map(|item| item.file_path.as_str())
            .collect::<Vec<_>>(),
        ["README.md", "greeting.txt", "hello.txt"]
    );
    // The second turn's parent is the first.
    assert_eq!(plan.candidates[1].parent.as_ref(), Some(&first.id));
    assert_eq!(plan.pending, 0);
}

/// The transcript gives the turn's text between its calls, matched by the
/// calls' ids; the hooks give only the last message.
#[test]
fn the_transcript_adds_the_turns_own_text() {
    let lines = spooled(&runs("v2.0.25/headless-shell.hooks.jsonl"), HEADLESS);
    let without = plan(
        &lines,
        HEADLESS,
        None,
        Finality::Final,
        ConversationRole::Root,
    );
    assert_eq!(without.candidates[0].response.as_deref(), Some("done"));
    let with = plan(
        &lines,
        HEADLESS,
        Some("v2.0.25/headless-shell.transcript.jsonl"),
        Finality::Final,
        ConversationRole::Root,
    );
    assert_eq!(
        with.candidates[0].response.as_deref(),
        Some("I'll check the branch.\n\ndone")
    );
}

/// A generation still open when the window ends stays pending, the cursor
/// rests on its first event, and the next window records it once.
#[test]
fn an_open_generation_waits_and_is_recorded_once() {
    let runs = runs("v2.0.25/commit-subagent-compact.hooks.jsonl");
    let lines = spooled(&runs, PARENT);
    // Through the second turn's tool calls, before its stop.
    let cut = lines
        .iter()
        .position(|line| line.event.name == "SubagentStart")
        .unwrap();
    let conversation = format!("cursor:{PARENT}");
    let head = bytes(&lines[..cut]);
    let first = cursor::plan(
        &window(&head, 0, &JsonlCursor::start("spool"), None),
        &input(&conversation, Finality::Incremental, ConversationRole::Root),
    );
    assert_eq!(first.candidates.len(), 1);
    assert_eq!(first.pending, 1);
    let second_start = bytes(
        &lines[..lines
            .iter()
            .position(|line| {
                line.event
                    .generation
                    .as_deref()
                    .is_some_and(|g| g.ends_with("315"))
            })
            .unwrap()],
    )
    .len() as u64;
    assert_eq!(first.resume.byte_offset, second_start);

    let all = bytes(&lines);
    let rest = &all[first.resume.byte_offset as usize..];
    let second = cursor::plan(
        &window(rest, first.resume.byte_offset, &first.resume, None),
        &input(&conversation, Finality::Final, ConversationRole::Root),
    );
    assert_eq!(second.candidates.len(), 1);
    assert_eq!(
        second.candidates[0].key,
        "gen:00000000-0000-4000-8000-000000000315"
    );
    // Chained to the generation the first window recorded.
    assert_eq!(
        second.candidates[0].parent.as_ref(),
        Some(&first.candidates[0].id)
    );
    let whole = plan(
        &lines,
        PARENT,
        None,
        Finality::Final,
        ConversationRole::Root,
    );
    assert_eq!(
        candidate_json(&second.candidates[0]),
        candidate_json(&whole.candidates[1])
    );
    // Read again from where it rests, nothing is recorded twice.
    let again = cursor::plan(
        &window(&all[all.len()..], all.len() as u64, &second.resume, None),
        &input(&conversation, Finality::Final, ConversationRole::Root),
    );
    assert!(again.candidates.is_empty());
}

/// A late event of the generation the cursor rests after (Cursor's `stop`
/// after Grok's `Stop`, in the next window) records nothing again.
#[test]
fn a_late_event_of_a_recorded_generation_records_nothing() {
    let lines = spooled(&runs("v2.0.25/commit-subagent-compact.hooks.jsonl"), PARENT);
    let cut = lines
        .iter()
        .position(|line| line.event.name == "afterAgentResponse")
        .unwrap();
    let conversation = format!("cursor:{PARENT}");
    let all = bytes(&lines);
    let head = bytes(&lines[..cut]);
    let first = cursor::plan(
        &window(&head, 0, &JsonlCursor::start("spool"), None),
        &input(&conversation, Finality::Incremental, ConversationRole::Root),
    );
    assert_eq!(first.candidates.len(), 1);
    let rest = &all[first.resume.byte_offset as usize..];
    let second = cursor::plan(
        &window(rest, first.resume.byte_offset, &first.resume, None),
        &input(&conversation, Finality::Final, ConversationRole::Root),
    );
    let keys: Vec<_> = second.candidates.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, ["gen:00000000-0000-4000-8000-000000000315"]);
}

fn payload(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(object) => object,
        _ => unreachable!(),
    }
}

fn line(seq: i64, value: Value) -> SpoolLine {
    SpoolLine {
        v: SPOOL_VERSION,
        received_ms: RECEIVED_BASE_MS + seq * 1000,
        root: None,
        subagent: false,
        event: event::read(&payload(value)).unwrap(),
    }
}

fn grok(event: &str, extra: Value) -> Value {
    let mut payload = json!({
        "hookEventName": event.to_ascii_lowercase(),
        "hook_event_name": event,
        "session_id": "s",
        "sessionId": "s",
        "cwd": ROOT,
    });
    for (key, value) in extra.as_object().unwrap() {
        payload[key] = value.clone();
    }
    payload
}

fn cursor_event(event: &str, extra: Value) -> Value {
    let mut payload = json!({
        "hook_event_name": event,
        "cursor_version": "3.35.11",
        "conversation_id": "s",
        "session_id": "s",
        "generation_id": "",
        "workspace_roots": [ROOT],
    });
    for (key, value) in extra.as_object().unwrap() {
        payload[key] = value.clone();
    }
    payload
}

fn plan_lines(lines: &[SpoolLine], finality: Finality) -> Plan<JsonlCursor> {
    plan(lines, "s", None, finality, ConversationRole::Root)
}

/// The desktop app's documented events: a prompt, a thought, a failing
/// call, the response and the stop, with a model. Unverified against a
/// real run (#199): built from Cursor's documentation.
#[test]
fn the_desktop_apps_documented_events_make_one_interaction() {
    let lines = [
        line(
            1,
            cursor_event(
                "beforeSubmitPrompt",
                json!({"generation_id": "g1", "prompt": "Fix the test.", "model": "a-model"}),
            ),
        ),
        line(
            2,
            cursor_event(
                "afterAgentThought",
                json!({"generation_id": "g1", "text": "Look at it first.", "duration_ms": 5}),
            ),
        ),
        line(
            3,
            cursor_event(
                "postToolUseFailure",
                json!({"generation_id": "g1", "tool_use_id": "t1", "tool_name": "Shell",
                       "tool_input": {"command": "make test"}, "error_message": "exit 2",
                       "failure_type": "error", "is_interrupt": false}),
            ),
        ),
        line(
            4,
            cursor_event(
                "afterAgentResponse",
                json!({"generation_id": "g1", "text": "Fixed."}),
            ),
        ),
        line(
            5,
            cursor_event(
                "stop",
                json!({"generation_id": "g1", "status": "completed"}),
            ),
        ),
    ];
    let plan = plan_lines(&lines, Finality::Incremental);
    assert_eq!(plan.pending, 0);
    let c = &plan.candidates[0];
    assert_eq!(c.key, "gen:g1");
    assert_eq!(c.model_name.as_deref(), Some("a-model"));
    assert_eq!(
        c.reasoning.as_ref().map(|r| r.text.as_str()),
        Some("Look at it first.")
    );
    assert_eq!(c.response.as_deref(), Some("Fixed."));
    assert_eq!(c.tools[0].status, ToolStatus::Failure);
    assert!(c
        .stimulus
        .iter()
        .any(|part| part.kind == PartKind::ToolResult && part.is_error && part.text == "exit 2"));
}

/// Tool events that arrive before any prompt (the hooks were installed
/// mid-turn) join the generation the stop names; a turn whose generation
/// is never named is counted, not recorded.
#[test]
fn events_before_a_prompt_join_the_generation_the_stop_names() {
    let tool = |seq, id: &str| {
        line(
            seq,
            grok(
                "PostToolUse",
                json!({"tool_name": "run_terminal_command", "tool_use_id": id,
                       "tool_input": {"command": "true"},
                       "tool_response": {"type": "Bash", "exit_code": 0, "output": []}}),
            ),
        )
    };
    let stop = line(
        3,
        grok(
            "Stop",
            json!({"promptId": "g1", "reason": "end_turn", "last_assistant_message": "ok"}),
        ),
    );
    let plan = plan_lines(&[tool(1, "t1"), tool(2, "t2"), stop], Finality::Incremental);
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].key, "gen:g1");
    assert_eq!(plan.candidates[0].tools.len(), 2);
    assert_eq!(plan.candidates[0].author, cvc_core::models::Author::System);

    let unnamed = plan_lines(&[tool(1, "t1")], Finality::Final);
    assert!(unnamed.candidates.is_empty());
    assert_eq!(unnamed.drift.skipped.get("no-generation"), Some(&1));
}

/// A compaction is a note before the next turn's prompt; with no next turn
/// the cursor waits on it, and a final run counts it.
#[test]
fn a_compaction_is_a_note_on_the_next_turn() {
    let compact = line(
        1,
        grok("PreCompact", json!({"promptId": "c1", "source": "manual"})),
    );
    let prompt = line(
        2,
        grok(
            "UserPromptSubmit",
            json!({"promptId": "g2", "prompt": "Go on."}),
        ),
    );
    let stop = line(
        3,
        grok(
            "Stop",
            json!({"promptId": "g2", "reason": "end_turn", "last_assistant_message": "ok"}),
        ),
    );
    let plan = plan_lines(&[compact.clone(), prompt, stop], Finality::Incremental);
    let parts: Vec<_> = plan.candidates[0]
        .stimulus
        .iter()
        .map(|part| (part.kind, part.text.as_str()))
        .collect();
    assert_eq!(
        parts,
        [
            (
                PartKind::Meta,
                "[the conversation was compacted here (manual); Cursor's hooks carry no summary]"
            ),
            (PartKind::Prompt, "Go on.")
        ]
    );
    let waiting = plan_lines(std::slice::from_ref(&compact), Finality::Incremental);
    assert_eq!(waiting.resume.byte_offset, 0);
    let ended = plan_lines(&[compact], Finality::Final);
    assert_eq!(ended.drift.skipped.get("compaction"), Some(&1));
    assert!(ended.resume.byte_offset > 0);
}

/// An event no version is known to send is a counted placeholder in its
/// turn; a transcript block of an unknown type is one in the response.
#[test]
fn unknown_events_and_blocks_are_counted_placeholders() {
    let lines = [
        line(
            1,
            grok(
                "UserPromptSubmit",
                json!({"promptId": "g1", "prompt": "Say hello."}),
            ),
        ),
        line(2, cursor_event("afterFutureThing", json!({}))),
        line(
            3,
            grok(
                "Stop",
                json!({"promptId": "g1", "reason": "end_turn", "last_assistant_message": "hello"}),
            ),
        ),
    ];
    let plan = plan_lines(&lines, Finality::Incremental);
    assert_eq!(plan.candidates[0].unrecorded, ["afterFutureThing"]);
    assert_eq!(plan.drift.placeholders.get("afterFutureThing"), Some(&1));

    let transcript =
        Transcript::parse(text("v2.0.25/unknown-block.transcript.jsonl").as_bytes(), 0).unwrap();
    let turns = transcript.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].query.as_deref(), Some("Say hello."));
    assert_eq!(turns[0].unrecorded, ["future_block_kind"]);
    assert_eq!(turns[0].texts, ["hello"]);
}

/// A payload or a transcript line of another shape fails loudly, naming
/// the key and its type and never the value.
#[test]
fn shapes_this_version_does_not_read_fail_loudly() {
    let error = event::read(&payload(grok(
        "UserPromptSubmit",
        json!({"promptId": "g1", "prompt": {"text": "secret words"}}),
    )))
    .unwrap_err();
    assert!(matches!(error, EventError::Type { key: "prompt", .. }));
    assert!(!error.to_string().contains("secret"));
    assert_eq!(
        event::read(&payload(
            json!({"hook_event_name": "stop", "cursor_version": "1"})
        )),
        Err(EventError::Missing("session_id"))
    );
    assert_eq!(
        event::read(&payload(json!({"something": "else"}))),
        Err(EventError::Missing("hook_event_name"))
    );
    assert!(matches!(
        Transcript::parse(b"{\"role\":\"user\",\"message\":\"text\"}\n", 0),
        Err(TranscriptError::Shape { .. })
    ));
}

/// The values of credential-named variables a command printed are not
/// recorded, there or anywhere else in the turn.
#[test]
fn credential_named_values_are_withheld_everywhere() {
    let value = "fixture-value-0123456789";
    let lines = [
        line(
            1,
            grok(
                "UserPromptSubmit",
                json!({"promptId": "g1", "prompt": "Show the environment."}),
            ),
        ),
        line(
            2,
            grok(
                "PostToolUse",
                json!({"tool_name": "run_terminal_command", "tool_use_id": "t1",
                       "tool_input": {"command": "env"},
                       "tool_response": {"type": "Bash", "exit_code": 0,
                           "output_for_prompt": json!({"exitCode": 0, "output": format!("DEPLOY_API_TOKEN={value}\n")}).to_string()}}),
            ),
        ),
        line(
            3,
            grok(
                "Stop",
                json!({"promptId": "g1", "reason": "end_turn",
                                "last_assistant_message": format!("It is {value}.")}),
            ),
        ),
    ];
    let rendered = render(&plan_lines(&lines, Finality::Incremental)).to_string();
    assert!(!rendered.contains(value), "{rendered}");
    assert!(rendered.contains(WITHHELD));
}

/// A subagent's first message is its task, never a person's prompt.
#[test]
fn a_subagents_prompt_is_its_task() {
    let lines = spooled(&runs("v2.0.25/commit-subagent-compact.hooks.jsonl"), CHILD);
    let plan = plan(
        &lines,
        CHILD,
        None,
        Finality::Final,
        ConversationRole::Subagent,
    );
    let c = &plan.candidates[0];
    assert_eq!(c.key, "gen:00000000-0000-4000-8000-000000000319");
    assert_eq!(c.stimulus[0].kind, PartKind::Task);
    assert_eq!(c.response.as_deref(), Some("3"));
    assert_eq!(plan.first_prompt, None);
}

/// The subagent the second turn started, from both formats' start events.
#[test]
fn spawns_name_the_child_and_the_generation_that_started_it() {
    let lines = spooled(&runs("v2.0.25/commit-subagent-compact.hooks.jsonl"), PARENT);
    let conversation = format!("cursor:{PARENT}");
    let spawns = cursor::spawns(
        &window(&bytes(&lines), 0, &JsonlCursor::start("spool"), None),
        &input(&conversation, Finality::Final, ConversationRole::Root),
    );
    assert_eq!(spawns.len(), 1);
    let (key, child) = &spawns[0];
    assert_eq!(key, "gen:00000000-0000-4000-8000-000000000315");
    assert_eq!(child.child, CHILD);
    assert_eq!(child.parent.as_deref(), Some(PARENT));
    assert_eq!(child.task.as_deref(), Some("Count lines in notes."));
    assert!(!lines
        .iter()
        .any(|line| matches!(line.event.kind, Kind::SubagentStop { .. })));
}

/// The subagent the second turn started is a child of the parent's plan,
/// confirmed by the parent's own record: the `spawn_subagent` call returned
/// its id. The start event of another parent, or one no record of the
/// parent confirms, relates nothing.
#[test]
fn a_subagent_is_related_only_when_its_parents_own_record_confirms_it() {
    let lines = spooled(&runs("v2.0.25/commit-subagent-compact.hooks.jsonl"), PARENT);
    let parent = plan(
        &lines,
        PARENT,
        None,
        Finality::Final,
        ConversationRole::Root,
    );
    assert_eq!(parent.children.len(), 1);
    let child = &parent.children[0];
    assert_eq!(child.agent_id, CHILD);
    assert_eq!(
        child.spawn_key.as_deref(),
        Some("gen:00000000-0000-4000-8000-000000000315")
    );
    assert_eq!(child.evidence, cvc_core::db::RelationEvidence::ParentRecord);

    let start = |parent: &str| {
        cursor_event(
            "subagentStart",
            json!({"generation_id": "g1", "subagent_id": "k1", "parent_conversation_id": parent,
                   "subagent_type": "explore", "task": "Look around."}),
        )
    };
    let prompt = line(
        1,
        cursor_event(
            "beforeSubmitPrompt",
            json!({"generation_id": "g1", "prompt": "Go."}),
        ),
    );
    let stop = line(9, cursor_event("stop", json!({"generation_id": "g1"})));
    let spawned_output = line(
        3,
        cursor_event(
            "postToolUse",
            json!({"tool_use_id": "t1", "tool_name": "Task", "tool_input": {},
                   "tool_output": "{\"agentId\": \"k1\"}"}),
        ),
    );
    // Confirmed by the call's result.
    let confirmed = plan_lines(
        &[
            prompt.clone(),
            line(2, start("s")),
            spawned_output,
            stop.clone(),
        ],
        Finality::Incremental,
    );
    assert_eq!(confirmed.children.len(), 1);
    // Nothing of the parent's confirms it, or it names another parent.
    for lines in [
        vec![prompt.clone(), line(2, start("s")), stop.clone()],
        vec![prompt.clone(), line(2, start("other")), stop.clone()],
    ] {
        assert!(plan_lines(&lines, Finality::Incremental)
            .children
            .is_empty());
    }
    // The parent's transcript keeps the subagent's copy.
    let conversation = "cursor:s".to_owned();
    let mut window = Window::parse(
        &bytes(&[prompt, line(2, start("s")), stop]),
        0,
        &JsonlCursor::start("spool"),
    )
    .unwrap();
    window.confirmed = vec!["k1".to_owned()];
    let kept = cursor::plan(
        &window,
        &input(&conversation, Finality::Incremental, ConversationRole::Root),
    );
    assert_eq!(kept.children.len(), 1);
}

/// A subagent's start, copied into its own spool, is its first turn's task
/// when it has no prompt of its own (Cursor's desktop app sends a subagent
/// none), and its title; its summary is its response.
#[test]
fn a_subagent_without_a_prompt_takes_its_task_from_its_start() {
    let mut copy = line(
        1,
        cursor_event(
            "subagentStart",
            json!({"generation_id": "", "subagent_id": "s", "parent_conversation_id": "p",
                   "task": "Count the files."}),
        ),
    );
    copy.event.conversation = "s".to_owned();
    copy.subagent = true;
    let tool = line(
        2,
        cursor_event(
            "postToolUse",
            json!({"generation_id": "g7", "tool_use_id": "t1", "tool_name": "Shell",
                   "tool_input": {"command": "ls"}, "tool_output": "a b"}),
        ),
    );
    let stop = line(
        3,
        cursor_event(
            "subagentStop",
            json!({"generation_id": "g7", "subagent_id": "s", "summary": "Two files."}),
        ),
    );
    let plan = plan(
        &[copy, tool, stop],
        "s",
        None,
        Finality::Incremental,
        ConversationRole::Subagent,
    );
    let c = &plan.candidates[0];
    assert_eq!(c.stimulus[0].kind, PartKind::Task);
    assert_eq!(c.stimulus[0].text, "Count the files.");
    assert_eq!(c.response.as_deref(), Some("Two files."));
    assert_eq!(
        plan.title.as_ref().map(|t| t.text.as_str()),
        Some("Count the files.")
    );
    assert!(plan.children.is_empty());
}

/// An operator's final run leaves the open turn of a session that may still
/// be running (an event in the last few minutes) open, unless the window
/// holds the session's end.
#[test]
fn a_final_run_leaves_a_live_sessions_open_turn_open() {
    let prompt = line(
        1,
        grok(
            "UserPromptSubmit",
            json!({"promptId": "g1", "prompt": "Go on."}),
        ),
    );
    let tool = line(
        2,
        grok(
            "PostToolUse",
            json!({"tool_name": "run_terminal_command", "tool_use_id": "t1",
                   "tool_input": {"command": "true"}, "tool_response": "ok"}),
        ),
    );
    let conversation = "cursor:s".to_owned();
    let plan_with = |lines: &[SpoolLine], live: bool| {
        let mut window = Window::parse(&bytes(lines), 0, &JsonlCursor::start("spool")).unwrap();
        window.live = live;
        cursor::plan(
            &window,
            &input(&conversation, Finality::Final, ConversationRole::Root),
        )
    };
    let live = plan_with(&[prompt.clone(), tool.clone()], true);
    assert!(live.candidates.is_empty());
    assert_eq!(live.pending, 1);
    assert_eq!(live.resume.byte_offset, 0);
    let quiet = plan_with(&[prompt.clone(), tool.clone()], false);
    assert_eq!(quiet.candidates.len(), 1);
    let ended = plan_with(
        &[prompt, tool, line(3, grok("SessionEnd", json!({})))],
        true,
    );
    assert_eq!(ended.candidates.len(), 1);
    assert_eq!(ended.pending, 0);
}

/// The subagent's id confirms it only as a whole token in the output of the
/// call that started it (by the start event's `tool_call_id` where it names
/// one, else a spawning tool): another call's output, or a longer id that
/// merely contains it, confirms nothing.
#[test]
fn only_the_spawning_calls_own_output_confirms_a_subagent() {
    let prompt = line(
        1,
        cursor_event(
            "beforeSubmitPrompt",
            json!({"generation_id": "g1", "prompt": "Go."}),
        ),
    );
    let start = |call: Option<&str>| {
        let mut extra =
            json!({"generation_id": "g1", "subagent_id": "k1", "parent_conversation_id": "s"});
        if let Some(call) = call {
            extra["tool_call_id"] = json!(call);
        }
        line(2, cursor_event("subagentStart", extra))
    };
    let call = |seq, id: &str, name: &str, output: &str| {
        line(
            seq,
            cursor_event(
                "postToolUse",
                json!({"tool_use_id": id, "tool_name": name, "tool_input": {}, "tool_output": output}),
            ),
        )
    };
    let stop = line(9, cursor_event("stop", json!({"generation_id": "g1"})));
    let related = |lines: Vec<SpoolLine>| plan_lines(&lines, Finality::Incremental).children.len();
    // By the call's id: its own output names the subagent.
    assert_eq!(
        related(vec![
            prompt.clone(),
            start(Some("t1")),
            call(3, "t1", "Task", "{\"agentId\": \"k1\"}"),
            stop.clone()
        ]),
        1
    );
    // Another call's output does not count.
    assert_eq!(
        related(vec![
            prompt.clone(),
            start(Some("t1")),
            call(3, "t1", "Task", "started"),
            call(4, "t2", "Shell", "k1"),
            stop.clone()
        ]),
        0
    );
    // Without a call id, a spawning tool's output does; any other tool's
    // does not.
    assert_eq!(
        related(vec![
            prompt.clone(),
            start(None),
            call(3, "t1", "spawn_subagent", "{\"agentId\": \"k1\"}"),
            stop.clone()
        ]),
        1
    );
    assert_eq!(
        related(vec![
            prompt.clone(),
            start(None),
            call(3, "t1", "Shell", "echo k1"),
            stop.clone()
        ]),
        0
    );
    // A longer id that contains the subagent's is not it.
    assert_eq!(
        related(vec![
            prompt,
            start(None),
            call(3, "t1", "spawn_subagent", "{\"agentId\": \"k10\"}"),
            stop
        ]),
        0
    );
}
