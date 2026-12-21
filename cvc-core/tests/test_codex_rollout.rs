//! The Codex rollout parser and planner (public issues 191 and 192), against
//! the synthetic fixtures in `fixtures/codex/` (see its README for where their
//! shapes come from). Each scenario's plan is pinned by a golden,
//! `<scenario>.plan.json` beside it; `CVC_UPDATE_GOLDENS=1` rewrites them.
use cvc_core::codex::{self, CodexError, RolloutWindow, ThreadKind};
use cvc_core::harness::candidate::{
    ConversationRole, Finality, PartKind, Plan, PlanInput, ReasoningKind, SourcePosition,
};
use cvc_core::harness::cursor::JsonlCursor;
use cvc_core::harness::HarnessId;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The worktree every fixture is planned against. The planner reads no file,
/// so it need not exist.
const ROOT: &str = "/fixture/worktree";
/// What `__COMMIT__` in a fixture becomes for the goldens.
const COMMIT: &str = "abcdef0123456789abcdef0123456789abcdef01";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex")
}

fn record(scenario: &str) -> Vec<u8> {
    fs::read_to_string(fixtures().join(scenario))
        .unwrap()
        .replace("__WORKTREE__", ROOT)
        .replace("__COMMIT__", COMMIT)
        .into_bytes()
}

fn window(bytes: &[u8], from: &JsonlCursor, limit: Option<u64>) -> RolloutWindow {
    RolloutWindow::from_record(bytes, from, limit).unwrap()
}

fn plan_with(
    window: &RolloutWindow,
    finality: Finality,
    own_history_start: Option<&SourcePosition>,
) -> Plan<JsonlCursor> {
    let conversation_id = window.meta.conversation_id().unwrap();
    let role = if window.meta.is_subagent() {
        ConversationRole::Subagent
    } else {
        ConversationRole::Root
    };
    codex::plan(
        window,
        &PlanInput {
            harness: HarnessId::Codex,
            conversation_id: &conversation_id,
            worktree_root: Path::new(ROOT),
            finality,
            role,
            own_history_start,
        },
    )
}

fn plan_whole(bytes: &[u8], finality: Finality) -> Plan<JsonlCursor> {
    plan_with(
        &window(bytes, &JsonlCursor::start("rollout"), None),
        finality,
        None,
    )
}

/// The plan as a canonical document, for the goldens.
fn render(plan: &Plan<JsonlCursor>) -> Value {
    let candidates: Vec<Value> = plan
        .candidates
        .iter()
        .map(|c| {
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
                    "within": t.within,
                })).collect::<Vec<_>>(),
                "context": c.context.iter().map(|i| i.file_path.clone()).collect::<Vec<_>>(),
                "commit_candidates": c.commit_candidates,
                "unrecorded": c.unrecorded,
                "start": format!("{:?}", c.start),
            })
        })
        .collect();
    json!({
        "candidates": candidates,
        "pending": plan.pending,
        "resume": {
            "byte_offset": plan.resume.byte_offset,
            "last_ordinal": plan.resume.last_ordinal,
            "carry_extra": plan.resume.carry.extra,
        },
        "first_prompt": plan.first_prompt,
        "children": plan.children.iter().map(|c| json!({
            "agent_id": c.agent_id,
            "kind": format!("{:?}", c.kind),
            "spawn_key": c.spawn_key,
            "spawn_call_id": c.spawn_call_id,
            "evidence": format!("{:?}", c.evidence),
        })).collect::<Vec<_>>(),
        "parent": plan.parent.as_ref().map(|p| json!({
            "agent_id": p.agent_id,
            "kind": format!("{:?}", p.kind),
            "evidence": format!("{:?}", p.evidence),
        })),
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
    "v0.120.0/legacy.jsonl",
    "v0.160.1/paginated.jsonl",
    "v0.160.1/family-root.jsonl",
    "v0.160.1/family-child.jsonl",
    "v0.160.1/family-grandchild.jsonl",
    "v0.160.1/review-thread.jsonl",
    "v0.160.1/compact-thread.jsonl",
    "v0.160.1/guardian-thread.jsonl",
    "v0.160.1/forked.jsonl",
    "v0.160.1/reverted.jsonl",
    "v0.162.0/capped-output.jsonl",
    "v0.160.1/unanswered-call.jsonl",
    "v0.120.0/unknown-context-tag.jsonl",
    "v0.160.1/review-without-parent.jsonl",
    "v0.177.4/spawn-root.jsonl",
    "v0.177.4/spawn-child.jsonl",
];

#[test]
fn every_scenario_plans_as_its_golden() {
    for scenario in SCENARIOS {
        let bytes = record(scenario);
        check_golden(scenario, &plan_whole(&bytes, Finality::Final));
    }
}

/// What the planner must never carry into a capture, whatever the fixture.
#[test]
fn withheld_and_inherited_content_never_reaches_a_candidate() {
    for scenario in SCENARIOS {
        let rendered = render(&plan_whole(&record(scenario), Finality::Final)).to_string();
        for forbidden in [
            "fixture-opaque",
            "RAW REASONING",
            "REPLACED HISTORY",
            "do not record",
            "INHERITED",
            "iVBORw0KGgo",
            "Fixture base instructions",
            "user-fixture",
            "account-fixture",
            "must not be recorded",
            // Harness context: the machine's details, the person's own
            // instructions and Codex's boilerplate.
            "environment_context",
            "AGENTS.md",
            "Fixture permissions",
            "must stay out",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "{scenario}: {forbidden:?} reached the plan"
            );
        }
    }
}

