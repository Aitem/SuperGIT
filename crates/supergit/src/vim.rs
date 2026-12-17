//! Vim keys for a text box, without GPUI: the box's text and selection go
//! in with each key, the change to make comes out (`Outcome`). The chat's
//! composer drives it (`chat/vim_keys.rs`, Settings ▸ Agents ▸ Vim mode).
//!
//! Modes Insert, Normal, Visual and Visual Line; in Normal mode counts,
//! motions (`h j k l w b e W B E 0 ^ $ gg G f F t T ; ,`), operators
//! (`d c y > <`, doubled for lines) with motions and text objects (`iw aw
//! iW aW i" a" i' a' i( a( i[ a[ i{ a{ i< a<`), `x X D C Y s S p P r ~ J`,
//! inserts (`i a I A o O`), `u` / Ctrl-R, `.` and `v` / `V`. Lines are the
//! text's own (split at `\n`), not the wrapped rows on screen. One unnamed
//! register, shared by every text box; the system clipboard stays
//! `cmd-c` / `cmd-v`'s. Commands work in any keyboard layout
//! (`Key::Layout`).

mod text;

use std::ops::Range;

use text::{Find, Object, ObjectKind, Text};

/// The most a count repeats anything.
const MAX_COUNT: usize = 10_000;
/// What `>>` adds to a line.
const INDENT: &str = "  ";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Keys type text; Escape goes to Normal.
    #[default]
    Insert,
    Normal,
    Visual,
    VisualLine,
}

impl Mode {
    /// As vim's status line says it; all six characters wide.
    pub fn label(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Normal => "NORMAL",
            Self::Visual => "VISUAL",
            Self::VisualLine => "V-LINE",
        }
    }

    fn visual(self) -> bool {
        matches!(self, Self::Visual | Self::VisualLine)
    }
}

/// A key as vim reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    /// A character of another keyboard layout, and the character its key
    /// has on the US layout: commands read the key (`в` is `d`), as vim's
    /// `langmap` would; what `f`, `t` and `r` look for is as typed.
    Layout {
        typed: char,
        key: char,
    },
    /// Escape or Ctrl-[.
    Escape,
    Enter,
    Backspace,
    Left,
    Right,
    Up,
    Down,
    /// Ctrl-R.
    Redo,
    /// Any other key that would type or edit: Normal mode swallows it.
    Other,
}

/// The text box as it is when a key arrives (byte offsets).
pub struct Buffer<'a> {
    pub text: &'a str,
    pub selection: Range<usize>,
    /// The caret is at the selection's start.
    pub reversed: bool,
}

/// What yanks and deletes keep for `p`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Register {
    pub text: String,
    /// Whole lines (ending in `\n`): pasted as lines of their own.
    pub linewise: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    Undo(usize),
    Redo(usize),
}

/// What to do for a key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The key is vim's: the text box must not see it.
    pub consumed: bool,
    /// Replace this byte range of the old text.
    pub edit: Option<(Range<usize>, String)>,
    /// The selection afterwards, in the new text, and whether the caret is
    /// at its start.
    pub selection: Option<(Range<usize>, bool)>,
    /// The text box's own undo or redo.
    pub history: Option<History>,
}

