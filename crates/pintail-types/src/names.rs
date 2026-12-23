//! How the names of a source's tables are compared: here and nowhere else.
//!
//! A server with `lower_case_table_names=0` has two tables where `Report`
//! and `report` are written, any other has one. So two names are compared
//! by [`TableNames`], which knows the server.
//!
//! What is followed at one time never holds two names that differ only in
//! case, whatever the server: where the source has both tables, neither is
//! followed. Within that set, and for what is kept once for a name in all its
//! spellings, [`in_any_case`] and [`same_in_any_case`] do: the keys of a
//! table's settings, the names an operator lists, a cycle's own targets.

/// Whether a source tells its tables apart by the case of their names.
///
/// Until a probe has said so it counts as one that does not, as every source
/// did before that was asked.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TableNames {
    tells_case_apart: bool,
}

impl TableNames {
    #[must_use]
    pub const fn new(tells_case_apart: bool) -> Self {
        Self { tells_case_apart }
    }

    /// Of the value of `lower_case_table_names`, if it is known.
    #[must_use]
    pub fn of_setting(value: Option<&str>) -> Self {
        Self::new(value == Some("0"))
    }

    #[must_use]
    pub const fn tells_case_apart(self) -> bool {
        self.tells_case_apart
    }

    /// Whether two names are of one table.
    #[must_use]
    pub fn same(self, one: &str, other: &str) -> bool {
        one == other || !self.tells_case_apart && same_in_any_case(one, other)
    }

    /// What two names have in common exactly where they are the [same]
    /// table's: for a map or a set of tables.
    ///
    /// [same]: Self::same
    #[must_use]
    pub fn key(self, name: &str) -> String {
        if self.tells_case_apart {
            name.to_owned()
        } else {
            in_any_case(name)
        }
    }
}

/// What the spellings of a name have in common.
#[must_use]
pub fn in_any_case(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Whether two names differ in case at most.
#[must_use]
pub fn same_in_any_case(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
}

/// The one of `tables` that a person means who typed `asked`: the one spelled
/// so, or else one in other letters, whatever the server.
pub fn asked_for<'a, T>(tables: &'a [T], name: impl Fn(&T) -> &str, asked: &str) -> Option<&'a T> {
    let spelled = tables.iter().find(|table| name(table) == asked);
    spelled.or_else(|| {
        let mut others = tables.iter();
        others.find(|table| same_in_any_case(name(table), asked))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_other_letters_are_one_table_unless_the_server_says_otherwise() {
        for (setting, one_table) in [
            (Some("0"), false),
            (Some("1"), true),
            (Some("2"), true),
            (None, true),
        ] {
            let names = TableNames::of_setting(setting);
            for (one, other, same) in [
                ("report", "report", true),
                ("Report", "report", one_table),
                ("report", "reports", false),
            ] {
                assert_eq!(names.same(one, other), same, "{setting:?} {one} {other}");
                assert_eq!(names.key(one) == names.key(other), same, "{setting:?}");
            }
        }
    }

    #[test]
    fn a_typed_name_means_the_table_spelled_so_before_any_other() {
        let find = |tables: &[&'static str], asked| asked_for(tables, |name| name, asked).copied();
        assert_eq!(find(&["Report", "report"], "report"), Some("report"));
        assert_eq!(find(&["Report", "report"], "Report"), Some("Report"));
        assert_eq!(find(&["Report"], "REPORT"), Some("Report"));
        assert_eq!(find(&["Report"], "reports"), None);
    }
}
