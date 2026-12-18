//! Each case: the text with `|` at the caret (Normal mode), the keys, and
//! the text afterwards; Visual selections show as `[…]`.

use super::*;

/// A text box as the chat's: it types what vim leaves to it.
struct TextBox {
    text: String,
    selection: Range<usize>,
    reversed: bool,
    vim: Vim,
    register: Register,
    history: Vec<History>,
}

impl TextBox {
    fn normal(marked: &str) -> Self {
        let at = marked.find('|').expect("a caret");
        let text = marked.replacen('|', "", 1);
        let vim = Vim {
            mode: Mode::Normal,
            ..Vim::default()
        };
        Self {
            text,
            selection: at..at,
            reversed: false,
            vim,
            register: Register::default(),
            history: Vec::new(),
        }
    }

    fn keys(mut self, keys: &str) -> Self {
        const NAMED: [(&str, Key); 9] = [
            ("<esc>", Key::Escape),
            ("<cr>", Key::Enter),
            ("<bs>", Key::Backspace),
            ("<c-r>", Key::Redo),
            ("<left>", Key::Left),
            ("<right>", Key::Right),
            ("<up>", Key::Up),
            ("<down>", Key::Down),
            ("<tab>", Key::Other),
        ];
        let mut rest = keys;
        while let Some(c) = rest.chars().next() {
            let (key, len) = NAMED
                .iter()
                .find(|(name, _)| rest.starts_with(name))
                .map_or((Key::Char(c), c.len_utf8()), |(name, key)| {
                    (*key, name.len())
                });
            self.press(key);
            rest = &rest[len..];
        }
        self
    }

    fn press(&mut self, key: Key) {
        let buffer = Buffer {
            text: &self.text,
            selection: self.selection.clone(),
            reversed: self.reversed,
        };
        let outcome = self.vim.key(key, &buffer, &mut self.register);
        if !outcome.consumed {
            // What the text box does with the key itself.
            match key {
                Key::Char(c) | Key::Layout { typed: c, .. } => {
                    self.text
                        .replace_range(self.selection.clone(), &c.to_string());
                    let at = self.selection.start + c.len_utf8();
                    self.selection = at..at;
                }
                Key::Backspace if self.selection.start > 0 => {
                    let start = self.text[..self.selection.start]
                        .char_indices()
                        .last()
                        .map_or(0, |(at, _)| at);
                    self.text.replace_range(start..self.selection.start, "");
                    self.selection = start..start;
                }
                _ => {}
            }
            return;
        }
        if let Some((range, text)) = outcome.edit {
            self.text.replace_range(range, &text);
        }
        if let Some((range, reversed)) = outcome.selection {
            self.selection = range;
            self.reversed = reversed;
        }
        self.history.extend(outcome.history);
    }

    /// The text with the caret, or the selection in brackets.
    fn shown(&self) -> String {
        let mut text = self.text.clone();
        if self.selection.is_empty() {
            text.insert(self.selection.start, '|');
        } else {
            text.insert(self.selection.end, ']');
            text.insert(self.selection.start, '[');
        }
        text
    }
}

#[track_caller]
fn check(before: &str, keys: &str, after: &str) {
    let text_box = TextBox::normal(before).keys(keys);
    assert_eq!(text_box.shown(), after, "{before:?} + {keys:?}");
}

#[test]
fn moves() {
    check("|foo bar.baz", "w", "foo |bar.baz");
    check("|foo bar.baz", "ww", "foo bar|.baz");
    check("|foo bar.baz", "W", "foo |bar.baz");
    check("|foo bar.baz", "3w", "foo bar.|baz");
    check("foo bar|.baz", "b", "foo |bar.baz");
    check("foo bar.ba|z", "B", "foo |bar.baz");
    check("|foo bar", "e", "fo|o bar");
    check("fo|o bar", "e", "foo ba|r");
    check("  fo|o", "0", "|  foo");
    check("  fo|o", "^", "  |foo");
    check("|foo bar", "$", "foo ba|r");
    check("|foo bar", "l", "f|oo bar");
    check("foo ba|r", "l", "foo ba|r");
    check("foo |bar", "<bs>", "foo| bar");
    check("|foo bar", " ", "f|oo bar");
}