#[test]
fn a_legacy_rollout_groups_responses_by_inference_and_reads_one_source() {
    let plan = plan_whole(&record("v0.120.0/legacy.jsonl"), Finality::Final);
    let c = &plan.candidates;
    // Reasoning and the patch; the commit; the answer; the image turn; the
    // answer after the compaction.
    assert_eq!(c.len(), 5, "{:#}", render(&plan));
    assert!(c.iter().all(|c| c.key.starts_with("off:")));
    // Harness context is counted, never recorded; the person's text is a
    // prompt, read once (the duplicate `event_msg.user_message` is not read).
    let kinds: Vec<PartKind> = c[0].stimulus.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, [PartKind::Prompt]);
    assert_eq!(plan.drift.skipped.get("harness_context"), Some(&2));
    assert_eq!(
        c[0].reasoning.as_ref().unwrap().kind,
        ReasoningKind::ProviderSummary
    );
    assert_eq!(
        c[0].context
            .iter()
            .map(|i| i.file_path.as_str())
            .collect::<Vec<_>>(),
        ["src/lib.rs"],
        "a path outside the worktree is not context"
    );
    assert_eq!(c[1].commit_candidates, ["1a2b3c4d5e6f"]);
    assert_eq!(c[1].stimulus[0].name.as_deref(), Some("apply_patch"));
    assert_eq!(c[3].stimulus[1].text, "[image]");
    assert_eq!(c[3].unrecorded, ["output_hologram", "mystery_item"]);
    assert_eq!(c[4].stimulus[0].kind, PartKind::CompactionSummary);
    assert_eq!(plan.drift.placeholders.get("output_hologram"), Some(&1));
    assert_eq!(plan.drift.placeholders.get("mystery_item"), Some(&1));
    assert_eq!(plan.drift.skipped.get("event_msg.user_message"), Some(&1));
    for (child, parent) in c.iter().skip(1).zip(c.iter()) {
        assert_eq!(child.parent.as_ref(), Some(&parent.id));
    }
}

#[test]
fn a_paginated_rollout_pairs_code_mode_commands_and_keys_by_response_id() {
    let plan = plan_whole(&record("v0.160.1/paginated.jsonl"), Finality::Final);
    let c = &plan.candidates;
    assert_eq!(
        c.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
        [
            "resp:resp_fixture_1",
            "resp:resp_fixture_2",
            "resp:resp_fixture_3"
        ]
    );
    // The `exec` call and its two inner commands, nested by order.
    let tools: Vec<(&str, Option<usize>)> = c[0]
        .tools
        .iter()
        .map(|t| (t.name.as_str(), t.within))
        .collect();
    assert_eq!(
        tools,
        [("exec", None), ("command", Some(0)), ("command", Some(0))]
    );
    assert_eq!(c[0].commit_candidates, ["0fedcba98765"]);
    assert_eq!(c[0].model_name.as_deref(), Some("gpt-fixture-2"));
    assert_eq!(c[1].tools[0].protocol.as_str(), "mcp");
    assert_eq!(
        c[1].context
            .iter()
            .map(|i| i.file_path.as_str())
            .collect::<Vec<_>>(),
        ["src/b.rs"]
    );
    assert_eq!(c[2].unrecorded, ["HologramItem"]);
    assert!(c
        .iter()
        .all(|c| matches!(c.start, SourcePosition::Ordinal(_))));
    // Harness context (permissions, AGENTS.md, environment) is counted,
    // never recorded.
    assert_eq!(plan.drift.skipped.get("harness_context"), Some(&3));
    // The person's text is read once, from the `UserMessage` item.
    let prompts = c[0]
        .stimulus
        .iter()
        .filter(|p| p.kind == PartKind::Prompt)
        .count();
    assert_eq!(prompts, 1);
}

