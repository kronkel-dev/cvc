//! OpenCode's session families: a session and its child (subagent)
//! sessions, from the store's own rows.
//!
//! OpenCode runs a subagent in a child session: 1.x's `task` tool and 2.x's
//! `subagent` tool create a session whose `parent_id` is the calling session,
//! and the calling tool part's metadata names the child. `parent_id` is
//! authoritative: not every child is reachable from a tool part (a part can
//! be compacted away, a child resumed by a later call). A relation is taken
//! only from the store's own rows:
//!
//! * a child's parent is its row's `parent_id`, and only while the parent's
//!   own row is in the store ([`parent_relation`]); a child whose parent is
//!   gone is a family of its own, still a subagent (no person typed into it);
//! * a family's members are found by querying for the rows whose `parent_id`
//!   is a member, level by level ([`Store::family`]), so each member's
//!   relation is its own row's;
//! * a child a tool part names is kept only when the child's own row names
//!   the calling session as its parent ([`confirm_children`]): a part's
//!   claim alone never makes a relation.
//!
//! A child resumed by later calls (1.x `task_id`, 2.x `sessionID`) is one
//! session, so it stays one conversation. Parallel children are ordered by
//! `time_created`. Nesting is followed to [`MAX_RELATION_DEPTH`] levels, each
//! child keeping its own parent. 2.x forks (`fork_session_id`) are not
//! children and are never followed here.
use super::model::Session;
use super::store::{Store, StoreError};
use crate::db::{RelationEvidence, RelationKind, MAX_RELATION_DEPTH};
use crate::harness::candidate::{ChildRef, ParentRef};
use std::collections::HashSet;

/// The most members one family is read with.
pub const MAX_MEMBERS: usize = 1_000;

/// A member of a family, below its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub session: Session,
    /// Levels below the root: 1 for a child.
    pub depth: usize,
}

impl Store {
    /// The root of `session`'s family: its parent's, and so on up, for as
    /// long as each parent's own row is in the store, at most
    /// [`MAX_RELATION_DEPTH`] levels. A loop in the rows ends the walk.
    pub fn family_root(&self, session: Session) -> Result<Session, StoreError> {
        let mut seen = HashSet::from([session.id.clone()]);
        let mut current = session;
        for _ in 0..MAX_RELATION_DEPTH {
            let Some(parent) = &current.parent_id else {
                break;
            };
            if !seen.insert(parent.clone()) {
                break;
            }
            match self.session(parent)? {
                Some(parent) => current = parent,
                None => break,
            }
        }
        Ok(current)
    }

    /// The members of `root`'s family below it, level by level, each level
    /// in creation order: the sessions whose own row names a member as its
    /// parent, at most [`MAX_RELATION_DEPTH`] levels down and
    /// [`MAX_MEMBERS`] in all.
    pub fn family(&self, root: &Session) -> Result<Vec<Member>, StoreError> {
        let mut seen = HashSet::from([root.id.clone()]);
        let mut members = Vec::new();
        let mut level = vec![root.clone()];
        for depth in 1..=MAX_RELATION_DEPTH {
            let mut next = Vec::new();
            for parent in &level {
                for child in self.children(parent)? {
                    if members.len() >= MAX_MEMBERS {
                        return Ok(members);
                    }
                    if !seen.insert(child.clone()) {
                        continue;
                    }
                    // Read as its own row says, and kept only while that
                    // row still names this parent.
                    let Some(child) = self.session(&child)? else {
                        continue;
                    };
                    if child.parent_id.as_deref() != Some(parent.id.as_str()) {
                        continue;
                    }
                    members.push(Member {
                        session: child.clone(),
                        depth,
                    });
                    next.push(child);
                }
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
        Ok(members)
    }
}

/// The parent relation `session` is recorded with: its `parent_id`, while
/// the parent's own row is in the store.
pub fn parent_relation(store: &Store, session: &Session) -> Result<Option<ParentRef>, StoreError> {
    let Some(parent) = &session.parent_id else {
        return Ok(None);
    };
    if parent == &session.id || store.session(parent)?.is_none() {
        return Ok(None);
    }
    Ok(Some(ParentRef {
        agent_id: parent.clone(),
        kind: RelationKind::Subagent,
        spawn_call_id: None,
        evidence: RelationEvidence::StoreIndex,
    }))
}

/// Of the children `session`'s tool parts name, those whose own row names
/// `session` as its parent.
pub fn confirm_children(
    store: &Store,
    session: &Session,
    children: Vec<ChildRef>,
) -> Result<Vec<ChildRef>, StoreError> {
    let mut confirmed = Vec::new();
    for child in children {
        if child.kind != RelationKind::Subagent || child.agent_id == session.id {
            continue;
        }
        let named = store
            .session(&child.agent_id)?
            .is_some_and(|row| row.parent_id.as_deref() == Some(session.id.as_str()));
        if named {
            confirmed.push(child);
        }
    }
    Ok(confirmed)
}
