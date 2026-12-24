//! Where the next page of an ordered walk of a source table begins.

use mysql_async::{Params, Row, Value as MysqlValue, prelude::Queryable};
use pintail_probe::SourceColumn;

use crate::quote_identifier;

/// A walk of a source table in the order of some of its columns, a page at a
/// time, each beginning after the last row of the one before.
///
/// `MySQL` sorts an ENUM by the place of its label in the declaration and a
/// SET by its members' bits, and compares both with a string in another way.
/// Neither does the text say which one it was: the number 0 and a declared
/// empty label both read as nothing. So the walk reads those numbers with the
/// rows ([`Self::numbers`]) and goes on by them. The declaration is not asked,
/// which can be another by now than the one that was probed.
pub struct Walk<'a> {
    columns: Vec<&'a SourceColumn>,
}

/// One statement's condition, and the parameters in it.
pub type Seek = (String, Vec<MysqlValue>);

impl<'a> Walk<'a> {
    /// A walk in the order of `columns`.
    #[must_use]
    pub const fn new(columns: Vec<&'a SourceColumn>) -> Self {
        Self { columns }
    }

    /// What a page selects after its own columns.
    #[must_use]
    pub fn numbers(&self) -> Vec<String> {
        self.columns
            .iter()
            .filter(|column| sorts_by_number(column))
            .map(|column| number_of(column))
            .collect()
    }

    /// Which of the walk's columns those numbers are of.
    #[must_use]
    pub fn numbered(&self) -> Vec<usize> {
        (0..self.columns.len())
            .filter(|at| sorts_by_number(self.columns[*at]))
            .collect()
    }

    /// Where `row` stands in the walk: its values of the walk's columns,
    /// which are at `places` in it, and the numbers after its first `width`.
    #[must_use]
    pub fn place(&self, row: &Row, places: &[usize], width: usize) -> Vec<MysqlValue> {
        places
            .iter()
            .copied()
            .chain(width..width + self.numbers().len())
            .map(|at| row.as_ref(at).cloned().unwrap_or(MysqlValue::NULL))
            .collect()
    }

    /// A page of `rows` rows of `table`: `select` and the walk's numbers of
    /// those after `last`, or from `first` on where the walk begins there.
    ///
    /// # Errors
    ///
    /// Returns the source's error.
    pub async fn page<C: Queryable>(
        &self,
        connection: &mut C,
        select: &str,
        table: &str,
        last: Option<&[MysqlValue]>,
        first: Option<Seek>,
        rows: usize,
    ) -> Result<Vec<Row>, mysql_async::Error> {
        let mut selected = vec![select.to_owned()];
        selected.extend(self.numbers());
        let selected = selected.join(",");
        let order = self
            .columns
            .iter()
            .map(|column| quote_identifier(&column.name))
            .collect::<Vec<_>>()
            .join(",");
        let seeks = match (last, first) {
            (Some(last), _) => self.after(last).into_iter().map(Some).collect(),
            (None, first) => vec![first],
        };
        let mut page = Vec::new();
        for seek in seeks {
            let (condition, mut parameters) = seek.unwrap_or_default();
            let condition = if condition.is_empty() {
                condition
            } else {
                format!(" WHERE {condition}")
            };
            parameters.push(MysqlValue::UInt((rows - page.len()) as u64));
            let read: Vec<Row> = connection
                .exec(
                    format!("SELECT {selected} FROM {table}{condition} ORDER BY {order} LIMIT ?"),
                    Params::Positional(parameters),
                )
                .await?;
            page.extend(read);
            if page.len() >= rows {
                break;
            }
        }
        Ok(page)
    }

