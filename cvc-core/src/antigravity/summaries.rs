//! Antigravity's conversation index, `<data>/conversation_summaries.db`,
//! read-only and through an allow-list, for a scan to tell where each
//! conversation started.
//!
//! Only `conversation_summaries.conversation_id`, `workspace_uris` and
//! `parent_conversation_id` can be read: SQLite's authorizer refuses any
//! statement that names another table or column (the titles, previews,
//! summaries, the last prompt's fields, the full-text index). The database
//! is opened `immutable=1` ([`crate::harness::foreign_sqlite`]), so nothing
//! is created or changed beside it, and what Antigravity has not yet
//! checkpointed is not seen: the index is a hint, and any SQLite error
//! answers nothing.
use crate::harness::foreign_sqlite::{self, AllowList};
use crate::privacy::is_safe_identifier;
use std::path::{Path, PathBuf};

/// The index's file name in a data directory.
pub const SUMMARIES_DB: &str = "conversation_summaries.db";
/// The most conversations one scan lists.
const MAX_ROWS: usize = 100_000;

static ALLOW: AllowList = AllowList {
    tables: &[(
        "conversation_summaries",
        &[
            "conversation_id",
            "workspace_uris",
            "parent_conversation_id",
        ],
    )],
    functions: &[],
};

/// A conversation as the index lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub conversation: String,
    /// The conversation's workspaces, in the index's order.
    pub workspaces: Vec<PathBuf>,
    /// The conversation that started it, for a subagent.
    pub parent: Option<String>,
}

/// Every conversation the index of `data_dir` lists, or nothing when it
/// cannot be read.
pub fn list(data_dir: &Path) -> Vec<Summary> {
    let Some(connection) = foreign_sqlite::open_allowing(&data_dir.join(SUMMARIES_DB), &ALLOW)
    else {
        return Vec::new();
    };
    let Ok(mut statement) = connection.prepare(
        "SELECT conversation_id, workspace_uris, parent_conversation_id FROM conversation_summaries",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .take(MAX_ROWS)
        .filter_map(|(conversation, workspaces, parent)| {
            let conversation = conversation.filter(|id| is_safe_identifier(id))?;
            Some(Summary {
                conversation,
                workspaces: workspaces.as_deref().map(workspaces_of).unwrap_or_default(),
                parent: parent.filter(|parent| is_safe_identifier(parent)),
            })
        })
        .collect()
}

/// The conversation `id` as the index of `data_dir` lists it, if it does.
pub fn find(data_dir: &Path, id: &str) -> Option<Summary> {
    let connection = foreign_sqlite::open_allowing(&data_dir.join(SUMMARIES_DB), &ALLOW)?;
    let (workspaces, parent) = connection
        .query_row(
            "SELECT workspace_uris, parent_conversation_id FROM conversation_summaries WHERE conversation_id = ?1",
            [id],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .ok()?;
    Some(Summary {
        conversation: id.to_owned(),
        workspaces: workspaces.as_deref().map(workspaces_of).unwrap_or_default(),
        parent: parent.filter(|parent| is_safe_identifier(parent)),
    })
}

/// The local paths `workspace_uris` names: a JSON array of `file://` URIs.
fn workspaces_of(text: &str) -> Vec<PathBuf> {
    serde_json::from_str::<Vec<String>>(text)
        .unwrap_or_default()
        .iter()
        .filter_map(|uri| super::home::path_of_uri(uri))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn only_the_allowed_columns_are_read() {
        let temp = tempfile::TempDir::new().unwrap();
        let schema = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/antigravity/v1.6.1/conversation-summaries.schema.sql"),
        )
        .unwrap();
        let path = temp.path().join(SUMMARIES_DB);
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(&schema).unwrap();
            db.execute(
                "INSERT INTO conversation_summaries (conversation_id, title, preview, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time) VALUES ('c-1', 'kept out', 'kept out', 0, '[\"file:///repo\"]', '', 0), ('c-2', '', '', 0, 'not json', 'c-1', 0)",
                [],
            )
            .unwrap();
        }
        let listed = list(temp.path());
        assert_eq!(listed.len(), 2);
        let first = listed.iter().find(|s| s.conversation == "c-1").unwrap();
        if cfg!(not(windows)) {
            assert_eq!(first.workspaces, [PathBuf::from("/repo")]);
        }
        assert_eq!(first.parent, None);
        let second = listed.iter().find(|s| s.conversation == "c-2").unwrap();
        assert_eq!(second.parent.as_deref(), Some("c-1"));
        assert!(second.workspaces.is_empty());

        let connection = foreign_sqlite::open_allowing(&path, &ALLOW).unwrap();
        for refused in [
            "SELECT title FROM conversation_summaries",
            "SELECT * FROM conversation_summaries",
            "SELECT conversation_id FROM conversation_parents",
        ] {
            assert!(connection.prepare(refused).is_err(), "{refused}");
        }
        // Nothing was created beside it.
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }
}
