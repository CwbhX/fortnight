//! Formatted notes: the document behind the notes editors (a day's notes
//! and a task's notes), kept as Markdown so it is stored as typed and
//! reaches the model as Markdown (`fortnight_core::notes::to_markdown`).
//!
//! The editor ([`super::rich_editor`]) shows the formatting, not the
//! Markdown: what you see is what you get. Underneath, [`Content`] holds
//! the notes as blocks (paragraphs and list items) of styled characters,
//! read from Markdown ([`Content::with_text`]) and written back
//! ([`Content::text`]):
//!
//! - `**bold**`, `*italic*`, `<u>underline</u>` (`_italic_` and
//!   `__bold__` are read too);
//! - links `[text](url)`, and bare web addresses;
//! - lists: `• ` bullets, `- ` dashes and `1. ` numbers, two spaces per
//!   level of indentation;
//! - code between two lines of ```` ``` ````, whose characters all stand for
//!   themselves.
//!
//! A line is written back exactly as it was read until something in it
//! changes ([`Block`]'s `source`), so opening notes, or editing another
//! line, changes nothing. Only a changed line is written the editor's own
//! way. A number is the one that was written ("14. November" keeps its 14);
//! items that count on from the one above go on doing so as lines come and
//! go ([`renumber`]).
//!
//! Editing: `⌘B` / `⌘I` / `⌘U` (or `Ctrl`) toggle the style of the
//! selection, or of what is typed next; `⌘K` asks for a link address
//! ([`Content::link_prompt`]); typing `* `, `- ` or `1. ` at the start of
//! a line starts a list; `Enter` carries a list on, and on an empty item
//! ends it (or steps out one level); `Backspace` at the start of an item
//! takes its marker away; `Tab` / `Shift+Tab` indent. The day's notes add
//! a [`toolbar`] with the same commands.

use std::collections::VecDeque;
use std::sync::Arc;

use iced::font::Style as FontStyle;
use iced::widget::{button, container, rich_text, row, span, text, text_input, tooltip};
use iced::{Center, Element, Font};

use crate::theme;

/// A formatting command from the toolbar or a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Bold,
    Italic,
    Underline,
    Bullets,
    Dashes,
    Numbers,
    Indent,
    Outdent,
    /// Ask for a link address for the selection (or the word at the
    /// cursor, or the link there).
    Link,
}

// ------------------------------------------------------------------ model

/// How a character is drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// The address of the link the character is part of.
    pub link: Option<Arc<str>>,
}

impl Style {
    /// The face for this style's text.
    pub fn font(&self) -> Font {
        Font {
            weight: if self.bold {
                iced::font::Weight::Bold
            } else {
                iced::font::Weight::Normal
            },
            style: if self.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            ..theme::FONT
        }
    }

    fn marks(&self) -> (bool, bool, bool) {
        (self.underline, self.bold, self.italic)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell {
    c: char,
    style: Style,
}

/// What kind of line a block is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum List {
    #[default]
    None,
    Bullet,
    Dash,
    Number,
}

/// The deepest indentation.
const MAX_INDENT: u8 = 6;

/// The highest number an item can have: more digits don't read as one.
const MAX_NUMBER: u32 = 999_999_999;

/// A line of the notes: a paragraph or a list item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Block {
    pub list: List,
    /// Levels of indentation (two spaces each in Markdown).
    pub indent: u8,
    cells: Vec<Cell>,
    /// A numbered item's number; `None` until [`renumber`] gives a new
    /// item one.
    number: Option<u32>,
    /// The number counts on from the item above (else it is its own).
    counts_on: bool,
    /// The line this was read from. It is written back as it was while it
    /// still reads as this block ([`write()`]).
    source: Option<Arc<str>>,
}

impl Block {
    fn len(&self) -> usize {
        self.cells.len()
    }

    /// The block's characters.
    pub fn plain(&self) -> String {
        self.cells.iter().map(|c| c.c).collect()
    }

    /// Runs of characters with the same style, in order.
    pub fn runs(&self) -> Vec<(String, Style)> {
        let mut out: Vec<(String, Style)> = Vec::new();
        for cell in &self.cells {
            match out.last_mut() {
                Some((s, style)) if *style == cell.style => s.push(cell.c),
                _ => out.push((cell.c.to_string(), cell.style.clone())),
            }
        }
        out
    }

    /// Changes the indentation. A number counting on from the item above
    /// starts afresh among its new neighbours; one of its own stays.
    fn set_indent(&mut self, indent: u8) {
        if indent != self.indent && self.counts_on {
            self.number = None;
        }
        self.indent = indent;
    }

    /// The character places a cursor may stand at, the start and end
    /// included: between what reads as one character (an emoji of several,
    /// a letter and its accent), as iced's text inputs split them.
    fn stops(&self) -> Vec<usize> {
        let value = text_input::Value::new(&self.plain());
        let mut stops = vec![0];
        let mut col = 0;
        for i in 0..value.len() {
            col += value.select(i, i + 1).to_string().chars().count();
            stops.push(col);
        }
        stops
    }

    /// The nearest [stop](Self::stops) before `col`.
    fn stop_before(&self, col: usize) -> usize {
        let stops = self.stops();
        stops.into_iter().rfind(|&s| s < col).unwrap_or(0)
    }

    /// The nearest [stop](Self::stops) after `col`.
    fn stop_after(&self, col: usize) -> usize {
        let stops = self.stops();
        stops
            .into_iter()
            .find(|&s| s > col)
            .unwrap_or_else(|| self.len())
    }
}

/// A place in the notes: a block and a character in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub block: usize,
    pub col: usize,
}

impl Pos {
    pub fn new(block: usize, col: usize) -> Self {
        Pos { block, col }
    }
}

/// A cursor movement within the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    BlockStart,
    BlockEnd,
    DocStart,
    DocEnd,
}

/// Something done in the editor.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Put the cursor at a place (extending the selection when `select`).
    MoveTo {
        at: Pos,
        select: bool,
    },
    Move {
        motion: Motion,
        select: bool,
    },
    /// Select the word at a place.
    SelectWord(Pos),
    /// Select the block at a place.
    SelectBlock(Pos),
    SelectAll,
    /// Typed text.
    Insert(String),
    /// Pasted text, read as Markdown.
    Paste(String),
    Enter,
    Backspace,
    Delete,
    Format(Command),
    /// Typing in the link prompt.
    LinkInput(String),
    /// `Enter` in the link prompt: link (or, empty, unlink) the text.
    LinkSubmit,
    /// Close the link prompt.
    LinkCancel,
    /// The prompt's Remove: take the link away.
    LinkRemove,
    /// Undo the last edit.
    Undo,
    /// Redo the last undone edit.
    Redo,
}

impl Action {
    /// Whether the action can change the notes ([`Content::perform`] says
    /// whether it did).
    fn is_edit(&self) -> bool {
        match self {
            Action::Insert(_)
            | Action::Paste(_)
            | Action::Enter
            | Action::Backspace
            | Action::Delete
            | Action::LinkSubmit
            | Action::LinkRemove
            | Action::Undo
            | Action::Redo => true,
            // Opening the link prompt changes nothing yet.
            Action::Format(cmd) => *cmd != Command::Link,
            _ => false,
        }
    }

    /// Whether the action is the link prompt's own.
    fn is_link_prompt(&self) -> bool {
        matches!(
            self,
            Action::LinkInput(_) | Action::LinkSubmit | Action::LinkCancel | Action::LinkRemove
        )
    }
}

/// What should get the keyboard focus after an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Editor,
    LinkPrompt,
}

/// The `⌘K` prompt: the address typed so far, and the text it links.
#[derive(Debug, Clone, PartialEq)]
struct LinkPrompt {
    url: String,
    from: Pos,
    to: Pos,
    /// Whether the text was a link already (the prompt offers Remove).
    existing: bool,
}

/// How many undo (and redo) states are kept.
const MAX_UNDO: usize = 100;

/// A saved state of the notes for undo/redo.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    blocks: Vec<Block>,
    cursor: Pos,
    anchor: Option<Pos>,
}

/// Which kind of consecutive single-character edit is currently being
/// coalesced into a single undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditGroup {
    Insert,
    Backspace,
    Delete,
}

/// The notes being edited: blocks of styled characters, the cursor and
/// selection, and the style for what is typed next.
#[derive(Debug, Clone)]
pub struct Content {
    blocks: Vec<Block>,
    cursor: Pos,
    /// The other end of the selection.
    anchor: Option<Pos>,
    /// A style toggled with nothing selected: for what is typed next.
    pending: Option<Style>,
    link: Option<LinkPrompt>,
    focus: Option<Focus>,
    undo: VecDeque<Snapshot>,
    redo: VecDeque<Snapshot>,
    /// What the last edit was, if the next one like it belongs to it.
    edit_group: Option<EditGroup>,
    /// Which content this is, and a count bumped by every change of its
    /// blocks (for the editor's layout).
    id: u64,
    version: u64,
}

impl Default for Content {
    fn default() -> Self {
        Content::with_text("")
    }
}

impl PartialEq for Content {
    fn eq(&self, other: &Self) -> bool {
        self.blocks == other.blocks
    }
}

