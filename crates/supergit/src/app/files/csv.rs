//! CSV and TSV files shown as a table in the Files plugin, as Markdown is
//! shown rendered (the file bar switches to the source). The text is parsed
//! where the file is read, off the main thread ([`Table::parse`]): quoted
//! values (`""` inside them, line breaks too), `,`, `;` or a tab between
//! values (a `.tsv` file's is the tab; a `.csv` file's is the one its first
//! line holds most of). gpui-component's `DataTable` draws it: rows and
//! columns virtual, the header fixed, columns resizable (a double click on
//! a column's edge fits it). The first row is the header; a `#` column
//! numbers the rest; columns whose values are all numbers align right.
//!
//! A click on a column's header sorts the rows by it ([`Table::sorted`],
//! off the main thread): ascending, then descending, then the file's
//! order again. Numbers sort by value, text ignoring case with digits by
//! value (`item2` before `item10`), empty values last; rows keep their
//! file's number in the `#` column.
//!
//! Cells are picked as in a spreadsheet ([`Selection`]), in the order
//! shown: a click picks one, a drag or a Shift-click a block of them, a
//! row's number the whole row, a drag over headers or a Shift-click on one
//! whole columns, the `#` header everything (`MOD-a` too); Escape lets
//! go. `MOD-c` copies them as tab-separated values, which spreadsheets
//! paste as cells (columns bring their header along), one cell as its
//! bare value. A right click offers the same.

use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::base::actions::Cancel;
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};

use super::*;

actions!(
    supergit,
    [
        /// Copy the cells picked in a CSV table.
        CopyTableSelection,
        /// Pick every cell of a CSV table.
        SelectAllCells
    ]
);

/// gpui-component's key context of a table: `MOD-c` copies there,
/// `MOD-a` picks everything.
pub(crate) const TABLE_KEY_CONTEXT: &str = "DataTable";

/// A column is at most this many characters wide at first (drag its edge
/// for more).
const MAX_COLUMN_CHARS: usize = 48;
/// About the width of a character of the table's text.
const CHAR_WIDTH: f32 = 7.5;
/// A cell's padding on both sides together, for the first widths.
const CELL_PADDING: f32 = 20.;
/// The space left and right of a cell's text. The cells draw it
/// themselves (their columns have none), so a cell's whole area takes
/// the pointer and shows it picked.
fn cell_inset() -> Pixels {
    px(6.)
}

/// The table's rows: gpui-component's small ones (30px), at the app's
/// zoom. A custom size sets no text size: the cells set it.
fn table_size() -> gpui_kit::component::Size {
    gpui_kit::component::Size::Size(px(30.))
}
/// Room a header keeps beside its name for the sort arrow and the gap
/// before it.
const SORT_ROOM: f32 = 16.;

/// A CSV file parsed: its header and rows, as many values in each as in
/// the widest row.
pub(super) struct Table {
    header: Vec<SharedString>,
    rows: Vec<Vec<SharedString>>,
    /// Per column: every value below the header is a number (and one is).
    numeric: Vec<bool>,
    /// Per column: the characters of its longest value, header included.
    chars: Vec<usize>,
}

