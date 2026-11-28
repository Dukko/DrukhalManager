//! Script Check: effects, triggers and scopes enabled mods use that this
//! version of Stellaris doesn't have, events they fire that nothing defines,
//! and files the game can't read because of a byte-order mark. The game
//! skips them without saying so, so the features they belong to quietly stop
//! working.
//!
//! Findings are grouped by mod, with a row per object or file. Each object
//! can be fixed with AI or by hand and saved to the merged patch; BOM files
//! can be saved without theirs, and the AI can write a bug report for the
//! mod's author.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use drukhal_core::merge::ai;
use drukhal_core::merge::base_game;
use drukhal_core::merge::patch::{Print, VANILLA};
use drukhal_core::merge::scan::Analysis;
use drukhal_core::merge::script_check::{self, Context, Ctx, Finding, Known, Problem};
use drukhal_core::merge::source::{self, Source};
use drukhal_core::paradox::script_docs::{self, Docs};
use drukhal_core::paradox::error_log;
use drukhal_core::merge_dialog;
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, text_input, text_editor};
use iced::{Background, Border, Color, Element, Fill, Task};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{MONO, alpha, c, chip, filled_chip, field, ghost, icon, icons, pill, surface};
use crate::tool_ui::{banner, code_pane, note, placeholder};

/// One object of one mod with its findings.
#[derive(Debug, Clone)]
pub struct ObjectGroup {
    pub position: usize,
    pub category: String,
    pub key: String,
    pub file: String,
    pub findings: Vec<Finding>,
    /// Nothing in the game or the enabled mods calls this object, so fixing
    /// it is optional.
    pub unused: bool,
}

/// Everything found in one mod.
#[derive(Debug, Default)]
pub struct ModGroup {
    pub position: usize,
    /// Objects with something to fix.
    pub objects: Vec<ObjectGroup>,
    /// Objects nothing calls.
    pub dead: Vec<ObjectGroup>,
    /// Files that start with a byte-order mark the game can't read.
    pub boms: Vec<Finding>,
    /// Findings outside an object, by file and line.
    pub loose: Vec<Finding>,
    /// Names vanilla uses as plain settings elsewhere, so they may be fine.
    pub less: Vec<Finding>,
    /// Names that look like another mod's, which isn't installed.
    pub elsewhere: Vec<Finding>,
}

impl ModGroup {
    fn empty(&self) -> bool {
        self.objects.is_empty() && self.dead.is_empty() && self.boms.is_empty() && self.loose.is_empty() && self.less.is_empty() && self.elsewhere.is_empty()
    }

    /// Whether anything here has an effect in game, so the mod comes first.
    fn live(&self) -> bool {
        !self.objects.is_empty() || !self.boms.is_empty() || !self.loose.is_empty()
    }

    /// The findings worth telling a mod's author about.
    fn reportable(&self) -> Vec<Finding> {
        let mut findings = Vec::new();
        for object in &self.objects {
            findings.extend(object.findings.iter().filter(|f| !f.unused).cloned());
        }
        findings.extend(self.boms.iter().cloned());
        findings.extend(self.loose.iter().cloned());
        findings
    }
}

/// What the check produced, from one scan.
pub struct Data {
    pub revision: u64,
    pub names: Vec<String>,
    pub ids: Vec<String>,
    pub roots: Vec<Option<PathBuf>>,
    pub game_dir: PathBuf,
    pub docs_outdated: bool,
    pub findings: Vec<Finding>,
    pub groups: Vec<ModGroup>,
    context: Arc<Context>,
    known: Arc<Known>,
    docs: Arc<Docs>,
}

impl std::fmt::Debug for Data {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Data").field("findings", &self.findings.len()).field("mods", &self.groups.len()).finish()
    }
}

pub struct State {
    data: Option<Arc<Data>>,
    loading: bool,
    search: String,
    /// The open object: its mod group and its place in that group's list.
    open: Option<(usize, usize)>,
    /// The open object's mod copy, read when it was opened.
    mod_text: Option<String>,
    review: Option<Review>,
    /// The object whose fix is running, so a slow result doesn't land on
    /// another object opened meanwhile.
    fixing: Option<(usize, usize)>,
    report: Option<ReportSheet>,
    error: Option<String>,
    busy: bool,
    show_dead: bool,
    show_elsewhere: bool,
    show_less: bool,
}

/// An editable fixed copy, next to the mod's own.
struct Review {
    content: text_editor::Content,
    notes: String,
    problem: Option<String>,
}

/// A bug report the AI wrote, while it arrives and once it has.
struct ReportSheet {
    name: String,
    text: String,
    running: bool,
    error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<Arc<Data>, String>),
    Search(String),
    Open(usize, usize),
    Close,
    FixAi,
    FixDone(Result<FixResult, String>),
    Edit,
    Discard,
    EditorAction(text_editor::Action),
    Save,
    SaveBom(usize, String),
    ToggleDead,
    ToggleElsewhere,
    ToggleLess,
    Report(usize),
    ReportDone(Result<String, String>),
    CopyReport,
    CloseReport,
}

#[derive(Debug, Clone)]
pub struct FixResult {
    script: String,
    notes: String,
    problem: Option<String>,
}

pub type Notice = Option<(String, bool)>;

impl State {
    pub fn new() -> Self {
        Self { data: None, loading: false, search: String::new(), open: None, mod_text: None, review: None, fixing: None, report: None, error: None, busy: false, show_dead: false, show_elsewhere: false, show_less: false }
    }

