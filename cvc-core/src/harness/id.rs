//! Agent-harness identity: which agents CVC knows, how each is named in
//! storage, the conversation-id namespace each owns, and the passive consent
//! channel each is covered by.
//!
//! Every harness is provisioned here, whether or not this build has an
//! adapter for it, so that the capture-source values, the reserved
//! conversation-id prefixes and the consent channels are fixed once and the
//! adapters of later versions cannot disagree about them.
//!
//! # Conversation ids
//!
//! A new agent's conversation id is `<name>:<agent id>`, for example
//! `codex:<thread id>`. Claude Code's ids stay unprefixed (they were stored
//! before namespacing existed, and stored ids are never rewritten); its
//! prefix `claude-code:` is reserved for later use. A reserved prefix can be
//! written only by its own harness and by a pull ([`crate::privacy`] refuses
//! every other capture whose conversation id carries one), and a prefixed id
//! never contains `:agent-`, which is Claude Code's subagent convention and
//! which the TUI and the Reviewer parse.
//!
//! # Interaction ids
//!
//! A harness capture's interaction id is derived from the conversation id
//! and the harness's own stable key for the response
//! ([`derived_interaction_id`]), domain-separated by harness, so a response
//! re-read later maps to the same row.
use crate::models::InteractionId;
use crate::privacy::is_safe_identifier;
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

/// An agent harness CVC knows.
///
/// The order of the variants is the order of [`HarnessId::ALL`] and of the
/// channels an acknowledgement records; it is never reordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HarnessId {
    ClaudeCode,
    Codex,
    OpenCode,
    Cursor,
    Antigravity,
}

/// The longest conversation id any capture may have (the limit of
/// [`is_safe_identifier`]).
pub const MAX_CONVERSATION_ID_BYTES: usize = 256;

/// Claude Code's subagent convention, `<session>:agent-<id>`. Readers parse
/// it, so no other harness's id may contain it.
pub const SUBAGENT_MARKER: &str = ":agent-";

/// Why [`HarnessId::conversation_id`] refused an agent id.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdError {
    #[error("the agent id is empty")]
    Empty,
    #[error("the conversation id is longer than {MAX_CONVERSATION_ID_BYTES} bytes")]
    TooLong,
    #[error("the conversation id is not a safe identifier")]
    Unsafe,
    #[error("the conversation id contains the subagent marker \":agent-\"")]
    SubagentMarker,
    #[error("the conversation id carries a prefix reserved for another harness")]
    Reserved,
}

impl HarnessId {
    pub const ALL: [HarnessId; 5] = [
        HarnessId::ClaudeCode,
        HarnessId::Codex,
        HarnessId::OpenCode,
        HarnessId::Cursor,
        HarnessId::Antigravity,
    ];