#[test]
fn moves_over_lines() {
    check("|foo\n\nbar", "w", "foo\n|\nbar");
    check("|foo\n\nbar", "ww", "foo\n\n|bar");
    check("foo\n\n|bar", "b", "foo\n|\nbar");
    check("long l|ine\nab\nanother", "j", "long line\na|b\nanother");
    check("long l|ine\nab\nanother", "jj", "long line\nab\nanothe|r");
    check("long l|ine\nab\nanother", "2j", "long line\nab\nanothe|r");
    check("a\nb\n|c", "gg", "|a\nb\nc");
    check("|a\nb\nc", "G", "a\nb\n|c");
    check("|a\nb\nc", "2G", "a\n|b\nc");
    check("|a\n  b\nc", "2gg", "a\n  |b\nc");
    check("|abc\nabcdef", "$j", "abc\nabcde|f");
    check("|a", "j", "|a");
}

#[test]
fn finds() {
    check("|a,b,c,d", "f,", "a|,b,c,d");
    check("|a,b,c,d", "2f,", "a,b|,c,d");
    check("|a,b,c,d", "f,;", "a,b|,c,d");
    check("|a,b,c,d", "f,;,", "a|,b,c,d");
    check("|a,b,c,d", "t,", "|a,b,c,d");
    check("|a,b,c,d", "t,;", "a,|b,c,d");
    check("a,b,c,|d", "F,", "a,b,c|,d");
    check("a,b,c,|d", "2F,", "a,b|,c,d");
    check("a,b,c,|d", "T,", "a,b,c,|d");
    check("|a,b", "fz", "|a,b");
}

#[test]
fn words_of_any_script() {
    check("|привет, мир", "w", "привет|, мир");
    check("|привет, мир", "dw", "|, мир");
    check("привет, |мир", "x", "привет, |ир");
    check("привет |мир", "b", "|привет мир");
}

#[test]
fn deletes() {
    check("foo |bar baz", "dw", "foo |baz");
    check("foo |bar\nbaz", "dw", "foo| \nbaz");
    check("foo bar|\nbaz", "x", "foo b|a\nbaz");
    check("|foo\n\nbar", "dw", "|\n\nbar");
    check("foo |bar\nbaz qux", "2dw", "foo |qux");
    check("|foo", "dw", "|");
    check("foo |bar baz", "de", "foo | baz");
    check("foo bar |baz", "db", "foo |baz");
    check("foo |bar baz", "d$", "foo| ");
    check("foo |bar baz", "D", "foo| ");
    check("foo |bar baz", "d0", "|bar baz");
    check("foo |bar baz", "dt ", "foo | baz");
    check("foo |bar baz", "df ", "foo |baz");
    check("|abc", "3x", "|");
    check("|abc", "x", "|bc");
    check("ab|c", "X", "a|c");
    check("|\nx", "x", "|\nx");
}

#[test]
fn deletes_lines() {
    check("a\n|b\nc", "dd", "a\n|c");
    check("a\nb\n|c", "dd", "a\n|b");
    check("|a", "dd", "|");
    check("|a\nb\nc", "2dd", "|c");
    check("|a\n  b\nc", "dj", "|c");
    check("a\nb\n|c", "dk", "|a");
    check("a\n|b\nc", "dG", "|a");
    check("a\n|b\nc", "dgg", "|c");
    check("|a\nb", "d5j", "|");
    check("a\n|b", "dj", "a\n|b");
}

