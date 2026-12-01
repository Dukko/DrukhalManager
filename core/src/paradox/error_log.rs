//! Reading the game's `error.log` and crediting each error to the mod whose
//! file it mentions. The log is rewritten every time the game starts, so it
//! always describes the last session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub fn path(user_dir: &Path) -> PathBuf {
    user_dir.join("logs/error.log")
}

/// One enabled mod, in load order.
#[derive(Debug, Clone)]
pub struct LogMod {
    pub id: String,
    pub name: String,
    pub root: Option<PathBuf>,
    pub steam_id: Option<u64>,
    pub is_patch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The line without its timestamp.
    pub message: String,
    pub count: usize,
    /// The game-relative file it mentions, if any.
    pub file: Option<String>,
    pub kind: Kind,
    /// Why this line in particular is harmless, when its kind's explanation
    /// isn't enough: what the shipped notes say about a removed keyword.
    pub reason: Option<String>,
}

/// What an error amounts to, from its text alone. The order is the order the
/// dialog lists them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// Anything not known to be harmless: shown first and counted.
    Problem,
    /// Saved empire designs that use content from mods that aren't enabled.
    SavedDesign,
    /// The same object or variable defined twice; the game keeps one.
    Duplicate,
    /// A keyword the game removed; it ignores it.
    Removed,
    /// A mod lists content from mods that aren't enabled; the game leaves it out.
    OtherMods,
    /// A name or description that shows its key instead of text.
    Text,
    /// Something blank, silent or wrong-looking: icons, textures, sounds, models.
    Cosmetic,
    /// Modifiers defined but never used.
    Unused,
    /// A mod descriptor the launcher can't fully read.
    Descriptor,
}

/// For an `Unexpected token` error naming a keyword the game removed with no
/// replacement, what the shipped notes say about it.
pub fn removed_reason(message: &str) -> Option<String> {
    if !message.contains("Unexpected token:") || message.contains("Invalid scripted effect:") {
        return None;
    }
    super::game_changes::removed(&super::suggest::unknown_keyword(message)?)
}

/// An extra condition on the file an error names.
#[derive(Clone, Copy)]
enum FileIs {
    Any,
    /// Under `gfx/` or `sound/`, or an `.asset`/`.gfx` file.
    Graphics,
}

/// One classification rule: the game's source tag (`file.cpp`, or
/// `file.cpp:NNN` for one line of it), message text of which at least one must
/// appear (empty: no condition), and a condition on the file named.
struct Rule {
    tag: &'static str,
    needles: &'static [&'static str],
    file: FileIs,
    kind: Kind,
}

