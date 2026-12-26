//! What binding and planning a statement may take. One rule holds for every
//! statement, whatever it is made of: the process lives, and the statement
//! ends within its memory and its time. And one for every stop: nothing of
//! it is left behind.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::common;

use common::{DATABASE, Replica, row};
use pintail_exec::{ExecError, ExecutionCancellation, MemoryScope, plan_within};
use pintail_sql::planning::{check, checks_outside, largest_step, stopping_at};
use pintail_wire::{QueryError, ReplicaEngine};

const MB: usize = 1 << 20;

fn replica() -> Replica {
    let replica = Replica::seed();
    for (table, rows) in [("a", 6_u64), ("b", 3)] {
        replica
            .writer(table)
            .ingest(
                (1..=rows)
                    .map(|id| {
                        row(
                            id,
                            ["one", "two", "three"]
                                [usize::from(id % 3 == 1) + 2 * usize::from(id % 3 == 2)],
                            1,
                            false,
                        )
                    })
                    .collect(),
            )
            .expect("rows");
    }
    replica
}

/// The answer to `sql`, or its error, as text.
fn answer(engine: &ReplicaEngine, sql: &str) -> Result<String, QueryError> {
    let output = engine.execute(DATABASE, sql, 10_000)?;
    let names = output.fields.iter().map(|field| field.name.as_str());
    Ok(format!(
        "{:?} {:?}",
        names.collect::<Vec<_>>(),
        output.rows.iter().collect::<Vec<_>>()
    ))
}

/// `sql` as a statement nobody has asked before, so that no plan is kept of
/// it: they are kept for the whole process.
fn unseen(sql: &str) -> String {
    static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{sql} /* {number} */")
}

/// Runs `work` on a stack as large as the server gives a statement.
fn on_a_large_stack<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(pintail_exec::STATEMENT_STACK_BYTES)
            .spawn_scoped(scope, work)
            .expect("thread")
            .join()
            .expect("no panic")
    })
}

fn repeat(count: usize, separator: &str, part: impl Fn(usize) -> String) -> String {
    (0..count).map(part).collect::<Vec<_>>().join(separator)
}

/// `count` steps that each read the one before twice.
fn doubling(first: &str, count: usize) -> String {
    let steps = repeat(count, "", |id| {
        format!(
            ", c{} AS (SELECT x.id, y.body FROM c{id} x JOIN c{id} y ON x.id = y.id)",
            id + 1
        )
    });
    format!("WITH c0 AS ({first}){steps}")
}

/// Statements that between them go through every part of binding and
/// planning that keeps something for a while.
const ORDINARY: &[&str] = &[
    "SELECT id, body FROM a WHERE id > 2 ORDER BY id DESC LIMIT 3",
    "SELECT body, COUNT(*), GROUP_CONCAT(id ORDER BY id SEPARATOR '-') FROM a GROUP BY body WITH ROLLUP",
    "WITH c AS (SELECT id, body FROM a WHERE id < 5) SELECT x.id, y.body FROM c x LEFT JOIN c y ON y.id = x.id + 1 ORDER BY x.id",
    "SELECT id FROM a WHERE id NOT IN (SELECT b.id FROM b WHERE b.body = a.body) ORDER BY id",
    "SELECT id, (SELECT MAX(b.id) FROM b WHERE b.id <= a.id) AS m FROM a ORDER BY id",
    "SELECT id, (SELECT b.body FROM b WHERE b.id >= a.id ORDER BY b.id LIMIT 1) AS m FROM a ORDER BY id",
    "SELECT a.id, d.n FROM a, LATERAL (SELECT COUNT(*) AS n FROM b WHERE b.id < a.id) d ORDER BY a.id",
    "SELECT id, ROW_NUMBER() OVER (PARTITION BY body ORDER BY id) AS r, LAG(id, 1, 0) OVER (ORDER BY id) AS l FROM a ORDER BY id",
    "SELECT id FROM a UNION SELECT id + 1 FROM b EXCEPT SELECT 2 ORDER BY id",
    "WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 5) SELECT SUM(n) FROM r",
    "SELECT CASE body WHEN 'one' THEN 1 WHEN 'two' THEN 2 ELSE id / 0 END AS c, (id, body) IN ((1, 'two'), (3, 'one')) AS p FROM a ORDER BY id",
    "SELECT j.v FROM a, JSON_TABLE(CONCAT('[', a.id, ']'), '$[*]' COLUMNS (v INT PATH '$')) j ORDER BY j.v",
    "SELECT a.id FROM a WHERE EXISTS (SELECT 1 FROM b WHERE b.id = a.id AND b.body IN (SELECT body FROM a)) ORDER BY 1",
    "SELECT CAST('2024-02-30' AS DATE) AS d, CAST('12x' AS SIGNED) AS n, DATABASE() AS b",
];

/// A stop at any check there is, in every kind of statement, is an error of
/// that statement and of no other: what runs next on the same thread and
/// engine answers as before, and other threads do.
#[test]
fn a_stop_anywhere_leaves_nothing_behind() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine();
        let explained = ORDINARY.iter().map(|sql| format!("EXPLAIN {sql}"));
        let statements = ORDINARY
            .iter()
            .map(ToString::to_string)
            .chain(explained)
            .collect::<Vec<_>>();
        let state = || {
            (
                pintail_sql::session_parse_mode(),
                pintail_sql::session_select_limit(),
                pintail_exec::session_time_zone_key(),
                pintail_exec::session_group_concat_max_len(),
                pintail_exec::shared_memory_budget().used(),
            )
        };
        let expected = statements
            .iter()
            .map(|sql| answer(&engine, sql).unwrap_or_else(|error| panic!("{sql}: {error}")))
            .collect::<Vec<_>>();
        let before = state();
        let (mut stops, mut finished) = (0, 0);
        for (index, sql) in statements.iter().enumerate() {
            let (whole, checks) = stopping_at(u32::MAX, || answer(&engine, &unseen(sql)));
            assert_eq!(whole.expect(sql), expected[index], "{sql}");
            assert!(checks > 0, "{sql} is not looked at");
            println!("{checks} checks: {sql}");
            for at in 1..=checks {
                let asked = unseen(sql);
                let (stopped, _) = stopping_at(at, || answer(&engine, &asked));
                match stopped {
                    // What was stopped was only tried, to classify the
                    // statement or to answer a subquery faster.
                    Ok(answered) => {
                        finished += 1;
                        assert_eq!(answered, expected[index], "stopped at {at}: {sql}");
                    }
                    Err(QueryError::Interrupted) => stops += 1,
                    Err(other) => panic!("stopped at {at}: {sql}: {other}"),
                }
                assert_eq!(state(), before, "stopped at {at}: {sql}");
                // The same statement, and another one.
                assert_eq!(answer(&engine, &asked).expect(sql), expected[index]);
                let other = usize::try_from(at).expect("small") % statements.len();
                assert_eq!(
                    answer(&engine, &unseen(&statements[other])).expect("another"),
                    expected[other],
                    "after a stop at {at}: {sql}"
                );
            }
            std::thread::scope(|scope| {
                for (sql, expected) in statements.iter().zip(&expected) {
                    let engine = &engine;
                    scope.spawn(move || assert_eq!(&answer(engine, sql).expect(sql), expected));
                }
            });
        }
        assert!(
            stops > 500 && finished > 0,
            "{stops} stops, {finished} finished"
        );
    });
}

