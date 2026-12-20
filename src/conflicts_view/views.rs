use super::*;
use crate::clausewitz_highlight::{self, ClausewitzHighlighter, ClausewitzSettings};
use iced::widget::{button, column, container, mouse_area, opaque, pin, row, scrollable, space, stack, text, text_editor, text_input, tooltip};

impl State {
    pub fn header_actions<'a>(&'a self, p: &'a Palette, tight: bool) -> Element<'a, Message> {
        let when = match (&self.analysis, self.scanning) {
            _ if tight => String::new(),
            (_, true) => t!("Scanning…"),
            (Some(a), false) => tf!("Scanned in {seconds} s", seconds = format!("{:.1}", a.seconds)),
            (None, false) => String::new(),
        };
        row![
            text(when).size(13).color(c(p.muted)),
            button(centered(
                text(if self.merging_simple { t!("Merging…") } else { t!("Merge simple ones") }).size(14),
                44.0
            ))
            .padding([0, 18])
            .on_press_maybe(
                (!self.scanning && !self.merging_simple && self.analysis.as_ref().is_some_and(|a| !a.simple.is_empty())).then_some(Message::MergeSimple)
            )
            .style(move |_, s| pill(p.accent, p.on_accent, s)),
            button(centered(
                row![icon(icons::REFRESH, 16, p.on_window), text(t!("Rescan")).size(14)]
                    .spacing(8)
                    .align_y(iced::Center),
                44.0
            ))
            .padding([0, 18])
            .on_press_maybe((!self.scanning).then_some(Message::Scan))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
            button(centered(
                row![icon(icons::HIDE, 16, p.on_window), text(t!("Rules…")).size(14)]
                    .spacing(8)
                    .align_y(iced::Center),
                44.0
            ))
            .padding([0, 18])
            .on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(12)
        .align_y(iced::Center)
        .into()
    }

    pub fn status_line(&self, library: &Library) -> String {
        match &self.analysis {
            Some(a) => {
                let standing = self.standings(library);
                let (total, done) = self.progress(&standing);
                tf!(
                    "{count} conflicts between {mods} mods · {done} done · {hidden} ignored",
                    count = total,
                    mods = a.names.len(),
                    done = done,
                    hidden = self.ignored.len()
                )
            }
            None => String::new(),
        }
    }

    pub fn view<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let main: Element<'a, Message> = match (self.view, &self.analysis) {
            (View::Behind, _) => self.behind.view(library, p).map(Message::Behind),
            (View::Order, _) => self.order.view(library, p).map(Message::Order),
            (View::Script, _) => self.script.view(library, p).map(Message::Script),
            (View::Lookup, _) => self.catalog.view(p).map(Message::Catalog),
            (View::Patches, _) => self.patches(library, p),
            (_, None) => {
                if self.scanning {
                    placeholder(
                        p,
                        t!("Scanning your mods…"),
                        t!("Reading every enabled mod's files. A big load order takes a minute the first time; later scans only read what changed."),
                    )
                } else {
                    container(
                        column![
                            text(t!("Not scanned yet")).size(20),
                            text(t!("Scan the load order to find where mods overwrite each other."))
                                .size(13)
                                .color(c(p.muted)),
                            button(centered(
                                row![icon(icons::REFRESH, 15, p.on_accent), text(t!("Scan Conflicts")).size(13).color(c(p.on_accent))]
                                    .spacing(6)
                                    .align_y(iced::Center),
                                36.0
                            ))
                            .padding([0, 16])
                            .on_press(Message::Scan)
                            .style(move |_, s| pill(p.accent, p.on_accent, s)),
                        ]
                        .spacing(12)
                        .max_width(560),
                    )
                    .padding(24)
                    .width(Fill)
                    .height(Fill)
                    .style(move |_| card(p))
                    .into()
                }
            }
            (View::Ignored, Some(_)) => self.ignored(library, p),
            (View::Queue, Some(a)) => row![self.queue_pane(library, p, a), self.detail(library, p, a)].spacing(10).into(),
        };
        // Encyclopedia is a dedicated top-level Activity Bar destination;
        // Conflicts tools use a compact horizontal sub-tab strip so we never
        // stack two vertical rails side by side.
        if self.view == View::Lookup {
            main
        } else {
            column![self.sub_tabs(library, p), container(main).height(Fill)].spacing(8).height(Fill).into()
        }
    }

    /// What the app draws over everything: the context menu, the ignore
    /// sheet, or a tool's own sheet.
    pub fn overlay<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        self.ignore_rules
            .overlay(p)
            .map(|element| element.map(Message::IgnoreRules))
            .or_else(|| self.smart_merge_sheet(p))
            .or_else(|| self.flip_order_sheet(p))
            .or_else(|| self.vanilla_fios_sheet(library, p))
            .or_else(|| self.ignore_sheet(p))
            .or_else(|| self.inline_sheet(p))
            .or_else(|| self.menu(p))
            .or_else(|| self.behind.overlay(p).map(|element| element.map(Message::Behind)))
            .or_else(|| self.script.overlay(p).map(|element| element.map(Message::Script)))
    }

    fn sub_tabs<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let outdated = outdated_count(&library.stale);
        let tab = |v: View, label: String, glyph: &'static [u8]| -> Element<'a, Message> {
            let selected = v == self.view;
            let fg = if selected { p.on_window } else { p.muted };
            let mut content = row![icon(glyph, 15, fg), text(label).size(12).color(c(fg))].spacing(6).align_y(iced::Center);
            if v == View::Patches && outdated > 0 {
                content = content.push(filled_chip(outdated.to_string(), p.warning, p.on_warning));
            }
            button(content)
                .padding([6, 12])
                .on_press(Message::View(v))
                .style(move |_, s| if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) })
                .into()
        };
        container(
            row![
                tab(View::Queue, t!("Queue"), icons::WARNING),
                tab(View::Patches, t!("Patch"), icons::PATCH),
                tab(View::Ignored, t!("Ignored"), icons::HIDE),
                tab(View::Behind, t!("Game changes"), icons::GAMES),
                tab(View::Order, t!("Order check"), icons::LIST),
                tab(View::Script, t!("Scripts"), icons::INFO),
            ]
            .spacing(4)
            .align_y(iced::Center)
            .wrap(),
        )
        .padding([4, 8])
        .width(Fill)
        .style(move |_| card(p))
        .into()
    }

    fn queue_pane<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        let standing = self.standings(library);
        let (total, done) = self.progress(&standing);
        let left = total.saturating_sub(done);
        if self.queue_collapsed {
            let expand = tooltip(
                button(container(icon(icons::NEXT, 16, p.on_window)).center(28))
                    .padding(0)
                    .on_press(Message::ToggleQueue)
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                container(text(t!("Expand queue (Ctrl+B)")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Right,
            );
            let count_color = if left > 0 { p.accent } else { p.success };
            let badge = container(text(left.to_string()).size(11).color(c(count_color)))
                .padding([3, 6])
                .style(move |_| surface(p.container_high, count_color, 999.0));
            return container(column![expand, badge].spacing(10).align_x(iced::Center))
                .width(44)
                .height(Fill)
                .padding([12, 6])
                .style(move |_| card(p))
                .into();
        }
        let progress = {
            let w = 248.0 * done as f32 / total.max(1) as f32;
            row![
                container(space()).width(w).height(8).style(move |_| surface(p.success, p.success, 4.0)),
                container(space())
                    .width(Fill)
                    .height(8)
                    .style(move |_| surface(p.container_high, p.container_high, 4.0))
            ]
            .spacing(2)
        };
        let filters = row(Filter::ALL.iter().map(|&f| {
            let on = f == self.filter;
            button(text(f.label()).size(12))
                .padding([6, 12])
                .on_press(Message::Filter(f))
                .style(move |_, s| filter_chip(p, on, s))
                .into()
        }))
        .spacing(4)
        .wrap();
        let status_of = |item: Item| standing.get(&item).copied().unwrap_or(Status::NeedsMerge);
        let (sections, done_items) = self.sections_by(&status_of);
        let mut list = column![].spacing(4);
        let mut budget = QUEUE_LIMIT;
        let mut more = 0;
        for (at, items) in &sections {
            if budget == 0 {
                more += items.len();
                continue;
            }
            let group = &self.groups[*at];
            list = list.push(self.group_heading(library, p, group, items.len()));
            if self.folder_menu.as_ref() == Some(&group.key) {
                list = list.push(self.folder_actions(library, p, group));
            }
            let shown = items.len().min(budget);
            budget -= shown;
            more += items.len() - shown;
            for &i in items.iter().take(shown) {
                let st = status_of(i);
                let stale_at = (st == Status::Stale).then(|| stale_index(library, self.analysis.as_deref(), i)).flatten();
                list = list.push(self.queue_row(p, i, st, stale_at));
            }
        }
        if more > 0 {
            list = list.push(
                container(
                    text(tnf!("{count} more; search to narrow them", "{count} more; search to narrow them", count = more))
                        .size(12)
                        .color(c(p.muted)),
                )
                .padding(10),
            );
        }
        if !done_items.is_empty() {
            let done_more = done_items.len().saturating_sub(QUEUE_LIMIT);
            let rows = column(done_items.iter().copied().take(QUEUE_LIMIT).map(|i| self.queue_row(p, i, Status::Done, None))).spacing(4);
            // The Done filter asks for these; elsewhere they stay folded away
            // at the bottom until opened.
            if self.filter != Filter::Done {
                list = list.push(self.done_header(p, done_items.len(), self.done_open));
                if self.done_open {
                    list = list.push(rows);
                }
            } else {
                list = list.push(rows);
            }
            if self.done_expanded() && done_more > 0 {
                list = list.push(
                    container(
                        text(tnf!(
                            "{count} more; search to narrow them",
                            "{count} more; search to narrow them",
                            count = done_more
                        ))
                        .size(12)
                        .color(c(p.muted)),
                    )
                    .padding(10),
                );
            }
        }
        let mut errors: Element<'a, Message> = space().into();
        if !a.report.errors.is_empty() || !a.report.skipped.is_empty() {
            errors = button(
                text(tf!(
                    "{files} files couldn't be read, {mods} mods were skipped",
                    files = a.report.errors.len(),
                    mods = a.report.skipped.len()
                ))
                .size(11)
                .color(c(p.warning)),
            )
            .padding([4, 8])
            .on_press(Message::OpenProblems)
            .style(move |_, s| ghost(p.warning, s))
            .into();
        }
        let collapse = tooltip(
            button(container(icon(icons::PREVIOUS, 14, p.muted)).center(26))
                .padding(0)
                .on_press(Message::ToggleQueue)
                .style(move |_, s| pill(p.container_high, p.on_window, s)),
            container(text(t!("Collapse queue (Ctrl+B)")).size(12))
                .padding([6, 10])
                .style(move |_| surface(p.container_high, p.on_window, 8.0)),
            tooltip::Position::Bottom,
        );
        container(
            column![
                row![
                    text(tnf!("{count} conflict", "{count} conflicts", count = total)).size(18),
                    space().width(Fill),
                    text(tnf!("{count} mod", "{count} mods", count = a.names.len())).size(11).color(c(p.muted)),
                    collapse,
                ]
                .spacing(6)
                .align_y(iced::Center),
                progress,
                text(tf!("{done} done · {left} to go", done = done, left = left)).size(11).color(c(p.muted)),
                errors,
                self.outdated_banner(library, p),
                self.changed_ignored_banner(&standing, p),
                self.vanilla_fios_banner(library, a, p),
                text_input(&t!("Search objects and files"), &self.search)
                    .id(search_id())
                    .on_input(Message::Search)
                    .size(13)
                    .padding([10, 14])
                    .style(move |_, s| search_field(p, s)),
                self.mod_picker_view(p),
                filters,
                scrollable(list).height(Fill),
                self.ignored_toggle(p),
            ]
            .spacing(8),
        )
        .width(280)
        .height(Fill)
        .padding(12)
        .style(move |_| card(p))
        .into()
    }

    /// The searchable "Filter by Mod" picker, when there are mods to pick
    /// between. Its list starts with All Mods, which clears the filter.
    fn mod_picker_view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        if self.mod_picker.options().is_empty() {
            return space().into();
        }
        let selected = self
            .mod_filter
            .as_deref()
            .and_then(|id| self.mod_picker.options().iter().find(|choice| choice.id.as_deref() == Some(id)));
        iced::widget::combo_box(&self.mod_picker, &t!("Filter by Mod"), selected, Message::PickMod)
            .size(14)
            .padding([13, 16])
            .input_style(move |_, s| search_field(p, s))
            .width(Fill)
            .into()
    }

    fn done_header<'a>(&self, p: &'a Palette, count: usize, open: bool) -> Element<'a, Message> {
        let glyph = if open { icons::DOWN_ARROW } else { icons::NEXT };
        button(
            row![
                icon(glyph, 14, p.muted),
                text(tf!("Done · {count}", count = count)).size(13).color(c(p.muted)),
                space().width(Fill),
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([8, 12])
        .on_press(Message::ToggleDone)
        .style(move |_, s| ghost(p.on_window, s))
        .into()
    }

    /// A folder's heading in the queue, with the count of what is listed
    /// under it and the button for its actions; right-clicking it opens them too.
    fn group_heading<'a>(&'a self, library: &'a Library, p: &'a Palette, group: &'a Group, count: usize) -> Element<'a, Message> {
        let open = self.folder_menu.as_ref() == Some(&group.key);
        let ignored = library.settings.ignored.contains(&group.key);
        let actions = button(icon(icons::SETTINGS, 16, if open { p.on_window } else { p.muted }))
            .padding([4, 8])
            .on_press(Message::FolderMenu(group.key.clone()))
            .style(move |_, s| if open { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) });
        let heading = row![
            text(group.title.as_str())
                .size(12)
                .color(c(p.muted))
                .width(Fill)
                .wrapping(text::Wrapping::Glyph),
            if ignored { chip(t!("ignored"), p.muted) } else { space().into() },
            text(count.to_string()).size(12).color(c(p.muted)),
            actions,
        ]
        .spacing(8)
        .align_y(iced::Center);
        mouse_area(container(heading).padding([10, 16]))
            .on_right_press(Message::FolderMenu(group.key.clone()))
            .into()
    }

    /// What a folder heading offers: ignoring the whole folder, or making a
    /// rule for the conflicts of its folder that a mod wins.
    fn folder_actions<'a>(&'a self, library: &'a Library, p: &'a Palette, group: &'a Group) -> Element<'a, Message> {
        let ignored = library.settings.ignored.contains(&group.key);
        let mut actions = row![
            button(
                row![
                    icon(if ignored { icons::REVEAL } else { icons::HIDE }, 14, p.on_window),
                    text(if ignored { t!("Stop Ignoring Folder") } else { t!("Ignore Folder") }).size(12)
                ]
                .spacing(6)
                .align_y(iced::Center)
            )
            .padding([6, 10])
            .on_press(Message::ToggleFolderIgnored(group.key.clone()))
            .style(move |_, s| pill(p.container_high, p.on_window, s)),
        ]
        .spacing(6);
        let analysis = self.analysis.as_ref();
        let mergeable = group.items.iter().any(|item| match item {
            Item::Object(_) => true,
            Item::File(i) => analysis.is_some_and(|a| drukhal_core::merge::file_merge::mergeable(&a.report.files[*i].path)),
        });
        if mergeable {
            let items: Vec<Item> = group.items.iter().copied().filter(|item| !self.ignored.contains_key(item)).collect();
            let open = (!items.is_empty() && !self.merge_all_busy).then(|| Message::MergeAll {
                title: group.title.clone(),
                items,
            });
            actions = actions.push(
                button(text(t!("Merge All with AI…")).size(12))
                    .padding([6, 10])
                    .on_press_maybe(open)
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        if let Some(folder) = &group.folder {
            let position = self
                .mod_filter
                .as_deref()
                .and_then(|id| self.analysis.as_ref()?.ids.iter().position(|m| m == id));
            let label = match position.and_then(|m| self.analysis.as_ref()?.names.get(m)) {
                Some(name) => tf!("Ignore Where {mod_name} Wins…", mod_name = name.as_str()),
                None => t!("Ignore Where a Mod Wins…"),
            };
            actions = actions.push(
                button(text(label).size(12))
                    .padding([6, 10])
                    .on_press(Message::OpenRuleBuilder {
                        folder: Some(folder.clone()),
                        position,
                    })
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
            );
        }
        container(actions.wrap()).padding([2, 16]).into()
    }

    /// The queue's note about merges whose mods changed since, which leads
    /// to the Patch page where they are settled.
    fn outdated_banner<'a>(&self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let count = outdated_count(&library.stale);
        if count == 0 {
            return space().into();
        }
        button(
            row![
                icon(icons::WARNING, 14, p.warning),
                text(tnf!("{count} outdated merge", "{count} outdated merges", count = count))
                    .size(12)
                    .width(Fill),
                text(t!("Review")).size(12).color(c(p.muted))
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([6, 10])
        .on_press(Message::View(View::Patches))
        .style(move |_, s| pill(p.container_high, p.on_window, s))
        .into()
    }

    /// The queue's note about previously ignored conflicts touched by a mod
    /// update, jumping to them on click.
    fn changed_ignored_banner<'a>(&self, standing: &HashMap<Item, Status>, p: &'a Palette) -> Element<'a, Message> {
        let count = self
            .changed_ignored
            .keys()
            .filter(|item| standing.get(item).copied() == Some(Status::Changed))
            .count();
        if count == 0 {
            return space().into();
        }
        button(
            row![
                icon(icons::WARNING, 14, p.warning),
                text(tnf!("{count} ignored conflict updated", "{count} ignored conflicts updated", count = count))
                    .size(12)
                    .width(Fill),
                text(t!("Review")).size(12).color(c(p.muted))
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([6, 10])
        .on_press(Message::NextChangedIgnored)
        .style(move |_, s| pill(p.container_high, p.on_window, s))
        .into()
    }

    fn vanilla_fios_banner<'a>(&self, library: &'a Library, a: &'a Analysis, p: &'a Palette) -> Element<'a, Message> {
        let count = a.vanilla_fios.iter().filter(|item| !library.merged(&item.category, &item.key)).count();
        if count == 0 {
            return space().into();
        }
        button(
            row![
                icon(icons::WARNING, 14, p.warning),
                text(tnf!(
                    "{count} mod object loses to vanilla (first-file rule)",
                    "{count} mod objects lose to vanilla (first-file rule)",
                    count = count
                ))
                .size(12)
                .color(c(p.warning))
                .width(Fill),
                text(t!("Inspect")).size(12).color(c(p.warning)),
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([6, 10])
        .on_press(Message::OpenVanillaFios)
        .style(move |_, s| pill(p.container.mix(p.warning, 0.16), p.warning, s))
        .into()
    }

    /// The queue's Show Ignored switch, with how many conflicts are ignored.
    fn ignored_toggle<'a>(&self, p: &'a Palette) -> Element<'a, Message> {
        if self.ignored.is_empty() && !self.show_ignored {
            return space().into();
        }
        button(
            row![
                icon(if self.show_ignored { icons::REVEAL } else { icons::HIDE }, 14, p.muted),
                text(if self.show_ignored {
                    t!("Hide ignored")
                } else {
                    tnf!("Show {count} ignored", "Show {count} ignored", count = self.ignored.len())
                })
                .size(12)
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .padding([6, 10])
        .on_press(Message::ToggleShowIgnored)
        .style(move |_, s| pill(p.container_high, p.on_window, s))
        .into()
    }

    fn queue_row<'a>(&'a self, p: &'a Palette, item: Item, status: Status, stale_at: Option<usize>) -> Element<'a, Message> {
        let selected = self.selected == Some(item);
        let (label, _) = status_look(p, status);
        let edited = selected && self.merged.is_some();
        let analysis = self.analysis.as_deref();
        let title = match (item, analysis) {
            (Item::Object(i), Some(a)) => a.report.objects[i].key.as_str(),
            (Item::File(i), Some(a)) => file_name(&a.report.files[i].path),
            _ => "",
        };
        let row_label = self.labels.get(&item);
        let subtitle = row_label.map_or_else(String::new, |l| subtitle(l, status, self.ignored.get(&item).copied()));
        let warn: Element<'a, Message> = if matches!(status, Status::Stale | Status::Changed) {
            icon(icons::WARNING, 16, p.warning)
        } else {
            space().into()
        };
        let badge = if edited {
            filled_chip(t!("Editing"), p.accent, p.on_accent)
        } else {
            match status {
                Status::NeedsMerge | Status::Stale | Status::Changed => filled_chip(label, p.warning, p.on_warning),
                Status::Done => filled_chip(label, p.container.mix(p.success, 0.25), p.success),
                _ => filled_chip(label, p.container_high, p.muted),
            }
        };
        let content = row![
            column![
                text(truncate_chars(title, 26)).font(MONO).size(12.5).wrapping(text::Wrapping::None),
                text(truncate_chars(&subtitle, 34)).size(11).color(c(p.muted)).wrapping(text::Wrapping::None)
            ]
            .spacing(2)
            .width(Fill),
            warn,
            badge,
        ]
        .spacing(8)
        .align_y(iced::Center);
        let main = button(content)
            .width(Fill)
            .padding(iced::Padding {
                top: 8.0,
                right: 12.0,
                bottom: 8.0,
                left: 16.0,
            })
            .on_press(Message::Select(item))
            .style(move |_, s| if selected { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) });
        let main: Element<'a, Message> = match row_label {
            Some(l) => tooltip(
                main,
                container(text(l.hover.as_str()).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            )
            .into(),
            None => main.into(),
        };
        if status == Status::Stale
            && let Some(at) = stale_at
        {
            let keep = tooltip(
                button(text(t!("Keep")).size(12))
                    .padding([6, 10])
                    .on_press(Message::KeepMerge(at))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                container(text(t!("Keep the existing merge as is and mark it up to date")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            );
            return row![main, keep].spacing(6).align_y(iced::Center).into();
        }
        if status == Status::Changed {
            let reignore = tooltip(
                button(text(t!("Ignore")).size(12))
                    .padding([6, 10])
                    .on_press(Message::Reignore(item))
                    .style(move |_, s| pill(p.container_high, p.on_window, s)),
                container(text(t!("Ignore this conflict again until a mod updates it")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            );
            return row![main, reignore].spacing(6).align_y(iced::Center).into();
        }
        if status != Status::Ignored {
            return main;
        }
        let action = self.ignored.get(&item).copied().map(stop_ignoring);
        let stop = button(
            text(if action == Some(StopIgnoring::EditRules) {
                t!("Rules…")
            } else {
                t!("Stop ignoring")
            })
            .size(12),
        )
        .padding([6, 10])
        .on_press_maybe((action != Some(StopIgnoring::UseFolderHeading)).then_some(Message::StopIgnoring(item)))
        .style(move |_, s| pill(p.container_high, p.on_window, s));
        let stop: Element<'a, Message> = if action == Some(StopIgnoring::UseFolderHeading) {
            tooltip(
                stop,
                container(text(t!("Its whole folder is ignored. Use Stop Ignoring Folder on the folder's heading.")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Left,
            )
            .into()
        } else {
            stop.into()
        };
        row![main, stop].spacing(6).align_y(iced::Center).into()
    }

    fn detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        if self.celebrating(library) {
            return self.celebration(library, p, a);
        }
        match self.selected {
            None => placeholder(p, t!("Nothing left to resolve"), t!("Every conflict here is merged or ignored.")),
            Some(Item::File(i)) if !drukhal_core::merge::file_merge::mergeable(&a.report.files[i].path) => {
                self.file_detail(library, p, a, Item::File(i), &a.report.files[i])
            }
            Some(item) => self.object_detail(library, p, a, item),
        }
    }

    fn celebration<'a>(&'a self, library: &Library, p: &'a Palette, a: &'a Analysis) -> Element<'a, Message> {
        let (total, _) = self.progress(&self.standings(library));
        let summary = tf!(
            "{conflicts} resolved across {mods}",
            conflicts = tnf!("{count} conflict", "{count} conflicts", count = total),
            mods = tnf!("{count} mod", "{count} mods", count = a.names.len())
        );
        let another = button(text(t!("Another one")).size(13))
            .padding([8, 16])
            .on_press(Message::NextMeme)
            .style(move |_, s| pill(p.container_high, p.on_window, s));
        container(
            column![
                icon(icons::OK, 56, p.success),
                text(t!("Not a single conflict left")).font(DISPLAY).size(36),
                text(memes()[self.meme % MEME_COUNT].clone()).size(16).color(c(p.muted)).align_x(iced::Center),
                another,
                text(summary).size(12).color(c(p.muted)),
            ]
            .spacing(16)
            .align_x(iced::Center)
            .max_width(560),
        )
        .center(Fill)
        .padding(20)
        .style(move |_| card(p))
        .into()
    }

    fn file_detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis, item: Item, f: &'a FileConflict) -> Element<'a, Message> {
        let last = f.mods.last().copied();
        let rows = column(f.mods.iter().map(|&m| {
            let wins = Some(m) == last;
            let badge: Element<'a, Message> = if wins {
                filled_chip(t!("In game if ignored"), p.accent, p.on_accent)
            } else {
                space().into()
            };
            let flip_btn: Element<'a, Message> = if let Some(winner) = last
                && !wins
            {
                button(text(t!("Flip Order…")).size(12))
                    .padding([8, 12])
                    .on_press(Message::OpenFlipOrder {
                        path: f.path.clone(),
                        mover_pos: m,
                        anchor_pos: winner,
                    })
                    .style(move |_, s| ghost(p.on_window, s))
                    .into()
            } else {
                space().width(0).into()
            };
            container(
                row![
                    text(format!("#{}", m + 1)).font(MONO).size(12).color(c(p.muted)),
                    text(a.names[m].as_str()).size(15).width(Fill),
                    badge,
                    flip_btn,
                    button(text(tf!("Keep {name}'s", name = short(&a.names[m]))).size(13))
                        .padding([8, 14])
                        .on_press_maybe(a.roots[m].is_some().then_some(Message::KeepFile(m)))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(12)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| container::Style {
                border: Border {
                    radius: 28.0.into(),
                    width: if wins { 2.0 } else { 0.0 },
                    color: c(p.accent),
                },
                ..card(p)
            })
            .into()
        }))
        .spacing(8);
        let done = library.merged_file(&f.path);
        let copies: Element<'a, Message> = match (&self.images, images::is_image(&f.path)) {
            (Some(copies), true) if copies.readable() >= 2 => self.image_pair(p, f, copies),
            (Some(_), true) => column![
                warning_banner(
                    p,
                    t!("Fewer than two copies of this image could be read, so there is nothing to show side by side.")
                ),
                scrollable(rows).height(Fill)
            ]
            .spacing(12)
            .into(),
            (None, true) => placeholder(p, t!("Reading the images…"), String::new()),
            _ => scrollable(rows).height(Fill).into(),
        };
        let folder = scan::file_folder(&f.path);
        let file_name = text(f.path.rsplit('/').next().unwrap_or(&f.path))
            .font(MONO)
            .size(15)
            .wrapping(text::Wrapping::Glyph)
            .width(Fill);
        let heading: Element<'a, Message> = if folder.is_empty() {
            file_name.into()
        } else {
            column![
                text(folder).font(MONO).size(12).color(c(p.muted)).wrapping(text::Wrapping::Glyph).width(Fill),
                file_name
            ]
            .spacing(2)
            .width(Fill)
            .into()
        };
        let mut body = column![
            row![heading, info_chip(tnf!("{count} mod", "{count} mods", count = f.mods.len()), p)]
                .spacing(10)
                .align_y(iced::Center)
                .width(Fill)
                .padding([0, 8]),
            banner(
                p,
                if done {
                    t!("The merged patch ships its own copy of this file.")
                } else {
                    t!("Several mods ship this file; the game loads only the copy from the mod that loads last. Keeping one copies it into the merged patch.")
                }
            ),
        ]
        .spacing(12)
        .width(Fill);
        let changed = (!done).then(|| self.changed_ignored.get(&item)).flatten();
        if let Some(reasons) = changed {
            body = body.push(warning_banner(
                p,
                tf!(
                    "Previously ignored, but changed since: {reasons}. Review it, keep a copy, or ignore it again.",
                    reasons = reasons.join("; ")
                ),
            ));
        }
        let mut bar = row![self.ignore_button(p)].spacing(8).align_y(iced::Center);
        if changed.is_some() {
            bar = bar.push(
                button(centered(text(t!("Ignore again")).size(14), 40.0))
                    .padding([0, 16])
                    .on_press(Message::Reignore(item))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            );
        }
        body.push(copies)
            .push(container(container(bar).padding(6).style(move |_| floating_bar(p))).center_x(Fill))
            .into()
    }

    /// Two copies of an image side by side, with the buttons that pick which
    /// two, and to keep either.
    fn image_pair<'a>(&'a self, p: &'a Palette, f: &'a FileConflict, copies: &'a images::Copies) -> Element<'a, Message> {
        let last = copies.copies.len() - 1;
        let right = self.image_right.clamp(1, last);
        let left = right - 1;
        let winner = f.mods.last().copied();
        let picks = row(copies.copies.iter().enumerate().map(|(i, copy)| {
            let on = i == left || i == right;
            button(text(copy.label.as_str()).size(13))
                .padding([9, 16])
                .on_press(Message::ImageRight(i.max(1)))
                .style(move |_, s| filter_chip(p, on, s))
                .into()
        }))
        .spacing(6);
        let card = |i: usize| -> Element<'a, Message> {
            let copy = &copies.copies[i];
            let wins = copy.position.is_some() && copy.position == winner;
            let badge: Element<'a, Message> = if wins {
                filled_chip(t!("In game if ignored"), p.accent, p.on_accent)
            } else {
                space().into()
            };
            let shown: Element<'a, Message> = match &copy.picture {
                Ok(picture) => column![
                    container(
                        iced::widget::image(picture.handle.clone())
                            .content_fit(iced::ContentFit::ScaleDown)
                            .width(Fill)
                            .height(Fill)
                    )
                    .center(Fill),
                    text(format!("{} × {} · {}", picture.width, picture.height, images::size_label(picture.bytes)))
                        .size(12)
                        .color(c(p.muted)),
                ]
                .spacing(8)
                .align_x(iced::Center)
                .height(Fill)
                .into(),
                Err(reason) => container(text(reason.as_str()).size(14).color(c(p.muted))).center(Fill).into(),
            };
            let keep: Element<'a, Message> = match copy.position {
                Some(position) if !wins => button(text(tf!("Keep {name}'s", name = short(&copy.label))).size(13))
                    .padding([8, 14])
                    .on_press_maybe(copy.picture.is_ok().then_some(Message::KeepFile(position)))
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into(),
                _ => space().into(),
            };
            container(
                column![
                    row![
                        column![text(copy.label.as_str()).size(15), text(f.path.as_str()).font(MONO).size(11).color(c(p.muted))]
                            .spacing(2)
                            .width(Fill),
                        badge
                    ]
                    .spacing(10)
                    .align_y(iced::Center),
                    container(shown).width(Fill).height(Fill).style(move |_| surface(p.window, p.on_window, 20.0)),
                    keep,
                ]
                .spacing(10)
                .align_x(iced::Center),
            )
            .padding(16)
            .width(Length::FillPortion(1))
            .height(Fill)
            .style(move |_| container::Style {
                border: Border {
                    radius: 28.0.into(),
                    width: if wins { 2.0 } else { 0.0 },
                    color: c(p.accent),
                },
                ..card(p)
            })
            .into()
        };
        let mut body = column![scrollable(picks).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::default()))]
            .spacing(10)
            .height(Fill);
        if copies.identical(left, right) {
            body = body.push(banner(p, t!("These two copies are identical.")));
        }
        body.push(row![card(left), card(right)].spacing(12).height(Fill)).into()
    }

    /// Opens the merge tool chosen in Preferences on two of these versions.
    fn merge_tool_button<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let label = if self.tool_running {
            t!("Waiting for merge tool…")
        } else {
            t!("Merge Tool…")
        };
        button(centered(
            row![icon(icons::TOOLS, 16, p.on_window), text(label).size(14)].spacing(6).align_y(iced::Center),
            40.0,
        ))
        .padding([0, 14])
        .on_press_maybe((!self.tool_running && self.versions.is_some()).then_some(Message::MergeTool))
        .style(move |_, s| pill(p.secondary, p.on_window, s))
        .into()
    }

    /// An object's, or a text file's, versions and the merge being built.
    fn rejection_details_view<'a>(&'a self, p: &'a Palette, rejection: &'a Rejection) -> Element<'a, Message> {
        let label = if self.rejection_details { t!("Hide details") } else { t!("Details") };
        let caret = if self.rejection_details { icons::DOWN_ARROW } else { icons::NEXT };
        let mut body = column![
            button(row![icon(caret, 14, p.muted), text(label).size(12)].spacing(8).align_y(iced::Center))
                .padding([6, 10])
                .on_press(Message::ToggleRejectionDetails)
                .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(6);
        if self.rejection_details {
            body = body.push(
                container(
                    scrollable(text(rejection.details.as_str()).size(12).font(MONO).color(c(p.muted)).width(Fill))
                        .height(Length::Shrink)
                        .width(Fill),
                )
                .max_height(180)
                .padding([8, 10])
                .width(Fill)
                .style(move |_| surface(p.window, p.on_window, 12.0)),
            );
        }
        container(body).padding([4, 12]).width(Fill).style(move |_| card(p)).into()
    }

    /// The collapsible reasoning panel. Collapsed it previews the latest
    /// thought; expanded it follows the stream as it arrives.
    fn reasoning_pane<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let progress = &self.ai_progress;
        if self.ai.is_none() && progress.thinking.is_empty() && progress.output.is_empty() {
            return None;
        }
        let running = matches!(self.ai, Some(Ai::Running));
        let latest = progress.latest();
        let title = if running {
            if progress.thinking.is_empty() {
                t!("Waiting for the model…")
            } else {
                tf!("Thinking: {thought}", thought = latest.as_str())
            }
        } else if progress.output.is_empty() {
            tnf!("Reasoning ({count} word)", "Reasoning ({count} words)", count = progress.words())
        } else {
            t!("AI merge finished")
        };
        let caret = if progress.expanded { icons::DOWN_ARROW } else { icons::NEXT };
        let mut head = row![
            button(
                row![
                    icon(caret, 14, p.muted),
                    text(title).size(12).width(Fill).wrapping(iced::widget::text::Wrapping::None)
                ]
                .spacing(8)
                .align_y(iced::Center)
            )
            .padding([8, 10])
            .on_press(Message::ToggleAiReasoning)
            .style(move |_, s| ghost(p.on_window, s)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        if running {
            head = head.push(
                button(text(t!("Stop")).size(12).color(c(p.on_warning)))
                    .padding([6, 12])
                    .on_press(Message::AiStop)
                    .style(move |_, s| pill(p.warning, p.on_warning, s)),
            );
        }
        let mut body = column![head].spacing(6);
        if progress.expanded {
            let mut view = column![text(progress.thinking.as_str()).size(12).color(c(p.muted))].spacing(8);
            if !progress.output.is_empty() {
                view = view.push(
                    column![
                        text(t!("The model's answer")).size(12),
                        text(readable_answer(&progress.output)).size(12).font(MONO)
                    ]
                    .spacing(4),
                );
            }
            body = body.push(
                container(
                    scrollable(view)
                        .id(reasoning_id())
                        .on_scroll(|viewport| {
                            Message::ReasoningScrolled(at_end(viewport.absolute_offset().y, viewport.bounds().height, viewport.content_bounds().height))
                        })
                        .height(180)
                        .width(Fill),
                )
                .padding([8, 10])
                .width(Fill)
                .style(move |_| surface(p.window, p.on_window, 12.0)),
            );
        } else if running && progress.thinking.is_empty() {
            body = body.push(text(t!("What the model is thinking will appear here.")).size(11).color(c(p.muted)));
        }
        Some(container(body).padding([8, 12]).width(Fill).style(move |_| card(p)).into())
    }

    fn object_detail<'a>(&'a self, library: &'a Library, p: &'a Palette, a: &'a Analysis, item: Item) -> Element<'a, Message> {
        let (place, title) = match item {
            Item::Object(i) => (a.report.objects[i].category.clone(), a.report.objects[i].key.clone()),
            Item::File(i) => {
                let path = &a.report.files[i].path;
                (scan::file_folder(path).to_owned(), path.rsplit('/').next().unwrap_or(path).to_owned())
            }
        };
        let category = match item {
            Item::Object(i) => a.report.objects[i].category.clone(),
            Item::File(i) => drukhal_core::merge::file_merge::category(&a.report.files[i].path),
        };
        let step = |label: String, glyph: &'static [u8], by: isize| {
            button(centered(
                row![icon(glyph, 16, p.on_window), text(label).size(12)].spacing(6).align_y(iced::Center),
                32.0,
            ))
            .padding([0, 12])
            .on_press(Message::Step(by))
            .style(move |_, s| pill(p.container_high, p.on_window, s))
        };
        let has_vanilla = self.versions.as_ref().is_some_and(|v| v.vanilla.is_some());
        let mode_button = |label: String, mode: Compare| {
            let on = self.compare == mode;
            let enabled = mode == Compare::Merge || has_vanilla;
            button(centered(text(label).size(12).color(c(if enabled { p.on_window } else { p.outline })), 30.0))
                .padding([0, 12])
                .on_press_maybe(enabled.then_some(Message::Compare(mode)))
                .style(move |_, s| segment(p, on, true, s))
        };
        let compare = row![
            text(t!("Compare with")).size(12).color(c(p.muted)),
            container(row![mode_button(t!("the merge"), Compare::Merge), mode_button(t!("the base game"), Compare::Base)].spacing(4))
                .padding(3)
                .style(move |_| segment_track(p)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let option = |label: String, tip: String, on: bool, message: Message| {
            let toggle = button(centered(text(label).size(12), 30.0))
                .padding([0, 12])
                .on_press(message)
                .style(move |_, s| segment(p, on, true, s));
            tooltip(
                toggle,
                container(text(tip).size(12))
                    .padding([6, 10])
                    .max_width(320)
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            )
        };
        let options = container(
            row![
                option(
                    t!("Changed Lines Only"),
                    t!("Fold runs of lines that are the same in both, keeping a few around each difference. Click a fold to open it"),
                    self.fold,
                    Message::ToggleFold
                ),
                option(
                    t!("Ignore Spacing"),
                    t!("Don't count lines that only differ in spacing or indentation"),
                    self.ignore_spacing,
                    Message::ToggleIgnoreSpacing
                ),
            ]
            .spacing(4)
            .align_y(iced::Center),
        )
        .padding(3)
        .style(move |_| segment_track(p));
        let mod_count = match item {
            Item::Object(i) => mods_of_object(&a.report.objects[i]).len(),
            Item::File(i) => a.report.files[i].mods.len(),
        };
        let winner_pill: Element<'a, Message> = if let Some(v) = &self.versions
            && let Some((w, reason)) = v.winner
            && let Some(src) = v.sources.get(w)
        {
            let short_reason = match reason {
                conflicts::Reason::LastFile => t!("LIOS · last file wins"),
                conflicts::Reason::FirstFile => t!("FIOS · first file wins"),
                conflicts::Reason::LoadOrder | conflicts::Reason::FileReplace => t!("Last in load order"),
                conflicts::Reason::Replace => t!("replace/ folder wins"),
            };
            let full_explain = tf!(
                "In game now: {name}'s version ({reason})",
                name = src.label.as_str(),
                reason = reason.explain(conflicts::is_fios(&category))
            );
            tooltip(
                filled_chip(short_reason, p.secondary, p.on_window),
                container(text(full_explain).size(12))
                    .padding([6, 10])
                    .max_width(380)
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            )
            .into()
        } else {
            space().width(0).into()
        };
        let full_title = if place.is_empty() { title.clone() } else { format!("{place}/{title}") };
        let name = tooltip(
            text(title).font(MONO).size(15).wrapping(text::Wrapping::None),
            container(text(full_title).font(MONO).size(12))
                .padding([6, 10])
                .style(move |_| surface(p.container_high, p.on_window, 8.0)),
            tooltip::Position::Bottom,
        );
        let heading: Element<'a, Message> = match item {
            Item::File(_) if !place.is_empty() => row![
                text(place).font(MONO).size(12).color(c(p.muted)).wrapping(text::Wrapping::None),
                text("/").font(MONO).size(12).color(c(p.muted)),
                name
            ]
            .spacing(4)
            .align_y(iced::Center)
            .into(),
            _ => row![name, info_chip(category.clone(), p)].spacing(8).align_y(iced::Center).into(),
        };
        let title_row = row![
            row![heading, info_chip(tnf!("{count} mod", "{count} mods", count = mod_count), p), winner_pill]
                .spacing(8)
                .align_y(iced::Center)
                .wrap()
                .vertical_spacing(4),
            space().width(Fill),
            step(t!("Previous"), icons::PREVIOUS, -1),
            step(t!("Next"), icons::NEXT, 1),
        ]
        .spacing(8)
        .align_y(iced::Center);
        let layout_label = if self.queue_collapsed { t!("Show queue") } else { t!("Expand panes ⤢") };
        let layout_btn = tooltip(
            button(centered(text(layout_label).size(12).color(c(p.accent)), 30.0))
                .padding([0, 12])
                .on_press(Message::ToggleQueue)
                .style(move |_, s| filter_chip(p, self.queue_collapsed, s)),
            container(text(t!("Toggle queue panel (Ctrl+B) to switch between Focused and Side-by-side view")).size(12))
                .padding([6, 10])
                .max_width(340)
                .style(move |_| surface(p.container_high, p.on_window, 8.0)),
            tooltip::Position::Bottom,
        );
        let tools_row = row![compare, options, layout_btn].spacing(8).align_y(iced::Center).wrap();
        let head = column![title_row, tools_row].spacing(6).padding([0, 4]);
        let Some(v) = &self.versions else {
            return column![head, placeholder(p, t!("Reading the versions…"), String::new())]
                .spacing(12)
                .width(Fill)
                .into();
        };
        let merged = match item {
            Item::Object(i) => library.merged(&a.report.objects[i].category, &a.report.objects[i].key),
            Item::File(i) => library.merged_file(&a.report.files[i].path),
        };
        let changed = (!merged).then(|| self.changed_ignored.get(&item)).flatten();
        let why = match &self.ai {
            Some(Ai::Failed(e)) => e.clone(),
            _ => String::new(),
        };
        let warning = match &self.ai {
            Some(Ai::Rejected { rejection, .. }) => Some(match (rejection.dropped_text(), rejection.others_text()) {
                (Some(changes), Some(others)) => tf!(
                    "The AI's merge left out {changes} and has {others}. Its draft is kept; fix it by hand, use it anyway, or discard it.",
                    changes = changes.as_str(),
                    others = others.as_str()
                ),
                (Some(changes), None) => tf!(
                    "The AI's merge left out {changes}. Its draft is kept; fix it by hand, use it anyway, or discard it.",
                    changes = changes.as_str()
                ),
                (None, _) => tf!(
                    "The AI's merge didn't pass the checks: {problem}. Its draft is kept; fix it by hand, use it anyway, or discard it.",
                    problem = rejection.first.as_str()
                ),
            }),
            Some(Ai::Overridden { problem }) => Some(tf!(
                "You chose to use a result that failed validation: {problem}. Check it before saving.",
                problem = problem.as_str()
            )),
            _ => None,
        };
        let panes: Element<'a, Message> = iced::widget::responsive(move |size| self.diff_panes(p, v, library, size.width))
            .height(Fill)
            .into();
        let ai_ready = library.settings.ready_provider().is_some() || library.settings.key_in_keyring;
        let rule = self.folder_and_winner().map(|(folder, position)| Message::OpenRuleBuilder {
            folder: Some(folder),
            position: Some(position),
        });
        let rule_button = |p: &'a Palette| -> Element<'a, Message> {
            button(centered(
                row![icon(icons::HIDE, 16, p.muted), text(t!("Add Rule…")).size(13).color(c(p.muted))]
                    .spacing(6)
                    .align_y(iced::Center),
                38.0,
            ))
            .padding([0, 12])
            .on_press_maybe(rule.clone())
            .style(move |_, s| ghost(p.on_window, s))
            .into()
        };
        let has_draft = self.merged.is_some();
        let running = matches!(self.ai, Some(Ai::Running));
        let keep: Element<'a, Message> = if v.sources.len() > KEEP_BUTTONS_MAX {
            let choices: Vec<KeepChoice> = v
                .sources
                .iter()
                .enumerate()
                .map(|(n, s)| KeepChoice {
                    index: n,
                    label: format!("#{} {}", v.positions[n] + 1, s.label),
                })
                .collect();
            iced::widget::pick_list(choices, None::<KeepChoice>, |choice| Message::Keep(choice.index))
                .placeholder(t!("Keep…"))
                .text_size(13)
                .padding([9, 14])
                .width(220)
                .menu_height(360)
                .into()
        } else {
            let mut keep = row![].spacing(6);
            for (n, s) in v.sources.iter().enumerate() {
                keep = keep.push(
                    button(centered(text(tf!("Keep {name}", name = short(&s.label))).size(13), 38.0))
                        .padding([0, 14])
                        .on_press(Message::Keep(n))
                        .style(move |_, st| pill(p.secondary, p.on_window, st)),
                );
            }
            keep.into()
        };
        let smart_eligible = v.sources.len() >= 2
            && match item {
                Item::Object(i) => {
                    let cat = &a.report.objects[i].category;
                    cat != "localisation"
                        && !cat.starts_with("localisation/")
                        && !conflicts::is_defines(cat)
                        && !conflicts::vfs_paths_equal(cat, "common/scripted_variables")
                        && !conflicts::repeats_across_files(cat)
                }
                Item::File(_) => false,
            };
        let mut actions = row![
            button(centered(
                row![
                    icon(icons::AI, 17, if has_draft { p.on_window } else { p.on_accent }),
                    text(if running {
                        t!("Merging…")
                    } else if has_draft {
                        t!("Re-merge with AI")
                    } else {
                        t!("Merge with AI")
                    })
                    .size(13)
                    .color(c(if has_draft { p.on_window } else { p.on_accent }))
                ]
                .spacing(6)
                .align_y(iced::Center),
                38.0
            ))
            .padding([0, 16])
            .on_press_maybe((!running && ai_ready && v.sources.len() + usize::from(v.vanilla.is_some()) >= 2).then_some(Message::MergeAi))
            .style(move |_, s| {
                if has_draft {
                    pill(p.secondary, p.on_window, s)
                } else {
                    pill(p.accent, p.on_accent, s)
                }
            }),
        ];
        if smart_eligible {
            actions = actions.push(
                button(centered(text(t!("Smart Merge")).size(13), 38.0))
                    .padding([0, 14])
                    .on_press_maybe((!running).then_some(Message::OpenSmartMerge))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            );
        }
        if running {
            actions = actions.push(
                button(centered(text(t!("Stop")).size(13).color(c(p.on_warning)), 38.0))
                    .padding([0, 14])
                    .on_press(Message::AiStop)
                    .style(move |_, s| pill(p.warning, p.on_warning, s)),
            );
        }
        if !ai_ready {
            actions = actions.push(text(t!("Set up AI in settings")).size(12).color(c(p.muted)));
        }
        if has_draft {
            actions = actions
                .push(
                    button(centered(text(t!("Undo")).size(13), 38.0))
                        .padding([0, 14])
                        .on_press_maybe((!self.undo.is_empty()).then_some(Message::Undo))
                        .style(move |_, s| pill(p.secondary, p.on_window, s)),
                )
                .push(
                    button(centered(text(t!("Start over")).size(13).color(c(p.muted)), 38.0))
                        .padding([0, 12])
                        .on_press(Message::Reset)
                        .style(move |_, s| ghost(p.on_window, s)),
                );
        } else {
            actions = actions.push(keep);
            if let Some(at) = stale_index(library, Some(a), item) {
                actions = actions.push(
                    button(centered(text(t!("Keep as is")).size(13), 38.0))
                        .padding([0, 14])
                        .on_press(Message::KeepMerge(at))
                        .style(move |_, s| pill(p.secondary, p.on_window, s)),
                );
            }
        }
        actions = actions.push(self.merge_tool_button(p)).push(self.ignore_button(p));
        if changed.is_some() {
            actions = actions.push(
                button(centered(text(t!("Ignore again")).size(13), 38.0))
                    .padding([0, 14])
                    .on_press(Message::Reignore(item))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            );
        }
        actions = actions.push(rule_button(p));
        if matches!(self.ai, Some(Ai::Rejected { .. })) {
            actions = actions
                .push(
                    button(centered(text(t!("Use It Anyway")).size(13).color(c(p.on_warning)), 38.0))
                        .padding([0, 14])
                        .on_press(Message::UseAiAnyway)
                        .style(move |_, s| pill(p.warning, p.on_warning, s)),
                )
                .push(
                    button(centered(text(t!("Edit by hand")).size(13), 38.0))
                        .padding([0, 14])
                        .on_press(Message::EditByHand)
                        .style(move |_, s| pill(p.secondary, p.on_window, s)),
                )
                .push(
                    button(centered(text(t!("Discard")).size(13).color(c(p.muted)), 38.0))
                        .padding([0, 12])
                        .on_press(Message::DiscardAiDraft)
                        .style(move |_, s| ghost(p.on_window, s)),
                );
        }
        if let Item::File(i) = item
            && a.report.files.get(i).is_some_and(|f| drukhal_core::merge::file_merge::mergeable(&f.path))
        {
            actions = actions.push(
                button(centered(text(t!("Merge File…")).size(13), 38.0))
                    .padding([0, 14])
                    .on_press_maybe((!self.merge_all_busy).then_some(Message::MergeFile(i)))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            );
        }
        if has_draft {
            actions = actions.push(
                button(centered(
                    row![icon(icons::OK, 17, p.on_accent), text(t!("Save merge")).size(13).color(c(p.on_accent))]
                        .spacing(6)
                        .align_y(iced::Center),
                    38.0,
                ))
                .padding([0, 16])
                .on_press(Message::SaveMerge)
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
            );
        }
        let actions = container(
            container(actions.spacing(8).align_y(iced::Center).wrap())
                .padding(6)
                .style(move |_| floating_bar(p)),
        )
        .center_x(Fill);
        let mut banners = column![].spacing(6);
        if !why.is_empty() {
            banners = banners.push(banner(p, why));
        }
        if let Some(reasons) = changed {
            banners = banners.push(warning_banner(
                p,
                tf!(
                    "Previously ignored, but changed since: {reasons}. Review it, merge it, or ignore it again.",
                    reasons = reasons.join("; ")
                ),
            ));
        }
        if let Some(message) = warning {
            banners = banners.push(warning_banner(p, message));
            if let Some(Ai::Rejected { rejection, .. }) = &self.ai {
                banners = banners.push(self.rejection_details_view(p, rejection));
            }
        }
        if let Some(reasoning) = self.reasoning_pane(p) {
            banners = banners.push(reasoning);
        }
        column![head, banners, panes, actions].spacing(8).width(Fill).into()
    }

    /// The mod panes and the merge draft: Focused (1A: tabbed source + pinned
    /// draft) dynamically expanding to Expanded (1B: all sources + draft side by
    /// side) when width allows.
    fn diff_panes<'a>(&'a self, p: &'a Palette, v: &'a Versions, library: &'a Library, width: f32) -> Element<'a, Message> {
        if v.sources.is_empty() {
            return placeholder(p, t!("No version could be read"), tf!("Missing: {mods}", mods = v.missing.join(", ")));
        }
        let has_base = self.compare == Compare::Base && v.vanilla.is_some();
        let mode = diff_layout_mode(width, v.sources.len(), has_base);
        let merge = self.merge_lines();
        match mode {
            DiffLayoutMode::Focused => {
                let pane_w = ((width - PANE_GAP) * 0.5).max(300.0);
                let mut tabs = row![].spacing(6).align_y(iced::Center);
                if v.vanilla.is_some() {
                    let on = self.source_tab == SourceTab::Vanilla;
                    tabs = tabs.push(
                        button(text(t!("Vanilla (Base)")).size(12).color(c(if on { p.on_accent } else { p.on_window })))
                            .padding([6, 12])
                            .on_press(Message::SelectSourceTab(SourceTab::Vanilla))
                            .style(move |_, s| if on { pill(p.accent, p.on_accent, s) } else { filter_chip(p, false, s) }),
                    );
                }
                let active_mod = match self.source_tab {
                    SourceTab::Mod(i) if i < v.sources.len() => i,
                    _ => 0,
                };
                for (n, s) in v.sources.iter().enumerate() {
                    let on = self.source_tab == SourceTab::Mod(n);
                    let is_winner = Some(n) == self.winner();
                    let hunks = self.pane_data_for(n).diff.hunks.len();
                    let name = truncate_chars(&s.label, 20);
                    let label = if is_winner { format!("★ {name}") } else { name };
                    let fg = if on { p.on_accent } else { p.on_window };
                    let mut tab_row = row![text(label).size(12).color(c(fg))].spacing(6).align_y(iced::Center);
                    if hunks > 0 {
                        let count_bg = if on { p.window } else { p.container_high };
                        let count_fg = if on { p.on_window } else { p.muted };
                        tab_row = tab_row.push(
                            container(text(hunks.to_string()).size(10).color(c(count_fg)))
                                .padding([1, 6])
                                .style(move |_| surface(count_bg, count_fg, 999.0)),
                        );
                    }
                    tabs = tabs.push(
                        button(tab_row)
                            .padding([6, 12])
                            .on_press(Message::SelectSourceTab(SourceTab::Mod(n)))
                            .style(move |_, st| if on { pill(p.accent, p.on_accent, st) } else { filter_chip(p, false, st) }),
                    );
                }
                let total_tabs = usize::from(v.vanilla.is_some()) + v.sources.len();
                let tab_strip: Element<'a, Message> = scrollable(tabs)
                    .id(source_tabs_id())
                    .width(Fill)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(6).scroller_width(6).spacing(4),
                    ))
                    .into();
                let tab_content: Element<'a, Message> = if total_tabs > 2 {
                    row![
                        button(icon(icons::PREVIOUS, 14, p.on_window))
                            .padding([5, 6])
                            .on_press(Message::ScrollSourceTabs(-240.0))
                            .style(move |_, s| ghost(p.on_window, s)),
                        tab_strip,
                        button(icon(icons::NEXT, 14, p.on_window))
                            .padding([5, 6])
                            .on_press(Message::ScrollSourceTabs(240.0))
                            .style(move |_, s| ghost(p.on_window, s)),
                    ]
                    .spacing(4)
                    .align_y(iced::Center)
                    .into()
                } else {
                    tab_strip
                };
                let tab_bar = container(tab_content)
                    .padding([4, 8])
                    .width(Fill)
                    .style(move |_| surface(p.container, p.on_window, 16.0));
                let active_source: Element<'a, Message> = if self.source_tab == SourceTab::Vanilla
                    && let Some(vanilla) = &v.vanilla
                {
                    self.vanilla_code_pane(p, vanilla, library.game_version())
                } else {
                    let data = self.pane_data_for(active_mod);
                    let pane = self.code_pane(p, v, active_mod, active_mod + usize::from(has_base), data.clone(), (Fill, pane_w));
                    if let Some(bar) = self.change_bar(p, v, active_mod, &merge, &data) {
                        column![bar, pane].spacing(PANE_GAP).height(Fill).into()
                    } else {
                        pane
                    }
                };
                let left = column![tab_bar, active_source].spacing(8).width(Length::FillPortion(1)).height(Fill);
                let draft = column![self.draft_pane_with_strip(p, v, has_base, (Fill, pane_w))]
                    .width(Length::FillPortion(1))
                    .height(Fill);
                row![left, draft].spacing(PANE_GAP).height(Fill).into()
            }
            DiffLayoutMode::Expanded => {
                let layout = pane_layout(width, v.sources.len(), has_base);
                let mut columns = row![].spacing(PANE_GAP).height(Fill);
                if let Some(vanilla) = &v.vanilla
                    && has_base
                {
                    columns = columns.push(base_pane(p, vanilla, library.game_version(), 0, layout.base_width));
                }
                for n in 0..v.sources.len() {
                    let data = self.pane_data_for(n);
                    let pane = self.code_pane(p, v, n, n + usize::from(has_base), data.clone(), (layout.mod_width, layout.mod_px));
                    let col_el: Element<'a, Message> = if let Some(bar) = self.change_bar(p, v, n, &merge, &data) {
                        column![bar, pane].spacing(PANE_GAP).width(layout.mod_width).height(Fill).into()
                    } else {
                        pane
                    };
                    columns = columns.push(col_el);
                }
                let draft = self.draft_pane_with_strip(p, v, has_base, (layout.draft, layout.draft_px));
                columns.push(draft).into()
            }
        }
    }

    fn draft_pane_with_strip<'a>(&'a self, p: &'a Palette, v: &'a Versions, has_base: bool, (width, px): (Length, f32)) -> Element<'a, Message> {
        let editable = self.editable_pane();
        let data = self.pane_data_for(editable);
        let pane = self.code_pane(p, v, editable, editable + usize::from(has_base), data, (Fill, px));
        let strip: Option<Element<'a, Message>> = match &self.ai {
            Some(Ai::Running) => Some(
                container(text(t!("Merging with AI…")).size(12).color(c(p.accent)))
                    .padding([6, 12])
                    .width(Fill)
                    .style(move |_| surface(p.container.mix(p.accent, 0.14), p.accent, 14.0))
                    .into(),
            ),
            Some(Ai::Notes(notes)) => {
                let mut col = column![
                    row![
                        icon(icons::OK, 15, p.success),
                        text(t!("AI merge · Valid Clausewitz syntax")).size(12).color(c(p.success)),
                        space().width(Fill),
                        button(text(if self.ai_notes_expanded { t!("Hide notes ▴") } else { t!("AI Notes ▾") }).size(12))
                            .padding([3, 10])
                            .on_press(Message::ToggleAiNotes)
                            .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    ]
                    .spacing(6)
                    .align_y(iced::Center)
                ]
                .spacing(6);
                if self.ai_notes_expanded && !notes.trim().is_empty() {
                    col = col.push(text(notes).size(12).color(c(p.muted)));
                }
                Some(
                    container(col)
                        .padding([8, 12])
                        .width(Fill)
                        .style(move |_| surface(p.container.mix(p.success, 0.10), p.on_window, 14.0))
                        .into(),
                )
            }
            Some(Ai::Rejected { .. }) | Some(Ai::Overridden { .. }) => Some(
                container(text(t!("Check validation warnings above before saving.")).size(12).color(c(p.warning)))
                    .padding([6, 12])
                    .width(Fill)
                    .style(move |_| surface(p.container.mix(p.warning, 0.14), p.warning, 14.0))
                    .into(),
            ),
            _ if self.draft_edited() => Some(
                container(
                    row![
                        icon(icons::OK, 15, p.success),
                        text(tf!("{count} lines · Modified · Alt+S to save", count = self.merge_lines().len()))
                            .size(12)
                            .color(c(p.on_window)),
                    ]
                    .spacing(6)
                    .align_y(iced::Center),
                )
                .padding([6, 12])
                .width(Fill)
                .style(move |_| surface(p.container, p.on_window, 14.0))
                .into(),
            ),
            _ => None,
        };
        if let Some(strip) = strip {
            column![strip, pane].spacing(8).width(width).height(Fill).into()
        } else {
            container(pane).width(width).height(Fill).into()
        }
    }

    fn vanilla_code_pane<'a>(&'a self, p: &'a Palette, vanilla: &'a Source, version: Option<&'a str>) -> Element<'a, Message> {
        let subtitle = version.map_or_else(|| vanilla.file.clone(), |v| tf!("Stellaris {version}", version = v));
        let head = row![
            info_chip(t!("Base"), p),
            column![
                text(t!("Vanilla (Base Game)")).size(15),
                text(subtitle).font(MONO).size(11).color(c(p.muted)).wrapping(text::Wrapping::None),
            ]
            .spacing(2)
            .width(Fill),
        ]
        .spacing(10)
        .align_y(iced::Center);
        let editor = code_editor(&self.vanilla_editor)
            .id(iced::widget::Id::new("conflicts-vanilla-pane"))
            .on_action(Message::VanillaAction)
            .key_binding(|press| {
                if chord(normalized(&press.key, press.physical_key, press.modifiers).as_ref(), press.modifiers).is_some() {
                    None
                } else {
                    text_editor::Binding::from_key_press(press)
                }
            })
            .font(MONO)
            .size(12.5)
            .wrapping(text::Wrapping::None)
            .padding(10)
            .height(Fill)
            .line_numbers(true)
            .gutter_style(c(p.container), c(p.outline.mix(p.window, 0.5)), c(p.muted))
            .style(move |_, _| text_editor::Style {
                background: Background::Color(c(p.container_low)),
                border: Border {
                    radius: 0.0.into(),
                    width: 0.0,
                    color: Color::TRANSPARENT,
                },
                placeholder: c(p.muted),
                value: c(p.on_window),
                selection: c(p.secondary),
            })
            .highlight_with::<ClausewitzHighlighter>(ClausewitzSettings::from_palette(p), clausewitz_highlight::format);
        container(
            column![
                container(head).padding(iced::Padding {
                    top: 0.0,
                    right: 14.0,
                    bottom: 4.0,
                    left: 20.0
                }),
                container(editor).width(Fill).height(Fill),
            ]
            .spacing(6),
        )
        .padding([12, 0])
        .width(Fill)
        .height(Fill)
        .style(move |_| card(p))
        .into()
    }

    /// A compact diff bar above a version's lines: where its changed hunks
    /// are, and Take Change for the selected one.
    fn change_bar<'a>(&'a self, p: &'a Palette, v: &'a Versions, n: usize, merge: &[String], data: &PaneData) -> Option<Element<'a, Message>> {
        if n == self.editable_pane() {
            return None;
        }
        let d = &data.diff;
        let total = d.hunks.len();
        if total == 0 {
            return None;
        }
        let at = self.change.filter(|c| c.version == n).map(|c| c.hunk);
        let count = match at {
            Some(i) if i < total => tf!("Difference {number} of {total}", number = i + 1, total = total),
            _ => tnf!("{count} difference", "{count} differences", count = total),
        };
        let nav = |glyph: &'static [u8], by: isize| {
            button(container(icon(glyph, 16, p.on_window)).center(32))
                .padding(0)
                .on_press(Message::StepChange(by))
                .style(move |_, s| pill(p.secondary, p.on_window, s))
        };
        let bar = container(
            row![
                nav(icons::UP, -1),
                text(count).size(12).wrapping(text::Wrapping::None),
                nav(icons::DOWN_ARROW, 1),
                button(container(text(t!("Take change")).size(12).wrapping(text::Wrapping::None)).center_y(32))
                    .padding([0, 12])
                    .on_press_maybe(at.is_some().then_some(Message::TakeChange))
                    .style(move |_, s| pill(p.secondary, p.on_window, s)),
            ]
            .spacing(4)
            .align_y(iced::Center),
        )
        .padding(4)
        .style(move |_| floating_bar(p));
        let mut body = column![container(bar).center_x(Fill)];
        // The changed lines themselves, in a small reviewable preview.
        if let (Some(i), Some(source)) = (at, v.sources.get(n)) {
            let lines = preview_lines(d, source, merge, i);
            if !lines.is_empty() {
                let rows = column(
                    lines
                        .into_iter()
                        .map(|(line, added)| preview_row(line, p, alpha(if added { p.success } else { p.error }, 0.22))),
                )
                .spacing(2);
                body = body.push(
                    container(rows)
                        .padding([8, 14])
                        .width(Fill)
                        .style(move |_| surface(p.container_low, p.on_window, 20.0)),
                );
            }
        }
        Some(container(body.spacing(6)).padding([0, 8]).width(Fill).into())
    }

    /// One source version or the dedicated merge draft. Every pane is a code
    /// editor, so text can be selected and copied with the mouse and Ctrl+C;
    /// only the draft accepts edits. Cached diff data tints changed lines.
    fn code_pane<'a>(
        &'a self,
        p: &'a Palette,
        v: &'a Versions,
        n: usize,
        pane: usize,
        data: Arc<PaneData>,
        (width, px): (Length, f32),
    ) -> Element<'a, Message> {
        let editable = n == self.editable_pane();
        let source = (!editable).then(|| &v.sources[n]);
        let wins = !editable && Some(n) == self.winner();
        let base_mode = self.compare == Compare::Base && v.vanilla.is_some();
        let file = if editable {
            v.winner.and_then(|(w, _)| v.sources.get(w)).map_or_else(String::new, |s| s.file.clone())
        } else {
            source.unwrap().file.clone()
        };
        let badge: Element<'a, Message> = if editable && self.draft_edited() {
            filled_chip(t!("Modified"), p.accent, p.on_accent)
        } else if wins {
            filled_chip(t!("In game"), p.accent, p.on_accent)
        } else {
            space().into()
        };
        let keys: Element<'a, Message> = if editable {
            text(t!("Type to edit the merge · select and copy from the left"))
                .size(11)
                .color(c(p.muted))
                .into()
        } else {
            space().into()
        };
        let inline_list = v.inline.get(n).map(Vec::as_slice).unwrap_or(&[]);
        let scripts = inline_list.len();
        let inline: Element<'a, Message> = if scripts == 0 {
            space().into()
        } else {
            let label = tnf!("Inline Script ({count})", "Inline Scripts ({count})", count = scripts);
            let open = button(text(label).size(12))
                .padding([5, 10])
                .on_press(Message::OpenInline(n, 0))
                .style(move |_, s| pill(p.container_high, p.on_window, s));
            tooltip(
                open,
                container(text(t!("Open or compare the inline script files referenced in this version")).size(12))
                    .padding([6, 10])
                    .style(move |_| surface(p.container_high, p.on_window, 8.0)),
                tooltip::Position::Bottom,
            )
            .into()
        };
        let position: Element<'a, Message> = if editable {
            info_chip(t!("Draft"), p)
        } else {
            info_chip(format!("#{}", v.positions[n] + 1), p)
        };
        let name = if editable { t!("Merge draft") } else { source.unwrap().label.clone() };
        let badged = editable || wins;
        let top_room = px - 34.0 - 50.0 - if badged { 125.0 } else { 0.0 };
        let path_room = px - 34.0 - 50.0 - if scripts > 0 { 145.0 } else { 0.0 };
        let shown_name = truncate_chars(&name, (top_room.max(60.0) / 8.0) as usize);
        let shown_file = truncate_start(&file, (path_room.max(60.0) / 6.8) as usize);
        let tip = |full: String| {
            container(text(full).size(12))
                .padding([6, 10])
                .max_width(480)
                .style(move |_| surface(p.container_high, p.on_window, 8.0))
        };
        let title = tooltip(
            text(shown_name).size(15).wrapping(text::Wrapping::None),
            tip(if file.is_empty() { name.clone() } else { format!("{name}\n{file}") }),
            tooltip::Position::Bottom,
        );
        let path = tooltip(
            text(shown_file).font(MONO).size(11).color(c(p.muted)).wrapping(text::Wrapping::None),
            tip(file.clone()),
            tooltip::Position::Bottom,
        );
        let heading = column![
            row![container(title).width(Fill).clip(true), badge].spacing(10).align_y(iced::Center),
            row![container(path).width(Fill).clip(true), inline].spacing(10).align_y(iced::Center),
        ]
        .spacing(2)
        .width(Fill);
        let mut body = column![container(row![position, heading].spacing(10).align_y(iced::Center)).padding(iced::Padding {
            top: 0.0,
            right: 14.0,
            bottom: 4.0,
            left: 20.0
        })];
        if !editable && !inline_list.is_empty() {
            let script_pills = row(inline_list.iter().enumerate().map(|(i, c)| {
                let chip_label = if c.replaces_stat_block {
                    tf!("Open {name}", name = c.right.name.as_str())
                } else {
                    c.right.name.clone()
                };
                button(text(chip_label).font(MONO).size(11))
                    .padding([4, 10])
                    .on_press(Message::OpenInline(n, i))
                    .style(move |_, s| pill(p.container_high, p.on_window, s))
                    .into()
            }))
            .spacing(6);
            body = body.push(
                container(scrollable(script_pills).width(Fill).direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(6).scroller_width(6).spacing(4),
                )))
                .width(Fill)
                .padding(iced::Padding {
                    top: 0.0,
                    right: 14.0,
                    bottom: 4.0,
                    left: 20.0,
                }),
            );
        }
        let tints = line_tints(&data, base_mode, self.lit_lines(n));
        let tints = match self.foldings.get(n) {
            Some(folding) if !editable && !folding.is_empty() => folding.per_shown(&tints, LineTint::Folded),
            _ => tints,
        };
        let colors = tints.into_iter().map(|tint| tint.color(p)).collect();
        let raw_bars = gutter_bars(&data, base_mode, self.lit_lines(n), p);
        let bars = match self.foldings.get(n) {
            Some(folding) if !editable && !folding.is_empty() => folding.per_shown(&raw_bars, None),
            _ => raw_bars,
        };
        let inline_actions = if editable {
            Vec::new()
        } else {
            let raw = source_inline_actions(&data, base_mode, p);
            match self.foldings.get(n) {
                Some(folding) if !editable && !folding.is_empty() => folding.per_shown(&raw, None),
                _ => raw,
            }
        };
        let editor = code_editor(if editable { &self.merge_editor } else { &self.source_editors[n] })
            .id(pane_id(pane))
            .on_action(move |action| {
                if editable {
                    Message::MergeAction(action)
                } else {
                    Message::PaneAction(n, action)
                }
            })
            .key_binding(|press| {
                if chord(normalized(&press.key, press.physical_key, press.modifiers).as_ref(), press.modifiers).is_some() {
                    None
                } else {
                    text_editor::Binding::from_key_press(press)
                }
            })
            .font(MONO)
            .size(12.5)
            .wrapping(text::Wrapping::None)
            .padding(10)
            .height(Fill)
            .line_numbers(true)
            .gutter_style(c(p.container), c(p.outline.mix(p.window, 0.5)), c(p.muted))
            .gutter_bars(bars)
            .inline_actions(inline_actions)
            .style(move |_, _| text_editor::Style {
                background: Background::Color(c(p.container_low)),
                border: Border {
                    radius: 0.0.into(),
                    width: 0.0,
                    color: Color::TRANSPARENT,
                },
                placeholder: c(p.muted),
                value: c(p.on_window),
                selection: c(p.secondary),
            })
            .line_backgrounds(colors);
        let editor = if editable {
            editor.on_right_click(move |_| Message::OpenEditMenu(n))
        } else {
            editor
                .on_inline_action(move |shown_line| Message::InlineHunkAction(n, shown_line))
                .on_right_click(move |line| Message::OpenMenuAt(n, line))
        }
        .highlight_with::<ClausewitzHighlighter>(ClausewitzSettings::from_palette(p), clausewitz_highlight::format);
        body = body.push(container(editor).width(Fill).height(Fill));
        body = body.push(container(keys).padding([0, 20]));
        container(body.spacing(6))
            .padding([12, 0])
            .width(width)
            .height(Fill)
            .style(move |_| container::Style {
                border: Border {
                    radius: 28.0.into(),
                    width: if wins { 2.0 } else { 0.0 },
                    color: c(p.accent),
                },
                ..card(p)
            })
            .into()
    }

    fn menu<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let (kind, at) = self.menu?;
        let v = self.versions.as_ref()?;
        let item = |glyph: &'static [u8], label: String, key: &'static str, hint: String, msg: Message| {
            button(
                row![
                    icon(glyph, 18, p.on_window),
                    text(label).size(14).width(Fill),
                    text(hint).size(12).color(c(p.muted)),
                    text(key).size(11).font(MONO).color(c(p.muted))
                ]
                .spacing(12)
                .align_y(iced::Center),
            )
            .width(Fill)
            .padding([9, 12])
            .on_press(msg)
            .style(move |_, s| {
                let mut st = ghost(p.on_window, s);
                st.border.radius = 999.0.into();
                st
            })
        };
        let plain = |label: String, msg: Message| {
            button(text(label).size(14).width(Fill))
                .width(Fill)
                .padding([9, 12])
                .on_press(msg)
                .style(move |_, s| {
                    let mut st = ghost(p.on_window, s);
                    st.border.radius = 999.0.into();
                    st
                })
        };
        let mut items = column![].spacing(2);
        let pane = match kind {
            MenuKind::Block(block) => {
                let source: Vec<&str> = v.sources[block.version].text.lines().collect();
                let merge = self.merge_lines();
                let h = hunks(&source, &merge, self.ignore_spacing).get(block.hunk)?.clone();
                let into = short(&v.sources[self.winner()?].label);
                let what = tnf!("{count} line", "{count} lines", count = h.src.len());
                let lines = |r: &Range<usize>| {
                    if r.len() == 1 {
                        tf!("line {n}", n = r.start + 1)
                    } else {
                        tf!("lines {from}–{to}", from = r.start + 1, to = r.end)
                    }
                };
                let (above, below) = if h.dst.is_empty() {
                    (tf!("Before line {n}", n = h.dst.start + 1), tf!("Before line {n}", n = h.dst.start + 1))
                } else {
                    (tf!("Before line {n}", n = h.dst.start + 1), tf!("After line {n}", n = h.dst.end))
                };
                items = items
                    .push(
                        container(
                            text(tf!(
                                "{what} from {from} into {into}'s version",
                                what = what,
                                from = short(&v.sources[block.version].label),
                                into = into
                            ))
                            .size(12)
                            .color(c(p.muted)),
                        )
                        .padding([6, 12]),
                    )
                    .push(item(
                        icons::OK,
                        t!("Take change"),
                        "Alt+T",
                        t!("Copy this difference into the merge"),
                        Message::TakeChange,
                    ))
                    .push(item(icons::UP, t!("Add above"), "Alt+A", above, Message::Apply(Op::Above, block)))
                    .push(item(icons::DOWN_ARROW, t!("Add below"), "Alt+B", below, Message::Apply(Op::Below, block)));
                if !h.dst.is_empty() {
                    items = items.push(item(
                        icons::SWAP,
                        t!("Replace"),
                        "Alt+R",
                        tf!("{lines} of the merge", lines = lines(&h.dst)),
                        Message::Apply(Op::Replace, block),
                    ));
                }
                block.version
            }
            MenuKind::Text(n) => n,
        };
        let has_selection = self.editor_ref(pane).is_some_and(|e| e.selection().is_some());
        let editable = pane == self.editable_pane();
        if editable && has_selection {
            items = items.push(plain(t!("Cut"), Message::MenuCut));
        }
        if has_selection {
            items = items.push(plain(t!("Copy"), Message::MenuCopy(pane)));
        }
        if editable {
            items = items.push(plain(t!("Paste"), Message::MenuPaste));
        }
        items = items.push(plain(t!("Select all"), Message::MenuSelectAll(pane)));
        if editable && self.can_lint() {
            items = items.push(plain(t!("Lint this"), Message::MenuLint));
        }
        let card = container(items)
            .padding(6)
            .width(if matches!(kind, MenuKind::Block(_)) { 380 } else { 260 })
            .style(move |_| container::Style {
                shadow: Shadow {
                    color: Color::from_rgba(0.0, 0.0, 0.0, 0.35),
                    offset: Vector::new(0.0, 8.0),
                    blur_radius: 24.0,
                },
                ..surface(p.container_high, p.on_window, 24.0)
            });
        let away = mouse_area(container(space()).width(Fill).height(Fill))
            .on_press(Message::CloseMenu)
            .on_right_press(Message::CloseMenu);
        Some(stack![away, pin(card).x(at.x).y(at.y).width(Fill).height(Fill)].into())
    }

    fn ignore_sheet<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.ignore.as_ref()?;
        let options = column(sheet.scopes.iter().enumerate().map(|(i, (scope, hides, detail))| {
            let picked = i == sheet.picked;
            let dot = container(if picked {
                Element::from(container(space()).width(10).height(10).style(move |_| surface(p.accent, p.accent, 5.0)))
            } else {
                space().into()
            })
            .center(20)
            .style(move |_| container::Style {
                border: Border {
                    radius: 10.0.into(),
                    width: 2.0,
                    color: c(if picked { p.accent } else { p.outline }),
                },
                ..Default::default()
            });
            let count: Element<'a, Message> = if *hides > 0 {
                chip(tnf!("hides {count}", "hides {count}", count = *hides), if picked { p.accent } else { p.muted })
            } else {
                space().into()
            };
            button(
                row![
                    dot,
                    column![text(scope.label()).size(14), text(detail.as_str()).size(12).color(c(p.muted))]
                        .spacing(2)
                        .width(Fill),
                    count
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .width(Fill)
            .padding([12, 14])
            .on_press(Message::PickScope(i))
            .style(move |_, s| {
                let mut st = if picked { pill(p.secondary, p.on_window, s) } else { ghost(p.on_window, s) };
                st.border.radius = 28.0.into();
                st
            })
            .into()
        }))
        .spacing(4);
        let card = container(
            column![
                text(t!("Ignore conflicts")).size(20),
                text(t!("Ignored conflicts leave the queue. You can bring them back from Ignored."))
                    .size(13)
                    .color(c(p.muted)),
                options,
                row![
                    space().width(Fill),
                    button(centered(text(t!("Cancel")).size(14), 44.0))
                        .padding([0, 18])
                        .on_press(Message::CloseIgnore)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(centered(
                        row![icon(icons::HIDE, 16, p.on_accent), text(t!("Ignore")).size(14).color(c(p.on_accent))]
                            .spacing(8)
                            .align_y(iced::Center),
                        44.0
                    ))
                    .padding([0, 18])
                    .on_press(Message::ConfirmIgnore)
                    .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            ]
            .spacing(14),
        )
        .padding(22)
        .width(580)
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
        .on_press(Message::CloseIgnore);
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    /// Every object the enabled mods define, searchable: who defines it,
    /// and which version the game uses.
    fn smart_merge_sheet<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.smart_merge.as_ref()?;
        use drukhal_core::merge::smart_merge::{FieldChoice, FieldStatus};
        let preview = &sheet.preview;
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(move |_| container::Style {
            background: Some(Background::Color(Color { a: 0.45, ..Color::BLACK })),
            ..container::Style::default()
        }))
        .on_press(Message::CloseSmartMerge);

        let mut body = column![
            row![
                column![
                    text(t!("Smart Merge")).size(20),
                    text(format!("{}/{}", sheet.category, sheet.key)).font(MONO).size(12).color(c(p.muted)),
                ]
                .spacing(2)
                .width(Fill),
                button(text(t!("Close")).size(13))
                    .padding([6, 12])
                    .on_press(Message::CloseSmartMerge)
                    .style(move |_, s| ghost(p.on_window, s)),
            ]
            .align_y(iced::Center),
        ]
        .spacing(12);

        if !preview.supported {
            body = body.push(warning_banner(
                p,
                preview
                    .reason
                    .clone()
                    .unwrap_or_else(|| t!("Smart Merge cannot handle this object; use raw editing or AI.")),
            ));
        } else {
            let mode = if preview.is_three_way { t!("3-way") } else { t!("2-way") };
            body = body.push(
                row![
                    info_chip(mode, p),
                    info_chip(tf!("Agreed: {count}", count = preview.summary.agreed), p),
                    info_chip(tf!("Auto-merged: {count}", count = preview.summary.auto_merged), p),
                    chip(
                        tf!("Conflicts: {count}", count = preview.summary.conflicts),
                        if preview.summary.conflicts > 0 { p.warning } else { p.success }
                    ),
                ]
                .spacing(6)
                .wrap(),
            );
            for warn in &preview.var_warnings {
                body = body.push(warning_banner(
                    p,
                    tf!(
                        "Variable collision {name}: {left} vs {right}",
                        name = warn.name.as_str(),
                        left = warn.left_value.as_str(),
                        right = warn.right_value.as_str()
                    ),
                ));
            }
            if let Some(err) = &sheet.error {
                body = body.push(warning_banner(p, err.clone()));
            }
            let mut list = column![].spacing(6);
            for field in &preview.fields {
                let current = sheet.choices.get(&field.key).copied().unwrap_or(field.default_choice);
                let status_label = match field.status {
                    FieldStatus::Agreed => t!("Agreed"),
                    FieldStatus::AutoLeft => t!("Auto (left)"),
                    FieldStatus::AutoRight => t!("Auto (right)"),
                    FieldStatus::AutoBoth => t!("Auto (both)"),
                    FieldStatus::OnlyLeft => t!("Only left"),
                    FieldStatus::OnlyRight => t!("Only right"),
                    FieldStatus::RemovedLeft => t!("Removed left"),
                    FieldStatus::RemovedRight => t!("Removed right"),
                    FieldStatus::Conflict => t!("Conflict"),
                };
                let status_color = match field.status {
                    FieldStatus::Conflict => p.warning,
                    FieldStatus::Agreed => p.muted,
                    _ => p.success,
                };
                let mut btns = row![].spacing(4);
                let options: Vec<(FieldChoice, String, bool)> = vec![
                    (
                        FieldChoice::Left,
                        tf!("Left ({name})", name = short(&sheet.left_label)),
                        field.left_raw.is_some(),
                    ),
                    (
                        FieldChoice::Right,
                        tf!("Right ({name})", name = short(&sheet.right_label)),
                        field.right_raw.is_some(),
                    ),
                    (FieldChoice::Both, t!("Both"), field.both_raw.is_some()),
                    (FieldChoice::Base, t!("Base"), field.base_raw.is_some()),
                    (FieldChoice::Omit, t!("Omit"), !field.required),
                ];
                for (choice, label, enabled) in options {
                    if !enabled {
                        continue;
                    }
                    let on = current == choice;
                    let key_name = field.key.clone();
                    btns = btns.push(
                        button(text(label).size(11))
                            .padding([4, 9])
                            .on_press(Message::SmartMergeChoice(key_name, choice))
                            .style(move |_, s| filter_chip(p, on, s)),
                    );
                }
                let mut row_col = column![
                    row![text(field.key.clone()).font(MONO).size(12).width(Fill), chip(status_label, status_color),]
                        .spacing(8)
                        .align_y(iced::Center),
                    btns.wrap(),
                ]
                .spacing(6);
                if current == FieldChoice::Both
                    && let Some(warn) = field.both_warning
                {
                    row_col = row_col.push(text(warn).size(11).color(c(p.warning)));
                }
                list = list.push(
                    container(row_col)
                        .padding([8, 12])
                        .width(Fill)
                        .style(move |_| surface(p.container, p.on_window, 12.0)),
                );
            }
            body = body.push(scrollable(list).height(Length::Fixed(380.0)));
            body = body.push(
                row![
                    space().width(Fill),
                    button(centered(text(t!("Cancel")).size(13), 38.0))
                        .padding([0, 14])
                        .on_press(Message::CloseSmartMerge)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(centered(text(t!("Apply to Draft")).size(13).color(c(p.on_accent)), 38.0))
                        .padding([0, 16])
                        .on_press(Message::ApplySmartMerge)
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            );
        }

        let card = container(body).width(780).padding(24).style(move |_| floating_bar(p));
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    fn flip_order_sheet<'a>(&'a self, p: &'a Palette) -> Option<Element<'a, Message>> {
        let sheet = self.flip_order.as_ref()?;
        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(move |_| container::Style {
            background: Some(Background::Color(Color { a: 0.45, ..Color::BLACK })),
            ..container::Style::default()
        }))
        .on_press(Message::CloseFlipOrder);

        let mut body = column![
            row![
                column![
                    text(t!("Flip Order Preview")).size(20),
                    text(sheet.path.clone()).font(MONO).size(12).color(c(p.muted)),
                ]
                .spacing(2)
                .width(Fill),
                button(text(t!("Close")).size(13))
                    .padding([6, 12])
                    .on_press(Message::CloseFlipOrder)
                    .style(move |_, s| ghost(p.on_window, s)),
            ]
            .spacing(8)
            .align_y(iced::Center),
            text(tf!(
                "Move “{mover}” directly after “{anchor}” so it loads last and wins this file conflict.",
                mover = sheet.mover_name.as_str(),
                anchor = sheet.anchor_name.as_str()
            ))
            .size(13)
            .color(c(p.muted)),
        ]
        .spacing(12);

        if sheet.loading {
            body = body.push(text(t!("Simulating side effects…")).size(13).color(c(p.muted)));
        } else if let Some(r) = &sheet.report {
            body = body.push(
                row![
                    chip(
                        tf!("Files {delta}", delta = format!("{:+}", r.file_conflicts_delta)),
                        if r.file_conflicts_delta > 0 { p.warning } else { p.success }
                    ),
                    chip(
                        tf!("Objects {delta}", delta = format!("{:+}", r.object_conflicts_delta)),
                        if r.object_conflicts_delta > 0 { p.warning } else { p.success }
                    ),
                    chip(tf!("Winners changed: {count}", count = r.winner_changes.len()), p.accent),
                ]
                .spacing(6),
            );
            let mut details = column![].spacing(4);
            for w in &r.replace_path_warnings {
                details = details.push(text(format!("⚠ {w}")).size(12).color(c(p.warning)));
            }
            for d in &r.new_dep_issues {
                details = details.push(text(format!("⚠ {d}")).size(12).color(c(p.warning)));
            }
            for wc in r.winner_changes.iter().take(40) {
                details = details.push(
                    text(format!("[{}] {}: {} → {}", wc.kind, wc.target, wc.before_winner, wc.after_winner))
                        .size(11)
                        .font(MONO)
                        .color(c(p.on_window)),
                );
            }
            body = body.push(scrollable(details).height(260));
            body = body.push(
                row![
                    space().width(Fill),
                    button(centered(text(t!("Cancel")).size(13), 38.0))
                        .padding([0, 14])
                        .on_press(Message::CloseFlipOrder)
                        .style(move |_, s| ghost(p.on_window, s)),
                    button(centered(text(t!("Apply Flip")).size(13).color(c(p.on_accent)), 38.0))
                        .padding([0, 16])
                        .on_press(Message::ApplyFlipOrder)
                        .style(move |_, s| pill(p.accent, p.on_accent, s)),
                ]
                .spacing(8),
            );
        } else {
            body = body.push(text(t!("Cannot compute a flip preview for these mods.")).size(13).color(c(p.error)));
        }

        let card = container(body).width(700).padding(24).style(move |_| floating_bar(p));
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    fn vanilla_fios_sheet<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Option<Element<'a, Message>> {
        if !self.vanilla_fios_open {
            return None;
        }
        let a = self.analysis.as_ref()?;
        if a.vanilla_fios.is_empty() {
            return None;
        }
        let mut entries: Vec<(usize, &drukhal_core::merge::vanilla_fios::VanillaWinsFios, bool)> = a
            .vanilla_fios
            .iter()
            .enumerate()
            .map(|(idx, item)| (idx, item, library.merged(&item.category, &item.key)))
            .collect();
        entries.sort_by_key(|&(_, _, fixed)| fixed);
        let open_count = entries.iter().filter(|&&(_, _, fixed)| !fixed).count();

        let scrim = mouse_area(container(space()).width(Fill).height(Fill).style(|_| container::Style {
            background: Some(Background::Color(Color { a: 0.5, ..Color::BLACK })),
            ..Default::default()
        }))
        .on_press(Message::CloseVanillaFios);

        let subtitle = if open_count == 0 {
            t!("All listed FIOS objects are now saved in your merged patch.")
        } else {
            tnf!(
                "{count} mod object is overridden by vanilla",
                "{count} mod objects are overridden by vanilla",
                count = open_count
            )
        };

        let mut header_actions = row![].spacing(8).align_y(iced::Center);
        if open_count > 1 {
            header_actions = header_actions.push(
                button(centered(
                    text(tf!("Fix All in Patch ({count})", count = open_count)).size(13).color(c(p.on_accent)),
                    36.0,
                ))
                .padding([0, 14])
                .on_press(Message::FixAllVanillaFios)
                .style(move |_, s| pill(p.accent, p.on_accent, s)),
            );
        }
        header_actions = header_actions.push(
            button(centered(text(t!("Close")).size(13), 36.0))
                .padding([0, 12])
                .on_press(Message::CloseVanillaFios)
                .style(move |_, s| ghost(p.on_window, s)),
        );

        let mut list = column![].spacing(8);
        for (idx, item, fixed) in entries {
            let obj_idx = a.report.objects.iter().position(|o| o.category == item.category && o.key == item.key);
            let mut controls = row![].spacing(6).align_y(iced::Center);
            if fixed {
                controls = controls.push(filled_chip(t!("Fixed in Patch"), p.container.mix(p.success, 0.25), p.success));
            } else {
                if let Some(oi) = obj_idx {
                    controls = controls.push(
                        button(text(t!("Open Conflict")).size(12))
                            .padding([6, 10])
                            .on_press(Message::OpenVanillaFiosConflict(oi))
                            .style(move |_, s| ghost(p.on_window, s)),
                    );
                }
                let primary = open_count == 1;
                controls = controls.push(
                    button(text(t!("Save Mod to Patch")).size(12).color(c(if primary { p.on_accent } else { p.on_window })))
                        .padding([6, 12])
                        .on_press(Message::FixVanillaFios(idx))
                        .style(move |_, s| {
                            if primary {
                                pill(p.accent, p.on_accent, s)
                            } else {
                                pill(p.container_high, p.on_window, s)
                            }
                        }),
                );
            }

            list = list.push(
                container(
                    column![
                        row![text(format!("{}/{}", item.category, item.key)).font(MONO).size(13).width(Fill), controls,]
                            .spacing(8)
                            .align_y(iced::Center),
                        row![
                            filled_chip(t!("Loses"), p.container.mix(p.warning, 0.22), p.warning),
                            text(item.mod_name.as_str()).size(12).color(c(p.on_window)),
                            text(item.mod_file.as_str()).font(MONO).size(11).color(c(p.muted)),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                        row![
                            filled_chip(t!("Wins"), p.container_high, p.muted),
                            text(t!("Vanilla")).size(12).color(c(p.on_window)),
                            text(item.vanilla_file.as_str()).font(MONO).size(11).color(c(p.muted)),
                            text(t!("(sorts first)")).size(11).color(c(p.muted)),
                        ]
                        .spacing(8)
                        .align_y(iced::Center),
                    ]
                    .spacing(6),
                )
                .padding([12, 14])
                .width(Fill)
                .style(move |_| surface(p.container, p.on_window, 14.0)),
            );
        }

        let card = container(
            column![
                row![
                    column![
                        text(t!("FIOS Objects Losing to Vanilla")).size(20),
                        text(subtitle).size(12).color(c(p.muted)),
                    ]
                    .spacing(2)
                    .width(Fill),
                    header_actions,
                ]
                .spacing(12)
                .align_y(iced::Center),
                container(
                    text(t!(
                        "In first-in, only-served (FIOS) folders, Stellaris keeps the first file alphabetically. Each mod object below sits in a file sorting after vanilla's, so vanilla silently wins. Saving it to your merged patch writes it under a first-sorting prefix so the mod takes effect."
                    ))
                    .size(12)
                    .color(c(p.muted)),
                )
                .padding([10, 12])
                .width(Fill)
                .style(move |_| surface(p.container, p.muted, 12.0)),
                container(scrollable(list).height(Length::Shrink).width(Fill)).max_height(460),
            ]
            .spacing(12),
        )
        .padding(22)
        .width(740)
        .style(move |_| container::Style {
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 40.0,
            },
            ..surface(p.container_high, p.on_window, 28.0)
        });
        Some(stack![scrim, container(opaque(card)).center(Fill)].into())
    }

    /// What the merged patch holds, which merges went stale since their
    /// mods (or the game) changed, and what to do about those.
    fn patches<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let Some(patch) = &library.patch else {
            return placeholder(
                p,
                t!("No merged patch yet"),
                t!("Saving a merge or keeping a version creates the collection's merged patch, a mod that loads last."),
            );
        };
        let stale_of = move |object: Option<&(String, String)>, path: &str| {
            library
                .stale
                .iter()
                .position(|s| s.object.as_ref() == object && (object.is_some() || conflicts::vfs_paths_equal(&s.path, path)))
        };
        let rank_of = move |object: Option<&(String, String)>, path: &str| -> u8 {
            match stale_of(object, path) {
                Some(at) if !library.stale[at].untracked => 0,
                Some(_) => 1,
                None => 2,
            }
        };
        let total = patch.merges().len() + patch.files().len();
        let stale_count = library.stale.iter().filter(|s| !s.untracked).count();
        let file_count = patch.files().len();
        let up_to_date_total = total.saturating_sub(library.stale.len());

        // Distinct mods referenced by outdated merges for the quick-impact banner.
        let mut impact_mods: Vec<String> = Vec::new();
        for s in library.stale.iter().filter(|s| !s.untracked) {
            if let Some(sources) = patch.sources(s.object.as_ref(), &s.path) {
                for src in sources {
                    if !impact_mods.contains(src) {
                        impact_mods.push(src.clone());
                    }
                }
            }
        }

        let entry = move |id: PatchEntryId,
                          title: String,
                          category: Option<String>,
                          sources: Vec<String>,
                          provenance: Option<String>,
                          object: Option<(String, String)>,
                          path: String|
              -> Element<'a, Message> {
            let stale = stale_of(object.as_ref(), &path);
            let is_selected = self.patch_selected.contains(&id);
            let is_focused = self.patch_focus.as_ref() == Some(&id);
            let is_peeking = self.patch_peek.as_ref() == Some(&id);
            let mut actions = row![].spacing(6).align_y(iced::Center);
            actions = actions.push(
                button(text(if is_peeking { t!("Peeking") } else { t!("Peek") }).size(12))
                    .padding([6, 10])
                    .on_press(if is_peeking {
                        Message::PatchClosePeek
                    } else {
                        Message::PatchPeek(id.clone())
                    })
                    .style(move |_, st| {
                        if is_peeking {
                            pill(p.secondary, p.on_window, st)
                        } else {
                            ghost(p.on_window, st)
                        }
                    }),
            );
            if let Some(at) = stale {
                let s = &library.stale[at];
                if s.pick.is_some() {
                    actions = actions.push(
                        button(text(t!("Take the new version")).size(12))
                            .padding([6, 12])
                            .on_press(Message::UpdatePick(at))
                            .style(move |_, st| pill(p.accent, p.on_accent, st)),
                    );
                }
                actions = actions.push(
                    button(text(t!("Keep as is")).size(12))
                        .padding([6, 12])
                        .on_press(Message::KeepMerge(at))
                        .style(move |_, st| pill(p.container_high, p.on_window, st)),
                );
            }
            actions = actions.push(
                button(text(t!("Open")).size(12))
                    .padding([6, 12])
                    .on_press(Message::OpenMerge(object.clone(), path.clone()))
                    .style(move |_, st| pill(p.container_high, p.on_window, st)),
            );
            actions = actions.push(
                button(text(t!("Remove")).size(12).color(c(p.error)))
                    .padding([6, 10])
                    .on_press(Message::RemoveMerge(object, path))
                    .style(move |_, st| ghost(p.error, st)),
            );
            let mark: Element<'a, Message> = if stale.is_some() {
                chip(t!("changed since"), p.warning)
            } else {
                chip(t!("up to date"), p.success)
            };
            let select_btn = button(icon(
                if is_selected { icons::OK } else { icons::ADD },
                12,
                if is_selected { p.on_accent } else { p.muted },
            ))
            .padding([4, 6])
            .on_press(Message::PatchToggleSelect(id))
            .style(move |_, st| if is_selected { pill(p.accent, p.on_accent, st) } else { ghost(p.muted, st) });
            let mut top = row![
                select_btn,
                icon(patch_category_icon(category.as_deref()), 14, p.muted),
                text(title).font(MONO).size(13).wrapping(text::Wrapping::Glyph).width(Fill),
            ]
            .spacing(6)
            .align_y(iced::Center);
            if let Some(prov) = provenance {
                top = top.push(info_chip(prov, p));
            }
            top = top.push(mark);

            let mut mod_pills = row![].spacing(4).align_y(iced::Center);
            if let Some(cat) = category {
                mod_pills = mod_pills.push(text(cat).size(11).color(c(p.muted)));
            }
            for src in sources {
                let active_mod = matches!(&self.patch_filter, PatchFilter::Mod(m) if m == &src);
                let next_filter = if active_mod { PatchFilter::All } else { PatchFilter::Mod(src.clone()) };
                mod_pills = mod_pills.push(
                    button(text(src).size(11).color(c(if active_mod { p.on_accent } else { p.muted })))
                        .padding([2, 7])
                        .on_press(Message::PatchFilter(next_filter))
                        .style(move |_, st| filter_chip(p, active_mod, st)),
                );
            }

            let mut body = column![top, mod_pills.wrap()].spacing(6);
            if let Some(at) = stale {
                let reasons = library.stale[at].reasons.join(" ");
                if !reasons.is_empty() {
                    body = body.push(text(reasons).size(12).color(c(p.warning)));
                }
            }
            body = body.push(container(actions.wrap()).width(Fill).align_x(iced::alignment::Horizontal::Right));
            container(body)
                .padding([12, 14])
                .width(Fill)
                .style(move |_| {
                    let mut st = panel(p);
                    if is_focused || is_selected {
                        st.border = iced::Border {
                            color: c(p.accent),
                            width: 1.5,
                            radius: 14.0.into(),
                        };
                    }
                    st
                })
                .into()
        };

        let grid: Element<'a, Message> = if total == 0 {
            text(t!("Nothing merged yet.")).size(13).color(c(p.muted)).into()
        } else {
            iced::widget::responsive(move |size| {
                let min_card = 360.0;
                let gap = 10.0;
                let avail = (size.width - 14.0).max(min_card);
                let cols = ((avail + gap) / (min_card + gap)).floor().max(1.0) as usize;
                let mut attention_cards: Vec<(u8, Element<'a, Message>)> = Vec::new();
                let mut clean_cards: Vec<Element<'a, Message>> = Vec::new();

                for m in patch.merges() {
                    let id = PatchEntryId::Object(m.category.clone(), m.key.clone(), m.file.clone());
                    if !self.patch_entry_matches(library, &id, &m.key, &m.category, &m.sources) {
                        continue;
                    }
                    let rank = rank_of(Some(&(m.category.clone(), m.key.clone())), &m.file);
                    let prov = (!m.scripts.is_empty()).then(|| t!("inline"));
                    let card_el = entry(
                        id,
                        m.key.clone(),
                        Some(m.category.clone()),
                        m.sources.clone(),
                        prov,
                        Some((m.category.clone(), m.key.clone())),
                        m.file.clone(),
                    );
                    if rank < 2 {
                        attention_cards.push((rank, card_el));
                    } else {
                        clean_cards.push(card_el);
                    }
                }
                for f in patch.files() {
                    let id = PatchEntryId::File(f.path.clone());
                    if !self.patch_entry_matches(library, &id, &f.path, "", &f.sources) {
                        continue;
                    }
                    let rank = rank_of(None, &f.path);
                    let card_el = entry(id, f.path.clone(), None, f.sources.clone(), Some(t!("file")), None, f.path.clone());
                    if rank < 2 {
                        attention_cards.push((rank, card_el));
                    } else {
                        clean_cards.push(card_el);
                    }
                }
                attention_cards.sort_by_key(|(rank, _)| *rank);

                let push_grid = |mut out: iced::widget::Column<'a, Message>, cards: Vec<Element<'a, Message>>| {
                    let mut iter = cards.into_iter();
                    loop {
                        let mut r = row![].spacing(gap).align_y(iced::alignment::Vertical::Top);
                        let mut count = 0;
                        for _ in 0..cols {
                            if let Some(card_el) = iter.next() {
                                r = r.push(card_el);
                                count += 1;
                            } else if count > 0 {
                                r = r.push(space().width(Fill));
                            }
                        }
                        if count == 0 {
                            break;
                        }
                        out = out.push(r);
                    }
                    out
                };

                let mut rows = column![].spacing(12).padding(iced::Padding {
                    right: 12.0,
                    ..Default::default()
                });
                let has_attention = !attention_cards.is_empty();
                if attention_cards.is_empty() && clean_cards.is_empty() {
                    rows = rows.push(text(t!("No merges match the current filter.")).size(13).color(c(p.muted)));
                } else {
                    if has_attention {
                        let att_count = attention_cards.len();
                        rows = rows.push(
                            row![
                                icon(icons::WARNING, 15, p.warning),
                                text(tnf!("Needs attention ({count})", "Needs attention ({count})", count = att_count))
                                    .size(13)
                                    .color(c(p.warning)),
                            ]
                            .spacing(6)
                            .align_y(iced::Center),
                        );
                        rows = push_grid(rows, attention_cards.into_iter().map(|(_, el)| el).collect());
                    }
                    if !clean_cards.is_empty() {
                        let clean_count = clean_cards.len();
                        if has_attention {
                            rows = rows.push(
                                button(
                                    row![
                                        icon(if self.patch_up_to_date_open { icons::DOWN_ARROW } else { icons::NEXT }, 14, p.muted),
                                        text(tnf!("Up to date ({count})", "Up to date ({count})", count = clean_count))
                                            .size(13)
                                            .color(c(p.muted)),
                                    ]
                                    .spacing(6)
                                    .align_y(iced::Center),
                                )
                                .padding([4, 8])
                                .on_press(Message::PatchToggleUpToDate)
                                .style(move |_, st| ghost(p.on_window, st)),
                            );
                        }
                        if !has_attention || self.patch_up_to_date_open {
                            rows = push_grid(rows, clean_cards);
                        }
                    }
                }
                scrollable(rows).height(Fill).into()
            })
            .height(Fill)
            .into()
        };

        let target = patch.target();
        let mut header = row![
            text(target.name.as_str()).size(20),
            space().width(Fill),
            text(tnf!("{count} changed since merged", "{count} changed since merged", count = stale_count))
                .size(12)
                .color(c(if stale_count > 0 { p.warning } else { p.muted })),
        ]
        .spacing(12)
        .align_y(iced::Center);
        if self.patch_undo_available {
            header = header.push(
                button(
                    row![icon(icons::REFRESH, 14, p.on_window), text(t!("Undo")).size(12)]
                        .spacing(5)
                        .align_y(iced::Center),
                )
                .padding([6, 12])
                .on_press(Message::PatchUndo)
                .style(move |_, st| pill(p.container_high, p.on_window, st)),
            );
        }
        if total > 0 {
            if self.confirm_clear_patch {
                header = header.push(
                    button(
                        text(tnf!("Delete {count} merge?", "Delete all {count} merges?", count = total))
                            .size(12)
                            .color(c(p.on_accent)),
                    )
                    .padding([6, 12])
                    .on_press(Message::ConfirmClearPatch)
                    .style(move |_, st| pill(p.error, p.on_error, st)),
                );
                header = header.push(
                    button(text(t!("Cancel")).size(12))
                        .padding([6, 12])
                        .on_press(Message::CancelClearPatch)
                        .style(move |_, st| ghost(p.on_window, st)),
                );
            } else {
                header = header.push(
                    button(text(t!("Delete all")).size(12).color(c(p.error)))
                        .padding([6, 12])
                        .on_press(Message::AskClearPatch)
                        .style(move |_, st| ghost(p.error, st)),
                );
            }
        }

        let mut toolbar = row![
            text_input(&t!("Filter merges by key, folder, or mod…"), &self.patch_search)
                .id(patch_search_id())
                .on_input(Message::PatchSearch)
                .size(13)
                .padding([8, 12])
                .width(Length::FillPortion(2))
                .style(move |_, st| search_field(p, st)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        if !self.patch_search.is_empty() {
            toolbar = toolbar.push(
                button(text(t!("Clear")).size(12))
                    .padding([6, 10])
                    .on_press(Message::PatchSearch(String::new()))
                    .style(move |_, st| ghost(p.muted, st)),
            );
        }
        let chip_btn = |label: String, target_filter: PatchFilter| -> Element<'a, Message> {
            let active = self.patch_filter == target_filter;
            button(text(label).size(12).color(c(if active { p.on_accent } else { p.on_window })))
                .padding([6, 12])
                .on_press(Message::PatchFilter(target_filter))
                .style(move |_, st| filter_chip(p, active, st))
                .into()
        };
        let mut filter_row = row![
            chip_btn(tf!("All ({count})", count = total), PatchFilter::All),
            chip_btn(tf!("Changed ({count})", count = library.stale.len()), PatchFilter::Outdated),
            chip_btn(tf!("Up to date ({count})", count = up_to_date_total), PatchFilter::UpToDate),
        ]
        .spacing(6)
        .align_y(iced::Center);
        if file_count > 0 {
            filter_row = filter_row.push(chip_btn(tf!("Files ({count})", count = file_count), PatchFilter::Files));
        }
        if let PatchFilter::Mod(mod_name) = &self.patch_filter {
            filter_row = filter_row.push(
                button(text(tf!("Mod: {name} ×", name = mod_name)).size(12).color(c(p.on_accent)))
                    .padding([6, 12])
                    .on_press(Message::PatchFilter(PatchFilter::All))
                    .style(move |_, st| pill(p.accent, p.on_accent, st)),
            );
        }
        toolbar = toolbar.push(filter_row.wrap());

        let mut col = column![
            header,
            text(t!("The mod that holds your merges, loading last. A merge goes stale when a mod it came from, or the game, changes it; keep it, take the new version, or open it to merge again. Use ↑/↓, Enter, and Delete to triage."))
                .size(13)
                .color(c(p.muted)),
        ]
        .spacing(10);

        if total > 0 {
            col = col.push(toolbar);
        }

        if !impact_mods.is_empty() {
            let mut impact_row = row![text(t!("Updated mods affecting merges:")).size(12).color(c(p.warning))]
                .spacing(6)
                .align_y(iced::Center);
            for mod_name in impact_mods.into_iter().take(6) {
                let active = matches!(&self.patch_filter, PatchFilter::Mod(m) if m == &mod_name);
                let next_filter = if active { PatchFilter::All } else { PatchFilter::Mod(mod_name.clone()) };
                impact_row = impact_row.push(
                    button(text(mod_name).size(11).color(c(if active { p.on_accent } else { p.on_window })))
                        .padding([4, 9])
                        .on_press(Message::PatchFilter(next_filter))
                        .style(move |_, st| filter_chip(p, active, st)),
                );
            }
            col = col.push(impact_row.wrap());
        }

        if !self.patch_selected.is_empty() {
            let sel_count = self.patch_selected.len();
            let ai_ready = library.settings.ready_provider().is_some() || library.settings.key_in_keyring;
            let sel_items: Vec<Item> = self
                .analysis
                .as_ref()
                .map(|a| {
                    self.patch_selected
                        .iter()
                        .filter_map(PatchEntryId::object)
                        .filter_map(|(cat, key)| a.report.objects.iter().position(|o| o.category == cat && o.key == key).map(Item::Object))
                        .collect()
                })
                .unwrap_or_default();
            let mut sel_bar = row![
                text(tnf!("{count} selected", "{count} selected", count = sel_count))
                    .size(12)
                    .color(c(p.accent))
                    .width(Fill),
            ]
            .spacing(6)
            .align_y(iced::Center);
            if ai_ready && !sel_items.is_empty() && !self.merge_all_busy {
                sel_bar = sel_bar.push(
                    button(text(t!("Re-merge with AI")).size(12).color(c(p.on_accent)))
                        .padding([6, 12])
                        .on_press(Message::MergeAll {
                            title: t!("Selected merges"),
                            items: sel_items,
                        })
                        .style(move |_, st| pill(p.accent, p.on_accent, st)),
                );
            }
            if self.patch_selected.iter().any(|id| Self::patch_stale_index(library, id).is_some()) {
                sel_bar = sel_bar.push(
                    button(text(t!("Keep selected")).size(12))
                        .padding([6, 12])
                        .on_press(Message::PatchKeepSelected)
                        .style(move |_, st| pill(p.container_high, p.on_window, st)),
                );
            }
            sel_bar = sel_bar.push(
                button(text(t!("Remove selected")).size(12).color(c(p.on_accent)))
                    .padding([6, 12])
                    .on_press(Message::PatchRemoveSelected)
                    .style(move |_, st| pill(p.error, p.on_error, st)),
            );
            sel_bar = sel_bar.push(
                button(text(t!("Clear selection")).size(12))
                    .padding([6, 12])
                    .on_press(Message::PatchClearSelection)
                    .style(move |_, st| ghost(p.on_window, st)),
            );
            col = col.push(container(sel_bar).padding([8, 12]).style(move |_| panel(p)));
        }

        col = col.push(self.bulk_bar(library, p));

        let body: Element<'a, Message> = if let Some(peek_id) = &self.patch_peek {
            row![col.push(grid).width(Fill), self.patch_peek_pane(library, p, peek_id)]
                .spacing(14)
                .height(Fill)
                .into()
        } else {
            col.push(grid).height(Fill).into()
        };

        container(body).padding(20).width(Fill).height(Fill).style(move |_| card(p)).into()
    }

    fn patch_peek_pane<'a>(&self, library: &'a Library, p: &'a Palette, id: &'a PatchEntryId) -> Element<'a, Message> {
        let Some(patch) = &library.patch else {
            return space().into();
        };
        let (title, subtitle, body_text, scripts): (String, String, String, Vec<String>) = match id {
            PatchEntryId::Object(category, key, file) => match patch.get(category, key) {
                Some(m) => (
                    m.key.clone(),
                    format!("{} · {}", m.category, m.sources.join(", ")),
                    m.script.clone(),
                    m.scripts.clone(),
                ),
                None => (key.clone(), file.clone(), t!("This merge is no longer in the patch."), Vec::new()),
            },
            PatchEntryId::File(path) => {
                let sources = patch.get_file(path).map(|f| f.sources.join(", ")).unwrap_or_default();
                let content = patch.read_file(path).unwrap_or_else(|e| tf!("Could not read file: {error}", error = e));
                (path.clone(), sources, content, Vec::new())
            }
        };
        let stale = Self::patch_stale_index(library, id);
        let mut header = row![
            text(title).font(MONO).size(14).wrapping(text::Wrapping::Glyph).width(Fill),
            button(text(t!("Close")).size(12))
                .padding([5, 10])
                .on_press(Message::PatchClosePeek)
                .style(move |_, st| ghost(p.muted, st)),
        ]
        .spacing(8)
        .align_y(iced::Center);
        if let Some(at) = stale {
            let s = &library.stale[at];
            if s.pick.is_some() {
                header = header.push(
                    button(text(t!("Take the new version")).size(12))
                        .padding([5, 10])
                        .on_press(Message::UpdatePick(at))
                        .style(move |_, st| pill(p.accent, p.on_accent, st)),
                );
            }
        }
        let mut pane = column![header, text(subtitle).size(11).color(c(p.muted)).wrapping(text::Wrapping::WordOrGlyph),].spacing(8);
        if !scripts.is_empty() {
            pane = pane.push(text(tf!("Inline scripts: {list}", list = scripts.join(", "))).size(11).color(c(p.muted)));
        }
        if let Some(at) = stale {
            let reasons = library.stale[at].reasons.join(" ");
            if !reasons.is_empty() {
                pane = pane.push(text(reasons).size(12).color(c(p.warning)));
            }
        }
        pane = pane.push(
            container(scrollable(text(body_text).font(MONO).size(12).wrapping(text::Wrapping::WordOrGlyph)).height(Fill))
                .padding(10)
                .width(Fill)
                .height(Fill)
                .style(move |_| surface(p.window, p.on_window, 10.0)),
        );
        pane = pane.push(
            row![
                space().width(Fill),
                button(text(t!("Open in Queue")).size(12))
                    .padding([6, 12])
                    .on_press(Message::OpenMerge(id.object(), id.path().to_owned()))
                    .style(move |_, st| pill(p.container_high, p.on_window, st)),
            ]
            .spacing(8),
        );
        container(pane)
            .padding(16)
            .width(Length::Fixed(420.0))
            .height(Fill)
            .style(move |_| panel(p))
            .into()
    }

    /// Actions on all the outdated merges at once, and on all those saved by
    /// an older version, when there are several of them.
    fn bulk_bar<'a>(&self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let outdated = library.stale.iter().filter(|s| !s.untracked).count();
        let picks = library.stale.iter().filter(|s| !s.untracked && s.pick.is_some()).count();
        let unchecked = library.stale.iter().filter(|s| s.untracked).count();
        let action = |label: String, message: Message, tone: Rgb| -> Element<'a, Message> {
            button(text(label).size(12))
                .padding([6, 12])
                .on_press(message)
                .style(move |_, s| pill(tone, p.on_window, s))
                .into()
        };
        let mut bar = column![].spacing(6);
        if outdated > 1 {
            let mut line = row![
                text(tnf!("{count} outdated merge", "{count} outdated merges", count = outdated))
                    .size(12)
                    .color(c(p.muted))
                    .width(Fill)
            ]
            .spacing(6)
            .align_y(iced::Center);
            if picks > 1 {
                line = line.push(action(
                    tnf!("Use {count} new version", "Use {count} new versions", count = picks),
                    Message::UpdateAllPicks,
                    p.accent,
                ));
            }
            let ai_ready = library.settings.ready_provider().is_some() || library.settings.key_in_keyring;
            let outdated_items: Vec<Item> = self
                .analysis
                .as_ref()
                .map(|a| {
                    library
                        .stale
                        .iter()
                        .filter(|s| !s.untracked)
                        .filter_map(|s| s.object.as_ref())
                        .filter_map(|(cat, key)| a.report.objects.iter().position(|o| &o.category == cat && &o.key == key).map(Item::Object))
                        .collect()
                })
                .unwrap_or_default();
            if ai_ready && !self.merge_all_busy && !outdated_items.is_empty() {
                line = line.push(action(
                    t!("Re-merge outdated with AI"),
                    Message::MergeAll {
                        title: t!("Outdated merges"),
                        items: outdated_items,
                    },
                    p.accent,
                ));
            }
            line = line.push(action(t!("Keep all as they are"), Message::KeepAll(false), p.container_high));
            line = line.push(action(
                tnf!("Remove {count} from the patch", "Remove all {count} from the patch", count = outdated),
                Message::RemoveAll(false),
                p.container_high,
            ));
            bar = bar.push(line);
        }
        if unchecked > 1 {
            let line = row![
                text(tnf!(
                    "{count} merge saved by an older version",
                    "{count} merges saved by an older version",
                    count = unchecked
                ))
                .size(12)
                .color(c(p.muted))
                .width(Fill),
                action(t!("Keep all as they are"), Message::KeepAll(true), p.container_high),
                action(
                    tnf!("Remove {count} from the patch", "Remove all {count} from the patch", count = unchecked),
                    Message::RemoveAll(true),
                    p.container_high
                ),
            ]
            .spacing(6)
            .align_y(iced::Center);
            bar = bar.push(line);
        }
        bar.into()
    }

    /// The button that ignores the open conflict, or stops ignoring it.
    fn ignore_button<'a>(&self, p: &'a Palette) -> Element<'a, Message> {
        let (glyph, label, message) = match self.selected.filter(|item| self.ignored.contains_key(item)) {
            Some(item) => (icons::REVEAL, t!("Stop ignoring"), Message::StopIgnoring(item)),
            None => (icons::HIDE, t!("Ignore…"), Message::OpenIgnore),
        };
        button(centered(
            row![icon(glyph, 16, p.muted), text(label).size(14).color(c(p.muted))]
                .spacing(6)
                .align_y(iced::Center),
            40.0,
        ))
        .padding([0, 14])
        .on_press(message)
        .style(move |_, s| ghost(p.on_window, s))
        .into()
    }

    fn ignored<'a>(&'a self, library: &'a Library, p: &'a Palette) -> Element<'a, Message> {
        let entry = |label: String, detail: String, msg: Message| -> Element<'a, Message> {
            container(
                row![
                    icon(icons::HIDE, 18, p.muted),
                    column![text(label).size(14), text(detail).size(12).color(c(p.muted))].spacing(2).width(Fill),
                    button(text(t!("Show again")).size(13))
                        .padding([8, 14])
                        .on_press(msg)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| panel(p))
            .into()
        };
        let rule_card = |label: String| -> Element<'a, Message> {
            let message = Message::UnignoreRule(label.clone());
            container(
                row![
                    icon(icons::HIDE, 18, p.muted),
                    text(label).size(14).width(Fill),
                    button(text(t!("Edit")).size(13))
                        .padding([8, 14])
                        .on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    button(text(t!("Show again")).size(13))
                        .padding([8, 14])
                        .on_press(message)
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(14)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| panel(p))
            .into()
        };
        let changed_entry = |label: String, detail: String, reasons: &[String], item: Item, key: String| -> Element<'a, Message> {
            container(
                row![
                    icon(icons::WARNING, 18, p.warning),
                    column![
                        row![text(label).size(14), filled_chip(t!("Updated"), p.warning, p.on_warning)]
                            .spacing(8)
                            .align_y(iced::Center),
                        text(detail).size(12).color(c(p.muted)),
                        text(reasons.join("; ")).size(12).color(c(p.warning)),
                    ]
                    .spacing(2)
                    .width(Fill),
                    button(text(t!("Open")).size(13))
                        .padding([8, 14])
                        .on_press(Message::Select(item))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    button(text(t!("Ignore again")).size(13))
                        .padding([8, 14])
                        .on_press(Message::Reignore(item))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    button(text(t!("Show again")).size(13))
                        .padding([8, 14])
                        .on_press(Message::UnignoreKey(key))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                ]
                .spacing(10)
                .align_y(iced::Center),
            )
            .padding([12, 16])
            .style(move |_| panel(p))
            .into()
        };
        let mut changed_by_key: HashMap<String, (Item, &[String])> = HashMap::new();
        if let Some(a) = &self.analysis {
            for (&item, reasons) in &self.changed_ignored {
                let key = match item {
                    Item::Object(i) => {
                        let c = &a.report.objects[i];
                        if library.merged(&c.category, &c.key) {
                            continue;
                        }
                        scan::object_key(&c.category, &c.key)
                    }
                    Item::File(i) => {
                        let f = &a.report.files[i];
                        if library.merged_file(&f.path) {
                            continue;
                        }
                        scan::file_key(&f.path)
                    }
                };
                changed_by_key.insert(key, (item, reasons.as_slice()));
            }
        }
        let is_conflict_ignore_key = |k: &str| !k.starts_with("script-check:") && !k.starts_with(crate::behind_view::ACK_PREFIX);
        let has_ignored_conflicts = library.settings.ignored.iter().any(|k| is_conflict_ignore_key(k));
        let mut list = column![].spacing(8);
        for key in library.settings.ignored.iter().filter(|k| is_conflict_ignore_key(k)) {
            if let Some(&(item, reasons)) = changed_by_key.get(key) {
                let (label, detail) = describe_key(key);
                list = list.push(changed_entry(label, detail, reasons, item, key.clone()));
            }
        }
        for key in library.settings.ignored.iter().filter(|k| is_conflict_ignore_key(k)) {
            if !changed_by_key.contains_key(key) {
                let (label, detail) = describe_key(key);
                list = list.push(entry(label, detail, Message::UnignoreKey(key.clone())));
            }
        }
        let rules = Rules::parse(&library.settings.ignore_rules);
        let lines: Vec<&str> = library.settings.ignore_rules.lines().collect();
        for shown in rules.shown() {
            let raw = lines.get(shown.line).copied().unwrap_or(shown.pattern.as_str()).trim().to_owned();
            list = list.push(rule_card(raw));
        }
        if let Some(a) = &self.analysis {
            let mut hidden: Vec<(String, usize)> = a
                .report
                .objects
                .iter()
                .filter_map(|c| rules.hiding_object(c, &a.names).map(|line| (c.key.clone(), line)))
                .chain(
                    a.report
                        .files
                        .iter()
                        .filter_map(|c| rules.hiding_file(c, &a.names).map(|line| (c.path.clone(), line))),
                )
                .take(60)
                .collect();
            hidden.sort_by_key(|(_, line)| *line);
            for (label, line) in hidden {
                list = list.push(entry(label, tf!("Ignored by rule {line}", line = line + 1), Message::OpenRules));
            }
        }
        if !has_ignored_conflicts && rules.is_empty() {
            list = list.push(
                text(t!("Nothing ignored yet. Ignore a conflict from its action bar."))
                    .size(13)
                    .color(c(p.muted)),
            );
        }
        container(
            column![
                row![
                    text(t!("Ignored")).size(20),
                    space().width(Fill),
                    button(text(t!("Restore all")).size(13))
                        .padding([8, 14])
                        .on_press_maybe((has_ignored_conflicts || !rules.is_empty()).then_some(Message::RestoreAllIgnored))
                        .style(move |_, s| pill(p.container_high, p.on_window, s)),
                    button(text(t!("Edit rules…")).size(13))
                        .padding([8, 14])
                        .on_press_maybe(self.analysis.is_some().then_some(Message::OpenRules))
                        .style(move |_, s| pill(p.container_high, p.on_window, s))
                ]
                .spacing(8)
                .align_y(iced::Center),
                text(t!("What keeps conflicts out of the queue: single conflicts, whole folders, and ignore rules."))
                    .size(13)
                    .color(c(p.muted)),
                scrollable(list).height(Fill)
            ]
            .spacing(12)
            .max_width(760),
        )
        .padding(20)
        .width(Fill)
        .height(Fill)
        .style(move |_| card(p))
        .into()
    }
}

