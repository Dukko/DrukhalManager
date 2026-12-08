//! Derived from iced_widget 0.14.2 `text_editor.rs`
//! (Copyright 2019 Héctor Ramón, Iced contributors; MIT License).
//! Adds per-line background colours and a right-click that reports the
//! logical line under the pointer.

use iced::advanced::clipboard::{self, Clipboard};
use iced::advanced::graphics::text::Editor as GraphicsEditor;
use iced::advanced::input_method;
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer;
use iced::advanced::text::editor::Editor as _;
use iced::advanced::text::highlighter::{self, Highlighter};
use iced::advanced::text::{self, LineHeight, Text, Wrapping};
use iced::advanced::widget::operation;
use iced::advanced::widget::{self, Widget};
use iced::advanced::{InputMethod, Shell};
use iced::alignment;
use iced::time::{Duration, Instant};
use iced::widget::text_editor::{Action, Binding, Catalog, Cursor, Edit, KeyPress, Line, LineEnding, Selection, Status, Style, StyleFn};
use iced::{Background, Border, Color, Element, Event, Length, Padding, Pixels, Point, Rectangle, Size, Vector, keyboard, window};

use std::any::Any;
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::ops;
use std::ops::DerefMut;
use std::sync::Arc;

type KeyBinding<'a, Message> = Box<dyn Fn(KeyPress) -> Option<Binding<Message>> + 'a>;

/// Caret distance from a viewport edge that horizontal following keeps.
const CARET_MARGIN: f32 = 16.0;

/// Pixels a horizontal wheel notch scrolls.
const WHEEL_COLUMN_PX: f32 = 40.0;

/// Gutter width reserved when line numbers are enabled.
const GUTTER_WIDTH: f32 = 46.0;

/// A clickable pill rendered at the right edge of a logical line inside the editor.
#[derive(Debug, Clone)]
pub struct InlineAction {
    pub label: String,
    pub bg: Color,
    pub fg: Color,
    pub border: Color,
}

/// A multi-line text editor that can paint a background behind logical
/// lines and report which line was right-clicked.
pub struct TextEditor<'a, Highlighter, Message, Theme = iced::Theme, Renderer = iced::Renderer>
where
    Highlighter: text::Highlighter,
    Theme: Catalog,
    Renderer: text::Renderer,
{
    id: Option<widget::Id>,
    content: &'a Content<Renderer>,
    placeholder: Option<text::Fragment<'a>>,
    font: Option<Renderer::Font>,
    text_size: Option<Pixels>,
    line_height: LineHeight,
    width: Length,
    height: Length,
    min_height: f32,
    max_height: f32,
    padding: Padding,
    wrapping: Wrapping,
    class: Theme::Class<'a>,
    key_binding: Option<KeyBinding<'a, Message>>,
    on_edit: Option<Box<dyn Fn(Action) -> Message + 'a>>,
    on_right_click: Option<Box<dyn Fn(usize) -> Message + 'a>>,
    line_backgrounds: Vec<Option<Color>>,
    line_numbers: bool,
    gutter_bg: Option<Color>,
    gutter_sep: Option<Color>,
    gutter_num: Option<Color>,
    gutter_bars: Vec<Option<Color>>,
    inline_actions: Vec<Option<InlineAction>>,
    on_inline_action: Option<Box<dyn Fn(usize) -> Message + 'a>>,
    highlighter_settings: Highlighter::Settings,
    highlighter_format: fn(&Highlighter::Highlight, &Theme) -> highlighter::Format<Renderer::Font>,
    last_status: Option<Status>,
}

/// Creates a [`TextEditor`] with the given [`Content`].
pub fn code_editor<'a, Message, Theme, Renderer>(content: &'a Content<Renderer>) -> TextEditor<'a, highlighter::PlainText, Message, Theme, Renderer>
where
    Theme: Catalog,
    Renderer: text::Renderer,
{
    TextEditor::new(content)
}

impl<'a, Message, Theme, Renderer> TextEditor<'a, highlighter::PlainText, Message, Theme, Renderer>
where
    Theme: Catalog,
    Renderer: text::Renderer,
{
    fn new(content: &'a Content<Renderer>) -> Self {
        Self {
            id: None,
            content,
            placeholder: None,
            font: None,
            text_size: None,
            line_height: LineHeight::default(),
            width: Length::Fill,
            height: Length::Shrink,
            min_height: 0.0,
            max_height: f32::INFINITY,
            padding: Padding::new(5.0),
            wrapping: Wrapping::default(),
            class: <Theme as Catalog>::default(),
            key_binding: None,
            on_edit: None,
            on_right_click: None,
            line_backgrounds: Vec::new(),
            line_numbers: false,
            gutter_bg: None,
            gutter_sep: None,
            gutter_num: None,
            gutter_bars: Vec::new(),
            inline_actions: Vec::new(),
            on_inline_action: None,
            highlighter_settings: (),
            highlighter_format: |_highlight, _theme| highlighter::Format::default(),
            last_status: None,
        }
    }

    /// Sets the [`widget::Id`] of the [`TextEditor`].
    pub fn id(mut self, id: impl Into<widget::Id>) -> Self {
        self.id = Some(id.into());
        self
    }
}