impl Table {
    /// Parses `text`, read from the file at `path` (its extension says a
    /// tab-separated file).
    pub(super) fn parse(path: &str, text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut rows = parse_rows(text, delimiter(path, text));
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        for row in &mut rows {
            row.resize(columns, String::new());
        }
        let mut rows = rows
            .into_iter()
            .map(|row| row.into_iter().map(SharedString::from).collect());
        let header: Vec<SharedString> = rows.next().unwrap_or_default();
        let rows: Vec<Vec<SharedString>> = rows.collect();
        let numeric = (0..columns)
            .map(|col| {
                let mut values = rows
                    .iter()
                    .map(|row| row[col].trim())
                    .filter(|v| !v.is_empty());
                let first = values.next();
                first.is_some_and(is_number) && values.all(is_number)
            })
            .collect();
        let chars = (0..columns)
            .map(|col| {
                std::iter::once(&header[col])
                    .chain(rows.iter().map(|row| &row[col]))
                    .map(|value| value.chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        Self {
            header,
            rows,
            numeric,
            chars,
        }
    }

    fn value(&self, row: usize, col: usize) -> Option<&SharedString> {
        self.rows.get(row)?.get(col)
    }

    /// What `MOD-c` copies for `selection`, and what to say about it: one
    /// cell's value as it is, else rows of tab-separated values (quoted
    /// when they hold a tab, a line break or a quote), columns with their
    /// header first. The selection's rows are those shown, the file's
    /// rows in `order` (none: the file's order).
    fn copy(&self, selection: &Selection, order: &[usize]) -> Option<(String, String)> {
        let rows = selection.rows(self);
        let cols = selection.cols(self);
        if cols.is_empty() || (rows.is_empty() && selection.span != Span::Columns) {
            return None;
        }
        let file_row = |row: usize| order.get(row).copied().unwrap_or(row);
        if selection.span == Span::Cells && rows.len() == 1 && cols.len() == 1 {
            let value = self.value(file_row(rows.start), cols.start)?;
            return Some((value.to_string(), "Cell copied".into()));
        }
        let line = |values: &[SharedString]| {
            values[cols.clone()]
                .iter()
                .map(|value| tsv_value(value))
                .collect::<Vec<_>>()
                .join("\t")
        };
        let header = (selection.span == Span::Columns).then(|| line(&self.header));
        let lines: Vec<String> = header
            .into_iter()
            .chain(
                rows.clone()
                    .filter_map(|row| self.rows.get(file_row(row)))
                    .map(|row| line(row)),
            )
            .collect();
        let done = match selection.span {
            Span::Cells => format!("{} cells copied", rows.len() * cols.len()),
            Span::Rows if rows.len() == 1 => "Row copied".into(),
            Span::Rows => format!("{} rows copied", rows.len()),
            Span::Columns if cols.len() == self.header.len() => "Table copied".into(),
            Span::Columns if cols.len() == 1 => "Column copied".into(),
            Span::Columns => format!("{} columns copied", cols.len()),
        };
        Some((lines.join("\n"), done))
    }

    /// The file's rows in the order of column `col`'s values: numbers by
    /// value in a numeric column, else text ignoring case with digits by
    /// value ([`natural_cmp`]); empty values last either way, equal ones
    /// in the file's order.
    pub(super) fn sorted(&self, col: usize, direction: Direction) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        /// A row's value in the column, unless it is empty.
        fn value(row: &[SharedString], col: usize) -> Option<&str> {
            let value = row.get(col).map_or("", |value| value.trim());
            (!value.is_empty()).then_some(value)
        }
        if self.numeric.get(col).copied().unwrap_or(false) {
            let keys: Vec<Option<f64>> = self
                .rows
                .iter()
                .map(|row| value(row, col).and_then(|v| v.parse().ok()))
                .collect();
            order.sort_by(|&a, &b| by_key(keys[a], keys[b], direction, f64::total_cmp));
        } else {
            let keys: Vec<Option<String>> = self
                .rows
                .iter()
                .map(|row| value(row, col).map(str::to_lowercase))
                .collect();
            order.sort_by(|&a, &b| {
                by_key(keys[a].as_deref(), keys[b].as_deref(), direction, |a, b| {
                    natural_cmp(a, b)
                })
            });
        }
        order
    }
}

/// Which way a column sorts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Ascending,
    Descending,
}

/// `a` against `b` in `direction`, a missing key after any other.
fn by_key<T: Copy>(
    a: Option<T>,
    b: Option<T>,
    direction: Direction,
    cmp: impl Fn(&T, &T) -> Ordering,
) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => match direction {
            Direction::Ascending => cmp(&a, &b),
            Direction::Descending => cmp(&b, &a),
        },
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Text order with runs of digits compared by value: `item2` before
/// `item10`, `007` beside `7`.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            // Digits are ASCII: cutting after them stays on a boundary.
            let end = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let (da, db) = (end(a), end(b));
            let (na, nb) = (
                a[..da].trim_start_matches('0'),
                b[..db].trim_start_matches('0'),
            );
            let order = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if order != Ordering::Equal {
                return order;
            }
            (a, b) = (&a[da..], &b[db..]);
        } else {
            if x != y {
                return x.cmp(&y);
            }
            (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]);
        }
    }
}

/// A value among tab-separated ones: quoted when it holds a tab, a line
/// break or a quote (its quotes doubled), as spreadsheets read them.
fn tsv_value(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains(['\t', '\n', '\r', '"']) {
        format!("\"{}\"", value.replace('"', "\"\"")).into()
    } else {
        value.into()
    }
}

/// What a selection spans: a block of cells, whole rows or whole columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Span {
    Cells,
    Rows,
    Columns,
}

/// Where the pointer is in a table, in the file's rows and columns (the
/// table's column 0 numbers the rows): a cell, a row's number (no
/// column), a column's header (no row), or the `#` header (neither).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hit {
    row: Option<usize>,
    col: Option<usize>,
}

/// The cells picked in a table, as in a spreadsheet: from the cell, row
/// or column pressed first to the one the pointer reached, both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Selection {
    span: Span,
    /// Row and column where it began (the column of a row span and the row
    /// of a column span do not count).
    anchor: (usize, usize),
    /// Row and column it reaches.
    head: (usize, usize),
}

impl Selection {
    /// What a press at `hit` picks: `None` for the `#` header of a table
    /// without columns.
    fn at(hit: Hit, table: &Table) -> Option<Self> {
        let (span, anchor, head) = match (hit.row, hit.col) {
            (Some(row), Some(col)) => (Span::Cells, (row, col), (row, col)),
            (Some(row), None) => (Span::Rows, (row, 0), (row, 0)),
            (None, Some(col)) => (Span::Columns, (0, col), (0, col)),
            (None, None) => (
                Span::Columns,
                (0, 0),
                (0, table.header.len().checked_sub(1)?),
            ),
        };
        Some(Self { span, anchor, head })
    }

    /// Moves its far end to `hit`, as far as it spans; whether it changed.
    fn reach(&mut self, hit: Hit) -> bool {
        let before = self.head;
        if let Some(row) = hit.row.filter(|_| self.span != Span::Columns) {
            self.head.0 = row;
        }
        if let Some(col) = hit.col.filter(|_| self.span != Span::Rows) {
            self.head.1 = col;
        }
        self.head != before
    }

    /// Its rows in `table`.
    fn rows(&self, table: &Table) -> Range<usize> {
        let all = table.rows.len();
        match self.span {
            Span::Columns => 0..all,
            _ => between(self.anchor.0, self.head.0, all),
        }
    }

