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
//!   own row is in the store and agrees ([`is_parent_of`]: created no later
//!   than the child, in the same directory, with no loop in the rows)
//!   ([`parent_relation`]); a child whose parent is gone is a family of its
//!   own, still a subagent (no person typed into it);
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
use super::store::{Link, Store, StoreError};
use crate::db::{RelationEvidence, RelationKind, MAX_RELATION_DEPTH};
use crate::harness::candidate::{ChildRef, ParentRef};
use std::collections::HashSet;

/// The most members one family is read with.
pub const MAX_MEMBERS: usize = 1_000;

/// What a family walk found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FamilyWalk {
    pub members: Vec<Member>,
    /// The walk read the whole family.
    pub complete: bool,
}

/// A member of a family, below its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub session: Session,
    /// Levels below the root: 1 for a child.
    pub depth: usize,
}

/// Whether `parent`'s row and `child`'s agree that `child` is its child:
/// the child's row names it, the child was created no earlier than it, and
/// both started in the same directory (OpenCode starts a child in its
/// parent's directory).
pub fn is_parent_of(parent: &Link, child: &Link) -> bool {
    child.parent_id.as_deref() == Some(parent.id.as_str())
        && parent.id != child.id
        && child.time_created >= parent.time_created
        && same_directory(&parent.directory, &child.directory)
}

fn same_directory(a: &str, b: &str) -> bool {
    let trim = |path: &str| path.trim_end_matches(['/', '\\']).to_owned();
    trim(a) == trim(b)
}

impl Store {
    /// The parent `link` is a child of, when the rows agree
    /// ([`is_parent_of`]): of the parent's row, only what the check needs
    /// is read.
    fn parent_of(&self, link: &Link) -> Result<Option<Link>, StoreError> {
        let Some(parent) = &link.parent_id else {
            return Ok(None);
        };
        Ok(self
            .link(parent)?
            .filter(|parent| is_parent_of(parent, link)))
    }

    /// `session`'s ancestors, nearest first, for as long as each parent's
    /// own row agrees ([`is_parent_of`]), at most [`MAX_RELATION_DEPTH`]
    /// levels; `None` when the rows form a loop.
    fn ancestors(&self, session: &Link) -> Result<Option<Vec<Link>>, StoreError> {
        let mut seen = HashSet::from([session.id.clone()]);
        let mut ancestors: Vec<Link> = Vec::new();
        for _ in 0..MAX_RELATION_DEPTH {
            let current = ancestors.last().unwrap_or(session);
            let Some(parent) = self.parent_of(current)? else {
                break;
            };
            if !seen.insert(parent.id.clone()) {
                return Ok(None);
            }
            ancestors.push(parent);
        }
        Ok(Some(ancestors))
    }

    /// The root of `session`'s family: its farthest ancestor
    /// ([`Self::ancestors`]). Rows that form a loop make no family: the
    /// session is then its own root.
    pub fn family_root(&self, session: Session) -> Result<Session, StoreError> {
        let root = match self.ancestors(&Link::of(&session))? {
            Some(mut ancestors) => ancestors.pop(),
            None => None,
        };
        // The root's full row, once it has passed the checks.
        Ok(match root {
            Some(root) => self.session(&root.id)?.unwrap_or(session),
            None => session,
        })
    }

    /// The members of `root`'s family below it, level by level, each level
    /// in creation order: the sessions whose own row names a member as its
    /// parent, at most [`MAX_RELATION_DEPTH`] levels down and
    /// [`MAX_MEMBERS`] in all.
    pub fn family(&self, root: &Session) -> Result<Vec<Member>, StoreError> {
        Ok(self.family_until(root, None)?.members)
    }

    /// [`Self::family`], walking no further once `deadline` has passed: the
    /// members found by then, and whether the walk read the whole family
    /// (not when the deadline or the member limit stopped it first).
    pub fn family_until(
        &self,
        root: &Session,
        deadline: Option<std::time::Instant>,
    ) -> Result<FamilyWalk, StoreError> {
        let out_of_time = || deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline);
        let mut seen = HashSet::from([root.id.clone()]);
        let mut members = Vec::new();
        let mut level = vec![Link::of(root)];
        let stopped = |members| FamilyWalk {
            members,
            complete: false,
        };
        for depth in 1..=MAX_RELATION_DEPTH {
            let mut next = Vec::new();
            for parent in &level {
                if out_of_time() {
                    return Ok(stopped(members));
                }
                for child in self.children(&parent.id)? {
                    if members.len() >= MAX_MEMBERS || out_of_time() {
                        return Ok(stopped(members));
                    }
                    if !seen.insert(child.clone()) {
                        continue;
                    }
                    // Checked by what its own row says, and read whole
                    // only once it passes.
                    let Some(link) = self.link(&child)? else {
                        continue;
                    };
                    if !is_parent_of(parent, &link) {
                        continue;
                    }
                    let Some(session) = self.session(&child)? else {
                        continue;
                    };
                    members.push(Member { session, depth });
                    next.push(link);
                }
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
        Ok(FamilyWalk {
            members,
            complete: true,
        })
    }
}

/// The parent relation `session` is recorded with: its `parent_id`, while
/// the parent's own row is in the store.
pub fn parent_relation(store: &Store, session: &Session) -> Result<Option<ParentRef>, StoreError> {
    // Rows whose ancestry loops make no relation.
    let Some(parent) = store
        .ancestors(&Link::of(session))?
        .and_then(|ancestors| ancestors.into_iter().next())
    else {
        return Ok(None);
    };
    Ok(Some(ParentRef {
        agent_id: parent.id,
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
            .link(&child.agent_id)?
            .is_some_and(|row| is_parent_of(&Link::of(session), &row));
        if named {
            confirmed.push(child);
        }
    }
    Ok(confirmed)
}