impl<'a, Highlighter, Message, Theme, Renderer> TextEditor<'a, Highlighter, Message, Theme, Renderer>
where
    Highlighter: text::Highlighter,
    Theme: Catalog,
    Renderer: text::Renderer,
{
    /// Sets the placeholder of the [`TextEditor`].
    pub fn placeholder(mut self, placeholder: impl text::IntoFragment<'a>) -> Self {
        self.placeholder = Some(placeholder.into_fragment());
        self
    }

    /// Sets the width of the [`TextEditor`].
    pub fn width(mut self, width: impl Into<Pixels>) -> Self {
        self.width = Length::from(width.into());
        self
    }

    /// Sets the height of the [`TextEditor`].
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    /// Sets the minimum height of the [`TextEditor`].
    pub fn min_height(mut self, min_height: impl Into<Pixels>) -> Self {
        self.min_height = min_height.into().0;
        self
    }

    /// Sets the maximum height of the [`TextEditor`].
    pub fn max_height(mut self, max_height: impl Into<Pixels>) -> Self {
        self.max_height = max_height.into().0;
        self
    }

    /// Sets the message produced when an action is performed in the
    /// [`TextEditor`]. Without it the [`TextEditor`] is disabled.
    pub fn on_action(mut self, on_edit: impl Fn(Action) -> Message + 'a) -> Self {
        self.on_edit = Some(Box::new(on_edit));
        self
    }

    /// Sets the message produced with the logical (buffer) line index under
    /// the pointer on a right-click. Does not move the text cursor and works
    /// without [`on_action`](Self::on_action).
    pub fn on_right_click(mut self, f: impl Fn(usize) -> Message + 'a) -> Self {
        self.on_right_click = Some(Box::new(f));
        self
    }

    /// Sets one optional background colour per logical (buffer) line. Lines
    /// past the end of the vector have no background.
    pub fn line_backgrounds(mut self, colors: Vec<Option<Color>>) -> Self {
        self.line_backgrounds = colors;
        self
    }

    /// Shows 1-based line numbers in a left gutter.
    pub fn line_numbers(mut self, show: bool) -> Self {
        self.line_numbers = show;
        self
    }

    /// Sets the gutter's background, separator line, and line-number colours.
    pub fn gutter_style(mut self, bg: Color, sep: Color, num: Color) -> Self {
        self.gutter_bg = Some(bg);
        self.gutter_sep = Some(sep);
        self.gutter_num = Some(num);
        self
    }

    /// Sets one optional vertical indicator bar colour per logical line in the gutter.
    pub fn gutter_bars(mut self, colors: Vec<Option<Color>>) -> Self {
        self.gutter_bars = colors;
        self
    }

    /// Sets clickable right-aligned pills on specific logical lines.
    pub fn inline_actions(mut self, actions: Vec<Option<InlineAction>>) -> Self {
        self.inline_actions = actions;
        self
    }

    /// Called with the logical line index when an inline action pill is clicked.
    pub fn on_inline_action(mut self, f: impl Fn(usize) -> Message + 'a) -> Self {
        self.on_inline_action = Some(Box::new(f));
        self
    }

    /// Sets the [`Font`] of the [`TextEditor`].
    ///
    /// [`Font`]: text::Renderer::Font
    pub fn font(mut self, font: impl Into<Renderer::Font>) -> Self {
        self.font = Some(font.into());
        self
    }

    /// Sets the text size of the [`TextEditor`].
    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.text_size = Some(size.into());
        self
    }

    /// Sets the [`LineHeight`] of the [`TextEditor`].
    pub fn line_height(mut self, line_height: impl Into<text::LineHeight>) -> Self {
        self.line_height = line_height.into();
        self
    }

    /// Sets the [`Padding`] of the [`TextEditor`].
    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self
    }

    /// Sets the [`Wrapping`] strategy of the [`TextEditor`].
    pub fn wrapping(mut self, wrapping: Wrapping) -> Self {
        self.wrapping = wrapping;
        self
    }

    /// Highlights the [`TextEditor`] with the given [`Highlighter`] and
    /// a strategy to turn its highlights into some text format.
    pub fn highlight_with<H: text::Highlighter>(
        self,
        settings: H::Settings,
        to_format: fn(&H::Highlight, &Theme) -> highlighter::Format<Renderer::Font>,
    ) -> TextEditor<'a, H, Message, Theme, Renderer> {
        TextEditor {
            id: self.id,
            content: self.content,
            placeholder: self.placeholder,
            font: self.font,
            text_size: self.text_size,
            line_height: self.line_height,
            width: self.width,
            height: self.height,
            min_height: self.min_height,
            max_height: self.max_height,
            padding: self.padding,
            wrapping: self.wrapping,
            class: self.class,
            key_binding: self.key_binding,
            on_edit: self.on_edit,
            on_right_click: self.on_right_click,
            line_backgrounds: self.line_backgrounds,
            line_numbers: self.line_numbers,
            gutter_bg: self.gutter_bg,
            gutter_sep: self.gutter_sep,
            gutter_num: self.gutter_num,
            gutter_bars: self.gutter_bars,
            inline_actions: self.inline_actions,
            on_inline_action: self.on_inline_action,
            highlighter_settings: settings,
            highlighter_format: to_format,
            last_status: self.last_status,
        }
    }

    /// Sets the closure to produce key bindings on key presses.
    ///
    /// See [`Binding`] for the list of available bindings.
    pub fn key_binding(mut self, key_binding: impl Fn(KeyPress) -> Option<Binding<Message>> + 'a) -> Self {
        self.key_binding = Some(Box::new(key_binding));
        self
    }

    /// Sets the style of the [`TextEditor`].
    #[must_use]
    pub fn style(mut self, style: impl Fn(&Theme, Status) -> Style + 'a) -> Self
    where
        Theme::Class<'a>: From<StyleFn<'a, Theme>>,
    {
        self.class = (Box::new(style) as StyleFn<'a, Theme>).into();
        self
    }

    /// Sets the style class of the [`TextEditor`].
    #[must_use]
    pub fn class(mut self, class: impl Into<Theme::Class<'a>>) -> Self {
        self.class = class.into();
        self
    }

    fn gutter_width(&self) -> f32 {
        if self.line_numbers { GUTTER_WIDTH } else { 0.0 }
    }

    fn text_padding(&self) -> Padding {
        let mut padding = self.padding;
        padding.left += self.gutter_width();
        padding
    }

    fn inline_action_rect(&self, bounds: Rectangle, scroll: Scroll, line: usize, label: &str, has_vscrollbar: bool) -> Option<Rectangle> {
        let text_bounds = bounds.shrink(self.text_padding());
        let top = line_top(text_bounds.y, line, scroll.line, scroll.vertical, scroll.line_height);
        if top + scroll.line_height <= text_bounds.y || top >= text_bounds.y + text_bounds.height {
            return None;
        }
        let h = (scroll.line_height - 4.0).clamp(16.0, scroll.line_height);
        let y = top + (scroll.line_height - h) / 2.0;
        let w = (label.chars().count() as f32 * 7.2 + 18.0).clamp(52.0, 96.0);
        let right_margin = if has_vscrollbar { 14.0 } else { 8.0 };
        let x = bounds.x + bounds.width - w - right_margin;
        if x < text_bounds.x + 20.0 {
            return None;
        }
        Some(Rectangle::new(Point::new(x, y), Size::new(w, h)))
    }

    fn hit_inline_action(&self, bounds: Rectangle, point: Point, has_vscrollbar: bool) -> Option<usize> {
        if self.inline_actions.is_empty() || self.on_inline_action.is_none() {
            return None;
        }
        let internal = self.content.0.borrow();
        let scroll = scroll_of(&internal.editor)?;
        let line_count = internal.editor.line_count();
        let text_bounds = bounds.shrink(self.text_padding());
        let text_bottom = text_bounds.y + text_bounds.height;
        for line in scroll.line..line_count {
            let top = line_top(text_bounds.y, line, scroll.line, scroll.vertical, scroll.line_height);
            if top >= text_bottom {
                break;
            }
            if let Some(Some(action)) = self.inline_actions.get(line)
                && let Some(rect) = self.inline_action_rect(bounds, scroll, line, &action.label, has_vscrollbar)
                && rect.contains(point)
            {
                return Some(line);
            }
        }
        None
    }

    fn line_at_point(&self, bounds: Rectangle, y: f32) -> Option<usize> {
        let internal = self.content.0.borrow();
        let scroll = scroll_of(&internal.editor)?;

        line_at(
            y,
            bounds.y + self.padding.top,
            scroll.line,
            scroll.vertical,
            scroll.line_height,
            internal.editor.line_count(),
        )
    }

    /// Geometry of the vertical scrollbar, if the text doesn't fit. The
    /// renderer's editor owns the scroll state, so this mirrors it.
    fn scrollbar(&self, bounds: Rectangle) -> Option<Scrollbar> {
        let internal = self.content.0.borrow();
        let scroll = scroll_of(&internal.editor)?;
        let line_count = internal.editor.line_count();
        let text_bounds = bounds.shrink(self.text_padding());
        let visible = (text_bounds.height / scroll.line_height).max(1.0);
        let max_top = (line_count as f32 - visible).max(0.0);

        if max_top <= 0.0 {
            return None;
        }

        let width = 8.0;
        let track = Rectangle::new(
            Point::new(bounds.x + bounds.width - width - 2.0, text_bounds.y),
            Size::new(width, text_bounds.height),
        );
        let thumb_height = (visible / line_count as f32 * track.height).max(24.0).min(track.height);
        let top = scroll.line as f32 + scroll.vertical / scroll.line_height;
        let thumb = Rectangle::new(
            Point::new(track.x, track.y + top / max_top * (track.height - thumb_height)),
            Size::new(track.width, thumb_height),
        );

        Some(Scrollbar { track, thumb, top, max_top })
    }

    /// Largest horizontal offset that keeps the viewport over the text. Only
    /// `Wrapping::None` text overflows horizontally.
    fn max_horizontal(&self, content_width: f32, text_width: f32) -> f32 {
        if self.wrapping == Wrapping::None {
            (content_width - text_width).max(0.0)
        } else {
            0.0
        }
    }

    /// Geometry of the horizontal scrollbar along the bottom of the text, if
    /// the widest line overflows. `vertical` reserves the corner that the
    /// vertical scrollbar occupies.
    fn horizontal_scrollbar(&self, bounds: Rectangle, vertical: bool) -> Option<HScrollbar> {
        let internal = self.content.0.borrow();
        let text_bounds = bounds.shrink(self.text_padding());
        let max_offset = self.max_horizontal(internal.content_width, text_bounds.width);

        if max_offset <= 0.0 {
            return None;
        }

        let height = 8.0;
        let corner = if vertical { 10.0 } else { 0.0 };
        let track = Rectangle::new(
            Point::new(text_bounds.x, bounds.y + bounds.height - height - 1.0),
            Size::new((text_bounds.width - corner).max(0.0), height),
        );
        let thumb_width = (text_bounds.width / internal.content_width * track.width).max(24.0).min(track.width);
        let offset = internal.horizontal.clamp(0.0, max_offset);
        let thumb = Rectangle::new(
            Point::new(track.x + offset / max_offset * (track.width - thumb_width), track.y),
            Size::new(thumb_width, track.height),
        );

        Some(HScrollbar { track, thumb, max_offset })
    }

    fn input_method<'b>(&self, state: &'b State<Highlighter>, renderer: &Renderer, layout: Layout<'_>) -> InputMethod<&'b str> {
        let Some(Focus { is_window_focused: true, .. }) = &state.focus else {
            return InputMethod::Disabled;
        };

        let bounds = layout.bounds();
        let internal = self.content.0.borrow_mut();

        let text_bounds = bounds.shrink(self.text_padding());
        let translation = text_bounds.position() - Point::ORIGIN;

        let cursor = match internal.editor.selection() {
            Selection::Caret(position) => position,
            Selection::Range(ranges) => ranges.first().cloned().unwrap_or_default().position(),
        };

        let line_height = self.line_height.to_absolute(self.text_size.unwrap_or_else(|| renderer.default_size()));

        let position = cursor + translation - Vector::new(internal.horizontal, 0.0);

        InputMethod::Enabled {
            cursor: Rectangle::new(position, Size::new(1.0, f32::from(line_height))),
            purpose: input_method::Purpose::Normal,
            preedit: state.preedit.as_ref().map(input_method::Preedit::as_ref),
        }
    }
}

/// The content of a [`TextEditor`].
pub struct Content<R = iced::Renderer>(RefCell<Internal<R>>)
where
    R: text::Renderer;

struct Internal<R>
where
    R: text::Renderer,
{
    editor: R::Editor,
    /// Pixel offset of the viewport from the text origin, kept within
    /// `0..=content_width - text width`.
    horizontal: f32,
    /// Widest laid-out line seen so far. Shaping is lazy, so this only grows
    /// until edits; keeping the maximum stops the thumb jumping on scroll.
    content_width: f32,
    /// Recomputes `content_width` on the next layout when text has changed.
    width_dirty: bool,
    /// Set by caret-moving actions so the next layout scrolls the caret into
    /// view. Wheel and scrollbar scrolling leave it clear.
    follow_caret: bool,
}

// Mirrors iced's `text_editor::Content`; not every method is used here.
#[allow(dead_code)]
impl<R> Content<R>
where
    R: text::Renderer,
{
    /// Creates an empty [`Content`].
    pub fn new() -> Self {
        Self::with_text("")
    }

    /// Creates a [`Content`] with the given text.
    pub fn with_text(text: &str) -> Self {
        Self(RefCell::new(Internal {
            editor: R::Editor::with_text(text),
            horizontal: 0.0,
            content_width: 0.0,
            width_dirty: true,
            follow_caret: false,
        }))
    }

    /// Performs an [`Action`] on the [`Content`].
    pub fn perform(&mut self, action: Action) {
        let internal = self.0.get_mut();

        if matches!(action, Action::Edit(_)) {
            internal.width_dirty = true;
        }
        internal.follow_caret = !matches!(action, Action::Scroll { .. });
        internal.editor.perform(action);
    }

    /// The line at the top of the viewport, fractional while scrolled
    /// between lines. `None` where the renderer's editor doesn't expose it.
    pub fn scroll_top(&self) -> Option<f32> {
        let scroll = scroll_of(&self.0.borrow().editor)?;
        Some(scroll.line as f32 + scroll.vertical / scroll.line_height)
    }

    /// Scrolls so `line` is at the top, as far as the text allows.
    pub fn scroll_to_line(&mut self, line: usize) {
        let Some(top) = self.scroll_top() else { return };
        let lines = (line as f32 - top).round() as i32;
        if lines != 0 {
            self.perform(Action::Scroll { lines });
        }
    }

    /// Moves the current cursor to reflect the given one.
    pub fn move_to(&mut self, cursor: Cursor) {
        let internal = self.0.get_mut();

        internal.follow_caret = true;
        internal.editor.move_to(cursor);
    }

    /// Returns the current cursor position of the [`Content`].
    pub fn cursor(&self) -> Cursor {
        self.0.borrow().editor.cursor()
    }

    /// Returns the amount of lines of the [`Content`].
    pub fn line_count(&self) -> usize {
        self.0.borrow().editor.line_count()
    }

    /// Returns the text of the line at the given index, if it exists.
    pub fn line(&self, index: usize) -> Option<Line<'_>> {
        let internal = self.0.borrow();
        let line = internal.editor.line(index)?;

        Some(Line {
            text: Cow::Owned(line.text.into_owned()),
            ending: line.ending,
        })
    }

    /// Returns an iterator of the text of the lines in the [`Content`].
    pub fn lines(&self) -> impl Iterator<Item = Line<'_>> {
        (0..).map(|i| self.line(i)).take_while(Option::is_some).flatten()
    }

    /// Returns the text of the [`Content`].
    pub fn text(&self) -> String {
        let mut contents = String::new();
        let mut lines = self.lines().peekable();

        while let Some(line) = lines.next() {
            contents.push_str(&line.text);

            if lines.peek().is_some() {
                contents.push_str(if line.ending == LineEnding::None {
                    LineEnding::default().as_str()
                } else {
                    line.ending.as_str()
                });
            }
        }

        contents
    }

    /// Returns the selected text of the [`Content`].
    pub fn selection(&self) -> Option<String> {
        self.0.borrow().editor.copy()
    }

    /// Returns the kind of [`LineEnding`] used for separating lines in the [`Content`].
    pub fn line_ending(&self) -> Option<LineEnding> {
        Some(self.line(0)?.ending)
    }

    /// Returns whether or not the [`Content`] is empty.
    pub fn is_empty(&self) -> bool {
        self.0.borrow().editor.is_empty()
    }
}

