//! Load order checks: missing or late dependencies and mods made for an
//! older game version. Dependency handling (by mod name, dependencies first)
//! follows Irony Mod Manager's `ModService`
//! (MIT, © 2020 Mario, https://github.com/bcssov/IronyModManager).

use std::collections::HashMap;

use super::Mod;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
}

/// Whether a Workshop required item is missing or installed but disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementState {
    Missing,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    pub message: String,
    /// The issue is fixed by sorting by dependencies.
    pub fixed_by_sorting: bool,
    /// The Workshop required item it's about, by id, and whether it's
    /// missing or disabled. This is what the UI acts on, so it doesn't
    /// have to read the (translated) message.
    pub requirement: Option<(u64, RequirementState)>,
}

/// Whether a descriptor's `supported_version` (`v4.5.*`, `4.*`, `v4.5*`,
/// `*`, `v4.4.6`…) covers the game version (`v4.5.3`). Like the launcher,
/// only major and minor versions count.
pub fn version_matches(supported: &str, game: &str) -> bool {
    let parts = |s: &str| s.trim().trim_start_matches(['v', 'V']).split('.').map(str::to_owned).collect::<Vec<_>>();
    let (supported, game) = (parts(supported), parts(game));
    for i in 0..2 {
        let Some(want) = supported.get(i) else { return true };
        if want.starts_with('*') || want.is_empty() {
            return true;
        }
        let have = game.get(i).map_or("", String::as_str);
        if let Some(prefix) = want.strip_suffix('*') {
            return have.starts_with(prefix);
        }
        if want != have {
            return false;
        }
    }
    true
}

/// The mods `i` names as dependencies or Workshop required items, among
/// the installed ones.
pub fn dependencies_of(mods: &[Mod], i: usize) -> Vec<usize> {
    let (names, steam_ids) = (by_name(mods), by_steam_id(mods));
    let deps = mods[i].descriptor.dependencies.iter().filter_map(|d| names.get(&d.trim().to_lowercase()));
    let required = mods[i].requires.iter().filter_map(|r| steam_ids.get(&r.steam_id));
    let mut all: Vec<usize> = deps.chain(required).copied().filter(|&d| d != i).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Installed mods by Workshop id.
fn by_steam_id(mods: &[Mod]) -> HashMap<u64, usize> {
    let mut found = HashMap::new();
    for (i, m) in mods.iter().enumerate() {
        if let Some(id) = m.descriptor.remote_file_id {
            prefer_enabled(&mut found, id, i, mods);
        }
    }
    found
}

/// Installed mods by name. A frozen copy keeps the original's name, so when
/// a disabled twin exists, the enabled copy is the one dependencies point
/// at.
fn by_name(mods: &[Mod]) -> HashMap<String, usize> {
    let mut found = HashMap::new();
    for (i, m) in mods.iter().enumerate() {
        prefer_enabled(&mut found, m.descriptor.name.trim().to_lowercase(), i, mods);
    }
    found
}

/// Adds `i` under `key`, keeping the enabled copy when two mods share it.
fn prefer_enabled<K: std::hash::Hash + Eq>(found: &mut HashMap<K, usize>, key: K, i: usize, mods: &[Mod]) {
    match found.entry(key) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(i);
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            if mods[i].load_position.is_some() && mods[*slot.get()].load_position.is_none() {
                slot.insert(i);
            }
        }
    }
}