    /// The conditions under which the rows after `last` are read, a statement
    /// for each, in order: the rows of one all come before those of the next.
    ///
    /// They are spelled out as ordered prefixes - `a > ? OR (a = ? AND b >
    /// ?)` - rather than the row comparison `(a, b) > (?, ?)`. The two are
    /// equivalent on columns that hold no NULL, but `MySQL`'s optimizer does
    /// not range-scan the row form on a composite index: a late page of a
    /// one-million-row composite-key table examined 910,000 rows with the
    /// tuple predicate and 10,000 with this one, and the whole copy took 6.8 s
    /// instead of 23.6 s.
    ///
    /// One statement does unless an ENUM or a SET is among the columns. What
    /// comes after its number is found by reading the index from its start,
    /// and beside that nothing else is found by a range either. The rows that
    /// still have the same label are, so they have a statement of their own,
    /// and the others are asked for once those have run out.
    #[must_use]
    pub fn after(&self, last: &[MysqlValue]) -> Vec<Seek> {
        let mut numbers = last.iter().skip(self.columns.len());
        let steps = self
            .columns
            .iter()
            .zip(last)
            .map(|(column, value)| {
                let number = sorts_by_number(column).then(|| numbers.next()).flatten();
                Step::new(column, value, number)
            })
            .collect::<Vec<_>>();
        let mut seeks = Vec::<Seek>::new();
        let mut open = false;
        for index in (0..steps.len()).rev() {
            let mut terms = Vec::with_capacity(index + 1);
            let mut parameters = Vec::new();
            for (step, after) in steps[..=index]
                .iter()
                .enumerate()
                .map(|(at, step)| (step, at == index))
            {
                let (term, values) = if after { &step.after } else { &step.same };
                terms.push(term.as_str());
                parameters.extend(values.iter().cloned());
            }
            let condition = format!("({})", terms.join(" AND "));
            let ranged = !steps[index].by_number;
            match seeks.last_mut().filter(|_| open && ranged) {
                Some((conditions, values)) => {
                    conditions.push_str(" OR ");
                    conditions.push_str(&condition);
                    values.extend(parameters);
                }
                None => seeks.push((condition, parameters)),
            }
            open = ranged;
        }
        for (condition, _) in &mut seeks {
            *condition = format!("({condition})");
        }
        seeks
    }
}

/// One column's part in what comes after a row.
struct Step {
    /// The column has the row's value.
    same: Seek,
    /// The column has a later one.
    after: Seek,
    /// Later values are told by their number, which no range finds.
    by_number: bool,
}

impl Step {
    fn new(column: &SourceColumn, value: &MysqlValue, number: Option<&MysqlValue>) -> Self {
        let name = quote_identifier(&column.name);
        // NULL sorts before every value and compares with none.
        if *value == MysqlValue::NULL {
            return Self {
                same: (format!("{name} IS NULL"), Vec::new()),
                after: (format!("{name} IS NOT NULL"), Vec::new()),
                by_number: false,
            };
        }
        if let Some(number) = number {
            let place = number_of(column);
            let mut same = (format!("{place} = ?"), vec![number.clone()]);
            if names_its_number(column, value, number) {
                // Only the label finds a range.
                same = (
                    format!("{name} = ? AND {place} = ?"),
                    vec![value.clone(), number.clone()],
                );
            }
            return Self {
                same,
                after: (format!("{place} > ?"), vec![number.clone()]),
                by_number: true,
            };
        }
        // A BIT is read as bytes and compares as a number.
        let value = match value {
            MysqlValue::Bytes(bytes) if is_type(column, "bit") && bytes.len() <= 8 => {
                MysqlValue::UInt(
                    bytes
                        .iter()
                        .fold(0, |bits, byte| (bits << 8) | u64::from(*byte)),
                )
            }
            value => value.clone(),
        };
        Self {
            same: (format!("{name} = ?"), vec![value.clone()]),
            after: (format!("{name} > ?"), vec![value]),
            by_number: false,
        }
    }
}

fn is_type(column: &SourceColumn, data_type: &str) -> bool {
    column.mysql_data_type.eq_ignore_ascii_case(data_type)
}

/// Whether the source sorts the column by a number that its text is not.
fn sorts_by_number(column: &SourceColumn) -> bool {
    is_type(column, "enum") || is_type(column, "set")
}

/// That number. The conversion that arithmetic makes is not exact for the
/// later members of a SET of 64.
fn number_of(column: &SourceColumn) -> String {
    format!("CAST({} AS UNSIGNED)", quote_identifier(&column.name))
}

