use std::{collections::BTreeMap, fmt::Write as _, str::FromStr};

use mysql_async::Sid;

use crate::CdcError;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MysqlGtidSet {
    entries: BTreeMap<String, Vec<(u64, u64)>>,
}

impl MysqlGtidSet {
    pub(crate) fn parse(value: &str) -> Result<Self, CdcError> {
        let mut set = Self::default();
        for raw_sid in value
            .split(',')
            .map(str::trim)
            .filter(|sid| !sid.is_empty())
        {
            let mut parts = raw_sid.split(':');
            let uuid = parts
                .next()
                .ok_or_else(|| CdcError::InvalidCheckpoint("GTID SID is empty".to_owned()))?;
            // The server lists all of one UUID in one entry, a tag before the
            // intervals it counts: `uuid:1-9:blue:1-3:red:1`. No tag begins
            // with a digit.
            let mut key = uuid.to_owned();
            let mut without_intervals = true;
            for part in parts.map(str::trim) {
                if part.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    let (start, end) = parse_interval(part)?;
                    set.insert_interval(&key, start, end);
                    without_intervals = false;
                } else if part.is_empty() || (without_intervals && key.len() > uuid.len()) {
                    without_intervals = true;
                    break;
                } else {
                    key = format!("{uuid}:{part}");
                    without_intervals = true;
                }
            }
            if without_intervals {
                return Err(CdcError::InvalidCheckpoint(format!(
                    "GTID SID has no intervals: {raw_sid}"
                )));
            }
        }
        Ok(set)
    }

    /// The set in what a server says its sessions hold: `uuid:13#25:12#23`,
    /// each number with the session's, and the next UUID - of a tag, or of
    /// another server - right behind that with nothing in between.
    pub(crate) fn parse_owned(value: &str) -> Self {
        const UUID: usize = 36;
        let mut set = Self::default();
        let mut uuid = String::new();
        let mut key = String::new();
        for part in value.split([':', ',']).map(str::trim) {
            let begins = part.len().checked_sub(UUID).filter(|at| {
                part.get(*at..).is_some_and(|name| {
                    name.bytes().enumerate().all(|(at, byte)| match at {
                        8 | 13 | 18 | 23 => byte == b'-',
                        _ => byte.is_ascii_hexdigit(),
                    })
                })
            });
            let held = &part[..begins.unwrap_or(part.len())];
            if let Some((number, _)) = held.split_once('#') {
                if let Ok(number) = number.parse::<u64>()
                    && !key.is_empty()
                {
                    set.insert_interval(&key, number, number);
                }
            } else if !held.is_empty() && !uuid.is_empty() {
                key = format!("{uuid}:{held}");
            }
            if let Some(at) = begins {
                part[at..].clone_into(&mut uuid);
                key.clone_from(&uuid);
            }
        }
        set
    }

    pub(crate) fn add_event(
        &mut self,
        sid: [u8; 16],
        tag: Option<&str>,
        sequence: u64,
    ) -> Result<(), CdcError> {
        if sequence == 0 {
            return Err(CdcError::Decode(
                "GTID sequence zero is not a valid committed transaction".to_owned(),
            ));
        }
        self.insert_interval(&key_of(sid, tag), sequence, sequence);
        Ok(())
    }

    /// Whether the set names this transaction.
    pub(crate) fn contains(&self, sid: [u8; 16], tag: Option<&str>, sequence: u64) -> bool {
        let mut key = format_uuid(sid);
        if let Some(tag) = tag {
            write!(key, ":{tag}").expect("writing to a string cannot fail");
        }
        self.entries.get(&key).is_some_and(|intervals| {
            intervals
                .iter()
                .any(|&(start, end)| (start..=end).contains(&sequence))
        })
    }

    pub(crate) fn to_sids(&self) -> Result<Vec<Sid<'static>>, CdcError> {
        self.entries
            .iter()
            .map(|(key, intervals)| {
                let value = format_entry(key, intervals);
                Sid::from_str(&value).map_err(|error| {
                    CdcError::InvalidCheckpoint(format!("cannot encode GTID SID {value}: {error}"))
                })
            })
            .collect()
    }

    /// How many transactions `self` names that `applied` does not.
    pub(crate) fn missing_from(&self, applied: &Self) -> u64 {
        self.entries
            .iter()
            .map(|(key, wanted)| {
                let held = applied.entries.get(key).map_or(&[][..], Vec::as_slice);
                wanted
                    .iter()
                    .map(|&(start, end)| {
                        let covered = held
                            .iter()
                            .filter(|&&(from, to)| from <= end && to >= start)
                            .map(|&(from, to)| to.min(end) - from.max(start) + 1)
                            .sum::<u64>();
                        end - start + 1 - covered
                    })
                    .fold(0, u64::saturating_add)
            })
            .fold(0, u64::saturating_add)
    }

    /// The transactions of this set that `other` does not name.
    pub(crate) fn minus(&self, other: &Self) -> Self {
        let mut left = Self::default();
        for (key, intervals) in &self.entries {
            let taken = other.entries.get(key).map_or(&[][..], Vec::as_slice);
            for &(start, end) in intervals {
                let mut from = start;
                for &(first, last) in taken {
                    if last < from || first > end {
                        continue;
                    }
                    if first > from {
                        left.insert_interval(key, from, first - 1);
                    }
                    from = last.saturating_add(1);
                }
                if from <= end {
                    left.insert_interval(key, from, end);
                }
            }
        }
        left
    }

    /// These and those of `other`.
    pub(crate) fn and(&self, other: &Self) -> Self {
        let mut all = self.clone();
        for (key, intervals) in &other.entries {
            for (start, end) in intervals {
                all.insert_interval(key, *start, *end);
            }
        }
        all
    }

    /// The transactions the server called `uuid` numbered, under any tag
    /// when `own`, or those every other server did.
    pub(crate) fn numbered_by(&self, uuid: &str, own: bool) -> Self {
        let of = |key: &str| {
            key.split(':')
                .next()
                .unwrap_or(key)
                .eq_ignore_ascii_case(uuid)
        };
        Self {
            entries: self
                .entries
                .iter()
                .filter(|(key, _)| of(key) == own)
                .map(|(key, intervals)| (key.clone(), intervals.clone()))
                .collect(),
        }
    }

    /// The servers that numbered its transactions.
    pub(crate) fn servers(&self) -> Vec<&str> {
        let mut servers = self
            .entries
            .keys()
            .filter_map(|key| key.split(':').next())
            .collect::<Vec<_>>();
        servers.dedup();
        servers
    }

    /// Whether both sets name the same transactions of one server and tag.
    pub(crate) fn agrees_on(&self, other: &Self, sid: [u8; 16], tag: Option<&str>) -> bool {
        let key = key_of(sid, tag);
        self.entries.get(&key) == other.entries.get(&key)
    }

    /// Forgets the transactions of one server and tag; whether it named any.
    pub(crate) fn forget(&mut self, sid: [u8; 16], tag: Option<&str>) -> bool {
        self.entries.remove(&key_of(sid, tag)).is_some()
    }

    /// The highest number the set names, of any server and tag.
    pub(crate) fn highest(&self) -> u64 {
        self.entries
            .values()
            .filter_map(|intervals| intervals.last())
            .map(|&(_, end)| end)
            .max()
            .unwrap_or(0)
    }

    /// How many transactions the set names.
    pub(crate) fn len(&self) -> u64 {
        self.missing_from(&Self::default())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn insert_interval(&mut self, key: &str, start: u64, end: u64) {
        let intervals = self.entries.entry(key.to_owned()).or_default();
        intervals.push((start, end));
        intervals.sort_unstable();
        let mut merged = Vec::<(u64, u64)>::with_capacity(intervals.len());
        for (start, end) in intervals.drain(..) {
            if let Some((_, previous_end)) = merged.last_mut()
                && start <= previous_end.saturating_add(1)
            {
                *previous_end = (*previous_end).max(end);
            } else {
                merged.push((start, end));
            }
        }
        *intervals = merged;
    }
}

