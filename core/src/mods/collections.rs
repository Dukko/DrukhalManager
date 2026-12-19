//! Collections: named load orders the user switches between, stored in the
//! app's data dir. Like Irony Mod Manager's collections
//! (MIT, © 2020 Mario, https://github.com/bcssov/IronyModManager), they can be
//! exported to a file to share and imported from one, with mods matched by
//! Steam id so the file works on other machines.
//! Side-by-side collection diffing and staging helpers are adapted from
//! Codex: Stellaris `playsets/diff.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::merge::patch::{self, Target};

use super::Mod;

pub const DEFAULT: &str = "Default";

/// Color stripe for MO2-style collapsible load-order section separators.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeparatorColor {
    #[default]
    Slate,
    Blue,
    Green,
    Amber,
    Red,
    Purple,
}

impl SeparatorColor {
    pub fn next(self) -> Self {
        match self {
            SeparatorColor::Slate => SeparatorColor::Blue,
            SeparatorColor::Blue => SeparatorColor::Green,
            SeparatorColor::Green => SeparatorColor::Amber,
            SeparatorColor::Amber => SeparatorColor::Red,
            SeparatorColor::Red => SeparatorColor::Purple,
            SeparatorColor::Purple => SeparatorColor::Slate,
        }
    }
}

/// Visual-only MO2-style collapsible section header anchored above `before_mod`
/// (or at the end when `None`). Never enters `Collection::mods`, `dlc_load.json`,
/// or `launcher-v2.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Separator {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_mod: Option<String>,
    #[serde(default)]
    pub color: SeparatorColor,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub name: String,
    /// Descriptor ids (`mod/ugc_1.mod`) in load order, including mods that
    /// aren't installed, which keep their place until they're back.
    pub mods: Vec<String>,
    /// The mods' names, so ones that aren't installed can still be shown.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, String>,
    /// The folder of its merged patch, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// Where the patch's folder is when not in the game's mod folder, such
    /// as the Extra Mod Folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_dir: Option<PathBuf>,
    /// Its frozen copies of Workshop mods, by the copies' ids.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub frozen: BTreeMap<String, super::freeze::Frozen>,
    /// Visual-only custom section separators; never written to the game load order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub separators: Vec<Separator>,
}

/// A mod in a collection that isn't installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub id: String,
    pub name: String,
    /// The installed mod it loads after, if any.
    pub after: Option<String>,
    pub steam_id: Option<u64>,
}

impl Collection {
    pub fn new(name: &str, mods: Vec<String>) -> Self {
        Self {
            name: name.to_owned(),
            mods,
            names: BTreeMap::new(),
            patch: None,
            patch_dir: None,
            frozen: BTreeMap::new(),
            separators: Vec::new(),
        }
    }

    pub fn add_separator(&mut self, title: &str, before_mod: Option<String>, color: SeparatorColor) -> String {
        let mut n = self.separators.len() + 1;
        let id = loop {
            let candidate = format!("sep-{n}");
            if !self.separators.iter().any(|s| s.id == candidate) {
                break candidate;
            }
            n += 1;
        };
        let clean = title.trim();
        self.separators.push(Separator {
            id: id.clone(),
            title: if clean.is_empty() { "Section".to_owned() } else { clean.to_owned() },
            before_mod,
            color,
            collapsed: false,
        });
        id
    }

    pub fn rename_separator(&mut self, id: &str, title: &str) {
        let clean = title.trim();
        if !clean.is_empty()
            && let Some(sep) = self.separators.iter_mut().find(|s| s.id == id)
        {
            sep.title = clean.to_owned();
        }
    }

    pub fn cycle_separator_color(&mut self, id: &str) {
        if let Some(sep) = self.separators.iter_mut().find(|s| s.id == id) {
            sep.color = sep.color.next();
        }
    }

    pub fn toggle_separator_collapsed(&mut self, id: &str) {
        if let Some(sep) = self.separators.iter_mut().find(|s| s.id == id) {
            sep.collapsed = !sep.collapsed;
        }
    }

    pub fn remove_separator(&mut self, id: &str) {
        self.separators.retain(|s| s.id != id);
    }

    /// Re-anchors any separator whose `before_mod` disappeared from `self.mods`
    /// onto the next surviving mod from `previous_order`, or `None` at the end.
    pub fn reanchor_separators(&mut self, previous_order: &[String]) {
        let current: HashSet<&str> = self.mods.iter().map(String::as_str).collect();
        for sep in &mut self.separators {
            let Some(anchor) = sep.before_mod.as_deref() else { continue };
            if current.contains(anchor) {
                continue;
            }
            sep.before_mod = previous_order
                .iter()
                .position(|id| id == anchor)
                .and_then(|pos| previous_order[pos + 1..].iter().find(|id| current.contains(id.as_str())).cloned());
        }
    }

    /// Makes `enabled`, the load order being saved, the collection's mods.
    /// Mods that aren't installed stay after the mod they followed, and
    /// every mod's name is remembered.
    pub fn update(&mut self, enabled: Vec<String>, installed: &[Mod]) {
        let previous = self.mods.clone();
        let known: HashSet<&str> = installed.iter().map(|m| m.id.as_str()).collect();
        let mut mods = enabled;
        for (at, id) in self.mods.iter().enumerate() {
            if known.contains(id.as_str()) || mods.contains(id) {
                continue;
            }
            // After the nearest earlier mod that's still in the list.
            let slot = self.mods[..at]
                .iter()
                .rev()
                .find_map(|before| mods.iter().position(|m| m == before))
                .map_or(0, |p| p + 1);
            mods.insert(slot, id.clone());
        }
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        for id in &mods {
            let name = installed
                .iter()
                .find(|m| &m.id == id)
                .map(|m| m.descriptor.name.trim().to_owned())
                .filter(|n| !n.is_empty())
                .or_else(|| self.names.get(id).cloned());
            if let Some(name) = name {
                names.insert(id.clone(), name);
            }
        }
        self.mods = mods;
        self.names = names;
        self.reanchor_separators(&previous);
    }