    pub fn reset(&mut self) {
        self.data = None;
        self.loading = false;
        self.search.clear();
        self.open = None;
        self.mod_text = None;
        self.review = None;
        self.fixing = None;
        self.report = None;
        self.error = None;
        self.busy = false;
    }

    /// Closes a bug report left open over the page.
    pub fn close_sheet(&mut self) {
        self.report = None;
    }

    /// Checks the enabled mods' scripts in the background, once per scan.
    pub fn load(&mut self, library: &mut Library, analysis: &Arc<Analysis>) -> Task<Message> {
        if self.loading || self.data.as_ref().is_some_and(|d| d.revision == analysis.revision) {
            return Task::none();
        }
        self.loading = true;
        let analysis = analysis.clone();
        let user_dir = library.user_dir.clone();
        let game = library.game.clone();
        let patch = library.patch_target().root(&library.user_dir);
        Task::perform(
            async move { tokio::task::spawn_blocking(move || build(&analysis, &user_dir, game.as_ref(), patch.as_path())).await.ok() },
            |data| Message::Loaded(data.unwrap_or_else(|| Err(t!("The script check failed"))).map(Arc::new)),
        )
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Task<Message>, Notice) {
        let mut notice = None;
        let task = match message {
            Message::Loaded(result) => {
                self.loading = false;
                self.open = None;
                self.mod_text = None;
                self.review = None;
                self.fixing = None;
                self.error = None;
                match result {
                    Ok(data) => self.data = Some(data),
                    Err(e) => {
                        self.data = None;
                        self.error = Some(e);
                    }
                }
                Task::none()
            }
            Message::Search(query) => {
                self.search = query;
                Task::none()
            }
            Message::Open(group, object) => {
                self.open = Some((group, object));
                self.mod_text = None;
                self.review = None;
                self.error = None;
                if let Some((data, _group, object)) = self.open_object() {
                    self.mod_text = read_mod_copy(data, object);
                }
                Task::none()
            }
            Message::Close => {
                self.open = None;
                self.mod_text = None;
                self.review = None;
                self.error = None;
                Task::none()
            }
            Message::Edit => {
                notice = self.edit_by_hand();
                Task::none()
            }
            Message::FixAi => self.fix_ai(library),
            Message::FixDone(result) => {
                self.busy = false;
                let fixing = self.fixing.take();
                if fixing != self.open {
                    return (Task::none(), None);
                }
                match result {
                    Ok(fixed) => {
                        self.error = None;
                        self.review = Some(Review { content: text_editor::Content::with_text(&fixed.script), notes: fixed.notes, problem: fixed.problem });
                    }
                    Err(e) => self.error = Some(e),
                }
                Task::none()
            }
            Message::Discard => {
                self.review = None;
                self.error = None;
                Task::none()
            }
            Message::EditorAction(action) => {
                if let Some(review) = &mut self.review {
                    review.content.perform(action);
                }
                Task::none()
            }
            Message::Save => {
                notice = self.save(library);
                Task::none()
            }
            Message::SaveBom(position, file) => {
                notice = self.save_bom(library, position, &file);
                Task::none()
            }
            Message::ToggleDead => {
                self.show_dead = !self.show_dead;
                Task::none()
            }
            Message::ToggleElsewhere => {
                self.show_elsewhere = !self.show_elsewhere;
                Task::none()
            }
            Message::ToggleLess => {
                self.show_less = !self.show_less;
                Task::none()
            }
            Message::Report(group) => self.report(library, group),
            Message::ReportDone(result) => {
                if let Some(sheet) = &mut self.report {
                    sheet.running = false;
                    match result {
                        Ok(text) => sheet.text = text,
                        Err(e) => sheet.error = Some(e),
                    }
                }
                Task::none()
            }
            Message::CopyReport => {
                if let Some(sheet) = &self.report
                    && !sheet.text.trim().is_empty()
                {
                    notice = Some((t!("Copied the bug report to the clipboard"), false));
                    return (iced::clipboard::write(sheet.text.clone()), notice);
                }
                Task::none()
            }
            Message::CloseReport => {
                self.report = None;
                Task::none()
            }
        };
        (task, notice)
    }

    fn open_object(&self) -> Option<(&Data, &ModGroup, &ObjectGroup)> {
        let data = self.data.as_deref()?;
        let (group, object) = self.open?;
        let group = data.groups.get(group)?;
        Some((data, group, group.objects.get(object)?))
    }

    fn edit_by_hand(&mut self) -> Notice {
        let (data, _group, object) = self.open_object()?;
        let mod_text = read_mod_copy(data, object)?;
        self.error = None;
        self.review = Some(Review {
            content: text_editor::Content::with_text(&mod_text),
            notes: t!("Change the right-hand copy, then save it to the merged patch. Rescan to see what's left."),
            problem: None,
        });
        None
    }