#[test]
fn changes() {
    check("foo |bar baz", "cwqux<esc>", "foo qu|x baz");
    check("foo |bar baz", "cwqux", "foo qux| baz");
    check("foo ba|r baz", "cwz<esc>", "foo ba|z baz");
    check("foo |  bar", "cwx<esc>", "foo |xbar");
    check("foo |bar baz", "c2wx<esc>", "foo |x");
    check("foo |bar baz", "Cx<esc>", "foo |x");
    check("a\n  |b\nc", "ccx<esc>", "a\n|x\nc");
    check("a\n  |b\nc", "Sx<esc>", "a\n|x\nc");
    check("|abc", "sx<esc>", "|xbc");
    check("|abc", "rx", "|xbc");
    check("|abc", "3rx", "xx|x");
    check("|abc", "4rx", "|abc");
    check("|abC", "~~~", "AB|c");
    check("|ab", "5~", "A|B");
}

#[test]
fn objects() {
    check("foo b|ar baz", "diw", "foo | baz");
    check("foo b|ar baz", "daw", "foo |baz");
    check("foo bar b|az", "daw", "foo ba|r");
    check("a.b c|.d e", "diW", "a.b | e");
    check("say \"he|llo\" now", "di\"", "say \"|\" now");
    check("say \"he|llo\" now", "da\"", "say |now");
    check("|say \"hello\" now", "ci\"x<esc>", "say \"|x\" now");
    check("f(a, (b|), c)", "di(", "f(a, (|), c)");
    check("f(a, (b), |c)", "di(", "f(|)");
    check("f(a, (b), |c)", "da(", "|f");
    check("f(a, (b)|, c)", "dib", "f(|)");
    check("x = {\n  a|,\n}", "di{", "x = {\n|}");
    check("x = {a|}", "di{", "x = {|}");
    check("[1, |2]", "ci]9<esc>", "[|9]");
    check("no brackets|", "di(", "no bracket|s");
}

#[test]
fn yanks_and_pastes() {
    check("|foo bar", "ywP", "foo| foo bar");
    check("|foo bar", "ywp", "ffoo| oo bar");
    check("|foo bar", "yw$p", "foo barfoo| ");
    check("foo |bar", "yb0P", "foo| foo bar");
    check("|a\nb", "yyp", "a\n|a\nb");
    check("a\n|b", "yyp", "a\nb\n|b");
    check("a\n|b", "yyP", "a\n|b\nb");
    check("|a\nb", "Yjp", "a\nb\n|a");
    check("|a\nb", "yy2p", "a\n|a\na\nb");
    check("|a\nb\nc", "ddp", "b\n|a\nc");
    check("|ab", "xp", "b|a");
    check("|a\nb", "yjGp", "a\nb\n|a\nb");
}

#[test]
fn joins_and_shifts() {
    check("|a\n  b\nc", "J", "a| b\nc");
    check("|a\n  b\nc", "3J", "a b| c");
    check("|a \nb", "J", "a |b");
    check("|a\n\nb", "J", "|a\nb");
    check("|a", "J", "|a");
    check("|a\nb", ">>", "  |a\nb");
    check("|a\nb", "2>>", "  |a\n  b");
    check("  |a\n   b", "2<<", "|a\n b");
    check("|a\n\nb", ">2j", "  |a\n\n  b");
}

#[test]
fn inserts() {
    check("foo |bar", "ix<esc>", "foo |xbar");
    check("foo |bar", "ax<esc>", "foo b|xar");
    check("  foo |bar", "Ix<esc>", "  |xfoo bar");
    check("foo |bar", "Ax<esc>", "foo bar|x");
    check("a|\nc", "ob<esc>", "a\n|b\nc");
    check("|b\nc", "Oa<esc>", "|a\nb\nc");
    check("|", "ahi<esc>", "h|i");
    check("a|b", "i<esc>", "|ab");
    check("|ab", "i<esc>", "|ab");
    check("ab|", "ix<bs>y<esc>", "a|yb");
}