/// What each of these was found to take without a limit: gigabytes, or
/// time without end.
#[allow(clippy::too_many_lines)] // a list
fn shapes() -> Vec<(&'static str, String)> {
    let text = "x".repeat(MB);
    let list = repeat(20_000, ",", |id| id.to_string());
    let plain = "SELECT id, body FROM a";
    let keys = "id, body, id+1, id+2, id+3, id+4, id+5, id+6, id+7";
    let rollups = (1..7).fold(
        format!("SELECT id, body FROM a GROUP BY {keys} WITH ROLLUP"),
        |inner, level| {
            format!("SELECT id, body FROM ({inner}) d{level} GROUP BY {keys} WITH ROLLUP")
        },
    );
    let not_in = (0..14).rev().fold(
        "SELECT p14.id FROM a p14 WHERE p14.body = p13.body".to_owned(),
        |inner, level| {
            let own = if level == 0 {
                String::new()
            } else {
                format!("p{level}.body = p{}.body AND ", level - 1)
            };
            format!("SELECT p{level}.id FROM a p{level} WHERE {own}p{level}.id NOT IN ({inner})")
        },
    );
    let exists = (0..22).fold(plain.to_owned(), |inner, _| {
        format!("SELECT id FROM a WHERE EXISTS ({inner})")
    });
    let whens = repeat(10, "", |id| format!(" WHEN {id} THEN {}", id + 1));
    let cases = (0..9).fold("id".to_owned(), |inner, _| {
        format!("CASE ({inner}){whens} ELSE 0 END")
    });
    let united = repeat(40, "", |id| {
        format!(
            ", c{} AS (SELECT id FROM c{id} UNION ALL SELECT id FROM c{id})",
            id + 1
        )
    });
    let through_in = repeat(24, "", |id| {
        format!(
            ", c{} AS (SELECT id, body FROM c{id} WHERE id IN (SELECT id FROM c{id}))",
            id + 1
        )
    });
    let readers = repeat(2_000, " UNION ALL ", |_| "SELECT id FROM c".to_owned());
    let separated =
        format!("SELECT id, GROUP_CONCAT(body SEPARATOR '{text}') AS body FROM a GROUP BY id");
    let document = format!(
        "SELECT j.id, 'b' AS body FROM JSON_TABLE('[{{\"id\": 1, \"n\": \"{text}\"}}]', '$[*]' \
         COLUMNS (id INT PATH '$.id')) j"
    );
    let double = doubling(plain, 40);
    let joined = format!(
        "w0 AS (SELECT id FROM a WHERE id = 1){}",
        repeat(7, "", |id| format!(
            ", w{} AS (SELECT x.id FROM w{id} x JOIN w{id} y ON x.id = y.id)",
            id + 1
        ))
    );
    vec![
        ("doubling", format!("{double} SELECT COUNT(*) FROM c40")),
        (
            "lateral",
            format!("{double} SELECT COUNT(*) FROM a p, LATERAL (SELECT id FROM c40) d"),
        ),
        (
            "lifted",
            format!(
                "{double} SELECT (SELECT (SELECT SUM(o.id) FROM c40 LIMIT 1) FROM a p LIMIT 1) FROM a o"
            ),
        ),
        (
            "lifted from EXISTS",
            format!("{double} SELECT EXISTS (SELECT SUM(p.id), (SELECT 1) FROM c40) FROM a p"),
        ),
        (
            "explained",
            format!("EXPLAIN {double} SELECT COUNT(*) FROM c40"),
        ),
        (
            "readers",
            format!("WITH c AS (SELECT id FROM a WHERE id IN ({list})) {readers}"),
        ),
        (
            "text",
            format!(
                "{} SELECT COUNT(*) FROM c16",
                doubling(&format!("SELECT id, '{text}' AS body FROM a"), 16)
            ),
        ),
        (
            "separator",
            format!("{} SELECT COUNT(*) FROM c16", doubling(&separated, 16)),
        ),
        (
            "document",
            format!("{} SELECT COUNT(*) FROM c16", doubling(&document, 16)),
        ),
        ("rollups", rollups),
        (
            "rollup of many keys",
            format!(
                "SELECT COUNT(*) FROM (SELECT 1 FROM a GROUP BY {} WITH ROLLUP) d",
                repeat(3_000, ",", |id| format!("id+{id}"))
            ),
        ),
        // Both sides of a join that is counted, and the member of a recursive
        // table expression in each round, are copies of plans this large.
        (
            "counted join",
            format!("WITH {joined} SELECT COUNT(*) FROM w7 x JOIN w7 y ON x.id = y.id"),
        ),
        (
            "recursive member",
            format!(
                "WITH RECURSIVE {joined}, r (n) AS (SELECT 1 UNION ALL SELECT r.n + 1 FROM r \
                 JOIN w7 x ON x.id = 1 WHERE r.n < 40) SELECT COUNT(*) FROM r"
            ),
        ),
        ("not in", not_in),
        ("exists", exists),
        ("cases", format!("SELECT {cases} FROM a")),
        (
            "compared with JSON",
            format!(
                "WITH c0 AS (SELECT CAST(id AS SIGNED) AS id FROM a){united} SELECT id FROM c40 WHERE id = CAST('1' AS JSON)"
            ),
        ),
        (
            "through IN in LATERAL",
            format!(
                "WITH c0 AS ({plain}){through_in} SELECT COUNT(*) FROM a p, LATERAL (SELECT id FROM c24 WHERE c24.id = p.id) d"
            ),
        ),
        (
            "through IN in a scalar",
            format!(
                "WITH c0 AS ({plain}){through_in} SELECT (SELECT COUNT(*) FROM c24 WHERE c24.id = p.id LIMIT 1) FROM a p"
            ),
        ),
        (
            "rows",
            format!(
                "SELECT id FROM a WHERE (id, '{text}') IN ({})",
                repeat(10_000, ",", |id| format!("({id},'a')"))
            ),
        ),
        (
            "export set",
            format!(
                "SELECT EXPORT_SET(id, '{text}', '{text}', ',', 64) IN ({}) FROM a",
                repeat(200, ",", |id| format!("'{id}'"))
            ),
        ),
    ]
}