    fn fix_ai(&mut self, library: &Library) -> Task<Message> {
        let Some((data, _group, object)) = self.open_object() else { return Task::none() };
        if self.busy {
            return Task::none();
        }
        let Some(mod_text) = read_mod_copy(data, object) else {
            self.error = Some(t!("The mod's copy couldn't be read, so it can't be fixed here."));
            return Task::none();
        };
        let settings = library.settings.clone();
        let position = object.position;
        let category = object.category.clone();
        let key = object.key.clone();
        let file = object.file.clone();
        let findings = object.findings.clone();
        let all = data.findings.clone();
        let docs = data.docs.clone();
        let known = data.known.clone();
        let context = data.context.clone();
        let game_dir = data.game_dir.clone();
        let mod_name = data.names.get(position).cloned().unwrap_or_default();
        self.busy = true;
        self.error = None;
        self.fixing = self.open;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let mod_copy = Source { label: mod_name, file: file.clone(), text: mod_text };
                    let problems = problems_for_model(&findings);
                    // Names that may come from a mod that isn't installed.
                    let leave: HashSet<String> = all.iter().filter(|f| f.problem == Problem::Elsewhere).map(|f| f.name.clone()).collect();
                    // For missing events: each namespace's events that do exist.
                    let namespaces: HashMap<String, Vec<String>> = findings.iter().filter(|f| f.problem == Problem::NoEvent).filter_map(|f| Some((f.name.rsplit_once('.')?.0.to_owned(), f.siblings.clone()))).collect();
                    let mut names: Vec<String> = findings.iter().map(|f| f.name.clone()).collect();
                    names.sort();
                    names.dedup();
                    let game = source::vanilla(&game_dir, &category, &key);
                    let names_ref: Vec<&str> = names.iter().map(String::as_str).collect();
                    let reference = docs.reference(&names_ref, 6000);
                    let check = |text: &str| -> Result<String, String> {
                        let script = merge_dialog::validate(&category, &key, text)?;
                        let remaining: Vec<_> = script_check::check_text(&context, &known, &file, &script).into_iter().filter(|(_, name, _, problem)| *problem != Problem::Unsure && !leave.contains(name)).collect();
                        let mut events: Vec<String> = script_check::fired_events(&file, &script)
                            .into_iter()
                            .filter(|id| id.rsplit_once('.').and_then(|(namespace, _)| namespaces.get(namespace)).is_some_and(|ids| !ids.contains(id)))
                            .collect();
                        events.sort();
                        events.dedup();
                        if !events.is_empty() {
                            return Err(format!("it still fires events that don't exist: {}", events.join(", ")));
                        }
                        if remaining.is_empty() {
                            return Ok(script);
                        }
                        let mut words: Vec<String> = remaining.into_iter().map(|(_, name, _, _)| name).collect();
                        words.sort();
                        words.dedup();
                        Err(format!("it still uses names the current game doesn't have: {}", words.join(", ")))
                    };
                    let checked = ai::fix_script_checked(&provider, &category, &key, &mod_copy, game.as_ref(), &problems, &reference, &check, &mut |_| {})?;
                    let problem = checked.script.as_ref().err().cloned();
                    let script = match &checked.script {
                        Ok(script) => script.clone(),
                        Err(_) => checked.merged.script.clone(),
                    };
                    Ok(FixResult { script, notes: checked.merged.notes, problem })
                })
                .await
                .unwrap_or_else(|_| Err(t!("The fix failed")))
            },
            Message::FixDone,
        )
    }

    fn save(&mut self, library: &mut Library) -> Notice {
        let (data, _group, object) = self.open_object()?;
        let category = object.category.clone();
        let key = object.key.clone();
        let file = object.file.clone();
        let position = object.position;
        let Some(review) = &self.review else { return None };
        let text = review.content.text();
        let script = match merge_dialog::validate(&category, &key, &text) {
            Ok(script) => script,
            Err(e) => return Some((e, true)),
        };
        let Some(mod_text) = read_mod_copy(data, object) else {
            return Some((t!("The mod's copy couldn't be read, so it can't be fixed here."), true));
        };
        let mut prints = Vec::new();
        if let Some(vanilla) = source::vanilla(&data.game_dir, &category, &key) {
            prints.push(Print::new(VANILLA, "Vanilla", &vanilla.file, &vanilla.text));
        }
        let name = data.names.get(position).cloned().unwrap_or_default();
        let id = data.ids.get(position).cloned().unwrap_or_default();
        prints.push(Print::new(&id, &name, &file, &mod_text));
        match library.save_merge(&category, &key, &script, prints) {
            Ok(message) => {
                self.review = None;
                self.error = None;
                Some((message, false))
            }
            Err(e) => Some((e, true)),
        }
    }

    fn save_bom(&mut self, library: &mut Library, position: usize, file: &str) -> Notice {
        let Some(data) = &self.data else { return None };
        let root = data.roots.get(position).and_then(Option::as_ref)?;
        let id = data.ids.get(position).cloned().unwrap_or_default();
        let name = data.names.get(position).cloned().unwrap_or_default();
        match script_check::fix_bom(root, file, &id, &name, Some(&data.game_dir)) {
            Ok(fix) => match library.save_file_merge(file, &fix.contents, fix.prints) {
                Ok(_) => Some((tf!("Saved a copy of {file} without the byte-order mark to the merged patch", file = file), false)),
                Err(e) => Some((e, true)),
            },
            Err(e) => Some((e, true)),
        }
    }

    fn report(&mut self, library: &Library, group: usize) -> Task<Message> {
        let Some(data) = &self.data else { return Task::none() };
        let Some(mod_group) = data.groups.get(group) else { return Task::none() };
        let findings = mod_group.reportable();
        if findings.is_empty() {
            return Task::none();
        }
        let name = data.names.get(mod_group.position).cloned().unwrap_or_default();
        let roots = data.roots.clone();
        let version = library.game_version().map(str::to_owned);
        let position = mod_group.position;
        let settings = library.settings.clone();
        self.report = Some(ReportSheet { name: name.clone(), text: String::new(), running: true, error: None });
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let settings = settings.with_keyring().settings;
                    let provider = settings.ready_provider().ok_or_else(|| t!("Set up an AI provider in the settings first"))?;
                    ai::set_instructions(&settings.ai_instructions);
                    let (problems, more) = report_problems(&roots, &findings);
                    let (mod_version, supported_version) = descriptor_versions(&roots, position);
                    let question = ai::ReportQuestion {
                        mod_name: &name,
                        mod_version: mod_version.as_deref(),
                        supported_version: supported_version.as_deref(),
                        game_version: version.as_deref(),
                        manager_version: env!("CARGO_PKG_VERSION"),
                        problems: &problems,
                        more,
                    };
                    ai::report(&provider, &question, &mut |_| {}).map(|merged| merged.notes)
                })
                .await
                .unwrap_or_else(|_| Err(t!("The report failed")))
            },
            Message::ReportDone,
        )
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let Some(data) = &self.data else {
            let title = if self.loading { t!("Checking your mods' scripts…") } else { t!("Script Check") };
            let about = self.error.clone().unwrap_or_else(|| t!("Scan the load order to check the effects, triggers and events your mods use."));
            return placeholder(p, title, about);
        };
        let intro = {
            let mut intro = t!("These scripts use effects, triggers or scopes this version of Stellaris doesn't have, or fire events nothing defines. The game skips them without saying so, so the features they belong to quietly stop working.");
            if data.docs_outdated {
                intro.push_str("\n\n");
                intro.push_str(&t!("The game's script documentation is from before its last update. Start Stellaris once to refresh it, then rescan."));
            }
            intro
        };
        let head = row![
            text(t!("Script Problems")).size(20),
            space().width(Fill),
            text(tnf!("{count} problem in {mods}", "{count} problems in {mods}", count = data.findings.len(), mods = tnf!("{count} mod", "{count} mods", count = data.groups.len()))).size(12).color(c(p.muted)),
        ]
        .align_y(iced::Center);
        let body = row![self.list(library, p, data), self.detail(library, p, data)].spacing(12).height(Fill);
        column![head, banner(p, intro, p.accent), body].spacing(12).into()
    }

    fn list<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let query = self.search.trim().to_lowercase();
        let matches = |haystack: &str| query.is_empty() || haystack.to_lowercase().contains(&query);
        let mut list = column![].spacing(12);
        for (gi, group) in data.groups.iter().enumerate() {
            if group.empty() {
                continue;
            }
            let mod_name = data.names.get(group.position).cloned().unwrap_or_default();
            if !matches(&mod_name) && !group.objects.iter().any(|o| matches(&o.key) || matches(&o.category) || matches(&o.file)) && !group.boms.iter().any(|f| matches(&f.file)) {
                continue;
            }
            let reportable = group.reportable();
            let report: Element<'a, Message> = if reportable.is_empty() {
                space().into()
            } else {
                button(row![icon(icons::AI, 15, p.on_window), text(t!("Write Bug Report")).size(12)].spacing(6).align_y(iced::Center))
                    .padding([6, 10])
                    .on_press(Message::Report(gi))
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into()
            };
            let mut rows = column![row![text(mod_name.clone()).size(15).width(Fill), report].spacing(8).align_y(iced::Center)].spacing(2);
            for (oi, object) in group.objects.iter().enumerate() {
                if !(matches(&object.key) || matches(&object.category) || matches(&object.file)) {
                    continue;
                }
                let open = self.open == Some((gi, oi));
                let fixed = library.merged(&object.category, &object.key);
                let problems = tnf!("{count} problem", "{count} problems", count = object.findings.len());
                let subtitle = tf!("{category} · {problems}", category = object.category.as_str(), problems = problems);
                let mark: Element<'a, Message> = if fixed { chip(t!("Fixed"), p.success) } else { space().into() };
                rows = rows.push(
                    button(
                        row![
                            column![text(object.key.as_str()).font(MONO).size(13), text(subtitle).size(11).color(c(p.muted))].spacing(3).width(Fill),
                            mark,
                            icon(icons::NEXT, 14, p.muted),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                    )
                    .width(Fill)
                    .padding([8, 10])
                    .on_press(Message::Open(gi, oi))
                    .style(move |_, s| {
                        let mut st = if open { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) };
                        st.border.radius = 12.0.into();
                        st
                    }),
                );
            }
            for f in &group.boms {
                if !matches(&f.file) {
                    continue;
                }
                let fixed = library.merged_file(&f.file);
                let action: Element<'a, Message> = if fixed {
                    chip(t!("Fixed"), p.success)
                } else {
                    button(text(t!("Save Fixed Copy")).size(12)).padding([6, 12]).on_press(Message::SaveBom(f.mod_position, f.file.clone())).style(move |_, s| pill(p.container_high, p.on_window, s)).into()
                };
                rows = rows.push(
                    row![
                        column![text(f.file.as_str()).font(MONO).size(12), text(describe(f)).size(11).color(c(p.muted))].spacing(3).width(Fill),
                        action,
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                );
            }
            for f in &group.loose {
                if !matches(&f.file) {
                    continue;
                }
                rows = rows.push(row![text(format!("{}:{}", f.file, f.line)).font(MONO).size(11).width(Fill), text(describe(f)).size(11).color(c(p.muted))].spacing(8));
            }
            let toggle = |label: String, open: bool, message: Message| -> Element<'a, Message> {
                let glyph = if open { icons::DOWN_ARROW } else { icons::NEXT };
                button(row![icon(glyph, 12, p.muted), text(label).size(11).color(c(p.muted)), space().width(Fill)].spacing(6).align_y(iced::Center)).width(Fill).padding([4, 6]).on_press(message).style(move |_, s| ghost(p.on_window, s)).into()
            };
            if !group.dead.is_empty() {
                rows = rows.push(toggle(tf!("Not used · {count}", count = group.dead.len()), self.show_dead, Message::ToggleDead));
                if self.show_dead {
                    for object in &group.dead {
                        let problems = tnf!("{count} problem", "{count} problems", count = object.findings.len());
                        rows = rows.push(text(tf!("{key} · {problems}", key = object.key.as_str(), problems = problems)).font(MONO).size(11).color(c(p.muted)));
                    }
                }
            }
            if !group.elsewhere.is_empty() {
                rows = rows.push(toggle(tf!("Probably from another mod · {count}", count = group.elsewhere.len()), self.show_elsewhere, Message::ToggleElsewhere));
                if self.show_elsewhere {
                    for f in &group.elsewhere {
                        rows = rows.push(text(format!("{}:{} · {}", f.file, f.line, f.name)).font(MONO).size(11).color(c(p.muted)));
                    }
                }
            }
            if !group.less.is_empty() {
                rows = rows.push(toggle(tf!("Less certain · {count}", count = group.less.len()), self.show_less, Message::ToggleLess));
                if self.show_less {
                    for f in &group.less {
                        rows = rows.push(text(format!("{}:{} · {}", f.file, f.line, f.name)).font(MONO).size(11).color(c(p.muted)));
                    }
                }
            }
            list = list.push(container(column![rows].spacing(2)).padding(10).style(move |_| surface(p.container, p.on_window, 16.0)));
        }
        if data.groups.iter().all(|g| g.empty()) {
            list = list.push(text(t!("Nothing found: the scripts use only names this game has.")).size(13).color(c(p.muted)));
        }
        container(
            column![
                text_input(&t!("Search mods, objects and files"), &self.search).on_input(Message::Search).padding([8, 12]).style(move |_, _| field(p, 999.0, false)),
                scrollable(list).height(Fill),
            ]
            .spacing(10),
        )
        .width(420)
        .height(Fill)
        .padding(14)
        .style(move |_| surface(p.container_low, p.on_window, 24.0))
        .into()
    }

    fn detail<'a>(&'a self, library: &'a Library, p: &'a Palette, data: &'a Data) -> Element<'a, Message> {
        let Some((_data, group, object)) = self.open_object() else {
            return placeholder(p, t!("Pick an object on the left"), t!("Each row lists the problems in one object or file. Fixing one saves your corrected copy to the merged patch."));
        };
        let mod_name = data.names.get(group.position).cloned().unwrap_or_default();
        let fixed = library.merged(&object.category, &object.key);
        let head = row![
            column![text(object.category.as_str()).size(12).color(c(p.accent)), text(object.key.as_str()).font(MONO).size(22)].spacing(2).width(Fill),
            chip(mod_name.clone(), p.accent),
            if fixed { filled_chip(t!("Fixed in the merged patch"), p.success, p.on_window) } else { space().into() },
            button(text(t!("Back")).size(12)).padding([6, 12]).on_press(Message::Close).style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .padding([0, 4]);
        let described = column(object.findings.iter().map(|f| text(describe(f)).size(12).color(c(p.muted)).into())).spacing(3);
        let Some(mod_text) = &self.mod_text else {
            return column![head, note(p, t!("The mod's copy couldn't be read, so it can't be fixed here."), p.warning)].spacing(12).width(Fill).into();
        };
        let body: Element<'a, Message> = match &self.review {
            Some(review) => {
                let left = code_pane(p, mod_name.clone(), object.file.clone(), mod_text, Fill);
                let right = text_editor(&review.content)
                    .on_action(Message::EditorAction)
                    .font(MONO)
                    .size(12.5)
                    .padding(10)
                    .height(Fill)
                    .style(move |_, _| text_editor::Style {
                        background: Background::Color(c(p.window)),
                        border: Border { radius: 12.0.into(), width: 1.0, color: alpha(p.outline, 0.4) },
                        placeholder: c(p.muted),
                        value: c(p.on_window),
                        selection: c(p.secondary),
                    });
                row![container(left).width(iced::Length::FillPortion(1)), column![text(t!("Fixed copy")).size(14), container(right).height(Fill)].spacing(8).width(iced::Length::FillPortion(1))].spacing(12).height(Fill).into()
            }
            None => code_pane(p, mod_name.clone(), object.file.clone(), mod_text, Fill),
        };
        let mut notes = column![].spacing(6);
        if let Some(review) = &self.review
            && !review.notes.trim().is_empty()
        {
            notes = notes.push(note(p, review.notes.trim().to_owned(), p.success));
        }
        if let Some(problem) = self.review.as_ref().and_then(|review| review.problem.as_ref()) {
            notes = notes.push(note(p, tf!("The model's result still has a problem after a correction: {problem}. Fix it by hand, or try again.", problem = problem.as_str()), p.error));
        }
        if let Some(error) = &self.error {
            notes = notes.push(note(p, error.clone(), p.error));
        }
        let actions: Element<'a, Message> = match &self.review {
            Some(_) => row![
                button(text(t!("Discard")).size(13)).padding([10, 16]).on_press(Message::Discard).style(move |_, s| ghost(p.on_window, s)),
                space().width(Fill),
                button(text(t!("Save to Merged Patch")).size(13)).padding([10, 18]).on_press(Message::Save).style(move |_, s| pill(p.accent, p.on_accent, s)),
            ]
            .spacing(8)
            .align_y(iced::Center)
            .into(),
            None => row![
                button(row![icon(icons::AI, 18, p.on_accent), text(if self.busy { t!("Fixing…") } else { t!("Fix with AI") }).size(14).color(c(p.on_accent))].spacing(8).align_y(iced::Center))
                    .padding([10, 18])
                    .on_press_maybe((!self.busy).then_some(Message::FixAi))
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                button(text(t!("Edit by Hand")).size(13)).padding([10, 16]).on_press_maybe((!self.busy).then_some(Message::Edit)).style(move |_, s| pill(p.container_high, p.on_window, s)),
            ]
            .spacing(8)
            .align_y(iced::Center)
            .into(),
        };
        let actions = container(actions).padding(12).width(Fill).style(move |_| surface(p.container_high, p.on_window, 20.0));
        column![head, described, body, notes, actions].spacing(12).width(Fill).into()
    }

    /// The bug report, while the AI writes it and once it has.
    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.report.as_ref()?;
        let body: Element<'a, Message> = if let Some(error) = &sheet.error {
            note(p, error.clone(), p.error)
        } else if sheet.running && sheet.text.is_empty() {
            note(p, t!("The AI is writing the report…"), p.accent)
        } else if sheet.text.is_empty() {
            space().into()
        } else {
            container(scrollable(text(sheet.text.as_str()).size(12.5).font(MONO).wrapping(text::Wrapping::Word)).height(Fill))
                .padding(12)
                .width(Fill)
                .height(Fill)
                .style(move |_| surface(p.window, p.on_window, 12.0))
                .into()
        };
        let card = container(
            column![
                text(tf!("Bug Report for {name}", name = sheet.name.as_str())).size(20),
                text(t!("The AI writes a report you can copy and send to the mod's author. Check it before posting.")).size(13).color(c(p.muted)),
                body,
                row![
                    space().width(Fill),
                    button(text(t!("Close")).size(14)).padding([10, 18]).on_press(Message::CloseReport).style(move |_, s| ghost(p.on_window, s)),
                    button(text(t!("Copy Report")).size(14)).padding([10, 18]).on_press_maybe((!sheet.running && !sheet.text.trim().is_empty()).then_some(Message::CopyReport)).style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            ]
            .spacing(12),
        )
        .padding(22)
        .width(820)
        .height(620)
        .style(move |_| surface(p.container_high, p.on_window, 24.0));
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style { background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))), ..Default::default() })).on_press(Message::CloseReport);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }
}