/// Issues per mod index.
pub fn check(mods: &[Mod], enabled: &[usize], game_version: Option<&str>) -> HashMap<usize, Vec<Issue>> {
    let names = by_name(mods);
    let position: HashMap<usize, usize> = enabled.iter().enumerate().map(|(p, &i)| (i, p)).collect();
    let mut issues: HashMap<usize, Vec<Issue>> = HashMap::new();
    let mut add = |i: usize, severity, message: String, fixed_by_sorting, requirement| {
        issues.entry(i).or_default().push(Issue {
            severity,
            message,
            fixed_by_sorting,
            requirement,
        })
    };

    // Mods found loading before a mod that needs them.
    let mut late = std::collections::HashSet::new();
    for (p, &i) in enabled.iter().enumerate() {
        for dep in &mods[i].descriptor.dependencies {
            match names.get(&dep.trim().to_lowercase()) {
                // Mods also list optional compatibility targets here, so a
                // missing dependency isn't necessarily a problem.
                None => add(
                    i,
                    Severity::Info,
                    tf!("Lists “{name}” as a dependency, but it isn't installed (it may be optional)", name = dep),
                    false,
                    None,
                ),
                Some(d) => match position.get(d) {
                    None => add(
                        i,
                        Severity::Info,
                        tf!("Lists “{name}” as a dependency, but it's disabled (it may be optional)", name = dep),
                        false,
                        None,
                    ),
                    Some(&dp) if dp > p => {
                        late.insert((i, *d));
                        add(i, Severity::Warning, tf!("Should load after “{name}”", name = dep), true, None);
                    }
                    _ => {}
                },
            }
        }
    }
    // Workshop required items aren't optional, unlike dependencies.
    let steam_ids = by_steam_id(mods);
    for (p, &i) in enabled.iter().enumerate() {
        for r in &mods[i].requires {
            match steam_ids.get(&r.steam_id) {
                None => add(
                    i,
                    Severity::Warning,
                    tf!("Requires “{name}” from the Workshop, which isn't installed", name = &r.name),
                    false,
                    Some((r.steam_id, RequirementState::Missing)),
                ),
                Some(d) => match position.get(d) {
                    None => add(
                        i,
                        Severity::Warning,
                        tf!("Requires “{name}”, which is disabled", name = &r.name),
                        false,
                        Some((r.steam_id, RequirementState::Disabled)),
                    ),
                    // Said once, if it's also a dependency by name.
                    Some(&dp) if dp > p && late.insert((i, *d)) => add(
                        i,
                        Severity::Warning,
                        tf!("Should load after “{name}”", name = mods[*d].descriptor.name.trim()),
                        true,
                        None,
                    ),
                    _ => {}
                },
            }
        }
    }
    if let Some(game) = game_version {
        for (i, m) in mods.iter().enumerate() {
            let supported = m.descriptor.game_version();
            if !supported.is_empty() && !version_matches(supported, game) {
                add(
                    i,
                    Severity::Info,
                    tf!(
                        "Made for Stellaris {supported}; you have {installed}. It may still work.",
                        supported = supported,
                        installed = game
                    ),
                    false,
                    None,
                );
            }
        }
    }
    issues
}

/// `enabled` reordered so every mod comes after the enabled mods it
/// depends on, otherwise keeping the current order.
pub fn sort_by_dependencies(mods: &[Mod], enabled: &[usize]) -> Vec<usize> {
    sort_by_dependencies_except(mods, enabled, &std::collections::HashSet::new())
}

/// Like [`sort_by_dependencies`], except mods in `locked` are never pulled
/// earlier to satisfy another mod's dependencies or requirements (though a
/// locked mod's own unlocked dependencies still load before it).
pub fn sort_by_dependencies_except(mods: &[Mod], enabled: &[usize], locked: &std::collections::HashSet<usize>) -> Vec<usize> {
    let names = by_name(mods);
    let steam_ids = by_steam_id(mods);
    let is_enabled: std::collections::HashSet<usize> = enabled.iter().copied().collect();
    let mut placed = Vec::with_capacity(enabled.len());
    let mut state: HashMap<usize, bool> = HashMap::new(); // false = visiting, true = placed

    struct Lookup<'a> {
        names: &'a HashMap<String, usize>,
        steam_ids: &'a HashMap<u64, usize>,
        is_enabled: &'a std::collections::HashSet<usize>,
        locked: &'a std::collections::HashSet<usize>,
    }
    fn visit(i: usize, mods: &[Mod], by: &Lookup, state: &mut HashMap<usize, bool>, placed: &mut Vec<usize>) {
        if state.contains_key(&i) {
            return; // placed already, or a dependency cycle
        }
        state.insert(i, false);
        let deps = mods[i]
            .descriptor
            .dependencies
            .iter()
            .filter_map(|dep| by.names.get(&dep.trim().to_lowercase()));
        let required = mods[i].requires.iter().filter_map(|r| by.steam_ids.get(&r.steam_id));
        for &d in deps.chain(required) {
            if by.is_enabled.contains(&d) && !by.locked.contains(&d) {
                visit(d, mods, by, state, placed);
            }
        }
        state.insert(i, true);
        placed.push(i);
    }
    let by = Lookup {
        names: &names,
        steam_ids: &steam_ids,
        is_enabled: &is_enabled,
        locked,
    };
    for &i in enabled {
        visit(i, mods, &by, &mut state, &mut placed);
    }
    placed
}