/// One rollout read in windows of every size, incrementally, as hook runs
/// read it, records exactly what one read of the whole rollout records: the
/// same ids, parents, stimuli and responses, each once. Reading again from
/// the cursor it ends at records nothing new.
#[test]
fn windows_of_any_size_record_what_one_whole_read_records() {
    for scenario in [
        "v0.120.0/legacy.jsonl",
        "v0.160.1/paginated.jsonl",
        "v0.160.1/family-child.jsonl",
    ] {
        let bytes = record(scenario);
        let whole = render(&plan_whole(&bytes, Finality::Final))["candidates"].clone();
        for limit in (64..bytes.len() as u64 + 64).step_by(97) {
            let mut seen: BTreeMap<String, Value> = BTreeMap::new();
            let mut cursor = JsonlCursor::start("rollout");
            let mut size = limit;
            for _ in 0..10_000 {
                let w = window(&bytes, &cursor, Some(size));
                let at_end = !w.limited && w.end as usize == bytes.len();
                let finality = if at_end {
                    Finality::Final
                } else {
                    Finality::Incremental
                };
                let plan = plan_with(&w, finality, None);
                for candidate in render(&plan)["candidates"].as_array().unwrap() {
                    let id = candidate["id"].as_str().unwrap().to_owned();
                    // A response read again (the last one the previous plan
                    // closed) is already stored: the engine skips it.
                    seen.entry(id).or_insert_with(|| candidate.clone());
                }
                if at_end {
                    break;
                }
                if plan.resume.byte_offset > cursor.byte_offset {
                    cursor = plan.resume.clone();
                    size = limit;
                } else {
                    size *= 2;
                }
            }
            let mut expected: BTreeMap<String, Value> = BTreeMap::new();
            for candidate in whole.as_array().unwrap() {
                expected.insert(
                    candidate["id"].as_str().unwrap().to_owned(),
                    candidate.clone(),
                );
            }
            assert_eq!(
                seen.keys().collect::<Vec<_>>(),
                expected.keys().collect::<Vec<_>>(),
                "{scenario} in windows of {limit} bytes"
            );
            for (id, candidate) in &expected {
                assert_eq!(
                    &seen[id], candidate,
                    "{scenario} in windows of {limit} bytes: {id}"
                );
            }
        }
    }
}

#[test]
fn reading_again_from_the_resume_cursor_records_nothing_new() {
    for scenario in SCENARIOS {
        let bytes = record(scenario);
        let first = plan_whole(&bytes, Finality::Final);
        let again = plan_with(&window(&bytes, &first.resume, None), Finality::Final, None);
        let known: Vec<_> = first.candidates.iter().map(|c| &c.id).collect();
        assert!(
            again.candidates.iter().all(|c| known.contains(&&c.id)),
            "{scenario}: a second read made a new response"
        );
        assert!(again.candidates.len() <= 1, "{scenario}");
        assert!(again.resume.byte_offset >= first.resume.byte_offset);
        assert_eq!(again.resume.last_ordinal, first.resume.last_ordinal);
    }
}