/// Reads the game's documentation and checks every enabled mod against it.
/// `Err` explains why the check can't run.
fn build(analysis: &Analysis, user_dir: &Path, game: Option<&drukhal_core::paradox::game::GameInstall>, patch: &Path) -> Result<Data, String> {
    let Some(game) = game else {
        return Err(t!("Stellaris wasn't found, so its script documentation can't be read. Set where it is in Preferences."));
    };
    let Some(docs) = script_docs::load(user_dir) else {
        return Err(t!("Stellaris writes its script documentation when it starts. Start it once, then rescan."));
    };
    let game_dir = game.dir.clone();
    let version = game.version.clone().unwrap_or_default();
    let context = script_check::ensure_context(&base_game::dir().join("script-context"), &game_dir, &docs, &version);
    let mut folders: Vec<&Path> = vec![game_dir.as_path()];
    folders.extend(analysis.roots.iter().flatten().map(PathBuf::as_path));
    let known = script_check::known(&docs, &folders);
    script_check::load_scripted_params(&folders);
    let log = std::fs::read(error_log::path(user_dir)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let findings = script_check::check_mods(&context, &known, &analysis.roots, &analysis.report, Some(patch), &error_log::bom_files(&log));
    let groups = group(&findings);
    Ok(Data {
        revision: analysis.revision,
        names: analysis.names.clone(),
        ids: analysis.ids.clone(),
        roots: analysis.roots.clone(),
        game_dir: game_dir.clone(),
        docs_outdated: script_docs::older_than(user_dir, &game.exe),
        findings,
        groups,
        context: Arc::new(context),
        known: Arc::new(known),
        docs: Arc::new(docs),
    })
}

/// Sorts findings into one group per mod, as the GTK app did: objects to fix,
/// then files, then what may or may not matter.
fn group(findings: &[Finding]) -> Vec<ModGroup> {
    let mut objects: BTreeMap<(usize, String, String, String), ObjectGroup> = BTreeMap::new();
    let mut loose: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    let mut boms: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    let mut less: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    let mut elsewhere: BTreeMap<usize, Vec<Finding>> = BTreeMap::new();
    for finding in findings {
        match &finding.object {
            Some((category, key)) => {
                let id = (finding.mod_position, category.clone(), key.clone(), finding.file.clone());
                objects.entry(id).or_insert_with(|| ObjectGroup { position: finding.mod_position, category: category.clone(), key: key.clone(), file: finding.file.clone(), findings: Vec::new(), unused: false }).findings.push(finding.clone());
            }
            None if finding.problem == Problem::Bom => boms.entry(finding.mod_position).or_default().push(finding.clone()),
            None if finding.problem == Problem::Unsure => less.entry(finding.mod_position).or_default().push(finding.clone()),
            None if finding.problem == Problem::Elsewhere => elsewhere.entry(finding.mod_position).or_default().push(finding.clone()),
            None => loose.entry(finding.mod_position).or_default().push(finding.clone()),
        }
    }
    // Objects with only uncertain findings have nothing to fix.
    let mut certain: Vec<ObjectGroup> = Vec::new();
    for (_, mut object) in objects {
        let fixable = object.findings.iter().any(|f| !matches!(f.problem, Problem::Unsure | Problem::Elsewhere));
        if fixable {
            object.unused = object.findings.iter().all(|f| f.unused);
            certain.push(object);
        } else {
            for finding in object.findings {
                let list = if finding.problem == Problem::Elsewhere { &mut elsewhere } else { &mut less };
                list.entry(object.position).or_default().push(finding);
            }
        }
    }
    let mut positions: Vec<usize> = certain.iter().map(|o| o.position).chain(loose.keys().copied()).chain(boms.keys().copied()).chain(less.keys().copied()).chain(elsewhere.keys().copied()).collect();
    positions.sort_unstable();
    positions.dedup();
    let mut groups: Vec<ModGroup> = positions
        .into_iter()
        .map(|position| ModGroup {
            position,
            objects: certain.iter().filter(|o| o.position == position && !o.unused).cloned().collect(),
            dead: certain.iter().filter(|o| o.position == position && o.unused).cloned().collect(),
            boms: boms.remove(&position).unwrap_or_default(),
            loose: loose.remove(&position).unwrap_or_default(),
            less: less.remove(&position).unwrap_or_default(),
            elsewhere: elsewhere.remove(&position).unwrap_or_default(),
        })
        .filter(|g| !g.empty())
        .collect();
    groups.sort_by_key(|g| !g.live());
    groups
}

/// What's wrong with a finding, for the player.
fn describe(f: &Finding) -> String {
    match (f.problem, f.ctx) {
        (Problem::Unknown, Ctx::Effect) => tf!("Line {line}: {name} isn't an effect this game has", line = f.line, name = &f.name),
        (Problem::Unknown, Ctx::Trigger) => tf!("Line {line}: {name} isn't a trigger this game has", line = f.line, name = &f.name),
        (Problem::WrongKind, Ctx::Effect) => tf!("Line {line}: {name} is a trigger, used where an effect belongs", line = f.line, name = &f.name),
        (Problem::WrongKind, Ctx::Trigger) => tf!("Line {line}: {name} is an effect, used where a trigger belongs", line = f.line, name = &f.name),
        (Problem::Elsewhere, _) => tf!("Line {line}: {name} looks like it comes from another mod, and no installed mod defines it", line = f.line, name = &f.name),
        (Problem::Unsure, _) => tf!("Line {line}: {name} isn't a setting this kind of block takes in the base game", line = f.line, name = &f.name),
        (Problem::Capitalisation, _) => tf!("Line {line}: {name} has the wrong capitalisation", line = f.line, name = &f.name),
        (Problem::Bom, _) => t!("Starts with a byte-order mark (BOM); the game can't read the first entry and misreads the rest"),
        (Problem::NoEvent, _) => tf!("Line {line}: fires the event {name}, which neither the game nor an enabled mod has, so nothing happens", line = f.line, name = &f.name),
    }
}

/// What the model is told is wrong, one sentence per distinct name. Not
/// translated: it's part of the prompt.
fn problems_for_model(findings: &[Finding]) -> Vec<String> {
    let mut counts: Vec<(&Finding, usize)> = Vec::new();
    for f in findings {
        match counts.iter_mut().find(|(c, _)| c.name == f.name && c.ctx == f.ctx && c.problem == f.problem) {
            Some((_, n)) => *n += 1,
            None => counts.push((f, 1)),
        }
    }
    counts
        .into_iter()
        .map(|(f, n)| {
            let (kind, other) = match f.ctx {
                Ctx::Effect => ("an effect", "a trigger"),
                Ctx::Trigger => ("a trigger", "an effect"),
            };
            let what = match f.problem {
                Problem::Bom => "the file starts with a byte-order mark".to_owned(),
                Problem::Unknown => format!("`{}` isn't {kind} the current game has", f.name),
                Problem::WrongKind => format!("`{}` is {other}, used where {kind} belongs", f.name),
                Problem::Elsewhere => format!("`{}` may come from another mod; leave it", f.name),
                Problem::Unsure => format!("`{}` isn't a setting this kind of block takes in the base game (it may be fine)", f.name),
                Problem::Capitalisation => format!("`{}` has the wrong capitalisation; the game's names are lowercase", f.name),
                Problem::NoEvent => format!(
                    "it fires the event `{}`, which neither the game nor any enabled mod defines, so nothing happens. Its namespace defines: {}. Fire the event that was meant if one clearly fits, otherwise remove the call",
                    f.name,
                    f.siblings.join(", ")
                ),
            };
            if n > 1 { format!("{what} (used {n} times)") } else { what }
        })
        .collect()
}

/// What the model gets for each problem: one entry per distinct problem in a
/// file and object, with every line it occurs on.
fn report_problems(roots: &[Option<PathBuf>], findings: &[Finding]) -> (Vec<ai::ReportProblem>, usize) {
    struct Group {
        file: String,
        object: Option<String>,
        problem: String,
        lines: Vec<usize>,
        code: Option<String>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut cache: HashMap<(usize, String), Option<Vec<String>>> = HashMap::new();
    for finding in findings {
        let object = finding.object.as_ref().map(|(category, key)| format!("{key} ({category})"));
        let problem = problem_text(finding);
        let index = match groups.iter().position(|g| g.file == finding.file && g.object == object && g.problem == problem) {
            Some(index) => index,
            None => {
                let code = line_of(roots, finding, &mut cache);
                groups.push(Group { file: finding.file.clone(), object, problem, lines: Vec::new(), code });
                groups.len() - 1
            }
        };
        let group = &mut groups[index];
        if !group.lines.contains(&finding.line) {
            if !group.lines.is_empty() {
                group.code = None;
            }
            group.lines.push(finding.line);
        }
    }
    const MOST: usize = 60;
    let more = groups.len().saturating_sub(MOST);
    groups.truncate(MOST);
    let mut problems: Vec<ai::ReportProblem> = groups
        .into_iter()
        .map(|g| {
            let mut lines = g.lines;
            lines.sort_unstable();
            ai::ReportProblem { file: g.file, lines, object: g.object, problem: g.problem, code: g.code }
        })
        .collect();
    problems.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.lines.first().cmp(&b.lines.first())));
    (problems, more)
}

