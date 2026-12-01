//! The guided crash hunt: turns off part of the mods at a time, launches the
//! game, asks whether it crashed, and halves the suspects until the mod that
//! does it is found. It runs in a temporary collection and puts the player's
//! own back at the end.

use std::collections::HashMap;
use std::time::SystemTime;

use drukhal_core::mods::checks;
use drukhal_core::mods::crash_hunt::{Hunt, Step};
use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text};
use iced::{Background, Color, Element, Fill, Length, Shadow, Vector};

use crate::library::Library;
use crate::palette::Palette;
use crate::style::{c, ghost, icon, icons, pill, surface};

/// A hunt in progress. The hunt's numbers are positions in `ids`, so a
/// reload in between doesn't confuse it.
struct Running {
    hunt: Hunt,
    ids: Vec<String>,
    names: Vec<String>,
    /// The collection to go back to, and its load order.
    collection: String,
    mods: Vec<String>,
    /// The temporary collection's name.
    temporary: String,
}

#[derive(Debug, Clone)]
enum Phase {
    /// The explanation, before starting.
    Intro,
    /// A test is set up; launch it and come back.
    Test,
    /// The test session ended: did it crash?
    Ask { detected: bool },
    /// What the hunt found, or that it was stopped.
    Result { step: Option<Step>, culprit: Option<usize> },
}

pub struct State {
    visible: bool,
    phase: Phase,
    running: Option<Running>,
}

/// What the app should do after a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    None,
    /// Start the game with the test's mods and watch the session.
    LaunchTest {
        started: SystemTime,
    },
}

#[derive(Debug, Clone)]
pub enum Message {
    Open,
    Close,
    Start,
    LaunchTest,
    Yes,
    No,
    Stop,
    TurnOff,
    Workshop,
    Dismiss,
}

impl State {
    pub fn new() -> Self {
        Self {
            visible: false,
            phase: Phase::Intro,
            running: None,
        }
    }

    /// Whether a hunt is in progress.
    pub fn active(&self) -> bool {
        self.running.is_some()
    }

    /// Whether the dialog is on screen.
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Closes the dialog if Escape should. Returns whether it did.
    pub fn escape(&mut self) -> bool {
        if !self.visible {
            return false;
        }
        if self.running.is_some() && matches!(self.phase, Phase::Test | Phase::Ask { .. }) {
            // The hunt keeps going; the prompt comes back on its own.
            self.visible = false;
        } else {
            self.visible = false;
            self.phase = Phase::Intro;
        }
        true
    }

    pub fn open(&mut self) {
        self.visible = true;
        if self.running.is_none() {
            self.phase = Phase::Intro;
        }
    }

    pub fn update(&mut self, library: &mut Library, message: Message) -> (Effect, Option<(String, bool)>) {
        let mut effect = Effect::None;
        let mut notice = None;
        match message {
            Message::Open => self.open(),
            Message::Close => {
                // A hunt keeps running; the banner comes back with Open.
                if self.running.is_none() || matches!(self.phase, Phase::Intro | Phase::Result { .. }) {
                    self.visible = false;
                    if self.running.is_none() {
                        self.phase = Phase::Intro;
                    }
                }
            }
            Message::Dismiss => {
                self.visible = false;
                self.phase = Phase::Intro;
            }
            Message::Start => notice = self.begin(library),
            Message::LaunchTest => match self.launch_test(library) {
                Ok((started, message)) => {
                    effect = Effect::LaunchTest { started };
                    notice = (!message.is_empty()).then_some((message, false));
                }
                Err(e) => notice = Some((e, true)),
            },
            Message::Yes | Message::No => {
                let crashed = matches!(message, Message::Yes);
                if let (Some(running), true) = (self.running.as_mut(), matches!(self.phase, Phase::Ask { .. })) {
                    let step = running.hunt.answer(crashed);
                    notice = self.next_step(library, step);
                }
            }
            Message::Stop => notice = self.finish(library, None),
            Message::TurnOff => {
                if let Phase::Result { culprit: Some(index), .. } = self.phase
                    && index < library.state.mods.len()
                {
                    let name = library.display_name(index).to_owned();
                    library.state.set_enabled(index, false);
                    library.recheck();
                    notice = Some((tf!("Turned off {name}", name = name), false));
                }
                self.finish(library, None);
                self.visible = false;
            }
            Message::Workshop => {
                if let Phase::Result { culprit: Some(index), .. } = self.phase
                    && let Some(id) = library.state.mods.get(index).and_then(|m| m.descriptor.remote_file_id)
                {
                    notice = match drukhal_core::platform::open(&format!("https://steamcommunity.com/sharedfiles/filedetails/?id={id}")) {
                        Ok(()) => None,
                        Err(e) => Some((tf!("Could not open the Workshop page: {error}", error = e), true)),
                    };
                }
            }
        }
        (effect, notice)
    }

