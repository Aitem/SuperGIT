//! The text as vim moves over it: characters (indices are char indices,
//! not bytes), lines split at `\n`, words, finds and text objects.

use std::ops::Range;

/// What a motion or an object works on.
pub(super) struct Text {
    pub chars: Vec<char>,
}

/// vim's character classes: blanks, punctuation, word characters (letters
/// of any script, digits, `_`). For WORDs everything not blank is one class.
fn class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || !(c.is_alphanumeric() || c == '_') {
        1
    } else {
        2
    }
}

fn blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// `f`, `F`, `t`, `T` and the character they look for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Find {
    pub backward: bool,
    /// `t`/`T`: stop next to the character, not on it.
    pub till: bool,
    pub ch: char,
}

impl Find {
    /// `,` repeats the last find the other way.
    pub fn reversed(self) -> Self {
        Self {
            backward: !self.backward,
            ..self
        }
    }
}

/// `iw`, `a"`, `i(` and the like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Object {
    pub around: bool,
    pub kind: ObjectKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ObjectKind {
    Word { big: bool },
    Quote(char),
    Brackets(char, char),
}

impl ObjectKind {
    /// The kind a key after `i` / `a` names.
    pub fn parse(c: char) -> Option<Self> {
        Some(match c {
            'w' => Self::Word { big: false },
            'W' => Self::Word { big: true },
            '"' | '\'' | '`' => Self::Quote(c),
            '(' | ')' | 'b' => Self::Brackets('(', ')'),
            '[' | ']' => Self::Brackets('[', ']'),
            '{' | '}' | 'B' => Self::Brackets('{', '}'),
            '<' | '>' => Self::Brackets('<', '>'),
            _ => return None,
        })
    }
}