/// Whether the source finds the rows of a number by the text they read as.
/// An empty label, declared, hides in a SET's text and stands for another
/// number than 0 where that reads as nothing.
fn names_its_number(column: &SourceColumn, text: &MysqlValue, number: &MysqlValue) -> bool {
    let MysqlValue::Bytes(text) = text else {
        return false;
    };
    let number = match number {
        MysqlValue::UInt(number) => *number,
        MysqlValue::Int(number) => number.cast_unsigned(),
        _ => return false,
    };
    if is_type(column, "enum") {
        return !text.is_empty() || number != 0;
    }
    let members = if text.is_empty() {
        0
    } else {
        text.split(|byte| *byte == b',').count()
    };
    usize::try_from(number.count_ones()).is_ok_and(|bits| bits == members)
}

#[cfg(test)]
mod tests {
    use mysql_async::Value as MysqlValue;
    use pintail_probe::SourceColumn;
    use pintail_types::DataType;

    use super::Walk;
    use crate::tests::source_column;

    fn column(name: &str, data_type: &str) -> SourceColumn {
        let mut column = source_column(data_type, data_type, DataType::Utf8);
        name.clone_into(&mut column.name);
        column
    }

    fn text(value: &str) -> MysqlValue {
        MysqlValue::Bytes(value.into())
    }

    #[test]
    fn a_page_begins_after_the_last_row_in_one_range() {
        let (at, id) = (column("at", "datetime"), column("id", "int"));
        let walk = Walk::new(vec![&at, &id]);
        let (seven, day) = (MysqlValue::Int(7), text("2026-07-01"));
        assert!(walk.numbers().is_empty());
        assert_eq!(
            walk.after(&[day.clone(), seven.clone()]),
            [(
                "((`at` = ? AND `id` > ?) OR (`at` > ?))".to_owned(),
                vec![day.clone(), seven.clone(), day]
            )]
        );
        assert_eq!(
            walk.after(&[MysqlValue::NULL, seven.clone()]),
            [(
                "((`at` IS NULL AND `id` > ?) OR (`at` IS NOT NULL))".to_owned(),
                vec![seven]
            )]
        );
        let bits = column("k", "bit");
        assert_eq!(
            Walk::new(vec![&bits]).after(&[MysqlValue::Bytes(vec![1, 2])]),
            [("((`k` > ?))".to_owned(), vec![MysqlValue::UInt(258)])]
        );
    }

    #[test]
    fn a_label_has_its_rows_read_to_the_end_before_the_next_is_looked_for() {
        let (at, kind, id) = (
            column("at", "datetime"),
            column("k", "enum"),
            column("id", "int"),
        );
        let walk = Walk::new(vec![&at, &kind, &id]);
        assert_eq!(walk.numbers(), ["CAST(`k` AS UNSIGNED)"]);
        let (day, label, seven) = (text("2026-07-01"), text("b"), MysqlValue::Int(7));
        let two = MysqlValue::UInt(2);
        assert_eq!(
            walk.after(&[day.clone(), label.clone(), seven.clone(), two.clone()]),
            [
                (
                    "((`at` = ? AND `k` = ? AND CAST(`k` AS UNSIGNED) = ? AND `id` > ?))"
                        .to_owned(),
                    vec![day.clone(), label, two.clone(), seven]
                ),
                (
                    "((`at` = ? AND CAST(`k` AS UNSIGNED) > ?))".to_owned(),
                    vec![day.clone(), two]
                ),
                ("((`at` > ?))".to_owned(), vec![day]),
            ]
        );
    }

    /// The text finds the rows of its number only where no other reads alike.
    #[test]
    fn a_text_that_two_numbers_have_is_not_looked_for() {
        for (data_type, label, number, named) in [
            ("enum", "b", 2, true),
            ("enum", "", 2, true),
            ("enum", "", 0, false),
            ("set", "x,z", 5, true),
            ("set", "", 0, true),
            ("set", "", 2, false),
            ("set", "x", 6, false),
        ] {
            let (kind, id) = (column("k", data_type), column("id", "int"));
            let last = [text(label), MysqlValue::Int(1), MysqlValue::UInt(number)];
            let first = &Walk::new(vec![&kind, &id]).after(&last)[0].0;
            assert_eq!(first.contains("`k` = ?"), named, "{data_type} {label:?}");
        }
    }
}
