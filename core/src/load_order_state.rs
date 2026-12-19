//! The load order state: which mods are enabled and in what order.

use crate::merge::patch;
use crate::mods::display_name;
use crate::mods::{Mod, checks};
use crate::settings::DisabledOrder;

/// How many load order steps Ctrl+Z can go back.
const MAX_HISTORY: usize = 100;

/// A load order snapshot: enabled mod ids (not indices, so it still
/// applies after mods are added or removed) plus whether it was dirty.
type Snapshot = (Vec<String>, bool);

pub struct State {
    pub mods: Vec<Mod>,
    /// Indices into `mods`, in load order.
    pub enabled: Vec<usize>,
    pub dirty: bool,
    /// Bumped on every load order change, so conflict reports can tell
    /// whether they still describe it.
    pub revision: u64,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    histories: std::collections::HashMap<String, (Vec<Snapshot>, Vec<Snapshot>)>,
}

impl State {
    pub fn new(mods: Vec<Mod>) -> Self {
        let mut enabled: Vec<usize> = (0..mods.len()).filter(|&i| mods[i].load_position.is_some()).collect();
        enabled.sort_by_key(|&i| mods[i].load_position);
        let mut state = Self {
            mods,
            enabled,
            dirty: false,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            histories: std::collections::HashMap::new(),
        };
        // A saved order with the patch elsewhere gets fixed on the next save.
        state.dirty = state.pin_patch();
        state
    }

    fn snapshot(&self) -> Snapshot {
        (self.enabled_ids(), self.dirty)
    }

    /// Records the current load order for undo and drops the redo stack.
    /// Called before every change.
    fn checkpoint(&mut self) {
        if self.undo.len() >= MAX_HISTORY {
            self.undo.remove(0);
        }
        self.undo.push(self.snapshot());
        self.redo.clear();
    }

    /// Restores `snapshot`, skipping ids that are no longer installed.
    fn apply(&mut self, (ids, dirty): Snapshot) {
        let index: std::collections::HashMap<&str, usize> = self.mods.iter().enumerate().map(|(i, m)| (m.id.as_str(), i)).collect();
        self.enabled = ids.iter().filter_map(|id| index.get(id.as_str()).copied()).collect();
        self.dirty = dirty;
        self.pin_patch();
        self.revision += 1;
    }

