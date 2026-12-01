//! Pieces the Conflicts tools share: the stand-in for an empty list, the
//! tinted banner a tool explains itself with, small notes, and a read-only
//! code pane with line numbers. Everything here is UI only; the tools in
//! `behind_view`, `order_check_view` and `script_check_view` use it.

use iced::widget::{column, container, row, scrollable, space, text};
use iced::{Background, Element, Fill};

use crate::palette::{Palette, Rgb};
use crate::style::{MONO, alpha, c, card as card_style, icon, icons, surface};

/// A tool with nothing to show yet, or nothing to do.
pub fn placeholder<'a, Message: 'a>(p: &'a Palette, title: String, about: String) -> Element<'a, Message> {
    container(column![text(title).size(20), text(about).size(13).color(c(p.muted))].spacing(8).max_width(720))
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| card_style(p))
        .into()
}

/// What a tool is for, tinted with `tone`.
pub fn banner<'a, Message: 'a>(p: &'a Palette, message: String, tone: Rgb) -> Element<'a, Message> {
    container(row![icon(icons::INFO, 20, tone), text(message).size(13)].spacing(12).align_y(iced::Center))
        .padding([14, 16])
        .width(Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(alpha(tone, 0.14))),
            ..surface(p.container, p.on_window, 28.0)
        })
        .into()
}

/// One line under a heading: a coloured bar and the message.
pub fn note<'a, Message: 'a>(p: &'a Palette, message: String, tone: Rgb) -> Element<'a, Message> {
    row![
        container(space()).width(3).height(28).style(move |_| surface(tone, tone, 2.0)),
        text(message).size(13).color(c(if tone == p.error { p.error } else { p.on_window })),
    ]
    .spacing(10)
    .align_y(iced::Center)
    .into()
}

/// A read-only script, with line numbers, scrolling both ways. `height` is
/// usually `Fill`; a narrower reference pane can pass a portion.
pub fn code_pane<'a, Message: 'a>(p: &'a Palette, title: String, subtitle: String, contents: &'a str, height: iced::Length) -> Element<'a, Message> {
    let lines = contents.lines().enumerate().map(|(n, line)| {
        row![
            text(format!("{:>4}", n + 1)).font(MONO).size(11).color(alpha(p.muted, 0.7)),
            text(line.replace('\t', "    "))
                .font(MONO)
                .size(12.5)
                .wrapping(iced::widget::text::Wrapping::None),
        ]
        .spacing(10)
        .into()
    });
    let body = scrollable(container(column(lines).spacing(2)).padding([8, 10]))
        .direction(scrollable::Direction::Both {
            vertical: scrollable::Scrollbar::default(),
            horizontal: scrollable::Scrollbar::default(),
        })
        .width(Fill)
        .height(Fill);
    container(
        column![
            column![text(title).size(14), text(subtitle).font(MONO).size(11).color(c(p.muted))].spacing(2),
            container(body).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 16.0)),
        ]
        .spacing(10),
    )
    .padding(16)
    .width(Fill)
    .height(height)
    .style(move |_| card_style(p))
    .into()
}

/// A card that holds one row of a list.
pub fn card<'a, Message: 'a>(p: &'a Palette, content: Element<'a, Message>) -> Element<'a, Message> {
    container(content)
        .padding([14, 20])
        .width(Fill)
        .style(move |_| surface(p.container, p.on_window, 28.0))
        .into()
}