    /// Its columns in `table`.
    fn cols(&self, table: &Table) -> Range<usize> {
        let all = table.header.len();
        match self.span {
            Span::Rows => 0..all,
            _ => between(self.anchor.1, self.head.1, all),
        }
    }

    /// Whether it holds what `hit` points at: a cell, a whole row, a
    /// whole column (the `#` header: everything).
    fn covers(&self, hit: Hit, table: &Table) -> bool {
        let rows = self.rows(table);
        let cols = self.cols(table);
        let whole_rows = self.span != Span::Columns && cols.len() == table.header.len();
        let whole_cols = self.span == Span::Columns;
        match (hit.row, hit.col) {
            (Some(row), Some(col)) => rows.contains(&row) && cols.contains(&col),
            (Some(row), None) => whole_rows && rows.contains(&row),
            (None, Some(col)) => whole_cols && cols.contains(&col),
            (None, None) => whole_cols && cols.len() == table.header.len(),
        }
    }
}

/// From `a` to `b` in either order, both included, within `0..len`.
fn between(a: usize, b: usize, len: usize) -> Range<usize> {
    a.min(b).min(len)..(a.max(b) + 1).min(len)
}

/// A file shown as a table: `.csv`, `.tsv`.
pub(super) fn is_table(path: &str) -> bool {
    extension(path).is_some_and(|extension| {
        ["csv", "tsv"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

fn extension(path: &str) -> Option<&str> {
    path.rsplit_once('.').map(|(_, extension)| extension)
}

/// A `.tsv` file's tab; else whichever of `,` `;` tab the first line holds
/// most of outside quotes (`,` when none).
fn delimiter(path: &str, text: &str) -> char {
    if extension(path).is_some_and(|extension| extension.eq_ignore_ascii_case("tsv")) {
        return '\t';
    }
    let mut counts = [(',', 0), (';', 0), ('\t', 0)];
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '\n' | '\r' if !quoted => break,
            _ if !quoted => {
                if let Some(count) = counts.iter_mut().find(|(d, _)| *d == c) {
                    count.1 += 1;
                }
            }
            _ => {}
        }
    }
    // The first of the most frequent: `,` wins a tie.
    counts
        .iter()
        .fold(
            (',', 0),
            |best, &next| if next.1 > best.1 { next } else { best },
        )
        .0
}

/// RFC 4180, leniently: a quote opens a quoted value only at a value's
/// start, `""` inside one is a quote, text after its closing quote joins
/// it, and one left open runs to the end. Lines end in `\n`, `\r\n` or
/// `\r`; a last line break makes no empty row.
fn parse_rows(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut value = String::new();
    // The value has begun (a quote or a character): a quote then is text.
    let mut begun = false;
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    value.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                _ => value.push(c),
            }
            continue;
        }
        match c {
            '"' if !begun => {
                quoted = true;
                begun = true;
            }
            c if c == delimiter => {
                row.push(std::mem::take(&mut value));
                begun = false;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut value));
                rows.push(std::mem::take(&mut row));
                begun = false;
            }
            _ => {
                value.push(c);
                begun = true;
            }
        }
    }
    if begun || !row.is_empty() {
        row.push(value);
        rows.push(row);
    }
    rows
}

/// `42`, `-3.5`, `1e6`, `+7`: what `f64` parses, minus words it also takes
/// (`inf`, `NaN`).
fn is_number(value: &str) -> bool {
    value.bytes().any(|b| b.is_ascii_digit()) && value.parse::<f64>().is_ok()
}

/// The table's data for gpui-component's `DataTable` (column 0 numbers
/// the rows, column `n` is the file's `n - 1`; row `r` is the file's
/// `order[r]`), how it is sorted and what is picked in it. The cells and
/// headers pick and sort themselves ([`pickable`]): the table's own
/// selection, one cell, row or column at a time, and its sort buttons
/// stay off.
pub(super) struct CsvDelegate {
    table: Arc<Table>,
    selection: Option<Selection>,
    /// The left button went down in the table and has not come up: the
    /// selection follows the pointer.
    dragging: bool,
    /// The header the left button went down on, not dragged off it yet:
    /// released on it, the rows sort by its column.
    pressed_header: Option<usize>,
    /// The column the rows sort by, and which way.
    sort: Option<(usize, Direction)>,
    /// The file's rows in the order shown; empty: the file's order (also
    /// while a sort is being worked out).
    order: Arc<[usize]>,
    /// Counts the sorts asked for: only the last one's order is applied.
    sorting: u64,
    /// The table's focus: where the right-click menu's actions go.
    focus: Option<FocusHandle>,
}

impl CsvDelegate {
    pub(super) fn new(table: Arc<Table>) -> Self {
        Self {
            table,
            selection: None,
            dragging: false,
            pressed_header: None,
            sort: None,
            order: Arc::from([]),
            sorting: 0,
            focus: None,
        }
    }

    /// The file read again: its new values, the same cells picked and
    /// the same sort (worked out again by [`resort`]; until then the old
    /// order, if it still fits).
    fn set_table(&mut self, table: Arc<Table>) {
        if self.order.len() != table.rows.len() {
            self.order = Arc::from([]);
        }
        self.table = table;
    }

    /// The file's row shown as row `row`.
    fn file_row(&self, row: usize) -> usize {
        self.order.get(row).copied().unwrap_or(row)
    }