impl<Renderer> Clone for Content<Renderer>
where
    Renderer: text::Renderer,
{
    fn clone(&self) -> Self {
        Self::with_text(&self.text())
    }
}

impl<Renderer> Default for Content<Renderer>
where
    Renderer: text::Renderer,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<Renderer> fmt::Debug for Content<Renderer>
where
    Renderer: text::Renderer,
    Renderer::Editor: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let internal = self.0.borrow();

        f.debug_struct("Content").field("editor", &internal.editor).finish()
    }
}

#[derive(Debug)]
struct State<Highlighter: text::Highlighter> {
    focus: Option<Focus>,
    preedit: Option<iced::advanced::input_method::Preedit>,
    last_click: Option<mouse::Click>,
    drag_click: Option<mouse::click::Kind>,
    partial_scroll: f32,
    scrollbar_drag: bool,
    hscrollbar_drag: bool,
    modifiers: keyboard::Modifiers,
    last_theme: RefCell<Option<String>>,
    highlighter: RefCell<Highlighter>,
    highlighter_settings: Highlighter::Settings,
    highlighter_format_address: usize,
}

#[derive(Debug, Clone)]
struct Focus {
    updated_at: Instant,
    now: Instant,
    is_window_focused: bool,
}

impl Focus {
    const CURSOR_BLINK_INTERVAL_MILLIS: u128 = 500;