/// Checks the one rule on `sql`.
fn ends_within_its_limits(engine: &ReplicaEngine, name: &str, sql: &str) {
    const TIME: Duration = Duration::from_secs(4);
    let cancellation = ExecutionCancellation::new();
    let started = Instant::now();
    cancellation.limit_to(started + TIME);
    let ended = pintail_exec::with_execution_cancellation(cancellation, || {
        engine
            .execute_with_deadline(DATABASE, sql, 1_000_000, Some(started + TIME))
            .map(|_| ())
    });
    let took = started.elapsed();
    let text = ended
        .as_ref()
        .map_or_else(ToString::to_string, |()| "answered".to_owned());
    let held = peak().unwrap_or(0);
    println!(
        "{name}: {took:?} {held} MB {}",
        &text[..text.len().min(120)]
    );
    assert!(took < TIME * 3, "{name} took {took:?}: {text}");
    assert_eq!(pintail_exec::shared_memory_budget().used(), 0, "{name}");
}

/// The most this process has held, in megabytes. The gate runs on Linux,
/// where not finding it is a failure; no other system says it in a file.
fn peak() -> Option<usize> {
    if !cfg!(target_os = "linux") {
        eprintln!("this system does not say what a process has held: not checked");
        return None;
    }
    let status = std::fs::read_to_string("/proc/self/status").expect("the process's status");
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let kilobytes = line
        .and_then(|line| line.split_whitespace().nth(1)?.parse::<usize>().ok())
        .expect("the most it has held");
    Some(kilobytes / 1024)
}

#[test]
fn every_shape_ends_within_its_memory_and_time() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine().with_memory_limit(256 * MB);
        for (name, sql) in shapes() {
            ends_within_its_limits(&engine, name, &sql);
            if let Some(peak) = peak() {
                assert!(peak < 1_200, "{name}: {peak} MB");
            }
        }
        assert!(answer(&engine, ORDINARY[0]).is_ok());
    });
}

/// A small generator of numbers, the same on every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % sides as u64).expect("small")
    }

    /// Mostly few, sometimes many.
    fn width(&mut self) -> usize {
        match self.below(12) {
            0 => 20 + self.below(180),
            1..=3 => 3 + self.below(8),
            _ => 1 + self.below(2),
        }
    }
}

/// An expression over a table `t` with columns `id` and `body`, that nests
/// any construct in any other.
fn expression(dice: &mut Dice, depth: usize) -> String {
    if depth == 0 {
        return ["t.id", "t.body", "1", "'one'", "NULL", "2.5"][dice.below(6)].to_owned();
    }
    let below = depth - 1;
    let one = |dice: &mut Dice| expression(dice, below);
    match dice.below(25) {
        0 => {
            let operator = [" AND ", " OR ", " XOR ", " + ", " - ", " * ", " || "][dice.below(7)];
            let width = dice.width();
            let parts = (0..=width)
                .map(|_| format!("({})", one(dice)))
                .collect::<Vec<_>>();
            parts.join(operator)
        }
        1 => format!("({}) = ({})", one(dice), one(dice)),
        2 => format!(
            "({}) BETWEEN ({}) AND ({})",
            one(dice),
            one(dice),
            one(dice)
        ),
        3 => {
            let whens = (0..dice.width())
                .map(|id| format!("WHEN {id} THEN {}", one(dice)))
                .collect::<Vec<_>>()
                .join(" ");
            format!("CASE ({}) {whens} ELSE {} END", one(dice), one(dice))
        }
        4 => {
            let whens = (0..dice.width())
                .map(|_| format!("WHEN {} THEN {}", one(dice), one(dice)))
                .collect::<Vec<_>>()
                .join(" ");
            format!("CASE {whens} END")
        }
        5 => {
            let items = (0..dice.width()).map(|_| one(dice)).collect::<Vec<_>>();
            format!("({}) IN ({})", one(dice), items.join(", "))
        }
        6 => format!("({}) NOT IN ({})", one(dice), query(dice, below)),
        7 => format!("({}) IN ({})", one(dice), query(dice, below)),
        8 => format!("EXISTS ({})", query(dice, below)),
        9 => format!("({} LIMIT 1)", query(dice, below)),
        10 => {
            let items = (0..dice.width()).map(|_| one(dice)).collect::<Vec<_>>();
            format!("CONCAT({})", items.join(", "))
        }
        11 => format!("COALESCE({}, {}, {})", one(dice), one(dice), one(dice)),
        12 => format!("NULLIF({}, {})", one(dice), one(dice)),
        13 => format!("IF({}, {}, {})", one(dice), one(dice), one(dice)),
        14 => format!("CAST({} AS CHAR)", one(dice)),
        15 => format!(
            "({}, {}) = ({}, {})",
            one(dice),
            one(dice),
            one(dice),
            one(dice)
        ),
        16 => {
            let items = (0..dice.width())
                .map(|_| format!("({}, {})", one(dice), one(dice)))
                .collect::<Vec<_>>();
            format!("({}, {}) IN ({})", one(dice), one(dice), items.join(", "))
        }
        17 => format!("NOT ({})", one(dice)),
        18 => format!("({}) IS NULL", one(dice)),
        19 => format!(
            "SUM({}) OVER (PARTITION BY {} ORDER BY t.id)",
            one(dice),
            one(dice)
        ),
        20 => format!("EXPORT_SET(5, {}, {})", one(dice), one(dice)),
        21 => {
            let items = (0..dice.width()).map(|_| one(dice)).collect::<Vec<_>>();
            format!("INTERVAL({}, {})", one(dice), items.join(", "))
        }
        22 => format!("SUM({}) OVER w", one(dice)),
        // A long text, or many tokens.
        23 if dice.below(4) == 0 => format!("'{}'", "7".repeat(200_000)),
        23 => format!("t.id IN ({})", repeat(5_000, ",", |id| id.to_string())),
        _ => format!("GREATEST({}, {})", one(dice), one(dice)),
    }
}