    fn begin(&mut self, library: &mut Library) -> Option<(String, bool)> {
        if library.game.is_none() {
            return Some((t!("Stellaris wasn't found, so it can't be launched for the tests"), true));
        }
        let count = library.state.enabled.len();
        if count == 0 {
            return Some((t!("No mods are enabled"), true));
        }
        if library.state.dirty
            && let Err(e) = library.save()
        {
            return Some((e, true));
        }
        // Mods the last error log blames are tested first.
        let blamed: Vec<String> = library
            .error_report()
            .groups
            .into_iter()
            .filter(|g| g.total() > 0)
            .filter_map(|g| g.mod_id)
            .collect();
        let (ids, names, needs, first) = {
            let state = &library.state;
            let position: HashMap<usize, usize> = state.enabled.iter().enumerate().map(|(p, &i)| (i, p)).collect();
            let ids: Vec<String> = state.enabled.iter().map(|&i| state.mods[i].id.clone()).collect();
            let names = state.enabled.iter().map(|&i| library.display_name(i).to_owned()).collect();
            let needs = state
                .enabled
                .iter()
                .enumerate()
                .map(|(p, &i)| {
                    (
                        p,
                        checks::dependencies_of(&state.mods, i)
                            .iter()
                            .filter_map(|d| position.get(d).copied())
                            .collect(),
                    )
                })
                .collect();
            let first: Vec<usize> = ids.iter().enumerate().filter(|(_, id)| blamed.contains(id)).map(|(p, _)| p).collect();
            (ids, names, needs, first)
        };
        let (collection, mods) = (library.collections.active.clone(), library.collections.active().mods.clone());
        let temporary = {
            let name = library.collections.add(&t!("Crash Hunt"), ids.clone());
            library.collections.active = name.clone();
            name
        };
        if let Err(e) = library.save_collections() {
            return Some((e, true));
        }
        let hunt = Hunt::new((0..ids.len()).collect(), needs, &first);
        let step = hunt.step();
        self.running = Some(Running {
            hunt,
            ids,
            names,
            collection,
            mods,
            temporary,
        });
        self.visible = true;
        self.next_step(library, step)
    }

    /// Sets up the next test, or ends the hunt with its result.
    fn next_step(&mut self, library: &mut Library, step: Step) -> Option<(String, bool)> {
        let Step::Test(on) = step else {
            return self.finish(library, Some(step));
        };
        let ids = {
            let Some(running) = &self.running else { return None };
            let ids: Vec<String> = on.iter().map(|&p| running.ids[p].clone()).collect();
            ids
        };
        library.state.set_enabled_ids(&ids);
        self.phase = Phase::Test;
        self.visible = true;
        match library.save() {
            Ok(message) => (!message.is_empty()).then_some((message, false)),
            Err(e) => Some((e, true)),
        }
    }