impl Content {
    /// The notes in `markdown`.
    pub fn with_text(markdown: &str) -> Self {
        Content {
            blocks: parse(markdown),
            cursor: Pos::default(),
            anchor: None,
            pending: None,
            link: None,
            focus: None,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            edit_group: None,
            id: super::rich_editor::content_id(),
            version: 0,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// The notes as Markdown.
    pub fn text(&self) -> String {
        write(&self.blocks, &code_lines(&self.blocks))
    }

    /// Whether the notes are blank: one line, with no text, list marker
    /// or indentation (the editor then shows its placeholder).
    pub fn is_empty(&self) -> bool {
        matches!(&self.blocks[..], [b] if b.cells.is_empty() && b.list == List::None && b.indent == 0)
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn cursor(&self) -> Pos {
        self.cursor
    }

    /// The selection, in order, when there is one.
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        let a = self.anchor?;
        (a != self.cursor).then(|| (a.min(self.cursor), a.max(self.cursor)))
    }

    /// The number shown for each numbered item (0 for other blocks).
    pub fn numbers(&self) -> Vec<u32> {
        self.blocks.iter().map(|b| b.number.unwrap_or(0)).collect()
    }

    /// The address being typed for a link, while `⌘K`'s prompt is open,
    /// and whether the text is a link already.
    pub fn link_prompt(&self) -> Option<(&str, bool)> {
        self.link.as_ref().map(|l| (l.url.as_str(), l.existing))
    }

    /// What should get the focus after the last action, once.
    pub fn take_focus(&mut self) -> Option<Focus> {
        self.focus.take()
    }

    /// The selection as Markdown, for the clipboard.
    pub fn selected_text(&self) -> Option<String> {
        let (from, to) = self.selection()?;
        let code = code_lines(&self.blocks);
        Some(write(&self.slice(from, to), &code[from.block..=to.block]))
    }

    /// The style at the cursor: of what is typed next.
    pub fn typing_style(&self) -> Style {
        if let Some(p) = &self.pending {
            return p.clone();
        }
        let block = &self.blocks[self.cursor.block];
        let col = self.cursor.col;
        let mut style = if col > 0 {
            block.cells[col - 1].style.clone()
        } else {
            block
                .cells
                .first()
                .map(|c| c.style.clone())
                .unwrap_or_default()
        };
        // A link carries on only inside it.
        let inside = col > 0
            && block
                .cells
                .get(col)
                .is_some_and(|c| c.style.link.is_some() && c.style.link == style.link);
        if !inside {
            style.link = None;
        }
        style
    }

    /// Does `action`; whether it changed the notes.
    pub fn perform(&mut self, action: Action) -> bool {
        // The prompt links a stretch of the notes as they were: doing
        // anything else in the editor closes it.
        if !action.is_link_prompt() {
            self.link = None;
        }
        if !action.is_edit() {
            self.edit_group = None;
            self.apply(action);
            return false;
        }
        let before = self.snapshot();
        let history = matches!(action, Action::Undo | Action::Redo);
        let group = self.edit_group(&action);
        // A letter more of the same word: one step with the ones before.
        let continues = group.is_some() && group == self.edit_group && self.selection().is_none();
        self.apply(action);
        renumber(&mut self.blocks);
        let changed = self.blocks != before.blocks;
        self.edit_group = group.filter(|_| changed);
        if changed {
            // The editor lays out again when this changes (only the lines
            // that changed).
            self.version += 1;
            if !history {
                if !continues {
                    push_capped(&mut self.undo, before);
                }
                self.redo.clear();
            }
        }
        changed
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::MoveTo { at, select } => self.move_to(at, select),
            Action::Move { motion, select } => {
                let at = match (motion, self.selection()) {
                    (Motion::Left, Some((from, _))) if !select => from,
                    (Motion::Right, Some((_, to))) if !select => to,
                    _ => self.moved(self.cursor, motion),
                };
                self.move_to(at, select);
            }
            Action::SelectWord(at) => {
                let at = self.clamp(at);
                let (a, b) = word_at(&self.blocks[at.block].plain(), at.col);
                self.anchor = Some(Pos::new(at.block, a));
                self.cursor = Pos::new(at.block, b);
                self.pending = None;
            }
            Action::SelectBlock(at) => {
                let at = self.clamp(at);
                self.anchor = Some(Pos::new(at.block, 0));
                self.cursor = Pos::new(at.block, self.blocks[at.block].len());
                self.pending = None;
            }
            Action::SelectAll => {
                self.anchor = Some(Pos::default());
                let last = self.blocks.len() - 1;
                self.cursor = Pos::new(last, self.blocks[last].len());
                self.pending = None;
            }
            Action::Insert(s) => self.insert(&s),
            Action::Paste(s) => {
                self.delete_selection();
                // Every kind of line break, as other apps copy them.
                let s = s
                    .replace("\r\n", "\n")
                    .replace(['\r', '\u{85}', '\u{2028}', '\u{2029}'], "\n");
                let blocks = if code_lines(&self.blocks)[self.cursor.block] {
                    s.split('\n').map(|line| read_line(line, true)).collect()
                } else {
                    parse(&s)
                };
                self.insert_blocks(blocks);
            }
            Action::Enter => self.enter(),
            Action::Backspace => self.backspace(),
            Action::Delete => self.delete(),
            Action::Format(cmd) => self.format(cmd),
            Action::LinkInput(s) => {
                if let Some(l) = &mut self.link {
                    l.url = s;
                }
            }
            Action::LinkSubmit => self.submit_link(),
            Action::LinkRemove => {
                if let Some(l) = &mut self.link {
                    l.url.clear();
                }
                self.submit_link();
            }
            Action::LinkCancel => {
                self.link = None;
                self.focus = Some(Focus::Editor);
            }
            Action::Undo => {
                if let Some(state) = self.undo.pop_back() {
                    let now = self.snapshot();
                    push_capped(&mut self.redo, now);
                    self.restore(state);
                }
            }
            Action::Redo => {
                if let Some(state) = self.redo.pop_back() {
                    let now = self.snapshot();
                    push_capped(&mut self.undo, now);
                    self.restore(state);
                }
            }
        }
    }

    // ---- undo and redo

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            blocks: self.blocks.clone(),
            cursor: self.cursor,
            anchor: self.anchor,
        }
    }

    fn restore(&mut self, state: Snapshot) {
        self.blocks = state.blocks;
        self.cursor = state.cursor;
        self.anchor = state.anchor;
        self.pending = None;
    }

    /// Which group `action` is in: typing or deleting one character of a
    /// word at a time.
    fn edit_group(&self, action: &Action) -> Option<EditGroup> {
        let cells = &self.blocks[self.cursor.block].cells;
        let col = self.cursor.col;
        let deletes = |cell: Option<&Cell>| {
            self.selection().is_none() && cell.is_some_and(|cell| !cell.c.is_whitespace())
        };
        match action {
            Action::Insert(s) if is_single_word_char(s) => Some(EditGroup::Insert),
            Action::Backspace if deletes(col.checked_sub(1).and_then(|i| cells.get(i))) => {
                Some(EditGroup::Backspace)
            }
            Action::Delete if deletes(cells.get(col)) => Some(EditGroup::Delete),
            _ => None,
        }
    }

    // ---- moving

    fn move_to(&mut self, at: Pos, select: bool) {
        let at = self.clamp(at);
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = at;
        self.pending = None;
    }

    fn clamp(&self, at: Pos) -> Pos {
        let block = at.block.min(self.blocks.len() - 1);
        Pos::new(block, at.col.min(self.blocks[block].len()))
    }

    fn moved(&self, at: Pos, motion: Motion) -> Pos {
        let len = |b: usize| self.blocks[b].len();
        let last = self.blocks.len() - 1;
        let chars = |b: usize| -> Vec<char> { self.blocks[b].cells.iter().map(|c| c.c).collect() };
        match motion {
            Motion::Left if at.col > 0 => {
                Pos::new(at.block, self.blocks[at.block].stop_before(at.col))
            }
            Motion::Left if at.block > 0 => Pos::new(at.block - 1, len(at.block - 1)),
            Motion::Right if at.col < len(at.block) => {
                Pos::new(at.block, self.blocks[at.block].stop_after(at.col))
            }
            Motion::Right if at.block < last => Pos::new(at.block + 1, 0),
            Motion::Left | Motion::Right => at,
            Motion::WordLeft if at.col == 0 => self.moved(at, Motion::Left),
            Motion::WordLeft => {
                let chars = chars(at.block);
                let mut i = at.col;
                while i > 0 && !is_word(chars[i - 1]) {
                    i -= 1;
                }
                while i > 0 && is_word(chars[i - 1]) {
                    i -= 1;
                }
                Pos::new(at.block, i)
            }
            Motion::WordRight if at.col == len(at.block) => self.moved(at, Motion::Right),
            Motion::WordRight => {
                let chars = chars(at.block);
                let mut i = at.col;
                while i < chars.len() && !is_word(chars[i]) {
                    i += 1;
                }
                while i < chars.len() && is_word(chars[i]) {
                    i += 1;
                }
                Pos::new(at.block, i)
            }
            Motion::BlockStart => Pos::new(at.block, 0),
            Motion::BlockEnd => Pos::new(at.block, len(at.block)),
            Motion::DocStart => Pos::default(),
            Motion::DocEnd => Pos::new(last, len(last)),
        }
    }

    // ---- editing

    /// The blocks between two places, cut out as their own notes.
    fn slice(&self, from: Pos, to: Pos) -> Vec<Block> {
        (from.block..=to.block)
            .map(|b| {
                let block = &self.blocks[b];
                let a = if b == from.block { from.col } else { 0 };
                let z = if b == to.block { to.col } else { block.len() };
                Block {
                    cells: block.cells[a..z].to_vec(),
                    ..block.clone()
                }
            })
            .collect()
    }

    /// Removes the selection, if any, leaving the cursor where it was.
    fn delete_selection(&mut self) -> bool {
        let Some((from, to)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.remove(from, to);
        true
    }

    fn remove(&mut self, from: Pos, to: Pos) {
        let tail: Vec<Cell> = self.blocks[to.block].cells[to.col..].to_vec();
        self.blocks[from.block].cells.truncate(from.col);
        self.blocks[from.block].cells.extend(tail);
        self.blocks.drain(from.block + 1..=to.block);
        self.cursor = from;
        self.anchor = None;
    }

    fn insert(&mut self, s: &str) {
        self.delete_selection();
        let style = self.typing_style();
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                self.split();
            }
            for c in line.chars().filter(|c| !c.is_control()) {
                if c == ' ' && self.list_shortcut() {
                    continue;
                }
                let Pos { block, col } = self.cursor;
                self.blocks[block].cells.insert(
                    col,
                    Cell {
                        c,
                        style: style.clone(),
                    },
                );
                self.cursor.col += 1;
            }
        }
        self.pending = None;
    }

    /// A space after `*`, `-`, `+`, `•` or `1.` at the start of a
    /// paragraph: make it a list item instead. Whether it did.
    fn list_shortcut(&mut self) -> bool {
        let Pos { block, col } = self.cursor;
        let b = &self.blocks[block];
        if b.list != List::None || code_lines(&self.blocks)[block] {
            return false;
        }
        let typed: String = b.cells[..col].iter().map(|c| c.c).collect();
        let mut number = None;
        let list = match typed.as_str() {
            "*" | "•" => List::Bullet,
            "-" | "+" => List::Dash,
            t if t.len() > 1
                && t.len() <= 4
                && (t.ends_with('.') || t.ends_with(')'))
                && t[..t.len() - 1].chars().all(|c| c.is_ascii_digit()) =>
            {
                number = t[..t.len() - 1].parse().ok();
                List::Number
            }
            _ => return false,
        };
        let b = &mut self.blocks[block];
        b.list = list;
        b.number = number;
        b.cells.drain(..col);
        self.cursor.col = 0;
        true
    }

    /// Breaks the block at the cursor; the new block takes the list and
    /// indentation.
    fn split(&mut self) {
        let Pos { block, col } = self.cursor;
        let rest = self.blocks[block].cells.split_off(col);
        let b = &self.blocks[block];
        let next = Block {
            list: b.list,
            indent: b.indent,
            cells: rest,
            ..Block::default()
        };
        self.blocks.insert(block + 1, next);
        self.cursor = Pos::new(block + 1, 0);
    }

    fn insert_blocks(&mut self, mut blocks: Vec<Block>) {
        if blocks.is_empty() {
            return;
        }
        let mut first = blocks.remove(0);
        let Pos { block, col } = self.cursor;
        let tail = self.blocks[block].cells.split_off(col);
        let here = &mut self.blocks[block];
        if here.cells.is_empty() && here.list == List::None {
            *here = first;
        } else {
            here.cells.append(&mut first.cells);
        }
        let mut at = Pos::new(block, here.len());
        for (i, b) in blocks.into_iter().enumerate() {
            self.blocks.insert(block + 1 + i, b);
            at = Pos::new(block + 1 + i, self.blocks[block + 1 + i].len());
        }
        self.blocks[at.block].cells.extend(tail);
        self.cursor = at;
        self.anchor = None;
    }

    fn enter(&mut self) {
        self.delete_selection();
        let b = &mut self.blocks[self.cursor.block];
        if b.list != List::None && b.cells.is_empty() {
            // An empty item: out one level, or out of the list.
            if b.indent > 0 {
                b.set_indent(b.indent - 1);
            } else {
                b.list = List::None;
            }
            return;
        }
        self.split();
        self.pending = None;
    }

    fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        let Pos { block, col } = self.cursor;
        if col > 0 {
            let to = self.blocks[block].stop_before(col);
            self.blocks[block].cells.drain(to..col);
            self.cursor.col = to;
            return;
        }
        let b = &mut self.blocks[block];
        if b.list != List::None {
            b.list = List::None;
        } else if b.indent > 0 {
            b.indent -= 1;
        } else if block > 0 {
            let at = Pos::new(block - 1, self.blocks[block - 1].len());
            self.remove(at, Pos::new(block, 0));
        }
    }

    fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        let Pos { block, col } = self.cursor;
        if col < self.blocks[block].len() {
            let to = self.blocks[block].stop_after(col);
            self.blocks[block].cells.drain(col..to);
        } else if block + 1 < self.blocks.len() {
            self.remove(self.cursor, Pos::new(block + 1, 0));
        }
    }

    /// The selected blocks, or the cursor's.
    fn selected_blocks(&self) -> std::ops::RangeInclusive<usize> {
        match self.selection() {
            Some((from, to)) => from.block..=to.block,
            None => self.cursor.block..=self.cursor.block,
        }
    }

    fn format(&mut self, cmd: Command) {
        match cmd {
            Command::Bold => self.toggle(|s| &mut s.bold),
            Command::Italic => self.toggle(|s| &mut s.italic),
            Command::Underline => self.toggle(|s| &mut s.underline),
            Command::Bullets => self.toggle_list(List::Bullet),
            Command::Dashes => self.toggle_list(List::Dash),
            Command::Numbers => self.toggle_list(List::Number),
            Command::Indent | Command::Outdent => {
                for b in self.selected_blocks() {
                    let b = &mut self.blocks[b];
                    b.set_indent(if cmd == Command::Indent {
                        (b.indent + 1).min(MAX_INDENT)
                    } else {
                        b.indent.saturating_sub(1)
                    });
                }
            }
            Command::Link => self.open_link_prompt(),
        }
    }

    /// Bold, italic or underline: the selection's characters all get it,
    /// or (when they all have it) all lose it. With nothing selected it
    /// is for what is typed next.
    fn toggle(&mut self, flag: fn(&mut Style) -> &mut bool) {
        let Some((from, to)) = self.selection() else {
            let mut style = self.typing_style();
            let f = flag(&mut style);
            *f = !*f;
            self.pending = Some(style);
            return;
        };
        let mut cells = Vec::new();
        for b in from.block..=to.block {
            let a = if b == from.block { from.col } else { 0 };
            let z = if b == to.block {
                to.col
            } else {
                self.blocks[b].len()
            };
            cells.extend((a..z).map(|c| (b, c)));
        }
        let all = cells.iter().all(|&(b, c)| {
            let mut s = self.blocks[b].cells[c].style.clone();
            *flag(&mut s)
        });
        for (b, c) in cells {
            *flag(&mut self.blocks[b].cells[c].style) = !all;
        }
    }

    fn toggle_list(&mut self, list: List) {
        let range = self.selected_blocks();
        let all = self.blocks[range.clone()].iter().all(|b| b.list == list);
        for b in range {
            self.blocks[b].list = if all { List::None } else { list };
        }
    }

    /// The link at a place: its start and end in the block.
    fn link_at(&self, at: Pos) -> Option<(usize, usize)> {
        let cells = &self.blocks[at.block].cells;
        let here = cells.get(at.col).filter(|c| c.style.link.is_some());
        let col = if here.is_some() {
            at.col
        } else {
            at.col.checked_sub(1)?
        };
        let link = cells.get(col)?.style.link.clone()?;
        let same = |c: &Cell| c.style.link.as_ref() == Some(&link);
        let start = cells[..col]
            .iter()
            .rposition(|c| !same(c))
            .map_or(0, |i| i + 1);
        let end = cells[col..]
            .iter()
            .position(|c| !same(c))
            .map_or(cells.len(), |i| col + i);
        Some((start, end))
    }

    fn open_link_prompt(&mut self) {
        let (from, to) = match self.selection() {
            Some(sel) => sel,
            None => {
                let at = self.cursor;
                let (a, b) = self
                    .link_at(at)
                    .unwrap_or_else(|| word_at(&self.blocks[at.block].plain(), at.col));
                (Pos::new(at.block, a), Pos::new(at.block, b))
            }
        };
        let url = (from < to)
            .then(|| self.blocks[from.block].cells.get(from.col))
            .flatten()
            .and_then(|c| c.style.link.as_deref().map(str::to_string));
        self.link = Some(LinkPrompt {
            existing: url.is_some(),
            url: url.unwrap_or_default(),
            from,
            to,
        });
        self.focus = Some(Focus::LinkPrompt);
    }

    fn submit_link(&mut self) {
        let Some(prompt) = self.link.take() else {
            return;
        };
        self.focus = Some(Focus::Editor);
        let url = address(prompt.url.trim());
        let link: Option<Arc<str>> = (!url.is_empty()).then(|| Arc::from(url));
        let (from, to) = (self.clamp(prompt.from), self.clamp(prompt.to));
        self.anchor = None;
        if from == to {
            // Nothing to link: the address becomes the text.
            self.cursor = from;
            if let Some(link) = link {
                let style = Style {
                    link: Some(link.clone()),
                    ..self.typing_style()
                };
                let cells: Vec<Cell> = link
                    .chars()
                    .map(|c| Cell {
                        c,
                        style: style.clone(),
                    })
                    .collect();
                self.cursor.col += cells.len();
                self.blocks[from.block]
                    .cells
                    .splice(from.col..from.col, cells);
            }
            return;
        }
        for b in from.block..=to.block {
            let a = if b == from.block { from.col } else { 0 };
            let z = if b == to.block {
                to.col
            } else {
                self.blocks[b].len()
            };
            for c in &mut self.blocks[b].cells[a..z] {
                c.style.link = link.clone();
            }
        }
        self.cursor = to;
    }
}