/// What's wrong with a finding, in one sentence for the model.
fn problem_text(f: &Finding) -> String {
    match f.problem {
        Problem::Unknown => match f.ctx {
            Ctx::Effect => format!("`{}` isn't an effect this version of the game has", f.name),
            Ctx::Trigger => format!("`{}` isn't a trigger this version of the game has", f.name),
        },
        Problem::WrongKind => match f.ctx {
            Ctx::Effect => format!("`{}` is a trigger, used where an effect belongs", f.name),
            Ctx::Trigger => format!("`{}` is an effect, used where a trigger belongs", f.name),
        },
        Problem::Elsewhere => format!("`{}` looks like it comes from another mod, and no installed mod defines it", f.name),
        Problem::Unsure => format!("`{}` isn't a setting this kind of block takes in the base game, which may be fine", f.name),
        Problem::Capitalisation => format!("`{}` has the wrong capitalisation; the game's names are lowercase", f.name),
        Problem::Bom => "the file starts with a byte-order mark, which the game can't read".to_owned(),
        Problem::NoEvent => format!("it fires the event `{}`, which neither the game nor an enabled mod defines, so nothing happens", f.name),
    }
}

/// The line of the mod's file a finding is on, read once per file.
fn line_of(roots: &[Option<PathBuf>], finding: &Finding, cache: &mut HashMap<(usize, String), Option<Vec<String>>>) -> Option<String> {
    let lines = cache.entry((finding.mod_position, finding.file.clone())).or_insert_with(|| {
        let root = roots.get(finding.mod_position)?.as_ref()?;
        let text = std::fs::read(root.join(&finding.file)).ok()?;
        let text = String::from_utf8_lossy(&text);
        Some(text.trim_start_matches('\u{feff}').lines().map(str::to_owned).collect())
    });
    let line = lines.as_ref()?.get(finding.line.saturating_sub(1))?.trim();
    (!line.is_empty()).then(|| line.chars().take(200).collect())
}