#[test]
fn repeats() {
    check("|abcd", "x.", "|cd");
    check("|abcd", "x3.", "|");
    check("|a\nb\nc", "dd.", "|c");
    check("|foo bar baz", "cwx<esc>w.", "x |x baz");
    check("|a\nb", "A;<esc>j.", "a;\nb|;");
    check("|ab", "rx.", "|xb");
    check("|a b", "dw.", "|");
    check("|ab", ".", "|ab");
    check("|abc", "ylp.", "aa|abc");
}

#[test]
fn visual() {
    check("|foo bar", "v", "[f]oo bar");
    check("|foo bar", "ve", "[foo] bar");
    check("|foo bar", "ved", "| bar");
    check("|foo bar", "vey$p", "foo barfo|o");
    check("foo |bar", "vb", "[foo b]ar");
    check("foo |bar", "vbd", "|ar");
    check("foo |bar", "vlo", "foo [ba]r");
    check("foo |bar", "vloh", "foo[ ba]r");
    check("|foo bar", "vecx<esc>", "|x bar");
    check("|foo bar", "v<esc>", "|foo bar");
    check("|foo bar", "vv", "|foo bar");
    check("foo b|ar", "viw", "foo [bar]");
    check("foo b|ar baz", "vawd", "foo |baz");
    check("|aB", "v$~", "|Ab");
    check("|aB", "v$U", "|AB");
    check("|aB", "v$u", "|ab");
    check("|a\nb\nc", "vjd", "|\nc");
}

#[test]
fn visual_lines() {
    check("a\n|b\nc", "V", "a\n[b\n]c");
    check("a\n|b\nc", "Vd", "a\n|c");
    check("a\n|b\nc", "Vkd", "|c");
    check("|a\nb", "Vy", "|a\nb");
    check("|a\nb", "VyjP", "a\n|a\nb");
    check("|a\nb", "Vj>", "  |a\n  b");
    check("|a\nb\nc", "VjJ", "a| b\nc");
    check("|a\nb", "Vcx<esc>", "|x\nb");
    check("|a\nb", "Vv", "[a]\nb");
}

#[test]
fn edges_as_vim_has_them() {
    // Where Visual operators leave the cursor.
    check("ab\nxyz|w\nq", "Vky", "a|b\nxyzw\nq");
    check("ab\nxyz|w\nq", "VkU", "A|B\nXYZW\nq");
    check("a|b\nxyzw\nq", "VjU", "|AB\nXYZW\nq");
    check("a|b\nxyzw\nq", "Vjy", "|ab\nxyzw\nq");
    check("ab\nxyz|w\nq", "vky", "a|b\nxyzw\nq");
    check("ab\nxyz|w\nq", "Vkd", "|q");
    check("ab\nxyz|w\nq", "VkJ", "ab| xyzw\nq");
    // `J` that cannot join ends Visual mode at the selection's start.
    check("ab\nxyzw\nq|q", "VJ", "ab\nxyzw\n|qq");
    check("ab\nxyzw\nq|q", "vhJ", "ab\nxyzw\n|qq");
    check("abc|d", "vhhJ", "a|bcd");
    check("|a", "3J", "|a");
    check("a|b", "3J", "|ab");
    check("|\nx", "J", "|x");
    // An empty register: Visual `p` deletes.
    check("ab|cd", "vhp", "a|d");
    check("ab|cd\nx", "Vp", "|x");
    // Lines put amid characters become lines of their own.
    check("ab\nc|d", "yyk$vp", "a\n|cd\n\ncd");
    check("abc\nd|e", "yykVp", "|de\nde");
    // Counts past the last line.
    check("a\nb|c", "2yyP", "a\nb|c");
    check("|a\nbc\nd", "5dd", "|");
    check("a\n|b", "2>>", "a\n|b");
    // Yanking lines moves the cursor to the first one.
    check("x (\n,ba|.", "ygg", "|x (\n,ba.");
    check("d(|.", "yG", "|d(.");
    // `e` and `de` at the end of the text.
    check("a|b", "de", "|a");
    check(". cbxd\n|", "yEp", ". cbxd\n|");
    // `ciw` on an empty line types there.
    check("|\na", "ciwz<esc>", "|z\na");
    check("|\na", "diw", "|\na");
    // `aw` there: the line break and the next word.
    check("|\na", "cawz<esc>", "|z");
    check("a\n|\nb", "daw", "|a");
    check("|", "cawz<esc>", "|");
    check("c| ", "cawz<esc>", "c| ");
    check("\n\n. a,\"\n|\n", "daW", "\n\n|. a,\"");
    // `I` on a line of blanks types at its end.
    check("| ", "Iz<esc>", " |z");
    // In Visual mode `j` and `k` reach a line's end.
    check("(\n,(,xx|)c", "vkc<esc>", "|(c");
    check("a |\nb c", "daw", "a| c");
    // At a line's start `h` fails, but an operator still runs there.
    check("|ab", "chz<esc>", "|zab");
    check("|ab", ">h", "  |ab");
    check("|ab", "dh", "|ab");
    // Deleting across lines from the indent to a line's end takes lines.
    check("  |foo\nbar", "d2w", "|");
    check("|foo\n  bar", "d2w", "|");
    check("x |foo\nbar", "d2w", "x| ");
    check("  |foo\nbar baz", "d2w", "  |baz");
    check("  |foo\nbar  \nbaz", "d2e", "|baz");
    check("  |foo\nbar", "c2wz<esc>", "  |z");
    check("|foo\nbar\nbaz", "2D", "|baz");
    check("f|oo\nbar\nbaz", "2D", "|f\nbaz");
}