    /// What `MOD-c` copies now, and what to say about it.
    pub(super) fn copy(&self) -> Option<(String, String)> {
        self.table.copy(self.selection.as_ref()?, &self.order)
    }

    /// A click on column `col`'s header: ascending, descending, then the
    /// file's order. Picked cells and rows let go (they would be other
    /// values now); picked columns stay.
    fn cycle_sort(&mut self, col: usize) {
        self.sort = match self.sort {
            Some((sorted, Direction::Ascending)) if sorted == col => {
                Some((col, Direction::Descending))
            }
            Some((sorted, Direction::Descending)) if sorted == col => None,
            _ => Some((col, Direction::Ascending)),
        };
        if self
            .selection
            .is_some_and(|selection| selection.span != Span::Columns)
        {
            self.selection = None;
        }
    }

    /// Picks every cell, as the `#` header does.
    fn select_all(&mut self) {
        self.selection = Selection::at(
            Hit {
                row: None,
                col: None,
            },
            &self.table,
        );
        self.dragging = false;
        self.pressed_header = None;
    }

    /// Lets go of the picked cells; whether there were any.
    fn deselect(&mut self) -> bool {
        self.dragging = false;
        self.pressed_header = None;
        self.selection.take().is_some()
    }

    /// The left button down at `hit`. On a column's header it waits for
    /// the release (a click sorts, a drag picks columns); with Shift it
    /// picks the column, or stretches picked columns to it. Elsewhere it
    /// picks `hit`, or with Shift stretches the selection to it. Then a
    /// drag stretches it on (not from the `#` header, which picks
    /// everything).
    fn press(&mut self, hit: Hit, extend: bool) {
        self.pressed_header = None;
        let header = hit.row.is_none().then_some(hit.col).flatten();
        match (header, &mut self.selection) {
            (Some(col), _) if !extend => {
                self.pressed_header = Some(col);
                self.dragging = true;
                return;
            }
            (Some(_), Some(selection)) if selection.span == Span::Columns => {
                selection.reach(hit);
            }
            (None, Some(selection)) if extend => {
                selection.reach(hit);
            }
            _ => self.selection = Selection::at(hit, &self.table),
        }
        self.dragging = self.selection.is_some() && (hit.row.is_some() || hit.col.is_some());
    }

    /// The pointer over `hit` with the left button `pressed` or not: a
    /// drag stretches the selection to it (dragged off a header, it picks
    /// columns from that one). Whether the selection changed.
    fn hover(&mut self, hit: Hit, pressed: bool) -> bool {
        if !self.dragging {
            return false;
        }
        if !pressed {
            // The button came up outside the cells.
            self.dragging = false;
            self.pressed_header = None;
            return false;
        }
        if let Some(col) = self.pressed_header {
            let header = Hit {
                row: None,
                col: Some(col),
            };
            if hit == header {
                return false;
            }
            self.pressed_header = None;
            self.selection = Selection::at(header, &self.table);
            if let Some(selection) = &mut self.selection {
                selection.reach(hit);
            }
            return true;
        }
        self.selection
            .as_mut()
            .is_some_and(|selection| selection.reach(hit))
    }

    /// The left button up over `hit`: the drag is over. Released on the
    /// header it went down on, that column is the one to sort by.
    fn release(&mut self, hit: Hit) -> Option<usize> {
        self.dragging = false;
        let col = self.pressed_header.take()?;
        (hit.row.is_none() && hit.col == Some(col)).then_some(col)
    }

    /// A right click at `hit`: what the menu will act on. The selection
    /// stays when it holds `hit`, else `hit` is picked.
    fn point(&mut self, hit: Hit) {
        self.dragging = false;
        self.pressed_header = None;
        let table = &self.table;
        if !self
            .selection
            .is_some_and(|selection| selection.covers(hit, table))
        {
            self.selection = Selection::at(hit, table);
        }
    }

    /// Whether the `#` cell of `row` shows picked: the row is among the
    /// picked cells' (columns picked whole pick every row; those do not).
    fn row_number_picked(&self, row: usize) -> bool {
        self.selection.is_some_and(|selection| {
            selection.span != Span::Columns && selection.rows(&self.table).contains(&row)
        })
    }

    /// Whether the header of `col` shows picked: the column is among the
    /// picked cells' (rows picked whole pick every column; those do not).
    fn header_picked(&self, col: usize) -> bool {
        self.selection.is_some_and(|selection| {
            selection.span != Span::Rows && selection.cols(&self.table).contains(&col)
        })
    }

    /// A column `chars` characters wide, in whole pixels: cells of
    /// fractional widths leave hairline gaps in a picked block.
    fn width(chars: usize) -> Pixels {
        Self::whole(chars.clamp(3, MAX_COLUMN_CHARS) as f32 * CHAR_WIDTH)
    }

    /// A column whose text is `content` wide, in whole pixels.
    fn whole(content: f32) -> Pixels {
        px(content + CELL_PADDING).round()
    }

    /// The width file column `col`'s text takes, at most `max_chars`
    /// characters of it: its longest value, or its header beside the
    /// sort arrow.
    fn content_width(&self, col: usize, max_chars: usize) -> f32 {
        let chars = |count: usize| count.min(max_chars) as f32 * CHAR_WIDTH;
        let values = chars(self.table.chars[col]);
        let header = chars(self.table.header[col].chars().count()) + SORT_ROOM;
        values.max(header)
    }
}