    fn now() -> Self {
        let now = Instant::now();

        Self {
            updated_at: now,
            now,
            is_window_focused: true,
        }
    }

    fn is_cursor_visible(&self) -> bool {
        self.is_window_focused && ((self.now - self.updated_at).as_millis() / Self::CURSOR_BLINK_INTERVAL_MILLIS).is_multiple_of(2)
    }
}

impl<Highlighter: text::Highlighter> operation::Focusable for State<Highlighter> {
    fn is_focused(&self) -> bool {
        self.focus.is_some()
    }

    fn focus(&mut self) {
        self.focus = Some(Focus::now());
    }

    fn unfocus(&mut self) {
        self.focus = None;
    }
}

/// The editor's vertical scrollbar. `top` and `max_top` are in lines.
#[derive(Clone, Copy)]
struct Scrollbar {
    track: Rectangle,
    thumb: Rectangle,
    top: f32,
    max_top: f32,
}

impl Scrollbar {
    /// Scroll top that puts the thumb under a pointer at `y`.
    fn top_at(&self, y: f32) -> f32 {
        let usable = (self.track.height - self.thumb.height).max(1.0);
        ((y - self.track.y - self.thumb.height / 2.0) / usable).clamp(0.0, 1.0) * self.max_top
    }
}

/// The editor's horizontal scrollbar. `max_offset` is in pixels.
#[derive(Clone, Copy)]
struct HScrollbar {
    track: Rectangle,
    thumb: Rectangle,
    max_offset: f32,
}

impl HScrollbar {
    /// Scroll offset that puts the thumb under a pointer at `x`.
    fn offset_at(&self, x: f32) -> f32 {
        let usable = (self.track.width - self.thumb.width).max(1.0);
        ((x - self.track.x - self.thumb.width / 2.0) / usable).clamp(0.0, 1.0) * self.max_offset
    }
}

/// Horizontal offset that keeps `caret_x` inside the viewport, leaving
/// `CARET_MARGIN` to spare at the edges where possible.
fn follow_offset(offset: f32, caret_x: f32, visible_width: f32) -> f32 {
    let margin = CARET_MARGIN.min(visible_width / 2.0);

    if caret_x < offset + margin {
        (caret_x - margin).max(0.0)
    } else if caret_x > offset + visible_width - margin {
        caret_x - visible_width + margin
    } else {
        offset
    }
}

/// Caret x in text coordinates. A range is measured to its last rectangle's
/// end, which is the caret for a forward selection.
fn caret_x(selection: Selection) -> f32 {
    match selection {
        Selection::Caret(position) => position.x,
        Selection::Range(ranges) => ranges.last().map_or(0.0, |range| range.x + range.width),
    }
}

/// Widest laid-out line of the editor's buffer. Lines that were never shaped
/// have no layout and are skipped.
fn widest_line<E: Any>(editor: &E) -> Option<f32> {
    let editor = (editor as &dyn Any).downcast_ref::<GraphicsEditor>()?;

    Some(
        editor
            .buffer()
            .lines
            .iter()
            .filter_map(|line| line.layout_opt())
            .flatten()
            .map(|layout| layout.w)
            .fold(0.0, f32::max),
    )
}

/// Scroll position and line metrics of the editor's buffer.
#[derive(Clone, Copy)]
struct Scroll {
    line: usize,
    vertical: f32,
    line_height: f32,
}

/// Reads the scroll state from the renderer's editor. Only the graphics
/// renderer's `Editor` exposes its buffer, so other renderers yield `None`.
fn scroll_of<E: Any>(editor: &E) -> Option<Scroll> {
    let editor = (editor as &dyn Any).downcast_ref::<GraphicsEditor>()?;
    let buffer = editor.buffer();
    let scroll = buffer.scroll();

    Some(Scroll {
        line: scroll.line,
        vertical: scroll.vertical,
        line_height: buffer.metrics().line_height,
    })
}

/// Top y of a logical line. Assumes `Wrapping::None`, so each logical line is
/// one visual line.
fn line_top(text_top: f32, line: usize, scroll_line: usize, vertical: f32, line_height: f32) -> f32 {
    text_top + (line as f32 - scroll_line as f32) * line_height - vertical
}

/// Logical line under the pointer at `y`, clamped to `scroll_line` above the
/// text; `None` below the last line.
fn line_at(y: f32, text_top: f32, scroll_line: usize, vertical: f32, line_height: f32, line_count: usize) -> Option<usize> {
    let offset = ((y - text_top + vertical) / line_height).floor().max(0.0);
    let line = scroll_line + offset as usize;

    (line < line_count).then_some(line)
}

