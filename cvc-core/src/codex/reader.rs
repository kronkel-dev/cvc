//! Reading a rollout from disk, read-only: the reader side of the planner
//! ([`super::rollout`]).
//!
//! * A rollout is opened once per read, without following a link (on Unix
//!   with `O_NOFOLLOW | O_NONBLOCK | O_NOCTTY`, then checked on the handle),
//!   and refused unless it is a regular file.
//! * A `.jsonl.zst` rollout (Codex compresses rollouts older than a week) is
//!   decoded in memory, bounded; offsets count the decoded stream, so a
//!   cursor taken on the plain file stays valid on its compressed copy and
//!   back.
//! * A plain rollout is read in parts: its first line, the `turn_context`
//!   line the cursor carries the position of, and the window from the
//!   cursor on, so that a hook's run reads it window by window. A
//!   compressed rollout's first line is decoded alone, as a stream
//!   ([`first_line`]); placing a cursor walks lines, each bounded.
//! * Where the cursor was taken on another first line, or no longer lands on
//!   a line boundary, the rollout was replaced, and the next epoch opens:
//!   a reverted thread (its new file names the prefix it keeps in
//!   `history_base`, or is a revert file, `…-<thread>_<rollout id>.jsonl`,
//!   that keeps none) is read from its start, its inherited records skipped
//!   by the planner; a rollout rewritten in place or migrated to a new layout
//!   resumes by ordinal, after the last ordinal the cursor read, so that
//!   nothing already recorded is planned again. A cursor without an ordinal
//!   (the legacy format) cannot be placed in the new file and resumes at its
//!   end.
use super::rollout::{
    turn_context_offset, CodexError, Generation, RolloutWindow, ThreadMeta, WindowParts,
    MAX_LINE_BYTES, TURN_CONTEXT_CARRY,
};
use crate::harness::cursor::{EpochReason, JsonlCursor};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::path::Path;

/// The most of a rollout one read holds, and the most a compressed rollout
/// is decoded to.
pub const MAX_READ_BYTES: u64 = 512 * 1024 * 1024;
/// How much is read at a time while looking for the end of a line.
const CHUNK: usize = 64 * 1024;

/// Why a rollout could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Codex(#[from] CodexError),
    #[error("{0} is not a regular file")]
    NotRegularFile(std::path::PathBuf),
    #[error("the rollout is larger than cvc reads in one pass (512 MiB)")]
    TooLarge,
    #[error("the compressed rollout cannot be decoded")]
    Undecodable,
}

/// An opened rollout.
pub enum Body {
    File { file: fs::File, len: u64 },
    Memory(Vec<u8>),
}

/// `path` opened for reading if it is a regular file, never through a link.
#[cfg(unix)]
pub fn open_regular(path: &Path) -> Result<fs::File, ReadError> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP) => ReadError::NotRegularFile(path.to_path_buf()),
            _ => ReadError::Io(error),
        })?;
    if !file.metadata()?.is_file() {
        return Err(ReadError::NotRegularFile(path.to_path_buf()));
    }
    Ok(file)
}

#[cfg(not(unix))]
pub fn open_regular(path: &Path) -> Result<fs::File, ReadError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(ReadError::NotRegularFile(path.to_path_buf()));
    }
    let file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(ReadError::NotRegularFile(path.to_path_buf()));
    }
    Ok(file)
}

/// Every zstd frame of `input`, decoded, up to [`MAX_READ_BYTES`].
pub fn decode_zstd(input: impl Read) -> Result<Vec<u8>, ReadError> {
    decode_zstd_within(input, MAX_READ_BYTES)
}

/// Every zstd frame of `input`, decoded, up to `limit` bytes:
/// [`ReadError::TooLarge`] beyond it.
fn decode_zstd_within(input: impl Read, limit: u64) -> Result<Vec<u8>, ReadError> {
    let mut input = io::BufReader::new(input);
    let mut decoded = Vec::new();
    while !input.fill_buf()?.is_empty() {
        let decoder = ruzstd::decoding::StreamingDecoder::new(&mut input)
            .map_err(|_| ReadError::Undecodable)?;
        let room = limit + 1 - decoded.len() as u64;
        decoder
            .take(room)
            .read_to_end(&mut decoded)
            .map_err(|_| ReadError::Undecodable)?;
        if decoded.len() as u64 > limit {
            return Err(ReadError::TooLarge);
        }
    }
    Ok(decoded)
}