#[test]
fn a_torn_final_line_waits_for_the_rest_of_it() {
    let bytes = record("v0.160.1/paginated.jsonl");
    let whole = plan_whole(&bytes, Finality::Final);
    // Cut the last two lines: the last response has no `token_usage_record`
    // yet, and the final line is torn.
    let text = String::from_utf8(bytes.clone()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut torn = lines[..lines.len() - 2].join("\n");
    torn.push('\n');
    torn.push_str(&lines[lines.len() - 2][..20]);
    let w = window(torn.as_bytes(), &JsonlCursor::start("rollout"), None);
    assert!(w.end < torn.len() as u64, "the torn line is not consumed");
    assert_eq!(w.malformed, 0);
    let partial = plan_with(&w, Finality::Incremental, None);
    assert_eq!(partial.candidates.len(), whole.candidates.len() - 1);
    assert_eq!(partial.pending, 1);
    // Once the line is complete, the next read records the rest.
    let rest = plan_with(
        &window(&bytes, &partial.resume, None),
        Finality::Final,
        None,
    );
    assert_eq!(
        rest.candidates.last().unwrap().id,
        whole.candidates.last().unwrap().id
    );
}

#[test]
fn a_corrupt_line_in_the_middle_is_counted_and_skipped() {
    let bytes = record("v0.160.1/paginated.jsonl");
    let whole = plan_whole(&bytes, Finality::Final);
    let text = String::from_utf8(bytes).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.insert(8, "{\"timestamp\": \"2026-01-01T00:00:08Z\", \"type\": ");
    lines.insert(9, "[\"not\", \"a\", \"record\"]");
    let corrupt = lines.join("\n") + "\n";
    let plan = plan_whole(corrupt.as_bytes(), Finality::Final);
    assert_eq!(plan.drift.malformed_lines, 2);
    assert_eq!(
        render(&plan)["candidates"],
        render(&whole)["candidates"],
        "the records around the corrupt lines are read as before"
    );
}

#[test]
fn a_paginated_line_without_an_ordinal_is_not_a_record() {
    let text = String::from_utf8(record("v0.160.1/paginated.jsonl")).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut value: Value = serde_json::from_str(&lines[1]).unwrap();
    value.as_object_mut().unwrap().remove("ordinal");
    lines[1] = value.to_string();
    let plan = plan_whole((lines.join("\n") + "\n").as_bytes(), Finality::Final);
    assert_eq!(plan.drift.malformed_lines, 1);
}

#[test]
fn unsupported_formats_fail_loudly() {
    let read = |bytes: &[u8]| RolloutWindow::from_record(bytes, &JsonlCursor::start("r"), None);
    assert_eq!(
        read(&record("v0.31.0/pre-envelope.jsonl")).unwrap_err(),
        CodexError::PreEnvelope
    );
    assert_eq!(
        read(&record("v0.160.1/unknown-history-mode.jsonl")).unwrap_err(),
        CodexError::UnknownHistoryMode
    );
    let future = String::from_utf8(record("v0.160.1/paginated.jsonl"))
        .unwrap()
        .replacen(
            "\"cli_version\":\"0.160.1\"",
            "\"cli_version\":\"1.0.0\"",
            1,
        );
    assert!(matches!(
        read(future.as_bytes()).unwrap_err(),
        CodexError::Version
    ));
    let error = read(&record("v0.31.0/pre-envelope.jsonl"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("older than Codex 0.32"),
        "{error}: the refusal names the format, never a value"
    );
}

#[test]
fn an_oversized_line_is_counted_not_cut() {
    let bytes = record("v0.160.1/paginated.jsonl");
    let text = String::from_utf8(bytes).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let big = json!({
        "timestamp": "2026-01-01T00:00:07Z",
        "ordinal": 7,
        "type": "event_msg",
        "payload": {"type": "token_count", "info": "x".repeat(codex::rollout::MAX_LINE_BYTES)},
    });
    lines.insert(7, big.to_string());
    let plan = plan_whole((lines.join("\n") + "\n").as_bytes(), Finality::Final);
    assert_eq!(plan.drift.malformed_lines, 1);
}

// ---- subagents (#192) ----------------------------------------------------------------

const ROOT_THREAD: &str = "00000000-0000-7000-8000-00000000c010";
const CHILD: &str = "00000000-0000-7000-8000-00000000c011";
const GRANDCHILD: &str = "00000000-0000-7000-8000-00000000c012";

#[test]
fn the_parent_names_its_children_and_the_spawning_call() {
    let plan = plan_whole(&record("v0.160.1/family-root.jsonl"), Finality::Final);
    assert_eq!(plan.parent, None);
    assert_eq!(plan.children.len(), 1, "{:#}", render(&plan));
    let child = &plan.children[0];
    assert_eq!(child.agent_id, CHILD);
    assert_eq!(child.spawn_call_id.as_deref(), Some("call_spawn_a"));
    assert_eq!(child.spawn_key.as_deref(), Some("resp:resp_root_1"));
    // The follow-up `send_message` continues the same child: no second
    // relation, and the grandchild is its parent's, not the root's.
    assert!(plan.children.iter().all(|c| c.agent_id != GRANDCHILD));
}

#[test]
fn a_child_skips_its_inherited_prefix_and_takes_its_task() {
    let bytes = record("v0.160.1/family-child.jsonl");
    let w = window(&bytes, &JsonlCursor::start("rollout"), None);
    assert_eq!(w.meta.title_seed().as_deref(), Some("Ada (worker)"));
    assert_eq!(w.meta.session_id, ROOT_THREAD);
    let plan = plan_with(&w, Finality::Final, None);
    let parent = plan.parent.as_ref().unwrap();
    assert_eq!(parent.agent_id, ROOT_THREAD);
    // Its own responses only; none of the parent's, though it inherited one
    // with the parent's response id.
    let keys: Vec<&str> = plan.candidates.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, ["resp:resp_a_1", "resp:resp_a_2", "resp:resp_a_3"]);
    assert_eq!(plan.candidates[0].stimulus[0].kind, PartKind::Task);
    assert_eq!(plan.candidates[0].stimulus[0].text, "Write the parser.");
    assert_eq!(plan.candidates[0].parent, None);
    // The follow-up is a task in the same conversation, after its earlier
    // responses.
    let follow_up = &plan.candidates[2];
    assert_eq!(follow_up.stimulus[0].kind, PartKind::Task);
    assert_eq!(follow_up.parent.as_ref(), Some(&plan.candidates[1].id));
    assert_eq!(plan.first_prompt, None, "a task is no person's prompt");
    // It names its own child, the grandchild.
    assert_eq!(plan.children.len(), 1);
    assert_eq!(plan.children[0].agent_id, GRANDCHILD);
    assert_eq!(
        plan.children[0].spawn_call_id.as_deref(),
        Some("call_spawn_b")
    );
}

#[test]
fn a_nested_child_keeps_its_own_parent_and_reports_its_commit() {
    let plan = plan_whole(&record("v0.160.1/family-grandchild.jsonl"), Finality::Final);
    assert_eq!(plan.parent.as_ref().unwrap().agent_id, CHILD);
    assert_eq!(plan.candidates[0].commit_candidates, [COMMIT]);
}

#[test]
fn housekeeping_threads_are_not_captured_and_a_review_is_a_child() {
    for scenario in [
        "v0.160.1/compact-thread.jsonl",
        "v0.160.1/guardian-thread.jsonl",
    ] {
        let bytes = record(scenario);
        let w = window(&bytes, &JsonlCursor::start("rollout"), None);
        assert!(!w.meta.kind.is_captured(), "{scenario}");
        let plan = plan_with(&w, Finality::Final, None);
        assert!(plan.candidates.is_empty(), "{scenario}");
        assert_eq!(plan.resume.byte_offset, bytes.len() as u64);
    }
    let bytes = record("v0.160.1/review-thread.jsonl");
    let w = window(&bytes, &JsonlCursor::start("rollout"), None);
    assert_eq!(w.meta.kind, ThreadKind::Review);
    let plan = plan_with(&w, Finality::Final, None);
    assert_eq!(plan.parent.as_ref().unwrap().agent_id, ROOT_THREAD);
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].stimulus[0].kind, PartKind::Task);
}