    /// The harness's name on the command line, in cursor rows, lock files
    /// and consent channels.
    pub const fn name(self) -> &'static str {
        match self {
            HarnessId::ClaudeCode => "claude-code",
            HarnessId::Codex => "codex",
            HarnessId::OpenCode => "opencode",
            HarnessId::Cursor => "cursor",
            HarnessId::Antigravity => "antigravity",
        }
    }

    /// The harness's name for people.
    pub const fn display(self) -> &'static str {
        match self {
            HarnessId::ClaudeCode => "Claude Code",
            HarnessId::Codex => "Codex",
            HarnessId::OpenCode => "OpenCode",
            HarnessId::Cursor => "Cursor",
            HarnessId::Antigravity => "Antigravity",
        }
    }

    /// The value of `interactions.capture_source` for a capture by this
    /// harness. `claude_code` is what 0.7.x stores; it never changes.
    pub const fn capture_source_str(self) -> &'static str {
        match self {
            HarnessId::ClaudeCode => "claude_code",
            HarnessId::Codex => "codex",
            HarnessId::OpenCode => "opencode",
            HarnessId::Cursor => "cursor",
            HarnessId::Antigravity => "antigravity",
        }
    }

    /// The conversation-id prefix reserved for this harness: `<name>:`.
    pub const fn reserved_prefix(self) -> &'static str {
        match self {
            HarnessId::ClaudeCode => "claude-code:",
            HarnessId::Codex => "codex:",
            HarnessId::OpenCode => "opencode:",
            HarnessId::Cursor => "cursor:",
            HarnessId::Antigravity => "antigravity:",
        }
    }

    /// The prefix this harness's conversation ids carry. `None` for Claude
    /// Code, whose ids are unprefixed; its prefix is reserved all the same.
    pub const fn conversation_prefix(self) -> Option<&'static str> {
        match self {
            HarnessId::ClaudeCode => None,
            other => Some(other.reserved_prefix()),
        }
    }

    /// The passive consent channel a capture by this harness needs covered.
    pub const fn channel(self) -> PassiveChannel {
        PassiveChannel::Harness(self)
    }

    /// What a hook of this harness must print on stdout when cvc refuses it
    /// before any adapter runs (this build has none for the harness): `{}`
    /// for the agents that treat anything else as a failed hook (Cursor,
    /// Antigravity), nothing for the others. An adapter's own
    /// [`HookCaller::contract`](crate::harness::adapter::HookCaller::contract)
    /// for an event with no name agrees with it.
    pub const fn hook_contract(self) -> crate::harness::adapter::OutputContract {
        use crate::harness::adapter::OutputContract;
        match self {
            HarnessId::Cursor | HarnessId::Antigravity => OutputContract::EmptyObject,
            HarnessId::ClaudeCode | HarnessId::Codex | HarnessId::OpenCode => {
                OutputContract::Silent
            }
        }
    }

    /// The variables this harness sets in the environment of the commands
    /// its agent runs, which Git's hooks inherit, so that the post-commit hook
    /// can tell that a commit may have come from one of its sessions. Any one
    /// of them is enough. Empty for a harness whose marker is not confirmed.
    ///
    /// A marker only makes the post-commit hook print the line that names the
    /// commit (`to commit <sha>`), which is evidence for that session's own
    /// ingest to find in its own tool output. It never links anything: a
    /// marker that reaches a person's terminal (one opened from an agent's
    /// session, or an agent's embedded terminal) costs one line of output.
    /// Attribution trailers such as `Co-authored-by:` are never markers: they
    /// name no session and people remove them.
    pub const fn commit_markers(self) -> &'static [CommitMarker] {
        match self {
            HarnessId::ClaudeCode => &[CommitMarker::Flag("CLAUDECODE")],
            // The running thread (a subagent's own id); set since about
            // Codex 0.100, even under `shell_environment_policy.include_only`.
            HarnessId::Codex => &[CommitMarker::Id("CODEX_THREAD_ID")],
            // OpenCode 2.x sets it for its shell tool; for 1.x, which sets
            // only the process-wide `OPENCODE=1` (inherited by its embedded
            // terminal too), CVC's plugin is to inject it (#196).
            HarnessId::OpenCode => &[CommitMarker::Id("OPENCODE_SESSION_ID")],
            // The agent's shells set both in the `grok` CLI 2.0.25 (#199);
            // the desktop app's `CURSOR_AGENT=1` was seen in the Cursor 3.29
            // application bundle and is not documented.
            HarnessId::Cursor => &[
                CommitMarker::Flag("CURSOR_AGENT"),
                CommitMarker::Flag("GROK_AGENT"),
            ],
            // Every shell Antigravity's agent runs, sandboxed or not, and
            // the Git hooks its commands run (#203, Antigravity CLI 1.6.1).
            HarnessId::Antigravity => &[CommitMarker::Flag("ANTIGRAVITY_AGENT")],
        }
    }

    /// The harnesses one of whose [`commit_markers`](Self::commit_markers)
    /// is set in an environment, read through `var` (`std::env::var_os`, or
    /// a test's own table), in [`HarnessId::ALL`] order. Nested agents (Codex
    /// started from a Claude Code shell) set several; each is listed once.
    pub fn commit_markers_in(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<HarnessId> {
        Self::ALL
            .into_iter()
            .filter(|harness| {
                harness
                    .commit_markers()
                    .iter()
                    .any(|marker| marker.is_set(var(marker.variable()).as_deref()))
            })
            .collect()
    }

    /// The harness named `name` ([`HarnessId::name`]), exactly.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| h.name() == name)
    }

    /// The harness whose [`capture_source_str`](Self::capture_source_str) is
    /// `value`, exactly.
    pub fn from_capture_source_str(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|h| h.capture_source_str() == value)
    }

    /// The prefixed harness whose namespace `id` is in, read from the exact
    /// prefix. This is a label, not provenance: an imported conversation's id
    /// says what its publisher claimed. Claude Code ids are unprefixed, so
    /// they are never recognised here.
    pub fn from_conversation_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| {
            h.conversation_prefix()
                .and_then(|prefix| id.strip_prefix(prefix))
                .is_some_and(|rest| !rest.is_empty())
        })
    }

    /// Whether a capture by this harness joins its conversation's future
    /// sharing (see `CaptureSource::inherits_future_sharing`). Every harness
    /// observes the session of the conversation it records into, so all of
    /// them do. There is no catch-all arm: a new harness does not compile
    /// until it is decided here.
    pub(crate) const fn inherits_future_sharing(self) -> bool {
        match self {
            HarnessId::ClaudeCode
            | HarnessId::Codex
            | HarnessId::OpenCode
            | HarnessId::Cursor
            | HarnessId::Antigravity => true,
        }
    }

    /// Whether a capture by this harness renames an existing conversation
    /// (see `CaptureSource::refreshes_conversation_title`). Every harness
    /// keeps the title of the session it observes current. No catch-all arm.
    pub(crate) const fn refreshes_conversation_title(self) -> bool {
        match self {
            HarnessId::ClaudeCode
            | HarnessId::Codex
            | HarnessId::OpenCode
            | HarnessId::Cursor
            | HarnessId::Antigravity => true,
        }
    }

    /// Whether this harness's thoughts are linked to commits only by the
    /// commit evidence its own record holds (the commit a session's own tool
    /// output names, through the family rescue), and never by the post-commit
    /// linker's time window (`crate::linker`).
    ///
    /// The time window links every floating thought of the worktree that has
    /// no context items, so a finished session's responses written after its
    /// own commit, or responses a revert or a `/rewind` undid, would be
    /// claimed by the next commit someone else makes there; and one response
    /// whose context paths overlap the commit pulls its whole conversation in.
    /// A harness whose ingest stores commit evidence does not need the
    /// window, and must not be given it. Every harness does, Claude Code
    /// included since 0.8.0 (#256): a commit a person makes from an agent's
    /// edits links that agent's thoughts only when the session's own output
    /// names it. Links stored before are kept. No catch-all arm: a new
    /// harness does not compile until it is decided here.
    pub const fn links_only_by_own_commit_evidence(self) -> bool {
        match self {
            HarnessId::ClaudeCode
            | HarnessId::Codex
            | HarnessId::OpenCode
            | HarnessId::Cursor
            | HarnessId::Antigravity => true,
        }
    }

    /// The conversation id for the agent's own id `agent_id`: `<prefix><agent
    /// id>`, or `agent_id` unchanged for Claude Code.
    ///
    /// The result is a safe identifier of at most
    /// [`MAX_CONVERSATION_ID_BYTES`] bytes; a prefixed one never contains
    /// [`SUBAGENT_MARKER`], and an unprefixed one never starts with a prefix
    /// reserved for another harness.
    pub fn conversation_id(self, agent_id: &str) -> Result<String, IdError> {
        if agent_id.is_empty() {
            return Err(IdError::Empty);
        }
        let id = match self.conversation_prefix() {
            Some(prefix) => format!("{prefix}{agent_id}"),
            None => agent_id.to_owned(),
        };
        if id.len() > MAX_CONVERSATION_ID_BYTES {
            return Err(IdError::TooLong);
        }
        if !is_safe_identifier(&id) {
            return Err(IdError::Unsafe);
        }
        if self.conversation_prefix().is_some() && id.contains(SUBAGENT_MARKER) {
            return Err(IdError::SubagentMarker);
        }
        match is_reserved_conversation_id(&id) {
            Some(owner) if owner != self => Err(IdError::Reserved),
            _ => Ok(id),
        }
    }

    /// The domain string of [`derived_interaction_id`] for this harness.
    fn interaction_domain(self) -> String {
        format!("cvc.{}.interaction/v1\0", self.name())
    }
}