    /// The collection's mods that aren't installed, in load order.
    pub fn placeholders(&self, installed: &[Mod]) -> Vec<Placeholder> {
        let mut after = None;
        let mut found = Vec::new();
        for id in &self.mods {
            if let Some(m) = installed.iter().find(|m| &m.id == id) {
                after = Some(if m.descriptor.name.trim().is_empty() {
                    id.clone()
                } else {
                    m.descriptor.name.trim().to_owned()
                });
                continue;
            }
            let steam_id = steam_id_of(id);
            let name = self
                .names
                .get(id)
                .cloned()
                .unwrap_or_else(|| steam_id.map_or_else(|| id.clone(), |sid| format!("Workshop mod {sid}")));
            found.push(Placeholder {
                id: id.clone(),
                name,
                after: after.clone(),
                steam_id,
            });
        }
        found
    }

    /// The installed mods, in order, as the load order to apply.
    pub fn installed(&self, installed: &[Mod]) -> Vec<String> {
        let known: HashSet<&str> = installed.iter().map(|m| m.id.as_str()).collect();
        self.mods.iter().filter(|id| known.contains(id.as_str())).cloned().collect()
    }
}

/// A mod present only on one side of a [`CollectionDiff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffMod {
    pub id: String,
    pub name: String,
    pub steam_id: Option<u64>,
    pub index: usize,
}

/// A mod present in both collections at different load positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedMod {
    pub id: String,
    pub name: String,
    pub left_index: usize,
    pub right_index: usize,
    pub delta: isize,
}

/// Side-by-side comparison of two collections (ignoring merged patch mods).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionDiff {
    pub only_left: Vec<DiffMod>,
    pub only_right: Vec<DiffMod>,
    pub moved: Vec<MovedMod>,
    pub same_position: usize,
}

fn mod_label(id: &str, left: &Collection, right: &Collection, installed: &[Mod]) -> String {
    installed
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.descriptor.name.trim())
        .filter(|n| !n.is_empty())
        .or_else(|| left.names.get(id).map(String::as_str))
        .or_else(|| right.names.get(id).map(String::as_str))
        .unwrap_or(id)
        .to_owned()
}

/// Compares `left` and `right` load orders, ignoring DrukhalManager patch mods.
pub fn diff(left: &Collection, right: &Collection, installed: &[Mod]) -> CollectionDiff {
    let left_mods: Vec<&str> = left.mods.iter().map(String::as_str).filter(|id| !patch::is_patch(id)).collect();
    let right_mods: Vec<&str> = right.mods.iter().map(String::as_str).filter(|id| !patch::is_patch(id)).collect();
    let left_pos: std::collections::HashMap<&str, usize> = left_mods.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let right_pos: std::collections::HashMap<&str, usize> = right_mods.iter().enumerate().map(|(i, &id)| (id, i)).collect();

    let mut only_left = Vec::new();
    for (idx, &id) in left_mods.iter().enumerate() {
        if !right_pos.contains_key(id) {
            only_left.push(DiffMod {
                id: id.to_owned(),
                name: mod_label(id, left, right, installed),
                steam_id: steam_id_of(id),
                index: idx,
            });
        }
    }

    let mut only_right = Vec::new();
    let mut moved = Vec::new();
    let mut same_position = 0usize;
    for (r_idx, &id) in right_mods.iter().enumerate() {
        match left_pos.get(id).copied() {
            None => only_right.push(DiffMod {
                id: id.to_owned(),
                name: mod_label(id, left, right, installed),
                steam_id: steam_id_of(id),
                index: r_idx,
            }),
            Some(l_idx) if l_idx == r_idx => same_position += 1,
            Some(l_idx) => moved.push(MovedMod {
                id: id.to_owned(),
                name: mod_label(id, left, right, installed),
                left_index: l_idx,
                right_index: r_idx,
                delta: r_idx as isize - l_idx as isize,
            }),
        }
    }

    CollectionDiff {
        only_left,
        only_right,
        moved,
        same_position,
    }
}

/// Inserts `mod_id` from `source` into `target` near its nearest shared neighbor
/// in `source`. No-op if `mod_id` is already present or is a patch mod.
pub fn stage_missing(target: &mut Vec<String>, source: &[String], mod_id: &str) {
    if patch::is_patch(mod_id) || target.iter().any(|id| id == mod_id) {
        return;
    }
    let Some(src_pos) = source.iter().position(|id| id == mod_id) else {
        target.push(mod_id.to_owned());
        return;
    };
    if let Some(insert_at) = source[..src_pos]
        .iter()
        .rev()
        .find_map(|prev| target.iter().position(|t| t == prev).map(|p| p + 1))
    {
        target.insert(insert_at.min(target.len()), mod_id.to_owned());
    } else if let Some(insert_at) = source[src_pos + 1..].iter().find_map(|next| target.iter().position(|t| t == next)) {
        target.insert(insert_at, mod_id.to_owned());
    } else {
        target.push(mod_id.to_owned());
    }
}

/// Moves an existing `mod_id` in `target` to match its relative position among
/// shared mods in `source`.
pub fn align_mod(target: &mut Vec<String>, source: &[String], mod_id: &str) {
    if patch::is_patch(mod_id) {
        return;
    }
    let Some(cur) = target.iter().position(|id| id == mod_id) else { return };
    target.remove(cur);
    stage_missing(target, source, mod_id);
}

