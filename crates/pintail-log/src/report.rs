//! Failures as reports: a stable code for the remote error tracker, the full
//! story for the local log.
//!
//! A log line is written for the operator reading their own machine's log,
//! so it names the database, the table and the statement shape. Shipped to
//! an error tracker as it stands, that line does two kinds of damage: it
//! carries schema names off the node, and the tracker groups by text, so one
//! cause filed under twenty table names becomes twenty issues.
//!
//! A [`Report`] splits the two. The line still goes to stderr in full. What
//! the sink may forward off the node is only what the report's type allows:
//! a code, an optional coarse kind, a fixed summary, and fields that are
//! numbers, flags, fixed words or hashes. There is no field that takes a
//! runtime string, so a report cannot carry a name by accident.
//!
//! `log_error!` builds an unclassified report from its own format string,
//! so even a call site nobody converted forwards the template (placeholder
//! names, not values) and groups by call site rather than by its values.

use std::{borrow::Cow, time::Duration};

/// A value a report may forward. None of them can hold free text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    /// A count, a size, a duration in a named unit.
    U64(u64),
    /// A signed quantity.
    I64(i64),
    /// A ratio or a rate.
    F64(f64),
    /// A flag.
    Bool(bool),
    /// One word from a fixed vocabulary, chosen in code.
    Word(&'static str),
    /// An identifier, hashed with [`fingerprint`]: equal inputs correlate,
    /// the input itself does not leave.
    Hash(u64),
}

impl std::fmt::Display for Value {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::U64(value) => write!(formatter, "{value}"),
            Self::I64(value) => write!(formatter, "{value}"),
            Self::F64(value) => write!(formatter, "{value}"),
            Self::Bool(value) => write!(formatter, "{value}"),
            Self::Word(value) => formatter.write_str(value),
            Self::Hash(value) => write!(formatter, "{value:016x}"),
        }
    }
}

impl From<u64> for Value {
    fn from(value: u64) -> Self {
        Self::U64(value)
    }
}

impl From<usize> for Value {
    fn from(value: usize) -> Self {
        Self::U64(u64::try_from(value).unwrap_or(u64::MAX))
    }
}