impl std::fmt::Display for HarnessId {
    /// The harness's name for people ([`HarnessId::display`]).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display())
    }
}

/// An environment variable an agent sets for the commands it runs (see
/// [`HarnessId::commit_marker`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitMarker {
    /// A flag: set only when its value is exactly `1`.
    Flag(&'static str),
    /// A session or thread id: set when its value is not empty and not only
    /// white space. The value is never read further, and never printed.
    Id(&'static str),
}

impl CommitMarker {
    /// The variable's name.
    pub const fn variable(self) -> &'static str {
        match self {
            CommitMarker::Flag(name) | CommitMarker::Id(name) => name,
        }
    }

    /// Whether `value`, the variable's value in an environment (`None` when
    /// it is unset), sets the marker.
    pub fn is_set(self, value: Option<&std::ffi::OsStr>) -> bool {
        let Some(value) = value else {
            return false;
        };
        match self {
            CommitMarker::Flag(_) => value == "1",
            CommitMarker::Id(_) => value
                .as_encoded_bytes()
                .iter()
                .any(|byte| !byte.is_ascii_whitespace()),
        }
    }
}

/// The variable of every [`HarnessId::commit_markers`] there is, so that a
/// test that runs `cvc` or Git's hooks can keep the agent it runs in from
/// changing their output.
pub fn commit_marker_variables() -> impl Iterator<Item = &'static str> {
    HarnessId::ALL.into_iter().flat_map(|harness| {
        harness
            .commit_markers()
            .iter()
            .map(|marker| marker.variable())
    })
}