#[test]
fn a_fork_skips_the_copied_history_and_names_its_source() {
    let plan = plan_whole(&record("v0.160.1/forked.jsonl"), Finality::Final);
    let parent = plan.parent.as_ref().unwrap();
    assert_eq!(format!("{:?}", parent.kind), "Fork");
    assert_eq!(parent.agent_id, "00000000-0000-7000-8000-00000000c002");
    assert_eq!(
        plan.candidates
            .iter()
            .map(|c| c.key.as_str())
            .collect::<Vec<_>>(),
        ["resp:resp_fork_1"]
    );
    assert_eq!(plan.candidates[0].stimulus[0].kind, PartKind::Prompt);
}

#[test]
fn a_reverted_thread_starts_at_its_history_base() {
    let bytes = record("v0.160.1/reverted.jsonl");
    let w = window(&bytes, &JsonlCursor::start("rollout"), None);
    assert_eq!(
        w.meta.own_history_start(),
        Some(SourcePosition::Ordinal(10))
    );
    let plan = plan_with(&w, Finality::Final, None);
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].key, "resp:resp_rev_1");
}

#[test]
fn the_cursor_carries_the_rollouts_identity_and_refuses_another() {
    let paginated = record("v0.160.1/paginated.jsonl");
    let plan = plan_whole(&paginated, Finality::Final);
    assert!(plan.resume.file_id.is_some());
    assert!(plan.resume.last_ordinal.is_some());
    let other = record("v0.160.1/family-root.jsonl");
    assert_eq!(
        RolloutWindow::from_record(&other, &plan.resume, None).unwrap_err(),
        CodexError::OtherRollout
    );
    let short = &paginated[..plan.resume.byte_offset as usize - 1];
    let mut past = plan.resume.clone();
    past.file_id = None;
    past.byte_offset = paginated.len() as u64 + 1;
    assert_eq!(
        RolloutWindow::from_record(short, &past, None).unwrap_err(),
        CodexError::CursorPastEnd
    );
}

