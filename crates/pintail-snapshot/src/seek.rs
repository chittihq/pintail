//! Where the next page of an ordered walk of a source table begins.

use mysql_async::Value as MysqlValue;
use pintail_probe::SourceColumn;
use pintail_types::declaration_labels;

use crate::quote_identifier;

/// The condition and its parameters under which a source row comes after
/// `last` in the order of `columns`, whose values in the last row read those
/// are.
///
/// It is spelled out as ordered prefixes - `a > ? OR (a = ? AND b > ?)` -
/// rather than the row comparison `(a, b) > (?, ?)`. The two are equivalent
/// on columns that hold no NULL, but `MySQL`'s optimizer does not range-scan
/// the row form on a composite index: a late page of a one-million-row
/// composite-key table examined 910,000 rows with the tuple predicate and
/// 10,000 with this one, and the whole copy took 6.8 s instead of 23.6 s.
#[must_use]
pub fn seek_condition(columns: &[&SourceColumn], last: &[MysqlValue]) -> (String, Vec<MysqlValue>) {
    let positions = columns
        .iter()
        .zip(last)
        .map(|(column, value)| position(column, value))
        .collect::<Vec<_>>();
    let mut parameters = Vec::new();
    let mut alternatives = Vec::with_capacity(positions.len());
    for index in 0..positions.len() {
        let mut terms = Vec::with_capacity(index + 1);
        for (prefix, (column, value)) in positions.iter().enumerate().take(index + 1) {
            // NULL sorts before every value and compares with none.
            terms.push(match (value, prefix == index) {
                (MysqlValue::NULL, true) => format!("{column} IS NOT NULL"),
                (MysqlValue::NULL, false) => format!("{column} IS NULL"),
                (_, after) => {
                    parameters.push(value.clone());
                    format!("{column} {} ?", if after { ">" } else { "=" })
                }
            });
        }
        alternatives.push(format!("({})", terms.join(" AND ")));
    }
    (format!("({})", alternatives.join(" OR ")), parameters)
}

/// A column and one of its values as they compare the way the column sorts.
///
/// `MySQL` sorts an ENUM by the place of its label in the declaration, a SET
/// by its members' bits and a BIT by its number, and compares each of them
/// with a string in another way. Asked for what comes after a label it leaves
/// out rows that do, and gives others again.
fn position(column: &SourceColumn, value: &MysqlValue) -> (String, MysqlValue) {
    let name = quote_identifier(&column.name);
    let number = match value {
        MysqlValue::Bytes(bytes) => {
            let kind = column.mysql_data_type.to_ascii_lowercase();
            match kind.as_str() {
                "bit" => (bytes.len() <= 8).then(|| {
                    bytes
                        .iter()
                        .fold(0, |bits, byte| (bits << 8) | u64::from(*byte))
                }),
                "enum" | "set" => {
                    let labels = declaration_labels(&column.mysql_column_type, &kind);
                    labels.and_then(|labels| {
                        let text = std::str::from_utf8(bytes).ok()?;
                        let place = |label: &str| {
                            let at = labels.iter().position(|known| known == label)?;
                            u64::try_from(at).ok()
                        };
                        match kind.as_str() {
                            // What was not in the declaration is stored as 0.
                            _ if text.is_empty() && !labels.iter().any(String::is_empty) => Some(0),
                            "enum" => place(text).map(|at| at + 1),
                            _ => text.split(',').try_fold(0, |bits, member| {
                                place(member).map(|at| bits | (1_u64 << at))
                            }),
                        }
                    })
                }
                _ => None,
            }
        }
        _ => None,
    };
    match number {
        Some(number) => (format!("({name} + 0)"), MysqlValue::UInt(number)),
        None => (name, value.clone()),
    }
}

#[cfg(test)]
mod tests {
    use mysql_async::Value as MysqlValue;
    use pintail_types::DataType;

    use super::seek_condition;
    use crate::tests::source_column;

    #[test]
    fn a_page_begins_after_the_last_row_in_the_order_the_source_has() {
        let column = |name: &str, data_type: &str, column_type: &str| {
            let mut column = source_column(data_type, column_type, DataType::Utf8);
            name.clone_into(&mut column.name);
            column
        };
        let at = column("at", "datetime", "datetime");
        let id = column("id", "int", "int");
        let after = |last: &[MysqlValue]| seek_condition(&[&at, &id], last);
        let (seven, day) = (MysqlValue::Int(7), MysqlValue::Bytes(b"2026-07-01".into()));
        assert_eq!(
            after(&[day.clone(), seven.clone()]),
            (
                "((`at` > ?) OR (`at` = ? AND `id` > ?))".to_owned(),
                vec![day.clone(), day, seven.clone()]
            )
        );
        assert_eq!(
            after(&[MysqlValue::NULL, seven.clone()]),
            (
                "((`at` IS NOT NULL) OR (`at` IS NULL AND `id` > ?))".to_owned(),
                vec![seven]
            )
        );
        for (data_type, column_type, last, number) in [
            ("enum", "enum('z','b','a')", b"b".as_slice(), 2),
            ("enum", "enum('z','b','a')", b"", 0),
            ("set", "set('x','y','z')", b"x,z", 5),
            ("bit", "bit(12)", &[1, 2], 258),
        ] {
            let column = column("k", data_type, column_type);
            assert_eq!(
                seek_condition(&[&column], &[MysqlValue::Bytes(last.to_vec())]),
                (
                    "(((`k` + 0) > ?))".to_owned(),
                    vec![MysqlValue::UInt(number)]
                ),
                "{column_type}"
            );
        }
    }
}