fn push_capped(states: &mut VecDeque<Snapshot>, state: Snapshot) {
    if states.len() >= MAX_UNDO {
        states.pop_front();
    }
    states.push_back(state);
}

fn is_single_word_char(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if !c.is_control() && !c.is_whitespace())
        && chars.next().is_none()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '\''
}

/// The word around character `col` of `text` (letters, digits and
/// apostrophes), as a character range; empty when there is none.
fn word_at(text: &str, col: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let col = col.min(chars.len());
    let mut a = col;
    while a > 0 && is_word(chars[a - 1]) {
        a -= 1;
    }
    let mut b = col;
    while b < chars.len() && is_word(chars[b]) {
        b += 1;
    }
    (a, b)
}

/// Gives every numbered item its number, counting through consecutive items
/// at the same level (with deeper lines in between). An item counts on from
/// the one above if it did, is new, or reads so (the next number, or
/// Markdown's lazy `1.` for all); else it has its own.
fn renumber(blocks: &mut [Block]) {
    // The last number at each indentation.
    let mut last = [None; MAX_INDENT as usize + 1];
    for b in blocks {
        let level = usize::from(b.indent.min(MAX_INDENT));
        // Deeper levels start again under a shallower line.
        last[level + 1..].fill(None);
        if b.list != List::Number {
            (b.number, b.counts_on) = (None, false);
        } else if let Some(above) = last[level] {
            let next = MAX_NUMBER.min(above + 1);
            b.counts_on |= b.number.is_none_or(|n| n == next || n == 1);
            if b.counts_on {
                b.number = Some(next);
            }
        } else {
            b.counts_on = false;
            b.number.get_or_insert(1);
        }
        last[level] = b.number;
    }
}

/// How many backquotes a line opening or closing code starts with, and
/// whether it can close (nothing follows them).
fn fence(b: &Block) -> Option<(usize, bool)> {
    let plain = b.plain();
    let line = plain.trim();
    let rest = line.trim_start_matches('`');
    let ticks = line.len() - rest.len();
    (b.list == List::None && ticks >= 3 && !rest.contains('`')).then_some((ticks, rest.is_empty()))
}

/// Whether each line is code: inside a pair of ```` ``` ```` lines.
fn code_lines(blocks: &[Block]) -> Vec<bool> {
    let mut code = vec![false; blocks.len()];
    let mut open: Option<(usize, usize)> = None;
    for (i, b) in blocks.iter().enumerate() {
        let Some((ticks, closes)) = fence(b) else {
            continue;
        };
        match open {
            Some((start, n)) if closes && ticks >= n => {
                code[start + 1..i].fill(true);
                open = None;
            }
            Some(_) => {}
            None => open = Some((i, ticks)),
        }
    }
    code
}

// ------------------------------------------------------------- reading

/// A list line's marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Item {
    list: List,
    /// Where the marker starts (the indentation's length), in bytes.
    indent: usize,
    /// Where the text after the marker and its space starts, in bytes.
    end: usize,
}

fn indent_len(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

/// The list marker at the start of `line`, if it is a list line.
fn item(line: &str) -> Option<Item> {
    let indent = indent_len(line);
    let rest = &line[indent..];
    let at = |list, len| {
        Some(Item {
            list,
            indent,
            end: indent + len,
        })
    };
    if rest.starts_with("• ") {
        return at(List::Bullet, "• ".len());
    }
    if ["- ", "* ", "+ "].iter().any(|m| rest.starts_with(m)) {
        return at(List::Dash, 2);
    }
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if (1..=9).contains(&digits) {
        let after = &rest[digits..];
        if after.starts_with(". ") || after.starts_with(") ") {
            return at(List::Number, digits + 2);
        }
    }
    None
}

/// One line of notes: `code` if its characters all stand for themselves.
fn read_line(line: &str, code: bool) -> Block {
    let source = Some(Arc::from(line));
    let line = line.strip_suffix('\r').unwrap_or(line);
    if code {
        return Block {
            cells: line.chars().map(plain).collect(),
            source,
            ..Block::default()
        };
    }
    if let Some(it) = item(line) {
        let columns: usize = line[..it.indent].chars().map(columns).sum();
        let digits = line[it.indent..it.end].trim_end_matches([' ', '.', ')']);
        return Block {
            list: it.list,
            indent: (columns / 2).min(usize::from(MAX_INDENT)) as u8,
            cells: parse_inline(&line[it.end..]),
            number: digits.parse().ok(),
            counts_on: false,
            source,
        };
    }
    // Spaces that don't make a whole level are part of the text.
    let columns: usize = line[..indent_len(line)].chars().map(columns).sum();
    let indent = (columns / 2).min(usize::from(MAX_INDENT));
    let (mut start, mut taken) = (0, 0);
    while taken < indent * 2 {
        taken += line[start..].chars().next().map_or(2, self::columns);
        start += 1;
    }
    Block {
        indent: indent as u8,
        cells: parse_inline(&line[start..]),
        source,
        ..Block::default()
    }
}

/// How many columns a space or tab of indentation takes.
fn columns(c: char) -> usize {
    if c == '\t' { 2 } else { 1 }
}

/// The notes in `markdown`, one block per line.
fn parse(markdown: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = markdown
        .split('\n')
        .map(|line| read_line(line, false))
        .collect();
    let code = code_lines(&blocks);
    for ((b, line), code) in blocks.iter_mut().zip(markdown.split('\n')).zip(code) {
        if code {
            *b = read_line(line, true);
        }
    }
    renumber(&mut blocks);
    blocks
}

/// A link in a line: Markdown's `[text](url)`, or a bare web address
/// (`https://…`, `http://…`, `www.…`, `mailto:…`), whose text is its address.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Link {
    /// Where the whole link ends, in bytes.
    end: usize,
    /// Where its text is; `None` for a bare address.
    text: Option<std::ops::Range<usize>>,
    url: String,
}

/// What a bare web address starts with.
const ADDRESS_STARTS: [&str; 4] = ["https://", "http://", "www.", "mailto:"];

/// How long the bare web address at the start of `chars` is; 0 if there is
/// none. It ends before a space or `<`, and before trailing punctuation,
/// which belongs to the sentence (or is a formatting marker): a `)` only if
/// the address didn't open it.
fn address_len(chars: &[char]) -> usize {
    let Some(prefix) = address_start(chars) else {
        return 0;
    };
    let mut end = chars
        .iter()
        .position(|&c| ends_address(c))
        .unwrap_or(chars.len());
    while end > 0 {
        let count = |c: char| chars[..end].iter().filter(|&&x| x == c).count();
        let trailing = match chars[end - 1] {
            ')' => count(')') > count('('),
            c => ".,;:!?\"'*_".contains(c),
        };
        if !trailing {
            break;
        }
        end -= 1;
    }
    if end > prefix.len() { end } else { 0 }
}