impl From<u32> for Value {
    fn from(value: u32) -> Self {
        Self::U64(u64::from(value))
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::I64(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::F64(value)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<&'static str> for Value {
    fn from(value: &'static str) -> Self {
        Self::Word(value)
    }
}

impl From<Duration> for Value {
    /// Milliseconds: name the field `..._ms`.
    fn from(value: Duration) -> Self {
        Self::U64(u64::try_from(value.as_millis()).unwrap_or(u64::MAX))
    }
}

/// A 64-bit FNV-1a hash of `text`.
///
/// Stable across processes, builds and releases, unlike the standard
/// library's hasher, so the same statement shape or database id hashes the
/// same on every node and in every version.
#[must_use]
pub fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Typed diagnostics a failure carries beside its code, such as the timings
/// of a timeout or the attempts behind a recovery.
///
/// Implemented by a plain struct of numbers and flags; [`Report::context`]
/// takes its fields.
pub trait Context {
    /// The fields to forward, in order.
    fn fields(&self) -> Vec<(&'static str, Value)>;
}

/// The kind [`Report::recovered`] files under.
const RECOVERED: &str = "recovered";

/// The kind of [`Report::caught_up`].
const CAUGHT_UP: &str = "caught_up";

/// The kind of [`Report::abandoned`].
const ABANDONED: &str = "abandoned";

/// The kind of [`Report::escalated`].
const ESCALATED: &str = "outage";

/// The kind of a report about a job that panicked ([`Report::of_a_panic`]).
const PANICKED: &str = "panicked";

/// The fields that name what a failure struck rather than what it was.
const RESOURCE_FIELDS: [&str; 2] = ["database", "table"];

/// One reported failure or notable event. See the module documentation.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    level: u8,
    code: Cow<'static, str>,
    kind: Option<&'static str>,
    summary: &'static str,
    module: &'static str,
    classified: bool,
    awaits_end: bool,
    fields: Vec<(&'static str, Value)>,
}

impl Report {
    /// A report with a stable code such as `wire.query_failed`.
    ///
    /// `summary` is a fixed sentence that says what the code means; it is
    /// forwarded, so it holds no values.
    #[must_use]
    pub const fn new(level: u8, code: &'static str, summary: &'static str) -> Self {
        Self {
            level,
            code: Cow::Borrowed(code),
            kind: None,
            summary,
            module: "",
            classified: true,
            awaits_end: false,
            fields: Vec::new(),
        }
    }

    /// A report whose code is chosen at run time from code-defined
    /// vocabulary, such as a control-plane event kind. Never pass data.
    #[must_use]
    pub fn with_code(level: u8, code: String, summary: &'static str) -> Self {
        Self {
            code: Cow::Owned(code),
            ..Self::new(level, "", summary)
        }
    }

    /// What `log_error!` builds: its format string as the summary, grouped
    /// by the call site that wrote it.
    #[must_use]
    pub const fn unclassified(template: &'static str, module: &'static str) -> Self {
        Self {
            level: crate::ERROR,
            code: Cow::Borrowed("unclassified"),
            kind: None,
            summary: template,
            module,
            classified: false,
            awaits_end: false,
            fields: Vec::new(),
        }
    }

    /// A failure that ended: `code` recovered after `after`.
    ///
    /// Info level, kind `recovered`, the duration as `after_ms`. It groups
    /// apart from the failure itself, so a tracker shows how often a cause
    /// heals beside how often it strikes.
    #[must_use]
    pub fn recovered(code: &'static str, after: Duration) -> Self {
        Self::new(crate::INFO, code, "recovered")
            .kind(RECOVERED)
            .field("after_ms", after)
    }

    /// A failure of `code` that has lasted past its limit: an error, kind
    /// `outage`, sent once however many retries follow.
    #[must_use]
    pub const fn escalated(code: &'static str, summary: &'static str) -> Self {
        Self::new(crate::ERROR, code, summary)
            .kind(ESCALATED)
            .awaiting_end()
    }

    /// The last word on a failure whose recovery left work behind: `code`
    /// has now caught up. Info level, kind `caught_up`.
    #[must_use]
    pub const fn caught_up(code: &'static str) -> Self {
        Self::new(crate::INFO, code, "caught up after an outage").kind(CAUGHT_UP)
    }

    /// The last word on a failure nobody will see the end of: what `code`
    /// struck was removed or changed meanwhile. Info level, kind `abandoned`.
    #[must_use]
    pub const fn abandoned(code: &'static str) -> Self {
        Self::new(crate::INFO, code, "no longer followed").kind(ABANDONED)
    }

    /// Marks a failure as the work of a panic, which has been reported by
    /// itself, with its stack. What this adds is which resource it struck.
    #[must_use]
    pub const fn of_a_panic(self) -> Self {
        self.kind(PANICKED)
    }

    /// Whether this is about a panic that was reported by itself
    /// ([`Self::of_a_panic`]). A job that panics is tried again, and is news
    /// once and not on every attempt.
    #[must_use]
    pub fn is_of_a_panic(&self) -> bool {
        self.kind == Some(PANICKED)
    }

    /// Marks an incident whose end will be reported under the same code and
    /// resource: a sink that passes this on must pass that on too. Most
    /// failures have no such end and are not marked.
    #[must_use]
    pub const fn awaiting_end(mut self) -> Self {
        self.awaits_end = true;
        self
    }

    /// Whether a later report ends this incident ([`Self::awaiting_end`]).
    #[must_use]
    pub const fn awaits_end(&self) -> bool {
        self.awaits_end
    }

    /// Sets a coarse kind that splits one code into a few issues, such as
    /// the class of error behind a failed statement.
    #[must_use]
    pub const fn kind(mut self, kind: &'static str) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Records the module that raised it; [`crate::report!`] fills it in.
    #[must_use]
    pub const fn module(mut self, module: &'static str) -> Self {
        self.module = module;
        self
    }

    /// Adds one field.
    #[must_use]
    pub fn field(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        self.fields.push((name, value.into()));
        self
    }

    /// Adds an identifier as its [`fingerprint`], never as itself.
    ///
    /// The names `database` and `table` say what the failure struck
    /// ([`Self::resource`]): the database's id, and the source table's name.
    #[must_use]
    pub fn hashed(mut self, name: &'static str, identifier: &str) -> Self {
        self.fields
            .push((name, Value::Hash(fingerprint(identifier))));
        self
    }

    /// Adds every field of a typed context.
    #[must_use]
    pub fn context(mut self, context: &dyn Context) -> Self {
        self.fields.extend(context.fields());
        self
    }

    /// Writes `message` to the local log at the report's level, and hands the
    /// report to the sink beside it. `message` is the full local line; it is
    /// never forwarded by the reporting path.
    pub fn emit(&self, message: &str) {
        if crate::enabled(self.level) {
            crate::emit_line(self.level, message, Some(self));
        }
    }

    /// The level: [`crate::ERROR`], [`crate::WARN`] or [`crate::INFO`].
    #[must_use]
    pub const fn level(&self) -> u8 {
        self.level
    }

    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The coarse kind, if any.
    #[must_use]
    pub const fn kind_name(&self) -> Option<&'static str> {
        self.kind
    }

    /// The fixed summary (for an unclassified report, its format string).
    #[must_use]
    pub const fn summary(&self) -> &'static str {
        self.summary
    }

    /// The module that raised it, when known.
    #[must_use]
    pub const fn module_name(&self) -> &'static str {
        self.module
    }

    /// The fields, in the order they were added.
    #[must_use]
    pub fn fields(&self) -> &[(&'static str, Value)] {
        &self.fields
    }

    /// The hashed database, and table, this report names as affected.
    ///
    /// Not part of [`Self::grouping`]: one cause stays one issue wherever it
    /// strikes. A sink that holds back repeats does so per resource, so one
    /// database's failure cannot hide another's.
    #[must_use]
    pub fn resource(&self) -> Vec<(&'static str, u64)> {
        self.fields
            .iter()
            .filter_map(|(name, value)| match value {
                Value::Hash(hash) if RESOURCE_FIELDS.contains(name) => Some((*name, *hash)),
                _ => None,
            })
            .collect()
    }

    /// Whether this reports the end of a failure ([`Self::recovered`]), of
    /// what the failure left behind ([`Self::caught_up`]), or of following it
    /// ([`Self::abandoned`]).
    #[must_use]
    pub fn is_recovery(&self) -> bool {
        matches!(self.kind, Some(RECOVERED | CAUGHT_UP | ABANDONED))
    }

    /// Whether this reports a failure that has lasted past its limit. It is
    /// said once per failure, so a sink that drops it hears nothing more
    /// until the end.
    #[must_use]
    pub fn is_escalation(&self) -> bool {
        self.kind == Some(ESCALATED)
    }

    /// What groups this report with others of the same cause: the code and
    /// kind, or for an unclassified report its call site.
    #[must_use]
    pub fn grouping(&self) -> Vec<String> {
        let mut grouping = vec![self.code.to_string()];
        if self.classified {
            grouping.extend(self.kind.map(str::to_owned));
        } else {
            grouping.push(self.module.to_owned());
            grouping.push(self.summary.to_owned());
        }
        grouping
    }

    /// Everything about this report that may leave the node, as text. The
    /// sink sends no more than this, so a test that finds no identifier here
    /// has checked the forwarded payload.
    #[must_use]
    pub fn forwarded_text(&self) -> String {
        use std::fmt::Write as _;
        let mut text = format!(
            "{} {} {} {}",
            self.code,
            self.kind.unwrap_or("-"),
            if self.module.is_empty() {
                "-"
            } else {
                self.module
            },
            self.summary
        );
        for (name, value) in &self.fields {
            let _ = write!(text, " {name}={value}");
        }
        text
    }
}

/// Reports a failure under a stable code, logging the full line locally.
///
/// `report!(ERROR, "schema.quarantine", "table quarantined db={id} table={name}: {reason}")`
/// writes the formatted line to the local log, and hands the sink the code
/// and the format string, never the values.
///
/// A failure of one database or table names it before the template, and the
/// report carries its hash:
/// `report!(ERROR, "schema.quarantine", database = id, table = name; "table ...")`.
/// For a kind or other fields, build a [`Report`] and call [`Report::emit`].
#[macro_export]
macro_rules! report {
    ($level:expr, $code:literal, $template:literal $($rest:tt)*) => {
        if $crate::enabled($level) {
            $crate::Report::new($level, $code, $template)
                .module(module_path!())
                .emit(&format!($template $($rest)*));
        }
    };
    ($level:expr, $code:literal, $($name:ident = $identifier:expr),+; $template:literal $($rest:tt)*) => {
        if $crate::enabled($level) {
            $crate::Report::new($level, $code, $template)
                .module(module_path!())
                $(.hashed(stringify!($name), $identifier))+
                .emit(&format!($template $($rest)*));
        }
    };
}

#[cfg(test)]
mod tests {
    use super::{Context, Report, Value, fingerprint};
    use std::time::Duration;

    struct Timings {
        waited: Duration,
        rows: u64,
    }

    impl Context for Timings {
        fn fields(&self) -> Vec<(&'static str, Value)> {
            vec![
                ("waited_ms", self.waited.into()),
                ("rows", self.rows.into()),
            ]
        }
    }

    #[test]
    fn fingerprints_are_stable_and_distinct() {
        // Pinned: a change here regroups every issue already filed.
        assert_eq!(fingerprint(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fingerprint("a"), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(fingerprint("orders"), fingerprint("widgets"));
    }

    #[test]
    fn grouping_is_the_code_and_kind_not_the_values() {
        let one = Report::new(crate::ERROR, "wire.query_failed", "a statement failed")
            .kind("internal")
            .hashed("statement", "SELECT a FROM orders WHERE id = ?");
        let two = Report::new(crate::ERROR, "wire.query_failed", "a statement failed")
            .kind("internal")
            .hashed("statement", "SELECT b FROM widgets");
        assert_eq!(one.grouping(), two.grouping());
        assert_eq!(one.grouping(), ["wire.query_failed", "internal"]);
    }

    #[test]
    fn an_unclassified_report_groups_by_its_call_site() {
        let report = Report::unclassified("cascade db={} failed: {error}", "pintail_poll::cascade");
        assert_eq!(
            report.grouping(),
            [
                "unclassified",
                "pintail_poll::cascade",
                "cascade db={} failed: {error}"
            ]
        );
    }

    #[test]
    fn a_resource_is_hashed_and_apart_from_the_grouping() {
        let report = Report::new(crate::ERROR, "schema.quarantine", "quarantined")
            .hashed("statement", "ALTER TABLE orders")
            .hashed("database", "db_one")
            .hashed("table", "orders");
        assert_eq!(
            report.resource(),
            [
                ("database", fingerprint("db_one")),
                ("table", fingerprint("orders"))
            ]
        );
        assert_eq!(report.grouping(), ["schema.quarantine"]);
        assert!(!report.forwarded_text().contains("orders"));
        // A count that happens to share the name is not a resource.
        let counted = Report::new(crate::ERROR, "a.b", "c").field("table", 3_u64);
        assert!(counted.resource().is_empty());
    }

    #[test]
    fn context_and_recovery_carry_only_numbers() {
        let report =
            Report::new(crate::WARN, "wire.timeout", "a statement timed out").context(&Timings {
                waited: Duration::from_millis(1500),
                rows: 7,
            });
        assert_eq!(
            report.forwarded_text(),
            "wire.timeout - - a statement timed out waited_ms=1500 rows=7"
        );
        let recovered = Report::recovered("cdc.reconnect", Duration::from_secs(42));
        assert_eq!(recovered.level(), crate::INFO);
        assert_eq!(recovered.grouping(), ["cdc.reconnect", "recovered"]);
        assert_eq!(recovered.fields(), [("after_ms", Value::U64(42_000))]);
    }
}
