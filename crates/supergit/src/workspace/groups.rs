//! Groups the user makes in the sidebar to sort a project's worktrees and
//! conversations ("Review pending", "In progress", "Low priority"). Saved
//! per repository, in the order the tree shows them; a worktree belongs to
//! one group at most, by its path, and so does a conversation, by its
//! worktree's path and its id. Worktrees keep Git's order inside a group,
//! conversations the order they were put there.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::RepositoryView;

/// What a new group is called until the user names it.
const NEW_GROUP: &str = "New Group";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TreeGroup {
    /// Stays the same while the group is renamed or moved: menus and drags
    /// name it by this.
    pub id: u64,
    pub name: String,
    /// Folded, the tree hides what it holds.
    pub folded: bool,
    /// Its worktrees' paths.
    pub worktrees: Vec<PathBuf>,
    /// Its conversations: the tree shows them here, not under their
    /// worktrees.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conversations: Vec<GroupedConversation>,
}

/// A conversation in a group: its worktree's path and its SuperGIT id
/// (`SavedConversation::local_id`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(default)]
pub struct GroupedConversation {
    pub worktree: PathBuf,
    pub id: String,
}

/// What a group holds: a worktree (its conversations come along under it),
/// or one conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Member {
    Worktree(PathBuf),
    Conversation(GroupedConversation),
}

impl Member {
    pub fn conversation(worktree: &Path, id: &str) -> Self {
        Self::Conversation(GroupedConversation {
            worktree: worktree.to_path_buf(),
            id: id.to_string(),
        })
    }
}

impl TreeGroup {
    fn holds(&self, member: &Member) -> bool {
        match member {
            Member::Worktree(path) => self.worktrees.contains(path),
            Member::Conversation(conversation) => self.conversations.contains(conversation),
        }
    }
}

impl RepositoryView {
    pub fn group(&self, id: u64) -> Option<&TreeGroup> {
        self.groups.iter().find(|group| group.id == id)
    }

    fn group_mut(&mut self, id: u64) -> Option<&mut TreeGroup> {
        self.groups.iter_mut().find(|group| group.id == id)
    }

    /// The group holding the worktree at `path`.
    pub fn group_of(&self, path: &Path) -> Option<u64> {
        self.groups
            .iter()
            .find(|group| group.worktrees.iter().any(|known| known == path))
            .map(|group| group.id)
    }

    /// The group holding conversation `id` of the worktree at `worktree`.
    pub fn conversation_group(&self, worktree: &Path, id: &str) -> Option<u64> {
        self.groups
            .iter()
            .find(|group| {
                group
                    .conversations
                    .iter()
                    .any(|known| known.worktree == worktree && known.id == id)
            })
            .map(|group| group.id)
    }

    /// The group holding `member`.
    pub fn member_group(&self, member: &Member) -> Option<u64> {
        self.groups
            .iter()
            .find(|group| group.holds(member))
            .map(|group| group.id)
    }