/// Which of [`ADDRESS_STARTS`] `chars` start with.
fn address_start(chars: &[char]) -> Option<&'static str> {
    let starts = |p: &&str| p.chars().eq(chars.iter().take(p.len()).copied());
    ADDRESS_STARTS.into_iter().find(starts)
}

fn ends_address(c: char) -> bool {
    c.is_whitespace() || c == '<'
}

/// Whether a bare web address can start after `prev`.
fn address_may_follow(prev: Option<char>) -> bool {
    prev.is_none_or(|c| !c.is_alphanumeric())
}

/// The character escaped by the backslash that `s` starts with, if it does.
fn escaped(s: &str) -> Option<char> {
    let next = s.strip_prefix('\\')?.chars().next()?;
    (next.is_ascii_punctuation() || next == '•').then_some(next)
}

/// The link starting at byte `i` of `line`, if one does.
fn link_at(line: &str, i: usize) -> Option<Link> {
    if let Some(link) = markdown_link(line, i) {
        return Some(link);
    }
    let rest = &line[i..];
    if !ADDRESS_STARTS.iter().any(|p| rest.starts_with(p))
        || !address_may_follow(line[..i].chars().next_back())
    {
        return None;
    }
    // Its characters, and where each ends. Markdown has no escapes in an
    // address, but earlier versions wrote them when it was typed.
    let (mut chars, mut ends) = (Vec::new(), Vec::new());
    let mut at = i;
    while let Some(c) = line[at..].chars().next().filter(|&c| !ends_address(c)) {
        let c = match escaped(&line[at..]) {
            Some(next) => {
                at += 1;
                next
            }
            None => c,
        };
        at += c.len_utf8();
        chars.push(c);
        ends.push(at);
    }
    let len = address_len(&chars);
    (len > 0).then(|| Link {
        end: ends[len - 1],
        text: None,
        url: chars[..len].iter().collect(),
    })
}

/// A `[text](url)` link starting at byte `i`: no `[` or `]` in the text
/// unless escaped, no spaces in the URL, and its parentheses in pairs. Or
/// `[text](<url>)`, with any but `>`.
fn markdown_link(line: &str, i: usize) -> Option<Link> {
    let start = i + line[i..].strip_prefix('[').map(|_| 1)?;
    let mut close = start;
    loop {
        let rest = &line[close..];
        close += match rest.chars().next()? {
            ']' => break,
            '[' => return None,
            c => escaped(rest).map_or(c.len_utf8(), |next| 1 + next.len_utf8()),
        };
    }
    let url_start = close + 1 + line[close + 1..].strip_prefix('(').map(|_| 1)?;
    if let Some(rest) = line[url_start..].strip_prefix('<')
        && let Some(len) = rest.find('>').filter(|&len| len > 0)
        && rest[len..].starts_with(">)")
    {
        return Some(Link {
            end: url_start + 1 + len + ">)".len(),
            text: Some(start..close),
            url: rest[..len].to_string(),
        });
    }
    let mut depth = 0;
    let len = line[url_start..].find(|c: char| {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return true,
            ')' => depth -= 1,
            _ => {}
        }
        c.is_whitespace()
    })?;
    let url_end = url_start + len;
    if len == 0 || !line[url_end..].starts_with(')') {
        return None;
    }
    Some(Link {
        end: url_end + 1,
        text: Some(start..close),
        url: line[url_start..url_end].to_string(),
    })
}

/// Whether every parenthesis in `s` has its other half.
fn parens_in_pairs(s: &str) -> bool {
    let mut depth = 0;
    s.chars().all(|c| {
        depth += i32::from(c == '(') - i32::from(c == ')');
        depth >= 0
    }) && depth == 0
}

/// A typed address as [`markdown_link`] can read it back: its spaces, and
/// its parentheses unless in pairs, as `%` codes.
fn address(typed: &str) -> String {
    let paired = parens_in_pairs(typed);
    let mut out = String::new();
    for c in typed.chars() {
        match c {
            '(' if !paired => out.push_str("%28"),
            ')' if !paired => out.push_str("%29"),
            c if c.is_whitespace() => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out
}

/// Where a link's address takes you: a scheme is added to `www.…` and
/// other addresses without one.
pub fn href(url: &str) -> String {
    let mail = url
        .get(.."mailto:".len())
        .is_some_and(|s| s.eq_ignore_ascii_case("mailto:"));
    if mail || url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    }
}

/// The formatting tags read, each opening one before its closing one.
/// Bold and italic are written as tags only where `*` can't say it
/// ([`write_inline`]).
const TAGS: [&str; 6] = ["<u>", "</u>", "<b>", "</b>", "<i>", "</i>"];

/// A piece of a line while reading it.
#[derive(Debug, Clone)]
enum Piece {
    Char(Cell),
    /// A run of `*` or `_`, `len` long: `n` of them still unused.
    Delim {
        c: char,
        n: usize,
        len: usize,
        open: bool,
        close: bool,
        style: Style,
    },
    /// One of [`TAGS`], not yet paired.
    Tag(usize, Style),
    /// A marker used up.
    Gone,
}

impl Piece {
    fn style(&mut self) -> Option<&mut Style> {
        match self {
            Piece::Char(cell) => Some(&mut cell.style),
            Piece::Delim { style, .. } | Piece::Tag(_, style) => Some(style),
            Piece::Gone => None,
        }
    }

    fn delim(&self) -> Option<(char, usize)> {
        match self {
            Piece::Delim { c, n, .. } => Some((*c, *n)),
            _ => None,
        }
    }
}

fn plain(c: char) -> Cell {
    Cell {
        c,
        style: Style::default(),
    }
}

/// One line's text (after any list marker) as styled characters.
fn parse_inline(s: &str) -> Vec<Cell> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().unwrap_or(' ');
        if let Some(next) = escaped(rest) {
            pieces.push(Piece::Char(plain(next)));
            i += 1 + next.len_utf8();
            continue;
        }
        if let Some(link) = link_at(s, i) {
            let url: Arc<str> = Arc::from(link.url);
            let cells = match link.text {
                Some(text) if !text.is_empty() => parse_inline(&s[text]),
                _ => url.chars().map(plain).collect(),
            };
            pieces.extend(cells.into_iter().map(|mut cell| {
                cell.style.link = Some(url.clone());
                Piece::Char(cell)
            }));
            i = link.end;
            continue;
        }
        if let Some(tag) = TAGS.iter().position(|t| rest.starts_with(t)) {
            pieces.push(Piece::Tag(tag, Style::default()));
            i += TAGS[tag].len();
            continue;
        }
        if c == '*' || c == '_' {
            let n = rest.chars().take_while(|x| *x == c).count();
            let prev = s[..i].chars().next_back();
            let next = s[i + n..].chars().next();
            let mut open = next.is_some_and(|x| !x.is_whitespace());
            let mut close = prev.is_some_and(|x| !x.is_whitespace());
            if c == '_' {
                open &= prev.is_none_or(|x| !x.is_alphanumeric());
                close &= next.is_none_or(|x| !x.is_alphanumeric());
            }
            pieces.push(Piece::Delim {
                c,
                n,
                len: n,
                open,
                close,
                style: Style::default(),
            });
            i += n;
            continue;
        }
        pieces.push(Piece::Char(plain(c)));
        i += c.len_utf8();
    }

    // Tags: each opening one with the next that closes it.
    let mut open_tags = [None; TAGS.len() / 2];
    for k in 0..pieces.len() {
        let Piece::Tag(tag, _) = pieces[k] else {
            continue;
        };
        let open = &mut open_tags[tag / 2];
        if tag % 2 == 0 {
            open.get_or_insert(k);
        } else if let Some(o) = open.take() {
            for s in pieces[o + 1..k].iter_mut().filter_map(Piece::style) {
                match tag / 2 {
                    0 => s.underline = true,
                    1 => s.bold = true,
                    _ => s.italic = true,
                }
            }
            pieces[o] = Piece::Gone;
            pieces[k] = Piece::Gone;
        }
    }

    // Emphasis: a closing run uses up the nearest opening run of the same
    // character, two at a time when both have two or more (bold), else
    // one (italic).
    let mut openers: Vec<usize> = Vec::new();
    for k in 0..pieces.len() {
        let Piece::Delim {
            c,
            open,
            close,
            len,
            ..
        } = pieces[k]
        else {
            continue;
        };
        if close {
            loop {
                let left = pieces[k].delim().map_or(0, |(_, n)| n);
                if left == 0 {
                    break;
                }
                // CommonMark's rule of three: a run that could open and
                // close doesn't pair with one whose lengths add up to a
                // multiple of three (unless both are), so `**a*b***` is
                // bold "a*b*" with italic "b".
                let pairs = |o: usize| match pieces[o] {
                    Piece::Delim {
                        c: oc,
                        len: olen,
                        close: oclose,
                        ..
                    } => {
                        oc == c
                            && !((open || oclose)
                                && (olen + len) % 3 == 0
                                && !(olen % 3 == 0 && len % 3 == 0))
                    }
                    _ => false,
                };
                let Some(oi) = openers.iter().rposition(|&o| pairs(o)) else {
                    break;
                };
                let o = openers[oi];
                let have = pieces[o].delim().map_or(0, |(_, n)| n);
                let used = if have >= 2 && left >= 2 { 2 } else { 1 };
                for p in &mut pieces[o + 1..k] {
                    if let Some(s) = p.style() {
                        if used == 2 {
                            s.bold = true;
                        } else {
                            s.italic = true;
                        }
                    }
                }
                for at in [o, k] {
                    if let Piece::Delim { n, .. } = &mut pieces[at] {
                        *n -= used;
                    }
                }
                // Openers between the two can no longer close anything.
                openers.truncate(oi + 1);
                if have == used {
                    openers.pop();
                }
            }
        }
        if open && pieces[k].delim().is_some_and(|(_, n)| n > 0) {
            openers.push(k);
        }
    }

    let mut out = Vec::new();
    for p in pieces {
        match p {
            Piece::Gone => {}
            Piece::Char(cell) => out.push(cell),
            Piece::Delim { c, n, style, .. } => {
                out.extend((0..n).map(|_| Cell {
                    c,
                    style: style.clone(),
                }));
            }
            Piece::Tag(tag, style) => {
                out.extend(TAGS[tag].chars().map(|c| Cell {
                    c,
                    style: style.clone(),
                }));
            }
        }
    }
    out
}

// ------------------------------------------------------------- writing