/// A query of one column `id` over some table `t`, that nests any construct
/// in any other.
fn query(dice: &mut Dice, depth: usize) -> String {
    let table = |dice: &mut Dice, depth: usize| match dice.below(if depth == 0 { 2 } else { 4 }) {
        0 => "a".to_owned(),
        1 => "b".to_owned(),
        _ => format!(
            "(SELECT q.id, q.id AS body FROM ({}) q)",
            query(dice, depth - 1)
        ),
    };
    if depth == 0 {
        return format!("SELECT t.id FROM {} t", table(dice, 0));
    }
    let below = depth - 1;
    match dice.below(12) {
        9 => format!(
            "SELECT COUNT(*) AS id FROM (SELECT {} FROM {} t) t",
            repeat(dice.width(), ", ", |_| "*".to_owned()),
            table(dice, below)
        ),
        10 => format!(
            "SELECT t.id, {} FROM {} t WINDOW w AS (PARTITION BY {})",
            repeat(dice.width(), ", ", |id| format!("COUNT(*) OVER w AS n{id}")),
            table(dice, below),
            expression(dice, below)
        ),
        11 => format!(
            "SELECT {} AS id FROM {} t HAVING {}",
            expression(dice, below),
            table(dice, below),
            repeat(dice.width(), " OR ", |other| format!("id > {other}"))
        ),
        0 => format!(
            "SELECT t.id FROM {} t WHERE {}",
            table(dice, below),
            expression(dice, below)
        ),
        1 => format!(
            "SELECT {} AS id FROM {} t",
            expression(dice, below),
            table(dice, below)
        ),
        2 => format!(
            "SELECT t.id FROM {} t LEFT JOIN {} u ON u.id = t.id AND {}",
            table(dice, below),
            table(dice, below),
            expression(dice, below.min(2))
        ),
        3 => {
            let branches = (0..=dice.width().min(30))
                .map(|_| format!("({})", query(dice, below)))
                .collect::<Vec<_>>();
            branches.join([" UNION ALL ", " UNION ", " EXCEPT "][dice.below(3)])
        }
        4 => format!(
            "SELECT t.id FROM {} t GROUP BY t.id{} WITH ROLLUP",
            table(dice, below),
            repeat(dice.width().min(12), "", |id| format!(", t.id + {id}"))
        ),
        5 => format!(
            "SELECT COUNT(*) AS id FROM {} t GROUP BY {} HAVING COUNT(*) > 0",
            table(dice, below),
            expression(dice, below.min(3))
        ),
        6 => {
            // Steps that read the one before twice.
            let mut steps = format!("WITH w0 AS ({})", query(dice, below));
            let count = dice.below(18);
            for step in 0..count {
                let join = ["JOIN", "LEFT JOIN", "RIGHT JOIN"][dice.below(3)];
                write!(
                    steps,
                    ", w{} AS (SELECT x.id FROM w{step} x {join} w{step} y ON x.id = y.id)",
                    step + 1
                )
                .expect("text");
            }
            format!("{steps} SELECT id FROM w{count}")
        }
        7 => format!(
            "SELECT d.id FROM {} t, LATERAL (SELECT u.id FROM ({}) u WHERE u.id = t.id) d",
            table(dice, below),
            query(dice, below)
        ),
        _ => format!(
            "SELECT t.id FROM {} t ORDER BY {} LIMIT 3",
            table(dice, below),
            expression(dice, below.min(3))
        ),
    }
}

/// Steps that each read the one before twice take little to plan, few rows and several times their plan for the operators.
#[test]
fn operators_are_counted_as_they_are_built() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine().with_memory_limit(256 * MB);
        // As the generator below made it, seed 37001078.
        let sql = "WITH w0 AS (WITH w0 AS (((SELECT t.id FROM b t) UNION ALL (SELECT t.id FROM b \
             t)) UNION ALL (SELECT t.id FROM a t LEFT JOIN a u ON u.id = t.id AND NULL) \
             UNION ALL (SELECT t.id FROM a t GROUP BY t.id, t.id + 0 WITH ROLLUP)), w1 AS \
             (SELECT x.id FROM w0 x RIGHT JOIN w0 y ON x.id = y.id) SELECT id FROM w1), w1 \
             AS (SELECT x.id FROM w0 x JOIN w0 y ON x.id = y.id), w2 AS (SELECT x.id FROM \
             w1 x JOIN w1 y ON x.id = y.id), w3 AS (SELECT x.id FROM w2 x JOIN w2 y ON x.id \
             = y.id), w4 AS (SELECT x.id FROM w3 x RIGHT JOIN w3 y ON x.id = y.id), w5 AS \
             (SELECT x.id FROM w4 x JOIN w4 y ON x.id = y.id), w6 AS (SELECT x.id FROM w5 x \
             RIGHT JOIN w5 y ON x.id = y.id), w7 AS (SELECT x.id FROM w6 x LEFT JOIN w6 y \
             ON x.id = y.id), w8 AS (SELECT x.id FROM w7 x LEFT JOIN w7 y ON x.id = y.id), \
             w9 AS (SELECT x.id FROM w8 x RIGHT JOIN w8 y ON x.id = y.id), w10 AS (SELECT \
             x.id FROM w9 x RIGHT JOIN w9 y ON x.id = y.id), w11 AS (SELECT x.id FROM w10 x \
             LEFT JOIN w10 y ON x.id = y.id), w12 AS (SELECT x.id FROM w11 x LEFT JOIN w11 \
             y ON x.id = y.id) SELECT id FROM w12";
        let before = peak();
        let ended = answer(&engine, sql);
        let text = ended.expect_err("more than the limit").to_string();
        assert!(text.contains("planning the statement took"), "{text}");
        assert_eq!(pintail_exec::shared_memory_budget().used(), 0);
        if let (Some(before), Some(after)) = (before, peak()) {
            println!("{before} MB before, {after} MB after");
            assert!(after - before < 900, "{before} MB before, {after} MB after");
        }
    });
}