    /// A new group after the others, holding `member` if one is given; its
    /// id. Named "New Group", numbered when that name is taken.
    pub fn add_group(&mut self, member: Option<&Member>) -> u64 {
        let id = self.groups.iter().map(|group| group.id).max().unwrap_or(0) + 1;
        let taken = |name: &str| self.groups.iter().any(|group| group.name == name);
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    NEW_GROUP.to_string()
                } else {
                    format!("{NEW_GROUP} {n}")
                }
            })
            .find(|name| !taken(name))
            .unwrap_or_else(|| NEW_GROUP.to_string());
        self.groups.push(TreeGroup {
            id,
            name,
            ..Default::default()
        });
        if let Some(member) = member {
            self.move_to_group(member, Some(id));
        }
        id
    }

    /// Put `member` into group `id`, or into none; false when nothing
    /// changed (it is there already, the group is gone).
    pub fn move_to_group(&mut self, member: &Member, id: Option<u64>) -> bool {
        if self.member_group(member) == id || id.is_some_and(|id| self.group(id).is_none()) {
            return false;
        }
        for group in &mut self.groups {
            match member {
                Member::Worktree(path) => group.worktrees.retain(|known| known != path),
                Member::Conversation(conversation) => {
                    group.conversations.retain(|known| known != conversation)
                }
            }
        }
        if let Some(group) = id.and_then(|id| self.group_mut(id)) {
            match member {
                Member::Worktree(path) => group.worktrees.push(path.clone()),
                Member::Conversation(conversation) => {
                    group.conversations.push(conversation.clone())
                }
            }
        }
        true
    }

    /// Name group `id`; a blank name keeps the one it has.
    pub fn rename_group(&mut self, id: u64, name: &str) -> bool {
        let name = name.trim();
        match self.group_mut(id) {
            Some(group) if !name.is_empty() && group.name != name => {
                group.name = name.to_string();
                true
            }
            _ => false,
        }
    }

    /// Remove group `id`; what it held is in no group again.
    pub fn delete_group(&mut self, id: u64) -> Option<TreeGroup> {
        let ix = self.groups.iter().position(|group| group.id == id)?;
        Some(self.groups.remove(ix))
    }

    pub fn set_group_folded(&mut self, id: u64, folded: bool) {
        if let Some(group) = self.group_mut(id) {
            group.folded = folded;
        }
    }

    /// Move group `id` to where group `target` is: it lands after `target`
    /// when it came from above, before it when it came from below.
    pub fn move_group_to(&mut self, id: u64, target: u64) -> bool {
        let position = |id| self.groups.iter().position(|group| group.id == id);
        let (Some(from), Some(to)) = (position(id), position(target)) else {
            return false;
        };
        if from == to {
            return false;
        }
        let group = self.groups.remove(from);
        self.groups.insert(to, group);
        true
    }

    /// Move group `id` one place up (`-1`) or down (`1`).
    pub fn step_group(&mut self, id: u64, step: isize) -> bool {
        let Some(from) = self.groups.iter().position(|group| group.id == id) else {
            return false;
        };
        let Some(to) = from
            .checked_add_signed(step)
            .filter(|to| *to < self.groups.len())
        else {
            return false;
        };
        self.groups.swap(from, to);
        true
    }

    /// Keep in groups only the worktrees `exists` still knows, and their
    /// conversations (a worktree removed outside SuperGIT must not bring a
    /// new one at its path into its group); true when one went.
    pub fn retain_grouped(&mut self, exists: impl Fn(&Path) -> bool) -> bool {
        let mut changed = false;
        for group in &mut self.groups {
            let before = (group.worktrees.len(), group.conversations.len());
            group.worktrees.retain(|path| exists(path));
            group
                .conversations
                .retain(|conversation| exists(&conversation.worktree));
            changed |= (group.worktrees.len(), group.conversations.len()) != before;
        }
        changed
    }

    /// Ids unique and not zero, a worktree or a conversation in its first
    /// group only, a name for every group (the file may have been edited by
    /// hand).
    pub(super) fn sanitize_groups(&mut self) {
        let mut ids = std::collections::HashSet::new();
        let mut next = self.groups.iter().map(|group| group.id).max().unwrap_or(0);
        let mut seen = std::collections::HashSet::new();
        let mut seen_conversations = std::collections::HashSet::new();
        for group in &mut self.groups {
            if group.id == 0 || !ids.insert(group.id) {
                next += 1;
                group.id = next;
                ids.insert(next);
            }
            group.name = group.name.trim().to_string();
            if group.name.is_empty() {
                group.name = "Group".into();
            }
            group.worktrees.retain(|path| seen.insert(path.clone()));
            group.conversations.retain(|conversation| {
                !conversation.id.is_empty() && seen_conversations.insert(conversation.clone())
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(view: &RepositoryView) -> Vec<&str> {
        view.groups
            .iter()
            .map(|group| group.name.as_str())
            .collect()
    }

    fn worktree(path: &str) -> Member {
        Member::Worktree(PathBuf::from(path))
    }

    #[test]
    fn new_groups_get_free_names_and_take_a_worktree_from_its_group() {
        let mut view = RepositoryView::default();
        let a = Path::new("/w/a");
        let review = view.add_group(Some(&worktree("/w/a")));
        let progress = view.add_group(None);
        assert_eq!(names(&view), ["New Group", "New Group 2"]);
        assert_eq!(view.group_of(a), Some(review));

        assert!(view.move_to_group(&worktree("/w/a"), Some(progress)));
        assert!(!view.move_to_group(&worktree("/w/a"), Some(progress)));
        assert!(
            !view.move_to_group(&worktree("/w/a"), Some(99)),
            "no such group"
        );
        assert_eq!(view.group_of(a), Some(progress));
        assert!(view.group(review).unwrap().worktrees.is_empty());

        assert!(view.move_to_group(&worktree("/w/a"), None));
        assert_eq!(view.group_of(a), None);
    }

    #[test]
    fn a_conversation_joins_a_group_apart_from_its_worktree() {
        let mut view = RepositoryView::default();
        let a = Path::new("/w/a");
        let chat = Member::conversation(a, "draft-1");
        let review = view.add_group(Some(&worktree("/w/a")));
        let later = view.add_group(Some(&chat));
        assert_eq!(view.group_of(a), Some(review), "the worktree stays");
        assert_eq!(view.conversation_group(a, "draft-1"), Some(later));
        assert_eq!(view.conversation_group(a, "draft-2"), None);
        assert_eq!(
            view.conversation_group(Path::new("/w/b"), "draft-1"),
            None,
            "ids are the worktree's"
        );

        assert!(view.move_to_group(&chat, Some(review)));
        assert!(!view.move_to_group(&chat, Some(review)));
        assert_eq!(view.member_group(&chat), Some(review));
        assert!(view.group(later).unwrap().conversations.is_empty());
        assert_eq!(view.group(review).unwrap().worktrees.len(), 1);

        assert!(view.move_to_group(&chat, None));
        assert_eq!(view.conversation_group(a, "draft-1"), None);
        assert_eq!(view.group_of(a), Some(review));

        // A deleted group lets its conversations go back to their worktrees.
        view.move_to_group(&chat, Some(later));
        let deleted = view.delete_group(later).unwrap();
        assert_eq!(deleted.conversations.len(), 1);
        assert_eq!(view.conversation_group(a, "draft-1"), None);
    }

    #[test]
    fn renaming_keeps_the_name_when_blank_and_ids_survive_deletes() {
        let mut view = RepositoryView::default();
        let first = view.add_group(None);
        let second = view.add_group(Some(&worktree("/w/b")));
        assert!(view.rename_group(first, "  Review pending "));
        assert!(!view.rename_group(first, "   "));
        assert_eq!(view.group(first).unwrap().name, "Review pending");

        let deleted = view.delete_group(second).unwrap();
        assert_eq!(deleted.worktrees, [PathBuf::from("/w/b")]);
        assert_eq!(view.group_of(Path::new("/w/b")), None);
        // A new group never takes an id a menu may still hold.
        let third = view.add_group(None);
        assert_ne!(third, first);
        assert_eq!(names(&view), ["Review pending", "New Group"]);
    }

    #[test]
    fn groups_move_into_the_place_they_are_dropped_on() {
        let mut view = RepositoryView::default();
        let [a, b, c] = [(); 3].map(|_| view.add_group(None));
        for (id, name) in [(a, "A"), (b, "B"), (c, "C")] {
            view.rename_group(id, name);
        }
        // Down onto C: after it. Up onto B: before it.
        assert!(view.move_group_to(a, c));
        assert_eq!(names(&view), ["B", "C", "A"]);
        assert!(view.move_group_to(a, b));
        assert_eq!(names(&view), ["A", "B", "C"]);
        assert!(!view.move_group_to(a, a));

        assert!(view.step_group(b, -1));
        assert_eq!(names(&view), ["B", "A", "C"]);
        assert!(!view.step_group(b, -1), "already first");
        assert!(!view.step_group(c, 1), "already last");
    }

    #[test]
    fn saved_groups_load_repaired_and_drop_removed_worktrees() {
        let mut view: RepositoryView = serde_json::from_str(
            r#"{"groups":[
                {"id":3,"name":"Review","worktrees":["/w/a","/w/b"],
                 "conversations":[{"worktree":"/w/b","id":"draft-1"},
                                  {"worktree":"/w/c","id":""}]},
                {"id":3,"name":" ","worktrees":["/w/a","/w/c"],"folded":true,
                 "conversations":[{"worktree":"/w/b","id":"draft-1"},
                                  {"worktree":"/w/c","id":"draft-2"}]},
                {"name":"Later"}
            ]}"#,
        )
        .unwrap();
        view.sanitize();
        let ids: Vec<u64> = view.groups.iter().map(|group| group.id).collect();
        assert_eq!(ids, [3, 4, 5]);
        assert_eq!(names(&view), ["Review", "Group", "Later"]);
        assert_eq!(view.groups[1].worktrees, [PathBuf::from("/w/c")]);
        assert!(view.groups[1].folded);
        assert_eq!(
            view.groups[0].conversations,
            [GroupedConversation {
                worktree: "/w/b".into(),
                id: "draft-1".into()
            }],
            "no conversation without an id"
        );
        assert_eq!(view.groups[1].conversations.len(), 1, "first group only");

        // A worktree that is gone takes its conversations out too.
        assert!(view.retain_grouped(|path| path != Path::new("/w/b")));
        assert!(!view.retain_grouped(|_| true));
        assert_eq!(view.groups[0].worktrees, [PathBuf::from("/w/a")]);
        assert!(view.groups[0].conversations.is_empty());
        assert_eq!(
            view.conversation_group(Path::new("/w/c"), "draft-2"),
            Some(4)
        );

        let empty: RepositoryView = serde_json::from_str("{}").unwrap();
        assert!(empty.groups.is_empty());
        let json = serde_json::to_string(&RepositoryView::default()).unwrap();
        assert!(!json.contains("groups"), "no groups, no key: {json}");
        // Groups of worktrees only are written as before.
        let mut view = RepositoryView::default();
        view.add_group(Some(&worktree("/w/a")));
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains(r#""conversations":["#), "{json}");
    }
}