/// The interaction id of the response `response_key` in `conversation_id`
/// captured by `harness`: the first 16 bytes of
/// `SHA-256("cvc.<name>.interaction/v1" 0x00 conversation_id 0x00 response_key)`,
/// laid out as an RFC 9562 version 8 UUID.
///
/// For Claude Code this is byte for byte what 0.7.x derives
/// (`claude_code::transcript::derived_interaction_id`), so stored ids do not
/// change.
pub fn derived_interaction_id(
    harness: HarnessId,
    conversation_id: &str,
    response_key: &str,
) -> InteractionId {
    let mut hash = Sha256::new();
    hash.update(harness.interaction_domain().as_bytes());
    hash.update(conversation_id.as_bytes());
    hash.update(b"\0");
    hash.update(response_key.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    InteractionId::from_uuid(Uuid::from_bytes(bytes))
}

/// The harness whose reserved prefix `id` starts with, compared without
/// regard to ASCII case so that a look-alike such as `Codex:` is reserved as
/// well. Used to refuse captures, never to label one (see
/// [`HarnessId::from_conversation_id`]).
pub fn is_reserved_conversation_id(id: &str) -> Option<HarnessId> {
    HarnessId::ALL.into_iter().find(|h| {
        let prefix = h.reserved_prefix();
        id.len() >= prefix.len()
            && id.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    })
}

/// A passive capture channel: one that records without the model or the
/// person asking for each record, and so needs the repository's capture
/// acknowledgement to cover it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PassiveChannel {
    /// The VS Code extension's chat-session watcher and its notifications.
    Vscode,
    /// An agent harness's hooks and transcript ingestion.
    Harness(HarnessId),
}

impl PassiveChannel {
    /// Every channel, in the order an acknowledgement records them.
    pub const ALL: [PassiveChannel; 6] = [
        PassiveChannel::Vscode,
        PassiveChannel::Harness(HarnessId::ClaudeCode),
        PassiveChannel::Harness(HarnessId::Codex),
        PassiveChannel::Harness(HarnessId::OpenCode),
        PassiveChannel::Harness(HarnessId::Cursor),
        PassiveChannel::Harness(HarnessId::Antigravity),
    ];

    /// What an acknowledgement that records no channel list covers: the
    /// channels cvc 0.7.1 and 0.7.2 described when they asked for it. Every
    /// acknowledgement covers at least these.
    pub const LEGACY_COVERED: [PassiveChannel; 2] = [
        PassiveChannel::Vscode,
        PassiveChannel::Harness(HarnessId::ClaudeCode),
    ];