/// Each round of a recursion builds its operators anew and drops the last
/// round's: they are not added up.
#[test]
fn the_rounds_of_a_recursion_do_not_add_up() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine().with_memory_limit(32 * MB);
        let joined = (0..12).fold(String::new(), |mut text, index| {
            write!(text, " JOIN a j{index} ON j{index}.id = 1").expect("text");
            text
        });
        let sql = format!(
            "WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL \
             SELECT r.n + 1 FROM r{joined} WHERE r.n < 900) SELECT COUNT(*) FROM r"
        );
        let ended = answer(&engine, &sql);
        assert!(ended.is_ok(), "{ended:?}");
    });
}

/// A statement is as deep as it is, however often it is asked and whatever
/// its thread was asked before.
#[test]
fn no_statement_grows_with_the_ones_before_it() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine();
        let deep = format!(
            "WITH c0 AS (SELECT 1 AS a){} SELECT a FROM c2000",
            repeat(2_000, "", |step| format!(
                ", c{} AS (SELECT a FROM c{step})",
                step + 1
            ))
        );
        for sql in ORDINARY {
            let expected = answer(&engine, sql).expect(sql);
            for time in 0..1_100 {
                let again = answer(&engine, &unseen(sql));
                assert_eq!(again.as_ref().ok(), Some(&expected), "{time}: {sql}");
            }
            let refused = answer(&engine, &unseen(&deep)).expect_err("too deep");
            assert!(
                refused.to_string().contains("nested too deeply"),
                "{refused}"
            );
            assert_eq!(answer(&engine, &unseen(sql)).expect(sql), expected, "{sql}");
        }
    });
}

/// Any construct inside any other. Many of them are no valid statement;
/// they end as well.
#[test]
fn whatever_is_nested_ends_within_its_memory_and_time() {
    let from_environment = |name: &str, otherwise: u64| {
        std::env::var(name).map_or(otherwise, |value| value.parse().expect(name))
    };
    let seed = from_environment("PINTAIL_TEST_SEED", 20_251_225);
    let count = from_environment("PINTAIL_TEST_STATEMENTS", 250);
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine().with_memory_limit(256 * MB);
        for index in 0..count {
            let mut dice = Dice((seed + index).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let depth = 2 + dice.below(5);
            let sql = query(&mut dice, depth);
            if sql.len() > 4 * MB {
                continue;
            }
            // Read before it runs: a process that ended has no test left.
            if let Ok(path) = std::env::var("PINTAIL_TEST_LAST_STATEMENT") {
                std::fs::write(path, &sql).expect("last statement");
            }
            // Asked again, its plan is kept.
            for _ in 0..if sql.len() < 8_192 { 3 } else { 1 } {
                ends_within_its_limits(&engine, &format!("{}", seed + index), &sql);
            }
            if let Some(peak) = peak() {
                assert!(peak < 1_500, "{}: {peak} MB", seed + index);
            }
        }
        assert!(answer(&engine, ORDINARY[0]).is_ok());
    });
}

#[test]
fn a_cancelled_statement_stops_while_it_is_planned() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine();
        let (_, sql) = shapes()
            .into_iter()
            .find(|(name, _)| *name == "not in")
            .expect("shape");
        let cancellation = ExecutionCancellation::new();
        let killer = cancellation.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            killer.cancel();
        });
        let ended = pintail_exec::with_execution_cancellation(cancellation, || {
            engine.execute(DATABASE, &sql, 10)
        });
        assert!(matches!(ended, Err(QueryError::Interrupted)), "{ended:?}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    });
}

fn hold(count: usize, size: usize) -> Vec<Vec<u8>> {
    (0..count)
        .map(|_| {
            check();
            vec![1; size]
        })
        .collect()
}