impl Text {
    pub fn new(text: &str) -> Self {
        Self {
            chars: text.chars().collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn string(&self, range: Range<usize>) -> String {
        self.chars[range].iter().collect()
    }

    /// The char index of a byte offset (clamped to the text).
    pub fn char_index(text: &str, byte: usize) -> usize {
        text.char_indices().take_while(|(at, _)| *at < byte).count()
    }

    /// The byte offset of a char index.
    pub fn byte(&self, index: usize) -> usize {
        self.chars[..index.min(self.len())]
            .iter()
            .map(|c| c.len_utf8())
            .sum()
    }

    pub fn line_start(&self, at: usize) -> usize {
        let at = at.min(self.len());
        self.chars[..at]
            .iter()
            .rposition(|c| *c == '\n')
            .map_or(0, |newline| newline + 1)
    }

    /// The `\n` that ends the line, or the text's end.
    pub fn line_end(&self, at: usize) -> usize {
        let at = at.min(self.len());
        self.chars[at..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(self.len(), |offset| at + offset)
    }

    /// Where the cursor sits on the line in Normal mode: its last
    /// character, or its start when it is empty.
    pub fn last_char(&self, at: usize) -> usize {
        let (start, end) = (self.line_start(at), self.line_end(at));
        if end > start { end - 1 } else { start }
    }

    /// A Normal mode cursor: on a character, never past a line's end.
    pub fn clamp(&self, at: usize) -> usize {
        at.min(self.last_char(at))
    }

    pub fn first_non_blank(&self, at: usize) -> usize {
        let (start, end) = (self.line_start(at), self.line_end(at));
        (start..end)
            .find(|&i| !blank(self.chars[i]))
            .unwrap_or(self.last_char(at))
    }

    pub fn column(&self, at: usize) -> usize {
        at - self.line_start(at)
    }

    pub fn line_of(&self, at: usize) -> usize {
        self.chars[..at.min(self.len())]
            .iter()
            .filter(|c| **c == '\n')
            .count()
    }

    pub fn last_line(&self) -> usize {
        self.line_of(self.len())
    }

    pub fn start_of_line(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        self.chars
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == '\n')
            .nth(line - 1)
            .map_or(self.len(), |(at, _)| at + 1)
    }

    fn class_at(&self, at: usize, big: bool) -> u8 {
        class(self.chars[at], big)
    }

    /// vim's `cls()`: the class at `at`, where a line's end is a blank.
    fn cls(&self, at: usize, big: bool) -> u8 {
        match self.chars.get(at) {
            None | Some('\n') => 0,
            Some(&c) => class(c, big),
        }
    }

    /// vim's `inc_cursor()`: the next position, and 1 when it starts the
    /// next line, 2 when it lands on a line's end; none past the text.
    fn inc(&self, at: usize) -> Option<(usize, u8)> {
        match self.chars.get(at)? {
            '\n' => Some((at + 1, 1)),
            _ => {
                let next = at + 1;
                let end = self.chars.get(next).is_none_or(|c| *c == '\n');
                Some((next, if end { 2 } else { 0 }))
            }
        }
    }

    /// The start of an empty line (where `w` and `b` stop).
    fn empty_line(&self, at: usize) -> bool {
        self.chars.get(at).is_none_or(|c| *c == '\n') && at == self.line_start(at)
    }

    /// `w`, as vim's `fwd_word()`: where `count` words on lands, and
    /// false when the text ran out on the way (vim beeps, but the cursor
    /// has moved). For an operator (`eol`) the last word ends at its
    /// line's end rather than at the next line's first word.
    pub fn fwd_word(&self, mut at: usize, big: bool, count: usize, eol: bool) -> (usize, bool) {
        for left in (0..count).rev() {
            let start = self.cls(at, big);
            let last_line = self.line_end(at) == self.len();
            let Some((next, moved)) = self.inc(at) else {
                return (at, false);
            };
            at = next;
            if moved >= 1 && last_line {
                return (at, false);
            }
            if moved >= 1 && eol && left == 0 {
                return (at, true);
            }
            if start != 0 {
                while self.cls(at, big) == start {
                    let Some((next, moved)) = self.inc(at) else {
                        return (at, true);
                    };
                    at = next;
                    if moved >= 1 && eol && left == 0 {
                        return (at, true);
                    }
                }
            }
            while self.cls(at, big) == 0 {
                if self.empty_line(at) {
                    break;
                }
                let Some((next, moved)) = self.inc(at) else {
                    return (at, false);
                };
                at = next;
                if moved >= 1 && last_line {
                    return (at, false);
                }
                if moved >= 1 && eol && left == 0 {
                    return (at, true);
                }
            }
        }
        (at, true)
    }

    /// `e`, as vim's `end_word()`; `stop`: a cursor at a word's end stays
    /// there for the first word (`cw`); `empty`: an empty line on the way
    /// ends it (objects). False when the text ran out.
    pub fn end_word(
        &self,
        mut at: usize,
        big: bool,
        count: usize,
        mut stop: bool,
        empty: bool,
    ) -> (usize, bool) {
        let skip = |at: &mut usize, class: u8| {
            while self.cls(*at, big) == class {
                match self.inc(*at) {
                    Some((next, _)) => *at = next,
                    None => return false,
                }
            }
            true
        };
        for _ in 0..count {
            let start = self.cls(at, big);
            let Some((next, _)) = self.inc(at) else {
                return (at, false);
            };
            at = next;
            if self.cls(at, big) == start && start != 0 {
                if !skip(&mut at, start) {
                    return (at, false);
                }
            } else if !stop || start == 0 {
                let mut on_empty_line = false;
                while self.cls(at, big) == 0 {
                    if empty && self.empty_line(at) {
                        on_empty_line = true;
                        break;
                    }
                    match self.inc(at) {
                        Some((next, _)) => at = next,
                        None => return (at, false),
                    }
                }
                if on_empty_line {
                    stop = false;
                    continue;
                }
                let class = self.cls(at, big);
                if !skip(&mut at, class) {
                    return (at, false);
                }
            }
            // One past the word's end.
            at = at.saturating_sub(1);
            stop = false;
        }
        (at, true)
    }

    /// `b`, as vim's `bck_word()`; none at the text's start.
    pub fn bck_word(&self, mut at: usize, big: bool, count: usize) -> Option<usize> {
        for _ in 0..count {
            if at == 0 {
                return None;
            }
            at -= 1;
            // Blanks before the word, stopping at an empty line.
            let mut empty = false;
            while self.cls(at, big) == 0 {
                if self.empty_line(at) {
                    empty = true;
                    break;
                }
                if at == 0 {
                    return Some(0);
                }
                at -= 1;
            }
            if !empty {
                let class = self.cls(at, big);
                while self.cls(at, big) == class {
                    if at == 0 {
                        return Some(0);
                    }
                    at -= 1;
                }
                at += 1;
            }
        }
        Some(at)
    }

    /// Whether `at` is a space or a tab.
    pub fn is_white(&self, at: usize) -> bool {
        self.chars.get(at).is_some_and(|c| blank(*c))
    }

    /// Only blanks before `at` on its line (vim's `inindent()`).
    pub fn in_indent(&self, at: usize) -> bool {
        (self.line_start(at)..at).all(|i| blank(self.chars[i]))
    }

    /// The `count`th `find` from `at`, within the line. A repeated `t`/`T`
    /// (`;`) skips the character right next to the cursor.
    pub fn find(&self, at: usize, find: Find, count: usize, repeat: bool) -> Option<usize> {
        let skip = usize::from(repeat && find.till);
        let nth = count.max(1) - 1;
        let at_char = |i: &usize| self.chars[*i] == find.ch;
        if find.backward {
            let start = self.line_start(at);
            let found = (start..at.saturating_sub(skip))
                .rev()
                .filter(at_char)
                .nth(nth)?;
            Some(if find.till { found + 1 } else { found })
        } else {
            let end = self.line_end(at);
            let found = ((at + 1 + skip).min(end)..end).filter(at_char).nth(nth)?;
            Some(if find.till { found - 1 } else { found })
        }
    }

    /// The range `count` objects cover around `at`.
    pub fn object(&self, at: usize, object: Object, count: usize) -> Option<Range<usize>> {
        match object.kind {
            ObjectKind::Word { big } => self.word_object(at, big, object.around, count),
            ObjectKind::Quote(quote) => self.quote_object(at, quote, object.around),
            ObjectKind::Brackets(open, close) => {
                self.bracket_object(at, open, close, object.around, count)
            }
        }
    }

    /// `iw`, `aw` (`iW`, `aW`) as vim's `current_word()`, within the line
    /// (vim's counts go on to the next lines).
    fn word_object(
        &self,
        at: usize,
        big: bool,
        around: bool,
        count: usize,
    ) -> Option<Range<usize>> {
        if at >= self.len() || self.chars[at] == '\n' {
            if !around {
                // An empty line: nothing, but `ciw` still types there.
                return Some(at..at);
            }
            // `aw` there: the line break and the next word.
            let (last, ok) = self.end_word(at, big, 1, true, true);
            if !ok || last <= at {
                return None;
            }
            let end = if self.chars.get(last).is_none_or(|c| *c == '\n') {
                last
            } else {
                last + 1
            };
            return Some(at..end);
        }
        let (start, end) = (self.line_start(at), self.line_end(at));
        // The run of one class (blanks count as one) around `at`.
        let run = |at: usize| {
            let class = self.class_at(at, big);
            let mut s = at;
            while s > start && self.class_at(s - 1, big) == class {
                s -= 1;
            }
            let mut e = at + 1;
            while e < end && self.class_at(e, big) == class {
                e += 1;
            }
            s..e
        };
        let white = |i: usize| blank(self.chars[i]);
        // `aw` from a word: the word and the blanks after it; from blanks:
        // the blanks and the word after them. `iw`: one run.
        let unit = |from: usize| {
            let mut e = run(from).end;
            if around && e < end && (white(from) || white(e)) {
                e = run(e).end;
            }
            e
        };
        let here = run(at);
        // `aw` from blanks that end the line: on to a later line's word.
        if around && white(at) && here.end >= end {
            let (last, ok) = self.end_word(at, big, 1, true, true);
            if !ok || last < here.end {
                return None;
            }
            let stop = if self.chars.get(last).is_none_or(|c| *c == '\n') {
                last
            } else {
                last + 1
            };
            return Some(here.start..stop);
        }
        let mut range = here.start..unit(at);
        for _ in 1..count {
            if range.end >= end {
                return None;
            }
            range.end = unit(range.end);
        }
        // A word without blanks after it takes those before it, never the
        // line's indent.
        if around && !white(at) && !white(range.end - 1) && range.start > start {
            let before = run(range.start - 1);
            if white(before.start) && before.start > start {
                range.start = before.start;
            }
        }
        Some(range)
    }

    fn quote_object(&self, at: usize, quote: char, around: bool) -> Option<Range<usize>> {
        let (start, end) = (self.line_start(at), self.line_end(at));
        let is_quote =
            |i: usize| self.chars[i] == quote && (i == start || self.chars[i - 1] != '\\');
        let next = |from: usize| (from..end).find(|&i| is_quote(i));
        let (open, close) = if at < end && is_quote(at) {
            // On a quote: pairs from the line's start, the one around it.
            let mut from = start;
            loop {
                let open = next(from).filter(|open| *open <= at)?;
                let close = next(open + 1)?;
                if at <= close {
                    break (open, close);
                }
                from = close + 1;
            }
        } else {
            // The quote before the cursor (else the one after) and the next.
            let open = (start..at.min(end))
                .rev()
                .find(|&i| is_quote(i))
                .or_else(|| next(at))?;
            (open, next(open + 1)?)
        };
        if !around {
            return Some(open + 1..close);
        }
        let mut e = close + 1;
        while e < end && blank(self.chars[e]) {
            e += 1;
        }
        let mut s = open;
        if e == close + 1 {
            while s > start && blank(self.chars[s - 1]) {
                s -= 1;
            }
        }
        Some(s..e)
    }

    fn bracket_object(
        &self,
        at: usize,
        open: char,
        close: char,
        around: bool,
        count: usize,
    ) -> Option<Range<usize>> {
        let len = self.len();
        if len == 0 {
            return None;
        }
        let mut at = at.min(len - 1);
        // `{` looks from past a line's indent (vim).
        if open == '{' && self.is_white(at) && self.in_indent(at) {
            let line_end = self.line_end(at);
            at = (at..line_end)
                .find(|&i| !self.is_white(i))
                .unwrap_or(line_end);
        }
        // The unmatched opening bracket before `from`.
        let before = |from: usize| {
            let mut depth = 0usize;
            (0..from).rev().find(|&i| {
                let c = self.chars[i];
                if c == close {
                    depth += 1;
                } else if c == open {
                    if depth == 0 {
                        return true;
                    }
                    depth -= 1;
                }
                false
            })
        };
        // The first opening bracket after `from` that no closing one
        // before it pairs with.
        let after = |from: usize| {
            let mut depth = 0usize;
            (from + 1..len).find(|&i| {
                let c = self.chars[i];
                if c == close {
                    depth += 1;
                } else if c == open {
                    if depth == 0 {
                        return true;
                    }
                    depth -= 1;
                }
                false
            })
        };
        // The pair around the cursor (a count takes those around it);
        // outside any, vim 9.1 takes the next one.
        let on_open = self.chars.get(at) == Some(&open);
        let opening = match before(if on_open { at + 1 } else { at }) {
            Some(found) => {
                let mut opening = found;
                for _ in 1..count {
                    opening = before(opening)?;
                }
                opening
            }
            None => {
                let mut opening = after(at)?;
                for _ in 1..count {
                    opening = after(opening)?;
                }
                opening
            }
        };
        let mut depth = 0usize;
        let closing = (opening + 1..len).find(|&i| {
            let c = self.chars[i];
            if c == open {
                depth += 1;
            } else if c == close {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            false
        })?;
        if around {
            return Some(opening..closing + 1);
        }
        // As vim's: past a line break right after the opening bracket, and
        // when the closing one starts its line, up to that line (an
        // operator then takes the lines between, `exclusive` in vim).
        let mut start = opening + 1;
        if self.chars.get(start) == Some(&'\n') {
            start += 1;
        }
        let close_line = self.line_start(closing);
        let end = if close_line > opening && self.in_indent(closing) {
            close_line
        } else {
            closing
        };
        Some(start.min(end)..end)
    }
}
