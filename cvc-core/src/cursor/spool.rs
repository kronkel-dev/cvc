//! The spool: CVC's own record of a Cursor conversation's hook events.
//!
//! Cursor's hooks deliver what its transcript lacks (each tool call's
//! output and exit code, the reasoning the desktop app exposes, the ids that
//! tie a call to its prompt), and deliver it once: no file keeps it. So each
//! hook event is kept, as an [`Event`], one JSON line per event, in a spool
//! of its conversation in CVC's own directory, and the planner reads the
//! spool as the conversation's record. A line holds only what the event
//! reader allow-lists, scrubbed and bounded before it is written.
//!
//! The spool of a conversation is `<CVC directory>/spool/cursor/<digest>.jsonl`,
//! named by a digest of the conversation's id, readable by its owner only.
//! A hook appends one line, under the spool's own lock, in one write. A
//! read compacts the spool first, under the same lock: what lies before the
//! conversation's committed cursor is recorded already, and is removed, so
//! the spool keeps only what is not recorded yet. A spool left with nothing
//! is deleted.
//!
//! The line format and its parsing into a window are pure: bytes in, lines
//! out.
use super::event::Event;
use super::transcript::Transcript;
use crate::harness::cursor::{EpochReason, FileId, JsonlCursor};
use crate::harness::lock::FamilyLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read as _, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The spool line format this version writes and reads.
pub const SPOOL_VERSION: u32 = 1;

/// One spooled event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolLine {
    pub v: u32,
    /// When CVC received the event, in milliseconds since the epoch: the
    /// event's time when the payload gives none.
    pub received_ms: i64,
    /// Where the session started, as the payload names it: a scan records a
    /// spool only in the worktree it started in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// The payload marks the event as a subagent's own: its spool is read
    /// with its parent's, never as a session of its own.
    #[serde(default, skip_serializing_if = "is_false")]
    pub subagent: bool,
    pub event: Event,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl SpoolLine {
    /// When the event happened, as far as the spool knows.
    pub fn at_ms(&self) -> i64 {
        self.event.at_ms.unwrap_or(self.received_ms)
    }
}

/// What one line of the spool holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Event(Box<SpoolLine>),
    /// Not a spool line this version reads: skipped and counted.
    Malformed,
}

/// One line, and where it starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Spooled {
    pub offset: u64,
    pub entry: Entry,
}

/// Why a spool could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpoolError {
    #[error("the Cursor spool line at byte {0} was written by a newer cvc (spool format {1}); use that cvc")]
    Newer(u64, u32),
}

/// One read of a conversation's spool, and what the planner reads beside
/// it.
#[derive(Debug, Clone)]
pub struct Window {
    pub lines: Vec<Spooled>,
    /// Where the read started and ended.
    pub start: u64,
    pub end: u64,
    /// The cursor the read resumed from.
    pub from: JsonlCursor,
    /// The conversation's transcript, where it was found and read whole.
    pub transcript: Option<Transcript>,
    /// Values the planner must not record wherever they appear (the
    /// credential-named variables of the ingest's own environment).
    pub withheld: Vec<String>,
    /// The conversation names a transcript that could not be read: the
    /// turns are recorded without its text, and the planner counts it.
    pub transcript_unread: bool,
    /// The subagents whose copies the conversation's transcript directory
    /// keeps (`subagents/<id>`): its own record of having started them.
    pub confirmed: Vec<String>,
    /// The session had an event in the last few minutes, so it may still be
    /// running: a final run leaves its open turn open.
    pub live: bool,
}

impl Window {
    /// Parses whole lines of `bytes`, which start at byte `start` of the
    /// spool.
    pub fn parse(bytes: &[u8], start: u64, from: &JsonlCursor) -> Result<Self, SpoolError> {
        let mut lines = Vec::new();
        let mut offset = start;
        for raw in bytes.split_inclusive(|byte| *byte == b'\n') {
            let at = offset;
            offset += raw.len() as u64;
            if !raw.ends_with(b"\n") {
                // A line still being written: the read stops before it.
                offset = at;
                break;
            }
            let trimmed = raw.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            let entry = match serde_json::from_slice::<SpoolLine>(trimmed) {
                Ok(line) if line.v == SPOOL_VERSION => Entry::Event(Box::new(line)),
                Ok(line) => return Err(SpoolError::Newer(at, line.v)),
                Err(_) => match serde_json::from_slice::<serde_json::Value>(trimmed)
                    .ok()
                    .and_then(|value| value.get("v").and_then(serde_json::Value::as_u64))
                {
                    Some(version) if version > u64::from(SPOOL_VERSION) => {
                        return Err(SpoolError::Newer(
                            at,
                            u32::try_from(version).unwrap_or(u32::MAX),
                        ))
                    }
                    _ => Entry::Malformed,
                },
            };
            lines.push(Spooled { offset: at, entry });
        }
        Ok(Self {
            lines,
            start,
            end: offset,
            from: from.clone(),
            transcript: None,
            withheld: Vec::new(),
            transcript_unread: false,
            confirmed: Vec::new(),
            live: false,
        })
    }
}