/// A cell, row number or header of the table, as wide and tall as its
/// place (its column has no padding) and picking `hit` when pressed,
/// dragged over or right-clicked, and a header sorting when clicked.
/// Either press focuses the table, for `MOD-c` (the table's right-click
/// menu keeps a right press from it).
fn pickable<E: InteractiveElement>(
    cell: E,
    hit: Hit,
    cx: &mut Context<TableState<CsvDelegate>>,
) -> E {
    cell.on_mouse_down(
        MouseButton::Left,
        cx.listener(move |state, event: &MouseDownEvent, window, cx| {
            window.focus(&state.focus_handle(cx), cx);
            state.delegate_mut().press(hit, event.modifiers.shift);
            cx.notify();
        }),
    )
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |state, _: &MouseDownEvent, window, cx| {
            window.focus(&state.focus_handle(cx), cx);
            state.delegate_mut().point(hit);
            cx.notify();
        }),
    )
    .on_mouse_move(cx.listener(move |state, event: &MouseMoveEvent, _, cx| {
        let pressed = event.pressed_button == Some(MouseButton::Left);
        if state.delegate_mut().hover(hit, pressed) {
            cx.notify();
        }
    }))
    .on_mouse_up(
        MouseButton::Left,
        cx.listener(move |state, _: &MouseUpEvent, _, cx| {
            if let Some(col) = state.delegate_mut().release(hit) {
                state.delegate_mut().cycle_sort(col);
                resort(state, cx);
            }
        }),
    )
}

/// Puts the rows in the order of the table's sort. A big file takes a
/// while, so the order is worked out off the main thread (the header
/// shows the sort at once); the last sort asked for wins.
fn resort(state: &mut TableState<CsvDelegate>, cx: &mut Context<TableState<CsvDelegate>>) {
    let delegate = state.delegate_mut();
    delegate.sorting += 1;
    let sorting = delegate.sorting;
    cx.notify();
    let Some((col, direction)) = delegate.sort else {
        delegate.order = Arc::from([]);
        return;
    };
    let table = delegate.table.clone();
    cx.spawn(async move |state, cx| {
        let order = cx
            .background_executor()
            .spawn(async move { table.sorted(col, direction) })
            .await;
        let _ = state.update(cx, |state, cx| {
            let delegate = state.delegate_mut();
            if delegate.sorting == sorting {
                delegate.order = order.into();
                cx.notify();
            }
        });
    })
    .detach();
}

/// A cell's place: its whole area, the text inset from the sides.
fn cell_box() -> Div {
    div()
        .size_full()
        .px(cell_inset())
        .flex()
        .items_center()
        .text_sm()
}

impl TableDelegate for CsvDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.table.header.len() + 1
    }

    fn rows_count(&self, _: &App) -> usize {
        self.table.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let Some(col) = col_ix.checked_sub(1) else {
            let digits = self.table.rows.len().max(1).to_string().len();
            return Column::new("#", "#")
                .width(Self::width(digits))
                .p_0()
                .fixed_left()
                .text_right()
                .resizable(false)
                .movable(false)
                .selectable(false);
        };
        let column = Column::new(
            SharedString::from(format!("column-{col}")),
            self.table.header[col].clone(),
        )
        .width(Self::whole(
            self.content_width(col, MAX_COLUMN_CHARS)
                .max(3. * CHAR_WIDTH),
        ))
        .min_width(px(40.))
        .p_0()
        .movable(false);
        if self.table.numeric[col] {
            column.text_right()
        } else {
            column
        }
    }

    fn fit_column(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let col = col_ix
            .checked_sub(1)
            .filter(|col| *col < self.table.chars.len())?;
        // The cells' inset is theirs, not the column's padding.
        Some(px(self.content_width(col, usize::MAX)) + cell_inset() * 2.)
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let col = col_ix.checked_sub(1);
        let name = match col {
            Some(col) => self.table.header[col].clone(),
            None => "#".into(),
        };
        let name = one_line(&name);
        let picked = col.is_some_and(|col| self.header_picked(col));
        let sorted = col.and_then(|col| {
            self.sort
                .filter(|(sorted, _)| *sorted == col)
                .map(|(_, direction)| direction)
        });
        let tip: SharedString = match (col, sorted) {
            (None, _) => format!("Pick every cell ({MOD}-a)").into(),
            (Some(_), Some(Direction::Ascending)) => format!("Sort by {name}, descending").into(),
            (Some(_), Some(Direction::Descending)) => "Show the file's order".into(),
            (Some(_), None) => format!("Sort by {name}; Shift-click picks the column").into(),
        };
        // The arrow sits on the name's inner side, so the name stays put.
        let right = col.is_none_or(|col| self.table.numeric[col]);
        let arrow = sorted.map(|direction| {
            Icon::new(match direction {
                Direction::Ascending => IconName::ChevronUp,
                Direction::Descending => IconName::ChevronDown,
            })
            .size_3()
            .flex_none()
        });
        let label = div().min_w_0().truncate().child(name);
        let theme = cx.theme();
        let (active, hover) = (theme.table_active, theme.table_hover);
        let header = cell_box()
            .id(("csv-header", col_ix))
            .flex_1()
            // The table keeps room for a sort icon right of a header that
            // has its own padding; there is none.
            .mr(-table_size().table_cell_padding().right)
            .gap_1()
            .font_weight(FontWeight::SEMIBOLD)
            .cursor_pointer()
            .map(|header| {
                if right {
                    header.justify_end().children(arrow).child(label)
                } else {
                    header.child(label).children(arrow)
                }
            })
            .map(|header| {
                if picked {
                    header.bg(active)
                } else {
                    header.hover(move |style| style.bg(hover))
                }
            })
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .tooltip_show_delay(crate::TOOLTIP_DELAY);
        pickable(header, Hit { row: None, col }, cx)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (active, border) = (theme.table_active, theme.table_active_border);
        let (foreground, muted) = (theme.foreground, theme.muted_foreground);
        let col = col_ix.checked_sub(1);
        let hit = Hit {
            row: Some(row_ix),
            col,
        };
        let file_row = self.file_row(row_ix);
        let cell = match col {
            None => {
                let picked = self.row_number_picked(row_ix);
                cell_box()
                    .text_color(if picked { foreground } else { muted })
                    .when(picked, |cell| cell.bg(active))
                    .child(div().w_full().child((file_row + 1).to_string()))
            }
            Some(col) => {
                let value = self.table.value(file_row, col).map(one_line);
                let cell =
                    cell_box().child(div().w_full().truncate().child(value.unwrap_or_default()));
                // A picked cell, outlined where the block ends.
                match self.selection.filter(|s| s.covers(hit, &self.table)) {
                    Some(selection) => {
                        let rows = selection.rows(&self.table);
                        let cols = selection.cols(&self.table);
                        cell.relative().bg(active).child(
                            div()
                                .absolute()
                                .inset_0()
                                .border_color(border)
                                .when(row_ix == rows.start, |edge| edge.border_t_1())
                                .when(row_ix + 1 == rows.end, |edge| edge.border_b_1())
                                .when(col == cols.start, |edge| edge.border_l_1())
                                .when(col + 1 == cols.end, |edge| edge.border_r_1()),
                        )
                    }
                    None => cell,
                }
            }
        };
        pickable(cell, hit, cx)
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let file_row = self.file_row(row_ix);
        match col_ix.checked_sub(1) {
            None => Some((file_row + 1).to_string().into()),
            Some(col) => self.table.value(file_row, col).cloned(),
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child("No rows under the header")
    }

    /// A right click on a row (its cells picked first, see
    /// [`CsvDelegate::point`]): what `MOD-c` and `MOD-a` do.
    fn context_menu(
        &mut self,
        _: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        // The table outlines the row the menu is for; this menu acts on
        // the picked cells instead.
        cx.defer_in(window, |state, _, cx| state.set_right_clicked_row(None, cx));
        let menu = match &self.focus {
            Some(focus) => menu.action_context(focus.clone()),
            None => menu,
        };
        menu.menu_with_disabled(
            "Copy",
            Box::new(CopyTableSelection),
            self.selection.is_none(),
        )
        .separator()
        .menu("Select All", Box::new(SelectAllCells))
    }
}