impl<Highlighter, Message, Theme, Renderer> Widget<Message, Theme, Renderer> for TextEditor<'_, Highlighter, Message, Theme, Renderer>
where
    Highlighter: text::Highlighter,
    Theme: Catalog,
    Renderer: text::Renderer,
{
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<State<Highlighter>>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(State {
            focus: None,
            preedit: None,
            last_click: None,
            drag_click: None,
            partial_scroll: 0.0,
            scrollbar_drag: false,
            hscrollbar_drag: false,
            modifiers: keyboard::Modifiers::default(),
            last_theme: RefCell::default(),
            highlighter: RefCell::new(Highlighter::new(&self.highlighter_settings)),
            highlighter_settings: self.highlighter_settings.clone(),
            highlighter_format_address: self.highlighter_format as usize,
        })
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: self.height,
        }
    }

    fn layout(&mut self, tree: &mut widget::Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        let mut internal = self.content.0.borrow_mut();
        let state = tree.state.downcast_mut::<State<Highlighter>>();

        if state.highlighter_format_address != self.highlighter_format as usize {
            state.highlighter.borrow_mut().change_line(0);

            state.highlighter_format_address = self.highlighter_format as usize;
        }

        if state.highlighter_settings != self.highlighter_settings {
            state.highlighter.borrow_mut().update(&self.highlighter_settings);

            state.highlighter_settings = self.highlighter_settings.clone();
        }

        let limits = limits
            .width(self.width)
            .height(self.height)
            .min_height(self.min_height)
            .max_height(self.max_height);

        let padding = self.text_padding();
        let text_area = limits.shrink(padding).max();

        internal.editor.update(
            text_area,
            self.font.unwrap_or_else(|| renderer.default_font()),
            self.text_size.unwrap_or_else(|| renderer.default_size()),
            self.line_height,
            self.wrapping,
            state.highlighter.borrow_mut().deref_mut(),
        );

        if std::mem::take(&mut internal.width_dirty) {
            internal.content_width = 0.0;
        }
        internal.content_width = internal.content_width.max(widest_line(&internal.editor).unwrap_or(0.0));

        if std::mem::take(&mut internal.follow_caret) {
            let caret = caret_x(internal.editor.selection());

            internal.horizontal = follow_offset(internal.horizontal, caret, text_area.width);
        }

        let max_offset = self.max_horizontal(internal.content_width, text_area.width);
        internal.horizontal = internal.horizontal.clamp(0.0, max_offset);

        match self.height {
            Length::Fill | Length::FillPortion(_) | Length::Fixed(_) => layout::Node::new(limits.max()),
            Length::Shrink => {
                let min_bounds = internal.editor.min_bounds();

                layout::Node::new(limits.height(min_bounds.height).max().expand(Size::new(0.0, padding.y())))
            }
        }
    }

    fn update(
        &mut self,
        tree: &mut widget::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let text_padding = self.text_padding();
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && let Some(on_inline) = self.on_inline_action.as_deref()
            && let Some(point) = cursor.position().filter(|_| cursor.is_over(layout.bounds()))
            && let has_vbar = self.scrollbar(layout.bounds()).is_some()
            && let Some(line) = self.hit_inline_action(layout.bounds(), point, has_vbar)
        {
            shell.publish(on_inline(line));
            shell.capture_event();
            return;
        }

        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) = event
            && let Some(on_right_click) = self.on_right_click.as_deref()
            && let Some(point) = cursor.position().filter(|_| cursor.is_over(layout.bounds()))
            && let Some(line) = self.line_at_point(layout.bounds(), point.y)
        {
            if let Some(on_edit) = self.on_edit.as_ref() {
                let horizontal = self.content.0.borrow().horizontal;
                let local = point - Vector::new(layout.bounds().x + text_padding.left - horizontal, layout.bounds().y + text_padding.top);
                let inside = match self.content.0.borrow().editor.selection() {
                    Selection::Range(ranges) => ranges.iter().any(|range| range.contains(local)),
                    Selection::Caret(_) => false,
                };

                // A right-click inside the selection keeps it; elsewhere it
                // moves the caret like a left click, without starting a drag.
                if !inside {
                    shell.publish(on_edit(Action::Click(local)));
                }
            }

            shell.publish(on_right_click(line));
            shell.capture_event();
        }

        let Some(on_edit) = self.on_edit.as_ref() else {
            return;
        };

        let state = tree.state.downcast_mut::<State<Highlighter>>();

        if let Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            state.modifiers = *modifiers;
        }

        // Dragging a scrollbar scrolls the editor without moving the caret.
        let bounds = layout.bounds();
        let bar = self.scrollbar(bounds);
        let on_bar = bar.filter(|bar| cursor.position().is_some_and(|p| bar.track.contains(p)));
        let hbar = self.horizontal_scrollbar(bounds, bar.is_some());
        let on_hbar = hbar.filter(|bar| cursor.position().is_some_and(|p| bar.track.contains(p)));
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if on_hbar.is_some() => {
                let bar = on_hbar.unwrap();
                state.hscrollbar_drag = true;
                let x = cursor.position().unwrap().x;
                self.content.0.borrow_mut().horizontal = bar.offset_at(x);
                shell.request_redraw();
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.hscrollbar_drag => {
                if let Some(bar) = hbar {
                    let x = cursor.position().map_or(bar.track.x, |p| p.x);
                    self.content.0.borrow_mut().horizontal = bar.offset_at(x);
                    shell.request_redraw();
                }
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.hscrollbar_drag => {
                state.hscrollbar_drag = false;
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if on_bar.is_some() => {
                let bar = on_bar.unwrap();
                state.scrollbar_drag = true;
                let lines = bar.top_at(cursor.position().unwrap().y) - bar.top;
                state.partial_scroll = 0.0;
                shell.publish(on_edit(Action::Scroll { lines: lines.round() as i32 }));
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.scrollbar_drag => {
                if let Some(bar) = bar {
                    let y = cursor.position().map_or(bar.track.y, |p| p.y);
                    let lines = bar.top_at(y) - bar.top + state.partial_scroll;
                    state.partial_scroll = lines.fract();
                    shell.publish(on_edit(Action::Scroll { lines: lines as i32 }));
                }
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.scrollbar_drag => {
                state.scrollbar_drag = false;
                shell.capture_event();
                return;
            }
            _ => {}
        }

        let is_redraw = matches!(event, Event::Window(window::Event::RedrawRequested(_now)),);

        match event {
            Event::Window(window::Event::Unfocused) => {
                if let Some(focus) = &mut state.focus {
                    focus.is_window_focused = false;
                }
            }
            Event::Window(window::Event::Focused) => {
                if let Some(focus) = &mut state.focus {
                    focus.is_window_focused = true;
                    focus.updated_at = Instant::now();

                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some(focus) = &mut state.focus
                    && focus.is_window_focused
                {
                    focus.now = *now;

                    let millis_until_redraw =
                        Focus::CURSOR_BLINK_INTERVAL_MILLIS - (focus.now - focus.updated_at).as_millis() % Focus::CURSOR_BLINK_INTERVAL_MILLIS;

                    shell.request_redraw_at(focus.now + Duration::from_millis(millis_until_redraw as u64));
                }
            }
            _ => {}
        }

        let horizontal = self.content.0.borrow().horizontal;

        if let Some(update) = Update::from_event(event, state, layout.bounds(), text_padding, horizontal, cursor, self.key_binding.as_deref()) {
            match update {
                Update::Click(click) => {
                    let action = match click.kind() {
                        mouse::click::Kind::Single => Action::Click(click.position()),
                        mouse::click::Kind::Double => Action::SelectWord,
                        mouse::click::Kind::Triple => Action::SelectLine,
                    };

                    state.focus = Some(Focus::now());
                    state.last_click = Some(click);
                    state.drag_click = Some(click.kind());

                    shell.publish(on_edit(action));
                    shell.capture_event();
                }
                Update::Drag(position) => {
                    shell.publish(on_edit(Action::Drag(position)));
                }
                Update::Release => {
                    state.drag_click = None;
                }
                Update::Scroll(lines) => {
                    let bounds = self.content.0.borrow().editor.bounds();

                    if bounds.height >= i32::MAX as f32 {
                        return;
                    }

                    let lines = lines + state.partial_scroll;
                    state.partial_scroll = lines.fract();

                    shell.publish(on_edit(Action::Scroll { lines: lines as i32 }));
                    shell.capture_event();
                }
                Update::ScrollX(dx) => {
                    let text_width = bounds.shrink(text_padding).width;
                    let mut internal = self.content.0.borrow_mut();
                    let max_offset = self.max_horizontal(internal.content_width, text_width);

                    if max_offset > 0.0 {
                        let next = (internal.horizontal + dx).clamp(0.0, max_offset);
                        internal.horizontal = next;
                        shell.request_redraw();
                        shell.capture_event();
                    }
                }
                Update::InputMethod(update) => match update {
                    Ime::Toggle(is_open) => {
                        state.preedit = is_open.then(input_method::Preedit::new);

                        shell.request_redraw();
                    }
                    Ime::Preedit { content, selection } => {
                        state.preedit = Some(input_method::Preedit {
                            content,
                            selection,
                            text_size: self.text_size,
                        });

                        shell.request_redraw();
                    }
                    Ime::Commit(text) => {
                        shell.publish(on_edit(Action::Edit(Edit::Paste(Arc::new(text)))));
                    }
                },
                Update::Binding(binding) => {
                    fn apply_binding<H: text::Highlighter, R: text::Renderer, Message>(
                        binding: Binding<Message>,
                        content: &Content<R>,
                        state: &mut State<H>,
                        on_edit: &dyn Fn(Action) -> Message,
                        clipboard: &mut dyn Clipboard,
                        shell: &mut Shell<'_, Message>,
                    ) {
                        let mut publish = |action| shell.publish(on_edit(action));

                        match binding {
                            Binding::Unfocus => {
                                state.focus = None;
                                state.drag_click = None;
                            }
                            Binding::Copy => {
                                if let Some(selection) = content.selection() {
                                    clipboard.write(clipboard::Kind::Standard, selection);
                                }
                            }
                            Binding::Cut => {
                                if let Some(selection) = content.selection() {
                                    clipboard.write(clipboard::Kind::Standard, selection);

                                    publish(Action::Edit(Edit::Delete));
                                }
                            }
                            Binding::Paste => {
                                if let Some(contents) = clipboard.read(clipboard::Kind::Standard) {
                                    publish(Action::Edit(Edit::Paste(Arc::new(contents))));
                                }
                            }
                            Binding::Move(motion) => {
                                publish(Action::Move(motion));
                            }
                            Binding::Select(motion) => {
                                publish(Action::Select(motion));
                            }
                            Binding::SelectWord => {
                                publish(Action::SelectWord);
                            }
                            Binding::SelectLine => {
                                publish(Action::SelectLine);
                            }
                            Binding::SelectAll => {
                                publish(Action::SelectAll);
                            }
                            Binding::Insert(c) => {
                                publish(Action::Edit(Edit::Insert(c)));
                            }
                            Binding::Enter => {
                                publish(Action::Edit(Edit::Enter));
                            }
                            Binding::Backspace => {
                                publish(Action::Edit(Edit::Backspace));
                            }
                            Binding::Delete => {
                                publish(Action::Edit(Edit::Delete));
                            }
                            Binding::Sequence(sequence) => {
                                for binding in sequence {
                                    apply_binding(binding, content, state, on_edit, clipboard, shell);
                                }
                            }
                            Binding::Custom(message) => {
                                shell.publish(message);
                            }
                        }
                    }

                    if !matches!(binding, Binding::Unfocus) {
                        shell.capture_event();
                    }

                    apply_binding(binding, self.content, state, on_edit, clipboard, shell);

                    if let Some(focus) = &mut state.focus {
                        focus.updated_at = Instant::now();
                    }
                }
            }
        }

        let status = {
            let is_disabled = self.on_edit.is_none();
            let is_hovered = cursor.is_over(layout.bounds());

            if is_disabled {
                Status::Disabled
            } else if state.focus.is_some() {
                Status::Focused { is_hovered }
            } else if is_hovered {
                Status::Hovered
            } else {
                Status::Active
            }
        };

        if is_redraw {
            self.last_status = Some(status);

            shell.request_input_method(&self.input_method(state, renderer, layout));
        } else if self.last_status.is_some_and(|last_status| status != last_status) {
            shell.request_redraw();
        }
    }

    fn draw(
        &self,
        tree: &widget::Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _defaults: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        // Read the scrollbars before borrowing the editor mutably below.
        let scrollbar = self.scrollbar(bounds);
        let hscrollbar = self.horizontal_scrollbar(bounds, scrollbar.is_some());

        let mut internal = self.content.0.borrow_mut();
        let state = tree.state.downcast_ref::<State<Highlighter>>();

        let font = self.font.unwrap_or_else(|| renderer.default_font());

        let theme_name = theme.name();

        if state.last_theme.borrow().as_ref().is_none_or(|last_theme| last_theme != theme_name) {
            state.highlighter.borrow_mut().change_line(0);
            let _ = state.last_theme.borrow_mut().replace(theme_name.to_owned());
        }

        internal.editor.highlight(font, state.highlighter.borrow_mut().deref_mut(), |highlight| {
            (self.highlighter_format)(highlight, theme)
        });

        let style = theme.style(&self.class, self.last_status.unwrap_or(Status::Active));

        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: style.border,
                ..renderer::Quad::default()
            },
            style.background,
        );

        let text_padding = self.text_padding();
        let text_bounds = bounds.shrink(text_padding);
        let inset = style.border.width;
        let gw = self.gutter_width();

        if self.line_numbers {
            let gutter_rect = Rectangle::new(
                Point::new(bounds.x + inset, bounds.y + inset),
                Size::new((gw - 1.0).max(0.0), (bounds.height - 2.0 * inset).max(0.0)),
            );
            renderer.fill_quad(
                renderer::Quad {
                    bounds: gutter_rect,
                    ..renderer::Quad::default()
                },
                Background::Color(self.gutter_bg.unwrap_or(Color::from_rgba(0.0, 0.0, 0.0, 0.16))),
            );
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle::new(
                        Point::new(bounds.x + inset + gw - 1.0, bounds.y + inset),
                        Size::new(1.0, (bounds.height - 2.0 * inset).max(0.0)),
                    ),
                    ..renderer::Quad::default()
                },
                Background::Color(self.gutter_sep.unwrap_or(Color::from_rgba(1.0, 1.0, 1.0, 0.08))),
            );
        }

        let scroll_info = scroll_of(&internal.editor);
        if let Some(scroll) = scroll_info {
            let text_bottom = text_bounds.y + text_bounds.height;
            let line_count = internal.editor.line_count();
            let visible = Rectangle {
                x: bounds.x + inset + gw,
                y: text_bounds.y,
                width: (bounds.width - 2.0 * inset - gw).max(0.0),
                height: text_bounds.height,
            };
            let gutter_clip = Rectangle {
                x: bounds.x + inset,
                y: text_bounds.y,
                width: gw,
                height: text_bounds.height,
            };
            let num_size = Pixels((self.text_size.map_or_else(|| renderer.default_size().0, |p| p.0) - 1.5).max(10.0));
            let num_color = self.gutter_num.unwrap_or(style.placeholder);

            for line in scroll.line..line_count {
                let top = line_top(text_bounds.y, line, scroll.line, scroll.vertical, scroll.line_height);

                if top >= text_bottom {
                    break;
                }

                if let Some(Some(color)) = self.line_backgrounds.get(line) {
                    let rect = Rectangle::new(Point::new(visible.x, top), Size::new(visible.width, scroll.line_height));

                    if let Some(clipped) = visible.intersection(&rect) {
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds: clipped,
                                ..renderer::Quad::default()
                            },
                            Background::Color(*color),
                        );
                    }
                }

                if self.line_numbers {
                    if let Some(Some(bar_color)) = self.gutter_bars.get(line) {
                        let bar_rect = Rectangle::new(
                            Point::new(bounds.x + inset + 2.0, top + 1.0),
                            Size::new(3.5, (scroll.line_height - 2.0).max(4.0)),
                        );
                        if let Some(clipped) = gutter_clip.intersection(&bar_rect) {
                            renderer.fill_quad(
                                renderer::Quad {
                                    bounds: clipped,
                                    border: Border {
                                        radius: 1.5.into(),
                                        ..Border::default()
                                    },
                                    ..renderer::Quad::default()
                                },
                                Background::Color(*bar_color),
                            );
                        }
                    }
                    renderer.fill_text(
                        Text {
                            content: (line + 1).to_string(),
                            bounds: Size::new((gw - 10.0).max(8.0), scroll.line_height),
                            size: num_size,
                            line_height: self.line_height,
                            font,
                            align_x: text::Alignment::Right,
                            align_y: alignment::Vertical::Center,
                            shaping: text::Shaping::Basic,
                            wrapping: Wrapping::None,
                        },
                        Point::new(bounds.x + inset + gw - 7.0, top + scroll.line_height / 2.0),
                        num_color,
                        gutter_clip,
                    );
                }
            }
        }

        let translation = text_bounds.position() - Point::ORIGIN - Vector::new(internal.horizontal, 0.0);
        // Shrink clip_bounds by 1px so `iced_tiny_skia` does not skip its clip_mask
        // (`physical_bounds.is_within(&clip_bounds)`) on unwrapped overflow lines.
        let editor_clip = Rectangle {
            width: (text_bounds.width - 1.0).max(0.0),
            height: (text_bounds.height - 1.0).max(0.0),
            ..text_bounds
        };

        if internal.editor.is_empty() {
            if let Some(placeholder) = self.placeholder.clone() {
                renderer.fill_text(
                    Text {
                        content: placeholder.into_owned(),
                        bounds: text_bounds.size(),
                        size: self.text_size.unwrap_or_else(|| renderer.default_size()),
                        line_height: self.line_height,
                        font,
                        align_x: text::Alignment::Default,
                        align_y: alignment::Vertical::Top,
                        shaping: text::Shaping::Advanced,
                        wrapping: self.wrapping,
                    },
                    text_bounds.position(),
                    style.placeholder,
                    editor_clip,
                );
            }
        } else {
            renderer.fill_editor(
                &internal.editor,
                text_bounds.position() - Vector::new(internal.horizontal, 0.0),
                style.value,
                editor_clip,
            );
        }

        if let Some(focus) = state.focus.as_ref() {
            match internal.editor.selection() {
                Selection::Caret(position) if focus.is_cursor_visible() => {
                    let cursor = Rectangle::new(
                        position + translation,
                        Size::new(
                            1.0,
                            self.line_height.to_absolute(self.text_size.unwrap_or_else(|| renderer.default_size())).into(),
                        ),
                    );

                    if let Some(clipped_cursor) = text_bounds.intersection(&cursor) {
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds: clipped_cursor,
                                ..renderer::Quad::default()
                            },
                            style.value,
                        );
                    }
                }
                Selection::Range(ranges) => {
                    for range in ranges.into_iter().filter_map(|range| text_bounds.intersection(&(range + translation))) {
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds: range,
                                ..renderer::Quad::default()
                            },
                            style.selection,
                        );
                    }
                }
                Selection::Caret(_) => {}
            }
        }

        let mut track = style.value;
        track.a *= 0.12;
        let mut thumb = style.selection;
        thumb.a = 0.7;
        let has_vbar = scrollbar.is_some();
        let line_count = internal.editor.line_count();
        drop(internal);

        renderer.with_layer(bounds, |renderer| {
            if let Some(scroll) = scroll_info
                && !self.inline_actions.is_empty()
                && self.on_inline_action.is_some()
            {
                let text_bottom = text_bounds.y + text_bounds.height;
                for line in scroll.line..line_count {
                    let top = line_top(text_bounds.y, line, scroll.line, scroll.vertical, scroll.line_height);
                    if top >= text_bottom {
                        break;
                    }
                    if let Some(Some(action)) = self.inline_actions.get(line)
                        && let Some(rect) = self.inline_action_rect(bounds, scroll, line, &action.label, has_vbar)
                    {
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds: rect,
                                border: Border {
                                    radius: 6.0.into(),
                                    width: 1.0,
                                    color: action.border,
                                },
                                ..renderer::Quad::default()
                            },
                            Background::Color(action.bg),
                        );
                        renderer.fill_text(
                            Text {
                                content: action.label.clone(),
                                bounds: rect.size(),
                                size: Pixels(11.0),
                                line_height: LineHeight::default(),
                                font,
                                align_x: text::Alignment::Center,
                                align_y: alignment::Vertical::Center,
                                shaping: text::Shaping::Advanced,
                                wrapping: Wrapping::None,
                            },
                            rect.center(),
                            action.fg,
                            rect,
                        );
                    }
                }
            }

            let bars = [scrollbar.map(|bar| (bar.track, bar.thumb)), hscrollbar.map(|bar| (bar.track, bar.thumb))];
            for (track_rect, thumb_rect) in bars.into_iter().flatten() {
                for (rect, color) in [(track_rect, track), (thumb_rect, thumb)] {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: rect,
                            border: Border {
                                radius: (track_rect.width.min(track_rect.height) / 2.0).into(),
                                ..Border::default()
                            },
                            ..renderer::Quad::default()
                        },
                        Background::Color(color),
                    );
                }
            }
        });
    }

    fn mouse_interaction(
        &self,
        _tree: &widget::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        let is_disabled = self.on_edit.is_none();

        if cursor.is_over(layout.bounds()) {
            let bounds = layout.bounds();
            let on_track = |bar: Option<Rectangle>| bar.is_some_and(|track| cursor.position().is_some_and(|p| track.contains(p)));
            let vertical = self.scrollbar(bounds);
            let horizontal = self.horizontal_scrollbar(bounds, vertical.is_some());

            if cursor
                .position()
                .is_some_and(|p| self.hit_inline_action(bounds, p, vertical.is_some()).is_some())
            {
                mouse::Interaction::Pointer
            } else if on_track(vertical.map(|bar| bar.track)) || on_track(horizontal.map(|bar| bar.track)) {
                mouse::Interaction::Grab
            } else if is_disabled {
                mouse::Interaction::NotAllowed
            } else {
                mouse::Interaction::Text
            }
        } else {
            mouse::Interaction::default()
        }
    }

    fn operate(&mut self, tree: &mut widget::Tree, layout: Layout<'_>, _renderer: &Renderer, operation: &mut dyn widget::Operation) {
        let state = tree.state.downcast_mut::<State<Highlighter>>();

        operation.focusable(self.id.as_ref(), layout.bounds(), state);
    }
}

