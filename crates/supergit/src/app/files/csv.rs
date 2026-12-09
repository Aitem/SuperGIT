//! CSV and TSV files shown as a table in the Files plugin, as Markdown is
//! shown rendered (the file bar switches to the source). The text is parsed
//! where the file is read, off the main thread ([`Table::parse`]): quoted
//! values (`""` inside them, line breaks too), `,`, `;` or a tab between
//! values (a `.tsv` file's is the tab; a `.csv` file's is the one its first
//! line holds most of). gpui-component's `DataTable` draws it: rows and
//! columns virtual, the header fixed, columns resizable (a double click on
//! a column's edge fits it). The first row is the header; a `#` column
//! numbers the rest; columns whose values are all numbers align right. A
//! click picks a cell (a second click its row, a header its column);
//! `MOD-c` copies it, a row as tab-separated values (spreadsheets paste
//! them as cells).

use std::sync::Arc;

use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableSelection, TableState};

use super::*;

actions!(
    supergit,
    [
        /// Copy the cell, row or column picked in a CSV table.
        CopyTableSelection
    ]
);

/// gpui-component's key context of a table: `MOD-c` copies there.
pub(crate) const TABLE_KEY_CONTEXT: &str = "DataTable";

/// A column is at most this many characters wide at first (drag its edge
/// for more).
const MAX_COLUMN_CHARS: usize = 48;
/// About the width of a character of the table's text.
const CHAR_WIDTH: f32 = 7.5;
/// A cell's padding on both sides together.
const CELL_PADDING: f32 = 20.;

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

    /// What `MOD-c` copies for `selection`: a value as it is, a row's
    /// values tab-separated, a column's one per line (its header first).
    fn copy(&self, selection: TableSelection) -> Option<(String, &'static str)> {
        match selection {
            TableSelection::None => None,
            // Column 0 numbers the rows.
            TableSelection::Cell(row, col) => Some((
                self.value(row, col.checked_sub(1)?)?.to_string(),
                "Cell copied",
            )),
            TableSelection::Row(row) => Some((self.rows.get(row)?.join("\t"), "Row copied")),
            TableSelection::Column(col) => {
                let col = col.checked_sub(1)?;
                let header = self.header.get(col)?;
                let values = std::iter::once(header).chain(self.rows.iter().map(|row| &row[col]));
                Some((
                    values
                        .map(SharedString::as_ref)
                        .collect::<Vec<_>>()
                        .join("\n"),
                    "Column copied",
                ))
            }
        }
    }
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

/// The table's data for gpui-component's `DataTable`: column 0 numbers the
/// rows, column `n` is the file's `n - 1`.
pub(super) struct CsvDelegate {
    table: Arc<Table>,
}

impl CsvDelegate {
    pub(super) fn new(table: Arc<Table>) -> Self {
        Self { table }
    }

    pub(super) fn table(&self) -> &Arc<Table> {
        &self.table
    }

    /// A column `chars` characters wide.
    fn width(chars: usize) -> Pixels {
        px(chars.clamp(3, MAX_COLUMN_CHARS) as f32 * CHAR_WIDTH + CELL_PADDING)
    }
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
        // The table adds the cell's padding itself.
        Some(px(chars.max(1) as f32 * CHAR_WIDTH))
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let name = match col_ix.checked_sub(1) {
            Some(col) => self.table.header[col].clone(),
            None => "#".into(),
        };
        div()
            .w_full()
            .truncate()
            .font_weight(FontWeight::SEMIBOLD)
            .child(one_line(&name))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        match col_ix.checked_sub(1) {
            None => div()
                .w_full()
                .text_color(cx.theme().muted_foreground)
                .child((row_ix + 1).to_string()),
            Some(col) => div().w_full().truncate().child(
                self.table
                    .value(row_ix, col)
                    .map(one_line)
                    .unwrap_or_default(),
            ),
        }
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
    /// on disk) keeps the table, its scroll and column widths, with the new
    /// values.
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
                    *state.delegate_mut() = CsvDelegate::new(table);
                    state.refresh(cx);
                });
                state
            }
            _ => cx.new(|cx| {
                TableState::new(CsvDelegate::new(table), window, cx)
                    .cell_selectable(true)
                    .row_header(false)
                    .row_selectable(true)
                    .col_selectable(true)
                    .sortable(false)
                    .col_movable(false)
            }),
        };
        self.browser.table = Some((key, state.clone()));
        DataTable::new(&state)
            .stripe(true)
            .bordered(false)
            .small()
            .accessibility_label(SharedString::from(path.to_string()))
            .into_any_element()
    }

    /// `MOD-c` in a CSV table: copies the picked cell, row or column.
    pub(in crate::app) fn copy_table_selection(
        &mut self,
        _: &CopyTableSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, state)) = &self.browser.table else {
            return;
        };
        let state = state.read(cx);
        let Some((text, done)) = state.delegate().table().copy(state.selection()) else {
            self.flash("Pick a cell, a row or a column to copy", false, cx);
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash(done, false, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Table, TableSelection, delimiter, is_number, parse_rows};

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

    #[test]
    fn copies_a_cell_a_row_or_a_column() {
        let table = Table::parse("data.csv", "a,b\n1,2\n3,4\n");
        let copy = |selection| table.copy(selection).map(|(text, _)| text);
        assert_eq!(copy(TableSelection::Cell(1, 2)).as_deref(), Some("4"));
        assert_eq!(copy(TableSelection::Row(0)).as_deref(), Some("1\t2"));
        assert_eq!(copy(TableSelection::Column(1)).as_deref(), Some("a\n1\n3"));
        assert_eq!(copy(TableSelection::Column(0)), None);
        assert_eq!(copy(TableSelection::None), None);
    }
}