const fn rule(tag: &'static str, needles: &'static [&'static str], kind: Kind) -> Rule {
    Rule {
        tag,
        needles,
        file: FileIs::Any,
        kind,
    }
}

/// Matched in order after the text rules in `classify`; no match is a Problem.
/// Every source tag not listed here stays a Problem: references to missing
/// objects, triggers, effects, modifiers...
const RULES: &[Rule] = &[
    rule("strategic_resources_gui_group.cpp", &["Failed to read key reference"], Kind::OtherMods),
    rule("eventmanager.cpp:427", &["already exists"], Kind::Duplicate),
    rule("ship_design_templates.cpp:150", &["used multiple times"], Kind::Duplicate),
    rule("trigger.cpp:242", &["already exist"], Kind::Duplicate),
    rule("effect.cpp:161", &["already exist"], Kind::Duplicate),
    rule("prescripted_systems.cpp:968", &["already exists"], Kind::Duplicate),
    rule("resolution.cpp:108", &["Missing localization"], Kind::Text),
    rule("resolution.cpp:112", &["Missing localization"], Kind::Text),
    rule("modifier.cpp:3279", &["Missing modifier localization"], Kind::Text),
    rule("modifier.cpp:2250", &["is used but not localized"], Kind::Text),
    rule("localization_util.cpp:26", &["Missing localization key"], Kind::Text),
    rule("policy.cpp:21", &["Missing Policy Localization Key"], Kind::Text),
    rule("job_type.cpp:31", &["Missing job Localization Key"], Kind::Text),
    rule("meantimetohappen.cpp:375", &["missing specified localization key"], Kind::Text),
    rule("localize.cpp:1975", &["utf-8-bom"], Kind::Text),
    rule("localization_reader.cpp:83", &["Missing UTF8 BOM"], Kind::Text),
    rule("pdx_entity.cpp:2559", &["Duplicate of"], Kind::Cosmetic),
    rule("pdx_entity.cpp:135", &["Couldn't find particle"], Kind::Cosmetic),
    rule("pdx_entity.cpp:266", &["does not have an animated mesh"], Kind::Cosmetic),
    rule("graphics.cpp:520", &["already exists"], Kind::Cosmetic),
    rule("projectile_graphics_data.cpp:460", &["already exists"], Kind::Cosmetic),
    rule("portraits.cpp:623", &["Character texture"], Kind::Cosmetic),
    rule("assetfactory_common.cpp:217", &["invalid curve"], Kind::Cosmetic),
    rule("pdx_audio_util.cpp:169", &[], Kind::Cosmetic),
    rule("pdx_audio_sdl.cpp:1211", &[], Kind::Cosmetic),
    rule("pdx_audio_sdl.cpp:1238", &[], Kind::Cosmetic),
    rule("pdx_audio.cpp:454", &[], Kind::Cosmetic),
    rule("pdx_audio.cpp:1111", &[], Kind::Cosmetic),
    rule("pdx_audio.cpp:1200", &[], Kind::Cosmetic),
    rule("pdx_audio.cpp:1305", &[], Kind::Cosmetic),
    rule("assetfactory_audio.cpp:925", &[], Kind::Cosmetic),
    rule("assetfactory_audio.cpp:949", &[], Kind::Cosmetic),
    Rule {
        tag: "persistent.cpp:41",
        needles: &[],
        file: FileIs::Graphics,
        kind: Kind::Cosmetic,
    },
    rule("dlc.cpp:346", &["Invalid supported_version"], Kind::Descriptor),
];

/// The source tag a message starts with: `("dlc.cpp", "dlc.cpp:346")` for
/// `[dlc.cpp:346]: ...`.
fn source_tag(message: &str) -> Option<(&str, &str)> {
    let tag = message.trim_start().strip_prefix('[')?.split_once(']')?.0;
    Some((tag.split(':').next()?, tag))
}

impl Kind {
    pub fn classify(message: &str) -> Kind {
        let has = |needles: &[&str]| needles.iter().any(|n| message.contains(n));
        if has(&["empire_design.cpp", "user_empire_designs"]) {
            return Kind::SavedDesign;
        } else if has(&["is never used from script"]) {
            return Kind::Unused;
        } else if has(&["already exists, using the one at", "is already taken."]) {
            return Kind::Duplicate;
        } else if removed_reason(message).is_some() {
            // Nothing is lost: the game removed this keyword and ignores it.
            return Kind::Removed;
        } else if has(&[
            "Missing modifier icon",
            "missing texture file",
            "Couldn't find texture file",
            "Error initialising texture",
        ]) {
            return Kind::Cosmetic;
        }
        let Some((name, tag)) = source_tag(message) else {
            return Kind::Problem;
        };
        RULES
            .iter()
            .find(|r| {
                (r.tag == tag || r.tag == name)
                    && (r.needles.is_empty() || has(r.needles))
                    && match r.file {
                        FileIs::Any => true,
                        FileIs::Graphics => find_path(message).is_some_and(|f| {
                            let f = f.to_lowercase();
                            f.starts_with("gfx/") || f.starts_with("sound/") || f.ends_with(".asset") || f.ends_with(".gfx")
                        }),
                    }
            })
            .map_or(Kind::Problem, |r| r.kind)
    }

    /// A short title for the dialog, e.g. "Unused modifiers".
    pub fn title(self) -> String {
        match self {
            Kind::Problem => t!("Problems"),
            Kind::SavedDesign => t!("Saved empire designs"),
            Kind::Duplicate => t!("Defined twice"),
            Kind::Removed => t!("Removed settings"),
            Kind::OtherMods => t!("References to other mods"),
            Kind::Text => t!("Missing text"),
            Kind::Cosmetic => t!("Looks and sounds"),
            Kind::Unused => t!("Unused modifiers"),
            Kind::Descriptor => t!("Mod descriptors"),
        }
    }

    /// One sentence on why it's (probably) harmless; empty for Problem.
    pub fn explanation(self) -> String {
        match self {
            Kind::Problem => String::new(),
            Kind::SavedDesign => {
                t!("Some of your saved empires use civics, origins or planets from mods that aren't enabled. They only matter if you play those empires.")
            }
            Kind::Duplicate => t!("A mod defines something that already exists, and the game keeps one of them. The Conflicts page shows which."),
            Kind::Removed => t!("A mod sets something the game no longer has. The game skips it."),
            Kind::OtherMods => t!("A mod lists content from mods you don't have, such as resources in a panel. The game leaves it out."),
            Kind::Text => t!("Some names or descriptions show their internal key instead of text. It doesn't affect gameplay."),
            Kind::Cosmetic => t!("Something shows blank, plays no sound, or looks wrong. It doesn't affect gameplay."),
            Kind::Unused => t!("Mods define resource modifiers nothing uses. The base game does this too."),
            Kind::Descriptor => t!("A mod's descriptor file names a game version in a form the launcher doesn't read. It doesn't affect the game."),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The mod's name, or a description for errors not tied to a mod.
    pub label: String,
    pub mod_id: Option<String>,
    pub is_patch: bool,
    /// Errors that name no file, which sort after those that do.
    pub no_file: bool,
    pub entries: Vec<Entry>,
}

impl Group {
    pub fn total(&self) -> usize {
        self.entries.iter().map(|e| e.count).sum()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Mod groups first (the merged patch at the top), then the rest.
    pub groups: Vec<Group>,
    pub lines: usize,
}

impl Report {
    /// Errors credited to mods (not the base game or unknown sources).
    pub fn mod_errors(&self) -> usize {
        self.groups.iter().filter(|g| g.mod_id.is_some()).map(Group::total).sum()
    }

    /// Errors that aren't known to be harmless.
    pub fn problems(&self) -> usize {
        self.groups
            .iter()
            .flat_map(|g| &g.entries)
            .filter(|e| e.kind == Kind::Problem)
            .map(|e| e.count)
            .sum()
    }
}

/// Top-level folders of game content, plus `mod/` for descriptors.
const ROOTS: &[&str] = &[
    "common/",
    "events/",
    "gfx/",
    "interface/",
    "localisation/",
    "localization/",
    "map/",
    "prescripted_countries/",
    "flags/",
    "music/",
    "sound/",
    "fonts/",
    "mod/",
];
const EXTENSIONS: &[&str] = &[
    ".txt", ".yml", ".gui", ".gfx", ".asset", ".mod", ".dds", ".png", ".tga", ".mesh", ".anim", ".shader", ".csv", ".wav", ".ogg", ".fnt",
];

/// The first game-relative path in `line`. Paths may contain spaces and any
/// characters, so they're found by their top-level folder and extension.
pub fn find_path(line: &str) -> Option<String> {
    // ASCII case folding keeps byte offsets identical; `to_lowercase` can
    // change their length (İ, Kelvin sign, Ω…), slicing mid-character.
    let lower = line.to_ascii_lowercase();
    let mut best: Option<(usize, usize)> = None;
    for root in ROOTS {
        let mut from = 0;
        while let Some(found) = lower[from..].find(root) {
            let start = from + found;
            from = start + root.len();
            // Must start a word: not `ui_common/…` or `/home/…/common/…`.
            let before = line[..start].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '/') {
                continue;
            }
            let end = EXTENSIONS
                .iter()
                .filter_map(|ext| {
                    let mut search = start;
                    while let Some(at) = lower[search..].find(ext) {
                        let end = search + at + ext.len();
                        if !lower[end..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                            return Some(end);
                        }
                        search = end;
                    }
                    None
                })
                .min();
            if let Some(end) = end
                && best.is_none_or(|(s, _)| start < s)
            {
                best = Some((start, end));
            }
            break;
        }
    }
    best.map(|(s, e)| line[s..e].to_owned())
}

/// The same error repeated for numbered objects or lines (`group_1`,
/// `group_2`, `line: 40`…) counts as one: digits are ignored. Also used to
/// describe an error as a rule.
pub fn pattern(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    for c in message.chars() {
        if c.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Strips the `[hh:mm:ss]` timestamp so repeated errors can be counted.
fn message(line: &str) -> &str {
    match line.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((time, rest)) if time.chars().all(|c| c.is_ascii_digit() || c == ':') => rest,
        _ => line,
    }
}

/// The log's lines with continuation lines (those not starting with `[`)
/// appended to the line before.
fn joined(log: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in log.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
        match out.last_mut() {
            Some(prev) if !line.starts_with('[') => {
                prev.push(' ');
                prev.push_str(line.trim());
            }
            _ => out.push(line.to_owned()),
        }
    }
    out
}

/// The files, lowercased, the game says it failed to read because they start
/// with a byte-order mark, with the lines in the file those messages give.
/// The game words any `key={` format error this way, so the lines tell
/// whether the BOM is the cause.
pub fn bom_files(log: &str) -> HashMap<String, Vec<usize>> {
    const MARKER: &str = "verify encoding is UTF8 (no BOM)";
    let mut out: HashMap<String, Vec<usize>> = HashMap::new();
    for entry in joined(log).iter().filter(|l| l.contains(MARKER)) {
        let Some(file) = find_path(entry) else { continue };
        let lines = out.entry(file.to_lowercase()).or_default();
        for (at, _) in entry.match_indices(MARKER) {
            let rest = &entry[at..];
            if let Some(found) = rest.find("near line: ") {
                let digits: String = rest[found + "near line: ".len()..].chars().take_while(char::is_ascii_digit).collect();
                lines.extend(digits.parse::<usize>());
            }
        }
    }
    out
}

/// How many lines of `log` are real problems, after joining multi-line errors.
pub fn count_problems(log: &str) -> usize {
    joined(log).iter().filter(|l| Kind::classify(message(l)) == Kind::Problem).count()
}

/// Whether `file` is a plain relative path that stays inside a mod folder:
/// no `..`, no root and no drive prefix.
pub fn is_inside(file: &str) -> bool {
    use std::path::Component;
    Path::new(file).components().all(|c| matches!(c, Component::Normal(_)))
}

/// The line an error points at in `file`, if it says:`file.txt:18`,
/// `line: 47` or `near line: 7`. The `file:N` form wins when present,
/// because later `line:` numbers in the same message can belong to another
/// file.
pub fn find_line(message: &str, file: &str) -> Option<usize> {
    let number = |s: &str| -> Option<usize> {
        let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let mut from = 0;
    while let Some(at) = message[from..].find(file) {
        let after = from + at + file.len();
        if let Some(n) = message[after..].strip_prefix(':').and_then(number) {
            return Some(n);
        }
        from = after;
    }
    let at = message.find("line:")?;
    number(message[at + "line:".len()..].trim_start())
}

/// Lines `line - radius ..= line + radius` of `text` (1-based, clamped),
/// each prefixed with its number and a tab; the first `2 * radius + 1`
/// lines when `line` is `None`. At most `max_bytes`, cut at a line end.
pub fn excerpt(text: &str, line: Option<usize>, radius: usize, max_bytes: usize) -> String {
    let total = text.lines().count();
    let (first, last) = match line {
        Some(l) => {
            let l = l.clamp(1, total.max(1));
            (l.saturating_sub(radius).max(1), l + radius)
        }
        None => (1, 2 * radius + 1),
    };
    let mut out = String::new();
    for (i, l) in text.lines().enumerate().skip(first - 1).take(last + 1 - first) {
        let row = format!("{}\t{}\n", i + 1, l);
        if out.len() + row.len() > max_bytes {
            break;
        }
        out.push_str(&row);
    }
    out
}

/// A group being built: the mod (or none) it is credited to, with its entries.
struct Building {
    target: Option<usize>,
    label: String,
    no_file: bool,
    entries: Vec<Entry>,
    /// Message pattern to its index in `entries`.
    seen: HashMap<String, usize>,
}

pub fn analyze(log: &str, mods: &[LogMod]) -> Report {
    // Which mod's copy of a file loads: the last one in load order.
    let mut owner_cache: HashMap<String, Option<usize>> = HashMap::new();
    let mut owner = |file: &str| -> Option<usize> {
        *owner_cache.entry(file.to_owned()).or_insert_with(|| {
            if file.starts_with("mod/") {
                return mods.iter().position(|m| m.id.eq_ignore_ascii_case(file));
            }
            mods.iter().rposition(|m| m.root.as_ref().is_some_and(|r| r.join(file).is_file()))
        })
    };

    let base_game = t!("Base game or missing files");
    let no_file = t!("Not tied to a file");
    let mut groups: Vec<Building> = Vec::new();
    let mut lines = 0;
    let all = joined(log);
    for line in all.iter().map(String::as_str) {
        lines += 1;
        let msg = message(line);
        let file = find_path(msg);
        // "Could not find files for mod: …/281990/<id>" names a workshop mod.
        let by_steam = msg
            .rsplit_once("/281990/")
            .and_then(|(_, id)| id.trim().parse::<u64>().ok())
            .and_then(|id| mods.iter().position(|m| m.steam_id == Some(id)));
        let (target, label, no_file_errors) = match (by_steam, &file) {
            (Some(i), _) => (Some(i), String::new(), false),
            (None, Some(f)) => match owner(f) {
                Some(i) => (Some(i), String::new(), false),
                None => (None, base_game.clone(), false),
            },
            (None, None) => (None, no_file.clone(), true),
        };
        let g = match groups.iter().position(|b| b.target == target && b.label == label) {
            Some(g) => g,
            None => {
                groups.push(Building {
                    target,
                    label,
                    no_file: no_file_errors,
                    entries: Vec::new(),
                    seen: HashMap::new(),
                });
                groups.len() - 1
            }
        };
        let Building { entries, seen, .. } = &mut groups[g];
        match seen.get(&pattern(msg)) {
            Some(&e) => entries[e].count += 1,
            None => {
                seen.insert(pattern(msg), entries.len());
                entries.push(Entry {
                    message: msg.to_owned(),
                    count: 1,
                    kind: Kind::classify(msg),
                    reason: removed_reason(msg),
                    file,
                });
            }
        }
    }

    let mut out: Vec<Group> = groups
        .into_iter()
        .map(
            |Building {
                 target,
                 label,
                 no_file,
                 entries,
                 ..
             }| match target {
                Some(i) => Group {
                    label: mods[i].name.clone(),
                    mod_id: Some(mods[i].id.clone()),
                    is_patch: mods[i].is_patch,
                    no_file,
                    entries,
                },
                None => Group {
                    label,
                    mod_id: None,
                    is_patch: false,
                    no_file,
                    entries,
                },
            },
        )
        .collect();
    out.sort_by_key(|g| (!g.is_patch, g.mod_id.is_none(), g.no_file, std::cmp::Reverse(g.total())));
    for g in &mut out {
        g.entries.sort_by_key(|e| std::cmp::Reverse(e.count));
    }
    Report { groups: out, lines }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_paths_in_every_style() {
        let cases = [
            (
                "Portrait set 'machines' has invalid custom portrait 'x'. Lines '2-130', file 'common/portrait_sets/伞伞伞_drukhal_machines.txt'",
                Some("common/portrait_sets/伞伞伞_drukhal_machines.txt"),
            ),
            (
                "Unknown key at ' file: common/portrait_categories/x.txt line: 15'",
                Some("common/portrait_categories/x.txt"),
            ),
            (
                "Invalid supported_version in  file: mod/enclave modules.mod line: 7",
                Some("mod/enclave modules.mod"),
            ),
            (
                "Couldn't find texture file: gfx/interface/system/IBS_map_frame_sb.dds.",
                Some("gfx/interface/system/IBS_map_frame_sb.dds"),
            ),
            (
                "in file: \"common/solar_system_initializers/kosmian_star_systems.txt\" near line: 4",
                Some("common/solar_system_initializers/kosmian_star_systems.txt"),
            ),
            (
                "Could not find files for mod: /home/u/SteamLibrary/steamapps/workshop/content/281990/1595876588",
                None,
            ),
            ("Failed to find portrait selector holosphere_f_01", None),
        ];
        for (line, want) in cases {
            assert_eq!(find_path(line).as_deref(), want, "{line}");
        }
    }

    #[test]
    fn finds_paths_next_to_characters_that_lowercase_differently() {
        // These change byte length when lowercased; the old code sliced the
        // original line with offsets from the lowercase copy and panicked.
        for before in ["İ", "Ω", "Å", "\u{212a}"] {
            let line = format!("{before} in file: common/technology/x.txt line: 3");
            assert_eq!(find_path(&line).as_deref(), Some("common/technology/x.txt"), "{line}");
            let path = format!("common/technology/{before}x.txt");
            let line = format!("Error in {path} near line: 3");
            assert_eq!(find_path(&line).as_deref(), Some(path.as_str()), "{line}");
        }
    }

    #[test]
    fn credits_errors_to_the_mod_whose_copy_loads() {
        let root = std::env::temp_dir().join(format!("drukhal-errorlog-{}", std::process::id()));
        let (a, b, patch) = (root.join("a"), root.join("b"), root.join("patch"));
        for (dir, file) in [
            (&a, "common/x/shared.txt"),
            (&b, "common/x/shared.txt"),
            (&a, "events/a.txt"),
            (&patch, "common/x/fixed.txt"),
            (&a, "common/x/fixed.txt"),
        ] {
            std::fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
            std::fs::write(dir.join(file), "").unwrap();
        }
        let m = |id: &str, name: &str, dir: &Path, steam, is_patch| LogMod {
            id: id.into(),
            name: name.into(),
            root: Some(dir.to_path_buf()),
            steam_id: steam,
            is_patch,
        };
        let mods = [
            m("mod/ugc_1.mod", "A", &a, Some(1), false),
            m("mod/ugc_2.mod", "B", &b, Some(2), false),
            m("mod/patch.mod", "Patch", &patch, None, true),
        ];
        let log = "[05:42:45][x.cpp:1]: bad thing file: common/x/shared.txt line: 3\n\
                   [05:42:46][x.cpp:1]: bad thing file: common/x/shared.txt line: 3\n\
                   [05:42:46][y.cpp:2]: Unexpected token at file: events/a.txt line: 9\n\
                   [05:42:47][z.cpp:3]: broken file 'common/x/fixed.txt'\n\
                   [05:42:48][dlc.cpp:1]: Could not find files for mod: /lib/workshop/content/281990/2\n\
                   [05:42:49][t.cpp:4]: Couldn't find texture file: gfx/nowhere.dds\n\
                   [05:42:50][q.cpp:5]: Something without a file\n";
        let r = analyze(log, &mods);
        assert_eq!(r.lines, 7);
        let summary: Vec<(&str, usize)> = r.groups.iter().map(|g| (g.label.as_str(), g.total())).collect();
        assert_eq!(
            summary,
            [("Patch", 1), ("B", 3), ("A", 1), ("Base game or missing files", 1), ("Not tied to a file", 1)]
        );
        assert_eq!(r.groups[1].entries[0].count, 2, "repeats are counted, not listed");
        let numbered = "[05:00:00][g.cpp:1]: Failed to read key in file: common/x/shared.txt line: 1\n[05:00:01][g.cpp:1]: Failed to read key in file: common/x/shared.txt line: 72\n";
        assert_eq!(
            analyze(numbered, &mods).groups[0].entries.len(),
            1,
            "errors differing only in numbers are one entry"
        );
        assert_eq!(r.mod_errors(), 5);
        std::fs::remove_dir_all(root).unwrap();
    }

    const UNEXPECTED: &str = "[15:28:00][persistent.cpp:41]: Error: \"Unexpected token: ai_update_type, near line: 7\n\
\" in file: \"common/technology/ui_tech_ascension_theory_repeatable.txt\" near line: 7\n";
    const SCOPE: &str = "[15:28:13][effect.cpp:919]: Wrong scope for effect 'set_planetary_ascension_tier' at  common/scripted_effects/uiod_psionic_auras_scripted_effects.txt:18 @ scripted effect desire_aura_max_intensity_effect at file: common/patrons/psionic_auras/00_auras.txt:583(inline_script) common/inline_scripts/shroud/psionic_aura_definition.txt line: 46\n\
Current Scope: galactic_object\n\
Supported Scopes: planet ship colony\n";
    const COMPILING: &str = "[15:28:13][metascript.cpp:166]: Compiling source for  failed for missing args: limit, has_owner, is_owned_by, has_planetary_ascension_tier, has_ground_combat, is_occupied_flag\n";
    const INVALID: &str = "[15:28:14][effect.cpp:100]: Script Error: Invalid scripted effect foo at file: common/scripted_effects/x.txt line: 3\n";
    const HARMLESS: &[(&str, Kind)] = &[
        (
            "[15:27:50][texturehandler.cpp:66]: Texture Handler encountered missing texture file: gfx/interface/icons/traits/trait_pc_wet_cave_preference.dds",
            Kind::Cosmetic,
        ),
        (
            "[15:27:59][reader.cpp:209]: Variable name max_tradition_trees is already taken.  file: common/scripted_variables/07_scripted_variables_machine_age.txt line: 47",
            Kind::Duplicate,
        ),
        (
            "[15:28:07][empire_design.cpp:516]: Invalid government civic KC_WeaponManufacturers for empire Nomadic Alvanian, bad savegame?",
            Kind::SavedDesign,
        ),
        (
            "[15:28:07][parser_util.h:48]: Failed to read key reference 'pc_pd_crag' from database 'common/planet_classes' at ' file: user_empire_designs_v3.4.txt line: 424'",
            Kind::SavedDesign,
        ),
        (
            "Economic Category: ships. 'triggered_cost_modifier' #3 generates 'add' modifiers that is never used from script",
            Kind::Unused,
        ),
        (
            "Object with key: starbases already exists, using the one at  file: common/economic_categories/~~~modifiers_fix_categories.txt line: 1",
            Kind::Duplicate,
        ),
        (
            "Missing modifier icon \"gfx/interface/icons/modifiers/mod_unity_logistics_add.dds\"",
            Kind::Cosmetic,
        ),
    ];

    #[test]
    fn recalibrated_kinds_on_a_real_log() {
        let cases: &[(&str, Kind)] = &[
            (
                "[strategic_resources_gui_group.cpp:438]: Failed to read key reference sr_latinum from database  file: interface/resource_groups/tb_extras_group.txt line: 14",
                Kind::OtherMods,
            ),
            (
                "[eventmanager.cpp:427]: an event with id [ancrel.4011] already exists!  file: events/ancrel.txt",
                Kind::Duplicate,
            ),
            (
                "[pdx_entity.cpp:2559]: Duplicate of perdition_beam_windup_entity added to entity system",
                Kind::Cosmetic,
            ),
            (
                "[resolution.cpp:108]: Missing localization for resolution: resolution_prime_directive",
                Kind::Text,
            ),
            (
                "[resolution.cpp:112]: Missing localization for resolution: resolution_prime_directive_desc",
                Kind::Text,
            ),
            (
                "[graphics.cpp:520]: a 3d-type with the name \"shroud_rays_mesh\" already exists!",
                Kind::Cosmetic,
            ),
            (
                "[projectile_graphics_data.cpp:460]: An item with name \"ion_cannon\" already exists!  file: gfx/projectiles/x.txt",
                Kind::Cosmetic,
            ),
            ("[modifier.cpp:3279]: Missing modifier localization: resolution_custodian_x", Kind::Text),
            (
                "[modifier.cpp:2250]: mod_country_trade_cost_mult modifier is used but not localized!",
                Kind::Text,
            ),
            (
                "[federation_law.cpp:329]: Federation law category 'a', is already set for law 'b'. Trying to set 'c'",
                Kind::Problem,
            ),
            (
                "[localization_util.cpp:26]: Missing localization key [edict_x_tooltip] for custom tooltip at  file: common/edicts/x.txt",
                Kind::Text,
            ),
            ("[policy.cpp:21]: Missing Policy Localization Key: emex_logistics_default_name", Kind::Text),
            (
                "[ship_design_templates.cpp:150]: Component template key used multiple times: AFTERBURNER_1",
                Kind::Duplicate,
            ),
            (
                "[pdx_entity.cpp:135]: Couldn't find particle 3D object \"astral_rift_particle\" (or it is not of 'pdxparticle' type)",
                Kind::Cosmetic,
            ),
            (
                "[trigger.cpp:242]: A trigger with id = \"amoeba.x2.trigger.11\" already exist. id has to be unique",
                Kind::Duplicate,
            ),
            (
                "[dlc.cpp:346]: Invalid supported_version in  file: mod/ugc_1142142725.mod line: 10",
                Kind::Descriptor,
            ),
            (
                "[job_type.cpp:31]: Missing job Localization Key: job_xeno_zoo_animal_infernal_nascent",
                Kind::Text,
            ),
            (
                "[prescripted_systems.cpp:968]: An initializer called \"Zrocursor_system\" already exists.",
                Kind::Duplicate,
            ),
            (
                "[pdx_entity.cpp:266]: cetana_01_titan_mid_entity.death uses [animation = death] but the entity does not have an animated mesh!",
                Kind::Cosmetic,
            ),
            (
                "[portraits.cpp:623]: Character texture 'gfx/x.tga', mentioned at 'common/y.txt', has a problem",
                Kind::Cosmetic,
            ),
            (
                "[meantimetohappen.cpp:375]: script_value/weight field: missing specified localization key: is_ai",
                Kind::Text,
            ),
            (
                "[assetfactory_common.cpp:217]: invalid curve. Expected pairs of timestamps and values.  file: gfx/particles/x.asset",
                Kind::Cosmetic,
            ),
            (
                "[effect.cpp:161]: An effect with id = \"colony.180.effect.1\" already exist. id has to be unique",
                Kind::Duplicate,
            ),
            ("[pdx_audio_util.cpp:169]: Could not find sound file sound/x.wav", Kind::Cosmetic),
            ("[pdx_audio_sdl.cpp:1211]: Default sound file sound/x.wav does not exist", Kind::Cosmetic),
            ("[pdx_audio_sdl.cpp:1238]: No valid sound files for sound x", Kind::Cosmetic),
            ("[pdx_audio.cpp:454]: Missing sound: x", Kind::Cosmetic),
            ("[pdx_audio.cpp:1111]: Sound effect with name 'x' already added", Kind::Cosmetic),
            ("[pdx_audio.cpp:1200]: Missing sound effect: x", Kind::Cosmetic),
            ("[pdx_audio.cpp:1305]: SoundEffect 'x' already has category y", Kind::Cosmetic),
            ("[assetfactory_audio.cpp:925]: SoundEffect 'x' something", Kind::Cosmetic),
            (
                "[assetfactory_audio.cpp:949]: SoundEffect 'x' does not have a category assigned",
                Kind::Cosmetic,
            ),
            (
                "[persistent.cpp:41]: Error: \"Unknown thing\" in file: \"gfx/models/x.asset\" near line: 3",
                Kind::Cosmetic,
            ),
            (
                "[persistent.cpp:41]: Error: \"Unknown thing\" in file: \"sound/x.txt\" near line: 3",
                Kind::Cosmetic,
            ),
            (
                "[persistent.cpp:41]: Error: \"Unknown thing\" in file: \"common/x/y.txt\" near line: 3",
                Kind::Problem,
            ),
            (
                "[persistent.cpp:41]: Error: \"Unknown thing\" in file: \"events/y.txt\" near line: 3",
                Kind::Problem,
            ),
            ("[localize.cpp:1975]: Localization file 'x.yml' should be in in utf-8-bom encoding", Kind::Text),
            ("[localization_reader.cpp:83]: Missing UTF8 BOM in localisation/x.yml", Kind::Text),
            // Must stay problems.
            (
                "[parser_deferred_database_objects.cpp:84]: Failed to read key reference foo from database 'common/x' file: common/y.txt line: 3",
                Kind::Problem,
            ),
            ("[modifier.cpp:4256]: Invalid modifier foo", Kind::Problem),
            ("[trigger_impl.cpp:100]: Invalid trigger foo", Kind::Problem),
            ("[trigger.cpp:300]: Something else about a trigger", Kind::Problem),
            ("[effect_impl_x.cpp:10]: Invalid effect foo", Kind::Problem),
            ("[effect.cpp:919]: Wrong scope for effect 'x'", Kind::Problem),
            ("[eventtarget.cpp:50]: Unknown event target", Kind::Problem),
            ("[ship_growth_stage.cpp:20]: Something wrong", Kind::Problem),
            ("[technology_level.cpp:20]: Something wrong", Kind::Problem),
            ("[dlc.cpp:1847]: Could not find files for mod: /lib/workshop/content/281990/1", Kind::Problem),
            ("[localization_reader.cpp:147]: Expected colon file: localisation/x.yml line: 4", Kind::Problem),
        ];
        for (line, want) in cases {
            let full = format!("[05:42:45]{line}");
            assert_eq!(Kind::classify(message(&full)), *want, "{line}");
        }
        assert_eq!(Kind::Cosmetic.title(), "Looks and sounds");
    }

    #[test]
    fn joins_continuation_lines() {
        let log = format!("{UNEXPECTED}{SCOPE}{COMPILING}");
        let lines = joined(&log);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("common/technology/ui_tech_ascension_theory_repeatable.txt"));
        assert_eq!(
            find_path(message(&lines[0])).as_deref(),
            Some("common/technology/ui_tech_ascension_theory_repeatable.txt")
        );
        assert!(lines[1].ends_with("Supported Scopes: planet ship colony"));
        assert_eq!(analyze(&log, &[]).lines, 3);
    }

    #[test]
    fn sorts_errors_by_kind() {
        for (line, want) in HARMLESS {
            assert_eq!(Kind::classify(message(line)), *want, "{line}");
        }
        for line in joined(&format!("{SCOPE}{COMPILING}{INVALID}")) {
            assert_eq!(Kind::classify(message(&line)), Kind::Problem, "{line}");
        }
    }

    #[test]
    fn a_removed_keyword_is_harmless_with_the_notes_reason() {
        let line = joined(UNEXPECTED).remove(0);
        assert_eq!(Kind::classify(message(&line)), Kind::Removed);
        let reason = removed_reason(message(&line)).unwrap();
        assert!(reason.contains("technologies no longer have this field"), "{reason}");
        let report = analyze(UNEXPECTED, &[]);
        assert_eq!(report.groups[0].entries[0].reason.as_deref(), Some(reason.as_str()));
        assert_eq!(report.problems(), 0);
        // A keyword with a replacement, or none at all, is still a problem.
        for name in ["every_system_colony", "some_typo"] {
            let line = format!("[15:28:00][persistent.cpp:41]: Error: \"Unexpected token: {name}, near line: 7\n");
            assert_eq!(Kind::classify(message(&line)), Kind::Problem, "{name}");
            assert_eq!(removed_reason(message(&line)), None);
        }
    }

    #[test]
    fn counts_only_problems() {
        let mut log = format!("{UNEXPECTED}{SCOPE}{COMPILING}{INVALID}");
        for (line, _) in HARMLESS {
            log.push_str(line);
            log.push('\n');
        }
        assert_eq!(count_problems(&log), 3);
        assert_eq!(analyze(&log, &[]).problems(), 3);
    }

    #[test]
    fn finds_the_line_an_error_points_at() {
        let scope = joined(SCOPE).remove(0);
        let file = "common/scripted_effects/uiod_psionic_auras_scripted_effects.txt";
        assert_eq!(find_line(&scope, file), Some(18));
        let var = message(HARMLESS[1].0);
        assert_eq!(find_line(var, "common/scripted_variables/07_scripted_variables_machine_age.txt"), Some(47));
        let tok = joined(UNEXPECTED).remove(0);
        assert_eq!(find_line(&tok, "common/technology/ui_tech_ascension_theory_repeatable.txt"), Some(7));
        assert_eq!(find_line("Something went wrong", "common/x.txt"), None);
    }

    #[test]
    fn only_paths_inside_the_mod_are_read() {
        assert!(is_inside("common/x.txt"));
        for bad in ["../x.txt", "common/../../x", "/etc/passwd"] {
            assert!(!is_inside(bad), "{bad}");
        }
    }

    #[test]
    fn excerpts_numbered_lines() {
        let text: String = (1..=100).map(|n| format!("l{n}\n")).collect();
        assert_eq!(excerpt(&text, Some(50), 2, 1000), "48\tl48\n49\tl49\n50\tl50\n51\tl51\n52\tl52\n");
        assert!(excerpt(&text, Some(1), 2, 1000).starts_with("1\tl1\n"));
        assert_eq!(excerpt(&text, Some(1), 2, 1000).lines().count(), 3);
        assert!(excerpt(&text, Some(100), 2, 1000).ends_with("100\tl100\n"));
        assert_eq!(excerpt(&text, None, 2, 1000).lines().count(), 5);
        assert_eq!(excerpt(&text, Some(50), 2, 14), "48\tl48\n49\tl49\n");
    }

    /// Prints how a real `error.log` sorts. Read-only; set
    /// `DRUKHAL_STELLARIS_USER` to the game's user folder.
    #[test]
    #[ignore]
    fn classify_survey() {
        let Ok(dir) = std::env::var("DRUKHAL_STELLARIS_USER") else {
            println!("SURVEY skipped: set DRUKHAL_STELLARIS_USER");
            return;
        };
        let text = String::from_utf8_lossy(&std::fs::read(path(Path::new(&dir))).unwrap()).into_owned();
        let mut counts: HashMap<Kind, usize> = HashMap::new();
        for line in joined(&text) {
            let msg = message(&line);
            let kind = Kind::classify(msg);
            *counts.entry(kind).or_default() += 1;
            if kind == Kind::Problem {
                println!("PROBLEM {}", msg.chars().take(200).collect::<String>());
            }
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        counts.sort();
        for (kind, n) in counts {
            println!("{kind:?}: {n}");
        }
    }
}