impl std::fmt::Display for MysqlGtidSet {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, (key, intervals)) in self.entries.iter().enumerate() {
            if index > 0 {
                formatter.write_str(",")?;
            }
            formatter.write_str(&format_entry(key, intervals))?;
        }
        Ok(())
    }
}

/// What a server's transactions, or those it gave one tag, are listed under.
fn key_of(sid: [u8; 16], tag: Option<&str>) -> String {
    let mut key = format_uuid(sid);
    if let Some(tag) = tag {
        write!(key, ":{tag}").expect("writing to a string cannot fail");
    }
    key
}

fn parse_interval(value: &str) -> Result<(u64, u64), CdcError> {
    let (start, end) = value
        .split_once('-')
        .map_or((value, value), |(start, end)| (start, end));
    let start = start.parse::<u64>().map_err(|error| {
        CdcError::InvalidCheckpoint(format!("invalid GTID interval {value}: {error}"))
    })?;
    let end = end.parse::<u64>().map_err(|error| {
        CdcError::InvalidCheckpoint(format!("invalid GTID interval {value}: {error}"))
    })?;
    if start == 0 || end < start {
        return Err(CdcError::InvalidCheckpoint(format!(
            "invalid GTID interval {value}"
        )));
    }
    Ok((start, end))
}

fn format_entry(key: &str, intervals: &[(u64, u64)]) -> String {
    let mut value = key.to_owned();
    for (start, end) in intervals {
        write!(value, ":{start}").expect("writing to a string cannot fail");
        if end != start {
            write!(value, "-{end}").expect("writing to a string cannot fail");
        }
    }
    value
}