#[test]
fn objects_with_counts() {
    check("|foo bar baz", "2daw", "|baz");
    check("|foo bar baz", "3diw", "| baz");
    check("foo |bar baz", "2daw", "fo|o");
    check("foo| bar baz", "2daw", "fo|o");
    check("a |b.c d", "2daw", "a|c d");
    check("a.|b c", "2diW", "|c");
    check("((a|b))", "2di(", "(|)");
    check("((a|b))", "3di(", "((a|b))");
    check("(x(a|b))", "2da(", "|");
    check("(a)(|b)", "2di(", "(a)(|b)");
    // Outside any pair vim 9.1 takes the next one.
    check("|ab (c) (d)", "di(", "ab (|) (d)");
    check("|ab\nx\n(c)", "di(", "ab\nx\n(|)");
    check("|) (c)", "di(", ") (|)");
    check("|a b) (c)", "di(", "|a b) (c)");
    check("|a (b (c) d", "di(", "|a (b (c) d");
    // `{` looks from past the indent.
    check("  |  {\na\n}", "di{", "    {\n|}");
}

#[test]
fn puts_text_of_several_lines() {
    // The cursor goes to the start of what was put.
    check("|x\nyz", "vjyP", "|x\nyx\nyz");
    check("|x\nyz", "vjy$p", "x|x\ny\nyz");
    check("|x\nyz w", "vjyWvp", "x\n|x\nyz w");
    check("|x\nyz w", "vly$vp", "|x\n\nyz w");
}

#[test]
fn visual_paste_swaps_the_register() {
    let text_box = TextBox::normal("|foo bar").keys("yiwwviwp");
    assert_eq!(text_box.shown(), "foo fo|o");
    assert_eq!(text_box.register.text, "bar");
    check("|a\nb", "yyjVp", "a\n|a");
}

#[test]
fn counts_and_pending_keys() {
    check(
        "|a b c d e f g h i j k l",
        "10w",
        "a b c d e f g h i j |k l",
    );
    check("|a b c", "2d2w", "|");
    check("|abc", "d<esc>x", "|bc");
    check("|abc", "dz", "|abc");
    check("|abc", "dKx", "|bc");
    check("|a b", "g", "|a b");
    check("|a b", "gx", "|a b");
}