// ---- review findings on PR 245 -----------------------------------------------------

/// A turn's end closes every response of the turn, not only its last: a
/// call that never got a result does not hold back the responses after it.
#[test]
fn a_turn_end_closes_every_response_of_the_turn() {
    let bytes = record("v0.160.1/unanswered-call.jsonl");
    let plan = plan_whole(&bytes, Finality::Incremental);
    let keys: Vec<&str> = plan.candidates.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, ["resp:resp_unans_1", "resp:resp_unans_2"]);
    assert_eq!(
        format!("{:?}", plan.candidates[0].tools[0].status),
        "Failure"
    );
    // The last response has nothing after it yet: it waits.
    assert_eq!(plan.pending, 1);
}

/// Harness context in a tag no version has used yet is not recorded (the
/// check fails closed), and a tool result whose call the rollout does not
/// hold still ends the response under way.
#[test]
fn unknown_context_tags_stay_out_and_an_orphan_result_ends_its_response() {
    let plan = plan_whole(
        &record("v0.120.0/unknown-context-tag.jsonl"),
        Finality::Final,
    );
    assert_eq!(plan.drift.skipped.get("harness_context"), Some(&3));
    let c = &plan.candidates;
    assert_eq!(c.len(), 2, "{:#}", render(&plan));
    assert_eq!(c[0].response.as_deref(), Some("Reading it now."));
    let first: Vec<PartKind> = c[0].stimulus.iter().map(|p| p.kind).collect();
    assert_eq!(first, [PartKind::Prompt]);
    assert_eq!(c[1].response.as_deref(), Some("The log is clean."));
    assert_eq!(c[1].stimulus.len(), 1);
    assert_eq!(c[1].stimulus[0].kind, PartKind::ToolResult);
    assert_eq!(c[1].stimulus[0].name, None);
}

/// A review's text is Codex's request to review, never a person's prompt,
/// whether or not its rollout names the thread that started it.
#[test]
fn a_review_without_a_parent_takes_its_request_as_a_task() {
    let plan = plan_whole(
        &record("v0.160.1/review-without-parent.jsonl"),
        Finality::Final,
    );
    assert_eq!(plan.parent, None);
    assert_eq!(plan.candidates[0].stimulus[0].kind, PartKind::Task);
    assert_eq!(plan.first_prompt, None);
}

/// The contract for a response larger than the window: the planner never
/// closes it early, so the cursor stays where the window began, which the
/// engine reads as a stall and answers with a window twice as large (see
/// `harness::engine`). Once the window holds the whole response, it closes.
#[test]
fn a_response_larger_than_the_window_waits_for_a_larger_one() {
    let bytes = record("v0.160.1/paginated.jsonl");
    let whole = plan_whole(&bytes, Finality::Final);
    let first = &whole.candidates[0];
    let SourcePosition::Ordinal(_) = first.start else {
        panic!("a paginated response starts at an ordinal")
    };
    // From the start, with windows smaller than the first response.
    let start = JsonlCursor::start("rollout");
    let mut size = 64;
    let mut stalls = 0;
    let plan = loop {
        let w = window(&bytes, &start, Some(size));
        assert!(w.end > start.byte_offset, "a window always reads a line");
        let plan = plan_with(&w, Finality::Incremental, None);
        if !plan.candidates.is_empty() {
            break plan;
        }
        assert_eq!(plan.resume.byte_offset, start.byte_offset, "no early close");
        assert!(plan.pending <= 1);
        stalls += 1;
        size *= 2;
    };
    assert!(stalls > 0, "the first window was smaller than the response");
    assert_eq!(plan.candidates[0].id, first.id);
    assert_eq!(
        render(&plan)["candidates"][0],
        render(&whole)["candidates"][0]
    );
}

/// A line inherited from another thread is skipped by its own unit: a byte
/// position from the reader and an ordinal from the rollout are never
/// compared with each other.
#[test]
fn inherited_positions_of_different_kinds_are_each_applied() {
    let bytes = record("v0.160.1/family-child.jsonl");
    let w = window(&bytes, &JsonlCursor::start("rollout"), None);
    // The rollout's own boundary is ordinal 4. A byte position from the
    // reader that lies before every line changes nothing; one past the first
    // own response skips it too.
    let early = plan_with(&w, Finality::Final, Some(&SourcePosition::Byte(1)));
    assert_eq!(early.candidates.len(), 3);
    let own_second = w
        .lines
        .iter()
        .find(|line| line.ordinal == Some(11))
        .unwrap()
        .offset;
    let late = plan_with(&w, Finality::Final, Some(&SourcePosition::Byte(own_second)));
    assert_eq!(
        late.candidates
            .iter()
            .map(|c| c.key.as_str())
            .collect::<Vec<_>>(),
        ["resp:resp_a_2", "resp:resp_a_3"]
    );
}