impl Outcome {
    fn consumed() -> Self {
        Self {
            consumed: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
}

impl Op {
    fn parse(c: char) -> Option<Self> {
        Some(match c {
            'd' => Self::Delete,
            'c' => Self::Change,
            'y' => Self::Yank,
            '>' => Self::Indent,
            '<' => Self::Outdent,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordStart { big: bool },
    WordEnd { big: bool },
    WordBack { big: bool },
    LineStart,
    FirstNonBlank,
    LineEnd,
    FirstLine,
    LastLine,
    Find(Find),
    RepeatFind { reverse: bool },
}

/// How an operator takes what a motion covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    Exclusive,
    /// The character the motion lands on too.
    Inclusive,
    Lines,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Motion(Motion),
    /// `dd`, `cc`, `yy`, `>>`, `<<`, `S`, `Y`.
    Lines,
    Object(Object),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InsertAt {
    Cursor,
    After,
    LineStart,
    LineEnd,
    LineBelow,
    LineAbove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Toggle,
    Lower,
    Upper,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Move(Motion, Option<usize>),
    Operate(Op, Target, Option<usize>),
    Insert(InsertAt),
    Paste {
        before: bool,
        count: Option<usize>,
    },
    Replace(char, Option<usize>),
    ToggleCase(Option<usize>),
    Join(Option<usize>),
    Undo(Option<usize>),
    Repeat(Option<usize>),
    Visual {
        lines: bool,
    },
    /// In Visual mode; `lines`: on whole lines even in Visual (`D`, `Y`…).
    VisualOp(Op, bool),
    VisualPaste,
    VisualCase(Case),
    VisualJoin,
    VisualObject(Object),
    SwapEnds,
}

impl Command {
    /// The same change with the count `.` got, if it got one.
    fn with_count(self, count: Option<usize>) -> Self {
        if count.is_none() {
            return self;
        }
        match self {
            Self::Operate(op, target, _) => Self::Operate(op, target, count),
            Self::Paste { before, .. } => Self::Paste { before, count },
            Self::Replace(ch, _) => Self::Replace(ch, count),
            Self::ToggleCase(_) => Self::ToggleCase(count),
            Self::Join(_) => Self::Join(count),
            other => other,
        }
    }
}

enum Parse {
    Pending,
    Invalid,
    Done(Command),
}

/// Digits that make a count (a leading `0` is a motion).
fn take_count(keys: &[char], at: &mut usize) -> Option<usize> {
    let mut count: Option<usize> = None;
    while let Some(digit) = keys.get(*at).and_then(|c| c.to_digit(10)) {
        if digit == 0 && count.is_none() {
            break;
        }
        count = Some((count.unwrap_or(0) * 10 + digit as usize).min(MAX_COUNT));
        *at += 1;
    }
    count
}

fn times(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a * b).min(MAX_COUNT)),
        (a, b) => a.or(b),
    }
}

enum MotionParse {
    Done(Motion),
    Pending,
    Invalid,
    NotMotion,
}

fn parse_motion(c: char, rest: &[char]) -> MotionParse {
    let find = |backward, till| match rest.first() {
        None => MotionParse::Pending,
        Some(&ch) => MotionParse::Done(Motion::Find(Find { backward, till, ch })),
    };
    MotionParse::Done(match c {
        'h' => Motion::Left,
        'l' | ' ' => Motion::Right,
        'j' => Motion::Down,
        'k' => Motion::Up,
        'w' | 'W' => Motion::WordStart { big: c == 'W' },
        'e' | 'E' => Motion::WordEnd { big: c == 'E' },
        'b' | 'B' => Motion::WordBack { big: c == 'B' },
        '0' => Motion::LineStart,
        '^' => Motion::FirstNonBlank,
        '$' => Motion::LineEnd,
        'G' => Motion::LastLine,
        'g' => {
            return match rest.first() {
                None => MotionParse::Pending,
                Some('g') => MotionParse::Done(Motion::FirstLine),
                Some(_) => MotionParse::Invalid,
            };
        }
        'f' => return find(false, false),
        'F' => return find(true, false),
        't' => return find(false, true),
        'T' => return find(true, true),
        ';' => Motion::RepeatFind { reverse: false },
        ',' => Motion::RepeatFind { reverse: true },
        _ => return MotionParse::NotMotion,
    })
}

fn parse_object(around: bool, rest: &[char]) -> Parse {
    match rest.first() {
        None => Parse::Pending,
        Some(&c) => match ObjectKind::parse(c) {
            Some(kind) => Parse::Done(Command::VisualObject(Object { around, kind })),
            None => Parse::Invalid,
        },
    }
}

/// The keys typed so far as a command, if they make one yet.
fn parse(keys: &[char], visual: bool) -> Parse {
    let mut at = 0;
    let count = take_count(keys, &mut at);
    let Some(&c) = keys.get(at) else {
        return Parse::Pending;
    };
    let rest = &keys[at + 1..];
    if visual {
        let command = match c {
            'd' | 'x' => Command::VisualOp(Op::Delete, false),
            'X' | 'D' => Command::VisualOp(Op::Delete, true),
            'c' | 's' => Command::VisualOp(Op::Change, false),
            'C' | 'S' | 'R' => Command::VisualOp(Op::Change, true),
            'y' => Command::VisualOp(Op::Yank, false),
            'Y' => Command::VisualOp(Op::Yank, true),
            '>' => Command::VisualOp(Op::Indent, true),
            '<' => Command::VisualOp(Op::Outdent, true),
            'p' | 'P' => Command::VisualPaste,
            '~' => Command::VisualCase(Case::Toggle),
            'u' => Command::VisualCase(Case::Lower),
            'U' => Command::VisualCase(Case::Upper),
            'J' => Command::VisualJoin,
            'o' | 'O' => Command::SwapEnds,
            'v' => Command::Visual { lines: false },
            'V' => Command::Visual { lines: true },
            'i' | 'a' => return parse_object(c == 'a', rest),
            _ => {
                return match parse_motion(c, rest) {
                    MotionParse::Done(motion) => Parse::Done(Command::Move(motion, count)),
                    MotionParse::Pending => Parse::Pending,
                    MotionParse::Invalid | MotionParse::NotMotion => Parse::Invalid,
                };
            }
        };
        return Parse::Done(command);
    }
    if let Some(op) = Op::parse(c) {
        let mut at = 0;
        let count2 = take_count(rest, &mut at);
        let count = times(count, count2);
        let Some(&next) = rest.get(at) else {
            return Parse::Pending;
        };
        let rest = &rest[at + 1..];
        if next == c {
            return Parse::Done(Command::Operate(op, Target::Lines, count));
        }
        if next == 'i' || next == 'a' {
            return match parse_object(next == 'a', rest) {
                Parse::Done(Command::VisualObject(object)) => {
                    Parse::Done(Command::Operate(op, Target::Object(object), count))
                }
                Parse::Done(_) | Parse::Invalid => Parse::Invalid,
                Parse::Pending => Parse::Pending,
            };
        }
        return match parse_motion(next, rest) {
            MotionParse::Done(motion) => {
                Parse::Done(Command::Operate(op, Target::Motion(motion), count))
            }
            MotionParse::Pending => Parse::Pending,
            MotionParse::Invalid | MotionParse::NotMotion => Parse::Invalid,
        };
    }
    let operate = |op, motion| Command::Operate(op, Target::Motion(motion), count);
    let command = match c {
        'x' => operate(Op::Delete, Motion::Right),
        'X' => operate(Op::Delete, Motion::Left),
        'D' => operate(Op::Delete, Motion::LineEnd),
        'C' => operate(Op::Change, Motion::LineEnd),
        's' => operate(Op::Change, Motion::Right),
        'S' => Command::Operate(Op::Change, Target::Lines, count),
        'Y' => Command::Operate(Op::Yank, Target::Lines, count),
        'p' | 'P' => Command::Paste {
            before: c == 'P',
            count,
        },
        'i' => Command::Insert(InsertAt::Cursor),
        'a' => Command::Insert(InsertAt::After),
        'I' => Command::Insert(InsertAt::LineStart),
        'A' => Command::Insert(InsertAt::LineEnd),
        'o' => Command::Insert(InsertAt::LineBelow),
        'O' => Command::Insert(InsertAt::LineAbove),
        'r' => match rest.first() {
            None => return Parse::Pending,
            Some(&ch) => Command::Replace(ch, count),
        },
        '~' => Command::ToggleCase(count),
        'J' => Command::Join(count),
        'u' => Command::Undo(count),
        '.' => Command::Repeat(count),
        'v' | 'V' => Command::Visual { lines: c == 'V' },
        _ => {
            return match parse_motion(c, rest) {
                MotionParse::Done(motion) => Parse::Done(Command::Move(motion, count)),
                MotionParse::Pending => Parse::Pending,
                MotionParse::Invalid | MotionParse::NotMotion => Parse::Invalid,
            };
        }
    };
    Parse::Done(command)
}

/// What an operator works on.
enum Span {
    Chars(Range<usize>),
    /// First and last line, both included.
    Lines(usize, usize),
}

/// A command's result: the new text (if it changed), where the cursor goes
/// in it, and the mode after.
struct Step {
    chars: Option<Vec<char>>,
    cursor: usize,
    mode: Mode,
}

/// A change `.` repeats: the command and what was typed after it.
#[derive(Clone, Debug)]
struct Change {
    command: Command,
    typed: Option<String>,
}

/// A change command that went to Insert mode: what is typed until Escape
/// belongs to it.
struct Typing {
    command: Command,
    /// Where typing started (bytes) and the text's length then.
    start: usize,
    len: usize,
}

/// One text box's vim state.
#[derive(Default)]
pub struct Vim {
    mode: Mode,
    /// Keys of a command not complete yet (`d2`, `f`).
    keys: Vec<char>,
    /// The cursor in Normal mode, the moving end in Visual (char index).
    cursor: usize,
    /// Visual mode's fixed end.
    anchor: usize,
    /// The column `j` and `k` keep, and where they left the cursor.
    column: Option<(usize, usize)>,
    last_find: Option<Find>,
    last_change: Option<Change>,
    typing: Option<Typing>,
    /// The selection set last (bytes, reversed): another one was made
    /// with the mouse.
    shown: Option<(Range<usize>, bool)>,
    /// Inside `.`: the replayed change is not recorded again.
    replaying: bool,
}

impl Vim {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Back to Insert mode, as for a new message.
    pub fn reset(&mut self) {
        self.mode = Mode::Insert;
        self.keys.clear();
        self.typing = None;
        self.shown = None;
    }

    pub fn key(&mut self, key: Key, buffer: &Buffer, register: &mut Register) -> Outcome {
        if self.mode == Mode::Insert {
            return self.insert_key(key, buffer);
        }
        let text = Text::new(buffer.text);
        self.sync(&text, buffer);
        let c = match key {
            Key::Char(c) => c,
            Key::Layout { typed, key } => {
                if matches!(self.keys.last(), Some('f' | 'F' | 't' | 'T' | 'r')) {
                    typed
                } else {
                    key
                }
            }
            Key::Backspace | Key::Left => 'h',
            Key::Right => 'l',
            Key::Up => 'k',
            Key::Down => 'j',
            Key::Escape => {
                let pending = !self.keys.is_empty();
                self.keys.clear();
                if self.mode.visual() {
                    let step = Step {
                        chars: None,
                        cursor: self.cursor,
                        mode: Mode::Normal,
                    };
                    return self.finish(buffer.text, step);
                }
                return if pending {
                    Outcome::consumed()
                } else {
                    Outcome::default()
                };
            }
            // Enter sends the message, as in Insert mode.
            Key::Enter => {
                self.keys.clear();
                return Outcome::default();
            }
            Key::Redo => {
                self.keys.clear();
                return Outcome {
                    consumed: true,
                    history: Some(History::Redo(1)),
                    ..Outcome::default()
                };
            }
            Key::Other => {
                self.keys.clear();
                return Outcome::consumed();
            }
        };
        self.keys.push(c);
        match parse(&self.keys, self.mode.visual()) {
            Parse::Pending => Outcome::consumed(),
            Parse::Invalid => {
                self.keys.clear();
                Outcome::consumed()
            }
            Parse::Done(command) => {
                self.keys.clear();
                if let Command::Undo(count) = command {
                    return Outcome {
                        consumed: true,
                        history: Some(History::Undo(count.unwrap_or(1))),
                        ..Outcome::default()
                    };
                }
                // A command that cannot be done leaves the text and puts
                // the caret where Normal mode has it; an operator that
                // cannot be done still ends Visual mode.
                let step = match self.run(command, &text, buffer.text, register) {
                    Some(step) => step,
                    None if visual_operator(command) && self.mode.visual() => Step {
                        chars: None,
                        cursor: self.visual_start(&text, false, false),
                        mode: Mode::Normal,
                    },
                    None => Step {
                        chars: None,
                        cursor: self.cursor,
                        mode: self.mode,
                    },
                };
                self.finish(buffer.text, step)
            }
        }
    }

    /// Insert mode leaves every key to the text box but Escape.
    fn insert_key(&mut self, key: Key, buffer: &Buffer) -> Outcome {
        if key != Key::Escape {
            return Outcome::default();
        }
        let caret = if buffer.reversed {
            buffer.selection.start
        } else {
            buffer.selection.end
        };
        if let Some(typing) = self.typing.take() {
            let typed = (caret >= typing.start
                && buffer.text.len() == typing.len + (caret - typing.start))
                .then(|| buffer.text.get(typing.start..caret))
                .flatten()
                .map(str::to_string);
            self.last_change = Some(Change {
                command: typing.command,
                typed: Some(typed.unwrap_or_default()),
            });
        }
        let text = Text::new(buffer.text);
        let at = Text::char_index(buffer.text, caret);
        let cursor = if at > text.line_start(at) { at - 1 } else { at };
        self.finish(
            buffer.text,
            Step {
                chars: None,
                cursor,
                mode: Mode::Normal,
            },
        )
    }

    /// Follow what happened since the last key: a click moved the caret,
    /// a mouse selection makes Visual mode.
    fn sync(&mut self, text: &Text, buffer: &Buffer) {
        let selection = (buffer.selection.clone(), buffer.reversed);
        if self.mode.visual() && self.shown.as_ref() == Some(&selection) {
            return;
        }
        let (start, end) = (
            Text::char_index(buffer.text, buffer.selection.start),
            Text::char_index(buffer.text, buffer.selection.end),
        );
        if start < end {
            self.mode = Mode::Visual;
            let last = end - 1;
            (self.anchor, self.cursor) = if buffer.reversed {
                (last, start)
            } else {
                (start, last)
            };
        } else {
            self.mode = Mode::Normal;
            self.cursor = text.clamp(start);
        }
    }

    /// The outcome of a step: the edit, the selection, the new mode.
    fn finish(&mut self, old: &str, step: Step) -> Outcome {
        let new: Option<String> = step.chars.map(|chars| chars.into_iter().collect());
        let edit = new.as_deref().and_then(|new| diff(old, new));
        let after = new.as_deref().unwrap_or(old);
        let text = Text::new(after);
        self.mode = step.mode;
        let len = text.len();
        let (range, reversed) = match step.mode {
            Mode::Visual => {
                self.cursor = step.cursor.min(len);
                let (a, h) = (self.anchor.min(len), self.cursor);
                (a.min(h)..(a.max(h) + 1).min(len), h < a)
            }
            Mode::VisualLine => {
                self.cursor = step.cursor.min(len);
                let (a, h) = (self.anchor.min(len), self.cursor);
                let start = text.line_start(a.min(h));
                let end = (text.line_end(a.max(h)) + 1).min(len);
                (start..end, h < a)
            }
            Mode::Normal => {
                self.cursor = text.clamp(step.cursor);
                (self.cursor..self.cursor, false)
            }
            Mode::Insert => {
                let at = step.cursor.min(len);
                (at..at, false)
            }
        };
        let selection = (text.byte(range.start)..text.byte(range.end), reversed);
        self.shown = Some(selection.clone());
        Outcome {
            consumed: true,
            edit,
            selection: Some(selection),
            history: None,
        }
    }

    fn run(
        &mut self,
        command: Command,
        text: &Text,
        old: &str,
        register: &mut Register,
    ) -> Option<Step> {
        if let Command::Repeat(count) = command {
            return self.repeat(count, text, register);
        }
        let step = self.execute(command, text, register)?;
        if !self.replaying && changes(command) {
            if step.mode == Mode::Insert {
                let new: String = step
                    .chars
                    .as_ref()
                    .map_or_else(|| old.to_string(), |chars| chars.iter().collect());
                let start = Text::new(&new).byte(step.cursor);
                self.typing = Some(Typing {
                    command,
                    start,
                    len: new.len(),
                });
            } else {
                self.last_change = Some(Change {
                    command,
                    typed: None,
                });
            }
        }
        Some(step)
    }

    /// `.`: the last change again, with what was typed in it.
    fn repeat(
        &mut self,
        count: Option<usize>,
        text: &Text,
        register: &mut Register,
    ) -> Option<Step> {
        let change = self.last_change.clone()?;
        self.replaying = true;
        let step = self.execute(change.command.with_count(count), text, register);
        self.replaying = false;
        let mut step = step?;
        if step.mode == Mode::Insert {
            let mut chars = step.chars.take().unwrap_or_else(|| text.chars.clone());
            let typed: Vec<char> = change.typed.unwrap_or_default().chars().collect();
            let at = step.cursor.min(chars.len());
            chars.splice(at..at, typed.iter().copied());
            let end = at + typed.len();
            let after = Text { chars };
            step = Step {
                cursor: if end > after.line_start(end) {
                    end - 1
                } else {
                    end
                },
                chars: Some(after.chars),
                mode: Mode::Normal,
            };
        }
        Some(step)
    }

    fn execute(&mut self, command: Command, text: &Text, register: &mut Register) -> Option<Step> {
        let cursor = self.cursor.min(text.len());
        let keep = |mode| Step {
            chars: None,
            cursor,
            mode,
        };
        // Visual mode's span: characters (both ends in) or whole lines.
        let selected = |vim: &Self, lines: bool| {
            let (a, h) = (vim.anchor.min(text.len()), cursor);
            let (s, e) = (a.min(h), a.max(h));
            if lines || vim.mode == Mode::VisualLine {
                Span::Lines(text.line_of(s), text.line_of(e))
            } else {
                Span::Chars(s..(e + 1).min(text.len()))
            }
        };
        match command {
            Command::Move(motion, count) => {
                let (to, _) = self.motion(text, cursor, motion, count, None)?;
                Some(Step {
                    chars: None,
                    cursor: to,
                    mode: if self.mode.visual() {
                        self.mode
                    } else {
                        Mode::Normal
                    },
                })
            }
            Command::Operate(op, target, count) => {
                // Where a yank of lines leaves the cursor: the first
                // position it covered (`yk` goes up, `yj` stays).
                let mut first = cursor;
                let span = match target {
                    Target::Lines => {
                        let first = text.line_of(cursor);
                        let n = count.unwrap_or(1).max(1);
                        // `2dd` needs a line below; `5dd` takes what there is.
                        if n > 1 && first == text.last_line() {
                            return None;
                        }
                        Span::Lines(first, (first + n - 1).min(text.last_line()))
                    }
                    Target::Object(object) => {
                        let range = text.object(cursor, object, count.unwrap_or(1).max(1))?;
                        // An inner block ends where its closing line
                        // starts: exclusive, as vim has it.
                        match object.kind {
                            ObjectKind::Brackets(..) => exclusive(text, range.start, range.end),
                            ObjectKind::Word { .. } | ObjectKind::Quote(_) => Span::Chars(range),
                        }
                    }
                    Target::Motion(motion) => {
                        let (to, reach) = self.motion(text, cursor, motion, count, Some(op))?;
                        let (s, e) = (cursor.min(to), cursor.max(to));
                        first = s;
                        match reach {
                            Reach::Lines => Span::Lines(text.line_of(s), text.line_of(e)),
                            Reach::Exclusive => exclusive(text, s, e),
                            Reach::Inclusive => {
                                let end = if text.chars.get(e).is_some_and(|c| *c != '\n') {
                                    e + 1
                                } else {
                                    e
                                };
                                Span::Chars(s..end)
                            }
                        }
                    }
                };
                let span = match span {
                    Span::Chars(range) if op == Op::Delete => whole_lines(text, range),
                    span => span,
                };
                operate(op, text, span, first, register)
            }
            Command::Insert(at) => {
                let mut chars = None;
                let cursor = match at {
                    InsertAt::Cursor => cursor,
                    InsertAt::After => {
                        if text.chars.get(cursor).is_some_and(|c| *c != '\n') {
                            cursor + 1
                        } else {
                            cursor
                        }
                    }
                    // Past the indent; on a line of blanks, at its end.
                    InsertAt::LineStart => {
                        let end = text.line_end(cursor);
                        (text.line_start(cursor)..end)
                            .find(|&i| !text.is_white(i))
                            .unwrap_or(end)
                    }
                    InsertAt::LineEnd => text.line_end(cursor),
                    InsertAt::LineBelow => {
                        let end = text.line_end(cursor);
                        chars = Some(spliced(&text.chars, end..end, &['\n']));
                        end + 1
                    }
                    InsertAt::LineAbove => {
                        let start = text.line_start(cursor);
                        chars = Some(spliced(&text.chars, start..start, &['\n']));
                        start
                    }
                };
                Some(Step {
                    chars,
                    cursor,
                    mode: Mode::Insert,
                })
            }
            Command::Paste { before, count } => paste(text, cursor, before, count, register),
            Command::Replace(ch, count) => {
                let n = count.unwrap_or(1).max(1);
                if ch == '\n' || cursor + n > text.line_end(cursor) {
                    return None;
                }
                let with = vec![ch; n];
                Some(Step {
                    chars: Some(spliced(&text.chars, cursor..cursor + n, &with)),
                    cursor: cursor + n - 1,
                    mode: Mode::Normal,
                })
            }
            Command::ToggleCase(count) => {
                let end = (cursor + count.unwrap_or(1).max(1)).min(text.line_end(cursor));
                if end <= cursor {
                    return None;
                }
                let (chars, last) = cased(&text.chars, cursor..end, Case::Toggle);
                // On to the next character, as far as the line goes.
                Some(Step {
                    chars: Some(chars),
                    cursor: last + 1,
                    mode: Mode::Normal,
                })
            }
            Command::Join(count) => join(text, cursor, count.unwrap_or(2).max(2)),
            Command::Visual { lines } => {
                let wanted = if lines {
                    Mode::VisualLine
                } else {
                    Mode::Visual
                };
                if self.mode == wanted {
                    return Some(keep(Mode::Normal));
                }
                if !self.mode.visual() {
                    self.anchor = cursor;
                }
                Some(keep(wanted))
            }
            Command::VisualOp(op, lines) => {
                let span = selected(self, lines);
                let start = self.visual_start(text, lines, true);
                let mut step = operate(op, text, span, start, register)?;
                if op == Op::Yank {
                    step.cursor = start;
                }
                Some(step)
            }
            // With nothing to put, the selection only goes.
            Command::VisualPaste if register.text.is_empty() => {
                self.execute(Command::VisualOp(Op::Delete, false), text, register)
            }
            Command::VisualPaste => {
                let (range, lines) = match selected(self, false) {
                    Span::Chars(range) => (range, false),
                    Span::Lines(first, last) => {
                        let start = text.start_of_line(first);
                        (start..text.line_end(text.start_of_line(last)), true)
                    }
                };
                // Lines replace lines; amid characters they go in as lines
                // of their own.
                let pasted: Vec<char> = match (lines, register.linewise) {
                    (true, true) => register
                        .text
                        .strip_suffix('\n')
                        .unwrap_or(&register.text)
                        .chars()
                        .collect(),
                    (false, true) => std::iter::once('\n').chain(register.text.chars()).collect(),
                    (_, false) => register.text.chars().collect(),
                };
                let removed = Register {
                    text: text.string(range.clone()) + if lines { "\n" } else { "" },
                    linewise: lines,
                };
                let chars = spliced(&text.chars, range.clone(), &pasted);
                let put_lines = register.linewise;
                *register = removed;
                let cursor = if lines || pasted.contains(&'\n') && !put_lines {
                    range.start
                } else if put_lines {
                    range.start + 1
                } else {
                    (range.start + pasted.len())
                        .saturating_sub(1)
                        .max(range.start)
                };
                Some(Step {
                    chars: Some(chars),
                    cursor,
                    mode: Mode::Normal,
                })
            }
            Command::VisualCase(case) => {
                let range = match selected(self, false) {
                    Span::Chars(range) => range,
                    Span::Lines(first, last) => {
                        text.start_of_line(first)..text.line_end(text.start_of_line(last))
                    }
                };
                let (chars, _) = cased(&text.chars, range, case);
                Some(Step {
                    chars: Some(chars),
                    cursor: self.visual_start(text, false, true),
                    mode: Mode::Normal,
                })
            }
            Command::VisualJoin => {
                let Span::Lines(first, last) = selected(self, true) else {
                    return None;
                };
                join(text, text.start_of_line(first), (last - first + 1).max(2))
            }
            Command::VisualObject(object) => {
                let range = text.object(cursor, object, 1)?;
                if range.is_empty() {
                    return None;
                }
                if self.anchor == cursor || self.mode == Mode::VisualLine {
                    self.anchor = range.start;
                } else {
                    self.anchor = self.anchor.min(range.start);
                }
                Some(Step {
                    chars: None,
                    cursor: range.end - 1,
                    mode: Mode::Visual,
                })
            }
            Command::SwapEnds => {
                let anchor = self.anchor;
                self.anchor = cursor;
                Some(Step {
                    chars: None,
                    cursor: anchor,
                    mode: self.mode,
                })
            }
            Command::Undo(_) | Command::Repeat(_) => None,
        }
    }

    /// Where a Visual operator leaves the cursor: the selection's start.
    /// Over lines that is the first line's start, but `y`, `~`, `u`, `U`
    /// (`keep`) leave a cursor moved up to the first line where it is (as
    /// vim does).
    fn visual_start(&self, text: &Text, lines: bool, keep: bool) -> usize {
        let (a, h) = (self.anchor.min(text.len()), self.cursor.min(text.len()));
        if !(lines || self.mode == Mode::VisualLine) {
            return a.min(h);
        }
        let (anchor_line, head_line) = (text.line_of(a), text.line_of(h));
        if keep && head_line < anchor_line {
            h
        } else {
            text.start_of_line(anchor_line.min(head_line))
        }
    }

    /// Where `motion` takes the cursor, and how an operator takes it.
    fn motion(
        &mut self,
        text: &Text,
        from: usize,
        motion: Motion,
        count: Option<usize>,
        op: Option<Op>,
    ) -> Option<(usize, Reach)> {
        let n = count.unwrap_or(1).max(1);
        // `j`/`k` keep the column they started from while nothing else
        // moved the cursor; `$` keeps to the lines' ends.
        let column = match self.column {
            Some((column, at)) if at == from => column,
            _ => text.column(from),
        };
        self.column = None;
        // Visual mode reaches a line's end (its line break) too.
        let visual = self.mode == Mode::Visual;
        Some(match motion {
            Motion::Left => {
                let start = text.line_start(from);
                // At a line's start `h` fails, but an operator still runs
                // on nothing there (`ch` types, `>h` shifts), as in vim.
                if from == start && op.is_none() {
                    return None;
                }
                (from.saturating_sub(n).max(start), Reach::Exclusive)
            }
            Motion::Right => {
                let limit = if op.is_some() || visual {
                    text.line_end(from)
                } else {
                    text.last_char(from)
                };
                ((from + n).min(limit), Reach::Exclusive)
            }
            Motion::Up | Motion::Down => {
                let line = text.line_of(from);
                let target = if motion == Motion::Down {
                    (line + n).min(text.last_line())
                } else {
                    line.saturating_sub(n)
                };
                if target == line {
                    return None;
                }
                let start = text.start_of_line(target);
                let last = if visual {
                    text.line_end(start)
                } else {
                    text.last_char(start)
                };
                let to = start.saturating_add(column).min(last);
                self.column = Some((column, to));
                (to, Reach::Lines)
            }
            // Running out of text stops `w` and `e` where they got (vim
            // beeps); operators take what they covered.
            Motion::WordStart { big } => {
                let on_word = text
                    .chars
                    .get(from)
                    .is_some_and(|c| *c != '\n' && !text.is_white(from));
                if op == Some(Op::Change) && on_word {
                    // `cw` changes to the word's end, not over the blanks.
                    return Some((text.end_word(from, big, n, true, false).0, Reach::Inclusive));
                }
                (
                    text.fwd_word(from, big, n, op.is_some()).0,
                    Reach::Exclusive,
                )
            }
            Motion::WordEnd { big } => (
                text.end_word(from, big, n, false, false).0,
                Reach::Inclusive,
            ),
            Motion::WordBack { big } => (text.bck_word(from, big, n)?, Reach::Exclusive),
            Motion::LineStart => (text.line_start(from), Reach::Exclusive),
            Motion::FirstNonBlank => (text.first_non_blank(from), Reach::Exclusive),
            Motion::LineEnd => {
                let line = (text.line_of(from) + n - 1).min(text.last_line());
                let start = text.start_of_line(line);
                let to = if visual {
                    text.line_end(start)
                } else {
                    text.last_char(start)
                };
                self.column = Some((usize::MAX, to));
                (to, Reach::Inclusive)
            }
            Motion::FirstLine | Motion::LastLine => {
                let line = match count {
                    Some(count) => (count - 1).min(text.last_line()),
                    None if motion == Motion::FirstLine => 0,
                    None => text.last_line(),
                };
                (text.first_non_blank(text.start_of_line(line)), Reach::Lines)
            }
            Motion::Find(find) => {
                self.last_find = Some(find);
                (text.find(from, find, n, false)?, find_reach(find))
            }
            Motion::RepeatFind { reverse } => {
                let last = self.last_find?;
                let find = if reverse { last.reversed() } else { last };
                (text.find(from, find, n, true)?, find_reach(find))
            }
        })
    }
}

/// What an operator takes from `start` to an exclusive `end`. As vim's
/// `:help exclusive`: an end at the start of a later line goes back to the
/// end of the line before, and when only blanks precede `start` on its
/// line, the operator takes whole lines.
fn exclusive(text: &Text, start: usize, end: usize) -> Span {
    if end > start && end == text.line_start(end) && text.line_of(end) > text.line_of(start) {
        if text.in_indent(start) {
            return Span::Lines(text.line_of(start), text.line_of(end) - 1);
        }
        return Span::Chars(start..end - 1);
    }
    Span::Chars(start..end)
}

/// vim's `op_delete()`: deleting across lines from a line's indent up to
/// the end of a line (blanks may follow) takes the lines whole.
fn whole_lines(text: &Text, range: Range<usize>) -> Span {
    let (first, last) = (text.line_of(range.start), text.line_of(range.end));
    let rest_blank = (range.end..text.line_end(range.end)).all(|i| text.is_white(i));
    if last > first && rest_blank && text.in_indent(range.start) {
        Span::Lines(first, last)
    } else {
        Span::Chars(range)
    }
}

fn find_reach(find: Find) -> Reach {
    if find.backward {
        Reach::Exclusive
    } else {
        Reach::Inclusive
    }
}

fn visual_operator(command: Command) -> bool {
    matches!(
        command,
        Command::VisualOp(..) | Command::VisualPaste | Command::VisualCase(_) | Command::VisualJoin
    )
}

/// Commands `.` repeats.
fn changes(command: Command) -> bool {
    matches!(
        command,
        Command::Operate(Op::Delete | Op::Change | Op::Indent | Op::Outdent, _, _)
            | Command::Insert(_)
            | Command::Paste { .. }
            | Command::Replace(..)
            | Command::ToggleCase(_)
            | Command::Join(_)
    )
}

fn spliced(chars: &[char], range: Range<usize>, with: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len() - range.len() + with.len());
    out.extend_from_slice(&chars[..range.start]);
    out.extend_from_slice(with);
    out.extend_from_slice(&chars[range.end..]);
    out
}

/// The text with `range` in another case, and the last changed index.
fn cased(chars: &[char], range: Range<usize>, case: Case) -> (Vec<char>, usize) {
    let mut middle = Vec::new();
    for &c in &chars[range.clone()] {
        let upper = match case {
            Case::Upper => true,
            Case::Lower => false,
            Case::Toggle => c.is_lowercase(),
        };
        if upper {
            middle.extend(c.to_uppercase());
        } else {
            middle.extend(c.to_lowercase());
        }
    }
    let last = (range.start + middle.len())
        .saturating_sub(1)
        .max(range.start);
    (spliced(chars, range, &middle), last)
}

/// `d`, `c`, `y`, `>` or `<` on a span; a yank of lines leaves the
/// cursor at `cursor`.
fn operate(
    op: Op,
    text: &Text,
    span: Span,
    cursor: usize,
    register: &mut Register,
) -> Option<Step> {
    let len = text.len();
    match span {
        Span::Chars(range) => {
            // Nothing to take: only a change (it types there) and a shift
            // (of the cursor's line) still run.
            if range.is_empty() && matches!(op, Op::Delete | Op::Yank) {
                return None;
            }
            match op {
                Op::Indent | Op::Outdent => {
                    let last = range.end.saturating_sub(1).max(range.start);
                    shift(
                        text,
                        text.line_of(range.start),
                        text.line_of(last),
                        op == Op::Indent,
                    )
                }
                Op::Yank => {
                    *register = Register {
                        text: text.string(range.clone()),
                        linewise: false,
                    };
                    Some(Step {
                        chars: None,
                        cursor: range.start,
                        mode: Mode::Normal,
                    })
                }
                Op::Delete | Op::Change => {
                    if !range.is_empty() {
                        *register = Register {
                            text: text.string(range.clone()),
                            linewise: false,
                        };
                    }
                    Some(Step {
                        chars: Some(spliced(&text.chars, range.clone(), &[])),
                        cursor: range.start,
                        mode: if op == Op::Change {
                            Mode::Insert
                        } else {
                            Mode::Normal
                        },
                    })
                }
            }
        }
        Span::Lines(first, last) => {
            let start = text.start_of_line(first);
            let end = text.line_end(text.start_of_line(last));
            let lines = Register {
                text: text.string(start..end) + "\n",
                linewise: true,
            };
            match op {
                Op::Indent | Op::Outdent => shift(text, first, last, op == Op::Indent),
                Op::Yank => {
                    *register = lines;
                    Some(Step {
                        chars: None,
                        cursor,
                        mode: Mode::Normal,
                    })
                }
                Op::Change => {
                    *register = lines;
                    Some(Step {
                        chars: Some(spliced(&text.chars, start..end, &[])),
                        cursor: start,
                        mode: Mode::Insert,
                    })
                }
                Op::Delete => {
                    *register = lines;
                    // The line's own `\n`, else (the last line) the one
                    // before it.
                    let range = if end < len {
                        start..end + 1
                    } else if start > 0 {
                        start - 1..end
                    } else {
                        start..end
                    };
                    let after = Text {
                        chars: spliced(&text.chars, range, &[]),
                    };
                    let line = first.min(after.last_line());
                    let cursor = after.first_non_blank(after.start_of_line(line));
                    Some(Step {
                        chars: Some(after.chars),
                        cursor,
                        mode: Mode::Normal,
                    })
                }
            }
        }
    }
}

/// `>` and `<` on lines `first..=last`.
fn shift(text: &Text, first: usize, last: usize, indent: bool) -> Option<Step> {
    let mut chars = text.chars.clone();
    // From the last line up: the lines above keep their starts.
    for line in (first..=last).rev() {
        let start = text.start_of_line(line);
        let empty = chars.get(start).is_none_or(|c| *c == '\n');
        if indent {
            if !empty {
                chars.splice(start..start, INDENT.chars());
            }
        } else {
            let mut end = start;
            if chars.get(start) == Some(&'\t') {
                end += 1;
            } else {
                while end < start + INDENT.len() && chars.get(end) == Some(&' ') {
                    end += 1;
                }
            }
            chars.drain(start..end);
        }
    }
    let after = Text { chars };
    let cursor = after.first_non_blank(after.start_of_line(first));
    Some(Step {
        chars: Some(after.chars),
        cursor,
        mode: Mode::Normal,
    })
}

fn paste(
    text: &Text,
    cursor: usize,
    before: bool,
    count: Option<usize>,
    register: &Register,
) -> Option<Step> {
    if register.text.is_empty() {
        return None;
    }
    let n = count.unwrap_or(1).max(1);
    let pasted: Vec<char> = register.text.repeat(n).chars().collect();
    if !register.linewise {
        let at = if before || text.chars.get(cursor).is_none_or(|c| *c == '\n') {
            cursor
        } else {
            cursor + 1
        };
        // On the last character put; on the first when it spans lines.
        let cursor = if pasted.contains(&'\n') {
            at
        } else {
            at + pasted.len() - 1
        };
        return Some(Step {
            chars: Some(spliced(&text.chars, at..at, &pasted)),
            cursor,
            mode: Mode::Normal,
        });
    }
    let (at, with, first) = if before {
        let at = text.line_start(cursor);
        (at, pasted, at)
    } else {
        let end = text.line_end(cursor);
        if end < text.len() {
            (end + 1, pasted, end + 1)
        } else {
            // After the last line: a `\n` first, none at the end.
            let mut with = vec!['\n'];
            with.extend_from_slice(&pasted[..pasted.len() - 1]);
            (end, with, end + 1)
        }
    };
    let after = Text {
        chars: spliced(&text.chars, at..at, &with),
    };
    let cursor = after.first_non_blank(first);
    Some(Step {
        chars: Some(after.chars),
        cursor,
        mode: Mode::Normal,
    })
}

/// `J`: `lines` lines into one, from the cursor's.
fn join(text: &Text, cursor: usize, lines: usize) -> Option<Step> {
    let mut after = Text {
        chars: text.chars.clone(),
    };
    let mut at = None;
    for _ in 1..lines {
        let end = after.line_end(at.unwrap_or(cursor));
        if end >= after.len() {
            break;
        }
        let mut next = end + 1;
        while after
            .chars
            .get(next)
            .is_some_and(|c| *c == ' ' || *c == '\t')
        {
            next += 1;
        }
        let next_empty = after.chars.get(next).is_none_or(|c| *c == '\n');
        let start = after.line_start(end);
        let ends_blank = end == start || after.chars[end - 1].is_whitespace();
        let space = !(next_empty || ends_blank || after.chars.get(next) == Some(&')'));
        let with: &[char] = if space { &[' '] } else { &[] };
        after.chars = spliced(&after.chars, end..next, with);
        at = Some(end);
    }
    let Some(at) = at else {
        // As vim's: `J` on the last line fails, `3J` goes to its start.
        return (lines > 2).then(|| Step {
            chars: None,
            cursor: text.line_start(cursor),
            mode: Mode::Normal,
        });
    };
    Some(Step {
        chars: Some(after.chars),
        cursor: at,
        mode: Mode::Normal,
    })
}

/// The one edit between two texts: the bytes that differ, with what
/// replaces them.
fn diff(old: &str, new: &str) -> Option<(Range<usize>, String)> {
    if old == new {
        return None;
    }
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, a), b)| a != b)
        .map_or(old.len().min(new.len()), |((at, _), _)| at);
    // Never past the prefix in either text, and on character boundaries.
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    Some((prefix..old_end, new[prefix..new_end].to_string()))
}

#[cfg(test)]
mod tests;