/// The Workshop id in a descriptor id like `mod/ugc_123.mod`, as Steam and
/// the launcher name them.
pub fn steam_id_of(id: &str) -> Option<u64> {
    id.strip_prefix("mod/ugc_")?.strip_suffix(".mod")?.parse().ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collections {
    pub active: String,
    pub list: Vec<Collection>,
}

pub fn path() -> PathBuf {
    crate::platform::data_dir().join("collections.json")
}

impl Collections {
    /// A fresh set with one collection holding the current load order.
    pub fn starting_with(mods: Vec<String>) -> Self {
        Self {
            active: DEFAULT.into(),
            list: vec![Collection::new(DEFAULT, mods)],
        }
    }

    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        match std::fs::read_to_string(path) {
            Ok(src) => {
                let mut c: Self = serde_json::from_str(&src).map_err(io::Error::other)?;
                if c.list.is_empty() {
                    c.list.push(Collection::new(DEFAULT, Vec::new()));
                }
                if c.get(&c.active.clone()).is_none() {
                    c.active = c.list[0].name.clone();
                }
                Ok(Some(c))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(io::Error::other)?)?;
        crate::platform::rename(&tmp, path)
    }

    pub fn get(&self, name: &str) -> Option<&Collection> {
        self.list.iter().find(|c| c.name == name)
    }

    pub fn active(&self) -> &Collection {
        self.get(&self.active).unwrap_or(&self.list[0])
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Collection> {
        self.list.iter_mut().find(|c| c.name == name)
    }

    pub fn set_mods(&mut self, name: &str, mods: Vec<String>) {
        if let Some(c) = self.get_mut(name) {
            c.mods = mods;
        }
    }

    /// `base`, or `base 2`, `base 3`… if taken.
    pub fn unique_name(&self, base: &str) -> String {
        let base = base.trim();
        let base = if base.is_empty() { "Collection" } else { base };
        if self.get(base).is_none() {
            return base.to_owned();
        }
        (2..).map(|n| format!("{base} {n}")).find(|n| self.get(n).is_none()).unwrap()
    }

    /// Adds a collection under a unique name and returns that name.
    pub fn add(&mut self, name: &str, mods: Vec<String>) -> String {
        self.add_collection(Collection::new(name, mods))
    }

    /// Adds `c` under a unique name based on its own, and returns that name.
    pub fn add_collection(&mut self, mut c: Collection) -> String {
        c.name = self.unique_name(&c.name);
        let name = c.name.clone();
        self.list.push(c);
        name
    }

    /// Renames `from`; returns the name actually used.
    pub fn rename(&mut self, from: &str, to: &str) -> Option<String> {
        let to = if to.trim() == from { from.to_owned() } else { self.unique_name(to) };
        let c = self.list.iter_mut().find(|c| c.name == from)?;
        c.name = to.clone();
        if self.active == from {
            self.active = to.clone();
        }
        Some(to)
    }

    /// A patch already in `collection`'s load order that is still on disk and
    /// isn't another collection's. Its folder can hold merges made before
    /// the collection got a folder of its own, or before it was renamed.
    fn adoptable_patch(&self, collection: &str, on_disk: &impl Fn(&Target) -> bool) -> Option<Target> {
        let c = self.get(collection)?;
        c.mods
            .iter()
            .rev()
            .filter_map(|id| patch::folder_of(id))
            .map(|folder| Target::new(folder, collection).in_dir(c.patch_dir.clone()))
            .find(|target| {
                on_disk(target)
                    && !self
                        .list
                        .iter()
                        .any(|other| other.name != collection && other.patch.as_deref() == Some(&target.folder))
            })
    }

    /// The active collection's merged patch. A collection without one adopts
    /// a patch mod already in its load order, if it has one; otherwise it is
    /// given a folder: the patch older versions shared between collections if
    /// `legacy_exists` and no collection has it yet, or else a new folder that
    /// no collection uses and `on_disk` says is free. A recorded folder that
    /// is gone is recovered the same way, so renaming a collection or
    /// importing its load order doesn't hide its old merges.
    /// Returns whether a folder was given, so the collections need saving.
    pub fn patch_target(&mut self, legacy_exists: bool, on_disk: impl Fn(&Target) -> bool) -> (Target, bool) {
        let active = self.active.clone();
        if let Some(folder) = self.get(&active).and_then(|c| c.patch.clone()) {
            let target = Target::new(&folder, &active).in_dir(self.get(&active).and_then(|c| c.patch_dir.clone()));
            if on_disk(&target) {
                return (target, false);
            }
            if let Some(adopted) = self.adoptable_patch(&active, &on_disk) {
                self.get_mut(&active).unwrap().patch = Some(adopted.folder.clone());
                return (adopted, true);
            }
            return (target, false);
        }
        if let Some(adopted) = self.adoptable_patch(&active, &on_disk) {
            self.get_mut(&active).unwrap().patch = Some(adopted.folder.clone());
            return (adopted, true);
        }
        let folder = if legacy_exists && !self.list.iter().any(|c| c.patch.as_deref() == Some(patch::LEGACY_FOLDER)) {
            // Its merges were made for this load order; others drop it.
            let legacy = Target::new(patch::LEGACY_FOLDER, "").id();
            for c in self.list.iter_mut().filter(|c| c.name != active) {
                c.mods.retain(|id| *id != legacy);
            }
            patch::LEGACY_FOLDER.to_owned()
        } else {
            patch::folder_for(&active, |f| {
                on_disk(&Target::new(f, &active)) || self.list.iter().any(|c| c.patch.as_deref() == Some(f))
            })
        };
        if let Some(c) = self.get_mut(&active) {
            c.patch = Some(folder.clone());
        }
        (Target::new(&folder, &active), true)
    }

    /// Removes `name` unless it's the last collection.
    pub fn remove(&mut self, name: &str) -> bool {
        if self.list.len() <= 1 {
            return false;
        }
        self.list.retain(|c| c.name != name);
        if self.active == name {
            self.active = self.list[0].name.clone();
        }
        true
    }
}

/// The launcher playset a collection syncs to. The default collection keeps
/// the playset name DrukhalManager used before collections existed.
pub fn playset_name(collection: &str) -> String {
    if collection == DEFAULT {
        "DrukhalManager".to_owned()
    } else {
        format!("DrukhalManager – {collection}")
    }
}

/// A collection as shared in a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shared {
    pub format: u32,
    pub name: String,
    pub mods: Vec<SharedMod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedMod {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id: Option<u64>,
    /// The descriptor id on the machine it was exported from.
    pub id: String,
    /// The sharer's note on the mod, when they chose to include notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The mods with `ids`, in order, to share; mods that aren't installed are
/// named from `names`.
pub fn export(name: &str, ids: &[String], mods: &[Mod], names: &BTreeMap<String, String>) -> Shared {
    let shared = ids
        .iter()
        .map(|id| {
            let m = mods.iter().find(|m| m.id == *id);
            let name = m
                .map(|m| m.descriptor.name.clone())
                .or_else(|| names.get(id).cloned())
                .unwrap_or_else(|| id.clone());
            SharedMod {
                name,
                steam_id: m.and_then(|m| m.descriptor.remote_file_id).or_else(|| steam_id_of(id)),
                id: id.clone(),
                note: None,
            }
        })
        .collect();
    Shared {
        format: 1,
        name: name.to_owned(),
        mods: shared,
    }
}

/// A shared collection as a collection: mods matched to installed ones (by
/// Steam id first, as descriptor ids differ between machines, then
/// descriptor id, then name) by their ids here, and
/// the rest kept as placeholders under the id Steam would give them.
/// Returns it and the names of the mods that aren't installed; mods with
/// neither a Steam id nor a descriptor id can't be kept.
pub fn import(shared: &Shared, mods: &[Mod]) -> (Collection, Vec<String>) {
    let mut c = Collection::new(&shared.name, Vec::new());
    let mut missing = Vec::new();
    for s in &shared.mods {
        if find(s, mods).is_none() {
            missing.push(s.name.clone());
        }
        let Some(id) = local_id(s, mods) else { continue };
        if !c.mods.contains(&id) {
            c.names.insert(id.clone(), s.name.clone());
            c.mods.push(id);
        }
    }
    (c, missing)
}

/// The id a shared mod has here: the installed mod's, or for one that isn't
/// installed, the id Steam would give it. `None` for a mod with neither a
/// Steam id nor a descriptor id.
fn local_id(s: &SharedMod, mods: &[Mod]) -> Option<String> {
    match (find(s, mods), s.steam_id, s.id.is_empty()) {
        (Some(m), _, _) => Some(m.id.clone()),
        (None, Some(sid), _) => Some(format!("mod/ugc_{sid}.mod")),
        (None, None, false) => Some(s.id.clone()),
        (None, None, true) => None,
    }
}

/// Puts the user's `notes` on the shared mods, by their ids here.
pub fn attach_notes(shared: &mut Shared, notes: &BTreeMap<String, String>) {
    for m in &mut shared.mods {
        m.note = notes.get(&m.id).cloned();
    }
}

/// The notes a shared collection came with, by the ids their mods have here
/// (as `import` gives them), leaving out mods that already have a note in
/// `mine`: the user's own note wins.
pub fn imported_notes(shared: &Shared, mods: &[Mod], mine: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut notes: Vec<(String, String)> = Vec::new();
    for s in &shared.mods {
        let Some(note) = s.note.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
            continue;
        };
        let Some(id) = local_id(s, mods) else { continue };
        if !mine.contains_key(&id) && !notes.iter().any(|(i, _)| *i == id) {
            notes.push((id, note.to_owned()));
        }
    }
    notes
}

/// The installed mod a shared one stands for, as `resolve` matches them.
pub fn find<'a>(s: &SharedMod, mods: &'a [Mod]) -> Option<&'a Mod> {
    s.steam_id
        .and_then(|sid| mods.iter().find(|m| m.descriptor.remote_file_id == Some(sid)))
        .or_else(|| mods.iter().find(|m| m.id == s.id))
        .or_else(|| mods.iter().find(|m| m.descriptor.name.eq_ignore_ascii_case(&s.name)))
}