pub(super) fn banner<'a>(p: &'a Palette, message: String) -> Element<'a, Message> {
    container(row![icon(icons::INFO, 20, p.accent), text(message).size(13)].spacing(12).align_y(iced::Center))
        .padding([14, 16])
        .width(Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(alpha(p.accent, 0.14))),
            ..panel(p)
        })
        .into()
}

/// A banner for a validation problem the player has to decide about.
pub(super) fn warning_banner<'a>(p: &'a Palette, message: String) -> Element<'a, Message> {
    container(
        row![icon(icons::WARNING, 20, p.warning), text(message).size(13).color(c(p.warning))]
            .spacing(12)
            .align_y(iced::Center),
    )
    .padding([14, 16])
    .width(Fill)
    .style(move |_| container::Style {
        background: Some(Background::Color(alpha(p.warning, 0.14))),
        ..panel(p)
    })
    .into()
}

fn stale_index(library: &Library, analysis: Option<&Analysis>, item: Item) -> Option<usize> {
    let a = analysis?;
    match item {
        Item::Object(i) => {
            let obj = a.report.objects.get(i)?;
            library
                .stale
                .iter()
                .position(|s| s.object.as_ref().is_some_and(|(cat, key)| cat == &obj.category && key == &obj.key))
        }
        Item::File(i) => {
            let file = a.report.files.get(i)?;
            library
                .stale
                .iter()
                .position(|s| s.object.is_none() && conflicts::vfs_paths_equal(&s.path, &file.path))
        }
    }
}

fn patch_category_icon(category: Option<&str>) -> &'static [u8] {
    let Some(cat) = category else {
        return icons::FOLDER;
    };
    if cat.contains("events") {
        icons::PLAY
    } else if cat.contains("localisation") {
        icons::LIST
    } else if cat.contains("scripted_") {
        icons::TOOLS
    } else if cat.contains("buildings") || cat.contains("districts") {
        icons::COLLECTIONS
    } else if cat.contains("policies") || cat.contains("edicts") {
        icons::SETTINGS
    } else {
        icons::SWAP
    }
}