/// The text of one spool line for `line`, with its newline.
pub fn render(line: &SpoolLine) -> String {
    let mut text = serde_json::to_string(line).expect("a spool line always renders");
    text.push('\n');
    text
}

// ---- the spool on disk ----------------------------------------------------------------

/// The spools' directory, below the CVC directory.
pub const SPOOL_DIR: [&str; 2] = ["spool", "cursor"];
/// How long an append or a read waits for the spool's lock.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);
/// A spool larger than this takes no more events: no ingest has read it for
/// a long time (`cvc harness status cursor` says so).
pub const MAX_SPOOL_BYTES: u64 = 256 * 1024 * 1024;
/// The longest line read for a spool's identity or its first event.
const MAX_FIRST_LINE: u64 = 8 * 1024 * 1024;
/// The name the spool's lock is taken under (a family lock's harness).
const LOCK_NAME: &str = "cursor-spool";

/// The spools' directory of the CVC directory `cvc_dir`.
pub fn dir(cvc_dir: &Path) -> PathBuf {
    cvc_dir.join(SPOOL_DIR[0]).join(SPOOL_DIR[1])
}

/// The spool of `conversation` (the agent's own id).
pub fn path(cvc_dir: &Path, conversation: &str) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(b"cvc.cursor.spool/v1\0");
    hash.update(conversation.as_bytes());
    dir(cvc_dir).join(format!("{}.jsonl", &hex::encode(hash.finalize())[..32]))
}

fn other(message: &str) -> io::Error {
    io::Error::other(message.to_owned())
}

/// Takes the spool's lock, or fails when another process holds it for the
/// whole wait.
fn lock(cvc_dir: &Path, conversation: &str, deadline: Option<Instant>) -> io::Result<FamilyLock> {
    // Never past the run's deadline.
    let wait = deadline.map_or(LOCK_WAIT, |deadline| {
        LOCK_WAIT.min(deadline.saturating_duration_since(Instant::now()))
    });
    FamilyLock::acquire(cvc_dir, LOCK_NAME, conversation, wait)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "another cvc process held the Cursor spool's lock",
        )
    })
}

/// The files a killed compaction or mark write of `spool` left beside it
/// (`<digest>.tmp-<pid>`, `<digest>.subagent-tmp-<pid>`). Only removed under
/// the spool's lock, when no such write of it can be running.
fn stale_temporaries(spool: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(stem)) = (spool.parent(), spool.file_stem().and_then(|s| s.to_str()))
    else {
        return Vec::new();
    };
    let prefixes = [format!("{stem}.tmp-"), format!("{stem}.subagent-tmp-")];
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
                })
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