/// The mod's declared version and the game version it supports, when its
/// descriptor is next to its files.
fn descriptor_versions(roots: &[Option<PathBuf>], position: usize) -> (Option<String>, Option<String>) {
    let text = roots.get(position).and_then(Option::as_ref).and_then(|root| std::fs::read_to_string(root.join("descriptor.mod")).ok());
    let Some(descriptor) = text.and_then(|text| drukhal_core::mods::Descriptor::parse(&text).ok()) else {
        return (None, None);
    };
    let non_empty = |value: String| (!value.trim().is_empty()).then_some(value);
    (non_empty(descriptor.version), non_empty(descriptor.supported_version))
}

/// The mod's copy of the object as it is on disk now.
fn read_mod_copy(data: &Data, object: &ObjectGroup) -> Option<String> {
    let root = data.roots.get(object.position)?.as_deref()?;
    let bytes = std::fs::read(root.join(&object.file)).ok()?;
    source::extract(&object.category, &object.key, String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(position: usize, name: &str, problem: Problem, object: Option<(&str, &str)>) -> Finding {
        Finding { mod_position: position, file: "common/x/a.txt".into(), line: 3, name: name.into(), ctx: Ctx::Effect, problem, object: object.map(|(c, k)| (c.to_owned(), k.to_owned())), unused: false, call: false, siblings: Vec::new() }
    }

    #[test]
    fn groups_by_mod_and_object_and_sorts_dead_mods_last() {
        let findings = vec![
            finding(1, "old_effect", Problem::Unknown, Some(("common/x", "a"))),
            finding(1, "typo", Problem::Capitalisation, Some(("common/x", "a"))),
            finding(0, "maybe", Problem::Unsure, None),
            finding(2, "other_mods_thing", Problem::Elsewhere, None),
        ];
        let groups = group(&findings);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].position, 1);
        assert_eq!(groups[0].objects[0].findings.len(), 2);
        assert_eq!(groups[1].position, 0, "only a loose finding");
        assert_eq!(groups[2].position, 2, "only probably-another-mod findings");
        assert!(groups[2].less.is_empty());
        assert_eq!(groups[2].elsewhere.len(), 1);
    }

    #[test]
    fn uncertain_findings_in_objects_are_moved_out() {
        let findings = vec![finding(0, "maybe", Problem::Unsure, Some(("common/x", "a")))];
        let groups = group(&findings);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].objects.is_empty());
        assert_eq!(groups[0].less.len(), 1);
        assert!(groups[0].reportable().is_empty());
    }

    #[test]
    fn reportable_leaves_out_dead_objects() {
        let mut f = finding(0, "gone", Problem::Unknown, Some(("common/x", "a")));
        f.unused = true;
        let group = ModGroup { position: 0, dead: vec![ObjectGroup { position: 0, category: "common/x".into(), key: "a".into(), file: f.file.clone(), findings: vec![f], unused: true }], ..Default::default() };
        assert!(group.reportable().is_empty());
    }
}