#[test]
fn commands_in_another_layout() {
    // The Russian layout: `в` is on `d`'s key, `ц` on `w`'s, `а` on `f`'s.
    let russian = |keys: &str| {
        keys.chars()
            .map(|typed| {
                let key = match typed {
                    'в' => 'd',
                    'ц' => 'w',
                    'а' => 'f',
                    'к' => 'r',
                    'ш' => 'i',
                    'ж' => ';',
                    other => other,
                };
                Key::Layout { typed, key }
            })
            .collect::<Vec<_>>()
    };
    let mut text_box = TextBox::normal("|мир и труд");
    for key in russian("вц") {
        text_box.press(key);
    }
    assert_eq!(text_box.shown(), "|и труд");
    // What `f` and `r` look for or put is the character typed.
    for key in russian("аткж") {
        text_box.press(key);
    }
    assert_eq!(text_box.shown(), "и |жруд");
    // Typed text stays as typed.
    for key in russian("шв") {
        text_box.press(key);
    }
    assert_eq!(text_box.shown(), "и в|жруд");
}

#[test]
fn keys_vim_leaves_alone() {
    // Insert mode: everything but Escape types.
    let mut text_box = TextBox::normal("|");
    text_box.vim.mode = Mode::Insert;
    let text_box = text_box.keys("dd");
    assert_eq!(text_box.shown(), "dd|");
    // Normal mode: Enter sends; Escape with nothing pending is the app's.
    let mut text_box = TextBox::normal("|ab");
    let buffer = Buffer {
        text: "ab",
        selection: 0..0,
        reversed: false,
    };
    for key in [Key::Enter, Key::Escape] {
        assert!(
            !text_box
                .vim
                .key(key, &buffer, &mut text_box.register)
                .consumed
        );
    }
    // Other keys never type in Normal mode.
    check("|ab", "<tab>Q!", "|ab");
}

#[test]
fn undo_and_redo_are_the_text_box_s() {
    let text_box = TextBox::normal("|ab").keys("x3u<c-r>");
    assert_eq!(text_box.history, [History::Undo(3), History::Redo(1)]);
    assert_eq!(text_box.vim.mode(), Mode::Normal);
}

#[test]
fn follows_the_mouse() {
    // A click moved the caret.
    let mut text_box = TextBox::normal("|foo bar");
    text_box.selection = 5..5;
    assert_eq!(text_box.keys("x").shown(), "foo b|r");
    // A selection made with the mouse is Visual mode's.
    let mut text_box = TextBox::normal("|foo bar");
    text_box.selection = 4..7;
    let text_box = text_box.keys("d");
    assert_eq!(text_box.shown(), "foo| ");
    assert_eq!(text_box.vim.mode(), Mode::Normal);
    // A click ends Visual mode.
    let mut text_box = TextBox::normal("|foo bar").keys("vl");
    text_box.selection = 6..6;
    assert_eq!(text_box.keys("x").shown(), "foo b|a");
}

#[test]
fn escape_from_insert_mode() {
    let mut text_box = TextBox::normal("|");
    text_box.vim.mode = Mode::Insert;
    let text_box = text_box.keys("ab<esc>");
    assert_eq!(text_box.shown(), "a|b");
    assert_eq!(text_box.vim.mode(), Mode::Normal);
    // Each mode's label is as wide as the others.
    for mode in [Mode::Insert, Mode::Normal, Mode::Visual, Mode::VisualLine] {
        assert_eq!(mode.label().len(), 6);
    }
}

#[test]
fn reset_goes_back_to_insert_mode() {
    let mut text_box = TextBox::normal("|ab").keys("d");
    text_box.vim.reset();
    assert_eq!(text_box.vim.mode(), Mode::Insert);
    assert_eq!(text_box.keys("x").shown(), "x|ab");
}

#[test]
fn one_edit_between_texts() {
    assert_eq!(diff("abc", "abc"), None);
    assert_eq!(diff("abc", "axc"), Some((1..2, "x".into())));
    assert_eq!(diff("aaa", "aa"), Some((2..3, String::new())));
    assert_eq!(diff("мир", "мор"), Some((2..4, "о".into())));
    assert_eq!(diff("", "x"), Some((0..0, "x".into())));
}