pub(crate) fn format_uuid(bytes: [u8; 16]) -> String {
    let mut output = String::with_capacity(36);
    for (index, byte) in bytes.into_iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            output.push('-');
        }
        write!(output, "{byte:02x}").expect("writing to a string cannot fail");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::MysqlGtidSet;

    #[test]
    fn reads_what_the_sessions_of_a_server_hold() {
        const A: &str = "9e6f705a-ff8d-11f1-af92-769d7a552d1a";
        const B: &str = "8c520edc-ff8d-11f1-93fa-c68cebd6484b";
        for (said, set) in [
            (String::new(), String::new()),
            (format!("{A}:9#17"), format!("{A}:9")),
            (
                format!("{A}:13#25:12#23:11#24:10#22:9#17{A}:tag1:1#30{B}:4#5"),
                format!("{A}:9-13:tag1:1,{B}:4"),
            ),
            (format!("{A}:9#17,{B}:4#5"), format!("{A}:9,{B}:4")),
        ] {
            let expected = MysqlGtidSet::parse(&set).expect("a set");
            assert_eq!(MysqlGtidSet::parse_owned(&said), expected, "{said}");
        }
        assert!(MysqlGtidSet::parse_owned("something: else#").is_empty());
    }

    #[test]
    fn parses_merges_and_encodes_mysql_gtid_sets() {
        let mut set = MysqlGtidSet::parse(
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-3:5,\
             bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb:blue:7",
        )
        .expect("parse GTID set");
        set.add_event([0xaa; 16], None, 4).expect("merge event");
        set.add_event([0xaa; 16], None, 5).expect("existing event");
        assert_eq!(
            set.to_string(),
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-5,\
             bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb:blue:7"
        );
        assert_eq!(set.to_sids().expect("wire SIDs").len(), 2);
    }

    #[test]
    fn reads_every_tag_of_one_server_from_its_one_entry() {
        let uuid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let mut set = MysqlGtidSet::parse(&format!("{uuid}:1-8:11:blue:1:red:1-3:5")).expect("set");
        assert_eq!(
            set.to_string(),
            format!("{uuid}:1-8:11,{uuid}:blue:1,{uuid}:red:1-3:5")
        );
        assert_eq!(set.len(), 9 + 1 + 4);
        assert!(set.contains([0xaa; 16], Some("red"), 5));
        assert!(!set.contains([0xaa; 16], Some("blue"), 2));
        set.add_event([0xaa; 16], Some("blue"), 2).expect("event");
        assert_eq!(
            MysqlGtidSet::parse(&set.to_string()).expect("what is stored"),
            set
        );
        assert_eq!(set.to_sids().expect("wire SIDs").len(), 3);
        for broken in [
            uuid.to_owned(),
            format!("{uuid}:blue"),
            format!("{uuid}:1-3:blue"),
            format!("{uuid}:blue:red:1"),
            format!("{uuid}:1-3:"),
        ] {
            MysqlGtidSet::parse(&broken).expect_err(&broken);
        }
    }

    #[test]
    fn takes_one_set_from_another() {
        let a = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let b = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let set = |text: String| MysqlGtidSet::parse(&text).expect("set");
        let held = set(format!("{a}:1-10:20-30:red:1-3,{b}:1-5"));
        for (taken, left) in [
            (String::new(), held.to_string()),
            (held.to_string(), String::new()),
            (
                format!("{a}:3-4:9-21:30-40:red:2,{b}:1-9"),
                format!("{a}:1-2:5-8:22-29,{a}:red:1:3"),
            ),
        ] {
            let taken = set(taken);
            let rest = held.minus(&taken);
            assert_eq!(rest.to_string(), left);
            assert_eq!(rest.len(), held.missing_from(&taken));
        }
        assert_eq!(held.numbered_by(&b.to_uppercase(), true).len(), 5);
        assert_eq!(held.numbered_by(b, false).len(), 24);
        assert!(held.agrees_on(&set(format!("{a}:red:1-3")), [0xaa; 16], Some("red")));
        assert!(!held.agrees_on(&set(format!("{a}:red:1-3")), [0xaa; 16], None));
    }

    #[test]
    fn counts_the_transactions_a_replica_has_not_applied() {
        let source = MysqlGtidSet::parse(
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-100,\n\
             bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb:5-7",
        )
        .expect("parse GTID set");
        let applied = MysqlGtidSet::parse("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1-40:50-60:90-200")
            .expect("parse GTID set");
        // 41-49, 61-89, and all three of the other server's.
        assert_eq!(source.missing_from(&applied), 9 + 29 + 3);
        assert_eq!(source.missing_from(&source), 0);
        assert_eq!(MysqlGtidSet::default().missing_from(&applied), 0);
    }
}