/// A value on one line: its line breaks as spaces.
fn one_line(value: &SharedString) -> SharedString {
    if value.contains(['\n', '\r']) {
        value.replace("\r\n", " ").replace(['\n', '\r'], " ").into()
    } else {
        value.clone()
    }
}

impl SuperGitApp {
    /// The shown CSV file as a table. The same file read again (it changed
    /// on disk, another version) keeps the table, its scroll, column
    /// widths, sort and picked cells, with the new values.
    pub(super) fn render_csv_table(
        &mut self,
        path: &str,
        id: ReadId,
        table: Arc<Table>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(worktree) = self.browser.shown.as_ref().map(|s| s.worktree.clone()) else {
            return div().into_any_element();
        };
        let key = (worktree, path.to_string(), id);
        let state = match self.browser.table.take() {
            Some((built, state)) if built == key => state,
            Some((built, state)) if built.0 == key.0 && built.1 == key.1 => {
                state.update(cx, |state, cx| {
                    state.delegate_mut().set_table(table);
                    state.refresh(cx);
                    if state.delegate().sort.is_some() {
                        resort(state, cx);
                    }
                });
                state
            }
            _ => cx.new(|cx| {
                let mut state = TableState::new(CsvDelegate::new(table), window, cx);
                state.delegate_mut().focus = Some(state.focus_handle(cx));
                state
                    .cell_selectable(false)
                    .row_selectable(false)
                    .col_selectable(false)
                    .sortable(false)
                    .col_movable(false)
            }),
        };
        self.browser.table = Some((key, state.clone()));
        div()
            .id("csv-table")
            .size_full()
            // The table's Escape clears its own selection, unused here,
            // and passes the key on.
            .on_action(window.listener_for(
                &state,
                |state: &mut TableState<CsvDelegate>, _: &Cancel, _, cx| {
                    if state.delegate_mut().deselect() {
                        cx.notify();
                    } else {
                        cx.propagate();
                    }
                },
            ))
            .on_action(window.listener_for(
                &state,
                |state: &mut TableState<CsvDelegate>, _: &SelectAllCells, _, cx| {
                    state.delegate_mut().select_all();
                    cx.notify();
                },
            ))
            .child(
                DataTable::new(&state)
                    .stripe(true)
                    .bordered(false)
                    .with_size(table_size())
                    .accessibility_label(SharedString::from(path.to_string())),
            )
            .into_any_element()
    }