/// Codex 0.177.4 encrypts what a subagent is asked (`spawn_agent`'s
/// `message`, and the encrypted part of the child's `agent_message`): no
/// call's arguments keep an encrypted or opaque value, or a field the tool's
/// allow-list does not name; each such field stays, holding a placeholder.
#[test]
fn encrypted_and_unlisted_call_arguments_are_never_kept() {
    let plan = plan_whole(&record("v0.177.4/spawn-root.jsonl"), Finality::Final);
    let tools: Vec<_> = plan
        .candidates
        .iter()
        .flat_map(|c| c.tools.iter())
        .collect();
    let spawn = tools
        .iter()
        .find(|tool| tool.name == "collaboration.spawn_agent")
        .unwrap();
    let arguments: Value = serde_json::from_str(&spawn.arguments).unwrap();
    assert_eq!(arguments["task_name"], "greet");
    assert_eq!(arguments["agent_type"], "worker");
    assert_eq!(arguments["message"], "[cvc: encrypted, not recorded]");
    assert_eq!(arguments["fixture_unlisted"], "[cvc: not recorded]");
    let wait = tools
        .iter()
        .find(|tool| tool.name == "collaboration.wait_agent")
        .unwrap();
    let arguments: Value = serde_json::from_str(&wait.arguments).unwrap();
    assert_eq!(arguments["timeout_ms"], 30000);
    assert_eq!(
        arguments["fixture_sealed"],
        "[cvc: encrypted, not recorded]"
    );
    for scenario in ["v0.177.4/spawn-root.jsonl", "v0.177.4/spawn-child.jsonl"] {
        let rendered = render(&plan_whole(&record(scenario), Finality::Final)).to_string();
        assert!(!rendered.contains("gAAAAAB"), "{scenario}");
    }
}

/// A Codex 0.177.4 subagent's task is the plain-text part of the
/// `agent_message` it was sent; the encrypted part is a placeholder.
#[test]
fn a_subagents_task_is_the_plain_text_of_the_message_it_was_sent() {
    let plan = plan_whole(&record("v0.177.4/spawn-child.jsonl"), Finality::Final);
    let first = &plan.candidates[0];
    assert_eq!(first.stimulus.len(), 1, "{:?}", first.stimulus);
    assert_eq!(first.stimulus[0].kind, PartKind::Task);
    assert_eq!(
        first.stimulus[0].text,
        "Message Type: NEW_TASK\nTask name: /root/greet\nSender: /root\nPayload:\n[encrypted]"
    );
    assert_eq!(format!("{:?}", first.author), "Human");
}

/// A code-mode `exec` whose script is exactly one `tools.exec_command` call
/// with a literal command is that shell command: its output, the command's
/// own output inside the script's result, names the commit even when no
/// `CommandExecution` item says so.
#[test]
fn a_code_mode_exec_of_one_literal_command_reports_its_commit() {
    let plan = plan_whole(&record("v0.177.4/spawn-root.jsonl"), Finality::Final);
    let committing = plan
        .candidates
        .iter()
        .find(|c| c.tools.iter().any(|tool| tool.name == "exec"))
        .unwrap();
    assert_eq!(committing.commit_candidates, ["0a1b2c3d4e5f"]);
}

/// A token split from its parts at run time, so that no token-shaped string
/// is in the source.
fn fernet_like() -> String {
    ["gAAAAA", "Bfixture-opaque-", &"QUJD".repeat(30)].concat()
}

fn synthetic(lines: &[Value], subagent: bool) -> Vec<u8> {
    let thread = "00000000-0000-7000-8000-00000000c0e1";
    let mut meta = json!({"id": thread, "session_id": thread, "timestamp": "2026-01-01T00:00:00.000Z",
        "cwd": ROOT, "cli_version": "0.177.4", "source": "exec", "history_mode": "paginated"});
    if subagent {
        meta["source"] = json!({"subagent": {"thread_spawn": {"parent_thread_id": "00000000-0000-7000-8000-00000000c0e0", "depth": 1}}});
        meta["parent_thread_id"] = json!("00000000-0000-7000-8000-00000000c0e0");
    }
    let mut text = json!({"timestamp": "2026-01-01T00:00:00.000Z", "ordinal": 0, "type": "session_meta", "payload": meta}).to_string() + "\n";
    for (n, payload) in lines.iter().enumerate() {
        let (kind, payload) = (payload["kind"].as_str().unwrap(), &payload["payload"]);
        text.push_str(&json!({"timestamp": "2026-01-01T00:00:01.000Z", "ordinal": n + 1, "type": kind, "payload": payload}).to_string());
        text.push('\n');
    }
    text.into_bytes()
}