/// The first line of the rollout at `path`, without its newline, read no
/// further than it: a compressed rollout is decoded as a stream and only up
/// to its first newline. A first line longer than [`MAX_LINE_BYTES`], or
/// not finished, is [`CodexError::Incomplete`].
pub fn first_line(path: &Path, compressed: bool) -> Result<Vec<u8>, ReadError> {
    if !compressed {
        let mut body = Body::open(path, false)?;
        return Ok(body.line_at(0)?.ok_or(CodexError::Incomplete)?);
    }
    let mut input = io::BufReader::new(open_regular(path)?);
    let mut line = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    while !input.fill_buf()?.is_empty() {
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(&mut input)
            .map_err(|_| ReadError::Undecodable)?;
        loop {
            let read = decoder
                .read(&mut chunk)
                .map_err(|_| ReadError::Undecodable)?;
            if read == 0 {
                break;
            }
            if let Some(found) = chunk[..read].iter().position(|b| *b == b'\n') {
                line.extend_from_slice(&chunk[..found]);
                return if line.len() <= MAX_LINE_BYTES {
                    Ok(line)
                } else {
                    Err(CodexError::Incomplete.into())
                };
            }
            line.extend_from_slice(&chunk[..read]);
            if line.len() > MAX_LINE_BYTES {
                return Err(CodexError::Incomplete.into());
            }
        }
    }
    Err(CodexError::Incomplete.into())
}

impl Body {
    /// Opens the rollout at `path`.
    pub fn open(path: &Path, compressed: bool) -> Result<Self, ReadError> {
        Self::open_within(path, compressed, MAX_READ_BYTES)
    }

    /// Opens the rollout at `path` if it is at most `limit` bytes long
    /// (decoded): [`ReadError::TooLarge`] otherwise, having decoded no more
    /// than that.
    pub fn open_within(path: &Path, compressed: bool, limit: u64) -> Result<Self, ReadError> {
        let file = open_regular(path)?;
        if compressed {
            return Ok(Body::Memory(decode_zstd_within(file, limit)?));
        }
        let len = file.metadata()?.len();
        if len > limit {
            return Err(ReadError::TooLarge);
        }
        Ok(Body::File { file, len })
    }