fn too_much<T: std::fmt::Debug>(ended: Result<T, ExecError>, expected: MemoryScope) {
    match ended {
        Err(ExecError::MemoryLimitExceeded { scope, .. }) if scope == expected => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn what_is_held_is_counted_wherever_it_came_from() {
    // Nearly the limit, and over it, in small pieces and in large ones.
    for size in [200, 5_000, 900_000] {
        let count = 64 * MB / size;
        assert!(plan_within(64 * MB, || hold(count * 7 / 10, size).len()).is_ok());
        too_much(
            plan_within(64 * MB, || hold(count * 3 / 2, size).len()),
            MemoryScope::Planning,
        );
    }
    // Given back as it goes, it is not held; given out without end, it stops.
    assert!(
        plan_within(64 * MB, || (0..500)
            .map(|_| hold(1, MB).len())
            .sum::<usize>())
        .is_ok()
    );
    too_much(
        plan_within(64 * MB, || {
            (0..20_000)
                .map(|_| {
                    check();
                    Vec::<u8>::with_capacity(MB).capacity()
                })
                .sum::<usize>()
        }),
        MemoryScope::Planning,
    );
    // Another thread's memory, freed here, hides nothing.
    let others = std::thread::spawn(|| hold(60, MB)).join().expect("thread");
    too_much(
        plan_within(64 * MB, move || {
            drop(others);
            check();
            hold(90, MB).len()
        }),
        MemoryScope::Planning,
    );
}

#[test]
fn what_is_held_is_charged_to_the_server_and_given_back() {
    let budget = pintail_exec::shared_memory_budget();
    budget.set_limit(100 * MB);
    let during = plan_within(400 * MB, || {
        let dropped = hold(20, MB);
        let held = hold(50, MB);
        (budget.used(), dropped.len(), held)
    });
    let ((used, _, plan), charge) = during.expect("fits");
    assert!((50 * MB..=70 * MB).contains(&used), "{used}");
    // What the work leaves stays charged until it goes as well.
    assert!(
        (49 * MB..=52 * MB).contains(&charge.bytes()),
        "{}",
        charge.bytes()
    );
    assert!(
        (32 * MB..=50 * MB).contains(&budget.used()),
        "{}",
        budget.used()
    );
    drop((plan, charge));
    assert_eq!(budget.used(), 0);
    too_much(
        plan_within(400 * MB, || hold(200, MB).len()),
        MemoryScope::PlanningTogether,
    );
    assert_eq!(budget.used(), 0);
}

/// A full server plans what is small, makes what is large wait as operators
/// do, and stops the wait with the statement.
#[test]
fn planning_beside_running_statements_waits_for_them() {
    let budget = pintail_exec::shared_memory_budget();
    budget.set_limit(100 * MB);
    let statement = ExecutionCancellation::new;
    let plan = |count: usize, statement: ExecutionCancellation| {
        pintail_exec::with_execution_cancellation(statement, || {
            plan_within(400 * MB, || hold(count, MB).len()).map(|(count, _)| count)
        })
    };
    // Statements that run hold most of it, one of them its plan.
    budget.reserve(40 * MB).expect("a report");
    let (_, running) = pintail_exec::with_execution_cancellation(statement(), || {
        plan_within(400 * MB, || hold(52, MB))
    })
    .expect("fits");
    assert_eq!(budget.used(), 80 * MB);
    assert_eq!(plan(30, statement()).expect("there is room"), 30);
    budget.reserve(20 * MB).expect("all of it");
    assert_eq!(plan(12, statement()).expect("small"), 12);
    let started = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(running);
        });
        assert_eq!(plan(40, statement()).expect("room after a while"), 40);
    });
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert_eq!(budget.used(), 60 * MB);
    budget.reserve(40 * MB).expect("all of it again");
    let timed = statement();
    timed.limit_to(Instant::now() + Duration::from_millis(200));
    match plan(40, timed) {
        // Nobody who holds memory is known to give any back.
        Err(ExecError::MemoryLimitExceeded { scope, .. }) => {
            assert_eq!(scope, MemoryScope::PlanningTogether);
        }
        Err(ExecError::QueryTimedOut) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(budget.used(), 100 * MB);
    budget.release(100 * MB);
}

/// Every name the binder's rewrites are written for, read out of them, so
/// that one added later is here as well.
fn function_names() -> Vec<String> {
    let mut names = [
        include_str!("../../../pintail-sql/src/binder/function.rs"),
        include_str!("../../../pintail-sql/src/binder/mod.rs"),
    ]
    .iter()
    .flat_map(|source| source.split('"'))
    .filter(|word| {
        word.len() > 1
            && word.starts_with(|first: char| first.is_ascii_uppercase())
            && word.chars().all(|character| {
                character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
            })
    })
    .map(ToOwned::to_owned)
    .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    names
}

/// A table expression `s` of `times` times fifty columns.
fn wide(times: usize) -> String {
    format!(
        "WITH r AS (SELECT {}), s AS (SELECT id, {} FROM r)",
        repeat(50, ", ", |id| format!(
            "{id} AS {}",
            if id == 0 {
                "id".to_owned()
            } else {
                format!("c{id}")
            }
        )),
        repeat(times, ", ", |_| "r.*".to_owned())
    )
}

/// Statements that have the binder copy a part of theirs many times.
fn copied_in_number(large: &str) -> Vec<String> {
    let many = |part: &str| repeat(300, ", ", |_| part.to_owned());
    vec![
        format!(
            "SELECT INTERVAL({large}, {})",
            repeat(300, ", ", |id| id.to_string())
        ),
        format!("SELECT EXPORT_SET(5, {large}, {large}, ',', 64)"),
        format!("SELECT EXPORT_SET(id, {large}, {large}, {large}, id) FROM a"),
        format!(
            "SELECT {} FROM a WINDOW w AS (PARTITION BY {large})",
            many("SUM(id) OVER w")
        ),
        format!(
            "SELECT {} FROM a WINDOW w AS (PARTITION BY {large})",
            many("SUM(id) OVER (w ORDER BY id)")
        ),
        format!(
            "SELECT {large} AS x FROM a HAVING CONCAT({}) = ''",
            many("x")
        ),
        format!(
            "SELECT {large} AS x FROM a GROUP BY id, x ORDER BY {}",
            many("x")
        ),
        format!(
            "SELECT {large} AS x, COUNT(*) FROM a GROUP BY x HAVING CONCAT({}) = ''",
            many("x")
        ),
        format!(
            "SELECT * FROM (SELECT {large} AS x, id FROM a UNION ALL SELECT {large}, id FROM b) d WHERE CONCAT({}) = ''",
            many("x")
        ),
        format!(
            "SELECT CASE {large} {} END",
            repeat(300, " ", |id| format!("WHEN {id} THEN {id}"))
        ),
        format!(
            "SELECT {large} IN ({})",
            repeat(300, ", ", |id| id.to_string())
        ),
        format!(
            "SELECT id FROM a WHERE (id, {large}) IN ({})",
            many("(1, 'x')")
        ),
        format!(
            "SELECT id FROM a WHERE ({large}, id) > ({large}, 2) AND ROW({large}, 1) = ROW(1, {large})"
        ),
        format!("SELECT {large} BETWEEN {large} AND {large}, {large} <=> {large}, {large} DIV 2"),
        format!(
            "SELECT {}, COUNT(*) FROM a GROUP BY id, body, {large} WITH ROLLUP",
            many("GROUPING(id)")
        ),
        format!(
            "SELECT COUNT(DISTINCT {large}), GROUP_CONCAT(DISTINCT {large} ORDER BY {large} SEPARATOR {large}) FROM a"
        ),
        format!(
            "SELECT id FROM a WHERE {large} IN (SELECT body FROM b WHERE b.id = a.id) OR {large} = ANY (SELECT body FROM b)"
        ),
        format!(
            "SELECT DATE_ADD({large}, INTERVAL {large} DAY_SECOND), EXTRACT(YEAR FROM {large})"
        ),
        format!("SELECT 1 IN ({})", repeat(15_000, ",", |_| "1".to_owned())),
        format!(
            "SELECT '\\a', 1 IN ({}) /*! , 2 */",
            repeat(15_000, ",", |_| "1".to_owned())
        ),
        repeat(3_000, " UNION ALL ", |id| format!("SELECT {id}")),
        format!(
            "SELECT {large} AS k, COUNT(*) FROM a GROUP BY {} WITH ROLLUP",
            repeat(60, ", ", |_| "1".to_owned())
        ),
        format!(
            "SELECT {large} AS k, COUNT(*) FROM a GROUP BY {} WITH ROLLUP",
            repeat(60, ", ", |_| "k".to_owned())
        ),
        format!("{} SELECT {} FROM s", wide(20), many("*")),
        format!(
            "{} SELECT {} FROM s x JOIN s USING (id)",
            wide(20),
            many("x.*, *")
        ),
        format!(
            "SELECT COUNT(*) FROM ({} SELECT {} FROM s) d",
            wide(20),
            many("s.*")
        ),
    ]
}

