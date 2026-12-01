//! In a Flatpak, a Steam install outside the home folder is invisible, so
//! the game can't be found. This explains the one-time permission that
//! fixes it.

use std::path::PathBuf;

use drukhal_core::paradox::steam;
use iced::widget::{button, column, container, mouse_area, opaque, row, space, stack, text};
use iced::{Background, Color, Element, Fill, Shadow, Task, Vector};

use crate::palette::Palette;
use crate::style::{MONO, c, ghost, pill, surface};

pub type Notice = Option<(String, bool)>;

struct Sheet {
    roots: Vec<PathBuf>,
    command: String,
}

#[derive(Default)]
pub struct State {
    sheet: Option<Sheet>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Copy,
    Close,
}

impl State {
    /// Opens the sheet when the Flatpak can't see where Steam really is.
    pub fn open(&mut self, home: &std::path::Path) {
        let roots = steam::unreachable_roots(home);
        if !roots.is_empty() {
            let command = steam::flatpak_override_command(drukhal_core::APP_ID, &roots);
            self.sheet = Some(Sheet { roots, command });
        }
    }

    pub fn is_open(&self) -> bool {
        self.sheet.is_some()
    }

    /// Closes the sheet, for Escape. Returns whether it was open.
    pub fn escape(&mut self) -> bool {
        self.sheet.take().is_some()
    }

    pub fn update(&mut self, message: Message) -> (Task<Message>, Notice) {
        match message {
            Message::Close => {
                self.sheet = None;
                (Task::none(), None)
            }
            Message::Copy => match &self.sheet {
                Some(sheet) => (iced::clipboard::write(sheet.command.clone()), Some((t!("Copied the command"), false))),
                None => (Task::none(), None),
            },
        }
    }

    pub fn overlay<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.sheet.as_ref()?;
        let paths = sheet.roots.iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join(&t!(" and "));
        let body = tf!(
            "Steam is installed at {paths}, outside your home folder, so DrukhalManager can't see it from its sandbox and can't find Stellaris. Run this once in a terminal, then restart DrukhalManager:",
            paths = paths
        );
        let command = container(text(sheet.command.as_str()).font(MONO).size(13))
            .padding(12)
            .width(Fill)
            .style(move |_| surface(p.container, p.on_window, 20.0));
        let actions = row![
            space().width(Fill),
            button(text(t!("Close")).size(14))
                .padding([10, 18])
                .on_press(Message::Close)
                .style(move |_, s| ghost(p.on_window, s)),
            button(text(t!("Copy Command")).size(14).color(c(p.on_accent)))
                .padding([10, 18])
                .on_press(Message::Copy)
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
        ]
        .spacing(8);
        let card = container(column![text(t!("Allow Access to Steam")).size(21), text(body).size(13), command, actions].spacing(14))
            .padding(24)
            .width(620)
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
        }))
        .on_press(Message::Close);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }
}