/// The notes as Markdown: a line per block, `code` saying which are code.
/// A line that still reads as its block is written as it was; so is one that
/// did before it became code, as it may not stay so (a fence being typed).
fn write(blocks: &[Block], code: &[bool]) -> String {
    blocks
        .iter()
        .zip(code)
        .map(|(b, &code)| match &b.source {
            Some(source) if reads_as(source, b, code) || code && reads_as(source, b, false) => {
                source.to_string()
            }
            _ => write_line(b, code),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn reads_as(line: &str, b: &Block, code: bool) -> bool {
    let read = read_line(line, code);
    (read.list, read.indent, &read.cells) == (b.list, b.indent, &b.cells)
        // Counting on, a lazy `1.` stays one.
        && (read.number == b.number || (b.counts_on && read.number == Some(1)))
}

fn write_line(b: &Block, code: bool) -> String {
    let mut line = "  ".repeat(usize::from(b.indent));
    match b.list {
        List::None => {}
        List::Bullet => line.push_str("• "),
        List::Dash => line.push_str("- "),
        List::Number => line.push_str(&format!("{}. ", b.number.unwrap_or(1))),
    }
    if code && b.cells.iter().all(|c| c.style == Style::default()) {
        line.extend(b.cells.iter().map(|c| c.c));
        return line;
    }
    let text = write_inline(&b.cells);
    // A paragraph that would read as a list item keeps its text.
    match item(&text) {
        Some(it) if b.list == List::None => {
            let at = match it.list {
                List::Number => text.find(['.', ')']).unwrap_or(0),
                _ => it.indent,
            };
            line.push_str(&text[..at]);
            line.push('\\');
            line.push_str(&text[at..]);
        }
        _ => line.push_str(&text),
    }
    line
}

/// Writes cells `from..to` of a line, a stretch of one style: escaped where
/// they would read as formatting, but a web address as it is.
fn write_text(line: &[Cell], from: usize, to: usize, out: &mut String) {
    let linked = line[from].style.link.is_some();
    let mut i = from;
    // A character to escape so that an address isn't read as one.
    let mut defused = None;
    while i < to {
        if address_may_follow(out.chars().next_back()) {
            match address_at(line, i, to) {
                Some(0) => {}
                Some(len) => {
                    out.extend(line[i..i + len].iter().map(|c| c.c));
                    i += len;
                    continue;
                }
                None => defused = (i..to).find(|&k| [':', '.'].contains(&line[k].c)),
            }
        }
        let c = line[i].c;
        let side = |k: Option<usize>| {
            k.filter(|k| (from..to).contains(k))
                .is_some_and(|k| line[k].c.is_alphanumeric())
        };
        let special = match c {
            '\\' | '*' => true,
            '[' => linked || opens_link(&line[i..]),
            ']' => linked,
            '_' => !(side(i.checked_sub(1)) && side(Some(i + 1))),
            '<' => TAGS
                .iter()
                .any(|t| t.chars().eq(line[i..].iter().take(t.len()).map(|c| c.c))),
            _ => defused == Some(i),
        };
        if special {
            out.push('\\');
        }
        out.push(c);
        i += 1;
    }
}

/// Whether the `[` that `cells` start with could read as a link's.
fn opens_link(cells: &[Cell]) -> bool {
    cells.windows(2).any(|w| (w[0].c, w[1].c) == (']', '('))
}

/// What reads as a bare web address from cell `i`, in a stretch of one style
/// ending at `to`: its length if it can be written as it is, `None` if it
/// has to be escaped, for it wouldn't read back as the same characters. Not
/// if anything but the end or a space follows directly (a marker there
/// would read as part of it).
fn address_at(line: &[Cell], i: usize, to: usize) -> Option<usize> {
    let chars = |n: usize| -> Vec<char> { line[i..to].iter().take(n).map(|c| c.c).collect() };
    if address_start(&chars("https://".len())).is_none() {
        return Some(0);
    }
    let chars = chars(to - i);
    let stretch = chars.iter().take_while(|&&c| !ends_address(c));
    let link = &line[i].style.link;
    let ends = match line.get(i + stretch.clone().count()) {
        None => true,
        Some(after) if after.style.link == *link => ends_address(after.c),
        Some(_) => link.is_some(),
    };
    // Inside a link its text's brackets have to be escaped.
    let clash = |c: &char| *c == '\\' || link.is_some() && "[]".contains(*c);
    (ends && !stretch.clone().any(clash)).then(|| address_len(&chars))
}

/// Closes open markers (innermost first) until `keep` are left.
fn close_to(out: &mut String, open: &mut Vec<Mark>, keep: usize) {
    while open.len() > keep {
        out.push_str(open.pop().map_or("", |(_, close)| close));
    }
}

/// What opens and closes a style.
type Mark = (&'static str, &'static str);

/// A line's characters as Markdown, the markers opened and closed where
/// the style changes. Where `*` markers touching each other would read
/// differently (`**a*b****c*`), bold and italic are tags instead.
fn write_inline(cells: &[Cell]) -> String {
    // Spaces lose bold and italic, whose markers may not start or end on a
    // space.
    let mut cells = cells.to_vec();
    for cell in cells.iter_mut().filter(|c| c.c.is_whitespace()) {
        cell.style.bold = false;
        cell.style.italic = false;
    }
    let out = write_marked(&cells, ("**", "**"), ("*", "*"));
    if parse_inline(&out)
        .iter()
        .map(looks)
        .eq(cells.iter().map(looks))
    {
        out
    } else {
        write_marked(&cells, ("<b>", "</b>"), ("<i>", "</i>"))
    }
}

/// A character and the style it shows: bold and italic don't on a space.
fn looks(cell: &Cell) -> (char, (bool, bool, bool)) {
    let (u, b, i) = cell.style.marks();
    let space = cell.c.is_whitespace();
    (cell.c, (u, b && !space, i && !space))
}

fn write_marked(cells: &[Cell], bold: Mark, italic: Mark) -> String {
    let end_of = |k: usize, same: &dyn Fn(&Style) -> bool| {
        let rest = cells[k..].iter().position(|c| !same(&c.style));
        rest.map_or(cells.len(), |n| k + n)
    };
    let mut out = String::new();
    // The open markers, outermost first: underline, bold, italic.
    let mut open: Vec<Mark> = Vec::new();
    let mut k = 0;
    while k < cells.len() {
        let link = cells[k].style.link.clone();
        // The characters of one link, or of no link.
        let end = end_of(k, &|s| s.link == link);
        if let Some(url) = &link {
            close_to(&mut out, &mut open, 0);
            if is_bare(cells, k, end, url) && address_may_follow(out.chars().next_back()) {
                out.push_str(url);
                k = end;
                continue;
            }
            out.push('[');
        }
        while k < end {
            let style = &cells[k].style;
            let to = end_of(k, &|s| s == style);
            let (u, b, i) = style.marks();
            let want: Vec<Mark> = [(u, ("<u>", "</u>")), (b, bold), (i, italic)]
                .into_iter()
                .filter_map(|(on, m)| on.then_some(m))
                .collect();
            // Keep what is open and still wanted, in the same order.
            let keep = open.iter().zip(&want).take_while(|(a, b)| a == b).count();
            close_to(&mut out, &mut open, keep);
            for &m in &want[keep..] {
                out.push_str(m.0);
                open.push(m);
            }
            write_text(cells, k, to, &mut out);
            k = to;
        }
        if let Some(url) = &link {
            close_to(&mut out, &mut open, 0);
            // An address as earlier versions wrote it, in `<…>`, may have these.
            let (open, close) = if url.contains(char::is_whitespace) || !parens_in_pairs(url) {
                ("](<", ">)")
            } else {
                ("](", ")")
            };
            out.push_str(open);
            out.push_str(url);
            out.push_str(close);
        }
    }
    close_to(&mut out, &mut open, 0);
    out
}

/// Whether the link in cells `from..to` can be written as just its address:
/// that is its text, and what follows doesn't read as more of it.
fn is_bare(cells: &[Cell], from: usize, to: usize, url: &str) -> bool {
    let plain = |c: &Cell| c.style.marks() == (false, false, false);
    if !url.chars().eq(cells[from..to].iter().map(|c| c.c))
        || url.contains('\\')
        || !cells[from..to].iter().all(plain)
    {
        return false;
    }
    let rest = &cells[to..];
    let stretch = rest
        .iter()
        .position(|c| ends_address(c.c))
        .unwrap_or(rest.len());
    // Through the space (or `<`) that ends it: markers and links before it
    // would be taken in.
    let text = |c: &Cell| plain(c) && c.style.link.is_none();
    let chars: Vec<char> = cells[from..to + stretch].iter().map(|c| c.c).collect();
    rest[..stretch].iter().all(text)
        && rest.get(stretch).is_none_or(|c| c.style.link.is_none())
        && address_len(&chars) == to - from
}

// ------------------------------------------------------------ link prompt

/// `⌘K`'s prompt under an editor, while it is open: the address (with
/// the id `id`, to focus it), Remove for a link already there, and ×.
pub fn link_prompt<'a, M: Clone + 'a>(
    content: &'a Content,
    id: &'static str,
    on: impl Fn(Action) -> M + Clone + 'a,
) -> Option<Element<'a, M>> {
    let (url, existing) = content.link_prompt()?;
    let input = text_input("Paste or type a link, then press Enter", url)
        .id(id)
        .on_input({
            let on = on.clone();
            move |s| on(Action::LinkInput(s))
        })
        .on_submit(on(Action::LinkSubmit))
        .size(theme::TEXT_BODY)
        .padding([6, 10])
        .style(theme::input);
    let mut bar = row![theme::icon(theme::Icon::Link).width(16).height(16), input]
        .spacing(8)
        .align_y(Center);
    if existing {
        bar = bar.push(
            button(text("Remove link").size(theme::TEXT_SMALL))
                .style(theme::text_button)
                .on_press(on(Action::LinkRemove)),
        );
    }
    bar = bar.push(
        button(theme::icon(theme::Icon::Close).width(16).height(16))
            .padding(4)
            .style(theme::icon_button)
            .on_press(on(Action::LinkCancel)),
    );
    Some(bar.into())
}

// ----------------------------------------------------------------- toolbar

fn shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

/// The formatting buttons: bold, italic, underline, link, then the three
/// lists.
pub fn toolbar<'a, M: Clone + 'a>(on: impl Fn(Command) -> M + 'a) -> Element<'a, M> {
    let tool = |label: Element<'a, M>, tip: String, cmd: Command| -> Element<'a, M> {
        tooltip(
            button(container(label).center(22))
                .padding(0)
                .style(theme::icon_button)
                .on_press(on(cmd)),
            theme::tip(tip),
            tooltip::Position::Bottom,
        )
        .into()
    };
    let letter = |s: &'a str, font: Font| text(s).size(theme::TEXT_BODY).font(font).into();
    let underline: Element<'a, M> = rich_text([span::<(), _>("U").underline(true)])
        .size(theme::TEXT_BODY)
        .into();
    let icon = |which: theme::Icon| theme::icon(which).width(16).height(16).into();
    let italic = Font {
        style: FontStyle::Italic,
        ..theme::FONT
    };
    row![
        tool(
            letter("B", theme::FONT_BOLD),
            format!("Bold  {}", shortcut("B")),
            Command::Bold
        ),
        tool(
            letter("I", italic),
            format!("Italic  {}", shortcut("I")),
            Command::Italic
        ),
        tool(
            underline,
            format!("Underline  {}", shortcut("U")),
            Command::Underline
        ),
        tool(
            icon(theme::Icon::Link),
            format!("Link  {}", shortcut("K")),
            Command::Link
        ),
        container(text("")).width(6),
        tool(
            icon(theme::Icon::ListBullet),
            format!("Bullet list  {}", shortcut("⇧8")),
            Command::Bullets
        ),
        tool(
            icon(theme::Icon::ListDash),
            "Dash list".into(),
            Command::Dashes
        ),
        tool(
            icon(theme::Icon::ListNumber),
            format!("Numbered list  {}", shortcut("⇧7")),
            Command::Numbers
        ),
    ]
    .spacing(2)
    .align_y(Center)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(md: &str) {
        assert_eq!(Content::with_text(md).text(), md, "{md:?}");
    }

    fn styled(md: &str) -> Vec<(String, &'static str)> {
        let c = Content::with_text(md);
        c.blocks[0]
            .runs()
            .into_iter()
            .map(|(t, s)| {
                let name = match (s.bold, s.italic, s.underline, s.link.is_some()) {
                    (_, _, _, true) => "link",
                    (true, true, _, _) => "bold italic",
                    (true, _, _, _) => "bold",
                    (_, true, _, _) => "italic",
                    (_, _, true, _) => "underline",
                    _ => "plain",
                };
                (t, name)
            })
            .collect()
    }

    #[test]
    fn reads_markdown_formatting() {
        assert_eq!(
            styled("a **b** *c* <u>d</u> ***e*** __f__ _g_ snake_case"),
            vec![
                ("a ".into(), "plain"),
                ("b".into(), "bold"),
                (" ".into(), "plain"),
                ("c".into(), "italic"),
                (" ".into(), "plain"),
                ("d".into(), "underline"),
                (" ".into(), "plain"),
                ("e".into(), "bold italic"),
                (" ".into(), "plain"),
                ("f".into(), "bold"),
                (" ".into(), "plain"),
                ("g".into(), "italic"),
                (" snake_case".into(), "plain"),
            ]
        );
        assert_eq!(
            styled("**ab*c***"),
            vec![("ab".into(), "bold"), ("c".into(), "bold italic")]
        );
        // Unclosed or spaced markers, and escapes, are text.
        assert_eq!(
            styled("2 * 3 * 4 **open \\*x\\*"),
            vec![("2 * 3 * 4 **open *x*".into(), "plain")]
        );
        assert_eq!(
            styled("see [the **docs**](https://x.y/a_b) or https://q.r/s_t."),
            vec![
                ("see ".into(), "plain"),
                ("the ".into(), "link"),
                ("docs".into(), "link"),
                (" or ".into(), "plain"),
                ("https://q.r/s_t".into(), "link"),
                (".".into(), "plain"),
            ]
        );
    }

    #[test]
    fn reads_lists() {
        let c = Content::with_text("• a\n  - b\n1. c\n    2) d\nplain\n  indented");
        let kinds: Vec<(List, u8, String)> = c
            .blocks
            .iter()
            .map(|b| (b.list, b.indent, b.plain()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (List::Bullet, 0, "a".into()),
                (List::Dash, 1, "b".into()),
                (List::Number, 0, "c".into()),
                (List::Number, 2, "d".into()),
                (List::None, 0, "plain".into()),
                (List::None, 1, "indented".into()),
            ]
        );
    }

    #[test]
    fn writes_what_it_reads() {
        for md in [
            "",
            "plain text",
            "**bold** and *italic* and <u>under</u>",
            "***both*** then **b*bi***",
            "H**ello** w*or*ld",
            "<u>**x**</u> y",
            "[a **link**](https://x.y) and https://bare.example/p_q",
            "• a\n  • b\n- c\n1. d\n2. e\n  1. f\n3. g",
            "\n\nblank lines\n\n",
            "2 \\* 3 and \\[not a link\\] and a_b\\_ and \\<u> tag",
            "\\- not a list\n1\\. nor this",
        ] {
            round_trip(md);
        }
        // Formatting across a space closes and opens around it.
        let mut c = Content::with_text("ab cd");
        c.perform(Action::SelectAll);
        c.perform(Action::Format(Command::Bold));
        assert_eq!(c.text(), "**ab** **cd**");
    }

    fn typed(c: &mut Content, s: &str) {
        c.perform(Action::Insert(s.into()));
    }

    #[test]
    fn typing_with_styles_and_list_shortcuts() {
        let mut c = Content::default();
        typed(&mut c, "* milk");
        assert_eq!(c.text(), "• milk");
        c.perform(Action::Enter);
        typed(&mut c, "eggs ");
        c.perform(Action::Format(Command::Bold));
        typed(&mut c, "now");
        c.perform(Action::Format(Command::Bold));
        typed(&mut c, "!");
        assert_eq!(c.text(), "• milk\n• eggs **now**!");
        // Enter on an empty item ends the list (the line stays, as a
        // paragraph); Backspace at an item's start takes the marker away,
        // then joins the lines.
        c.perform(Action::Enter);
        c.perform(Action::Enter);
        typed(&mut c, "1. one");
        c.perform(Action::Enter);
        typed(&mut c, "two");
        assert_eq!(c.text(), "• milk\n• eggs **now**!\n1. one\n2. two");
        c.perform(Action::Move {
            motion: Motion::BlockStart,
            select: false,
        });
        c.perform(Action::Backspace);
        assert_eq!(c.text(), "• milk\n• eggs **now**!\n1. one\ntwo");
        c.perform(Action::Backspace);
        assert_eq!(c.text(), "• milk\n• eggs **now**!\n1. onetwo");
        // Nested items step out one level on an empty Enter.
        let mut c = Content::with_text("• a");
        c.perform(Action::Move {
            motion: Motion::DocEnd,
            select: false,
        });
        c.perform(Action::Enter);
        c.perform(Action::Format(Command::Indent));
        assert_eq!(c.text(), "• a\n  • ");
        c.perform(Action::Enter);
        assert_eq!(c.text(), "• a\n• ");
    }

    #[test]
    fn formatting_a_selection() {
        let mut c = Content::with_text("one two\nthree");
        c.perform(Action::MoveTo {
            at: Pos::new(0, 4),
            select: false,
        });
        c.perform(Action::MoveTo {
            at: Pos::new(1, 2),
            select: true,
        });
        c.perform(Action::Format(Command::Italic));
        assert_eq!(c.text(), "one *two*\n*th*ree");
        c.perform(Action::Format(Command::Italic));
        assert_eq!(c.text(), "one two\nthree");
        c.perform(Action::Format(Command::Numbers));
        assert_eq!(c.text(), "1. one two\n2. three");
        c.perform(Action::Format(Command::Numbers));
        assert_eq!(c.text(), "one two\nthree");
        // Typing replaces the selection.
        typed(&mut c, "X");
        assert_eq!(c.text(), "one Xree");
        assert_eq!(c.cursor(), Pos::new(0, 5));
    }

    #[test]
    fn cmd_k_asks_for_an_address() {
        let mut c = Content::with_text("see the docs");
        c.perform(Action::MoveTo {
            at: Pos::new(0, 10),
            select: false,
        });
        c.perform(Action::Format(Command::Link));
        assert_eq!(c.link_prompt(), Some(("", false)));
        assert_eq!(c.take_focus(), Some(Focus::LinkPrompt));
        c.perform(Action::LinkInput("https://x.y".into()));
        c.perform(Action::LinkSubmit);
        assert_eq!(c.text(), "see the [docs](https://x.y)");
        assert_eq!(c.take_focus(), Some(Focus::Editor));
        // In a link: the prompt has its address; empty takes it away.
        c.perform(Action::MoveTo {
            at: Pos::new(0, 9),
            select: false,
        });
        c.perform(Action::Format(Command::Link));
        assert_eq!(c.link_prompt(), Some(("https://x.y", true)));
        c.perform(Action::LinkInput(String::new()));
        c.perform(Action::LinkSubmit);
        assert_eq!(c.text(), "see the docs");
        // Nothing there: the address becomes the text.
        let mut c = Content::with_text("go ");
        c.perform(Action::Move {
            motion: Motion::DocEnd,
            select: false,
        });
        c.perform(Action::Format(Command::Link));
        c.perform(Action::LinkInput("www.x.y".into()));
        c.perform(Action::LinkSubmit);
        assert_eq!(c.text(), "go www.x.y");
        // Typing after a link doesn't extend it.
        typed(&mut c, " ok");
        assert_eq!(c.text(), "go www.x.y ok");
        assert_eq!(href("www.x.y"), "https://www.x.y");
    }

    #[test]
    fn paste_reads_markdown_and_copy_writes_it() {
        let mut c = Content::with_text("ab");
        c.perform(Action::MoveTo {
            at: Pos::new(0, 1),
            select: false,
        });
        c.perform(Action::Paste("**x**\n- y".into()));
        assert_eq!(c.text(), "a**x**\n- yb");
        c.perform(Action::MoveTo {
            at: Pos::new(0, 0),
            select: false,
        });
        c.perform(Action::MoveTo {
            at: Pos::new(1, 1),
            select: true,
        });
        assert_eq!(c.selected_text().as_deref(), Some("a**x**\n- y"));
    }

    #[test]
    fn moving_by_words_and_blocks() {
        let mut c = Content::with_text("one, two\nthree");
        let mv = |c: &mut Content, motion| {
            c.perform(Action::Move {
                motion,
                select: false,
            });
            c.cursor()
        };
        assert_eq!(mv(&mut c, Motion::WordRight), Pos::new(0, 3));
        assert_eq!(mv(&mut c, Motion::WordRight), Pos::new(0, 8));
        assert_eq!(mv(&mut c, Motion::Right), Pos::new(1, 0));
        assert_eq!(mv(&mut c, Motion::WordLeft), Pos::new(0, 8));
        assert_eq!(mv(&mut c, Motion::WordLeft), Pos::new(0, 5));
        c.perform(Action::SelectWord(Pos::new(1, 2)));
        assert_eq!(c.selection(), Some((Pos::new(1, 0), Pos::new(1, 5))));
        // Left with a selection goes to its start.
        assert_eq!(mv(&mut c, Motion::Left), Pos::new(1, 0));
    }

    /// An empty list item is not blank: the placeholder would cover its
    /// marker.
    #[test]
    fn a_list_marker_alone_is_not_empty() {
        let mut c = Content::default();
        assert!(c.is_empty());
        c.perform(Action::Format(Command::Numbers));
        assert!(!c.is_empty());
        assert_eq!(c.text(), "1. ");
        c.perform(Action::Format(Command::Numbers));
        c.perform(Action::Format(Command::Indent));
        assert!(!c.is_empty());
    }

    #[test]
    fn numbering() {
        let c = Content::with_text("1. a\n  1. b\n  2. c\n1. d\nx\n1. e");
        assert_eq!(c.numbers(), vec![1, 1, 2, 2, 0, 1]);
    }

    fn go(c: &mut Content, block: usize, col: usize) {
        let at = Pos::new(block, col);
        c.perform(Action::MoveTo { at, select: false });
    }

    /// Editing a line leaves the others as they were, odd spacing, lazy
    /// numbers and old Markdown included.
    #[test]
    fn an_edit_changes_only_its_line() {
        let md = "14. November: review\n   * odd\n\n1. a\n1. b\n- [ ] call\nend";
        let mut c = Content::with_text(md);
        go(&mut c, 6, 3);
        typed(&mut c, "!");
        assert_eq!(c.text(), format!("{md}!"));
        go(&mut c, 0, 0);
        typed(&mut c, "late ");
        assert_eq!(
            c.text(),
            format!("{md}!").replace("14. November", "14. late November")
        );
        // A line changed and changed back is as it was, too.
        go(&mut c, 1, 0);
        typed(&mut c, "x");
        c.perform(Action::Backspace);
        assert!(c.text().contains("\n   * odd\n"));
    }

    #[test]
    fn numbers_count_on_or_stay_their_own() {
        let mut c = Content::default();
        typed(&mut c, "14. November");
        c.perform(Action::Enter);
        typed(&mut c, "15");
        assert_eq!(c.text(), "14. November\n15. 15");
        // A new item moves those that count on, not one with its own number.
        let mut c = Content::with_text("1. a\n2. b\n9. c\n\n3. d");
        assert_eq!(c.numbers(), vec![1, 2, 9, 0, 3]);
        go(&mut c, 0, 1);
        c.perform(Action::Enter);
        typed(&mut c, "new");
        assert_eq!(c.text(), "1. a\n2. new\n3. b\n9. c\n\n3. d");
        // An item left without the one above keeps its number.
        go(&mut c, 0, 0);
        c.perform(Action::Backspace);
        assert_eq!(c.text(), "a\n2. new\n3. b\n9. c\n\n3. d");
        // Indented, it starts a list of its own.
        go(&mut c, 2, 0);
        c.perform(Action::Format(Command::Indent));
        assert_eq!(c.text(), "a\n2. new\n  1. b\n9. c\n\n3. d");
    }

    /// Doing anything in the editor closes the link prompt: it is about
    /// text that may no longer be there.
    #[test]
    fn editing_closes_the_link_prompt() {
        let mut c = Content::with_text("hello world\nsecond line");
        go(&mut c, 0, 6);
        c.perform(Action::MoveTo {
            at: Pos::new(1, 1),
            select: true,
        });
        c.perform(Action::Format(Command::Link));
        c.perform(Action::LinkInput("https://x.y".into()));
        c.perform(Action::SelectAll);
        assert_eq!(c.link_prompt(), None);
        typed(&mut c, "short");
        assert!(!c.perform(Action::LinkSubmit));
        assert_eq!(c.text(), "short");
    }

    /// Opening the link prompt, or a key with nothing to do, is no change.
    #[test]
    fn only_changes_count_as_edits() {
        let mut c = Content::with_text("a\n14. b");
        for action in [
            Action::Format(Command::Link),
            Action::LinkInput("x".into()),
            Action::LinkCancel,
            Action::Backspace,
            Action::Format(Command::Outdent),
            Action::SelectAll,
        ] {
            assert!(!c.perform(action));
        }
        assert_eq!(c.version(), 0);
        assert!(c.perform(Action::Backspace));
        assert_eq!(c.version(), 1);
    }

    #[test]
    fn addresses_and_links_survive() {
        for url in [
            "https://en.wikipedia.org/wiki/Rust_(film)",
            "https://x.y/_next/a*b__c?d=[e]",
        ] {
            // Typed, it is a link when read again; removing one and pasting
            // write it as it is, too.
            let md = format!("see {url}, ok");
            let mut c = Content::default();
            typed(&mut c, &md);
            assert_eq!(c.text(), md);
            let mut c = Content::with_text(&md);
            assert_eq!(c.blocks[0].cells[4].style.link.as_deref(), Some(url));
            assert_eq!(c.blocks[0].plain(), md);
            go(&mut c, 0, 6);
            c.perform(Action::Format(Command::Link));
            c.perform(Action::LinkRemove);
            assert_eq!(c.text(), md);
        }
        // As versions before wrote a typed address.
        assert_eq!(
            styled("https://x.y/a\\_\\(b)"),
            vec![("https://x.y/a_(b)".into(), "link")]
        );
        for (text, url, stored) in [
            ("docs", "https://x.y/a_(b)", "[docs](https://x.y/a_(b))"),
            ("docs", "https://x.y/a b)", "[docs](https://x.y/a%20b%29)"),
            ("a[1]", "https://x.y", "[a\\[1\\]](https://x.y)"),
        ] {
            let mut c = Content::with_text(text);
            c.perform(Action::SelectAll);
            c.perform(Action::Format(Command::Link));
            c.perform(Action::LinkInput(url.into()));
            c.perform(Action::LinkSubmit);
            assert_eq!(c.text(), stored);
            assert_eq!(styled(stored), vec![(text.into(), "link")]);
        }
    }

    /// `*` markers touching each other would be ambiguous.
    #[test]
    fn overlapping_styles_in_a_word_are_written_as_tags() {
        let mut c = Content::with_text("**ab**c");
        go(&mut c, 0, 1);
        c.perform(Action::MoveTo {
            at: Pos::new(0, 3),
            select: true,
        });
        c.perform(Action::Format(Command::Italic));
        assert_eq!(c.text(), "<b>a<i>b</i></b><i>c</i>");
        assert_eq!(
            styled(&c.text()),
            vec![
                ("a".into(), "bold"),
                ("b".into(), "bold italic"),
                ("c".into(), "italic")
            ]
        );
    }

    #[test]
    fn checkboxes_and_code_are_not_escaped() {
        let mut c = Content::default();
        typed(&mut c, "- [ ] call\n[x] y");
        assert_eq!(c.text(), "- [ ] call\n- [x] y");
        // Between fences characters stand for themselves, typed or pasted.
        let mut c = Content::with_text("```\nx = a[1] * 2\n```");
        go(&mut c, 1, 12);
        typed(&mut c, " * _b");
        c.perform(Action::Enter);
        c.perform(Action::Paste("   *p* = 1\n- q".into()));
        let md = "```\nx = a[1] * 2 * _b\n   *p* = 1\n- q\n```";
        assert_eq!(c.text(), md);
        c.perform(Action::SelectBlock(Pos::new(1, 0)));
        assert_eq!(c.selected_text().as_deref(), Some("x = a[1] * 2 * _b"));
        // Text that a new fence turns into code for now keeps its styles.
        let mut c = Content::with_text("\n**b** \\* c\n```\ncode\n```");
        typed(&mut c, "```");
        assert_eq!(c.text(), "```\n**b** \\* c\n```\ncode\n```");
    }

    /// An emoji of several characters, or a letter and its accent, is one.
    #[test]
    fn the_cursor_moves_and_deletes_by_whole_characters() {
        for one in ["👩‍👩‍👧", "👍🏽", "🇫🇷", "e\u{301}"] {
            let len = one.chars().count();
            let mut c = Content::with_text(&format!("a{one}b"));
            go(&mut c, 0, 1);
            let motion = |motion| Action::Move {
                motion,
                select: false,
            };
            c.perform(motion(Motion::Right));
            assert_eq!(c.cursor(), Pos::new(0, 1 + len));
            c.perform(motion(Motion::Left));
            assert_eq!(c.cursor(), Pos::new(0, 1));
            let mut d = c.clone();
            d.perform(Action::Delete);
            assert_eq!(d.text(), "ab");
            go(&mut c, 0, 1 + len);
            c.perform(Action::Backspace);
            assert_eq!(c.text(), "ab");
        }
    }

    #[test]
    fn every_line_break_pasted_starts_a_line() {
        let mut c = Content::default();
        c.perform(Action::Paste("a\r\nb\rc\u{2028}d\u{2029}e\u{85}f".into()));
        assert_eq!(c.text(), "a\nb\nc\nd\ne\nf");
    }

    /// Whatever is stored comes back as it was when nothing is changed.
    #[test]
    fn unchanged_notes_are_written_as_they_were() {
        for md in [
            "14. November is the deadline\n15. November: ship",
            "Agenda\n2026. was fine\n007. too\n0. zero",
            "1. a\n\n2. b\n\n3. c",
            "1. lazy\n1. lazy\n1. lazy\n5) five\n6) six",
            "* a\n+ b\n\t- c\n   - d\n                - deep",
            " one\n   three\n\tif tab:\n              deep\n   ",
            "- [ ] todo\n- [x] done\n- \\[ \\] escaped before",
            "```rust\nif a[1] * 2 { *p = \"\\_\"; }\n   - x\n\n14. y\n```\nafter *it*",
            "```\nnever closed * a\n- item",
            "````\n```\n*a*\n```\n````",
            "# H\n> *q*\n| a | b |\n|---|---|\n---\n***\n* * *",
            "2 * 3 * 4 **open \\*x\\* __init__ C:\\new\\_x a\\",
            "https://x.y** *https://x.y [t](my file) [a[1]](https://x.y) ![i](u)",
            "[docs](https://x.y/Rust_(film)) https://x.y/a_(b) www. https://",
            "crlf\r\n1. a\r\n\r\nlone\rcr \u{2028} \u{2029} \u{85}",
            "é e\u{301} 👩‍👩‍👧 日本語 שלום\u{a0}x",
            "</u>a<u>b</u> <b>c</b><i>d <u></u>",
            "x  \ny \n",
        ] {
            round_trip(md);
        }
        let mut rng = Rng(1);
        for _ in 0..1_500 {
            let md: String = (0..rng.below(24)).map(|_| rng.pick(PIECES)).collect();
            round_trip(&md);
        }
    }

    /// Bits of Markdown, for random notes.
    const PIECES: &[&str] = &[
        "a",
        "B",
        "é",
        "👩‍👩‍👧",
        " ",
        "  ",
        "\t",
        "\n",
        "\n",
        "\r\n",
        "*",
        "**",
        "_",
        "\\",
        "`",
        "```\n",
        "[",
        "]",
        "(",
        ")",
        "](",
        "<u>",
        "</u>",
        "<b>",
        "</i>",
        "- ",
        "• ",
        "* ",
        "1. ",
        "2) ",
        "14. ",
        "[x](u)",
        "https://x.y",
        "www.",
        ".",
        "0",
    ];

    /// A repeatable random number generator (xorshift).
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            ((self.0 >> 16) % n as u64) as usize
        }

        fn pick<T: Copy>(&mut self, from: &[T]) -> T {
            from[self.below(from.len())]
        }

        /// Styled characters: runs of `pieces`.
        fn cells(&mut self, pieces: &[&str]) -> Vec<Cell> {
            let mut out = Vec::new();
            for _ in 0..1 + self.below(6) {
                let style = Style {
                    bold: self.below(2) == 0,
                    italic: self.below(2) == 0,
                    underline: self.below(4) == 0,
                    link: (self.below(4) == 0).then(|| {
                        self.pick(&["https://x.y", "www.q.r/_a_(b)", "mailto:a@b"])
                            .into()
                    }),
                };
                out.extend(self.pick(pieces).chars().map(|c| Cell {
                    c,
                    style: style.clone(),
                }));
            }
            out
        }
    }

    /// Random styled notes read back as they looked, whatever is in them.
    #[test]
    fn what_is_written_reads_back_the_same() {
        let words = ["a", "b", "ab", " ", "a b"];
        let marks = [
            "a", "é", " ", "*", "_", "\\", "[", "]", "(", ")", "](", "<", "u>", "<b>", "</i>", "1",
            ". ", "- ", "• ", "```", ".", ":",
        ];
        let addresses = [
            "https://x.y",
            "www.q.r/_a_(b)",
            "http",
            "s://x",
            "www.",
            "a",
            " ",
            "_",
            "*",
            ")",
            "(",
            "[i]",
            "\\",
            "<",
            ".",
            "mailto:a@b",
        ];
        let mut rng = Rng(2);
        for n in 0..5_000 {
            let pieces: &[&str] = [&words[..], &marks, &addresses][n % 3];
            let mut blocks: Vec<Block> = (0..1 + rng.below(3))
                .map(|_| Block {
                    list: rng.pick(&[
                        List::None,
                        List::None,
                        List::Bullet,
                        List::Dash,
                        List::Number,
                    ]),
                    indent: rng.below(3) as u8,
                    cells: rng.cells(pieces),
                    number: rng.pick(&[None, None, Some(1), Some(14)]),
                    ..Block::default()
                })
                .collect();
            // A paragraph starting with spaces reads as indented.
            for b in blocks.iter_mut().filter(|b| b.list == List::None) {
                let spaces = b.cells.iter().take_while(|c| c.c == ' ').count();
                b.cells.drain(..spaces);
            }
            renumber(&mut blocks);
            // Code has no styles to keep.
            let code = code_lines(&blocks);
            if code.contains(&true) {
                continue;
            }
            let md = write(&blocks, &code);
            let read = parse(&md);
            assert_eq!(read.len(), blocks.len(), "{md}");
            for (r, b) in read.iter().zip(&blocks) {
                assert_eq!(
                    (r.list, r.indent, r.number),
                    (b.list, b.indent, b.number),
                    "{md}"
                );
                let cells = |b: &Block| b.cells.iter().map(looks).collect::<Vec<_>>();
                assert_eq!(cells(r), cells(b), "{md}");
                for (r, b) in r.cells.iter().zip(&b.cells) {
                    // A typed address reads as a link.
                    let link = b.style.link.clone().or_else(|| {
                        let url = r.style.link.clone()?;
                        r.style
                            .link
                            .clone()
                            .filter(|_| address_len(&url.chars().collect::<Vec<_>>()) > 0)
                    });
                    assert_eq!(r.style.link, link, "{md}");
                }
            }
        }
    }

    /// Random editing never panics; what it leaves is stable when stored
    /// and read, and an edit is reported exactly when something changed.
    #[test]
    fn random_editing_is_stable() {
        let mut rng = Rng(3);
        for _ in 0..400 {
            let md: String = (0..12).map(|_| rng.pick(PIECES)).collect();
            let mut c = Content::with_text(&md);
            for _ in 0..12 {
                let at = Pos::new(rng.below(4), rng.below(8));
                let select = rng.below(2) == 0;
                let some = rng.pick(PIECES).to_string();
                let action = match rng.below(13) {
                    0 | 1 => Action::MoveTo { at, select },
                    2 => Action::SelectWord(at),
                    3 => Action::Insert(some),
                    4 => Action::Paste(some),
                    5 => Action::Enter,
                    6 => Action::Backspace,
                    7 => Action::Delete,
                    8 | 9 => Action::Format(rng.pick(&[
                        Command::Bold,
                        Command::Underline,
                        Command::Bullets,
                        Command::Numbers,
                        Command::Indent,
                        Command::Outdent,
                        Command::Link,
                    ])),
                    10 => Action::LinkSubmit,
                    11 => Action::Move {
                        motion: rng.pick(&[Motion::Left, Motion::Right, Motion::WordLeft]),
                        select,
                    },
                    _ => Action::LinkInput(some),
                };
                let (before, version) = (c.text(), c.version());
                let changed = c.perform(action);
                assert!(changed || c.text() == before);
                assert_eq!(changed, c.version() != version);
                let _ = c.selected_text();
                round_trip(&c.text());
            }
        }
    }

    #[test]
    fn link_prompt_and_markdown_edge_cases() {
        // Opening the link prompt is not a content edit.
        assert!(!Action::Format(Command::Link).is_edit());
        assert!(Action::Format(Command::Bold).is_edit());

        // Editing the document clears an open link prompt instead of panicking
        // on stale positions when submitted later.
        let mut c = Content::with_text("first line\nsecond line");
        c.perform(Action::MoveTo {
            at: Pos::new(0, 6),
            select: false,
        });
        c.perform(Action::MoveTo {
            at: Pos::new(1, 3),
            select: true,
        });
        c.perform(Action::Format(Command::Link));
        assert!(c.link_prompt().is_some());
        c.perform(Action::SelectAll);
        c.perform(Action::Backspace);
        assert!(c.link_prompt().is_none());
        c.perform(Action::LinkSubmit);

        // Case-insensitive mailto href and bare mailto round-trip.
        assert_eq!(href("MAILTO:user@example.com"), "MAILTO:user@example.com");
        round_trip("email mailto:user@example.com now");

        // URLs with parentheses or spaces round-trip cleanly.
        let mut c = Content::with_text("Rust");
        c.perform(Action::SelectAll);
        c.perform(Action::Format(Command::Link));
        c.perform(Action::LinkInput(
            "https://en.wikipedia.org/wiki/Rust_(programming_language)".into(),
        ));
        c.perform(Action::LinkSubmit);
        let md = c.text();
        assert_eq!(
            md,
            "[Rust](https://en.wikipedia.org/wiki/Rust_(programming_language))"
        );
        assert_eq!(Content::with_text(&md).text(), md);
        // As earlier versions wrote it.
        round_trip("[a](<https://x.y/a b_(c>) z");
        // Existing balanced-paren markdown links also parse.
        let wiki = "[Rust](https://en.wikipedia.org/wiki/Rust_(programming_language))";
        let parsed = Content::with_text(wiki);
        assert_eq!(
            parsed.blocks()[0].runs()[0].1.link.as_deref(),
            Some("https://en.wikipedia.org/wiki/Rust_(programming_language)")
        );

        // Plain paragraphs starting with `• ` or leading space + `- ` escape cleanly.
        round_trip("\\• not a bullet");
        let mut c = Content::default();
        c.perform(Action::Insert(" - foo".into()));
        let md = c.text();
        assert!(md.contains("\\- foo"), "{md:?}");
        assert_eq!(Content::with_text(&md).blocks()[0].list, List::None);
    }

    fn type_chars(c: &mut Content, s: &str) {
        for ch in s.chars() {
            c.perform(Action::Insert(ch.to_string()));
        }
    }

    #[test]
    fn undo_redo_typing_and_coalescing() {
        assert!(Action::Undo.is_edit());
        assert!(Action::Redo.is_edit());

        let mut c = Content::default();
        assert!(!c.can_undo());
        assert!(!c.can_redo());

        // Consecutive single non-whitespace characters coalesce into one word step,
        // while whitespace breaks groups.
        type_chars(&mut c, "hello world");
        assert_eq!(c.text(), "hello world");
        assert!(c.can_undo());
        assert!(!c.can_redo());

        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello ");
        assert_eq!(c.cursor(), Pos::new(0, 6));
        assert!(c.can_redo());

        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello");
        assert_eq!(c.cursor(), Pos::new(0, 5));

        c.perform(Action::Undo);
        assert_eq!(c.text(), "");
        assert_eq!(c.cursor(), Pos::new(0, 0));
        assert!(!c.can_undo());

        // Redo replays the exact steps forward.
        c.perform(Action::Redo);
        assert_eq!(c.text(), "hello");
        assert_eq!(c.cursor(), Pos::new(0, 5));
        c.perform(Action::Redo);
        assert_eq!(c.text(), "hello ");
        c.perform(Action::Redo);
        assert_eq!(c.text(), "hello world");
        assert_eq!(c.cursor(), Pos::new(0, 11));
        assert!(!c.can_redo());

        // Enter and Paste each break coalescing into their own undo steps.
        c.perform(Action::Enter);
        type_chars(&mut c, "line");
        c.perform(Action::Paste("**two**".into()));
        assert_eq!(c.text(), "hello world\nline**two**");

        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world\nline");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world\n");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world");
    }

    #[test]
    fn undo_redo_deletions_coalesce_and_break_properly() {
        let mut c = Content::with_text("hello world");
        c.perform(Action::Move {
            motion: Motion::DocEnd,
            select: false,
        });

        // Consecutive non-whitespace backspaces coalesce into one step.
        for _ in 0..5 {
            c.perform(Action::Backspace);
        }
        assert_eq!(c.text(), "hello ");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world");
        assert_eq!(c.cursor(), Pos::new(0, 11));

        // Switching from typing to backspace creates separate undo steps.
        type_chars(&mut c, "!");
        c.perform(Action::Backspace);
        assert_eq!(c.text(), "hello world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world!");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world");

        // Consecutive forward-deletes coalesce; whitespace breaks the group.
        c.perform(Action::Move {
            motion: Motion::DocStart,
            select: false,
        });
        for _ in 0..5 {
            c.perform(Action::Delete);
        }
        assert_eq!(c.text(), " world");
        c.perform(Action::Delete); // deletes space -> separate step
        assert_eq!(c.text(), "world");

        c.perform(Action::Undo);
        assert_eq!(c.text(), " world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world");

        // Deleting a selection (e.g. Cut) is its own discrete undo step and restores selection.
        c.perform(Action::SelectWord(Pos::new(0, 1)));
        assert_eq!(c.selection(), Some((Pos::new(0, 0), Pos::new(0, 5))));
        c.perform(Action::Delete);
        assert_eq!(c.text(), " world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world");
        assert_eq!(c.selection(), Some((Pos::new(0, 0), Pos::new(0, 5))));
    }

    #[test]
    fn undo_redo_formatting_lists_indent_and_links() {
        let mut c = Content::with_text("hello world");
        c.perform(Action::SelectWord(Pos::new(0, 1)));
        c.perform(Action::Format(Command::Bold));
        assert_eq!(c.text(), "**hello** world");

        c.perform(Action::Format(Command::Italic));
        assert_eq!(c.text(), "***hello*** world");

        c.perform(Action::Format(Command::Bullets));
        assert_eq!(c.text(), "• ***hello*** world");

        c.perform(Action::Format(Command::Indent));
        assert_eq!(c.text(), "  • ***hello*** world");

        // Add a link to "world".
        c.perform(Action::MoveTo {
            at: Pos::new(0, 8),
            select: false,
        });
        c.perform(Action::Format(Command::Link));
        c.perform(Action::LinkInput("https://example.com".into()));
        c.perform(Action::LinkSubmit);
        assert_eq!(c.text(), "  • ***hello*** [world](https://example.com)");

        // Undo link, indent, bullets, italic, bold in reverse order.
        c.perform(Action::Undo);
        assert_eq!(c.text(), "  • ***hello*** world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "• ***hello*** world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "***hello*** world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "**hello** world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "hello world");

        // Redo all the way back to the linked, indented bullet.
        for _ in 0..5 {
            c.perform(Action::Redo);
        }
        assert_eq!(c.text(), "  • ***hello*** [world](https://example.com)");

        // Removing the link can also be undone.
        c.perform(Action::MoveTo {
            at: Pos::new(0, 8),
            select: false,
        });
        c.perform(Action::Format(Command::Link));
        c.perform(Action::LinkRemove);
        assert_eq!(c.text(), "  • ***hello*** world");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "  • ***hello*** [world](https://example.com)");

        // Toggling bold with no selection breaks the insert group without pushing a no-op snapshot.
        let mut c = Content::default();
        type_chars(&mut c, "ab");
        c.perform(Action::Format(Command::Bold));
        type_chars(&mut c, "cd");
        assert_eq!(c.text(), "ab**cd**");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "ab");
        c.perform(Action::Undo);
        assert_eq!(c.text(), "");
    }

    #[test]
    fn new_edit_clears_redo_stack() {
        let mut c = Content::default();
        type_chars(&mut c, "first");
        c.perform(Action::Enter);
        type_chars(&mut c, "second");
        assert_eq!(c.text(), "first\nsecond");

        c.perform(Action::Undo);
        assert_eq!(c.text(), "first\n");
        assert!(c.can_redo());

        // Making a new edit discards redo history.
        type_chars(&mut c, "other");
        assert_eq!(c.text(), "first\nother");
        assert!(!c.can_redo());

        c.perform(Action::Redo);
        assert_eq!(c.text(), "first\nother");
    }

    #[test]
    fn undo_redo_on_empty_stacks_is_noop_and_partial_eq_ignores_history() {
        let mut c = Content::with_text("initial");
        assert!(!c.can_undo());
        assert!(!c.can_redo());

        c.perform(Action::Undo);
        c.perform(Action::Redo);
        assert_eq!(c.text(), "initial");
        assert_eq!(c.cursor(), Pos::default());
        assert!(!c.can_undo());
        assert!(!c.can_redo());

        // PartialEq compares blocks only, not undo/redo stacks.
        let fresh = Content::with_text("initial");
        type_chars(&mut c, "x");
        c.perform(Action::Undo);
        assert_eq!(c, fresh);
        assert!(c.can_redo());
        assert!(!fresh.can_redo());
    }

    #[test]
    fn undo_stack_depth_is_capped() {
        let mut c = Content::default();
        for i in 0..(MAX_UNDO + 25) {
            c.perform(Action::Insert(format!("{i}")));
            c.perform(Action::Enter);
        }
        assert_eq!(c.undo.len(), MAX_UNDO);

        let mut steps = 0;
        while c.can_undo() {
            c.perform(Action::Undo);
            steps += 1;
        }
        assert_eq!(steps, MAX_UNDO);
        assert_eq!(c.redo.len(), MAX_UNDO);
    }
}