    /// How long the rollout was when it was opened: what is appended later
    /// is the next read's.
    pub fn len(&self) -> u64 {
        match self {
            Body::File { len, .. } => *len,
            Body::Memory(bytes) => bytes.len() as u64,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The bytes from `from` to `to` (both within [`Self::len`]).
    pub fn range(&mut self, from: u64, to: u64) -> Result<Vec<u8>, ReadError> {
        let to = to.min(self.len());
        if from >= to {
            return Ok(Vec::new());
        }
        if to - from > MAX_READ_BYTES {
            return Err(ReadError::TooLarge);
        }
        match self {
            Body::Memory(bytes) => Ok(bytes[from as usize..to as usize].to_vec()),
            Body::File { file, .. } => {
                file.seek(SeekFrom::Start(from))?;
                let mut bytes = Vec::with_capacity((to - from) as usize);
                file.take(to - from).read_to_end(&mut bytes)?;
                Ok(bytes)
            }
        }
    }

    /// Where the first newline at or after `from` is, if one is there.
    pub fn newline_from(&mut self, from: u64) -> Result<Option<u64>, ReadError> {
        let len = self.len();
        let mut at = from;
        while at < len {
            let chunk = self.range(at, at.saturating_add(CHUNK as u64))?;
            if let Some(found) = chunk.iter().position(|b| *b == b'\n') {
                return Ok(Some(at + found as u64));
            }
            at += chunk.len() as u64;
            if chunk.is_empty() {
                break;
            }
        }
        Ok(None)
    }

    /// The complete line that starts at `offset`, without its newline, when
    /// it ends within [`MAX_LINE_BYTES`].
    pub fn line_at(&mut self, offset: u64) -> Result<Option<Vec<u8>>, ReadError> {
        let len = self.len();
        let mut line = Vec::new();
        let mut at = offset;
        while at < len {
            let chunk = self.range(at, at.saturating_add(CHUNK as u64))?;
            if chunk.is_empty() {
                break;
            }
            if let Some(found) = chunk.iter().position(|b| *b == b'\n') {
                line.extend_from_slice(&chunk[..found]);
                return Ok((line.len() <= MAX_LINE_BYTES).then_some(line));
            }
            line.extend_from_slice(&chunk);
            if line.len() > MAX_LINE_BYTES {
                return Ok(None);
            }
            at += chunk.len() as u64;
        }
        Ok(None)
    }

    /// The complete line that ends just before `end` (a line boundary),
    /// without its newline, when it is within [`MAX_LINE_BYTES`].
    pub fn line_before(&mut self, end: u64) -> Result<Option<Vec<u8>>, ReadError> {
        if end == 0 {
            return Ok(None);
        }
        let last = end - 1;
        let mut start = last;
        while start > 0 {
            let from = start.saturating_sub(CHUNK as u64);
            let chunk = self.range(from, start)?;
            if let Some(found) = chunk.iter().rposition(|b| *b == b'\n') {
                start = from + found as u64 + 1;
                break;
            }
            start = from;
            if last - start > MAX_LINE_BYTES as u64 {
                return Ok(None);
            }
        }
        if last - start > MAX_LINE_BYTES as u64 {
            return Ok(None);
        }
        Ok(Some(self.range(start, last)?))
    }

    /// The thread's description, from the first line.
    pub fn meta(&mut self) -> Result<(ThreadMeta, Vec<u8>), ReadError> {
        let first = self.line_at(0)?.ok_or(CodexError::Incomplete)?;
        Ok((ThreadMeta::from_first_line(&first)?, first))
    }

    /// Calls `visit` with the offset, the length and the bytes of every
    /// complete line from `from` on, until it returns `false`. A line longer
    /// than `max_line` is passed without its bytes (`None`), and never held
    /// whole.
    fn lines_from(
        &mut self,
        from: u64,
        max_line: usize,
        visit: &mut LineVisit<'_>,
    ) -> Result<(), ReadError> {
        let len = self.len();
        match self {
            Body::Memory(bytes) => {
                let mut at = from as usize;
                while let Some(found) = bytes[at..].iter().position(|b| *b == b'\n') {
                    let line = &bytes[at..at + found];
                    let shown = (line.len() <= max_line).then_some(line);
                    if !visit(at as u64, found as u64, shown) {
                        break;
                    }
                    at += found + 1;
                }
            }
            Body::File { file, .. } => {
                file.seek(SeekFrom::Start(from))?;
                let mut reader = io::BufReader::new(file.take(len - from.min(len)));
                let mut at = from;
                let mut line = Vec::new();
                let mut length = 0u64;
                loop {
                    let buffer = reader.fill_buf()?;
                    if buffer.is_empty() {
                        break;
                    }
                    let (taken, ended) = match buffer.iter().position(|b| *b == b'\n') {
                        Some(found) => (found, true),
                        None => (buffer.len(), false),
                    };
                    if line.len() + taken <= max_line {
                        line.extend_from_slice(&buffer[..taken]);
                    }
                    length += taken as u64;
                    reader.consume(taken + usize::from(ended));
                    if ended {
                        let shown = (length as usize <= max_line).then_some(line.as_slice());
                        if !visit(at, length, shown) {
                            break;
                        }
                        at += length + 1;
                        line.clear();
                        length = 0;
                    }
                }
            }
        }
        Ok(())
    }
}

/// What [`Body::lines_from`] calls with each line: its offset, its length
/// and its bytes (none for a line over the bound); `false` stops the walk.
type LineVisit<'a> = dyn FnMut(u64, u64, Option<&[u8]>) -> bool + 'a;

/// What one read of a rollout found.
pub struct RolloutRead {
    pub window: RolloutWindow,
    /// The cursor the window was read from, in this rollout.
    pub trusted: JsonlCursor,
    pub replaced: Option<EpochReason>,
    pub record_len: u64,
}

/// Whether the rollout at `path` is a revert file of `thread`: Codex names
/// the rollout `thread/revert` writes `rollout-<time>-<thread>_<rollout
/// id>.jsonl`, keeping the thread's id and giving the new file a rollout id
/// of its own, and names every other rollout `rollout-<time>-<thread>.jsonl`
/// (`codex-rs/rollout/src/recorder.rs`, Codex 0.177.4). Exact evidence of
/// a revert even where the new rollout keeps no prefix and so names no
/// `history_base`.
pub fn is_revert_file(path: &str, thread: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(super::home::named_thread)
        .is_some_and(|(named, rollout)| {
            named == thread && rollout.is_some_and(|rollout| rollout != thread)
        })
}

/// Reads the window of `body` from `from` (see the module docs): at most
/// `limit` bytes of complete lines (always one, however long), from the
/// start of the rollout when `rescan`.
pub fn read_window(
    body: &mut Body,
    path: &str,
    from: &JsonlCursor,
    limit: Option<u64>,
    rescan: bool,
) -> Result<RolloutRead, ReadError> {
    let (mut meta, first) = body.meta()?;
    meta.revert_file = is_revert_file(path, &meta.thread_id);
    let len = body.len();
    let (resolved, replaced) = resolve(body, &meta, path, from)?;
    let start_cursor = if rescan {
        rescan_start(&resolved, &meta)
    } else {
        resolved.clone()
    };
    let start = start_cursor.byte_offset;
    let turn_context = match turn_context_offset(&start_cursor) {
        Some(offset) if offset >= meta.first_line_end && offset < start => {
            body.line_at(offset)?.map(|line| (offset, line))
        }
        _ => None,
    };
    let limited_stop = limit.map_or(len, |limit| len.min(start.saturating_add(limit)));
    let first_complete = body.newline_from(start)?.map(|newline| newline + 1);
    let stop = first_complete.map_or(limited_stop, |first| limited_stop.max(first));
    let bytes = body.range(start, stop)?;
    let end = start
        + bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at as u64 + 1);
    let limited = stop < len && body.newline_from(end)?.is_some();
    let mut window = RolloutWindow::from_parts(WindowParts {
        first_line: &first,
        record_len: len,
        from: &start_cursor,
        turn_context: turn_context
            .as_ref()
            .map(|(offset, line)| (*offset, line.as_slice())),
        body: &bytes,
        limited,
    })?;
    window.meta.revert_file = meta.revert_file;
    Ok(RolloutRead {
        window,
        trusted: resolved,
        replaced,
        record_len: len,
    })
}

/// Where a rescan of the rollout `resolved` is in starts: its start, or,
/// in an epoch opened by placing the cursor by ordinal (a migrated or
/// rewritten rollout), where that epoch began, since what lies before it
/// was recorded from the replaced rollout under keys that need not match.
///
/// A revert file that keeps no prefix holds nothing of the rollout it
/// replaced, so where an epoch took it for a migration (as a cvc that did not
/// know such files did, resuming it by ordinal and losing the turn after the
/// revert) it is read from its start, which recovers that turn.
fn rescan_start(resolved: &JsonlCursor, meta: &ThreadMeta) -> JsonlCursor {
    let extra = resolved.carry.extra.as_ref();
    let taken_for_a_migration = meta.revert_file
        && meta.history_base.is_none()
        && resolved.epoch_reason == Some(EpochReason::Migrated);
    let floor = extra
        .and_then(|extra| extra.get(EPOCH_FLOOR_CARRY))
        .and_then(Value::as_u64)
        .filter(|_| !taken_for_a_migration);
    let floor_context = extra
        .and_then(|extra| extra.get(EPOCH_FLOOR_TURN_CONTEXT_CARRY))
        .and_then(Value::as_u64);
    let mut start = resolved.at(floor.unwrap_or(0).min(resolved.byte_offset));
    start.last_ordinal = None;
    let mut extra = match start.carry.extra.take() {
        Some(Value::Object(extra)) => extra,
        _ => Map::new(),
    };
    extra.remove(TURN_CONTEXT_CARRY);
    if let (Some(_), Some(context)) = (floor, floor_context) {
        extra.insert(TURN_CONTEXT_CARRY.into(), json!(context));
    }
    start.carry.extra = (!extra.is_empty()).then_some(Value::Object(extra));
    start
}

/// The carry keys that record where an epoch placed by ordinal began, and
/// the `turn_context` in force there.
const EPOCH_FLOOR_CARRY: &str = "epoch_floor";
const EPOCH_FLOOR_TURN_CONTEXT_CARRY: &str = "epoch_floor_turn_context";

/// `from` placed in the rollout `body` now holds, at `path`, and the reason
/// the next epoch opens if it had to be moved (see the module docs).
fn resolve(
    body: &mut Body,
    meta: &ThreadMeta,
    path: &str,
    from: &JsonlCursor,
) -> Result<(JsonlCursor, Option<EpochReason>), ReadError> {
    let mut from = JsonlCursor {
        path: path.to_owned(),
        ..from.clone()
    };
    let same = from
        .file_id
        .as_ref()
        .is_none_or(|known| *known == meta.file_id);
    if same {
        if on_line_boundary(body, from.byte_offset)? && holds_last_ordinal(body, meta, &from)? {
            close_undone_span(body, meta, &mut from)?;
            return Ok((from, None));
        }
        let placed = by_ordinal(body, meta, &from)?;
        return Ok((placed, Some(EpochReason::Rewritten)));
    }
    if meta.reverts() {
        from.file_id = Some(meta.file_id.clone());
        from.byte_offset = 0;
        from.last_ordinal = None;
        from.carry.extra = without_keys(
            from.carry.extra.take(),
            &[
                TURN_CONTEXT_CARRY,
                EPOCH_FLOOR_CARRY,
                EPOCH_FLOOR_TURN_CONTEXT_CARRY,
            ],
        );
        open_undone_span(body, meta, &mut from)?;
        return Ok((from, Some(EpochReason::Reverted)));
    }
    let placed = by_ordinal(body, meta, &from)?;
    Ok((placed, Some(EpochReason::Migrated)))
}

/// Whether `offset` is the start of the rollout or just after a newline,
/// within its length.
fn on_line_boundary(body: &mut Body, offset: u64) -> Result<bool, ReadError> {
    if offset == 0 {
        return Ok(true);
    }
    if offset > body.len() {
        return Ok(false);
    }
    Ok(body.range(offset - 1, offset)? == b"\n")
}

/// Whether the line before `from`'s offset still holds the ordinal the
/// cursor last read, in a paginated rollout: a rollout rewritten in place
/// can leave the offset on a line boundary of other records. A cursor
/// without an ordinal, at the first record, or before a line that is not a
/// record, is not judged by it.
fn holds_last_ordinal(
    body: &mut Body,
    meta: &ThreadMeta,
    from: &JsonlCursor,
) -> Result<bool, ReadError> {
    let Some(expected) = from.last_ordinal else {
        return Ok(true);
    };
    if meta.generation != Generation::Paginated || from.byte_offset <= meta.first_line_end {
        return Ok(true);
    }
    let Some(line) = body.line_before(from.byte_offset)? else {
        return Ok(false);
    };
    let ordinal = serde_json::from_slice::<Head>(&line)
        .ok()
        .and_then(|head| head.ordinal);
    Ok(ordinal.is_none_or(|ordinal| ordinal == expected))
}

/// The type and ordinal of a line, and nothing else of it.
#[derive(Deserialize)]
struct Head {
    #[serde(rename = "type")]
    kind: Option<String>,
    ordinal: Option<u64>,
    timestamp: Option<String>,
}

impl Head {
    /// The line's time, in whole seconds.
    fn seconds(&self) -> Option<i64> {
        let raw = self.timestamp.as_deref()?;
        chrono::DateTime::parse_from_rfc3339(raw)
            .ok()
            .map(|time| time.timestamp())
    }
}

/// The carry key of the times, in seconds, in which the thread's responses
/// were undone by a revert: `[from, to, from, to, ...]` (flat, within the
/// cursor state's nesting limit), both inclusive, `to` null
/// while the reverted rollout has no record of its own yet. No rescue links
/// a response of the thread made in one of them (see
/// [`undone_spans_of`]).
pub const UNDONE_CARRY: &str = "undone";
/// The most spans kept: past it, the oldest two are merged, widening what is
/// never linked rather than narrowing it.
const MAX_UNDONE_SPANS: usize = 16;

/// Where a reverted rollout's undone history lies in time: from the last
/// record it kept (inclusive) to its first record of its own (inclusive),
/// `None` for that end while it has none. The thread's responses the revert
/// undid were made in between.
///
/// Only a kept record this rollout holds bounds the span from below. The
/// time of its first line is not one: Codex writes a revert file's
/// `session_meta` when it reverts, after the responses it undid. A revert
/// that keeps nothing, or whose kept prefix is in another file, undid
/// everything before its own first record as far as this file can tell, so
/// the span then starts at the beginning of time: what is never linked
/// widens, it never narrows.
fn undone_span(body: &mut Body, meta: &ThreadMeta) -> Result<(i64, Option<i64>), ReadError> {
    if !meta.reverts() {
        return Ok((i64::MIN, None));
    }
    let base = meta.history_base.as_ref();
    let mut kept: Option<i64> = None;
    let mut own = None;
    body.lines_from(
        meta.first_line_end,
        MAX_LINE_BYTES,
        &mut |offset, _, line| {
            let Some(head) = line.and_then(|line| serde_json::from_slice::<Head>(line).ok()) else {
                return true;
            };
            let inherited = base.is_some_and(|base| match head.ordinal {
                Some(ordinal) => ordinal < base.end_ordinal_exclusive,
                None => offset < base.end_byte_offset,
            });
            if inherited {
                if let Some(seconds) = head.seconds() {
                    kept = Some(kept.map_or(seconds, |known| known.max(seconds)));
                }
                true
            } else {
                own = head.seconds();
                false
            }
        },
    )?;
    Ok((kept.unwrap_or(i64::MIN), own))
}

fn undone_spans(extra: &Map<String, Value>) -> Vec<(i64, Option<i64>)> {
    extra
        .get(UNDONE_CARRY)
        .and_then(Value::as_array)
        .into_iter()
        .flat_map(|flat| flat.chunks(2))
        .filter_map(|span| match span {
            [from, to] => Some((from.as_i64()?, to.as_i64())),
            _ => None,
        })
        .collect()
}

fn set_undone_spans(cursor: &mut JsonlCursor, mut spans: Vec<(i64, Option<i64>)>) {
    while spans.len() > MAX_UNDONE_SPANS {
        let (a, b) = (spans.remove(0), spans.remove(0));
        let to = match (a.1, b.1) {
            (Some(x), Some(y)) => Some(x.max(y)),
            _ => None,
        };
        spans.insert(0, (a.0.min(b.0), to));
    }
    let mut extra = match cursor.carry.extra.take() {
        Some(Value::Object(extra)) => extra,
        _ => Map::new(),
    };
    extra.insert(
        UNDONE_CARRY.into(),
        Value::Array(
            spans
                .into_iter()
                .flat_map(|(from, to)| [json!(from), json!(to)])
                .collect(),
        ),
    );
    cursor.carry.extra = Some(Value::Object(extra));
}

/// Records, on the cursor of a rollout that reverted the thread, when the
/// responses it undid were made.
fn open_undone_span(
    body: &mut Body,
    meta: &ThreadMeta,
    cursor: &mut JsonlCursor,
) -> Result<(), ReadError> {
    let span = undone_span(body, meta)?;
    let mut spans = match &cursor.carry.extra {
        Some(Value::Object(extra)) => undone_spans(extra),
        _ => Vec::new(),
    };
    spans.push(span);
    set_undone_spans(cursor, spans);
    Ok(())
}

/// Closes the cursor's last undone span once the reverted rollout has a
/// record of its own.
fn close_undone_span(
    body: &mut Body,
    meta: &ThreadMeta,
    cursor: &mut JsonlCursor,
) -> Result<(), ReadError> {
    let mut spans = match &cursor.carry.extra {
        Some(Value::Object(extra)) => undone_spans(extra),
        _ => return Ok(()),
    };
    if !spans.last().is_some_and(|(_, to)| to.is_none()) || !meta.reverts() {
        return Ok(());
    }
    let (_, own) = undone_span(body, meta)?;
    if let (Some(own), Some(last)) = (own, spans.last_mut()) {
        last.1 = Some(own);
        set_undone_spans(cursor, spans);
    }
    Ok(())
}

/// The undone spans a stored cursor's carry holds, `to` open as `i64::MAX`.
pub fn undone_spans_of(cursor: &JsonlCursor) -> Vec<(i64, i64)> {
    match &cursor.carry.extra {
        Some(Value::Object(extra)) => undone_spans(extra)
            .into_iter()
            .map(|(from, to)| (from, to.unwrap_or(i64::MAX)))
            .collect(),
        _ => Vec::new(),
    }
}

/// `from` placed in `body` by ordinal: at the first line whose ordinal is
/// past the cursor's, or at the end of the rollout's complete lines when the
/// cursor has no ordinal or nothing follows it. The `turn_context` in force
/// there is carried by its position.
fn by_ordinal(
    body: &mut Body,
    meta: &ThreadMeta,
    from: &JsonlCursor,
) -> Result<JsonlCursor, ReadError> {
    let after = from.last_ordinal;
    let mut start = meta.first_line_end;
    let mut previous_ordinal = None;
    let mut turn_context = None;
    body.lines_from(
        meta.first_line_end,
        MAX_LINE_BYTES,
        &mut |offset, length, line| {
            let head: Option<Head> = line.and_then(|line| serde_json::from_slice(line).ok());
            let ordinal = head.as_ref().and_then(|head| head.ordinal);
            if let (Some(after), Some(ordinal)) = (after, ordinal) {
                if ordinal > after {
                    start = offset;
                    return false;
                }
            }
            if head.as_ref().and_then(|head| head.kind.as_deref()) == Some("turn_context") {
                turn_context = Some(offset);
            }
            if ordinal.is_some() {
                previous_ordinal = ordinal;
            }
            start = offset + length + 1;
            true
        },
    )?;
    let mut extra = match from.carry.extra.clone() {
        Some(Value::Object(extra)) => extra,
        _ => Map::new(),
    };
    extra.remove(EPOCH_FLOOR_TURN_CONTEXT_CARRY);
    match turn_context {
        Some(offset) => {
            extra.insert(TURN_CONTEXT_CARRY.into(), json!(offset));
            extra.insert(EPOCH_FLOOR_TURN_CONTEXT_CARRY.into(), json!(offset));
        }
        None => {
            extra.remove(TURN_CONTEXT_CARRY);
        }
    }
    extra.insert(EPOCH_FLOOR_CARRY.into(), json!(start));
    let mut placed = from.at(start);
    placed.file_id = Some(meta.file_id.clone());
    placed.last_ordinal = previous_ordinal.or(after);
    placed.carry.extra = (!extra.is_empty()).then_some(Value::Object(extra));
    Ok(placed)
}

fn without_keys(extra: Option<Value>, keys: &[&str]) -> Option<Value> {
    match extra {
        Some(Value::Object(mut extra)) => {
            for key in keys {
                extra.remove(*key);
            }
            (!extra.is_empty()).then_some(Value::Object(extra))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta_line(id: &str, extra: Value) -> String {
        let mut payload = json!({"id": id, "timestamp": "2026-01-01T00:00:00Z", "cwd": "/w", "cli_version": "0.160.1", "source": "cli", "history_mode": "paginated"});
        if let (Value::Object(payload), Value::Object(extra)) = (&mut payload, extra) {
            payload.extend(extra);
        }
        json!({"timestamp": "2026-01-01T00:00:00Z", "type": "session_meta", "ordinal": 0, "payload": payload}).to_string()
    }

    fn line(ordinal: u64, kind: &str) -> String {
        json!({"timestamp": "2026-01-01T00:00:01Z", "type": kind, "ordinal": ordinal, "payload": {"type": "task_started", "model": "m"}}).to_string()
    }

    fn rollout(first: &str, lines: &[String]) -> Vec<u8> {
        let mut text = format!("{first}\n");
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        text.into_bytes()
    }

    fn written(temp: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = temp.path().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    /// Reading in parts gives exactly what reading the whole gives, at every
    /// position and limit.
    #[test]
    fn a_read_in_parts_is_a_read_of_the_whole() {
        let temp = tempfile::TempDir::new().unwrap();
        let lines: Vec<String> = (1..8)
            .map(|n| {
                line(
                    n,
                    if n % 3 == 0 {
                        "turn_context"
                    } else {
                        "event_msg"
                    },
                )
            })
            .collect();
        let mut bytes = rollout(&meta_line("t", json!({})), &lines);
        bytes.extend_from_slice(b"{\"torn");
        let path = written(&temp, "rollout.jsonl", &bytes);
        let mut offsets = vec![0u64];
        offsets.extend(
            bytes
                .iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .map(|(at, _)| at as u64 + 1),
        );
        for start in offsets {
            for limit in [None, Some(0), Some(1), Some(40), Some(400)] {
                let mut cursor = JsonlCursor::start("p").at(start);
                cursor.carry.extra = Some(json!({TURN_CONTEXT_CARRY: start.saturating_sub(1)}));
                let whole = RolloutWindow::from_record(&bytes, &cursor, limit).unwrap();
                let mut body = Body::open(&path, false).unwrap();
                let read = read_window(&mut body, "p", &cursor, limit, false).unwrap();
                assert_eq!(read.window.lines, whole.lines, "{start} {limit:?}");
                assert_eq!(read.window.end, whole.end);
                assert_eq!(read.window.limited, whole.limited, "{start} {limit:?}");
                assert_eq!(read.window.turn_context, whole.turn_context);
                assert_eq!(read.replaced, None);
            }
        }
    }

    #[test]
    fn a_compressed_rollout_reads_as_its_plain_file() {
        let temp = tempfile::TempDir::new().unwrap();
        let lines: Vec<String> = (1..5).map(|n| line(n, "event_msg")).collect();
        let bytes = rollout(&meta_line("t", json!({})), &lines);
        let plain = written(&temp, "r.jsonl", &bytes);
        let packed = written(
            &temp,
            "r.jsonl.zst",
            &ruzstd::encoding::compress_to_vec(
                bytes.as_slice(),
                ruzstd::encoding::CompressionLevel::Fastest,
            ),
        );
        let from = JsonlCursor::start("p");
        let mut first = Body::open(&plain, false).unwrap();
        let a = read_window(&mut first, "p", &from, None, false).unwrap();
        let mut second = Body::open(&packed, true).unwrap();
        let b = read_window(&mut second, "p", &from, None, false).unwrap();
        assert_eq!(a.window.lines, b.window.lines);
        // A cursor taken on the plain file is valid on the compressed one.
        let resumed = a.window.lines[2].offset;
        let mut cursor = from.at(resumed);
        cursor.file_id = Some(a.window.meta.file_id.clone());
        let mut again = Body::open(&packed, true).unwrap();
        let c = read_window(&mut again, "p", &cursor, None, false).unwrap();
        assert_eq!(c.replaced, None);
        assert_eq!(c.window.lines.len(), 3);
        // Garbage is refused, not read as text.
        let junk = written(&temp, "j.jsonl.zst", b"not zstd at all");
        assert!(matches!(
            Body::open(&junk, true),
            Err(ReadError::Undecodable)
        ));
    }

    #[test]
    fn a_migrated_rollout_resumes_after_the_last_ordinal_read() {
        let temp = tempfile::TempDir::new().unwrap();
        let old_lines: Vec<String> = (1..5).map(|n| line(n, "event_msg")).collect();
        let old = rollout(&meta_line("t", json!({})), &old_lines);
        let old_path = written(&temp, "old.jsonl", &old);
        let mut body = Body::open(&old_path, false).unwrap();
        let first = read_window(&mut body, "old", &JsonlCursor::start("old"), None, false).unwrap();
        // The cursor after ordinal 2, as a planner would leave it.
        let mut cursor = JsonlCursor::start("old").at(first.window.lines[2].offset);
        cursor.file_id = Some(first.window.meta.file_id.clone());
        cursor.last_ordinal = Some(2);

        // The same thread, rewritten with another first line, a
        // `turn_context` before ordinal 3 and longer lines.
        let mut new_lines = vec![line(1, "event_msg"), line(2, "turn_context")];
        new_lines.extend((3..6).map(|n| format!("{}   ", line(n, "event_msg"))));
        let new = rollout(
            &meta_line("t", json!({"originator": "migrated"})),
            &new_lines,
        );
        let new_path = written(&temp, "new.jsonl", &new);
        let mut body = Body::open(&new_path, false).unwrap();
        let read = read_window(&mut body, "new", &cursor, None, false).unwrap();
        assert_eq!(read.replaced, Some(EpochReason::Migrated));
        assert_eq!(
            read.window
                .lines
                .iter()
                .map(|l| l.ordinal)
                .collect::<Vec<_>>(),
            [Some(3), Some(4), Some(5)]
        );
        assert_eq!(read.trusted.path, "new");
        assert_eq!(read.trusted.last_ordinal, Some(2));
        assert!(read.window.turn_context.is_some());

        // Without an ordinal, nothing of the new file is read again.
        let mut legacy = cursor.clone();
        legacy.last_ordinal = None;
        let mut body = Body::open(&new_path, false).unwrap();
        let read = read_window(&mut body, "new", &legacy, None, false).unwrap();
        assert_eq!(read.replaced, Some(EpochReason::Migrated));
        assert!(read.window.lines.is_empty());
        assert_eq!(read.window.end, new.len() as u64);
    }

    #[test]
    fn a_reverted_rollout_is_read_from_its_start_and_a_truncated_one_by_ordinal() {
        let temp = tempfile::TempDir::new().unwrap();
        let lines: Vec<String> = (1..4).map(|n| line(n, "event_msg")).collect();
        let original = rollout(&meta_line("t", json!({})), &lines);
        let path = written(&temp, "a.jsonl", &original);
        let mut body = Body::open(&path, false).unwrap();
        let first = read_window(&mut body, "a", &JsonlCursor::start("a"), None, false).unwrap();
        let mut cursor = JsonlCursor::start("a").at(first.window.end);
        cursor.file_id = Some(first.window.meta.file_id.clone());
        cursor.last_ordinal = Some(3);

        let reverted = rollout(
            &meta_line(
                "t",
                json!({"history_base": {"thread_id": "r0", "end_ordinal_exclusive": 2, "end_byte_offset": 0}}),
            ),
            &lines,
        );
        let reverted_path = written(&temp, "b.jsonl", &reverted);
        let mut body = Body::open(&reverted_path, false).unwrap();
        let read = read_window(&mut body, "b", &cursor, None, false).unwrap();
        assert_eq!(read.replaced, Some(EpochReason::Reverted));
        assert_eq!(read.trusted.byte_offset, 0);
        assert_eq!(read.window.lines.len(), 4);

        // The same first line, cut short: rewritten, placed by ordinal.
        let cut = rollout(&meta_line("t", json!({})), &lines[..1]);
        let cut_path = written(&temp, "c.jsonl", &cut);
        let mut body = Body::open(&cut_path, false).unwrap();
        let read = read_window(&mut body, "c", &cursor, None, false).unwrap();
        assert_eq!(read.replaced, Some(EpochReason::Rewritten));
        assert!(read.window.lines.is_empty());
        assert_eq!(read.trusted.byte_offset, cut.len() as u64);
    }

    /// A rollout rewritten in place under the same first line, where the
    /// cursor's offset still lands on a line boundary: the line before it no
    /// longer holds the cursor's last ordinal, and the cursor is placed by
    /// ordinal.
    #[test]
    fn a_rewrite_that_keeps_the_line_boundary_is_placed_by_ordinal() {
        let temp = tempfile::TempDir::new().unwrap();
        let first = meta_line("t", json!({}));
        let original = rollout(&first, &[1, 2, 3, 4, 5].map(|n| line(n, "event_msg")));
        let path = written(&temp, "r.jsonl", &original);
        let mut body = Body::open(&path, false).unwrap();
        let read = read_window(&mut body, "r", &JsonlCursor::start("r"), None, false).unwrap();
        let mut cursor = JsonlCursor::start("r").at(read.window.lines[4].offset);
        cursor.file_id = Some(read.window.meta.file_id.clone());
        cursor.last_ordinal = Some(3);

        let rewritten = rollout(&first, &[1, 2, 5, 6, 7].map(|n| line(n, "event_msg")));
        assert_eq!(rewritten.len(), original.len());
        let path = written(&temp, "r.jsonl", &rewritten);
        let mut body = Body::open(&path, false).unwrap();
        let read = read_window(&mut body, "r", &cursor, None, false).unwrap();
        assert_eq!(read.replaced, Some(EpochReason::Rewritten));
        assert_eq!(read.window.lines[0].ordinal, Some(5));

        // Unchanged: read on from the cursor, in the same epoch.
        let path = written(&temp, "r.jsonl", &original);
        let mut body = Body::open(&path, false).unwrap();
        let read = read_window(&mut body, "r", &cursor, None, false).unwrap();
        assert_eq!(read.replaced, None);
        assert_eq!(read.window.lines[0].ordinal, Some(4));
    }

    /// Lines are walked with a bound: a longer one is passed by its length
    /// only, and the offsets after it stay right; on a compressed rollout and
    /// a plain one alike. A compressed rollout's first line is read without
    /// decoding the rest.
    #[test]
    fn lines_are_walked_within_a_bound() {
        let temp = tempfile::TempDir::new().unwrap();
        let text = format!(
            "{}\nshort\n{}\nend\n",
            meta_line("t", json!({})),
            "x".repeat(300)
        );
        let plain = written(&temp, "r.jsonl", text.as_bytes());
        let packed = written(
            &temp,
            "r.jsonl.zst",
            &ruzstd::encoding::compress_to_vec(
                text.as_bytes(),
                ruzstd::encoding::CompressionLevel::Fastest,
            ),
        );
        for mut body in [
            Body::open(&plain, false).unwrap(),
            Body::open(&packed, true).unwrap(),
        ] {
            let mut seen = Vec::new();
            body.lines_from(0, 100, &mut |offset, length, line| {
                seen.push((offset, length, line.map(|line| line.to_vec())));
                true
            })
            .unwrap();
            assert_eq!(seen.len(), 4);
            assert_eq!(seen[2].1, 300);
            assert_eq!(seen[2].2, None);
            assert_eq!(seen[3].2.as_deref(), Some(&b"end"[..]));
            assert_eq!(seen[3].0, text.find("end").unwrap() as u64);
        }
        let first = meta_line("t", json!({}));
        assert_eq!(first_line(&packed, true).unwrap(), first.as_bytes());
        assert_eq!(first_line(&plain, false).unwrap(), first.as_bytes());
        // A rollout over a bound is refused before it is decoded whole.
        assert!(matches!(
            Body::open_within(&packed, true, 64),
            Err(ReadError::TooLarge)
        ));
        assert!(matches!(
            Body::open_within(&plain, false, 64),
            Err(ReadError::TooLarge)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_a_fifo_is_not_opened() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = written(&temp, "r.jsonl", b"{}\n");
        let link = temp.path().join("l.jsonl");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(matches!(
            Body::open(&link, false),
            Err(ReadError::NotRegularFile(_))
        ));
        assert!(matches!(
            Body::open(temp.path(), false),
            Err(ReadError::NotRegularFile(_)) | Err(ReadError::Io(_))
        ));
    }
}