    /// Starts the game with the test's mods, returning when it was started.
    fn launch_test(&mut self, library: &mut Library) -> Result<(SystemTime, String), String> {
        if !matches!(self.phase, Phase::Test) {
            return Err(t!("There's no test to launch"));
        }
        if let Some(running) = &self.running {
            let on = match running.hunt.step() {
                Step::Test(on) => on,
                _ => return Err(t!("There's no test to launch")),
            };
            let ids: Vec<String> = on.iter().map(|&p| running.ids[p].clone()).collect();
            library.state.set_enabled_ids(&ids);
        }
        library.save()?;
        let started = SystemTime::now();
        library.launch(false)?;
        Ok((started, t!("Starting Stellaris…")))
    }

    /// After a test session: asks whether it crashed.
    pub fn ended(&mut self, crashed: bool) {
        if self.running.is_some() {
            self.phase = Phase::Ask { detected: crashed };
            self.visible = true;
        }
    }

    /// Puts the player's collection back, then shows what was found.
    fn finish(&mut self, library: &mut Library, result: Option<Step>) -> Option<(String, bool)> {
        let running = self.running.take()?;
        library.collections.active = running.collection.clone();
        library.collections.remove(&running.temporary);
        let _ = library.save_collections();
        library.state.set_enabled_ids(&running.mods);
        let _ = library.save();
        library.recheck();
        self.phase = match &result {
            None => Phase::Intro,
            Some(step) => {
                let culprit = match step {
                    Step::Found(p) => library.state.mods.iter().position(|m| m.id == running.ids[*p]),
                    _ => None,
                };
                Phase::Result {
                    step: Some(step.clone()),
                    culprit,
                }
            }
        };
        self.visible = result.is_some();
        match result {
            None => Some((t!("Stopped; your load order is back"), false)),
            Some(_) => None,
        }
    }