/// The first line of a copied load order, before its name.
const TEXT_HEADER: &str = "Stellaris load order";

/// A shared collection as text to paste in a chat or forum post: one
/// numbered line per mod, with its Workshop page or, for a local mod, its
/// descriptor id. `from_text` reads it back.
pub fn to_text(shared: &Shared) -> String {
    let mut text = format!("{TEXT_HEADER} “{}” ({} mods)\n", shared.name, shared.mods.len());
    for (i, m) in shared.mods.iter().enumerate() {
        let name = m.name.trim();
        match m.steam_id {
            Some(id) => text.push_str(&format!("{}. {name} — {}\n", i + 1, crate::paradox::workshop::page_url(id))),
            None => text.push_str(&format!("{}. {name} ({})\n", i + 1, m.id)),
        }
    }
    text
}

/// Reads a load order from pasted text: a collection file's JSON, a
/// launcher playset's, or the list `to_text` writes. Lines that aren't
/// numbered are skipped, so a list quoted with chat around it still reads.
pub fn from_text(text: &str) -> Option<Shared> {
    if let Ok(shared) = serde_json::from_str::<Shared>(text.trim()) {
        return Some(shared);
    }
    if let Some(shared) = from_launcher_json(text) {
        return Some(shared);
    }
    if let Some(shared) = from_irony_json(text) {
        return Some(shared);
    }
    let mut name = "Pasted".to_owned();
    let mut mods = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix(TEXT_HEADER) {
            if let Some(n) = rest.split('“').nth(1).and_then(|r| r.split('”').next()) {
                name = n.to_owned();
            }
            continue;
        }
        let Some((number, rest)) = line.split_once(". ") else { continue };
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let rest = rest.trim();
        let mod_ = if let Some((title, url)) = rest.rsplit_once(" — ")
            && let Some(id) = url
                .split("id=")
                .nth(1)
                .and_then(|id| id.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
        {
            SharedMod {
                name: title.trim().to_owned(),
                steam_id: Some(id),
                id: String::new(),
                note: None,
            }
        } else if let Some(open) = rest.rfind(" (mod/")
            && rest.ends_with(".mod)")
        {
            SharedMod {
                name: rest[..open].trim().to_owned(),
                steam_id: None,
                id: rest[open + 2..rest.len() - 1].to_owned(),
                note: None,
            }
        } else {
            SharedMod {
                name: rest.to_owned(),
                steam_id: None,
                id: String::new(),
                note: None,
            }
        };
        mods.push(mod_);
    }
    (!mods.is_empty()).then_some(Shared { format: 1, name, mods })
}

/// A Paradox Launcher playset file, as the launcher's Export Playset writes
/// it (and Irony reads and writes): Workshop mods by Steam id, with their
/// position in the load order.
#[derive(Debug, Serialize, Deserialize)]
struct LauncherPlayset {
    #[serde(default = "stellaris")]
    game: String,
    #[serde(default)]
    name: String,
    mods: Vec<LauncherMod>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LauncherMod {
    #[serde(default)]
    display_name: String,
    #[serde(default = "yes")]
    enabled: bool,
    /// A number since the launcher's 2021.10 release; before it, a string
    /// such as `"4097"`, also read here.
    #[serde(default)]
    position: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "id_string")]
    steam_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "id_string")]
    pdx_id: Option<String>,
}

fn stellaris() -> String {
    "stellaris".into()
}

fn yes() -> bool {
    true
}

/// An id written as a string or a number.
fn id_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) if !s.is_empty() => Some(s),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