    /// `MOD-c` in a CSV table: copies the picked cells.
    pub(in crate::app) fn copy_table_selection(
        &mut self,
        _: &CopyTableSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, state)) = &self.browser.table else {
            return;
        };
        let Some((text, done)) = state.read(cx).delegate().copy() else {
            self.flash("Pick cells to copy: click, drag or Shift-click", false, cx);
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash(done, false, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        CsvDelegate, Direction, Hit, Selection, Table, delimiter, is_number, natural_cmp,
        parse_rows,
    };

    fn rows(text: &str, delimiter: char) -> Vec<Vec<String>> {
        parse_rows(text, delimiter)
    }

    #[test]
    fn quoted_values_hold_delimiters_quotes_and_line_breaks() {
        assert_eq!(
            rows("a,\"b,c\",\"say \"\"hi\"\"\"\r\n1,\"two\nlines\",3\n", ','),
            [vec!["a", "b,c", "say \"hi\""], vec!["1", "two\nlines", "3"],]
        );
        // Empty values, a missing last line break, a quote inside a value.
        assert_eq!(
            rows(",,\n5\" tall,\"\"", ','),
            [vec!["", "", ""], vec!["5\" tall", ""]]
        );
        // An open quote runs to the end.
        assert_eq!(rows("a,\"b\nc", ','), [vec!["a", "b\nc"]]);
        assert!(rows("", ',').is_empty());
    }

    #[test]
    fn the_first_line_picks_the_delimiter() {
        assert_eq!(delimiter("a.csv", "name;age;\"x,y\"\n1;2;3"), ';');
        assert_eq!(delimiter("a.csv", "name,age\n"), ',');
        assert_eq!(delimiter("a.csv", "name\tage\n"), '\t');
        assert_eq!(delimiter("a.csv", "one column\n"), ',');
        assert_eq!(delimiter("a.TSV", "a,b,c\n"), '\t');
    }

    #[test]
    fn rows_fill_to_the_widest_and_numbers_align() {
        let table = Table::parse(
            "data.csv",
            "\u{feff}id,name,score\n1,Анна,9.5\n2,Bob\n10,,-3\n",
        );
        assert_eq!(table.header, ["id", "name", "score"]);
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.rows[1], ["2", "Bob", ""]);
        assert_eq!(table.numeric, [true, false, true]);
        assert_eq!(table.chars, [2, 4, 5]);
        assert!(is_number("1e6") && !is_number("inf") && !is_number("NaN"));
    }

    fn cell(row: usize, col: usize) -> Hit {
        Hit {
            row: Some(row),
            col: Some(col),
        }
    }

    fn row(row: usize) -> Hit {
        Hit {
            row: Some(row),
            col: None,
        }
    }

    fn column(col: usize) -> Hit {
        Hit {
            row: None,
            col: Some(col),
        }
    }

    const CORNER: Hit = Hit {
        row: None,
        col: None,
    };

    #[test]
    fn copies_what_is_picked_as_tab_separated_values() {
        let table = Table::parse("data.csv", "a,b,c\n1,2,3\n4,\"x\ty\",6\n7,8,9\n");
        let copy = |from: Hit, to: Hit| {
            let mut selection = Selection::at(from, &table).expect("a table with columns");
            selection.reach(to);
            table.copy(&selection, &[]).expect("cells to copy")
        };
        let pair = |text: &str, done: &str| (text.to_string(), done.to_string());
        // One cell: its value as it is.
        assert_eq!(copy(cell(1, 1), cell(1, 1)), pair("x\ty", "Cell copied"));
        // A block, dragged up and left: a value with a tab quoted.
        assert_eq!(
            copy(cell(2, 2), cell(1, 1)),
            pair("\"x\ty\"\t6\n8\t9", "4 cells copied")
        );
        assert_eq!(
            copy(row(0), row(1)),
            pair("1\t2\t3\n4\t\"x\ty\"\t6", "2 rows copied")
        );
        // Dragged over cells, a row stays whole.
        assert_eq!(copy(row(2), cell(2, 0)), pair("7\t8\t9", "Row copied"));
        // Columns bring their header.
        assert_eq!(
            copy(column(2), column(2)),
            pair("c\n3\n6\n9", "Column copied")
        );
        assert_eq!(copy(column(0), cell(3, 1)).1, "2 columns copied");
        assert_eq!(copy(CORNER, CORNER).1, "Table copied");
    }

    #[test]
    fn a_selection_covers_its_cells_rows_and_columns() {
        let table = Table::parse("data.csv", "a,b\n1,2\n3,4\n");
        let mut block = Selection::at(cell(0, 0), &table).expect("a cell");
        block.reach(cell(1, 0));
        assert!(block.covers(cell(1, 0), &table) && !block.covers(cell(1, 1), &table));
        // Half of a row is not the row.
        assert!(!block.covers(row(0), &table));
        let rows = Selection::at(row(1), &table).expect("a row");
        assert!(rows.covers(row(1), &table) && rows.covers(cell(1, 1), &table));
        assert!(!rows.covers(column(0), &table));
        let all = Selection::at(CORNER, &table).expect("the table");
        assert!(all.covers(CORNER, &table) && all.covers(column(1), &table));
        // A file without columns has nothing to pick.
        assert!(Selection::at(CORNER, &Table::parse("empty.csv", "")).is_none());
    }

    #[test]
    fn a_drag_stretches_the_selection_until_the_button_comes_up() {
        let table = Table::parse("data.csv", "a,b\n1,2\n3,4\n");
        let mut delegate = CsvDelegate::new(Arc::new(table));
        let copied = |delegate: &CsvDelegate| delegate.copy().map(|(_, done)| done);
        assert_eq!(copied(&delegate), None);
        delegate.press(cell(0, 0), false);
        assert!(delegate.hover(cell(1, 1), true));
        // The button came up outside the cells: the drag is over.
        assert!(!delegate.hover(cell(1, 0), false));
        assert!(!delegate.hover(cell(0, 0), true));
        assert_eq!(copied(&delegate).as_deref(), Some("4 cells copied"));
        // Shift-click moves the far corner.
        delegate.press(cell(0, 1), true);
        assert_eq!(copied(&delegate).as_deref(), Some("2 cells copied"));
        // A right click inside keeps the block, outside picks the cell.
        delegate.point(cell(0, 0));
        assert_eq!(copied(&delegate).as_deref(), Some("2 cells copied"));
        delegate.point(cell(1, 1));
        assert_eq!(copied(&delegate).as_deref(), Some("Cell copied"));
        // The `#` header picks everything and starts no drag.
        delegate.press(CORNER, false);
        assert!(!delegate.hover(cell(0, 0), true));
        assert_eq!(copied(&delegate).as_deref(), Some("Table copied"));
        assert!(delegate.deselect() && !delegate.deselect());
    }

    #[test]
    fn numbers_sort_by_value_text_by_its_digits_and_empty_values_last() {
        let table = Table::parse(
            "data.csv",
            "name,score\nitem10,9.5\nItem2,\nitem1,-3\n,10\nitem2,9.5\n",
        );
        let names = |order: Vec<usize>| -> Vec<String> {
            order
                .into_iter()
                .map(|row| table.rows[row][0].to_string())
                .collect()
        };
        // Text: case ignored, `2` before `10`, equal values in the file's
        // order, the empty value last both ways.
        assert_eq!(
            names(table.sorted(0, Direction::Ascending)),
            ["item1", "Item2", "item2", "item10", ""]
        );
        assert_eq!(
            names(table.sorted(0, Direction::Descending)),
            ["item10", "Item2", "item2", "item1", ""]
        );
        // Numbers by value; the row without one last.
        assert_eq!(
            names(table.sorted(1, Direction::Ascending)),
            ["item1", "item10", "item2", "", "Item2"]
        );
        assert_eq!(
            names(table.sorted(1, Direction::Descending)),
            ["", "item10", "item2", "item1", "Item2"]
        );
        assert_eq!(natural_cmp("a007", "a7"), std::cmp::Ordering::Equal);
        assert_eq!(natural_cmp("ж2", "ж10"), std::cmp::Ordering::Less);
        assert_eq!(natural_cmp("abc", "ab"), std::cmp::Ordering::Greater);
    }

    #[test]
    fn a_header_click_sorts_and_a_drag_or_shift_picks_columns() {
        let table = Table::parse("data.csv", "a,b,c\n3,x,1\n1,y,2\n2,z,3\n");
        let mut delegate = CsvDelegate::new(Arc::new(table));
        // Pressed and released on the same header: sort by its column.
        delegate.press(column(0), false);
        assert!(!delegate.hover(column(0), true));
        assert_eq!(delegate.release(column(0)), Some(0));
        assert_eq!(delegate.copy(), None);
        // Released on another header: no sort.
        delegate.press(column(0), false);
        assert_eq!(delegate.release(column(1)), None);
        // Dragged off a header: columns picked from it.
        delegate.press(column(1), false);
        assert!(delegate.hover(column(2), true));
        assert_eq!(delegate.release(column(2)), None);
        assert_eq!(
            delegate.copy().map(|(_, done)| done).as_deref(),
            Some("2 columns copied")
        );
        // Shift-click on a header picks its column, a second stretches.
        delegate.deselect();
        delegate.press(column(2), true);
        assert_eq!(
            delegate.copy().map(|(text, _)| text).as_deref(),
            Some("c\n1\n2\n3")
        );
        delegate.press(column(1), true);
        assert_eq!(
            delegate.copy().map(|(_, done)| done).as_deref(),
            Some("2 columns copied")
        );
    }

    #[test]
    fn sorting_cycles_and_copies_follow_the_order_shown() {
        let table = Arc::new(Table::parse("data.csv", "n,v\n3,c\n1,a\n2,b\n"));
        let mut delegate = CsvDelegate::new(table.clone());
        delegate.press(cell(0, 1), false);
        delegate.release(cell(0, 1));
        delegate.cycle_sort(0);
        assert_eq!(delegate.sort, Some((0, Direction::Ascending)));
        // Picked cells would hold other values now: they go.
        assert_eq!(delegate.copy(), None);
        delegate.order = table.sorted(0, Direction::Ascending).into();
        assert_eq!(delegate.file_row(0), 1);
        delegate.press(row(0), false);
        delegate.hover(row(1), true);
        assert_eq!(
            delegate.copy().map(|(text, _)| text).as_deref(),
            Some("1\ta\n2\tb")
        );
        // Picked columns stay through a sort.
        delegate.press(column(1), true);
        delegate.cycle_sort(0);
        assert_eq!(delegate.sort, Some((0, Direction::Descending)));
        assert!(delegate.copy().is_some());
        delegate.cycle_sort(0);
        assert_eq!(delegate.sort, None);
        delegate.cycle_sort(1);
        assert_eq!(delegate.sort, Some((1, Direction::Ascending)));
    }
}