impl<'a, Highlighter, Message, Theme, Renderer> From<TextEditor<'a, Highlighter, Message, Theme, Renderer>> for Element<'a, Message, Theme, Renderer>
where
    Highlighter: text::Highlighter,
    Message: 'a,
    Theme: Catalog + 'a,
    Renderer: text::Renderer,
{
    fn from(text_editor: TextEditor<'a, Highlighter, Message, Theme, Renderer>) -> Self {
        Self::new(text_editor)
    }
}

enum Update<Message> {
    Click(mouse::Click),
    Drag(Point),
    Release,
    Scroll(f32),
    ScrollX(f32),
    InputMethod(Ime),
    Binding(Binding<Message>),
}

enum Ime {
    Toggle(bool),
    Preedit { content: String, selection: Option<ops::Range<usize>> },
    Commit(String),
}

impl<Message> Update<Message> {
    fn from_event<H: Highlighter>(
        event: &Event,
        state: &State<H>,
        bounds: Rectangle,
        padding: Padding,
        horizontal: f32,
        cursor: mouse::Cursor,
        key_binding: Option<&dyn Fn(KeyPress) -> Option<Binding<Message>>>,
    ) -> Option<Self> {
        let binding = |binding| Some(Update::Binding(binding));

        match event {
            Event::Mouse(event) => match event {
                mouse::Event::ButtonPressed(mouse::Button::Left) => {
                    if let Some(cursor_position) = cursor.position_in(bounds) {
                        let cursor_position = cursor_position - Vector::new(padding.left, padding.top) + Vector::new(horizontal, 0.0);

                        let click = mouse::Click::new(cursor_position, mouse::Button::Left, state.last_click);

                        Some(Update::Click(click))
                    } else if state.focus.is_some() {
                        binding(Binding::Unfocus)
                    } else {
                        None
                    }
                }
                mouse::Event::ButtonReleased(mouse::Button::Left) => Some(Update::Release),
                mouse::Event::CursorMoved { .. } => match state.drag_click {
                    Some(mouse::click::Kind::Single) => {
                        let cursor_position = cursor.position_in(bounds)? - Vector::new(padding.left, padding.top) + Vector::new(horizontal, 0.0);

                        Some(Update::Drag(cursor_position))
                    }
                    _ => None,
                },
                mouse::Event::WheelScrolled { delta } if cursor.is_over(bounds) => {
                    let (x, y) = match *delta {
                        mouse::ScrollDelta::Lines { x, y } => (x * WHEEL_COLUMN_PX, y * WHEEL_COLUMN_PX),
                        mouse::ScrollDelta::Pixels { x, y } => (x, y),
                    };

                    if x != 0.0 || (state.modifiers.shift() && y != 0.0) {
                        let dx = if x != 0.0 { x } else { y };

                        return Some(Update::ScrollX(-dx));
                    }

                    Some(Update::Scroll(match delta {
                        mouse::ScrollDelta::Lines { y, .. } => {
                            if y.abs() > 0.0 {
                                y.signum() * -(y.abs() * 4.0).max(1.0)
                            } else {
                                0.0
                            }
                        }
                        mouse::ScrollDelta::Pixels { y, .. } => -y / 4.0,
                    }))
                }
                _ => None,
            },
            Event::InputMethod(event) => match event {
                input_method::Event::Opened | input_method::Event::Closed => {
                    Some(Update::InputMethod(Ime::Toggle(matches!(event, input_method::Event::Opened))))
                }
                input_method::Event::Preedit(content, selection) if state.focus.is_some() => Some(Update::InputMethod(Ime::Preedit {
                    content: content.clone(),
                    selection: selection.clone(),
                })),
                input_method::Event::Commit(content) if state.focus.is_some() => Some(Update::InputMethod(Ime::Commit(content.clone()))),
                _ => None,
            },
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modified_key,
                physical_key,
                modifiers,
                text,
                ..
            }) => {
                let status = if state.focus.is_some() {
                    Status::Focused {
                        is_hovered: cursor.is_over(bounds),
                    }
                } else {
                    Status::Active
                };

                let key_press = KeyPress {
                    key: key.clone(),
                    modified_key: modified_key.clone(),
                    physical_key: *physical_key,
                    modifiers: *modifiers,
                    text: text.clone(),
                    status,
                };

                if let Some(key_binding) = key_binding {
                    key_binding(key_press)
                } else {
                    Binding::from_key_press(key_press)
                }
                .map(Self::Binding)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Content, GUTTER_WIDTH, HScrollbar, Scroll, Scrollbar, TextEditor, caret_x, follow_offset, line_at, line_top};
    use iced::advanced::text::highlighter::PlainText;
    use iced::widget::text_editor::Selection;
    use iced::{Padding, Point, Rectangle, Size};