/// `enabled` in alphabetical order by name, ignoring case, except that
/// every mod still comes after the enabled mods it depends on: those are
/// moved up to just before the first mod needing them.
pub fn sort_alphabetically(mods: &[Mod], enabled: &[usize]) -> Vec<usize> {
    let mut order = enabled.to_vec();
    order.sort_by_cached_key(|&i| (mods[i].descriptor.name.to_lowercase(), mods[i].id.clone()));
    sort_by_dependencies(mods, &order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::{Descriptor, Source};

    fn m(name: &str, deps: &[&str], version: &str) -> Mod {
        Mod {
            id: format!("mod/{name}.mod"),
            descriptor: Descriptor {
                name: name.into(),
                dependencies: deps.iter().map(|s| s.to_string()).collect(),
                supported_version: version.into(),
                ..Default::default()
            },
            content: None,
            source: Source::Local,
            load_position: None,
            error: None,
            steam: None,
            requires: Vec::new(),
        }
    }

    #[test]
    fn matches_versions_like_the_launcher() {
        for ok in ["v4.5.*", "4.5.*", "v4.*", "v4.*.*", "*", "v4.5*", "v4.5.0", "v4.5.3", "4"] {
            assert!(version_matches(ok, "v4.5.3"), "{ok}");
        }
        for old in ["v4.4.*", "v4.3.*", "3.*.*", "4.2.*", "v4.4.6", "v4.1.*"] {
            assert!(!version_matches(old, "v4.5.3"), "{old}");
        }
    }

    #[test]
    fn finds_dependency_problems_and_sorts() {
        let mods = vec![
            m("Patch", &["UI Overhaul Dynamic", "Base"], "v4.5.*"),
            m("ui overhaul dynamic", &[], "v4.3.*"),
            m("Base", &["Missing Mod"], "*"),
            m("Off", &[], "v4.5.*"),
            m("Needs Off", &["off"], ""),
        ];
        let enabled = [0, 1, 2, 4];
        let issues = check(&mods, &enabled, Some("v4.5.3"));
        let messages = |i: usize| {
            issues
                .get(&i)
                .map(|v| v.iter().map(|x| x.message.as_str()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        assert_eq!(messages(0), ["Should load after “UI Overhaul Dynamic”", "Should load after “Base”"]);
        assert_eq!(
            messages(2),
            ["Lists “Missing Mod” as a dependency, but it isn't installed (it may be optional)"]
        );
        assert_eq!(messages(4), ["Lists “off” as a dependency, but it's disabled (it may be optional)"]);
        assert_eq!(issues[&2][0].severity, Severity::Info);
        assert_eq!(issues[&1][0].severity, Severity::Info);
        assert!(issues[&0].iter().all(|i| i.fixed_by_sorting));

        let sorted = sort_by_dependencies(&mods, &enabled);
        assert_eq!(sorted, [1, 2, 0, 4]);
        assert!(!check(&mods, &sorted, None).contains_key(&0), "sorting fixes the order issues");
    }

    #[test]
    fn follows_a_frozen_duplicates_enabled_copy() {
        // A frozen copy keeps the original's name, and is disabled.
        let mut mods = vec![m("Base", &[], ""), m("Frozen Base", &[], ""), m("Needs Base", &["Base"], "")];
        mods[0].load_position = Some(0);
        mods[1].descriptor.name = "Base".into();
        mods[2].load_position = Some(1);

        assert_eq!(dependencies_of(&mods, 2), [0], "the enabled copy, not the frozen twin");
        let issues = check(&mods, &[0, 2], None);
        assert!(
            issues.get(&2).is_none_or(Vec::is_empty),
            "the dependency isn't reported as disabled: {:?}",
            issues.get(&2)
        );
    }

    #[test]
    fn checks_workshop_requirements() {
        let required = |id: u64, name: &str| crate::mods::Required {
            steam_id: id,
            name: name.into(),
        };
        let mut mods = vec![m("Patch", &["Base"], ""), m("Base", &[], ""), m("Other", &[], ""), m("Off", &[], "")];
        mods[1].descriptor.remote_file_id = Some(1);
        mods[2].descriptor.remote_file_id = Some(2);
        mods[3].descriptor.remote_file_id = Some(3);
        mods[0].requires = vec![required(1, "Base"), required(2, "Other on Steam"), required(3, "Off"), required(9, "Gone")];
        let enabled = [0, 1, 2];
        let issues = check(&mods, &enabled, None);
        let messages: Vec<&str> = issues[&0].iter().map(|x| x.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "Should load after “Base”",
                "Should load after “Other”",
                "Requires “Off”, which is disabled",
                "Requires “Gone” from the Workshop, which isn't installed"
            ]
        );
        assert!(issues[&0].iter().all(|x| x.severity == Severity::Warning));
        assert_eq!(sort_by_dependencies(&mods, &enabled), [1, 2, 0], "required items load first");
    }

    #[test]
    fn sorts_alphabetically_after_dependencies() {
        let mods = vec![
            m("zeta", &[], ""),
            m("Alpha Patch", &["Zeta", "Mid"], ""),
            m("!First", &[], ""),
            m("Mid", &[], ""),
            m("beta", &[], ""),
            m("Off", &[], ""),
        ];
        let names = |order: Vec<usize>| order.into_iter().map(|i| mods[i].descriptor.name.as_str()).collect::<Vec<_>>();
        assert_eq!(
            names(sort_alphabetically(&mods, &[0, 1, 2, 3, 4])),
            ["!First", "zeta", "Mid", "Alpha Patch", "beta"]
        );
    }

    #[test]
    fn sorting_survives_cycles() {
        let mods = vec![m("A", &["B"], ""), m("B", &["A"], "")];
        let mut sorted = sort_by_dependencies(&mods, &[0, 1]);
        sorted.sort();
        assert_eq!(sorted, [0, 1]);
    }

    #[test]
    fn sort_by_dependencies_except_keeps_locked_mods_in_place() {
        let required = |id: u64, name: &str| crate::mods::Required {
            steam_id: id,
            name: name.into(),
        };
        let mut a = m("A", &["UnlockedDep"], "");
        a.requires = vec![required(10, "Locked")];
        let mut locked_mod = m("Locked", &["LockedDep"], "");
        locked_mod.descriptor.remote_file_id = Some(10);
        let unlocked_dep = m("UnlockedDep", &[], "");
        let locked_dep = m("LockedDep", &[], "");

        let mods = vec![a, locked_mod, unlocked_dep, locked_dep];
        let enabled = [0, 1, 2, 3];
        let locked = [1usize].into_iter().collect();

        // `A` pulls `UnlockedDep` before it, does NOT pull `Locked` earlier,
        // and `Locked` still pulls its own unlocked `LockedDep` before it.
        assert_eq!(sort_by_dependencies_except(&mods, &enabled, &locked), [2, 0, 3, 1]);
    }
}
