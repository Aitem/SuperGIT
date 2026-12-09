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
//! Cells are picked as in a spreadsheet ([`Selection`]): a click picks
//! one, a drag or a Shift-click a block of them, a row's number or a
//! column's header the whole row or column (dragged or Shift-clicked,
//! several), the `#` header everything (`MOD-a` too); Escape lets go.
//! `MOD-c` copies them as tab-separated values, which spreadsheets paste
//! as cells (columns bring their header along), one cell as its bare
//! value. A right click offers the same.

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
const CELL_INSET: Pixels = px(6.);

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
    /// header first.
    fn copy(&self, selection: &Selection) -> Option<(String, String)> {
        let rows = selection.rows(self);
        let cols = selection.cols(self);
        if cols.is_empty() || (rows.is_empty() && selection.span != Span::Columns) {
            return None;
        }
        if selection.span == Span::Cells && rows.len() == 1 && cols.len() == 1 {
            let value = self.value(rows.start, cols.start)?;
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
            .chain(self.rows[rows.clone()].iter().map(|row| line(row)))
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
/// the rows, column `n` is the file's `n - 1`) and what is picked in it.
/// The cells pick themselves ([`pickable`]): the table's own selection,
/// one cell, row or column at a time, stays off.
pub(super) struct CsvDelegate {
    table: Arc<Table>,
    selection: Option<Selection>,
    /// The left button went down in the table and has not come up: the
    /// selection follows the pointer.
    dragging: bool,
    /// The table's focus: where the right-click menu's actions go.
    focus: Option<FocusHandle>,
}

impl CsvDelegate {
    pub(super) fn new(table: Arc<Table>) -> Self {
        Self {
            table,
            selection: None,
            dragging: false,
            focus: None,
        }
    }

    /// The file read again: its new values, the same cells picked.
    pub(super) fn set_table(&mut self, table: Arc<Table>) {
        self.table = table;
    }

    /// What `MOD-c` copies now, and what to say about it.
    pub(super) fn copy(&self) -> Option<(String, String)> {
        self.table.copy(self.selection.as_ref()?)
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
    }

    /// Lets go of the picked cells; whether there were any.
    fn deselect(&mut self) -> bool {
        self.dragging = false;
        self.selection.take().is_some()
    }

    /// The left button down at `hit`: picks it, or with Shift stretches
    /// the selection to it; then a drag stretches it on (not from the `#`
    /// header, which picks everything).
    fn press(&mut self, hit: Hit, extend: bool) {
        match &mut self.selection {
            Some(selection) if extend => {
                selection.reach(hit);
            }
            _ => self.selection = Selection::at(hit, &self.table),
        }
        self.dragging = self.selection.is_some() && (hit.row.is_some() || hit.col.is_some());
    }

    /// The pointer over `hit` with the left button `pressed` or not: a
    /// drag stretches the selection to it. Whether the selection changed.
    fn hover(&mut self, hit: Hit, pressed: bool) -> bool {
        if !self.dragging {
            return false;
        }
        if !pressed {
            // The button came up outside the cells.
            self.dragging = false;
            return false;
        }
        self.selection
            .as_mut()
            .is_some_and(|selection| selection.reach(hit))
    }

    /// A right click at `hit`: what the menu will act on. The selection
    /// stays when it holds `hit`, else `hit` is picked.
    fn point(&mut self, hit: Hit) {
        self.dragging = false;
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
        px((chars.clamp(3, MAX_COLUMN_CHARS) as f32 * CHAR_WIDTH + CELL_PADDING).round())
    }
}

/// A cell, row number or header of the table, as wide and tall as its
/// place (its column has no padding) and picking `hit` when pressed,
/// dragged over or right-clicked. Either press focuses the table, for
/// `MOD-c` (the table's right-click menu keeps a right press from it).
fn pickable(cell: Div, hit: Hit, cx: &mut Context<TableState<CsvDelegate>>) -> Div {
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
        cx.listener(|state, _: &MouseUpEvent, _, _| state.delegate_mut().dragging = false),
    )
}

/// A cell's place: its whole area, the text inset from the sides.
fn cell_box() -> Div {
    div().size_full().px(CELL_INSET).flex().items_center()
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
        .width(Self::width(self.table.chars[col]))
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
        let chars = *self.table.chars.get(col_ix.checked_sub(1)?)?;
        // The cells' inset is theirs, not the column's padding.
        Some(px(chars.max(1) as f32 * CHAR_WIDTH) + CELL_INSET * 2.)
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
        let picked = col.is_some_and(|col| self.header_picked(col));
        let active = cx.theme().table_active;
        let header = cell_box()
            .flex_1()
            // The table keeps room for a sort icon right of a header that
            // has its own padding; there is none.
            .mr(-CELL_INSET)
            .font_weight(FontWeight::SEMIBOLD)
            .child(div().w_full().truncate().child(one_line(&name)))
            .when(picked, |header| header.bg(active));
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
        let cell = match col {
            None => {
                let picked = self.row_number_picked(row_ix);
                cell_box()
                    .text_color(if picked { foreground } else { muted })
                    .when(picked, |cell| cell.bg(active))
                    .child(div().w_full().child((row_ix + 1).to_string()))
            }
            Some(col) => {
                let value = self.table.value(row_ix, col).map(one_line);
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
        match col_ix.checked_sub(1) {
            None => Some((row_ix + 1).to_string().into()),
            Some(col) => self.table.value(row_ix, col).cloned(),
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
    /// on disk) keeps the table, its scroll, column widths and picked
    /// cells, with the new values.
    pub(super) fn render_csv_table(
        &mut self,
        path: &str,
        stamp: Stamp,
        table: Arc<Table>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(worktree) = self.browser.shown.as_ref().map(|s| s.worktree.clone()) else {
            return div().into_any_element();
        };
        let key = (worktree, path.to_string(), stamp);
        let state = match self.browser.table.take() {
            Some((built, state)) if built == key => state,
            Some((built, state)) if built.0 == key.0 && built.1 == key.1 => {
                state.update(cx, |state, cx| {
                    state.delegate_mut().set_table(table);
                    state.refresh(cx);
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
                    .small()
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

    use super::{CsvDelegate, Hit, Selection, Table, delimiter, is_number, parse_rows};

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
            table.copy(&selection).expect("cells to copy")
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
}