    #[test]
    fn line_top_unscrolled() {
        assert_eq!(line_top(10.0, 0, 0, 0.0, 20.0), 10.0);
        assert_eq!(line_top(10.0, 3, 0, 0.0, 20.0), 70.0);
    }

    #[test]
    fn line_top_scrolled_by_lines_and_pixels() {
        assert_eq!(line_top(10.0, 2, 2, 5.0, 20.0), 5.0);
        assert_eq!(line_top(10.0, 3, 2, 5.0, 20.0), 25.0);
    }

    #[test]
    fn line_at_unscrolled() {
        assert_eq!(line_at(10.0, 10.0, 0, 0.0, 20.0, 5), Some(0));
        assert_eq!(line_at(29.9, 10.0, 0, 0.0, 20.0, 5), Some(0));
        assert_eq!(line_at(30.0, 10.0, 0, 0.0, 20.0, 5), Some(1));
    }

    #[test]
    fn line_at_scrolled() {
        assert_eq!(line_at(10.0, 10.0, 2, 5.0, 20.0, 10), Some(2));
        assert_eq!(line_at(25.0, 10.0, 2, 5.0, 20.0, 10), Some(3));
        assert_eq!(line_at(24.9, 10.0, 2, 5.0, 20.0, 10), Some(2));
    }