    /// The channel's name in `privacy.json`.
    pub const fn name(self) -> &'static str {
        match self {
            PassiveChannel::Vscode => "vscode",
            PassiveChannel::Harness(harness) => harness.name(),
        }
    }

    /// The channel's name for people.
    pub const fn display(self) -> &'static str {
        match self {
            PassiveChannel::Vscode => "VS Code",
            PassiveChannel::Harness(harness) => harness.display(),
        }
    }

    /// The channel named `name`, exactly.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    /// What capture through this channel reads and records, as the capture
    /// acknowledgement shows it before the typed phrase. `None` when this
    /// build cannot capture through the channel; such a channel cannot be
    /// acknowledged ([`crate::privacy::acknowledge_capture_channels`]
    /// refuses it), so an acknowledgement never covers an adapter that did
    /// not exist when it was given.
    ///
    /// A channel name stands for exactly the scope its notice describes. A
    /// later version that reads more through a channel (another record, other
    /// fields) gives it a new name, such as `codex/2`, with a notice of its
    /// own, so that acknowledgements of the old scope do not cover the new
    /// one. Each harness's lane adds its notice together with its adapter.
    pub const fn notice(self) -> Option<&'static str> {
        match self {
            PassiveChannel::Vscode => Some(
                "VS Code: the CVC extension reads the GitHub Copilot chat session files that VS Code keeps for this workspace, and records each chat request: your prompt, Copilot's response, the reasoning the chat exposes and the model's name.",
            ),
            PassiveChannel::Harness(HarnessId::ClaudeCode) => Some(
                "Claude Code: CVC's hooks, and `cvc ingest claude-code`, read the transcript of each Claude Code session started in this repository, with its subagents' transcripts and their .meta.json descriptions, and record each response: prompts, the tool output Claude read (file contents, command output), responses, the reasoning the transcript exposes, tool calls with their arguments, the paths they touched and the session's title. A session is recorded whole, including its work in other folders and repositories.",
            ),
            PassiveChannel::Harness(HarnessId::Codex) => Some(
                "Codex: CVC's hooks, and `cvc ingest codex`, read Codex's own session records: the rollout of each Codex session started in this repository, with its subagents' rollouts (and Codex's thread index, for where each rollout is and which thread spawned which), and record each response: prompts, subagents' tasks, the tool output Codex read (file contents, command output), responses, Codex's summaries of the model's reasoning, tool calls with their arguments and the paths they touched. Codex's instructions and the context it adds (AGENTS.md files, environment details) and encrypted reasoning are not stored, and Codex's configuration, credential and log files are never opened. A session is recorded whole, including its work in other folders and repositories.",
            ),
            PassiveChannel::Harness(HarnessId::OpenCode) => Some(
                "OpenCode: CVC's OpenCode plugin, and `cvc ingest opencode`, read OpenCode's own database (opencode.db, read-only, only its session, message and part tables), and record each response of each OpenCode session started in this repository, with its child (subagent) sessions: prompts, subagents' tasks, the tool output OpenCode recorded (file contents, command output), responses, the reasoning the database holds, tool calls with their arguments and the paths they touched. Of every other session only its id and start directory are read, to tell where it started (and, of the child sessions of a session recorded here, their ids and creation times). OpenCode's account, credential, share and permission tables, its auth.json and its other files are never opened, and encrypted reasoning, signatures and attachment data are not stored. A session is recorded whole, including its work in other folders and repositories.",
            ),
            PassiveChannel::Harness(HarnessId::Antigravity) => Some(
                "Antigravity: CVC's hook, and `cvc ingest antigravity`, read the transcript of each Antigravity conversation started in this repository (transcript_full.jsonl, or transcript.jsonl, in Antigravity's brain directory), and record each response: prompts, the tool output Antigravity recorded (file contents, command output), responses, the reasoning the transcript exposes, tool calls with their arguments and the paths they touched. To find this repository's conversations, a scan also reads, from Antigravity's conversation index, each conversation's id, workspaces and parent. The context Antigravity adds to prompts and the environment values of credential-named variables are not stored, and Antigravity's settings, credential, log and conversation database files are never opened. A conversation is recorded whole, including its work in other folders and repositories.",
            ),
            PassiveChannel::Harness(HarnessId::Cursor) => Some(
                "Cursor (Grok Build): CVC's hooks, and `cvc ingest cursor`, keep each hook event of each session of Cursor's desktop app or of the grok CLI started in this repository (the prompt, each tool call with its arguments and output, the response and the reasoning the hooks deliver, and the start and end of each subagent) in a spool in this repository's CVC directory until it is recorded, read the session's agent transcript (in ~/.grok/agent-host or ~/.cursor/projects), and record each prompt's turn: prompts, subagents' tasks, the tool output the hooks delivered (file contents, command output), responses, the reasoning the hooks expose, tool calls with their arguments and the paths they touched. Of each hook payload only those fields and the session's ids are read, never your e-mail address. The environment values of credential-named variables are not stored, and Cursor's and Grok's settings, credential and state files (state.vscdb, ai-code-tracking.db among them) are never opened. A session is recorded whole, including its work in other folders and repositories.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.into())
    }

    #[test]
    fn commit_markers_are_pinned() {
        let pinned: [(HarnessId, &[CommitMarker]); 5] = [
            (HarnessId::ClaudeCode, &[CommitMarker::Flag("CLAUDECODE")]),
            (HarnessId::Codex, &[CommitMarker::Id("CODEX_THREAD_ID")]),
            (
                HarnessId::OpenCode,
                &[CommitMarker::Id("OPENCODE_SESSION_ID")],
            ),
            (
                HarnessId::Cursor,
                &[
                    CommitMarker::Flag("CURSOR_AGENT"),
                    CommitMarker::Flag("GROK_AGENT"),
                ],
            ),
            (
                HarnessId::Antigravity,
                &[CommitMarker::Flag("ANTIGRAVITY_AGENT")],
            ),
        ];
        assert_eq!(pinned.len(), HarnessId::ALL.len());
        for (harness, markers) in pinned {
            assert_eq!(harness.commit_markers(), markers, "{harness}");
        }
        assert_eq!(
            commit_marker_variables().collect::<Vec<_>>(),
            [
                "CLAUDECODE",
                "CODEX_THREAD_ID",
                "OPENCODE_SESSION_ID",
                "CURSOR_AGENT",
                "GROK_AGENT",
                "ANTIGRAVITY_AGENT"
            ]
        );
    }

    #[test]
    fn each_marker_is_recognised_alone() {
        for (pairs, expected) in [
            (vec![("CLAUDECODE", "1")], vec![HarnessId::ClaudeCode]),
            (
                vec![("CODEX_THREAD_ID", "019a0000-0000-7000-8000-000000000001")],
                vec![HarnessId::Codex],
            ),
            (
                vec![("OPENCODE_SESSION_ID", "ses_0000000000000000000000000a")],
                vec![HarnessId::OpenCode],
            ),
            (vec![("CURSOR_AGENT", "1")], vec![HarnessId::Cursor]),
            (vec![("GROK_AGENT", "1")], vec![HarnessId::Cursor]),
            (
                vec![("CURSOR_AGENT", "1"), ("GROK_AGENT", "1")],
                vec![HarnessId::Cursor],
            ),
            (
                vec![("ANTIGRAVITY_AGENT", "1")],
                vec![HarnessId::Antigravity],
            ),
        ] {
            assert_eq!(HarnessId::commit_markers_in(env(&pairs)), expected);
        }
    }

    #[test]
    fn empty_or_unknown_marker_values_are_not_markers() {
        for pairs in [
            vec![],
            vec![("CLAUDECODE", "0")],
            vec![("CLAUDECODE", "")],
            vec![("CLAUDECODE", "true")],
            vec![("CLAUDECODE", " 1")],
            vec![("CURSOR_AGENT", "0")],
            vec![("CURSOR_AGENT", "yes")],
            vec![("CURSOR_AGENT", "")],
            vec![("GROK_AGENT", "0")],
            vec![("GROK_AGENT", "true")],
            vec![("CODEX_THREAD_ID", "")],
            vec![("CODEX_THREAD_ID", " \t\n")],
            vec![("OPENCODE_SESSION_ID", "")],
            // Variables that are not markers: OpenCode 1.x's process-wide
            // flags (its embedded terminal inherits them), Codex's root
            // session and per-call ids, Cursor's ids, and Antigravity's ids
            // (a hook process has its conversation id and no agent flag).
            vec![("OPENCODE", "1"), ("AGENT", "1"), ("AI_AGENT", "opencode")],
            vec![("CODEX_SESSION_ID", "s"), ("CODEX_TOOL_CALL_ID", "c")],
            vec![("CURSOR_CONVERSATION_ID", "c"), ("CURSOR_REQUEST_ID", "r")],
            // Grok's hook processes: a hook is not the agent's command.
            vec![("GROK_HOOK_EVENT", "stop"), ("GROK_SESSION_ID", "s")],
            vec![
                ("ANTIGRAVITY_CONVERSATION_ID", "c"),
                ("ANTIGRAVITY_ROOT_CONVERSATION_ID", "r"),
            ],
            vec![("ANTIGRAVITY_AGENT", "0")],
        ] {
            assert_eq!(
                HarnessId::commit_markers_in(env(&pairs)),
                Vec::<HarnessId>::new(),
                "{pairs:?}"
            );
        }
    }

    /// An id marker's value is never interpreted: an unfamiliar shape still
    /// says that the agent ran the command.
    #[test]
    fn an_id_marker_accepts_any_non_blank_value() {
        assert_eq!(
            HarnessId::commit_markers_in(env(&[("CODEX_THREAD_ID", "not-a-uuid")])),
            [HarnessId::Codex]
        );
        assert!(CommitMarker::Id("X").is_set(Some(std::ffi::OsStr::new(" x "))));
        assert!(!CommitMarker::Id("X").is_set(None));
        assert!(!CommitMarker::Flag("X").is_set(None));
    }

    /// Codex started from a Claude Code shell inherits both markers.
    #[test]
    fn nested_agents_list_every_marker() {
        assert_eq!(
            HarnessId::commit_markers_in(env(&[
                ("CLAUDECODE", "1"),
                ("CODEX_THREAD_ID", "t"),
                ("CURSOR_AGENT", "1"),
            ])),
            [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor]
        );
    }

    #[test]
    fn claude_code_ids_are_derived_exactly_as_before() {
        for (session, key) in [
            ("4f2a9c1e-0000-4000-8000-000000000001", "req_011CQ"),
            ("4f2a9c1e-0000-4000-8000-000000000001:agent-a1b2", "uuid:x"),
            ("", ""),
        ] {
            assert_eq!(
                derived_interaction_id(HarnessId::ClaudeCode, session, key),
                crate::claude_code::transcript::derived_interaction_id(session, key)
            );
        }
    }

    #[test]
    fn derived_ids_are_domain_separated_by_harness() {
        let ids: std::collections::HashSet<_> = HarnessId::ALL
            .into_iter()
            .map(|h| derived_interaction_id(h, "c", "k"))
            .collect();
        assert_eq!(ids.len(), HarnessId::ALL.len());
        // Version 8, RFC variant.
        let id = derived_interaction_id(HarnessId::Codex, "codex:t", "resp:r").to_string();
        assert_eq!(&id[14..15], "8");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn names_round_trip_and_are_pinned() {
        let pinned = [
            (
                HarnessId::ClaudeCode,
                "claude-code",
                "claude_code",
                "Claude Code",
            ),
            (HarnessId::Codex, "codex", "codex", "Codex"),
            (HarnessId::OpenCode, "opencode", "opencode", "OpenCode"),
            (HarnessId::Cursor, "cursor", "cursor", "Cursor"),
            (
                HarnessId::Antigravity,
                "antigravity",
                "antigravity",
                "Antigravity",
            ),
        ];
        assert_eq!(pinned.len(), HarnessId::ALL.len());
        for (h, name, source, display) in pinned {
            assert_eq!(h.name(), name);
            assert_eq!(h.capture_source_str(), source);
            assert_eq!(h.display(), display);
            assert_eq!(h.reserved_prefix(), format!("{name}:"));
            assert_eq!(HarnessId::from_name(name), Some(h));
            assert_eq!(HarnessId::from_capture_source_str(source), Some(h));
            assert_eq!(PassiveChannel::from_name(name), Some(h.channel()));
        }
        assert_eq!(
            PassiveChannel::from_name("vscode"),
            Some(PassiveChannel::Vscode)
        );
        assert_eq!(HarnessId::from_name("Codex"), None);
    }

    /// #256: the post-commit linker's window links no harness's thoughts,
    /// Claude Code's included.
    #[test]
    fn every_harness_links_only_by_its_own_commit_evidence() {
        for harness in HarnessId::ALL {
            assert!(harness.links_only_by_own_commit_evidence(), "{harness}");
        }
    }

    #[test]
    fn conversation_ids_are_namespaced_and_checked() {
        assert_eq!(
            HarnessId::Codex.conversation_id("019a-thread").unwrap(),
            "codex:019a-thread"
        );
        assert_eq!(
            HarnessId::OpenCode.conversation_id("ses_abc").unwrap(),
            "opencode:ses_abc"
        );
        // Claude Code ids are unchanged, its subagent convention included.
        assert_eq!(
            HarnessId::ClaudeCode
                .conversation_id("s1:agent-a1")
                .unwrap(),
            "s1:agent-a1"
        );
        assert_eq!(
            HarnessId::ClaudeCode
                .conversation_id("claude-code:x")
                .unwrap(),
            "claude-code:x"
        );
        assert_eq!(
            HarnessId::ClaudeCode.conversation_id("codex:x"),
            Err(IdError::Reserved)
        );
        assert_eq!(HarnessId::Codex.conversation_id(""), Err(IdError::Empty));
        assert_eq!(
            HarnessId::Codex.conversation_id("a:agent-b"),
            Err(IdError::SubagentMarker)
        );
        assert_eq!(
            HarnessId::Codex.conversation_id("a b"),
            Err(IdError::Unsafe)
        );
        assert_eq!(
            HarnessId::Codex.conversation_id(&"x".repeat(251)),
            Err(IdError::TooLong)
        );
        assert!(HarnessId::Codex.conversation_id(&"x".repeat(250)).is_ok());
    }

    #[test]
    fn reserved_prefixes_ignore_case_but_labels_do_not() {
        assert_eq!(
            is_reserved_conversation_id("codex:1"),
            Some(HarnessId::Codex)
        );
        assert_eq!(
            is_reserved_conversation_id("CODEX:1"),
            Some(HarnessId::Codex)
        );
        assert_eq!(
            is_reserved_conversation_id("Claude-Code:1"),
            Some(HarnessId::ClaudeCode)
        );
        assert_eq!(is_reserved_conversation_id("codex"), None);
        assert_eq!(is_reserved_conversation_id("codexx:1"), None);
        assert_eq!(is_reserved_conversation_id("session-codex:1"), None);
        assert_eq!(is_reserved_conversation_id(""), None);
        assert_eq!(is_reserved_conversation_id("é"), None);

        assert_eq!(
            HarnessId::from_conversation_id("codex:1"),
            Some(HarnessId::Codex)
        );
        assert_eq!(HarnessId::from_conversation_id("CODEX:1"), None);
        assert_eq!(HarnessId::from_conversation_id("codex:"), None);
        assert_eq!(HarnessId::from_conversation_id("claude-code:1"), None);
    }

    #[test]
    fn channels_are_ordered_and_legacy_coverage_is_pinned() {
        let names: Vec<_> = PassiveChannel::ALL.iter().map(|c| c.name()).collect();
        assert_eq!(
            names,
            [
                "vscode",
                "claude-code",
                "codex",
                "opencode",
                "cursor",
                "antigravity"
            ]
        );
        let legacy: Vec<_> = PassiveChannel::LEGACY_COVERED
            .iter()
            .map(|c| c.name())
            .collect();
        assert_eq!(legacy, ["vscode", "claude-code"]);
        let mut sorted = PassiveChannel::ALL;
        sorted.sort();
        assert_eq!(sorted, PassiveChannel::ALL);
    }

    #[test]
    fn only_channels_this_build_captures_through_have_a_notice() {
        let noticed: Vec<_> = PassiveChannel::ALL
            .into_iter()
            .filter(|c| c.notice().is_some())
            .collect();
        assert_eq!(
            noticed,
            [
                PassiveChannel::Vscode,
                PassiveChannel::Harness(HarnessId::ClaudeCode),
                PassiveChannel::Harness(HarnessId::Codex),
                PassiveChannel::Harness(HarnessId::OpenCode),
                PassiveChannel::Harness(HarnessId::Cursor),
                PassiveChannel::Harness(HarnessId::Antigravity),
            ]
        );
        for channel in noticed {
            let notice = channel.notice().unwrap();
            assert!(notice.starts_with(channel.display()), "{notice}");
        }
    }
}
