//! Material 3 styling over iced: colours from the desktop's palette,
//! pill buttons, tonal surfaces, chips and icons.

use crate::palette::{Palette, Rgb};
use iced::widget::{button, container, svg, text, text_input};
use iced::{Background, Border, Color, Element, Font, Shadow, Vector};

pub const SANS: Font = Font::with_name("Google Sans Flex");
pub const DISPLAY: Font = Font::with_name("DM Serif Display");
pub const TITLE: Font = Font::with_name("Audiowide");
/// Fira Code's file is a variable font whose default instance is Light,
/// and iced matches a named font's weight exactly, so ask for Light.
pub const MONO: Font = Font {
    weight: iced::font::Weight::Light,
    ..Font::with_name("Fira Code")
};

pub fn c(rgb: Rgb) -> Color {
    Color::from_rgb8(rgb.r, rgb.g, rgb.b)
}

pub fn alpha(rgb: Rgb, a: f32) -> Color {
    Color { a, ..c(rgb) }
}

pub fn surface(bg: Rgb, fg: Rgb, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(c(bg))),
        text_color: Some(c(fg)),
        border: Border {
            radius: radius.into(),
            ..Border::default()
        },
        ..container::Style::default()
    }
}

pub fn outlined(col: Rgb, radius: f32) -> container::Style {
    container::Style {
        border: Border {
            radius: radius.into(),
            width: 1.0,
            color: c(col),
        },
        ..container::Style::default()
    }
}