/// Deletes the spool of `conversation`, and what a killed compaction left
/// beside it, under the spool's lock: for a conversation deleted whole.
pub fn remove(cvc_dir: &Path, conversation: &str) -> io::Result<()> {
    let spool = path(cvc_dir, conversation);
    let _lock = lock(cvc_dir, conversation, None)?;
    for temporary in stale_temporaries(&spool) {
        let _ = fs::remove_file(temporary);
    }
    for file in [spool, mark_path(cvc_dir, conversation)] {
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Removes the subagent mark of `conversation` (its spool is gone).
pub fn remove_mark(cvc_dir: &Path, conversation: &str) -> io::Result<()> {
    let _lock = lock(cvc_dir, conversation, None)?;
    match fs::remove_file(mark_path(cvc_dir, conversation)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// What the spools of `cvc_dir` hold: how many spools, their bytes, and how
/// many compaction files a killed compaction left.
pub fn usage(cvc_dir: &Path) -> (usize, u64, usize) {
    let Ok(entries) = fs::read_dir(dir(cvc_dir)) else {
        return (0, 0, 0);
    };
    let (mut spools, mut bytes, mut temporaries) = (0, 0, 0);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.ends_with(".jsonl") {
            spools += 1;
            bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
        } else if name.contains(".tmp-") || name.contains(".subagent-tmp-") {
            temporaries += 1;
        }
    }
    (spools, bytes, temporaries)
}

/// The spools' directory, created (owner-only) when missing, and refused
/// when it, or a directory on the way to it, is a link or not a directory.
fn ensure_dir(cvc_dir: &Path) -> io::Result<PathBuf> {
    let mut at = cvc_dir.to_path_buf();
    for part in SPOOL_DIR {
        at = at.join(part);
        match fs::symlink_metadata(&at) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err(other("the Cursor spool directory is not a directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(&at) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                if !fs::symlink_metadata(&at)
                    .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                {
                    return Err(other("the Cursor spool directory is not a directory"));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(at)
}

/// Opens `path` without following a link, creating it (owner-only) when
/// `create`, and refuses anything but a regular file.
fn open_spool(path: &Path, create: bool) -> io::Result<Option<fs::File>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    if create {
        options.append(true).create(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(not(unix))]
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(other("a Cursor spool is a link"));
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !create => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(other("a Cursor spool is not a regular file"));
    }
    Ok(Some(file))
}

/// Appends `line` to the spool of its event's conversation, in one write,
/// under the spool's lock. `cvc_dir` must be the repository's CVC
/// directory.
pub fn append(cvc_dir: &Path, line: &SpoolLine) -> io::Result<()> {
    let conversation = line.event.conversation.as_str();
    let text = render(line);
    let _lock = lock(cvc_dir, conversation, None)?;
    ensure_dir(cvc_dir)?;
    let mut file = open_spool(&path(cvc_dir, conversation), true)?.expect("created");
    if file.metadata()?.len() + text.len() as u64 > MAX_SPOOL_BYTES {
        return Err(other(
            "this session's Cursor spool is full (256 MiB): no ingest has read it; run `cvc ingest cursor --scan`",
        ));
    }
    file.write_all(text.as_bytes())?;
    file.flush()
}

/// The identity of a spool: its first complete line.
fn identity(file: &mut fs::File, len: u64) -> io::Result<Option<FileId>> {
    file.seek(SeekFrom::Start(0))?;
    let mut hash = Sha256::new();
    let mut length = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    let mut reader = file.take(len.min(MAX_FIRST_LINE));
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(None);
        }
        if let Some(newline) = buffer[..read].iter().position(|b| *b == b'\n') {
            hash.update(&buffer[..newline]);
            length += newline as u64;
            return Ok(Some(FileId {
                sha256: hex::encode(hash.finalize()),
                len: length,
            }));
        }
        hash.update(&buffer[..read]);
        length += read as u64;
    }
}

/// Whether `offset` is on a line boundary of `file`.
fn on_boundary(file: &mut fs::File, offset: u64, len: u64) -> io::Result<bool> {
    if offset == 0 {
        return Ok(true);
    }
    if offset > len {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(offset - 1))?;
    let mut previous = [0u8; 1];
    file.read_exact(&mut previous)?;
    Ok(previous[0] == b'\n')
}

/// A spool opened for a read.
#[derive(Debug)]
pub struct Opened {
    /// `None` when the conversation has no spool.
    pub file: Option<fs::File>,
    pub len: u64,
    /// Where the read starts, valid in the spool as it is now.
    pub trusted: JsonlCursor,
    /// The spool is not the one `from` was written for: it was compacted
    /// here, or deleted and begun anew. The cursor that commits opens the
    /// next epoch.
    pub replaced: Option<EpochReason>,
}

/// Opens the spool of `conversation` to read it from `from`, the
/// conversation's committed cursor, compacting it first: what lies before
/// `from` is recorded, so it is removed, and a spool left with nothing is
/// deleted.
pub fn open_for_read(
    cvc_dir: &Path,
    conversation: &str,
    from: &JsonlCursor,
    deadline: Option<Instant>,
) -> io::Result<Opened> {
    let spool = path(cvc_dir, conversation);
    let _lock = lock(cvc_dir, conversation, deadline)?;
    // A compaction of this spool can run only under this lock: any file one
    // left is stale.
    for temporary in stale_temporaries(&spool) {
        let _ = fs::remove_file(temporary);
    }
    let Some(mut file) = open_spool(&spool, false)? else {
        return Ok(Opened {
            file: None,
            len: 0,
            trusted: from.clone(),
            replaced: None,
        });
    };
    let len = file.metadata()?.len();
    let current = identity(&mut file, len)?;
    let same = match (&from.file_id, &current) {
        (Some(stored), Some(current)) => stored == current,
        (Some(_), None) => false,
        (None, _) => true,
    };
    let restart = |file_id: Option<FileId>| {
        let mut start = from.at(0);
        start.file_id = file_id;
        start
    };
    if !same || !on_boundary(&mut file, from.byte_offset, len)? {
        return Ok(Opened {
            file: Some(file),
            len,
            trusted: restart(current),
            replaced: Some(EpochReason::Recreated),
        });
    }
    if from.byte_offset == 0 {
        let mut trusted = from.clone();
        trusted.file_id = current;
        return Ok(Opened {
            file: Some(file),
            len,
            trusted,
            replaced: None,
        });
    }
    // Everything before the cursor is recorded.
    if from.byte_offset >= len {
        drop(file);
        fs::remove_file(&spool)?;
        return Ok(Opened {
            file: None,
            len: 0,
            trusted: restart(None),
            replaced: Some(EpochReason::Recreated),
        });
    }
    file.seek(SeekFrom::Start(from.byte_offset))?;
    let mut rest = Vec::new();
    file.read_to_end(&mut rest)?;
    drop(file);
    let temporary = spool.with_extension(format!("tmp-{}", std::process::id()));
    {
        let _ = fs::remove_file(&temporary);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut out = options.open(&temporary)?;
        out.write_all(&rest)?;
        out.sync_all()?;
    }
    if let Err(error) = fs::rename(&temporary, &spool) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    let mut file = open_spool(&spool, false)?.ok_or_else(|| other("the Cursor spool vanished"))?;
    let len = file.metadata()?.len();
    let current = identity(&mut file, len)?;
    Ok(Opened {
        file: Some(file),
        len,
        trusted: restart(current),
        replaced: Some(EpochReason::Recreated),
    })
}

/// The whole lines of `file` from `from`, at most `limit` bytes of them,
/// and whether the limit cut the read short.
pub fn read_lines(
    file: &mut fs::File,
    from: u64,
    limit: Option<u64>,
    max: u64,
) -> io::Result<(Vec<u8>, bool)> {
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    match limit.filter(|limit| *limit < max) {
        None => {
            file.take(max + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > max {
                return Err(other("a Cursor spool is larger than cvc reads in one pass"));
            }
            Ok((bytes, false))
        }
        Some(limit) => {
            file.take(limit + 1).read_to_end(&mut bytes)?;
            let limited = bytes.len() as u64 > limit;
            if limited {
                let end = bytes[..limit as usize]
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |newline| newline + 1);
                bytes.truncate(end);
            }
            Ok((bytes, limited))
        }
    }
}

/// A spool that holds an event, as its first line describes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SpoolSummary {
    pub conversation: String,
    pub root: Option<String>,
    /// The spool's first line, or its mark ([`subagent_mark`]), says it is a
    /// subagent's.
    pub subagent: bool,
}

/// The mark beside a subagent's spool, `<digest>.subagent`: the subagent's
/// id and its parent's, when known. Ids only, no text; it outlives the
/// spool's compactions, so that a subagent's spool is never taken for a
/// session's, whatever its first line.
fn mark_path(cvc_dir: &Path, conversation: &str) -> PathBuf {
    path(cvc_dir, conversation).with_extension("subagent")
}

/// Marks `conversation`'s spool as a subagent's, of `parent` when known. A
/// mark that names a parent is never replaced by one that does not.
pub fn mark_subagent(cvc_dir: &Path, conversation: &str, parent: Option<&str>) -> io::Result<()> {
    let _lock = lock(cvc_dir, conversation, None)?;
    ensure_dir(cvc_dir)?;
    // A mark or compaction write can run only under this lock: any file one
    // left is stale.
    for temporary in stale_temporaries(&path(cvc_dir, conversation)) {
        let _ = fs::remove_file(temporary);
    }
    let mark = mark_path(cvc_dir, conversation);
    match read_mark(&mark) {
        Some((_, Some(_))) => return Ok(()),
        Some((_, None)) if parent.is_none() => return Ok(()),
        _ => {}
    }
    let temporary = mark.with_extension(format!("subagent-tmp-{}", std::process::id()));
    {
        let _ = fs::remove_file(&temporary);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut out = options.open(&temporary)?;
        out.write_all(format!("{conversation}\n{}\n", parent.unwrap_or("")).as_bytes())?;
    }
    fs::rename(&temporary, &mark)
}

fn read_mark(mark: &Path) -> Option<(String, Option<String>)> {
    let file = open_spool(mark, false).ok()??;
    let mut text = String::new();
    file.take(1024).read_to_string(&mut text).ok()?;
    let mut lines = text.lines();
    let child = lines.next()?.to_owned();
    let parent = lines
        .next()
        .filter(|parent| !parent.is_empty())
        .map(str::to_owned);
    let safe = crate::privacy::is_safe_identifier(&child)
        && parent
            .as_deref()
            .is_none_or(crate::privacy::is_safe_identifier);
    safe.then_some((child, parent))
}

/// Whether `conversation`'s spool is a subagent's: `Some(parent)` when it
/// is, the parent `None` when unknown.
pub fn subagent_mark(cvc_dir: &Path, conversation: &str) -> Option<Option<String>> {
    read_mark(&mark_path(cvc_dir, conversation))
        .filter(|(child, _)| child == conversation)
        .map(|(_, parent)| parent)
}

/// Every subagent mark of `cvc_dir`: the subagent and its parent.
pub fn marks(cvc_dir: &Path) -> Vec<(String, Option<String>)> {
    let Ok(entries) = fs::read_dir(dir(cvc_dir)) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("subagent") {
            continue;
        }
        // Only a mark under its own subagent's name.
        if let Some((child, parent)) = read_mark(&path) {
            if mark_path(cvc_dir, &child) == path {
                found.push((child, parent));
            }
        }
    }
    found.sort();
    found
}

/// Each spool of `cvc_dir` that holds an event, as its first line
/// describes it.
pub fn conversations(cvc_dir: &Path) -> Vec<SpoolSummary> {
    let Ok(entries) = fs::read_dir(dir(cvc_dir)) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(Some(file)) = open_spool(&path, false) else {
            continue;
        };
        let mut line = Vec::new();
        if io::BufRead::read_until(
            &mut io::BufReader::new(file.take(MAX_FIRST_LINE)),
            b'\n',
            &mut line,
        )
        .is_err()
        {
            continue;
        }
        let Ok(first) = serde_json::from_slice::<SpoolLine>(line.trim_ascii()) else {
            continue;
        };
        // Only a spool under its own conversation's name.
        if crate::cursor::spool::path(cvc_dir, &first.event.conversation) == path {
            let marked = subagent_mark(cvc_dir, &first.event.conversation).is_some();
            found.push(SpoolSummary {
                conversation: first.event.conversation,
                root: first.root,
                subagent: first.subagent || marked,
            });
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::event::{Format, Kind};

    fn line(v: u32) -> SpoolLine {
        SpoolLine {
            v,
            received_ms: 1,
            root: None,
            subagent: false,
            event: Event {
                format: Format::Grok,
                name: "SessionStart".to_owned(),
                conversation: "c".to_owned(),
                generation: None,
                at_ms: None,
                model: None,
                kind: Kind::SessionStart,
            },
        }
    }

    #[test]
    fn lines_round_trip_and_a_partial_line_is_left_for_later() {
        let mut bytes = render(&line(1)).into_bytes();
        bytes.extend_from_slice(b"not json\n");
        let whole = bytes.len() as u64;
        bytes.extend_from_slice(b"{\"v\":1,");
        let window = Window::parse(&bytes, 10, &JsonlCursor::start("s")).unwrap();
        assert_eq!(window.lines.len(), 2);
        assert_eq!(window.lines[0].entry, Entry::Event(Box::new(line(1))));
        assert_eq!(window.lines[1].entry, Entry::Malformed);
        assert_eq!(window.end, 10 + whole);
    }

    #[test]
    fn a_newer_spool_fails_loudly() {
        let bytes = render(&line(2)).into_bytes();
        assert_eq!(
            Window::parse(&bytes, 0, &JsonlCursor::start("s")).unwrap_err(),
            SpoolError::Newer(0, 2)
        );
        assert_eq!(
            Window::parse(b"{\"v\":3,\"other\":true}\n", 0, &JsonlCursor::start("s")).unwrap_err(),
            SpoolError::Newer(0, 3)
        );
    }
}