/// The allow-listed `message` of a delegation tool fails closed: any long
/// run of base64 characters is taken for an encrypted payload, Fernet or
/// not; text with white space is kept.
#[test]
fn a_delegation_message_that_looks_encoded_is_never_kept() {
    let encoded =
        "QWxsIHRoZSB3b3JsZCdzIGEgc3RhZ2UsIGFuZCBhbGwgdGhlIG1lbi_and-women-merely-players+/=";
    let plain = "Add the greeting to greet.py and run the tests.";
    let bytes = synthetic(
        &[
            json!({"kind": "response_item", "payload": {"type": "function_call", "namespace": "collaboration", "name": "spawn_agent",
                "arguments": json!({"task_name": "a", "message": encoded}).to_string(), "call_id": "c1"}}),
            json!({"kind": "response_item", "payload": {"type": "function_call", "namespace": "collaboration", "name": "send_message",
                "arguments": json!({"target": "/root/a", "message": plain}).to_string(), "call_id": "c2"}}),
        ],
        false,
    );
    let plan = plan_whole(&bytes, Finality::Final);
    let arguments: Vec<Value> = plan
        .candidates
        .iter()
        .flat_map(|c| c.tools.iter())
        .map(|tool| serde_json::from_str(&tool.arguments).unwrap())
        .collect();
    assert_eq!(arguments[0]["message"], "[cvc: encrypted, not recorded]");
    assert_eq!(arguments[0]["task_name"], "a");
    assert_eq!(arguments[1]["message"], plain);
}

/// A token inside a larger text (arguments that are not JSON, a tool's
/// output, a message another agent sent) is replaced, and only the token.
#[test]
fn a_token_inside_a_larger_text_is_replaced_and_the_rest_kept() {
    let token = fernet_like();
    let root = synthetic(
        &[
            json!({"kind": "event_msg", "payload": {"type": "item_completed", "thread_id": "t", "turn_id": "t1",
                "item": {"type": "UserMessage", "id": "u", "content": [{"type": "text", "text": "go", "text_elements": []}]}}}),
            json!({"kind": "response_item", "payload": {"type": "function_call", "name": "exec_command",
                "arguments": format!("not json, but {token} inside"), "call_id": "c1"}}),
            json!({"kind": "token_usage_record", "payload": {"response_id": "resp_1"}}),
            json!({"kind": "response_item", "payload": {"type": "function_call_output", "call_id": "c1",
                "output": format!("Process exited with code 0\nOutput:\nsaw {token}.\n")}}),
            json!({"kind": "event_msg", "payload": {"type": "item_completed", "thread_id": "t", "turn_id": "t1",
                "item": {"type": "AgentMessage", "id": "a", "content": [{"type": "Text", "text": "done"}], "phase": "final_answer"}}}),
        ],
        false,
    );
    let child = synthetic(
        &[
            json!({"kind": "response_item", "payload": {"type": "agent_message", "author": "/root", "recipient": "/root/a",
                "content": [{"type": "input_text", "text": format!("Message Type: NEW_TASK\nPayload:\n{token} and more")}]}}),
            json!({"kind": "event_msg", "payload": {"type": "item_completed", "thread_id": "t", "turn_id": "t1",
                "item": {"type": "AgentMessage", "id": "a", "content": [{"type": "Text", "text": "ok"}], "phase": "final_answer"}}}),
        ],
        true,
    );
    let placeholder = "[cvc: encrypted, not recorded]";
    let root_plan = render(&plan_whole(&root, Finality::Final)).to_string();
    let child_plan = render(&plan_whole(&child, Finality::Final)).to_string();
    for rendered in [&root_plan, &child_plan] {
        assert!(!rendered.contains("gAAAAA"), "{rendered}");
        assert!(!rendered.contains("fixture-opaque"), "{rendered}");
    }
    assert!(
        root_plan.contains(&format!("not json, but {placeholder} inside")),
        "{root_plan}"
    );
    assert!(
        root_plan.contains(&format!("saw {placeholder}.")),
        "{root_plan}"
    );
    assert!(
        child_plan.contains(&format!("Payload:\\n{placeholder} and more")),
        "{child_plan}"
    );
}