/// A pill button: hover and press add a state layer of the text colour.
pub fn pill(bg: Rgb, fg: Rgb, status: button::Status) -> button::Style {
    let layer = match status {
        button::Status::Hovered => 0.08,
        button::Status::Pressed => 0.12,
        _ => 0.0,
    };
    // Disabled: faded, as Material's 38% content on a 12% container.
    let (bg, text) = if status == button::Status::Disabled {
        (alpha(bg, 0.35), alpha(fg, 0.5))
    } else {
        (c(bg.mix(fg, layer)), c(fg))
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: text,
        border: Border {
            radius: 999.0.into(),
            ..Border::default()
        },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The same, with a transparent resting state, for quiet buttons.
pub fn ghost(fg: Rgb, status: button::Status) -> button::Style {
    let a = match status {
        button::Status::Hovered => 0.08,
        button::Status::Pressed => 0.12,
        _ => 0.0,
    };
    button::Style {
        background: Some(Background::Color(alpha(fg, a))),
        text_color: c(fg),
        border: Border {
            radius: 999.0.into(),
            ..Border::default()
        },
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn field(p: &Palette, radius: f32, focus_ring: bool) -> text_input::Style {
    text_input::Style {
        background: Background::Color(c(p.container)),
        border: Border {
            radius: radius.into(),
            width: if focus_ring { 2.0 } else { 0.0 },
            color: c(p.accent),
        },
        icon: c(p.muted),
        placeholder: c(p.muted),
        value: c(p.on_window),
        selection: c(p.secondary),
    }
}

/// The pill-shaped tray a segmented control sits in; pad it by 4.
pub fn segment_track(p: &Palette) -> container::Style {
    surface(p.container_low, p.on_window, 999.0)
}

/// One segment: the selected one is filled with `accent` (or `secondary` in a quieter group), the rest are transparent.
pub fn segment(p: &Palette, selected: bool, quiet: bool, status: button::Status) -> button::Style {
    match (selected, quiet) {
        (true, false) => pill(p.accent, p.on_accent, status),
        (true, true) => pill(p.secondary, p.on_window, status),
        (false, _) => ghost(p.on_window, status),
    }
}

/// A list row as a pill: tonal at rest, `secondary` when selected.
pub fn tile(p: &Palette, selected: bool) -> container::Style {
    surface(if selected { p.secondary } else { p.container_low }, p.on_window, 999.0)
}

/// A filter chip button: `secondary` when on, otherwise transparent with an outline.
pub fn filter_chip(p: &Palette, selected: bool, status: button::Status) -> button::Style {
    if selected {
        return pill(p.secondary, p.on_window, status);
    }
    button::Style {
        border: Border {
            radius: 999.0.into(),
            width: 1.0,
            color: c(p.outline),
        },
        ..ghost(p.on_window, status)
    }
}

pub fn info_chip<'a, M: 'a>(label: impl text::IntoFragment<'a>, p: &Palette) -> Element<'a, M> {
    let (bg, fg) = (p.container_high, p.muted);
    container(text(label).size(12).color(c(fg)))
        .padding([3, 10])
        .style(move |_| surface(bg, fg, 999.0))
        .into()
}

/// A bar that floats over the content, such as the bulk-action bar.
pub fn floating_bar(p: &Palette) -> container::Style {
    container::Style {
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
            offset: Vector::new(0.0, 10.0),
            blur_radius: 30.0,
        },
        ..surface(p.container_high, p.on_window, 999.0)
    }
}

/// A rounded pane.
pub fn card(p: &Palette) -> container::Style {
    surface(p.container_low, p.on_window, 28.0)
}

/// A rounded row or banner one tone above `card`.
pub fn panel(p: &Palette) -> container::Style {
    surface(p.container, p.on_window, 28.0)
}

/// A round badge, such as a load-order position.
pub fn badge(p: &Palette) -> container::Style {
    surface(p.container, p.muted, 999.0)
}

/// A pill search box; the accent ring only shows while it has focus.
pub fn search_field(p: &Palette, status: text_input::Status) -> text_input::Style {
    field(p, 999.0, matches!(status, text_input::Status::Focused { .. }))
}

/// The height of one line of 14px text, which `centered` pads around.
const LINE: f32 = 18.0;

/// Content centred vertically in a button of at least `height`: it pads rather than fixing the height, so wrapped or long translated labels grow the button instead of clipping.
pub fn centered<'a, M: 'a>(content: impl Into<Element<'a, M>>, height: f32) -> Element<'a, M> {
    container(content).padding([(height - LINE) / 2.0, 0.0]).into()
}

pub fn chip<'a, M: 'a>(label: impl text::IntoFragment<'a>, tone: Rgb) -> Element<'a, M> {
    container(text(label).size(11).color(c(tone)))
        .padding([3, 10])
        .style(move |_| outlined(tone, 999.0))
        .into()
}

pub fn filled_chip<'a, M: 'a>(label: impl text::IntoFragment<'a>, bg: Rgb, fg: Rgb) -> Element<'a, M> {
    container(text(label).size(11).color(c(fg)))
        .padding([3, 10])
        .style(move |_| surface(bg, fg, 999.0))
        .into()
}

pub fn icon<'a, M: 'a>(bytes: &'static [u8], size: u16, col: Rgb) -> Element<'a, M> {
    svg(svg::Handle::from_memory(bytes))
        .width(size as f32)
        .height(size as f32)
        .style(move |_, _| svg::Style { color: Some(c(col)) })
        .into()
}

/// The Material icons the app ships, by the name the GTK app uses.
pub mod icons {
    macro_rules! icons {
        ($($name:ident = $file:literal),* $(,)?) => {
            $(pub const $name: &[u8] = include_bytes!(concat!("../data/icons/material/", $file, "-symbolic.svg"));)*
        };
    }
    icons! {
        LIST = "view-list",
        COLLECTIONS = "io.github.dukko.DrukhalManager-collections",
        GAMES = "applications-games",
        WARNING = "dialog-warning",
        PLAY = "media-playback-start",
        DRAG = "list-drag-handle",
        INFO = "dialog-information",
        LINK = "adw-external-link",
        FOLDER = "document-open",
        UP = "go-up",
        DOWN_ARROW = "go-down",
        ADD = "list-add",
        HIDE = "view-conceal",
        REVEAL = "view-reveal",
        SEARCH = "edit-find",
        SETTINGS = "open-menu",
        PATCH = "package-x-generic",
        AI = "io.github.dukko.DrukhalManager-ai",
        OK = "emblem-ok",
        REFRESH = "view-refresh",
        NEXT = "go-next",
        PREVIOUS = "go-previous",
        SWAP = "document-edit",
        TRASH = "user-trash",
        SAVE = "document-save",
        TOOLS = "applications-science",
        BELL = "preferences-system-notifications",
    }
}