/// Wherever a statement's parts are copied in number, each copy is looked
/// at: no step between two checks takes more than what is there already.
#[test]
fn no_copy_goes_unseen() {
    // Measured beyond three times what is held.
    const MOST: u64 = 12 << 20;
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine().with_memory_limit(400 * MB);
        let large = format!("'{}'", "7".repeat(400_000));
        let mut statements = copied_in_number(&large);
        let names = function_names();
        assert!(names.len() > 200, "{}", names.len());
        for name in &names {
            for count in [1, 2, 3, 4, 64] {
                for place in [0, 1, 2] {
                    let arguments = (0..count)
                        .map(|at| if at == place { large.as_str() } else { "3" })
                        .collect::<Vec<_>>()
                        .join(", ");
                    if place < count {
                        statements.push(format!("SELECT {name}({arguments}) FROM a"));
                    }
                }
            }
        }
        let mut unseen_copies = Vec::new();
        for sql in &statements {
            let (_, step) = largest_step(|| {
                // Bound and planned, not run.
                answer(&engine, &format!("EXPLAIN {sql}")).is_ok()
            });
            if step > MOST {
                unseen_copies.push(format!("{} MB: {}", step >> 20, &sql[..sql.len().min(60)]));
            }
        }
        assert!(
            unseen_copies.is_empty(),
            "{} of {}:\n{}",
            unseen_copies.len(),
            statements.len(),
            unseen_copies.join("\n")
        );
    });
}

/// A text of many small tokens takes many times its length to be read.
#[test]
fn a_text_of_many_tokens_ends_within_its_memory() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine().with_memory_limit(64 * MB);
        let before = peak().unwrap_or(0);
        let list = repeat(15_000_000, ",", |_| "1".to_owned());
        for sql in [
            format!("SELECT 1 IN ({list})"),
            format!("SELECT '\\a', 1 IN ({list})"),
            format!("SELECT 1 /*! IN ({list}) */"),
        ] {
            let ended = answer(&engine, &sql);
            assert!(
                matches!(&ended, Err(QueryError::Rejected { rejection, .. })
                    if *rejection == pintail_wire::SqlRejection::PlanningMemory),
                "{}",
                ended.map_or_else(|error| error.to_string(), |_| "answered".to_owned())
            );
        }
        if let Some(peak) = peak() {
            assert!(peak - before < 500, "{} MB", peak - before);
        }
    });
}

/// Short statements whose plans are large, each asked for twice: what is
/// kept of them is counted as what it is.
#[test]
fn large_plans_are_not_kept() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine();
        let sql = format!(
            "{} SELECT COUNT(*) FROM c11",
            doubling("SELECT id, body FROM a", 11)
        );
        assert!(sql.len() < 8_192);
        let expected = answer(&engine, &sql).expect("answers");
        let entries = pintail_wire::plan_cache_stats().entries;
        for number in 0..30 {
            for _ in 0..2 {
                let asked = format!("{sql} /* {number} */");
                assert_eq!(answer(&engine, &asked).expect("answers"), expected);
            }
        }
        let kept = pintail_wire::plan_cache_stats();
        assert_eq!(kept.entries, entries, "{kept:?}");
        if let Some(peak) = peak() {
            assert!(peak < 900, "{peak} MB");
        }
        // One of ordinary size is.
        for _ in 0..3 {
            answer(&engine, "SELECT COUNT(*) FROM a WHERE id > 2").expect("answers");
        }
        let kept = pintail_wire::plan_cache_stats();
        assert_eq!(kept.entries, entries + 1, "{kept:?}");
        assert!(kept.bytes > 2_048, "{kept:?}");
    });
}

/// Copies of a whole query or plan are made inside a scope while a statement
/// runs as well. What answers a subquery for one row after the other keeps
/// one copy of it, which is not made in one; there are six rows.
#[test]
fn what_is_copied_while_a_statement_runs_is_looked_at() {
    const PARTS: usize = 400;
    // A sum, a product, a column and a number.
    const PIECES: usize = 4;
    type Shape = fn(&str) -> String;
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine();
        // Parts that read the outer row, so that nothing folds them, and how
        // many copies are kept.
        let shapes: &[(&str, usize, Shape)] = &[
            ("explain analyze", 0, |sum| {
                format!("EXPLAIN ANALYZE SELECT a.id + {sum} AS s FROM a")
            }),
            ("lateral", 0, |sum| {
                format!(
                    "SELECT a.id, d.s FROM a, LATERAL (SELECT MAX(b.id + {sum}) AS s FROM b \
                     WHERE b.id < a.id) d"
                )
            }),
            ("scalar", 1, |sum| {
                format!(
                    "SELECT a.id, (SELECT b.id + {sum} FROM b WHERE b.id >= a.id \
                     ORDER BY b.id LIMIT 1) AS s FROM a"
                )
            }),
            // What is left of the condition is written with each row's values, one
            // after the other, beside the copy the index has.
            ("exists", 8, |sum| {
                format!(
                    "SELECT a.id FROM a WHERE EXISTS (SELECT b.body FROM b WHERE b.id < a.id \
                     AND b.id + {sum} > 1 ORDER BY b.id LIMIT 1)"
                )
            }),
            ("not in", 1, |sum| {
                format!(
                    "SELECT a.id FROM a WHERE a.id NOT IN (SELECT b.id + {sum} FROM b \
                     WHERE b.body = a.body LIMIT 2)"
                )
            }),
        ];
        for (name, kept, shape) in shapes {
            let copied = |parts: usize| {
                let sum = repeat(parts, " + ", |part| format!("a.id * {part}"));
                let sql = unseen(&shape(&format!("({sum})")));
                let (ended, copies) = checks_outside(|| answer(&engine, &sql));
                ended.unwrap_or_else(|error| panic!("{name}: {error}"));
                copies as usize
            };
            let (few, many) = (copied(4), copied(PARTS));
            println!("{name}: {few} and {many}");
            assert!(
                many < few + kept * PARTS * PIECES + PARTS,
                "{name}: {few} and {many} parts copied"
            );
        }
    });
}