    /// Undoes the last load order change. Returns whether there was one.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.apply(previous);
        true
    }

    /// Redoes an undone change. Returns whether there was one.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.apply(next);
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Saves the current undo/redo history under `from` and loads `to`'s
    /// history for this session, so switching collections doesn't mix them.
    pub fn switch_history(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        let current = (std::mem::take(&mut self.undo), std::mem::take(&mut self.redo));
        self.histories.insert(from.to_owned(), current);
        if let Some((undo, redo)) = self.histories.remove(to) {
            self.undo = undo;
            self.redo = redo;
        }
    }

    /// Moves any saved undo/redo history from `from` to `to` when a
    /// collection is renamed.
    pub fn rename_collection(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        if let Some(history) = self.histories.remove(from) {
            self.histories.insert(to.to_owned(), history);
        }
    }

    /// Updates a mod's id, display name, and content path across the mod list
    /// and undo/redo history (used when a collection's patch is renamed).
    pub fn rename_mod(&mut self, old_id: &str, new_id: &str, new_name: &str, new_content: Option<std::path::PathBuf>) {
        if let Some(m) = self.mods.iter_mut().find(|m| m.id == old_id) {
            m.id = new_id.to_owned();
            m.descriptor.name = new_name.to_owned();
            if let Some(dir) = new_content {
                m.content = Some(dir);
            }
        }
        if old_id != new_id {
            let replace = |snapshots: &mut [Snapshot]| {
                for (ids, _) in snapshots {
                    for id in ids {
                        if id == old_id {
                            *id = new_id.to_owned();
                        }
                    }
                }
            };
            replace(&mut self.undo);
            replace(&mut self.redo);
            for (u, r) in self.histories.values_mut() {
                replace(u);
                replace(r);
            }
        }
    }

    /// Keeps the merged patch at the very end of the load order: its merged
    /// files and fixes only win when it loads after every mod. Every change
    /// to the order goes through here. Returns whether it had to move.
    pub fn pin_patch(&mut self) -> bool {
        let Some(at) = self.enabled.iter().position(|&i| patch::is_patch(&self.mods[i].id)) else {
            return false;
        };
        if at + 1 == self.enabled.len() {
            return false;
        }
        let patch = self.enabled.remove(at);
        self.enabled.push(patch);
        true
    }

    pub fn disabled(&self) -> Vec<usize> {
        let mut disabled: Vec<usize> = (0..self.mods.len()).filter(|i| !self.enabled.contains(i)).collect();
        disabled.sort_by_cached_key(|&i| self.mods[i].descriptor.name.to_lowercase());
        disabled
    }

    /// The disabled mods in `order`, by the names in `aliases` where the
    /// user gave one. Ties, and mods whose files can't be found, go by name.
    pub fn disabled_in(&self, order: DisabledOrder, aliases: &std::collections::BTreeMap<String, String>) -> Vec<usize> {
        let mut disabled = self.disabled();
        disabled.sort_by_cached_key(|&i| aliases.get(&self.mods[i].id).unwrap_or(&self.mods[i].descriptor.name).to_lowercase());
        if order == DisabledOrder::RecentlyUpdated {
            // Stable, so equal times stay in name order.
            disabled.sort_by_cached_key(|&i| std::cmp::Reverse(self.mods[i].updated()));
        }
        disabled
    }

    /// Enabling appends to the end of the load order.
    pub fn set_enabled(&mut self, index: usize, on: bool) {
        match (on, self.enabled.iter().position(|&i| i == index)) {
            (true, None) => {
                self.checkpoint();
                self.enabled.push(index);
            }
            (false, Some(p)) => {
                self.checkpoint();
                self.enabled.remove(p);
            }
            _ => return,
        }
        self.pin_patch();
        self.dirty = true;
        self.revision += 1;
    }

    /// Enables or disables several mods as one undoable change. Enabled
    /// ones are appended in the order given. Returns whether anything
    /// changed.
    pub fn set_enabled_many(&mut self, indices: &[usize], on: bool) -> bool {
        let changes: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|i| *i < self.mods.len() && self.enabled.contains(i) != on)
            .collect();
        if changes.is_empty() {
            return false;
        }
        self.checkpoint();
        if on {
            for i in changes {
                if !self.enabled.contains(&i) {
                    self.enabled.push(i);
                }
            }
        } else {
            self.enabled.retain(|i| !changes.contains(i));
        }
        self.pin_patch();
        self.dirty = true;
        self.revision += 1;
        true
    }

    /// Moves the enabled ones of `indices` to the top or the bottom of the
    /// load order, keeping their order among themselves, as one undoable
    /// change. Returns whether the order changed.
    pub fn move_many(&mut self, indices: &[usize], to_top: bool) -> bool {
        self.move_group(indices, if to_top { 0 } else { self.enabled.len() })
    }

    /// Moves the enabled ones of `indices` in front of slot `before`
    /// (`0..=enabled.len()`), keeping their relative order, as one undoable
    /// change. Returns whether the order changed.
    pub fn move_group(&mut self, indices: &[usize], before: usize) -> bool {
        let clamped = before.min(self.enabled.len());
        let shift = self.enabled[..clamped].iter().filter(|i| indices.contains(i)).count();
        let (picked, rest): (Vec<usize>, Vec<usize>) = self.enabled.iter().partition(|i| indices.contains(i));
        if picked.is_empty() {
            return false;
        }
        let insert_at = (clamped - shift).min(rest.len());
        let sorted = [&rest[..insert_at], &picked[..], &rest[insert_at..]].concat();
        self.reorder(sorted)
    }

    /// Moves the mod at load position `from` in front of the mod currently at
    /// `before` (`before == len` moves it to the end).
    /// Moves the mod at load position `from` so it ends up at position `to`
    /// (both 0-based; `to` is clamped to the list).
    pub fn move_to(&mut self, from: usize, to: usize) {
        let to = to.min(self.enabled.len().saturating_sub(1));
        self.move_enabled(from, if to > from { to + 1 } else { to });
    }

    pub fn move_enabled(&mut self, from: usize, mut before: usize) {
        if from >= self.enabled.len() {
            return;
        }
        if before > from {
            before -= 1;
        }
        if before == from {
            return;
        }
        self.checkpoint();
        let item = self.enabled.remove(from);
        self.enabled.insert(before.min(self.enabled.len()), item);
        self.pin_patch();
        self.dirty = true;
        self.revision += 1;
    }

    /// Enables every mod (newly enabled ones go to the end, alphabetically)
    /// or disables them all. Returns whether anything changed.
    pub fn set_all(&mut self, on: bool) -> bool {
        if on {
            let disabled = self.disabled();
            if disabled.is_empty() {
                return false;
            }
            self.checkpoint();
            self.enabled.extend(disabled);
        } else {
            if self.enabled.is_empty() {
                return false;
            }
            self.checkpoint();
            self.enabled.clear();
        }
        self.pin_patch();
        self.dirty = true;
        self.revision += 1;
        true
    }

    /// Moves mods after the mods they depend on. Returns whether the
    /// order changed.
    pub fn sort_by_dependencies(&mut self) -> bool {
        let sorted = checks::sort_by_dependencies(&self.mods, &self.enabled);
        self.reorder(sorted)
    }

    /// Computes a cycle-aware minimal-movement dependency fix plan and
    /// applies it as a single undoable reorder.
    pub fn sort_by_dependencies_minimal(&mut self) -> checks::DependencyFixPlan {
        let plan = checks::plan_dependency_fix(&self.mods, &self.enabled, checks::FixStrategy::Minimal);
        self.reorder(plan.order.clone());
        plan
    }

    /// Sorts the enabled mods by name, keeping each after the mods it
    /// depends on. Returns whether the order changed.
    pub fn sort_alphabetically(&mut self) -> bool {
        let sorted = checks::sort_alphabetically(&self.mods, &self.enabled);
        self.reorder(sorted)
    }

    /// Puts the enabled mods in `sorted` order, as one undoable change.
    /// Returns whether the order changed.
    pub fn reorder(&mut self, sorted: Vec<usize>) -> bool {
        if sorted == self.enabled {
            return false;
        }
        self.checkpoint();
        self.enabled = sorted;
        self.pin_patch();
        self.dirty = true;
        self.revision += 1;
        true
    }

    /// Drops mods by id, keeping the load order of the rest. Removing an
    /// enabled mod counts as a change.
    pub fn remove_mods(&mut self, ids: &[String]) {
        if self.mods.iter().any(|m| ids.contains(&m.id)) {
            self.checkpoint();
        }
        let enabled_ids = self.enabled_ids();
        let before = enabled_ids.len();
        self.mods.retain(|m| !ids.contains(&m.id));
        let index: std::collections::HashMap<&str, usize> = self.mods.iter().enumerate().map(|(i, m)| (m.id.as_str(), i)).collect();
        self.enabled = enabled_ids.iter().filter_map(|id| index.get(id.as_str()).copied()).collect();
        self.pin_patch();
        if self.enabled.len() != before {
            self.dirty = true;
        }
        self.revision += 1;
    }

    /// Replaces the load order with `ids` as an undoable change; returns those
    /// not installed.
    pub fn set_enabled_ids(&mut self, ids: &[String]) -> Vec<String> {
        self.checkpoint();
        self.apply_enabled_ids(ids)
    }

    /// Replaces the load order with `ids` without recording an undo step
    /// (for loading another collection's saved order); returns those not
    /// installed.
    pub fn replace_enabled_ids(&mut self, ids: &[String]) -> Vec<String> {
        self.apply_enabled_ids(ids)
    }

    fn apply_enabled_ids(&mut self, ids: &[String]) -> Vec<String> {
        let index: std::collections::HashMap<&str, usize> = self.mods.iter().enumerate().map(|(i, m)| (m.id.as_str(), i)).collect();
        let mut missing = Vec::new();
        let mut enabled = Vec::new();
        for id in ids {
            match index.get(id.as_str()) {
                Some(&i) if !enabled.contains(&i) => enabled.push(i),
                Some(_) => {}
                None => missing.push(id.clone()),
            }
        }
        self.enabled = enabled;
        self.pin_patch();
        self.dirty = true;
        self.revision += 1;
        missing
    }

    /// Enables the mods in `returned`, which just became installed, each
    /// after the mod before it in `collection`, the saved order that kept
    /// their places. Returns their names.
    pub fn restore_returned(&mut self, collection: &[String], returned: &std::collections::HashSet<String>) -> Vec<String> {
        let index = |id: &str| self.mods.iter().position(|m| m.id == id);
        let mut names = Vec::new();
        let mut enabled = self.enabled.clone();
        for (at, id) in collection.iter().enumerate() {
            let Some(i) = index(id).filter(|i| returned.contains(id) && !enabled.contains(i)) else {
                continue;
            };
            let slot = collection[..at]
                .iter()
                .rev()
                .find_map(|before| index(before).and_then(|b| enabled.iter().position(|&e| e == b)))
                .map_or(0, |p| p + 1);
            enabled.insert(slot, i);
            names.push(display_name(&self.mods[i]).to_owned());
        }
        if !names.is_empty() {
            self.checkpoint();
            self.enabled = enabled;
            self.pin_patch();
            self.dirty = true;
            self.revision += 1;
        }
        names
    }

    /// Swaps in a freshly discovered mod list, keeping the current load
    /// order and unsaved changes. New mods start disabled. Returns the
    /// names of mods that appeared, and of those that went away (or whose
    /// files did).
    pub fn reload(&mut self, mods: Vec<Mod>) -> (Vec<String>, Vec<String>) {
        let old: std::collections::HashMap<&str, &Mod> = self.mods.iter().map(|m| (m.id.as_str(), m)).collect();
        let added = mods
            .iter()
            .filter(|m| !old.contains_key(m.id.as_str()))
            .map(|m| display_name(m).to_owned())
            .collect();
        let new: std::collections::HashMap<&str, &Mod> = mods.iter().map(|m| (m.id.as_str(), m)).collect();
        let removed = self
            .mods
            .iter()
            .filter(|m| match new.get(m.id.as_str()) {
                None => true,
                Some(n) => m.content.is_some() && n.content.is_none(),
            })
            .map(|m| display_name(m).to_owned())
            .collect();
        let (ids, dirty) = self.snapshot();
        let before = ids.len();
        self.mods = mods;
        // Not a change the user made, so it isn't recorded for undo; the
        // snapshots are ids, so history still applies.
        self.apply((ids, dirty));
        if self.enabled.len() != before {
            self.dirty = true;
        }
        (added, removed)
    }

    pub fn enabled_ids(&self) -> Vec<String> {
        self.enabled.iter().map(|&i| self.mods[i].id.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods;

    fn state(enabled: &[usize]) -> State {
        let mods = (0..4)
            .map(|i| Mod {
                id: format!("mod/{i}.mod"),
                descriptor: mods::Descriptor {
                    name: format!("{i}"),
                    ..Default::default()
                },
                content: None,
                source: mods::Source::Local,
                load_position: enabled.iter().position(|&e| e == i),
                error: None,
                steam: None,
                requires: Vec::new(),
            })
            .collect();
        State::new(mods)
    }

    #[test]
    fn moves_within_load_order() {
        let mut s = state(&[0, 1, 2]);
        s.move_enabled(0, 2);
        assert_eq!(s.enabled, [1, 0, 2]);
        s.move_enabled(2, 0);
        assert_eq!(s.enabled, [2, 1, 0]);
        s.move_enabled(0, 3);
        assert_eq!(s.enabled, [1, 0, 2]);
        assert!(s.dirty);

        let mut s = state(&[0, 1]);
        s.move_enabled(0, 1);
        assert_eq!(s.enabled, [0, 1]);
        assert!(!s.dirty, "dropping a mod onto its own slot is a no-op");
    }

    #[test]
    fn enables_and_disables_all_with_undo() {
        let mut s = state(&[2, 0]);
        assert!(s.set_all(true));
        assert_eq!(s.enabled, [2, 0, 1, 3], "new mods go to the end, keeping the existing order");
        assert!(!s.set_all(true));
        assert!(s.undo());
        assert_eq!(s.enabled, [2, 0]);
        assert!(!s.dirty, "undo restores the saved state");
        assert!(s.redo());
        assert_eq!(s.enabled, [2, 0, 1, 3]);
        assert!(s.undo());
        assert!(s.set_all(false));
        assert!(s.enabled.is_empty() && s.dirty);
        assert!(!s.set_all(false));
        assert!(!s.redo(), "a new change drops the redo stack");
    }

    #[test]
    fn removing_mods_keeps_the_order() {
        let mut s = state(&[3, 1, 0]);
        s.remove_mods(&["mod/1.mod".into()]);
        assert_eq!(s.enabled_ids(), ["mod/3.mod", "mod/0.mod"]);
        assert!(s.dirty);
        let mut s = state(&[0]);
        s.remove_mods(&["mod/2.mod".into()]);
        assert_eq!(s.enabled_ids(), ["mod/0.mod"]);
        assert!(!s.dirty, "removing a disabled mod doesn't change the load order");
    }

    #[test]
    fn patch_always_loads_last() {
        let mut s = state(&[0, 1]);
        s.mods.push(Mod {
            id: patch::test_target().id(),
            descriptor: Default::default(),
            content: None,
            source: mods::Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        });
        s.set_enabled(4, true);
        s.set_enabled(2, true);
        assert_eq!(s.enabled, [0, 1, 2, 4], "enabling another mod still puts it before the patch");
        s.move_to(3, 0);
        assert_eq!(s.enabled, [0, 1, 2, 4], "the patch can't be moved up");
        s.move_to(0, 99);
        assert_eq!(s.enabled, [1, 2, 0, 4], "moving to the bottom stops above the patch");
        s.set_enabled_ids(&[patch::test_target().id(), "mod/3.mod".into()]);
        assert_eq!(s.enabled, [3, 4], "collections and imports can't put it first");
        assert!(s.undo(), "collection switches are undoable");
        assert_eq!(s.enabled, [1, 2, 0, 4]);
        assert!(s.redo());
        assert_eq!(s.enabled, [3, 4]);
        assert!(s.undo());
        assert!(s.set_all(true));
        assert_eq!(*s.enabled.last().unwrap(), 4);

        let mods = vec![
            Mod {
                id: patch::test_target().id(),
                descriptor: Default::default(),
                content: None,
                source: mods::Source::Local,
                load_position: Some(0),
                error: None,
                steam: None,
                requires: Vec::new(),
            },
            Mod {
                id: "mod/a.mod".into(),
                descriptor: Default::default(),
                content: None,
                source: mods::Source::Local,
                load_position: Some(1),
                error: None,
                steam: None,
                requires: Vec::new(),
            },
        ];
        let s = State::new(mods);
        assert_eq!(s.enabled, [1, 0], "a saved order with the patch first is fixed on load");
        assert!(s.dirty);
    }

    #[test]
    fn orders_disabled_mods() {
        let root = std::env::temp_dir().join(format!("drukhal-disabled-order-{}", std::process::id()));
        let mut s = state(&[0]);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for (i, age) in [(1, old), (3, std::time::SystemTime::now())] {
            let dir = root.join(i.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            #[cfg(windows)]
            let folder = {
                use std::os::windows::fs::OpenOptionsExt;
                // Windows opens a folder only with backup semantics; asks
                // for nothing but writing its attributes.
                const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
                const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
                std::fs::OpenOptions::new()
                    .access_mode(FILE_WRITE_ATTRIBUTES)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                    .open(&dir)
            };
            #[cfg(unix)]
            let folder = std::fs::File::open(&dir);
            folder.unwrap().set_modified(age).unwrap();
            s.mods[i].content = Some(dir);
        }
        let none = Default::default();
        assert_eq!(s.disabled_in(DisabledOrder::Name, &none), [1, 2, 3]);
        assert_eq!(
            s.disabled_in(DisabledOrder::RecentlyUpdated, &none),
            [3, 1, 2],
            "newest first, missing files last"
        );
        let aliases = [("mod/3.mod".to_owned(), "0 first".to_owned())].into();
        assert_eq!(s.disabled_in(DisabledOrder::Name, &aliases), [3, 1, 2], "by the name the user gave");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn puts_returned_mods_back_in_place() {
        let mut s = state(&[0, 2]);
        let collection: Vec<String> = ["mod/0.mod", "mod/1.mod", "mod/2.mod", "mod/3.mod"].map(String::from).to_vec();
        let returned = ["mod/1.mod".to_owned(), "mod/3.mod".to_owned()].into();
        assert_eq!(s.restore_returned(&collection, &returned), ["1", "3"]);
        assert_eq!(s.enabled, [0, 1, 2, 3]);
        assert!(s.dirty);
        assert!(s.restore_returned(&collection, &returned).is_empty(), "already enabled");
    }

    #[test]
    fn moves_to_a_position() {
        let mut s = state(&[0, 1, 2, 3]);
        s.move_to(0, 2);
        assert_eq!(s.enabled, [1, 2, 0, 3], "the mod ends up at the typed position");
        s.move_to(3, 0);
        assert_eq!(s.enabled, [3, 1, 2, 0]);
        s.move_to(1, 99);
        assert_eq!(s.enabled, [3, 2, 0, 1], "past the end moves to the bottom");
        let before = s.revision;
        s.move_to(2, 2);
        assert_eq!(s.revision, before, "same position is a no-op");
    }

    #[test]
    fn changes_many_mods_in_one_step() {
        let mut s = state(&[0, 1, 2]);
        s.mods.push(Mod {
            id: "mod/4.mod".into(),
            ..s.mods[0].clone()
        });
        assert!(s.set_enabled_many(&[4, 1, 3], true), "only 4 and 3 change");
        assert_eq!(s.enabled, [0, 1, 2, 4, 3], "appended in the order given");
        assert!(s.move_many(&[3, 1], true));
        assert_eq!(s.enabled, [1, 3, 0, 2, 4], "kept in load order among themselves");
        assert!(s.move_many(&[1, 3], false));
        assert_eq!(s.enabled, [0, 2, 4, 1, 3]);
        assert!(!s.move_many(&[1, 3], false), "already there");
        assert!(s.set_enabled_many(&[0, 4, 3], false));
        assert_eq!(s.enabled, [2, 1]);
        assert!(!s.set_enabled_many(&[0], false));
        for expected in [vec![0, 2, 4, 1, 3], vec![1, 3, 0, 2, 4], vec![0, 1, 2, 4, 3], vec![0, 1, 2]] {
            assert!(s.undo());
            assert_eq!(s.enabled, expected, "each bulk change is one step");
        }
        assert!(!s.undo());
    }

    #[test]
    fn toggling_appends_and_removes() {
        let mut s = state(&[2, 0]);
        assert_eq!(s.disabled(), [1, 3]);
        s.set_enabled(3, true);
        s.set_enabled(2, false);
        assert_eq!(s.enabled, [0, 3]);
        assert_eq!(s.enabled_ids(), ["mod/0.mod", "mod/3.mod"]);
    }

    #[test]
    fn undo_redo_walks_back_through_changes() {
        let mut s = state(&[0, 1]);
        assert!(!s.can_undo() && !s.can_redo());
        assert!(!s.undo(), "nothing to undo at first");
        assert!(!s.redo(), "nothing to redo at first");
        s.set_enabled(2, true);
        s.move_to(0, 2);
        assert_eq!(s.enabled, [1, 2, 0]);
        assert!(s.can_undo() && !s.can_redo());
        assert!(s.undo());
        assert_eq!(s.enabled, [0, 1, 2]);
        assert!(s.can_undo() && s.can_redo());
        assert!(s.undo());
        assert_eq!(s.enabled, [0, 1]);
        assert!(!s.dirty, "undo restores the dirty flag too");
        assert!(!s.can_undo() && s.can_redo());
        assert!(!s.undo(), "history runs out");
        assert!(s.redo());
        assert_eq!(s.enabled, [0, 1, 2]);
        assert!(s.redo());
        assert_eq!(s.enabled, [1, 2, 0]);
        assert!(!s.redo(), "redo runs out");
    }

    #[test]
    fn no_op_changes_leave_no_history() {
        let mut s = state(&[0, 1]);
        s.set_enabled(0, true);
        assert!(!s.can_undo(), "enabling an enabled mod is a no-op");
        s.move_enabled(0, 1);
        assert!(!s.can_undo(), "dropping onto its own slot is a no-op");
        s.set_enabled(5, false);
        assert!(!s.can_undo(), "disabling a missing index is a no-op");
    }

    #[test]
    fn undo_survives_mods_being_removed() {
        let mut s = state(&[0, 1, 2]);
        s.move_to(0, 2);
        assert_eq!(s.enabled, [1, 2, 0]);
        s.remove_mods(&["mod/1.mod".into()]);
        assert_eq!(s.enabled_ids(), ["mod/2.mod", "mod/0.mod"]);
        assert!(s.undo());
        // mod/1 is gone, so only the surviving order comes back.
        assert_eq!(s.enabled_ids(), ["mod/2.mod", "mod/0.mod"]);
        // The move itself is still on the stack: undo again for [0, 1, 2]
        // minus the removed mod.
        assert!(s.undo());
        assert_eq!(s.enabled_ids(), ["mod/0.mod", "mod/2.mod"]);
    }

    #[test]
    fn history_is_capped() {
        let mut s = state(&[0]);
        for _ in 0..(MAX_HISTORY + 10) {
            let on = !s.enabled.contains(&1);
            s.set_enabled(1, on);
        }
        let mut steps = 0;
        while s.undo() {
            steps += 1;
        }
        assert_eq!(steps, MAX_HISTORY);
    }

    #[test]
    fn applying_a_collection_that_lists_a_deleted_mod_neither_enables_nor_saves_it() {
        let mut s = state(&[0]);

        let missing = s.set_enabled_ids(&["mod/deleted.mod".into(), "mod/2.mod".into()]);

        assert_eq!(missing, ["mod/deleted.mod"]);
        assert_eq!(s.enabled_ids(), ["mod/2.mod"]);
    }

    #[test]
    fn reloading_keeps_the_order_and_disables_new_mods() {
        let mut s = state(&[2, 0]);
        for m in &mut s.mods {
            m.content = Some(std::path::PathBuf::from(&m.id));
        }
        s.move_to(0, 1);
        assert!(s.dirty);
        // On disk: mod 1 is gone, mod 3 lost its files, mod 4 is new and
        // already in the saved load order.
        let mut mods: Vec<Mod> = s.mods.iter().filter(|m| m.id != "mod/1.mod").cloned().collect();
        mods.iter_mut().find(|m| m.id == "mod/3.mod").unwrap().content = None;
        let mut new = mods[0].clone();
        new.id = "mod/4.mod".into();
        new.descriptor.name = "4".into();
        new.load_position = Some(0);
        mods.insert(0, new);

        let (added, removed) = s.reload(mods);
        assert_eq!(added, ["4"]);
        assert_eq!(removed, ["1", "3"]);
        assert_eq!(s.enabled_ids(), ["mod/0.mod", "mod/2.mod"], "unsaved order kept");
        assert!(s.dirty, "still unsaved");
        assert!(!s.enabled_ids().contains(&"mod/4.mod".to_owned()), "new mods start disabled");
        assert!(s.undo(), "history survives a reload");
        assert_eq!(s.enabled_ids(), ["mod/2.mod", "mod/0.mod"]);

        // Dropping an enabled mod changes the load order.
        let mut s = state(&[0, 1]);
        let mods = s.mods.iter().filter(|m| m.id != "mod/1.mod").cloned().collect();
        s.reload(mods);
        assert_eq!(s.enabled_ids(), ["mod/0.mod"]);
        assert!(s.dirty);
    }

    #[test]
    fn switching_history_isolates_collections() {
        let mut s = state(&[0, 1, 2]);
        s.move_to(0, 2);
        assert!(s.can_undo());

        s.switch_history("Default", "Ironman");
        s.replace_enabled_ids(&["mod/2.mod".into(), "mod/0.mod".into()]);
        assert!(!s.can_undo(), "new collection starts with no undo history");

        s.switch_history("Ironman", "Default");
        s.replace_enabled_ids(&["mod/1.mod".into(), "mod/2.mod".into(), "mod/0.mod".into()]);
        assert!(s.undo());
        assert_eq!(s.enabled_ids(), ["mod/0.mod", "mod/1.mod", "mod/2.mod"]);
    }

    #[test]
    fn move_group_keeps_relative_order_in_one_undo_step() {
        let mut s = state(&[0, 1, 2, 3]);
        assert!(s.move_group(&[0, 2], 4));
        assert_eq!(s.enabled_ids(), ["mod/1.mod", "mod/3.mod", "mod/0.mod", "mod/2.mod"]);
        assert!(s.move_group(&[0, 2], 0));
        assert_eq!(s.enabled_ids(), ["mod/0.mod", "mod/2.mod", "mod/1.mod", "mod/3.mod"]);
        assert!(s.undo());
        assert_eq!(s.enabled_ids(), ["mod/1.mod", "mod/3.mod", "mod/0.mod", "mod/2.mod"]);
        assert!(s.undo());
        assert_eq!(s.enabled_ids(), ["mod/0.mod", "mod/1.mod", "mod/2.mod", "mod/3.mod"]);
    }
}