/// Reads a Paradox Launcher playset file, keeping its enabled mods in
/// their positions.
pub fn from_launcher_json(text: &str) -> Option<Shared> {
    let playset: LauncherPlayset = serde_json::from_str(text.trim()).ok()?;
    if !playset.game.eq_ignore_ascii_case("stellaris") {
        return None;
    }
    let mut mods: Vec<(u64, LauncherMod)> = playset
        .mods
        .into_iter()
        .filter(|m| m.enabled)
        .enumerate()
        .map(|(i, m)| {
            let position = match &m.position {
                serde_json::Value::Number(n) => n.as_u64(),
                serde_json::Value::String(s) => s.trim().parse().ok(),
                _ => None,
            };
            (position.unwrap_or(i as u64), m)
        })
        .collect();
    // Stable, so mods without a position keep the file's order.
    mods.sort_by_key(|(position, _)| *position);
    let mods: Vec<SharedMod> = mods
        .into_iter()
        .filter_map(|(_, m)| {
            let steam_id = m.steam_id.as_deref().and_then(|s| s.trim().parse().ok());
            (steam_id.is_some() || !m.display_name.is_empty()).then(|| SharedMod {
                name: m.display_name,
                steam_id,
                id: String::new(),
                note: None,
            })
        })
        .collect();
    let name = if playset.name.trim().is_empty() {
        "Launcher Playset".to_owned()
    } else {
        playset.name.trim().to_owned()
    };
    Some(Shared { format: 1, name, mods })
}

/// A shared collection as an agnostic playset file for Irony Mod Manager
/// and the Paradox Launcher. Only Workshop mods are included (identified by
/// Steam id); local mods are left out and their names are returned.
pub fn to_launcher_json(shared: &Shared) -> (String, Vec<String>) {
    let (workshop, local): (Vec<&SharedMod>, Vec<&SharedMod>) = shared.mods.iter().partition(|m| m.steam_id.is_some());
    let mods = workshop
        .into_iter()
        .enumerate()
        .map(|(position, m)| LauncherMod {
            display_name: m.name.trim().to_owned(),
            enabled: true,
            position: position.into(),
            steam_id: m.steam_id.map(|id| id.to_string()),
            pdx_id: None,
        })
        .collect();
    let playset = LauncherPlayset {
        game: stellaris(),
        name: shared.name.clone(),
        mods,
    };
    (
        serde_json::to_string_pretty(&playset).expect("plain data"),
        local.into_iter().map(|m| m.name.clone()).collect(),
    )
}

/// An alias for [`to_launcher_json`], providing an explicit export format
/// for Irony Mod Manager's Paradox Launcher JSON import.
pub fn to_irony_json(shared: &Shared) -> (String, Vec<String>) {
    to_launcher_json(shared)
}

/// Irony Mod Manager's native collection metadata (`exported.json` inside an
/// exported collection `.zip`), matching `IronyModManager.Models.ModCollection`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct IronyCollection {
    #[serde(default, deserialize_with = "null_as_default")]
    game: String,
    #[serde(default)]
    is_selected: bool,
    #[serde(default)]
    merged_folder_name: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    mod_ids: Vec<IronyModId>,
    #[serde(default, deserialize_with = "null_as_default")]
    mod_names: Vec<String>,
    #[serde(default)]
    mod_paths: Option<Vec<String>>,
    #[serde(default, deserialize_with = "null_as_default")]
    mods: Vec<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    name: String,
    #[serde(default)]
    patch_mod_enabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct IronyModId {
    #[serde(default)]
    paradox_id: Option<u64>,
    #[serde(default)]
    steam_id: Option<u64>,
}

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Serializes `shared` as Irony Mod Manager's `exported.json` metadata.
/// Unlike Paradox Launcher JSON, this preserves local mods as well as
/// Workshop mods.
pub fn to_irony_collection_json(shared: &Shared, patch_mod_enabled: bool) -> String {
    let mut mods = Vec::with_capacity(shared.mods.len());
    let mut mod_names = Vec::with_capacity(shared.mods.len());
    let mut mod_ids = Vec::with_capacity(shared.mods.len());
    for m in &shared.mods {
        let id = if !m.id.is_empty() {
            m.id.clone()
        } else if let Some(sid) = m.steam_id {
            format!("mod/ugc_{sid}.mod")
        } else {
            continue;
        };
        mods.push(id);
        mod_names.push(m.name.trim().to_owned());
        mod_ids.push(IronyModId {
            paradox_id: None,
            steam_id: m.steam_id,
        });
    }
    let collection = IronyCollection {
        game: "Stellaris".into(),
        is_selected: false,
        merged_folder_name: None,
        mod_ids,
        mod_names,
        mod_paths: None,
        mods,
        name: shared.name.clone(),
        patch_mod_enabled,
    };
    serde_json::to_string(&collection).expect("plain data")
}