    /// The dialog over the whole window, while it's open.
    pub fn overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        self.dialog(library, p)
    }

    fn dialog<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let (heading, body, buttons): (String, String, Element<'a, Message>) = match &self.phase {
            Phase::Intro => {
                let count = library.state.enabled.len();
                let launches = Hunt::new((0..count.max(1)).collect(), HashMap::new(), &[]).estimate();
                let body = tf!(
                    "DrukhalManager turns off part of your {count} mods at a time. Each time, launch the game, do what made it crash, and say whether it crashed. That takes about {launches} launches.\n\nStart a new game for each test, or load a save you don't mind losing, and don't save: a save loaded with mods turned off can break. Mods that others need stay on with them. Your collection and load order come back at the end.",
                    count = count,
                    launches = launches
                );
                (
                    t!("Find the Crashing Mod"),
                    body,
                    row![
                        space().width(Fill),
                        button(text(t!("Cancel")).size(14))
                            .padding([10, 18])
                            .on_press(Message::Close)
                            .style(move |_, s| ghost(p.on_window, s)),
                        button(text(t!("Start")).size(14).color(c(p.on_accent)))
                            .padding([10, 18])
                            .on_press(Message::Start)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    ]
                    .spacing(8)
                    .into(),
                )
            }
            Phase::Test => {
                let (what, detail) = match &self.running {
                    Some(r) => {
                        let on = match r.hunt.step() {
                            Step::Test(on) => on,
                            _ => Vec::new(),
                        };
                        let what = if r.hunt.launches == 0 {
                            tf!("Test 1: all {count} mods, to see the crash happen", count = r.ids.len())
                        } else {
                            tf!(
                                "Test {number}: {on_count} of {total} mods on, {left} left to check",
                                number = r.hunt.launches + 1,
                                on_count = on.len(),
                                total = r.ids.len(),
                                left = tnf!("{count} suspect", "{count} suspects", count = r.hunt.suspects())
                            )
                        };
                        (
                            what,
                            tf!(
                                "Launch, try to make it crash, then quit. About {launches} more launches.",
                                launches = r.hunt.estimate()
                            ),
                        )
                    }
                    None => (String::new(), String::new()),
                };
                (
                    what,
                    detail,
                    row![
                        space().width(Fill),
                        button(text(t!("Stop looking")).size(14))
                            .padding([10, 18])
                            .on_press(Message::Stop)
                            .style(move |_, s| ghost(p.on_window, s)),
                        button(
                            row![icon(icons::PLAY, 16, p.on_accent), text(t!("Launch the test")).size(14).color(c(p.on_accent))]
                                .spacing(6)
                                .align_y(iced::Center)
                        )
                        .padding([10, 18])
                        .on_press(Message::LaunchTest)
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    ]
                    .spacing(8)
                    .into(),
                )
            }
            Phase::Ask { detected } => {
                let body = if *detected {
                    t!("Stellaris left a crash report, so it looks like it did.")
                } else {
                    t!("Answer “Yes” if it crashed, froze, or showed the problem you're looking for.")
                };
                (
                    t!("Did Stellaris Crash?"),
                    body.to_owned(),
                    row![
                        space().width(Fill),
                        button(text(t!("Stop looking")).size(14))
                            .padding([10, 18])
                            .on_press(Message::Stop)
                            .style(move |_, s| ghost(p.on_window, s)),
                        button(text(t!("No")).size(14))
                            .padding([10, 18])
                            .on_press(Message::No)
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        button(text(t!("Yes")).size(14).color(c(p.on_accent)))
                            .padding([10, 18])
                            .on_press(Message::Yes)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    ]
                    .spacing(8)
                    .into(),
                )
            }
            Phase::Result { step, culprit } => {
                let (heading, body) = match step {
                    Some(Step::Found(p)) => {
                        let name = self.running.as_ref().and_then(|r| r.names.get(*p)).cloned().unwrap_or_default();
                        (tf!("Found It: {name}", name = name.clone()), tf!("Stellaris crashed with “{name}” on and didn't without it. It may only crash together with another of your mods, but turning it off avoids the crash.\n\nYour load order is back as it was.", name = name))
                    }
                    Some(Step::Combination(left)) => {
                        let names = self.running.as_ref().map(|r| left.iter().map(|&p| format!("• {}", r.names[p])).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                        (t!("No Single Mod"), tf!("The crash takes several of these together, which can't be tested apart:\n{names}\n\nYour load order is back as it was.", names = names))
                    }
                    _ => (t!("It Didn't Crash"), t!("Stellaris didn't crash with all the mods on, so there was nothing to narrow down. Try again when the crash comes back.\n\nYour load order is back as it was.").to_owned()),
                };
                let mut buttons = row![space().width(Fill)].spacing(8);
                if let Some(index) = culprit {
                    if library.state.mods.get(*index).is_some_and(|m| m.descriptor.remote_file_id.is_some()) {
                        buttons = buttons.push(
                            button(text(t!("Workshop Page")).size(14))
                                .padding([10, 18])
                                .on_press(Message::Workshop)
                                .style(move |_, s| pill(p.container_high, p.on_window, s)),
                        );
                    }
                    buttons = buttons.push(
                        button(text(t!("Turn It Off")).size(14).color(c(p.on_accent)))
                            .padding([10, 18])
                            .on_press(Message::TurnOff)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                    );
                }
                buttons = buttons.push(
                    button(text(t!("Close")).size(14))
                        .padding([10, 18])
                        .on_press(Message::Dismiss)
                        .style(move |_, s| ghost(p.on_window, s)),
                );
                (heading, body, buttons.into())
            }
        };
        let card = container(
            column![
                text(heading).size(20),
                container(scrollable(text(body).size(13)).height(Length::Shrink)).max_height(260),
                buttons
            ]
            .spacing(14),
        )
        .padding(22)
        .width(640)
        .max_height(560)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, 28.0)
        });
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5))),
            ..Default::default()
        }));
        stack![scrim, container(opaque(card)).center(Fill)].into()
    }
}