/// A join in which one value matches every row on both sides makes far more
/// rows than it reads. What it makes ahead on the pool is counted.
#[test]
fn a_join_that_multiplies_its_rows_ends_within_its_memory() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine().with_memory_limit(256 * MB);
        for value in ["1", "'one'"] {
            let ones = repeat(700, " UNION ALL ", |_| format!("SELECT {value} AS id"));
            let sql = format!(
                "WITH w0 AS ({ones}), \
                 w1 AS (SELECT x.id FROM w0 x JOIN w0 y ON x.id = y.id), \
                 w2 AS (SELECT x.id FROM w1 x JOIN w0 y ON x.id = y.id) \
                 SELECT MAX(CONCAT(x.id, y.id)) FROM w2 x JOIN w0 y ON x.id = y.id"
            );
            ends_within_its_limits(&engine, value, &sql);
            if let Some(peak) = peak() {
                assert!(peak < 800, "{value}: {peak} MB");
            }
        }
    });
}

/// Statements that take seconds to describe, plan or compile end soon after
/// their time does, wherever they are.
#[test]
fn a_long_expression_ends_when_its_time_does() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine();
        let branches = repeat(10_000, " ", |branch| format!("WHEN id = {branch} THEN 1"));
        let sum = repeat(3_900, " + ", |_| "id".to_owned());
        for (name, sql) in [
            ("case", format!("SELECT MAX(CASE {branches} END) FROM a")),
            ("sum", format!("SELECT MAX({sum}) FROM a")),
        ] {
            for time in [50, 200, 800, 2_000, 4_000, 8_000] {
                let limit = Duration::from_millis(time);
                let cancellation = ExecutionCancellation::new();
                let started = Instant::now();
                cancellation.limit_to(started + limit);
                let ended = pintail_exec::with_execution_cancellation(cancellation, || {
                    let sql = unseen(&sql);
                    engine.execute_with_deadline(DATABASE, &sql, 10, Some(started + limit))
                });
                let took = started.elapsed();
                println!("{name} within {time} ms: {took:?} {}", ended.is_ok());
                assert!(took < limit + Duration::from_secs(1), "{name}: {took:?}");
            }
        }
    });
}

/// Hundreds of set operations inside each other over a wide row: what is
/// worked out about each column is worked out once for each of them, and a
/// time limit or a KILL ends it.
#[test]
fn nested_set_operations_over_a_wide_row_end_in_time() {
    on_a_large_stack(|| {
        let replica = replica();
        let engine = replica.engine();
        let wide = repeat(100, ", ", |column| format!("body AS b{column}"));
        let chain = |levels: usize| {
            let steps = repeat(levels, "", |level| {
                format!(
                    ", c{} AS (SELECT * FROM c{level} UNION ALL SELECT * FROM c0)",
                    level + 1
                )
            });
            format!("WITH c0 AS (SELECT {wide} FROM b){steps} SELECT COUNT(b7) FROM c{levels}")
        };
        let answered = |levels: usize| {
            let started = Instant::now();
            let output = engine
                .execute(DATABASE, &unseen(&chain(levels)), 10)
                .expect("answer");
            assert_eq!(
                output.rows[0][0],
                pintail_types::Value::Int64(3 * (i64::try_from(levels).expect("levels") + 1))
            );
            started.elapsed()
        };
        let (few, many) = (answered(75), answered(300));
        println!("75 levels {few:?}, 300 levels {many:?}");
        let sql = chain(300);
        for time in [50, 200, 500, 1_000, 2_000] {
            let limit = Duration::from_millis(time);
            for killed in [false, true] {
                let cancellation = ExecutionCancellation::new();
                let started = Instant::now();
                let deadline = (!killed).then(|| started + limit);
                if let Some(deadline) = deadline {
                    cancellation.limit_to(deadline);
                } else {
                    let killer = cancellation.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(limit);
                        killer.cancel();
                    });
                }
                let ended = pintail_exec::with_execution_cancellation(cancellation, || {
                    engine.execute_with_deadline(DATABASE, &unseen(&sql), 10, deadline)
                });
                let took = started.elapsed();
                println!("{time} ms, killed {killed}: {took:?} {}", ended.is_ok());
                assert!(took < limit + Duration::from_secs(1), "{time} ms: {took:?}");
            }
        }
        // Four times the levels, and not sixteen times the time.
        assert!(many < few * 10 + Duration::from_secs(1), "{few:?} {many:?}");
    });
}

/// The server's watchdog sees a statement that is being planned, and can end
/// it when memory runs short.
#[test]
fn the_watchdog_ends_a_statement_that_plans() {
    pintail_exec::shared_memory_budget().set_limit(1_000 * MB);
    let (holding, held) = std::sync::mpsc::channel();
    let statement = ExecutionCancellation::new();
    let handle = statement.clone();
    let planner = std::thread::spawn(move || {
        pintail_exec::with_execution_cancellation(handle, || {
            plan_within(400 * MB, || {
                let held = hold(100, MB);
                holding.send(()).expect("test");
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(20) {
                    check();
                    std::hint::spin_loop();
                }
                held.len()
            })
            .map(|(held, _)| held)
        })
    });
    held.recv().expect("planner");
    let ended = pintail_exec::cancel_query_under_memory_pressure(990 * MB, 1_000 * MB);
    assert!(ended.is_some_and(|held| held >= 80 * MB), "{ended:?}");
    let outcome = planner.join().expect("no panic");
    assert!(
        matches!(outcome, Err(ExecError::QueryCancelled)),
        "{outcome:?}"
    );
    assert!(statement.is_cancelled_for_memory());
    assert_eq!(pintail_exec::shared_memory_budget().used(), 0);
}