/// Reads Irony Mod Manager's `exported.json` collection metadata into a
/// [`Shared`] collection.
pub fn from_irony_json(text: &str) -> Option<Shared> {
    let trimmed = text.trim();
    // Avoid matching Drukhal's own `Shared` format or empty JSON objects.
    let raw: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let obj = raw.as_object()?;
    if obj.contains_key("format") || (!obj.contains_key("Mods") && !obj.contains_key("ModIds")) {
        return None;
    }
    let collection: IronyCollection = serde_json::from_value(raw).ok()?;
    if !collection.game.trim().is_empty() && !collection.game.trim().eq_ignore_ascii_case("stellaris") {
        return None;
    }
    let mods_len = collection.mods.len();
    let mods: Vec<SharedMod> = if mods_len > 0 {
        collection
            .mods
            .into_iter()
            .enumerate()
            .filter(|(_, id)| !id.trim().is_empty())
            .map(|(i, id)| {
                let id = id.replace('\\', "/");
                let steam_id = steam_id_of(&id).or_else(|| {
                    (collection.mod_ids.len() == mods_len)
                        .then(|| collection.mod_ids.get(i).and_then(|x| x.steam_id))
                        .flatten()
                });
                let name = collection
                    .mod_names
                    .get(i)
                    .map(|n| n.trim().to_owned())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| id.clone());
                SharedMod {
                    name,
                    steam_id,
                    id,
                    note: None,
                }
            })
            .collect()
    } else {
        collection
            .mod_ids
            .into_iter()
            .enumerate()
            .filter_map(|(i, mid)| {
                let sid = mid.steam_id?;
                let name = collection
                    .mod_names
                    .get(i)
                    .map(|n| n.trim().to_owned())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| format!("Workshop mod {sid}"));
                Some(SharedMod {
                    name,
                    steam_id: Some(sid),
                    id: format!("mod/ugc_{sid}.mod"),
                    note: None,
                })
            })
            .collect()
    };
    if mods.is_empty() && collection.name.trim().is_empty() {
        return None;
    }
    let name = if collection.name.trim().is_empty() {
        "Irony Collection".to_owned()
    } else {
        collection.name.trim().to_owned()
    };
    Some(Shared { format: 1, name, mods })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_and_writes_launcher_playsets() {
        let new = r#"{"game":"stellaris","name":"Main","mods":[
            {"displayName":"B","enabled":true,"position":1,"steamId":"222"},
            {"displayName":"Off","enabled":false,"position":0,"steamId":"333"},
            {"displayName":"A","enabled":true,"position":0,"steamId":"111"}]}"#;
        let shared = from_launcher_json(new).unwrap();
        assert_eq!(shared.name, "Main");
        assert_eq!(
            shared.mods.iter().map(|m| (m.name.as_str(), m.steam_id)).collect::<Vec<_>>(),
            [("A", Some(111)), ("B", Some(222))]
        );

        let old = r#"{"game":"stellaris","name":"Old","mods":[{"displayName":"X","enabled":true,"position":"4098","steamId":444},{"displayName":"Y","position":"4097","steamId":"555"}]}"#;
        let shared = from_launcher_json(old).unwrap();
        assert_eq!(shared.mods.iter().map(|m| m.steam_id).collect::<Vec<_>>(), [Some(555), Some(444)]);
        assert!(from_launcher_json(r#"{"game":"hoi4","mods":[]}"#).is_none());
        assert!(from_launcher_json(r#"{"format":1,"name":"x","mods":[]}"#).is_none_or(|s| s.mods.is_empty()));

        let mut shared = from_launcher_json(new).unwrap();
        shared.mods.insert(
            1,
            SharedMod {
                name: "Local".into(),
                steam_id: None,
                id: "mod/local.mod".into(),
                note: None,
            },
        );
        let (json, skipped) = to_launcher_json(&shared);
        assert_eq!(skipped, ["Local"]);
        assert_eq!(to_irony_json(&shared), (json.clone(), skipped.clone()));
        let back = from_launcher_json(&json).unwrap();
        assert_eq!(back.mods.iter().map(|m| m.steam_id).collect::<Vec<_>>(), [Some(111), Some(222)]);
        assert!(json.contains("\"steamId\": \"111\"") && json.contains("\"position\": 1"));
    }

    #[test]
    fn copies_as_text_and_back() {
        let shared = Shared {
            format: 1,
            name: "Main".into(),
            mods: vec![
                SharedMod {
                    name: "UI Overhaul Dynamic".into(),
                    steam_id: Some(1623423360),
                    id: "mod/ugc_1623423360.mod".into(),
                    note: None,
                },
                SharedMod {
                    name: "My Patch (v2)".into(),
                    steam_id: None,
                    id: "mod/my_patch.mod".into(),
                    note: None,
                },
            ],
        };
        let text = to_text(&shared);
        assert_eq!(
            text,
            "Stellaris load order “Main” (2 mods)\n1. UI Overhaul Dynamic — https://steamcommunity.com/sharedfiles/filedetails/?id=1623423360\n2. My Patch (v2) (mod/my_patch.mod)\n"
        );
        let back = from_text(&format!("here's mine:\n{text}\nhave fun")).unwrap();
        assert_eq!(back.name, "Main");
        assert_eq!(back.mods[0].steam_id, Some(1623423360));
        assert_eq!((back.mods[1].name.as_str(), back.mods[1].id.as_str()), ("My Patch (v2)", "mod/my_patch.mod"));
        assert_eq!(from_text(&serde_json::to_string(&shared).unwrap()), Some(shared), "JSON exports paste too");
        let plain = from_text("1. Gigastructural Engineering\n2. ACOT").unwrap();
        assert_eq!(
            (plain.name.as_str(), plain.mods[1].name.as_str()),
            ("Pasted", "ACOT"),
            "names alone match by name"
        );
        assert_eq!(from_text("hello"), None);
    }

    use super::*;

    #[test]
    fn gives_each_collection_its_own_patch() {
        let legacy = "mod/drukhal_merged_patch.mod".to_owned();
        let mut c = Collections::starting_with(vec!["mod/1.mod".into(), legacy.clone()]);
        c.add("Other", vec!["mod/2.mod".into(), legacy.clone()]);
        // The shared patch goes to the active collection; the other drops it.
        let (target, given) = c.patch_target(true, |_| false);
        assert!(given);
        assert_eq!((target.folder.as_str(), target.name.as_str()), (patch::LEGACY_FOLDER, "Default (Patch)"));
        assert_eq!(c.get("Other").unwrap().mods, ["mod/2.mod"]);
        assert_eq!(c.patch_target(true, |_| false), (target.clone(), false), "kept");
        // Another collection gets a new folder, even with the old one there.
        c.active = "Other".into();
        let (other, _) = c.patch_target(true, |t| t.folder == "drukhal_patch_other");
        assert_eq!(other.folder, "drukhal_patch_other_2", "a deleted collection's leftover folder isn't reused");
        assert_eq!(c.get("Default").unwrap().patch.as_deref(), Some(patch::LEGACY_FOLDER));
    }

    #[test]
    fn adopts_a_patch_mod_already_in_the_load_order() {
        // Importing the game's load order brings the patch mod into a
        // collection that has no patch folder recorded yet. Its merges must
        // stay reachable instead of getting a fresh, empty folder.
        let mut c = Collections::starting_with(vec!["mod/1.mod".into(), "mod/drukhal_patch_test.mod".into()]);
        let (target, given) = c.patch_target(false, |t| t.folder == "drukhal_patch_test");
        assert!(given, "the adopted folder must be saved");
        assert_eq!(target.folder, "drukhal_patch_test");
        assert_eq!(c.active().patch.as_deref(), Some("drukhal_patch_test"));
    }

    #[test]
    fn recovers_when_the_recorded_patch_folder_was_renamed() {
        // The load order still names the old patch; the recorded folder is
        // gone (e.g. the collection was renamed after the patch was made).
        let mut c = Collections::starting_with(vec!["mod/1.mod".into(), "mod/drukhal_patch_test.mod".into()]);
        c.get_mut("Default").unwrap().patch = Some("drukhal_patch_new_name".into());
        let (target, given) = c.patch_target(false, |t| t.folder == "drukhal_patch_test");
        assert!(given);
        assert_eq!(target.folder, "drukhal_patch_test");
        assert_eq!(c.active().patch.as_deref(), Some("drukhal_patch_test"));
    }

    use crate::mods::{Descriptor, Source};

    fn m(id: &str, name: &str, steam: Option<u64>) -> Mod {
        Mod {
            id: id.into(),
            descriptor: Descriptor {
                name: name.into(),
                remote_file_id: steam,
                ..Default::default()
            },
            content: None,
            source: Source::Workshop,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        }
    }

    #[test]
    fn manages_collections() {
        let mut c = Collections::starting_with(vec!["mod/a.mod".into()]);
        assert_eq!(c.add("Ironman", vec![]), "Ironman");
        assert_eq!(c.add("Ironman", vec![]), "Ironman 2");
        assert_eq!(c.rename("Ironman 2", "Portraits").as_deref(), Some("Portraits"));
        assert_eq!(c.rename("Portraits", "Default").as_deref(), Some("Default 2"), "names stay unique");
        c.active = "Default 2".into();
        assert!(c.remove("Default 2"));
        assert_eq!(c.active, "Default");
        assert!(c.remove("Ironman") && !c.remove("Default"), "the last collection stays");
        assert_eq!(playset_name("Default"), "DrukhalManager");
        assert_eq!(playset_name("Ironman"), "DrukhalManager – Ironman");

        let path = std::env::temp_dir().join(format!("drukhal-collections-{}/c.json", std::process::id()));
        assert_eq!(Collections::load(&path).unwrap(), None);
        c.save(&path).unwrap();
        assert_eq!(Collections::load(&path).unwrap().unwrap(), c);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn shares_between_machines() {
        let here = [m("mod/ugc_1.mod", "One", Some(1)), m("mod/local.mod", "Local Thing", None)];
        let shared = export(
            "Mine",
            &["mod/ugc_1.mod".into(), "mod/local.mod".into(), "mod/gone.mod".into()],
            &here,
            &BTreeMap::new(),
        );
        let json = serde_json::to_string(&shared).unwrap();
        // A friend has the workshop mod under another descriptor name, the
        // local mod under another id, and lacks the third.
        let there = [
            m("mod/ugc_1_renamed.mod", "One (old name)", Some(1)),
            m("mod/my_local.mod", "local thing", None),
        ];
        let (c, missing) = import(&serde_json::from_str(&json).unwrap(), &there);
        assert_eq!(c.mods, ["mod/ugc_1_renamed.mod", "mod/my_local.mod", "mod/gone.mod"], "kept as a placeholder");
        assert_eq!(missing, ["mod/gone.mod"]);
    }

    #[test]
    fn shares_notes_when_asked() {
        let here = [m("mod/ugc_1.mod", "One", Some(1)), m("mod/local.mod", "Local Thing", None)];
        let mut shared = export(
            "Mine",
            &["mod/ugc_1.mod".into(), "mod/local.mod".into(), "mod/ugc_7.mod".into()],
            &here,
            &BTreeMap::new(),
        );
        let json = serde_json::to_string(&shared).unwrap();
        assert!(!json.contains("note"), "left out unless attached");
        let notes: BTreeMap<String, String> = [
            ("mod/ugc_1.mod", "Keep below Giga"),
            ("mod/ugc_7.mod", "Breaks after 4.0"),
            ("mod/other.mod", "Not shared"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
        attach_notes(&mut shared, &notes);
        assert_eq!(
            shared.mods.iter().map(|m| m.note.as_deref()).collect::<Vec<_>>(),
            [Some("Keep below Giga"), None, Some("Breaks after 4.0")]
        );
        let shared: Shared = serde_json::from_str(&serde_json::to_string(&shared).unwrap()).unwrap();

        // A friend has One under another descriptor, and their own note on it.
        let there = [m("mod/ugc_1_renamed.mod", "One", Some(1))];
        assert_eq!(
            imported_notes(&shared, &there, &BTreeMap::new()),
            [
                ("mod/ugc_1_renamed.mod".to_owned(), "Keep below Giga".to_owned()),
                ("mod/ugc_7.mod".to_owned(), "Breaks after 4.0".to_owned())
            ],
            "by the ids here, placeholders included"
        );
        let theirs = [("mod/ugc_1_renamed.mod".to_owned(), "Mine".to_owned())].into();
        assert_eq!(
            imported_notes(&shared, &there, &theirs),
            [("mod/ugc_7.mod".to_owned(), "Breaks after 4.0".to_owned())],
            "their own note wins"
        );
    }

    #[test]
    fn keeps_missing_mods_in_place() {
        let mut c = Collection::new("Main", ["mod/a.mod", "mod/ugc_9.mod", "mod/b.mod", "mod/c.mod"].map(String::from).to_vec());
        c.names.insert("mod/ugc_9.mod".into(), "Nine".into());
        let installed = [m("mod/a.mod", "A", None), m("mod/b.mod", "B", None), m("mod/c.mod", "C", None)];
        assert_eq!(c.installed(&installed), ["mod/a.mod", "mod/b.mod", "mod/c.mod"]);
        assert_eq!(
            c.placeholders(&installed),
            [Placeholder {
                id: "mod/ugc_9.mod".into(),
                name: "Nine".into(),
                after: Some("A".into()),
                steam_id: Some(9)
            }]
        );
        // A moves below B and C is disabled: Nine stays right after A.
        c.update(["mod/b.mod", "mod/a.mod"].map(String::from).to_vec(), &installed);
        assert_eq!(c.mods, ["mod/b.mod", "mod/a.mod", "mod/ugc_9.mod"]);
        assert_eq!(c.names.get("mod/a.mod").map(String::as_str), Some("A"));
        assert_eq!(c.names.get("mod/ugc_9.mod").map(String::as_str), Some("Nine"), "kept for the missing mod");
        assert!(!c.names.contains_key("mod/c.mod"), "dropped with the mod");
        assert_eq!(c.placeholders(&installed)[0].after.as_deref(), Some("A"));
        // Removed from the front: it stays first.
        let mut c = Collection::new("Main", ["mod/ugc_9.mod", "mod/a.mod"].map(String::from).to_vec());
        c.update(vec!["mod/a.mod".into()], &installed);
        assert_eq!(c.mods, ["mod/ugc_9.mod", "mod/a.mod"]);
        assert_eq!(c.placeholders(&installed)[0].name, "Workshop mod 9");
    }

    #[test]
    fn reads_and_writes_irony_collections() {
        let shared = Shared {
            format: 1,
            name: "Main".into(),
            mods: vec![
                SharedMod {
                    name: "Workshop Mod".into(),
                    steam_id: Some(111),
                    id: "mod/ugc_111.mod".into(),
                    note: None,
                },
                SharedMod {
                    name: "Local Mod".into(),
                    steam_id: None,
                    id: "mod/local.mod".into(),
                    note: None,
                },
            ],
        };
        let json = to_irony_collection_json(&shared, false);
        assert!(json.contains("\"Game\":\"Stellaris\""));
        assert!(json.contains("\"SteamId\":111"));
        assert!(json.contains("\"PatchModEnabled\":false"));

        let back = from_irony_json(&json).unwrap();
        assert_eq!(back, shared);
        assert_eq!(from_text(&json), Some(shared));

        // Null fields and Windows separators from Irony on Windows.
        let from_windows = r#"{"Game":"Stellaris","IsSelected":true,"MergedFolderName":null,"ModIds":[{"ParadoxId":null,"SteamId":222}],"ModNames":["A"],"ModPaths":null,"Mods":["mod\\ugc_222.mod"],"Name":"Win","PatchModEnabled":true}"#;
        let parsed = from_irony_json(from_windows).unwrap();
        assert_eq!(parsed.name, "Win");
        assert_eq!(parsed.mods[0].id, "mod/ugc_222.mod");
        assert_eq!(parsed.mods[0].steam_id, Some(222));

        // Fallback when only ModIds is populated.
        let ids_only = r#"{"Game":"stellaris","Name":"Ids","ModIds":[{"SteamId":333}],"ModNames":["Three"]}"#;
        let parsed = from_irony_json(ids_only).unwrap();
        assert_eq!(parsed.mods[0].id, "mod/ugc_333.mod");
        assert_eq!(parsed.mods[0].name, "Three");

        // Rejects other games and Drukhal's own Shared format.
        assert!(from_irony_json(r#"{"Game":"HeartsOfIronIV","Name":"HOI","Mods":["mod/a.mod"]}"#).is_none());
        assert!(from_irony_json(r#"{"format":1,"name":"Drukhal","mods":[]}"#).is_none());
    }

    #[test]
    fn diffs_collections_and_stages_or_aligns_mods() {
        let left = Collection::new(
            "Left",
            vec!["mod/a.mod".into(), "mod/b.mod".into(), "mod/c.mod".into(), "mod/drukhal_patch_left.mod".into()],
        );
        let right = Collection::new(
            "Right",
            vec!["mod/c.mod".into(), "mod/a.mod".into(), "mod/d.mod".into(), "mod/drukhal_patch_right.mod".into()],
        );
        let d = diff(&left, &right, &[]);
        assert_eq!(d.only_left.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["mod/b.mod"]);
        assert_eq!(d.only_right.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["mod/d.mod"]);
        assert_eq!(d.moved.len(), 2);
        assert_eq!(d.same_position, 0);

        // Staging missing `mod/b.mod` places it after shared neighbor `mod/a.mod`.
        let mut staged = vec!["mod/c.mod".to_owned(), "mod/a.mod".to_owned(), "mod/d.mod".to_owned()];
        let src = vec!["mod/a.mod".to_owned(), "mod/b.mod".to_owned(), "mod/c.mod".to_owned()];
        stage_missing(&mut staged, &src, "mod/b.mod");
        assert_eq!(staged, vec!["mod/c.mod", "mod/a.mod", "mod/b.mod", "mod/d.mod"]);
        // Idempotent when called again.
        stage_missing(&mut staged, &src, "mod/b.mod");
        assert_eq!(staged.len(), 4);

        // Aligning `mod/c.mod` moves it after `mod/b.mod` to match `src`.
        align_mod(&mut staged, &src, "mod/c.mod");
        assert_eq!(staged, vec!["mod/a.mod", "mod/b.mod", "mod/c.mod", "mod/d.mod"]);
    }

    #[test]
    fn separators_deserialize_backwards_compat_crud_reanchor_and_stay_out_of_load_order() {
        let legacy_json = r#"{"name":"Old","mods":["mod/a.mod","mod/b.mod","mod/c.mod"]}"#;
        let mut col: Collection = serde_json::from_str(legacy_json).unwrap();
        assert!(col.separators.is_empty());

        let sep_id = col.add_separator("UI", Some("mod/b.mod".into()), SeparatorColor::Blue);
        col.rename_separator(&sep_id, "Interface");
        assert_eq!(col.separators[0].title, "Interface");
        col.cycle_separator_color(&sep_id);
        assert_eq!(col.separators[0].color, SeparatorColor::Green);
        col.toggle_separator_collapsed(&sep_id);
        assert!(col.separators[0].collapsed);

        // Removing `mod/b.mod` re-anchors separator to `mod/c.mod`.
        let prev = col.mods.clone();
        col.mods.retain(|m| m != "mod/b.mod");
        col.reanchor_separators(&prev);
        assert_eq!(col.separators[0].before_mod.as_deref(), Some("mod/c.mod"));

        // Removing `mod/c.mod` re-anchors separator to `None` (end).
        let prev2 = col.mods.clone();
        col.mods.retain(|m| m != "mod/c.mod");
        col.reanchor_separators(&prev2);
        assert_eq!(col.separators[0].before_mod, None);

        // Separators never enter `Collection::mods` or `installed()`.
        assert!(!col.mods.contains(&sep_id));
        assert!(col.installed(&[]).is_empty());

        col.remove_separator(&sep_id);
        assert!(col.separators.is_empty());
    }
}