    #[test]
    fn line_at_below_last_line_is_none() {
        assert_eq!(line_at(1000.0, 10.0, 0, 0.0, 20.0, 3), None);
        assert_eq!(line_at(70.0, 10.0, 0, 0.0, 20.0, 3), None);
        assert_eq!(line_at(69.9, 10.0, 0, 0.0, 20.0, 3), Some(2));
        assert_eq!(line_at(10.0, 10.0, 0, 0.0, 20.0, 0), None);
    }

    #[test]
    fn line_at_above_text_returns_scroll_line() {
        assert_eq!(line_at(0.0, 10.0, 4, 0.0, 20.0, 10), Some(4));
        assert_eq!(line_at(-50.0, 10.0, 4, 3.0, 20.0, 10), Some(4));
    }

    #[test]
    fn scrollbar_thumb_position_maps_to_scroll_top() {
        let bar = Scrollbar {
            track: Rectangle::new(Point::new(0.0, 0.0), Size::new(8.0, 100.0)),
            thumb: Rectangle::new(Point::new(0.0, 0.0), Size::new(8.0, 20.0)),
            top: 10.0,
            max_top: 80.0,
        };
        assert_eq!(bar.top_at(10.0), 0.0);
        assert_eq!(bar.top_at(50.0), 40.0);
        assert_eq!(bar.top_at(90.0), 80.0);
    }

    #[test]
    fn horizontal_thumb_position_maps_to_offset() {
        let bar = HScrollbar {
            track: Rectangle::new(Point::new(0.0, 0.0), Size::new(100.0, 8.0)),
            thumb: Rectangle::new(Point::new(0.0, 0.0), Size::new(20.0, 8.0)),
            max_offset: 400.0,
        };
        assert_eq!(bar.offset_at(10.0), 0.0);
        assert_eq!(bar.offset_at(50.0), 200.0);
        assert_eq!(bar.offset_at(90.0), 400.0);
        assert_eq!(bar.offset_at(-30.0), 0.0);
    }

    #[test]
    fn follow_offset_keeps_caret_visible() {
        assert_eq!(follow_offset(100.0, 150.0, 200.0), 100.0);
        assert_eq!(follow_offset(0.0, 300.0, 200.0), 300.0 - 200.0 + 16.0);
        assert_eq!(follow_offset(100.0, 105.0, 200.0), 89.0);
        assert_eq!(follow_offset(50.0, 4.0, 200.0), 0.0);
    }

    #[test]
    fn caret_x_of_range_is_its_last_rectangle_end() {
        let range = Selection::Range(vec![
            Rectangle::new(Point::new(5.0, 0.0), Size::new(10.0, 20.0)),
            Rectangle::new(Point::new(0.0, 20.0), Size::new(30.0, 20.0)),
        ]);
        assert_eq!(caret_x(range), 30.0);
        assert_eq!(caret_x(Selection::Caret(Point::new(7.0, 0.0))), 7.0);
    }

    #[test]
    fn gutter_padding_expands_left_padding_only_when_enabled() {
        let content = Content::with_text("a\nb\n");
        let base = TextEditor::<PlainText, ()>::new(&content).padding(Padding::new(6.0));
        assert_eq!(base.gutter_width(), 0.0);
        assert_eq!(base.text_padding().left, 6.0);

        let numbered = TextEditor::<PlainText, ()>::new(&content).padding(Padding::new(6.0)).line_numbers(true);
        assert_eq!(numbered.gutter_width(), GUTTER_WIDTH);
        assert_eq!(numbered.text_padding().left, 6.0 + GUTTER_WIDTH);
        assert_eq!(numbered.text_padding().top, 6.0);
    }

    #[test]
    fn inline_action_rect_respects_visibility_and_scrollbar_margin() {
        let content = Content::with_text("0\n1\n2\n");
        let editor = TextEditor::<PlainText, ()>::new(&content).padding(Padding::new(4.0)).line_numbers(true);
        let bounds = Rectangle::new(Point::new(0.0, 0.0), Size::new(400.0, 100.0));
        let scroll = Scroll {
            line: 0,
            vertical: 0.0,
            line_height: 20.0,
        };

        let no_sb = editor
            .inline_action_rect(bounds, scroll, 1, "+ Add", false)
            .expect("line 1 visible without scrollbar");
        let with_sb = editor
            .inline_action_rect(bounds, scroll, 1, "+ Add", true)
            .expect("line 1 visible with scrollbar");
        assert!(with_sb.x < no_sb.x);
        assert_eq!(no_sb.width, with_sb.width);
        assert!(no_sb.y >= 24.0 && no_sb.y + no_sb.height <= 44.0);
        assert!(editor.inline_action_rect(bounds, scroll, 10, "+ Add", false).is_none());
    }
}
