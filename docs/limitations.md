# Known limitations

This document records only what does **not** work: deliberate compatibility
boundaries, known divergences from MySQL, and gaps. A query rejected with an
explicit error is preferable to a plausible but incorrect result.

What Pintail *does* support, and how closely it matches MySQL 8.4, belongs in
`parity.md` — not here. The two documents are disjoint on purpose, so this one
stays readable as a list of things to fix.

## M2 query engine

### SQL surface

- A statement may be nested 4,000 levels deep, of which a chain of `+`, `XOR`
  or `EXCEPT` takes one for every term, a `CASE` may have 20,000 branches and
  a query 20,000 set operations. A statement may have 1,000,000 words and
  operators in all; numbers, texts, commas and parentheses do not count.
  Beyond that it is refused with error 1064. Chains of `AND` and `OR`, `IN`
  lists and rows of `VALUES` have no other limit but that of memory.
- The time to plan grows with the square of some long expressions: a `CASE` of
  20,000 branches took 12 to 49 seconds on the same machine, depending on what
  else it did.
- The server reserves 128 MiB of address space for the stack of each thread
  that runs statements, up to about 40 GB with 256 connections. It uses only
  what a statement needs. On a host that does not allow memory to be promised
  beyond what there is, it does not start, and says so.
- The plan of a statement may have 1,024 levels. A query inside another is
  one, whether it is there as a table expression, a derived table, a subquery
  or the first part of a `UNION` that goes on with the other of `DISTINCT` and
  `ALL`. So is each join beside it, and four `EXCEPT` or `INTERSECT` of a
  chain are one together. Beyond that it is refused with error 1064: common
  table expressions that read one another end at about 1,000 steps, and at
  fewer where each step joins.
- A table expression is planned again for every reader, and an operand for
  every comparison made of it, so a statement that nests them can need more
  memory to be planned than its limit allows. It is then refused with error
  1105: with a join of the step before with itself in each step, from about 16
  steps under the default 512 MB.
- The memory limit of a statement holds for its text, its plan, its operators
  and its rows, each by itself, so a statement can make the server hold several
  times the limit. A server with 4 GB has no room left when 16 or more clients
  send statements just under the limit at once.
- Many large joins at once can take more memory than is counted. With 32
  clients that each joined four tables of 1.5 million rows of about 200 bytes,
  a server with 4 GB and the default limits ran out of memory in 6 of 8 runs.
  With 16 it did not, and refused some of the statements.
- One join can end a server with 4 GB, whatever the memory limit is, where a
  row with a long text matches thousands of rows and that text is selected or
  is the argument of `MIN`, `MAX` or `ANY_VALUE`: each match takes a copy of the
  text before the limit is asked. A row with 1 MB of text and 4,096 matches took
  about 4 GB.
- `SELECT DISTINCT` over long texts can take well over the memory limit before
  it is refused. Many such statements at once can use up the memory of the
  server: 32 at a time ended one with 4 GB.
- The text `EXECUTE` makes of a prepared statement and its variables is held
  more than once while the statement runs, and only making it counts against
  the memory limits. Several connections that execute with variables of tens
  of megabytes at once can together use up the memory of the server: 16 with
  80 MB each did under 4 GB.
- `<`, `<=`, `>` and `>=` between two rows evaluate a column twice where it
  does not decide by itself, so a value in it that is no number warns twice,
  and an assignment in it (`(@n := @n + 1, 1) < (1, 2)`) is made twice, which
  can change the answer.
- Derived tables nested more than 23 deep are refused as a parse error; MySQL
  answers 63.
- Correlated subqueries decorrelate when the inner side is a single filtered
  table and every correlated conjunct is a comparison spanning the two scopes
  (equalities key the hash join; ranges ride the residual or nested loop);
  `EXISTS`, `NOT EXISTS`, `IN` and `NOT IN` whose inner side joins tables,
  or groups under `EXISTS`, decorrelate through a derived table. Other
  shapes - an ungrouped aggregate, `HAVING`, `LIMIT`, or a correlation
  inside the inner join's `ON` - fall back to bounded dependent execution where the engine
  classifies them, and reject otherwise. On that path the inner query is
  planned and executed once per DISTINCT outer tuple - a statement-local
  memo shares the answer across outer rows that substitute the same values
  - and the cost is the executions: planning is 3 to 9 percent of one that
  reads its table
  (`benchmark/evidence/dependent-subquery-plan-share.md`). An inner query using
  `RAND()` or `UUID()` is never memoized. A correlated `NOT IN` over
  nullable columns decorrelates as a `WHERE` conjunct only; elsewhere both
  membership sides must be provably non-nullable, because with a possible
  NULL MySQL's three-valued `NOT IN` diverges from an anti join, and those
  shapes reject.
- A subquery in `GROUP BY` that itself holds a part executed for each row, a
  correlated `LATERAL` table or a correlated subquery with `LIMIT`, is refused
  with error 1105 ("unresolved subquery reached expression compilation"),
  where MySQL answers. The same subquery is answered in the select list,
  `WHERE`, `HAVING` and `ORDER BY`.
- A subquery in a LEFT (or RIGHT) join's ON condition that reaches the
  join's preserved side, and is not a non-negated `IN` or `EXISTS` over one
  table correlated by equalities, runs on the dependent join path: the
  subquery resolves once per distinct correlation value and each candidate
  pair is tested row by row. The ON condition's plain equalities bucket the
  candidates, so the cost follows the pairs those keys reach; with no such
  equality the condition's plain inequalities bound them; with neither
  every pair is tested. Each candidate pair costs 1.4 to 2.5 microseconds
  (`benchmark/evidence/inequality-join-search.md`). `NOT IN`, `NOT EXISTS`, inequality
  correlations and subqueries with their own joins or grouping answer
  there, slower than a hash join.
- A `LATERAL` derived table is never decorrelated into a join: its query is
  planned and executed once per DISTINCT tuple of the outer columns it
  reads (a statement-local memo of at most 65,536 tuples shares the answer
  across rows that carry the same values), so the cost is that many inner
  queries, each reading its tables from scratch - a top-N-per-group query
  over a hundred thousand groups runs a hundred thousand inner queries.
  The joined rows are held in memory under the query ceiling, and a query
  using `RAND()` or `UUID()` runs once per outer row. A correlated subquery
  that has a `LATERAL` table or a `JSON_TABLE` in its own FROM runs once per
  distinct outer row as well, unless every column in it is written with its
  table: 3,000 outer rows took 0.5 to 1.1 seconds. Predicates on the
  tables to its left are applied first; the join order is the written one.
  Three positions reject with an error naming LATERAL: a `LATERAL` table
  inside a parenthesized join, one followed in its join chain by a
  `RIGHT JOIN` (which would have to wrap it in such a group), and a join
  to one whose `ON` condition holds a subquery. MySQL merges a `LATERAL`
  table it can into the query around it, so a table function inside one
  whose document is volatile and reads no column (`JSON_TABLE(
  JSON_ARRAY(RAND()), ...)`) is evaluated once for the statement there and
  once per outer row here.
- MySQL 8.4 with its default optimizer switches answers a correlated `IN`
  or `EXISTS` in an outer join's ON condition wrongly when the subquery
  carries filters of its own: its semi-join materialization drops them, so
  the join matches rows the subquery excludes. Pintail answers the
  statement as written, which is what MySQL returns with
  `optimizer_switch='semijoin=off'`, so on this shape Pintail's result
  differs from a default-configured MySQL's.
- While a table's segments overlap after its source updates rows, scans
  mask superseded rows until compaction folds the changes in: on
  20,000,000 rows with one in a hundred updated, a one-day count took
  75 ms overlapped and 1.4 ms settled. A lookup on a non-key column
  decodes one block per column per matching row: 100 rows took 6-15 ms
  against 1.9 ms in MySQL. A limited sort on a non-key column reads every
  row its filter keeps: the first 100 rows from a moment took 33 ms
  (168 ms overlapped) against 1.7 ms
  (`benchmark/evidence/decimal-literal-filters.md`,
  `limited-sort-ordered-input.md`).
- `x op ANY` and `x op ALL` compare a number with text values as numbers,
  as MySQL 8.4 does over a table column. MySQL answers lexically when the
  subquery reads string constants through a derived table (`3 < ANY (SELECT v
  FROM (SELECT '2' AS v UNION ALL SELECT '10') t)` is 0 there), and Pintail
  does not reproduce that form.
- A join with no hashable equality key searches a sorted right input for
  its inequalities between integers, doubles, exact decimals, dates and
  date-times, and text under one collation; a second right-side expression
  narrows further, a third does not. A condition with no such inequality,
  a value outside its type's canonical form, a DECIMAL past 38 digits at
  the comparison's scale, or a right input that spills or has no room for
  its sorted run, tests every row pair, so over large inputs it runs until the
  memory ceiling or `max_execution_time` stops it.
- A window `RANGE` frame measures a DATE or DATETIME key in whole `YEAR`,
  `MONTH`, `DAY`, `HOUR`, `MINUTE` or `SECOND` intervals or a compound of
  days, hours, minutes and seconds, and a TIME key in the clock units among
  them. A `MICROSECOND`, `WEEK` or `QUARTER` interval and a fractional
  amount are refused, and so is a `YEAR`, `MONTH` or `DAY` interval over a
  TIME key, where MySQL answers an empty frame for every row.
- A window function that reads its rows in the order they reach it - a
  `ROWS` frame or `ROW_NUMBER()` in a window without `ORDER BY` - reads a
  derived table's rows in the order the derived query read them. MySQL hands
  on the rows of a derived table that computes window functions in the order
  of that table's last window, so a running total over one (`SUM(x) OVER
  (ROWS UNBOUNDED PRECEDING)`) accumulates in another order there. SQL
  specifies neither order.
- A window frame with a bounded start recomputes its aggregate over the frame
  width rather than sliding incrementally, because `MIN`/`MAX` cannot be
  un-accumulated when a row leaves the window. Cost is proportional to the
  frame width, so a very wide bounded frame is expensive; a frame anchored at
  `UNBOUNDED PRECEDING` accumulates once and is linear.
- A `WITH RECURSIVE` member's column storage types must match the anchor's;
  MySQL instead converts member values to the anchor's types. Pintail bounds
  `cte_max_recursion_depth` to `1..=1000000`; MySQL's unbounded value `0` is
  rejected so a session cannot disable the recursive resource guard.
- An aliased parenthesized join group rejects, as it does in MySQL (a
  parenthesized join is not a derived table and cannot take an alias). A
  nested group can be a later join's right input; a RIGHT JOIN *inside* a
  parenthesized group still rejects. A parenthesized table list
  (`a JOIN (b, c) ON ...`) and a join whose condition follows a later join's
  (`a LEFT JOIN b LEFT JOIN c ON p ON q`) are groups like any other and
  reject where a written group would: as the right input of a RIGHT JOIN,
  and as the right input of a join inside another parenthesized group
  (`(a, (b, c))`, `a, (b, (c, d))`).
- Some MySQL spellings are not read and fail as parse errors: `VALUES
  ROW(...)` as a scalar or quantified (`ANY`/`ALL`) subquery, `LIKE ...
  ESCAPE` with anything but a plain string, a parenthesized set operation
  directly inside an expression's parentheses, the ODBC escapes (`{fn ...}`,
  `{d ...}`, `{oj ...}`), and `CHAR(a, b USING utf16)` with more than one
  argument in `utf16` or `utf16le`.
- The diagnostics area records `GROUP_CONCAT` truncation (1260), division by
  zero (1365), text read as a number past its numeric prefix (1292
  "Truncated incorrect ..."), unreadable dates (1292 "Incorrect datetime
  value") and `STR_TO_DATE` mismatches (1411). Other warning classes - a date
  result past year 9999 (1441), a text LIMIT or OFFSET parameter cut to its
  number, JSON and regex notes, optimizer notes - are not recorded. Where a statement repeats a warning, the count follows how
  often Pintail evaluates the expression, which can differ from `MySQL`'s
  (an `ORDER BY` over a computed column makes `MySQL` warn twice per row).
  A `COUNT(expression)` over a join that is counted without making its pairs
  evaluates the expression once per right row it reads and once for all
  unpaired left rows, so it warns fewer times than MySQL does, or for a row
  that pairs with nothing.
  Where such a count is given up and a side is a derived table, that side is
  built again, and a warning raised over its rows can be reported twice, if
  what was read of the right side passed a sixteenth of the query's memory or
  the left side was being read already.
- `CHAR(... USING ...)` over a column can reserve far more memory than it
  needs: `HEX(CHAR(id, 300 USING utf32))` over 100,000 rows asks for 13 GB and
  fails at a 4 GB limit.
- `FORMAT` of a quotient under a minus sign or in an `IF` shows the
  quotient's declared scale: `FORMAT(-(198.82 / 3), 9)` is `-66.273333333`
  in MySQL and `-66.273333000` here.
- A row subquery as a member of an `IN` list, `(1, 2) IN ((SELECT 1, 2), (3,
  4))`, is refused, and so is a member that goes on after a subquery in
  parentheses as a query does, with UNION, INTERSECT, EXCEPT, ORDER BY or
  LIMIT: `1 IN (((SELECT 1) UNION (SELECT 1)), 3)`.
- `EXTRACT` of a clock field from text holding a full date alone reads the
  date's midnight: `EXTRACT(MINUTE FROM '2001-01-01')` is 20 in MySQL, which
  reads the text as the TIME `00:20:01`. `MINUTE()` of the same text agrees.
- `JSON_TYPE` matches MySQL for JSON parsed from text — `DOUBLE`, `INTEGER`,
  `STRING`, `BOOLEAN`, `NULL`, `ARRAY`, `OBJECT` all agree, measured. It
  diverges only for a value carrying a SQL type into the document, where MySQL
  reports `DECIMAL`, `DATE`, `DATETIME`, `TIME` or `BLOB` and Pintail reports
  `STRING`. That is the same root cause as the `JSON_OBJECT` encoding entry
  above — the executor has no typed JSON carrier — rather than a separate
  defect, and closing it means a typed carrier, not a change to `JSON_TYPE`
  (#8).
- JSON logical identity now survives scalar and aggregate execution: constructors
  embed JSON columns and quote equal-looking VARCHAR text, and results advertise
  `MYSQL_TYPE_JSON`, and a DECIMAL member encodes as a JSON number keeping its
  scale (`{"d": 10.50}`), matching MySQL. Temporal members encode as JSON
  strings, which is what MySQL does too, except that MySQL pads a DATETIME to
  six fractional digits (`"2024-01-15 10:00:00.000000"`) and Pintail emits the
  value's own width. Reading a document back still normalizes numbers through
  the JSON parser, so a DECIMAL extracted out of a document loses trailing
  zeros, and so does one written into a document by `JSON_SET`,
  `JSON_INSERT`, `JSON_REPLACE`, `JSON_ARRAY_APPEND` or `JSON_ARRAY_INSERT`
  (`12.50` is written as `12.5`); only construction is exact (#8).
- JSON-to-JSON comparison, `IN` (and `BETWEEN` with JSON bounds), ordering, grouping, and
  DISTINCT/set duplicate handling follow MySQL's JSON type-precedence ladder
  (numbers compare numerically across integer/double spellings; objects are
  equal regardless of member order), and so do text compared with JSON (as a
  JSON string), `MIN`/`MAX` and window `PARTITION BY`. Residuals that still
  reject explicitly: comparing JSON against a date, time or binary scalar
  (MySQL gives those their own JSON types),
  `GROUP_CONCAT ... ORDER BY` over JSON (MySQL sorts there by a key that
  puts every integer before any other number, which the ladder does not
  reproduce), and the recursive-CTE `UNION DISTINCT` fixpoint over JSON
  rows. The relative
  order of unequal objects is deterministic but unspecified, as in MySQL (#8).
- A string parameter of a prepared statement compared with a JSON value
  (`json_col = ?`, `json_col IN (?, ...)`) compares as a JSON string; MySQL
  reads the string as a number there, so `'true'` matches nothing in MySQL
  and matches the JSON string `"true"` in Pintail.
- A truth value compared with JSON is accepted only when written beside it
  as one (`TRUE`, a comparison, a logical operator, an `IS`, `LIKE` or
  `REGEXP` test, `IN (list)`, `EXISTS`, `+x` over one, or a function
  `MySQL` types as a truth value - the JSON, IP, UUID and spatial
  predicates, `STRCMP`), or as a table's BOOLEAN column. In `=`, `<>`,
  `<=>`, the orderings and `IN`, any other BOOLEAN-typed operand is refused:
  a scalar subquery that reads a table, `IN (SELECT ...)`, `= ANY`/`ALL`, a
  derived table's or CTE's column, a set operation's column beside a JSON
  column or in an `IN` list, `IF`/`CASE`/`COALESCE` over truth values, and an
  aggregate of them. (A select alias in `HAVING` or `ORDER BY` is the integer
  it holds, as in `MySQL`. So is one of the functions above other than
  `ISNULL` read through a derived table or CTE, except that `NULLIF(json, x)`
  over it, and `x BETWEEN` with a JSON bound, can answer otherwise than
  `MySQL`, as releases before did.) Also refused: BETWEEN with a JSON bound beside text; NULLIF
  over JSON whose first argument is volatile, or a DECIMAL with a fraction
  cast to JSON (its scale would be lost), or JSON negative zero beside a
  YEAR, or a JSON double from 2^53 up to 2^63 in size beside a BIGINT or
  BIGINT UNSIGNED (stored by rounding not followed here); a YEAR column beside JSON in a list `IN`, in a BETWEEN with one
  JSON bound, as a JSON value's BETWEEN bounds, or in a simple `CASE`;
  GREATEST and LEAST of a date or time beside a JSON value other than a
  string written in the statement (or, for GREATEST, an object or number).
- A JSON constant beside an integer column of a derived table is stored
  into the column's type only for the shapes measured against `MySQL`
  (listed with `converting_field` in the binder); beside any other shape
  (a function, `CASE` or constant arithmetic in a materialized derived
  table, a nested derived table, a union whose branches are narrower
  columns, ROLLUP, `ANY_VALUE`, a grouping column or `MIN`/`MAX` of a
  narrower column, a union of BIGINT with YEAR) `=`, `<`, `IN` and BETWEEN compare by the JSON order
  and NULLIF compares as it did in 0.1.8-rc4, which differs from `MySQL`
  where `MySQL` stores the constant (`(SELECT 5000000000 + 1 AS x) d`
  beside `CAST('"5000000001"' AS JSON)`). The oracle's sweep of JSON
  comparisons holds each such statement to the rows 0.1.8-rc4 gave: 254 of
  its 54,975 statements.
- A DECIMAL with a fraction past 2^53 cast to JSON orders by its nearest
  double in the JSON order (`9007199254740992.50` and `...992.00` compare
  equal), where `MySQL` compares the decimals.
- JSON numbers written as text are read as `MySQL`'s parser reads them,
  not to the nearest double, but only where text becomes JSON in the
  statement (a cast, `JSON_EXTRACT` of a document written as text); JSON
  functions other than `JSON_EXTRACT` read a text document's numbers to
  the nearest double.
- `NULLIF(json, year_column)` is typed JSON where `MySQL` types it text (the
  values agree; a WHERE reads the JSON as `MySQL` does), and `NULLIF` of a
  JSON constant not written as a literal (`CAST(CAST(x AS DECIMAL) AS
  JSON)`, `JSON_EXTRACT` of a document) beside a BIGINT is typed JSON where
  `MySQL` types the stored integer.
- `DIV` and `%` of a signed integer and an unsigned one narrower than BIGINT
  UNSIGNED are typed BIGINT where `MySQL` types them BIGINT UNSIGNED.
- `+`, `-` and `*` with an integer side narrower than BIGINT UNSIGNED that
  has no sign (`u - 5`, `u - v`) are computed with a sign. A result below
  zero is refused with error 1690, as `MySQL` refuses it, where it is a column
  of the result, also through `UNION`, `INTERSECT` and `EXCEPT` with another
  unsigned column, `IF` and `CASE` of unsigned branches, a scalar subquery,
  `SELECT ... INTO @x` and `SET @x = (SELECT ...)`. It is answered where
  something else reads it: a WHERE, ORDER BY or aggregate, another operator or
  function (`-(u - v)`, `ABS(u - v)`, `CONCAT(u - v)`), a signed column or
  number beside it in a set operation, `IFNULL` or `CASE`, `@x := u - v`, and
  a row that the query around a derived table, INTERSECT or EXCEPT leaves
  out. A result past
  9223372036854775807 (of a product of two INT UNSIGNED columns, or of a
  BIGINT and an unsigned column) is refused where `MySQL` answers it.
- An error in a row or a value that the result does not need can refuse a
  statement that `MySQL` answers. `a OR b` and an aggregate's `CASE WHEN a AND
  b THEN ... END` compute `b` for rows `a` has decided (`u <= 100 OR u - 100 >
  5` over a BIGINT UNSIGNED column is refused with error 1690), and so are the
  later members of an `IN` list and the later arguments of `FIELD` and `ELT`.
  A derived table's columns are computed for rows that the query around it
  filters out. A correlated subquery can be computed for rows that no outer
  row matches, and a subquery that yields more than one row is refused with
  error 1242 also where a `WHERE` before it keeps no row.
- A MEDIUMINT column is declared INT in result-set metadata. Some other
  integer columns are declared wider than `MySQL` declares them, with the
  same values: `IF` and `CASE` over integer columns of different types,
  `GREATEST` and `LEAST` of a MEDIUMINT UNSIGNED and a signed column, a
  YEAR beside a column of another integer type, and `LAG` or `LEAD` with a
  negative or a MEDIUMINT's written default.
- Preparing a statement declares each parameter VARCHAR, but BIGINT UNSIGNED
  in `LIMIT` and `OFFSET` as `MySQL` does. `MySQL` declares one by what stands
  beside it: BIGINT beside an integer (`id = ?`, `? + 1`, `IFNULL(id, ?)`,
  `LEFT(s, ?)`, `CAST(? AS SIGNED)`), YEAR, BIT, DECIMAL, DOUBLE, JSON and the
  calendar types likewise. A client that sends a number by the declared type
  then sends an integer to `MySQL` and a DOUBLE here, which a comparison reads
  alike.
- A parameter of a prepared statement is typed by the value bound to it,
  where `MySQL` 8.4 types it by what stands beside it: over an integer
  column, `IFNULL(col, ?)`, `IF(c, col, ?)` and `UNION ... SELECT ?` are
  DOUBLE there for a fraction, a string or NULL, and DECIMAL, text or the
  column's type here, and beside a YEAR column `MySQL` cuts the parameter
  to a YEAR.
- The column of a recursive CTE takes its anchor's type, and a member's value
  past that type is answered where MySQL refuses it with error 1264 (`SELECT
  tinyint_col ... UNION ALL SELECT n + 100 ...`). A prepared statement then
  declares the column BIGINT; a prepared result large enough to be streamed
  has been declared by then, and ends with an error at that value instead.
  A member's `WHERE a AND b` computes `b` for a row `a` already refused, so
  `n > 0 AND ABS(n) < 5` is refused with error 1690 where `n` is the lowest
  BIGINT.
- JSON paths support member steps, numeric and `last`-relative indexes,
  ranges (`[M to N]`), wildcards (`.*`, `[*]`) and recursive descent (`**`)
  in the multi-target functions (`JSON_EXTRACT`, `JSON_CONTAINS_PATH`), with
  MySQL's array autowrap rules. `JSON_VALUE` takes them too and answers
  the one value such a path reaches, NULL for none or several. The other
  single-target functions that refuse them in MySQL (`JSON_KEYS`,
  `JSON_CONTAINS`) accept `last` but refuse multi-target tokens (#8).
- Regex uses Rust's linear-time Unicode engine rather than ICU, and a
  backtracking matcher for what that engine cannot express. The
  compatibility surface is literals, alternation, capturing/non-capturing
  groups, quantifiers including possessive ones, anchors, dot, Unicode
  properties and character/POSIX classes, back-references, look-ahead,
  bounded look-behind, atomic groups, comment groups and `\G`. The
  grapheme-cluster escape `\X` and named characters `\N{...}` reject. A
  backtracking match stops with MySQL's timeout error (3699) after 320,000
  saved or resumed alternatives, MySQL's own default limit, counted
  slightly differently: a loop over single characters saves nothing as it
  reads, so `(?=a)a+` over a million characters answers where MySQL times
  out. It also stops with 3699 after 16 million steps plus 64 per byte of
  the text, where MySQL has no such limit and keeps reading. A loop around
  a capturing group or a choice of unequal lengths saves an alternative
  every turn and stops with the stack error (3698) after about 8,000
  turns, where MySQL's `regexp_stack_limit` allows some hundreds of
  thousands. `regexp_time_limit` and `regexp_stack_limit` are not
  settable. Other
  ICU syntax and same-spelling semantic edges are not claimed. Binary-string
  operands reject, patterns are limited to 64 KiB, compiled
  programs to 1 MiB, and literal programs are owned and reused by the compiled
  query. Their conservative memory bound and generated replacement output are
  charged to the per-query ceiling; dynamic patterns are deliberately uncached
  so no program can outlive the row that requested it.
- SQL conversion does not implement legacy single-byte or multibyte encodings
  beyond Unicode encodings. Wide encodings are not accepted as client/result
  wire encodings or local table declarations. Ill-formed wide text can be
  inspected by byte functions directly behind an introducer, but character
  operations reject when it has no valid Unicode representation. Mixed-set
  coercibility and byte-based `GROUP_CONCAT` truncation remain incomplete.
- Explicit `COLLATE` accepts the four replicated profiles
  (`utf8mb4_0900_ai_ci`, `utf8mb4_general_ci`, `utf8mb4_unicode_ci`,
  `utf8mb4_bin`) and maps the
  legacy names onto them - every `*_bin` and `binary` to `utf8mb4_bin`,
  `*_general_ci` and `*_swedish_ci` to `utf8mb4_general_ci`, `*_unicode_ci`
  to `utf8mb4_unicode_ci` - which is exact
  over ASCII and an approximation outside it; other names reject. Because replicated text is stored transcoded to UTF-8, a supported
  `COLLATE` override is accepted even where MySQL would raise a
  charset-mismatch error (e.g. over a latin1-sourced column).
- The `information_schema` client-discovery interpreter rejects CTEs, set
  operations, window functions, derived tables, and metadata relations outside
  the ten served relations. `VIEWS`, `ROUTINES`, and `CHECK_CONSTRAINTS` are
  deliberately empty: the compact replica does not retain source view/routine
  definitions or CHECK expressions.
- `ENUM` values carry their declaration index and order by it, matching
  MySQL. A value not present in the declaration - which a source can hold
  after the column was altered - has no index and stays plain text, so it
  orders lexically against the labelled values rather than being given an
  invented position. Where MySQL hands an ENUM or SET on as a string,
  Pintail does: the column of a set operation (`UNION`, `INTERSECT`,
  `EXCEPT`, a recursive CTE), a scalar subquery, a window function's value
  and a written `ANY_VALUE`. Still different, measured:
  - `IF`, `CASE` and `NULLIF` over ENUM or SET columns answer the chosen
    branch's position in arithmetic, in a comparison with a number, in
    `IN` and `BETWEEN` over numbers, in the numeric functions, in `SUM` and
    `AVG` and as a truth value, as MySQL does. In an `IN` list mixing
    numbers with strings (`IF(c, e1, e2) IN ('label', 1)`) the value is
    compared as text with every member, where MySQL compares it with each
    member in that member's own way. Where MySQL finds the rows by looking
    the value up in an index - a join or a filter against an indexed
    column - it reads the label as a number instead of the position;
    Pintail reads the position there too.
  - `MIN(e) + 0` and `MAX(e) + 0` in a grouped query read the position.
    MySQL's reading follows how it groups: the position where it groups
    through a temporary table, and the label read as a number where it
    reads the groups in index order, under `WITH ROLLUP` or beside a
    `DISTINCT` aggregate. Without `GROUP BY` both read the label. A derived
    table that selects an ungrouped `MIN(e)` or `MAX(e)` hands the label on
    as text, where MySQL's outer query still reads its position.
  - A condition on a derived set operation is tested inside its branches,
    where an ENUM compares by position, when it stands in `WHERE`, reads
    only that derived table, and every branch is a SELECT without
    `GROUP BY`, aggregates, window functions, `ORDER BY` or `LIMIT`. MySQL
    moves such a condition in more cases, and in these Pintail compares the
    label's text above the set operation instead: a branch that groups or
    orders, a derived table selected through another derived table or
    written as a CTE, a condition in an inner join's `ON`, a derived table
    on the optional side of an outer join that the `WHERE` clause turns
    into an inner one, and a comparison with a constant subquery
    (`s = (SELECT 3)`).
- Locale-specific collation profiles remain unsupported, and so do the `NONE`
  and `SYSCONST` coercibility rungs: an expression mixing collations carries
  its resolved one rather than `NONE` (#10).
- `COLLATION`, `CHARSET` and `COERCIBILITY` answer only for expressions whose
  rule is modelled, and refuse the rest by name rather than report the
  collation Pintail compares under. Refused: an expression on the `NONE`
  rung (two columns of different non-binary collations meeting in `CONCAT`,
  `IF`, `COALESCE` and the like); anything on the `SYSCONST` rung (`USER()`,
  `DATABASE()`, `VERSION()`, a system variable); a user variable; an
  aggregate, a window function or a subquery; a column of a derived table;
  strings of two different character sets other than `binary`; a `COLLATE`
  written with a legacy name; an introducer other than `_utf8mb4` and
  `_binary`; `GROUP_CONCAT`, `EXPORT_SET`, `JSON_VALUE`, `LOCATE`, `INSTR`,
  `FIELD` and `REGEXP`; and dates or times meeting in `IF`, `COALESCE`,
  `GREATEST` or `LEAST`.
- `WEIGHT_STRING` returns MySQL's weight bytes for `utf8mb4_0900_ai_ci`,
  `utf8mb4_general_ci`, `utf8mb4_unicode_ci`, `utf8mb4_bin`, their utf8mb3
  namesakes and byte strings. It refuses every other collation
  (`utf8mb4_0900_as_cs` and the single-byte ones included), an argument
  that is not a
  string (a number, a date, JSON, an ENUM or SET column), a string whose
  collation the previous item refuses, and a length, width or count of zero
  or above 1048576. The four-argument form
  `WEIGHT_STRING(str, width, count, flags)` takes flags 0x40 and 0x80 only.
- A case-insensitive regular expression matches a character whose case
  folding is several characters (`ß` and `ss`, a ligature and its letters)
  where the pattern writes a run of literal characters, as MySQL does. A
  pattern that sets its own flags with `(?...)` gets no such folding, and
  a range or negated set containing such a character is untested against
  MySQL.
- `FOUND_ROWS()` and `ICU_VERSION()` are refused. `LAST_INSERT_ID()` is
  always 0 (no statement generates a key) and `LAST_INSERT_ID(expr)` is
  refused. `CURRENT_ROLE()` is always `NONE`. `GET_FORMAT` takes its format
  name as a constant only.
- Date and time text is read in MySQL's delimited and digits-only forms,
  with these measured exceptions. The digits-only form with a `T` between
  date and time (`'20240105T101112'`) is NULL. A time written with `.`
  between its fields (`'2024-01-05 10.11.12'`) reads the instant but
  declares the last field as a fraction, so it prints with extra digits.
  `HOUR`, `MINUTE`, `SECOND` and `TIME` over a `T`-separated date and time
  with text after it follow MySQL's TIME reading only where that text is a
  single zone letter. `CONVERT_TZ` and a comparison of computed text with a
  DATE or DATETIME column do not read a date that other text follows
  (`CONCAT(d, 'Z') = d` is 0 where MySQL answers 1).
- More date and time text MySQL reads and Pintail does not, measured.
  A date written with one-digit parts is read with a 2000s year
  (`EXTRACT(YEAR FROM '1-2-3')` is 1 in MySQL and 2001 here). A clock read
  as a date (`EXTRACT(YEAR FROM '01:02:03')` is 2001 in MySQL), a packed
  number read as a day (`EXTRACT(DAY FROM '11111')` is 1), three-digit
  month and day fields (`CAST('2002-011-012' AS DATE)`), and a packed date
  and time of sixteen or more digits
  (`CAST('2012103123595912' AS DATETIME(6))`) are NULL here. Text of
  twelve characters or more that MySQL first tries as a date and time
  follows that only where a clock can follow the date:
  `CAST('01:02:03    ' AS TIME)` is `00:00:00` in MySQL and `01:02:03`
  here, and `EXTRACT(HOUR FROM '100000:02:03 ')` is NULL there and 838
  here. `EXTRACT(DAY FROM 0.9)` is NULL here and 0 in MySQL.
- An interval of seconds written with more than six fractional digits
  (`INTERVAL 0.9999999 SECOND`) rounds its seventh digit here; MySQL cuts
  it, so the result there ends in `.999999` and here is the next second.
- TIME text written with more than six fractional digits is rounded by
  its seventh digit. MySQL rounds a TIME up when the LAST digit written is
  five or more, whatever the seventh is: `MICROSECOND('00:00:01.12345649')`
  is 123457 there and `MICROSECOND('00:00:01.12345651')` is 123456, and
  Pintail answers 123456 and 123457. Date and time text follows MySQL (the
  seventh digit rounds the sixth). A date and time written as a number
  with a seventh fractional digit (`MICROSECOND(20240101000001.1234565)`)
  is cut at six digits, where MySQL rounds it.
- `DIV` over a bit literal of sixty-four bits whose first is set divides
  the unsigned number (`b'1000...' DIV 1` is 9223372036854775808), where
  MySQL refuses a quotient past the signed range. A negated hex or bit
  literal past 2^53 prints with an exponent (`-0x8000000000000000` is
  `-9.223372036854776e18`), where MySQL prints the same DOUBLE without one.

- A DOUBLE read as a date and time carries the fraction of its shortest
  decimal spelling, where MySQL carries the digits of the binary value: a
  packed fourteen-digit date and time leaves a double too few bits for its
  fraction, so `ADDDATE(20010101235959.9e0, INTERVAL 1 DAY)` ends in
  `.900000` here and `.898438` there.

- `TIME_TRUNCATE_FRACTIONAL` switches a cast to DATETIME or TIME from
  rounding to truncation and nothing else. Date and time text read by a
  function - `EXTRACT`, `SECOND`, `MICROSECOND`, `DATE`, `TIMESTAMPDIFF`,
  date arithmetic, the Unix timestamp conversions - rounds a seventh
  fractional digit in every SQL mode, where MySQL under that mode cuts it:
  `EXTRACT(MICROSECOND FROM '2001-01-01 00:00:00.9999995')` is 0 here and
  999999 there.

- A stored date a calendar rejects, such as February 30th from a source
  running `ALLOW_INVALID_DATES`, takes part in `MIN`/`MAX` as the date it is
  written as, where `MySQL` answers `NULL` for a `MAX` over them. Window
  functions partition and order such a date as written; under
  `NO_ZERO_IN_DATE` `MySQL` partitions and ranks every such date as one
  value, apart from the real zero date. Grouping, deduplication and unions follow `MySQL`'s
  rewrite, except where `MySQL` reads the column through a source index from
  a derived table or CTE it merges, which Pintail still rewrites. Rows
  ingested before these dates were preserved hold `NULL` until they are
  re-ingested.
- How `MySQL` groups and compares a `TIMESTAMP` in the hour a daylight-saving
  zone repeats depends on its plan. Pintail follows the plans observed: an
  intermediate copy by wall clock under `NO_ZERO_DATE`, `NO_ZERO_IN_DATE` or
  `ALLOW_INVALID_DATES` and by instant otherwise; instants when a single
  unfiltered table is read through a covering source index the column leads;
  wall-clock hash joins, and instant lookups when either joined column leads
  a source index. Still different: `GROUP_CONCAT(DISTINCT ...)` under modes
  without those flags merges the two instants; a derived table or CTE
  `MySQL` merges into an index read keeps the copy rule; and under those
  flags `MySQL` rewrites a value it materializes for a subquery, an `IN` or
  `NOT IN` list or an index lookup key to the first of the two instants,
  which Pintail does not, so such joins and memberships can match
  differently there.
- With `ONLY_FULL_GROUP_BY` off, a column that is neither grouped nor
  aggregated reads the first non-NULL value of its group; `MySQL` reads the
  first row's, NULL included.
- Replicas created before zero-date preservation keep their previous
  normalized values until the affected rows are re-ingested.

- `ADDTIME` and `SUBTIME` over text columns return text, so used in
  arithmetic they coerce as a string would (the leading number), where MySQL
  reads the result as a `TIME` and yields its `HHMMSS` number. Over `TIME`
  values and over literals they follow MySQL.
- A table value constructor (`VALUES ROW(...), ...`) takes its column types
  from the `UNION ALL` of its rows, so a column mixing a date or time with
  text or a number across rows is refused where MySQL makes it a string. A
  quantified comparison with one (`x = ANY (VALUES ROW(1), ROW(2))`) does
  not parse.
- A row compared with a subquery that selects every column
  (`(a, b) IN (TABLE t)`, `(a, b) IN (SELECT * FROM t)`) is refused; name
  the columns in the subquery.
- Locking reads are refused rather than run without their lock:
  `FOR UPDATE` and `FOR SHARE` (with or without `OF`, `NOWAIT` or
  `SKIP LOCKED`) and `LOCK IN SHARE MODE`. `SELECT ... INTO OUTFILE` and
  `INTO DUMPFILE` are refused as well.
- `CREATE VIEW`, `ALTER VIEW` and `DROP VIEW` are refused, and a view
  defined on the source is not mirrored: only base tables are.
- There is no full-text search: `MATCH (...) AGAINST (...)` is refused as an
  unsupported expression, and a source's FULLTEXT index is not used.
- These functions are refused as unsupported expressions:
  `JSON_SCHEMA_VALID` and `JSON_SCHEMA_VALIDATION_REPORT`; `ExtractValue`
  and `UpdateXML`; `AES_ENCRYPT` and `AES_DECRYPT`; `COMPRESS`,
  `UNCOMPRESS` and `UNCOMPRESSED_LENGTH`.
- `SET NAMES` and `SET CHARACTER SET` refuse a connection character set
  with error 1210 unless it is `utf8mb4`, `utf8mb3`, `latin1`, `latin2`,
  `koi8r` or `binary`. Refused, measured: `gbk`, `gb2312`, `gb18030`,
  `big5`, `sjis`, `cp932`, `ujis`, `eucjpms`, `euckr`, `cp1250`, `cp1251`
  and `ascii`. A client configured for one of them cannot connect its
  session to its own encoding.
- `DO expr` is not read as a statement. A prepared `SET`
  (`PREPARE s FROM 'SET @x = 1'`) prepares and is then refused at
  `EXECUTE` as a write. `PREPARE ... FROM 'USE db'` is accepted where
  MySQL refuses it (error 1295).
- `CAST(text AS JSON)` reads a number with a fraction or an exponent as
  exactly the double it spells. MySQL's JSON parser lands one unit lower
  or higher for some spellings: `CAST('[1.0e30]' AS JSON)` is
  `[9.999999999999999e29]` there and `[1e30]` here. A document a source
  stored is unaffected: its doubles are kept as stored.
- A table copied by an earlier release keeps the JSON text that release
  stored until it is copied again: a double from 1e15 up that arrived
  through change capture is spelled positionally (`4350000000000000.0` for
  `4.35e15`), and a double the source prints with an exponent may sit one
  unit away from the source's. The first is the same number - it compares
  equal to the new spelling and groups and deduplicates with it - but
  `CAST(doc AS CHAR)`, `JSON_PRETTY` and a digest of the text show the
  stored spelling; the second is a different number. Neither can be
  repaired on read, because the positional text is also how a DECIMAL
  member of that size is stored, so resync a table whose documents hold
  such doubles.
- A set operation of a `FLOAT` and a `MEDIUMINT` column is a DOUBLE, where
  MySQL makes it a FLOAT. A `LEAST` or `GREATEST` that is a
  FLOAT prints a whole number it takes from an integer column with every
  digit, where MySQL prints a FLOAT with six (`-8388610` for `-8388608`).
- A `BIT` key of `GROUP BY ... WITH ROLLUP` answers its bytes where MySQL
  answers the number once it copies the rows (under `ORDER BY`, in a
  derived table). `GROUP_CONCAT` of a `BIT` column joins the digits of its
  numbers, where MySQL joins its bytes unless it sorts them or takes them
  `DISTINCT`, and is refused where it joins a `BIT` value past 127 with
  another column. A string function over `MIN` or `MAX` of a `BIT` column
  reads the digits, where MySQL reads the bytes, and a scalar subquery
  over a `BIT` column answers the number, where MySQL answers the bytes.
- `IFNULL`, `COALESCE`, `GREATEST` and `LEAST` over `BIT` values alone are
  declared BIGINT UNSIGNED, where MySQL declares a `BIT` and sends the
  digits of the number under it. `NULLIF` compares a `BIT` value with a
  hexadecimal literal as a number read from its characters. `GREATEST` of a
  `BIT` value and a date, and `NULLIF` of a date and a `BIT` value, are
  declared as the date, where MySQL declares them text.
- `IF` and `CASE` over `BIT` values of different widths answer every value
  at the widest width (`0x0032` for a `BIT(8)` value beside a `BIT(16)`
  one), where MySQL answers each at its own and converts a byte past 127
  to utf8.
- `IF` and `CASE` choosing between a `BIT` value and a number are a
  number wherever they are computed with, and beside a signed integer or a
  DECIMAL the select item prints the BIT branch as its bytes, as MySQL does,
  under a BLOB column where MySQL declares a DECIMAL and cuts bytes past
  127. A string function over such a
  choice (`CONCAT(IF(c, n, b), '')`) reads the BIT branch as the digits
  of its number, where MySQL reads its bytes.
- `GROUP BY ... WITH ROLLUP` is refused beside `SELECT DISTINCT` and
  beside a window function. `GROUPING()` is accepted in the select list and
  in `HAVING` and refused in `ORDER BY`; name the select item
  (`GROUPING(a) AS g ... ORDER BY g`) instead. With a key named like a unit,
  `GROUP BY day WITH ROLLUP`, `TIMESTAMPDIFF(DAY, MIN(a), MAX(a))` is refused.
  A key of a rollup over a
  join keeps its column's type (YEAR, TINYINT) where `MySQL`'s plan may copy
  the rows first and declare it INT.
- `UUID()` returns a random (version 4) identifier where MySQL returns a
  time-based (version 1) one; length, layout and `IS_UUID` agree.
- A FROM-less subquery whose aggregate reads an outer column
  (`SELECT (SELECT SUM(c)) FROM t`) is the outer query's aggregate in the
  select list, HAVING and ORDER BY. Two forms MySQL answers are refused with
  error 1111: the same subquery in WHERE (`WHERE c = (SELECT MIN(c))`), and
  one that mixes such an aggregate with one reading no column
  (`(SELECT SUM(c) + COUNT(*))`).
- With a FROM, an aggregate over columns of the outer query alone is
  evaluated in the subquery, where MySQL evaluates it in the outer query:
  `(SELECT SUM(o.x) FROM t WHERE ...)` can answer something else than MySQL,
  or answer where MySQL reports error 1242.
- A select alias used inside a subquery of an `ORDER BY` key,
  `ORDER BY (SELECT MAX(w.id) * k FROM w)`, is read as the outer query's column
  `k` if that has one, and the rows can come in another order than in MySQL.
- `ORDER BY` of a set operation takes some keys that MySQL refuses with error
  1250: `ORDER BY l.k`, with `l` another table, sorts by the output column `k`,
  and a column that an `EXCEPT`, an `INTERSECT` or a grouped first query does
  not return is accepted, or fails with an internal error.
- `COUNT(DISTINCT x)` over an expression that reads no column and differs
  from row to row (`UUID()`, `UUID_SHORT()`, `RAND()`) counts every row.
  MySQL's answer depends on its plan: 1 in an ungrouped query, every row
  under `GROUP BY`.
- The clock functions take no fractional-seconds argument: `NOW(6)`,
  `SYSDATE(3)`, `CURRENT_TIMESTAMP(6)`, `UTC_TIMESTAMP(3)` and the rest are
  refused.
- A DATE or DATETIME looked up in a subquery that selects a number column
  (`d IN (SELECT n FROM t)`) is compared with the numbers as text and
  matches none, where MySQL reads them as dates. Compared with `=`, or
  with the numbers written out in a list, it matches.
- `ROUND` or `TRUNCATE` of a DOUBLE whose result is past the double range
  (`TRUNCATE(1.7976931348623157E+308, -12)`) is refused as out of range.
  MySQL holds an infinity there, which it prints as `0`.
- A computed DOUBLE past the BIGINT range read as an integer (`-1e30`,
  `x * 1e300`) is refused with error 1690 where a function argument or a
  `CAST(... AS SIGNED)` reads it, as in MySQL. Read by a bit operator
  (`-1e30 | 0`) it answers the end of the range, where MySQL refuses it
  too. The error names a DOUBLE literal by its shortest spelling
  (`-(8.381922e307)`), where MySQL repeats it as written.
- The negation of an unsigned constant is typed DECIMAL whatever its
  value, where MySQL types it BIGINT when the value fits one
  (`-CAST(5 AS UNSIGNED)`); the answer is the same number.
- Text read as an integer amount by `MAKETIME` or an interval stops at the
  top of the signed range when it is a stored column and wraps past the
  unsigned range when an expression computed it, as in MySQL. A column of
  a derived table counts as stored here, where MySQL counts it by how it
  resolved the derived table; the two differ only for text of more than
  nineteen digits.
- A row compared with a subquery (`(a, b) = (SELECT x, y ...)`) is refused
  when the subquery refers to the outer row and also uses `DISTINCT`,
  `GROUP BY`, `HAVING`, `ORDER BY`, `LIMIT` or a set operation.
- `INTERVAL(N, N1, ...)` finds the first listed value above `N` in list
  order; over a list of more than eight constants that is not in ascending
  order MySQL, which searches such a list by halving, can answer another
  position.
- `STRCMP` compares a DATE, DATETIME, TIMESTAMP or YEAR column by its text
  with a text column, another such column, or a string constant that reads
  as a date, and a TIME column with a text or TIME column. It rejects every
  other date, time or JSON argument: MySQL's answer there does not follow
  the text the value prints as (`STRCMP(t, '01:30:00')` is -1 for a TIME
  column holding `01:30:00`, and `STRCMP(d, 20240115)` is 1 for every DATE),
  so Pintail refuses rather than answer by the text. A date-like constant
  MySQL reads leniently (`'2024-01-15x'`) is refused too.
- Pintail maps an empty scalar-subquery result to `NULL`. During oracle development, MySQL 8.4's constant `SELECT` with `LIMIT 0` produced a special-case result that did not follow this behavior; that MySQL-only corner is excluded from the common-workload corpus.

- A replica created while source `DECIMAL` columns above precision 38 mapped
  to text keeps them as text, without exact-numeric semantics, until that
  table is re-snapshotted.

- `UUID_SHORT` identifiers are not coordinated across servers or restarts within the same second.
- `max_allowed_packet` is always its 64 MiB default: `SET GLOBAL max_allowed_packet` is accepted and changes nothing, so string functions answer NULL with warning 1301 past 64 MiB even where a MySQL server whose limit was raised builds the value.
- A JSON constructor or modifier (`JSON_ARRAY`, `JSON_OBJECT`, `JSON_SET` and the rest) whose text passes `max_allowed_packet` is NULL wherever it is used. MySQL applies the limit only when the document is read as text, so a JSON function reading it as a document (`JSON_LENGTH(JSON_ARRAY(...))`) still answers there.
- `REGEXP_REPLACE` builds its result at any length. MySQL refuses a result with replacements whose UTF-16 form is longer than `max_allowed_packet` with error 3684, and cuts short some results just under that length.
- A `JSON_TABLE` column is an integer type (`TINYINT` to `BIGINT`, signed
  or unsigned, and `BOOLEAN`), `DECIMAL`/`NUMERIC`, `FLOAT`, `DOUBLE`/`REAL`,
  `CHAR(n)`, `VARCHAR(n)`, one of the `TEXT` types, `JSON`, `DATE` or
  `DATETIME(n)`. A `TIME`, `YEAR`, `TIMESTAMP`, `BIT`, `ENUM`, `SET`, binary
  string, spatial or unsigned `DECIMAL`/`FLOAT`/`DOUBLE` column rejects, and
  so does an `EXISTS PATH` column declared `JSON`, `DATE` or `DATETIME`. A
  `DATE` or `DATETIME` column reads a string as `CAST` reads it.
- A `JSON_TABLE` document reads columns of the relations written before it
  in its own `FROM`. One that reads a column of an enclosing query - the
  table function inside a correlated subquery, as in `SELECT (SELECT SUM(v)
  FROM JSON_TABLE(t.doc, ...) AS jt) FROM t` - rejects; written beside `t`
  in the outer `FROM`, it answers. The same holds inside a `LATERAL`
  derived table: a table function there whose document reads a column to
  the derived table's left rejects. Inside a parenthesized join group it
  reads the relations of that group only, and a `LEFT JOIN JSON_TABLE(...)
  ON` whose condition holds a correlated subquery rejects.
- A failing `JSON_TABLE` reports MySQL's message for a missing value, a
  value out of range, an array or object in a scalar column, a value that
  does not cast and a default its column cannot hold, under error 1064
  rather than MySQL's 3665, 3669, 3666, 3156 and 1067. A document or
  `DEFAULT` that is not JSON is refused with this engine's parse reason
  where MySQL quotes its own, also as 1064 rather than 3141; a missing
  alias, a duplicate column name and a document of a non-string type are
  1064 rather than 3667, 1060 and 3146. An invalid path is MySQL's 3143.
- `JSON_TABLE` accepts `NESTED` without the `PATH` keyword, which MySQL 8.4
  refuses as a syntax error.

### Planning and execution

- A grouped `COUNT` over an equality join with a right side of up to about a
  million rows is counted without making the pairs, and then reads that side
  whole however few left rows there are, unless the left side is one table
  under filters whose rows, or whose listed integer keys, are certain to be
  few beside the right table's, and the join has a plain integer column, or
  text of one collation, among its keys. A left side that is itself a join, a
  derived table or a polled table with a second unique key does not count as
  such, and nor does a join by `<=>`.
- A set operation copies each text column that is not simply a stored one, as a
  computed text or an ENUM or SET, once per branch, about 10 ms per 100,000
  rows. The copy is what makes an ENUM read as text above a set operation, as
  in MySQL.
- Concurrent query execution is bounded (`--max-concurrent-queries`,
  default four times the core count with a floor of sixteen). Past the
  bound a query waits up to two seconds for a slot and is then refused
  with `MySQL` 1040 on the wire or HTTP 503, so overload becomes
  backpressure rather than unbounded queueing. The bound is what keeps
  tail latency flat under load; the cost is that median latency rises
  once the queue engages, because admitted queries may wait for a slot.
  Measured in `tests/load/results.md`.
- Connections and prepared statements are bounded separately from query
  execution (`--wire-max-connections`, default 1000; per session
  `--wire-max-prepared-statements`, default 1024, plus 16 MiB of retained
  statement text), refusing with `MySQL` 1040 and 1461. The ceilings are
  a count and a byte figure, not a memory reservation: session state is
  still outside the query memory budget. What that costs is measured in
  `tests/load/results-sessions.md` - 1000 idle authenticated connections
  moved resident memory by under 7 MB at peak, and 51,200 held prepared
  statements by about 4 MB resting, so at the default ceilings a client
  that fills both holds well under 200 MB of session state before its
  first query. Measured on macOS/arm64 without the container's jemalloc
  purge settings; a Linux reading is expected to be lower, not higher.
- The process-wide memory budget (`--total-query-memory-limit-bytes`)
  defaults to three quarters of host memory, and to unbounded when host
  memory cannot be read rather than guessing a ceiling. It
  reports exhaustion as `server memory limit exceeded` rather than
  `query`; spilling operators treat both alike and spill, so the budget
  degrades a query to disk before failing it. Charged are the memory of
  operators and, beyond the first 8 to 16 MB of each statement, its syntax and
  plan. Batch decode buffers, stacks and per-connection session state are
  outside it, so the budget does not bound the whole process resident set. The encoded, wire-ready copy of a
  result set - built after the tracker is released - is held to the
  per-query ceiling as a byte bound, not charged to the process budget;
  a result whose encoded form alone exceeds `--query-memory-limit-bytes`
  is refused as a memory-limit error.

- Text keys, numeric/string coercions, out-of-range signedness conversions,
  synthetic append-row IDs, undeclared mappings and composite keys remain
  correct but deliberately skip physical range pruning.
- A snapshot containing only one relevant segment has no smaller storage
  morsels to parallelize.
- Views below 65,536 candidate rows use the simpler materialized merge path,
  which remains covered by the query memory ceiling.
- A window partition, including its frame state and computed values, must fit
  within the per-query memory ceiling. A larger partition is refused.
- A single merged `GROUP_CONCAT` or `JSON_ARRAYAGG` state and its finished
  value must fit within the query ceiling. `JSON_OBJECTAGG` has no spilled
  state encoding.
- External `IN` membership probes scan one hash partition, held in memory
  after its first probe while a budget allows; a partition too large for
  that budget is re-read from its file for every probe. Highly skewed sets
  can require quadratic comparisons across many probes; mixed-type and
  exact-decimal comparisons use a common partition to preserve coercion
  semantics. A correlated external set is rebuilt for each uncached outer
  tuple. One value and its comparison scratch must fit in the query budget.
- `SUM` and `AVG` over a decimal quotient (`AVG((a + b + c) / 3)`) can
  differ from MySQL in the last digits. MySQL's answer depends on its plan:
  a grouping it streams in index order folds each quotient at full internal
  precision, while a grouping through a temporary table first stores each
  quotient at the division's result scale (dividend scale plus
  `div_precision_increment`). Pintail always folds the stored quotient, the
  temporary-table answer, so a query MySQL happens to answer by streaming
  can differ from it from the fifth decimal place on.
- A grouped `SUM` or `AVG` over a `DECIMAL` whose total passes 65 digits
  answers the exact total. MySQL, where it groups through a temporary
  table, keeps the running total in a 65-digit column and holds it to that
  column's largest value row by row, so its answer depends on the order of
  the rows and is not the total. An ungrouped total agrees with MySQL.
- A double `SUM`, `AVG`, `STDDEV` or `VARIANCE` can differ from MySQL in its
  last digits where MySQL reads the rows in an order of its own:
  `WITH ROLLUP` and other groupings MySQL sorts first, and a join MySQL
  reorders. A group spilled to disk under the
  memory ceiling is combined from its runs' partial results, not row by
  row.
- A grace join partition that cannot be reduced by hashing replays its
  build rows for each probe row: what a quarter of the ceiling holds is
  read from the file once, and the rest is re-read per probe. This can
  require quadratic comparisons when many distinct keys collide through
  every hash pass. One candidate pair, its normalized keys, and its
  residual predicate must still fit.
- A join that spills can still fail with the memory error when one of its
  partitions only just fits the memory that is left.
- The correlated join `ON` fallback replays the right side once per left
  row; it has no cardinality-based side selection. Each candidate pair and
  its dependent inner execution must fit within the remaining query budget.
- Spill storage is bounded by `query.spill_limit_bytes` plus the process-wide
  `global_spill_limit_bytes`; exhausting either limit fails the query before
  the write crosses the ceiling.
- Dependent correlated execution can rerun its inner plan for each outer
  row when memoization is unavailable.
- A cross join holds every input after the first in memory; only the first
  streams.
- `JSON_TABLE` holds the rows of one input batch's documents in memory
  until they are handed on, and a single document's rows all at once: they
  are charged to the query's memory ceiling and never spill, so a document
  whose expansion does not fit fails the query. The planner has no estimate
  of how many rows a document yields and assumes one per input row, and a
  predicate on the table function's own columns is applied after the rows
  are produced.
- Aggregation runs below a join only for a GROUP BY over inner joins whose
  `SUM`, `COUNT`, `MIN` and `MAX` all read one base table of at least 50,000
  rows, grouped and joined on integer or temporal columns. Outer joins, text
  join or grouping keys, `AVG`, float sums, `DISTINCT` aggregates and
  ungrouped queries join every row first. The choice is a size rule, not a
  cost comparison, and it does not use the key's distinct-value count.
- `EXPLAIN ANALYZE` scan counters accumulate work from all executions of a
  stable table in the statement, including uncorrelated subqueries.
- Grouped sub-cubes and predicate-covered blocks are not covered by the
  persistent per-segment SMA fold.
- A missing `FLUSH TABLES WITH READ LOCK` privilege can be allowed explicitly,
  but worker start instants can then differ and the result reports the degraded
  guarantee. The same degraded start applies when a source table stays in use
  (a `LOCK TABLES` holder or a long query) for the two seconds a copy waits
  before taking the lock.
- If the connection that holds that lock is lost without the source noticing,
  every write at the source waits until the source ends the session, after its
  `wait_timeout`, which is eight hours by default. `KILL` of that session at the
  source ends the wait at once.
- A table without a key whose engine has no transactions (`MyISAM`, `Aria`,
  `MEMORY`, `ARCHIVE`, `CSV`) holds a
  row twice if the row was inserted between the release of that lock and the
  moment the copy read the table. Nothing shows it. A resync of the table while
  nobody writes to it corrects it.
- When a copy of the whole database ends in an error, the tables it had
  finished stay as of that copy and the others are copied later. The tables
  are of different moments until the stream has caught up, or, under polling,
  until each has been polled.
- A table without a key is copied over one connection in `LIMIT`/`OFFSET`
  pages. The source reads the rows before each page again, so the cost of a
  large one grows with the square of its pages.
- PTSEG v1 uses existing physical carriers: narrow integers use 64-bit values,
  `Float32` uses the 64-bit float carrier, and decimal/temporal/JSON values use
  canonical UTF-8.
- ENUM and SET snapshot values are textual. Virtual generated columns replicate from
  `MySQL` (5.7 and 8), which writes them into every row image. `MariaDB`
  leaves their value out of UPDATE after-images, so there they are skipped
  with a probe warning; the wider images it does write decode by source
  ordinal around the gap.
- Spatial columns are retained byte for byte in MySQL's internal format (the
  four-byte SRID, then WKB) and have no spatial index: a spatial predicate
  scans. The spatial functions compute on the Cartesian plane (SRID 0) only.
  Over SRID 4326 only reading, writing, the accessors and
  `ST_Distance_Sphere` answer; `ST_Distance`, `ST_Length`, `ST_Area`, the
  relational predicates and `ST_Envelope`/`ST_Centroid` are refused (error
  1235) rather than computed on the plane, since `MySQL` measures them on the
  ellipsoid. Every other SRID is refused for every function.
- `ST_Contains`/`ST_Within` are refused when the container is a line and the
  contained geometry is a line or a polygon, or when the container mixes
  points or lines with polygons. The set operations (`ST_Union`,
  `ST_Intersection`, `ST_Buffer`, ...), `ST_Overlaps`, `ST_Touches`,
  `ST_Crosses`, `ST_Equals`, `ST_IsValid`, `ST_Simplify` and the geohash and
  `ST_Transform` functions do not exist.
- A spatial function's result column reports as a binary string, not
  `GEOMETRY`, in result-set metadata.
- Progress row estimates use `information_schema.TABLES.TABLE_ROWS`, which is
  approximate for InnoDB.

- `INTERSECT ALL` answers the multiset intersection. MySQL 8.4's answer can
  be smaller for an input with duplicate rows that outgrows
  `set_operations_buffer_size`: its hashed set operation loses copies there,
  and with `hash_set_operations=off` it answers as Pintail does.
- `LEAST` over a DATE or DATETIME and a number or text no date can be read
  from answers NULL. MySQL raises a warning and answers the unreadable
  argument as written (`LEAST('1', d)` is `1`). `GREATEST` of the zero date
  and such a number answers the zero date, a number of three to five digits is
  read as a date by both, and the column is declared DATE or DATETIME, where
  MySQL declares text.
- `ABS` of a DATETIME with fraction digits keeps them exactly
  (`20010101102030.999`). MySQL computes it through a DOUBLE and can answer
  the value rounded in its last fraction digits (`20010101102031.000`).

## CDC engine

- A `TINYINT(1)` column - which is what `BOOLEAN` and `BOOL` declare - is
  mirrored as a truth value. A source row holding any other number in it
  (`2`, `-1`) reads back as `1`, from the first copy and from change capture
  alike.
- A source whose table names are case-sensitive can hold two tables whose
  names differ only in case (`T1` and `t1`). Neither is streamed or queryable:
  a query naming either is refused as an unknown table, and every other table
  in the database keeps replicating. Once one of the two is dropped, the other
  is copied and followed under its own name, and the rows that were kept of a
  dropped `T1` go when `t1` is copied.
- The binlog decoder is pinned to a fork. Published `mysql_common` panics
  on a transaction-payload header whose field id or compression type falls
  outside the range it narrows to, and `mysql_async` decodes those events
  inside its own stream, so no guard on Pintail's side can prevent it. The
  fork returns an error there instead. Until the fix lands upstream the
  crate resolves from git rather than crates.io, which puts it outside
  `cargo audit` and Dependabot; upstream 0.38 still carries both unwraps.

- The supervisor runs finite catch-up cycles on a five-second cadence, so a
  newly committed event may wait for the next cycle.
- MariaDB GTID text is captured for diagnostics, but `mysql_common` 0.37 does
  not encode MariaDB's GTID dump request, so MariaDB 11 resumes from the
  file/position captured alongside its GTID.
- On tables without a primary or safe UNIQUE key, UPDATE and DELETE have no
  stable source identity, so they enter the DLQ and mark that table
  `needs_resync`. Pintail never applies a before-image to an arbitrary matching
  duplicate. All mutations for that table in the affected source transaction
  are discarded; mutations for other, independently keyed tables may commit as
  the shared source checkpoint advances, so cross-table atomic visibility is
  not promised while a keyless table is quarantined.
- Keyless CDC is insert-only between snapshots. Inserts use a deterministic
  append identity and are idempotent across reconnect/replay. The first UPDATE
  or DELETE requires a whole-table generation rebuild: `quarantine` waits for
  an operator resnapshot, `auto_resync` recopies that one table, and `reject`
  refuses the source during probe. Rebuilding from one source snapshot restores
  exact duplicate multiplicity; Pintail deliberately does not infer candidate
  identities or use collision-prone row fingerprints.
- A keyless table is copied only under the global read lock. That lock is not
  attempted while any table on the source is in use, because a pending one
  queues every write behind it, so on a source that is never briefly idle such
  a table is left uncopied and flagged `needs_resync` until an attempt finds
  the source quiet. Keyed tables copy either way: the replay that follows the
  copy upserts them, while a keyless table's rows are identified by where they
  arrived in the stream and would be held twice.
- A source charset outside utf8mb4/utf8mb3, ASCII and latin1 (cp1252) is
  quarantined through the DLQ.
- Grouping by a case- or accent-insensitive column reports one of the equal
  spellings, not necessarily the one MySQL reports. Both engines agree on the
  grouping and on the counts; each returns the spelling its own scan reached
  first, and the scans do not share an order. MySQL does not define which it
  returns either.
- `SELECT DISTINCT YEAR(d) AS y FROM t ORDER BY YEAR(d)` is refused with error
  1064: without a `GROUP BY`, `ORDER BY` does not find a selected expression
  again once it has an alias. Sort by the alias. With `GROUP BY ... WITH
  ROLLUP` an `ORDER BY` expression over a key or an alias, such as `y + 0`, is
  refused too; sort by the alias alone.
- That a grouping key determines the other columns of its table is not known
  through a derived table or a CTE. `SELECT COUNT(*) AS v .. FROM (SELECT id, v
  FROM t) d GROUP BY d.id ORDER BY d.v` sorts by the count, where MySQL sorts
  by `d.v`, and a select list that reads `d.v` is refused with error 1055.
  Add `d.v` to the `GROUP BY`.
- A `GROUP BY` dependence that runs through a table's SECOND unique index,
  through a derived table's or view's own keys, or through a `UNION` branch is
  not detected: the replica keeps one key per table, and a derived layout
  carries none outward. Such a query is refused where MySQL answers it.
- A `BIGINT` compared with a binary string of more than fifteen digits is
  compared as a double, so neighbouring numbers are equal. MySQL compares some
  of these exactly.
- Text of two different collations compared across a subquery's boundary can
  be compared under the wrong one. That covers a scalar subquery, `IN`,
  `EXISTS`, `LATERAL`, `ANY`, `ALL`, and functions over both sides: a
  case-insensitive column beside a `_bin` one may match every spelling, or
  miss some. A literal compared with a scalar subquery, `ANY` or `ALL` is
  compared under the connection's collation, not the subquery column's. The
  same comparison in a plain join is right. `COLLATE utf8mb4_bin` on the
  case-insensitive column in the comparison, or around the scalar subquery,
  gives MySQL's answer; written on another column it may not.
- An argument list mixing column collations is resolved only where the answer
  cannot depend on argument order. MySQL folds `IN`, `COALESCE` and similar
  lists pairwise left to right, so `general_ci_col IN (bin_col, ai_ci_col)`
  resolves to `utf8mb4_bin` there while the same list in another order is an
  illegal mix. Pintail refuses any mixture that keeps more than one
  non-binary collation after the charset step, including the orders MySQL
  answers.
- `ALTER TABLE ... CONVERT TO CHARACTER SET` is treated as metadata-only.
  Stored values are decoded characters rather than source bytes, so a
  conversion that preserves them changes only the collation. A conversion
  MySQL cannot represent losslessly - narrowing utf8mb4 to a charset without
  those characters - does change values, and the replica keeps the originals
  until the table is resnapshotted.
- Change capture by GTIDs needs `gtid_mode = ON`. Under any other mode nothing
  is read, the tables answer with the rows they have, and the status says so in
  `waiting_for_source`. A source that is to stay in another mode has to be
  polled. Under polling the copy of a single table is refused for as long, if
  the account lacks `REPLICATION CLIENT`.
- A transaction that was written without a GTID costs one copy of everything once
  `gtid_mode` is `ON` again, where the mirror finds it in the log.
- A source that was seen under another mode costs one full copy each time the mode comes
  back to `ON`, whether or not something was written meanwhile. The steps of a change
  are one time, however long they take, if `ON` is not seen in between; a mode that goes
  away during the copy costs one more. While the mode is not `ON` nothing is copied for
  that, where release 0.1.9 copies everything at each look. A forced snapshot, or the
  copy of one table, is made all the same, and the mode counts as seen then.
- Where several servers answer at one address and one of them was seen under another
  mode, that is one full copy from each that answers afterwards, until that one has been
  copied itself: a switch to another one and back costs two. A server that stays without
  `ON` costs one at each change of server, also while it lags behind, for which release
  0.1.9 only waits. After a copy of everything for any other reason, from another server
  than the one that was seen, the rest are copied again as well when they answer. One
  look at a server that has nothing to do with the source is enough for that, as by a
  wrong address: a new replica looks the same.
- A copy has what the server has that it is taken from, and a replica can lack rows that
  were written without a GTID, for good and without an error. One that reads by GTIDs,
  with `SOURCE_AUTO_POSITION = 1`, begins in the last file of the log before which it
  has every GTID: what stands without a GTID in the files before that one is passed
  over, whether or not they were purged. Only where the file it begins in, or a later
  one, has such a transaction does it stop, with error 13114 on MySQL 8.0 and 8.4. If a
  replica that lacks such rows answers at the address of the source, and a copy is made
  from it for a mode that was seen, the rows go from the mirror too, although they were
  here before. No GTID tells of that, so nothing is said, and they can stay away when
  the other server answers again. Release 0.1.9 can keep them. A forced snapshot from
  the right server alone does not help where the replica, or any server but the right
  one, was ever seen without `ON`, also if it was copied since: the replica is copied
  from again when it answers next, and the rows go again. First repair the replica or
  take it out of the address, then see that `gtid_mode` is `ON` on the right server, and
  then take the forced snapshot from that one.
- A log file that holds transactions with and without a GTID, as a replica writes it
  under a permissive mode, can cost one full copy more. The log of Pintail gives the
  reason of each.
- A transaction without a GTID is missed without a word where the mirror did not see the
  mode and could not find it in the log, as in releases 0.1.6 to 0.1.9: in a file that
  was purged, removed or cut short before the mirror looked, or that the source cannot
  open; before `RESET BINARY LOGS` or a change of the log's base name; on another server
  before a switch to it; between a copy by an account that lacks `REPLICATION CLIENT`,
  or one that could not ask the log when its file was begun, and the first change after
  it; or before the first start of a release that keeps the place, if the file is gone
  by then. Servers that answer in turn at one address, with rows that not all of them
  have and that were written without a GTID, are copied once each for it and no more: a
  row that only some of them have can be missing while one of those answers, where
  release 0.1.9 can have kept it. A table that was copied by itself from a server
  without such a row lacks it at the others too, as in release 0.1.9. Take a forced
  snapshot then, once every server at the address has the rows, as above. An upgrade
  does not bring back what an earlier release has missed.
- Where the source goes on in a later log file, the files in between are looked through
  for such a transaction once, on a second connection, for up to 15 seconds or half of
  the stall limit of the stream, whichever is less. What is written meanwhile arrives
  after that. Where the look cannot be made or does not get through, for whatever
  reason, the mirror goes on without it, as earlier releases do. A source that purges
  each log file as soon as nobody reads it, as managed servers do, an account with few
  connections, as below, or a proxy that never allows a second one does not get it. The
  log of Pintail warns of that once a day at most, and again after a restart: take a
  forced snapshot if `gtid_mode` was not `ON` lately.
- An account that has one connection and no more is not read on after the source began
  a new log file between two looks, as in earlier releases: whether that is still the
  same log is asked on a second one. A stream that sees the new file begin goes on.
- An account with a `max_user_connections` of 1 to 15 gets no look at the log for
  transactions without a GTID, and no question before a copy, but for one short look at
  when the log file was begun: they could take the connection that the stream itself
  needs at a new log file. Give it 16 or more, or no limit: with 16 a mirror goes on at
  each new log file where the source closes a connection as Pintail does. Pintail needs
  up to 8 at one time at a new log file, and up to 9 for a copy of several tables. The
  others are for streams that it has closed and that the source still counts, and for a
  second database that is read by the same account. The limit is all that is asked: what
  other programs hold on the account is not known.
- With a limit of 2 a mirror stops at a new log file if another failure was on record
  just then, and stays so until the limit is raised. Behind a proxy that does not close
  the other side, the source counts the streams that were closed for up to a minute, and
  not even a limit of 16 is enough where new log files follow each other quickly and
  much of the log was left unread: the looks fail with error 1226 until enough of them
  have ended. Give an account behind such a proxy no limit. Both are so in release
  0.1.9.
- Behind a proxy that leads the second connection to another server than the stream,
  with the same `server_id`, a transaction without a GTID in the log of that one costs
  a copy of the source. The rows are right.
- A source that was reset, and gives the numbers of its transactions out again, is
  read on without a question where the file that a stream opens does not tell it from
  the source it was, as in earlier releases. That is so where it counts every
  transaction that was read here as purged, as an ordinary source does after a purge,
  or after its log was started over and its history put back; where the last file that
  was read is not there any more and later ones are; where that file was opened once and
  no more; and where the mirror has read none of the files it has now.
- Before everything or a table is copied, the log is asked once more: if it has the
  file that the mirror stood in, begun at another time, and transactions that were read
  here are in it again, somebody is asked. That is the one question that release 0.1.9
  does not ask. Where the log does not have that file or cannot be asked, the copy is
  made. The question comes with nothing lost where the log was started over and has by
  now what was read here from another server, or where a clone sends the stream now and
  then. It comes as well at a switch back to a server that was rebuilt under its name
  from a backup, got what it lacked from another server and was promoted: it does not
  say any more where it has that from. Confirming the source in the status, or a forced
  snapshot that names it, ends that.
- A source that is read by file and offset, as MariaDB, is copied again where it begins
  a new log file and purges the one before between two looks, although all of that was
  read, as in release 0.1.9: the offset is all there is to go on from. Let the source
  keep its log files for some hours, by `binlog_expire_logs_seconds` or the retention of
  the managed server.
- Once the log of a source has raised that question, it stays open until a forced
  snapshot that names the source answers it, or until the log takes it back. The log
  does so only when the places that were read in it are there and their files began when
  they did. A server that was started over and told of its history again does not say
  so, as one that was rebuilt from another history can say the same. A log that has
  purged those files cannot take it back any more, also where the question was a
  mistake. That holds for a source that is read by GTIDs and for one that is read by
  file and offset, and whichever server answers in between. While another one answers,
  replication goes on with that one and the database can read as caught up; the status
  names the server in question, and rows that were written there can be missing. A
  forced snapshot from another server does not end the question. If the server in
  question is gone for good, only a reset of the database does, which copies everything
  again. On MariaDB, where a server is known by its address alone, a wrong one can stay
  named in the same way after the connection was corrected. A file that is not dated, or
  that the mirror had not read before, takes nothing back by file and offset. While the
  question is open, each look asks for the older files that were read there from their
  first byte.
- A source goes on sending its log for up to a minute where Pintail has closed the
  connection and a proxy between them does not close the other side, and keeps the file
  from being purged meanwhile. That is so for the stream itself, where much of the log
  was left, as in earlier releases. The connection of a shorter look at the log is ended
  by a `KILL` of its own number, unless the source does not say who it is or the account
  has a `max_user_connections` of 1 to 15.
- The question also comes, with nothing lost, where a log was started over and
  has come to a file of the same number as one that was read, begun at another time,
  after the mirror has followed the new log from a file whose number it had not met.
- Where the source cannot open the last file of its log, nothing is read and nothing is
  copied until it can. The tables keep the rows they have, and the error is in the
  status of the database: release 0.1.9 could copy everything at every look instead. A
  new log file ends that at the cost of one copy, but not on MariaDB, which does not
  list its files while it cannot open one of them: there the file has to be readable
  again, or be purged.
- A copy of everything that a restart of Pintail cut short begins anew with the
  server of that name, without a look at its log. If the source was reset
  between the two, and has kept its name, it is copied without a question.
- Going back to release 0.1.9 and then forward again costs one copy of everything from
  each server that answers then, where one was ever seen under another `gtid_mode`, as
  0.1.9 does not say what it copied, and from where. An open question about a source is
  asked again only if its log still shows the reason. If 0.1.9 copied a single table
  meanwhile and then read nothing, that copy is not noticed, and the table can lack what
  was written elsewhere without a GTID.
- When one table is copied by itself, and another server answers than the others were
  copied from, the table has what that server has. What another one wrote without a GTID
  can be missing from it, whether or not that one was seen under another `gtid_mode`,
  and it stays so until everything is copied again, as in release 0.1.9. Take a forced
  snapshot then, once every server at the address has the rows. A full copy that was
  still to come for such a server is made all the same.
- A DSN whose `pool_max` is not larger than the number of copy workers (four,
  or `PINTAIL_SNAPSHOT_WORKERS`, or the tables copied if those are fewer) must
  not be used: the copy waits for a connection without end, and it can hold the
  global read lock meanwhile, so that every write at the source waits until the
  copy is cancelled or the source ends the session after its `wait_timeout`,
  eight hours by default. Leave `pool_max` out, or set it to 10 or more.
- A table whose conversion was not recorded, as by the releases from 0.1.7 up
  to the candidates of 0.1.8 or where the statement was kept out of the binary
  log, stores new text garbled until it is resynced. Under change capture such
  tables are named in the log and in their status (`resync_advised`), but only
  once the mirror has caught up twice since its start, which it does not know of
  itself where the account lacks `REPLICATION CLIENT`. A table that differs in
  its collation alone is not named, and one that was renamed since the source
  was asked not before the next start. After a cycle that copied everything and
  then failed, the advice stays until the next start or copy.
- `binlog_row_metadata` may be MINIMAL or absent (MySQL 5.7, MariaDB): column
  identity is then ordinal against the probed schema, enum/set labels and
  charsets come from probed declarations, and unsigned integers are
  reinterpreted at their declared width because MINIMAL row events omit the
  SIGNEDNESS field. `binlog_format=ROW` and `binlog_row_image=FULL` are hard
  requirements; a non-FULL row image demotes the source to polling.
- A schema change that never reaches the stream as DDL copies the table
  again, by itself: the source's present shape is no evidence of the shape
  the row images were written in, so none is read by a guess.
- File/position versions support a 16-bit numeric file suffix, a 32-bit
  event offset and a 16-bit intra-transaction mutation ordinal; a source
  transaction above 65,535 physical mutations fails explicitly in that mode.
  Under GTID a transaction's size is not limited, and the GTID sequence plus
  the version slots large transactions ran on into must fit 40 bits.
- Automatic purge recovery is database-wide and attempted once per runner
  invocation, resetting every included target, because one global source
  coordinate cannot safely advance while a table retains an unfillable gap.

## DDL and polling

- Polling cannot reproduce intermediate states that exist entirely between
  cycles. Hard deletes and updates below the saved cursor can remain stale
  until scheduled reconciliation; a secondary-UNIQUE collision can trigger
  earlier targeted repair.
- Count/MAX tokens are diagnostic only, so Pintail still performs an inclusive
  cursor-boundary read, an aggregate-chunk comparison, or a read of the whole
  table where it has no key, when the token is unchanged — at the cost of
  source-side check queries on every scheduled sync.
- Every poll of a table with a key holds all of the table's rows here in
  memory. A full comparison of one with a cursor holds the rows it reads from
  the source beside them. Large polled tables therefore need memory
  proportional to their row data.
- After an upgrade from 0.1.8-rc5 or older each polled table of a source
  whose own time zone is not UTC, or whose character set is not utf8mb4, is
  compared in full once. A table whose key has a text or other non-integer,
  non-binary column, or a `TINYINT(1)` one, or that has a soft-delete column
  set, is held in memory for it, and the tables after it wait. A database with
  300,000 rows under a text key and as many in a second table took 11 s, and
  942 MB of memory at its peak where the earlier release had taken 427 MB.
- A `TINYINT(1)` column is read as a boolean, in a key too: rows of a table
  that differ only in numbers other than 0 there are one row here, and a
  delete of one of them removes it. The source has no index in that order, so
  a full comparison of a table with other numbers than 0 and 1 in its key has
  it read and sort the table once for every 10,000 rows.
- An `ENUM` value that was not in the declaration reads as nothing, as a
  declared empty label does, and a `SET` with an empty member reads as one
  without it: rows of a table that differ only in that are one row here.
- Where the source has more than 10,000 rows that such a key can share with
  others, a full comparison under change capture of a table with text in its
  key does not hold them together: rows with one key that lie pages apart are
  written one after the other each time, and a reader can see the earlier one
  until the page of the last is done.
- MySQL finds the rows of one `ENUM` or `SET` value by a range, and the next
  value only by reading the key's index from its start. A copy or a full
  comparison of a table with such a column in its key does so once for each
  value, or for each page where a page holds several: a copy of a million rows
  in 100 pages examined 4.5 million under an `ENUM` of 6 labels, and 51.5
  million under a `SET` with 4,096 values in use.
- A table with an `ENUM` or a `SET` in its key that a release before 0.1.9
  copied with more than 100,000 rows can lack rows, and goes on lacking them
  after the upgrade: the copy asked for the next page by the label's text,
  where the source sorts by its place in the declaration. Under change capture
  the tables this can have happened to are named in the log at each start and
  in their status (`resync_advised`), by where the pages of their copies ended;
  a resync puts them right and ends the advice. Some of them lack nothing:
  whether the source had rows under the labels in question is not known here.
  Under polling the next full comparison brings the rows. A copy that was cut
  short by the upgrade starts over.
- An `ENUM`, `SET` or `BIT` column named as a table's cursor is not used as
  one: the table is compared by its checksums in every cycle.
- Outside strict mode MySQL takes an `ENUM` or `SET` whose labels are equal
  under its collation, like `'a'` and `'A'`, with a warning. A row under the
  second of them can be passed over by a copy or a full comparison in pages
  when it is in a key.
- A polled table without a key is read whole in every cycle, by one statement
  that keeps the source from changing the table's definition until it ends.
  For each of its rows 24 bytes are held in memory meanwhile: a cycle over
  three million small rows took 0.6 GB at its peak and 11 s, and 22 s when
  every one of them had changed.
- Rows can move to the end of a table faster than its cursor walk reads them.
  A full comparison that stops there goes on in the next cycles, and the
  database does not read as caught up until then. The cycle that reaches the
  end removes the rows deleted meanwhile, and compares all tables with a
  cursor once more, which reads each of them whole again. Where that is cut
  short too, the next chance is the next scheduled comparison.
- Under polling `caught_up` says what the last cycle read. A row that changed
  while that cycle was still reading, in a table it had read before or in a
  part it had read of one compared by its checksums, comes with the next
  cycle, and the database can read as caught up until then. After a full
  comparison a table found changing in the pass that follows is not counted
  as current; one that changes behind the page read by that pass can be.
- A full comparison under polling also holds every key the source has in memory,
  to find the rows that were deleted there.
- A cascading foreign key that references a parent Pintail does not
  replicate, a parent without a primary key, or a unique key that is not
  the parent's primary key sends its child table through the full compare:
  every source row is read again, in pages, and every replica key is
  verified against the source a thousand at a time. Memory stays bounded,
  but the pass takes as long as reading the table, runs inside the
  database's replication cycle, and keeps the database's reconcile
  interval rather than the adaptive one.
- After a table's copy failed, the next one waits 15 seconds, and twice as long
  after each further failure, up to five minutes. A resync by hand does not
  wait.
- A restart in the middle of a first or forced copy of a whole database starts
  that copy over, the tables it had finished included. Any other end of it - an
  error at the source, a reset connection - keeps them.
- After a switch of its mode or a restart, a database none of whose tables is
  copied yet can read `streaming` or `polling` until the stream's next
  checkpoint or the end of its next cycle. Its tables read as not ready.
- Rows removed by an invisible foreign-key cascade stay visible in the replica
  until that reconciliation runs, so the replica reads AHEAD of the source -
  more rows, larger sums - rather than behind it. A full production run with
  eight writers issued 74 cascade deletes and left a child table 51 rows
  and 173 units of a summed column above the source, still unconverged when
  the phase ended. Ordinary replication lag resolves itself and reads low;
  this does not resolve until reconciliation, and reads high, so the two
  cannot be told apart by direction alone
  (`benchmark/evidence/fk-cascade-drift.md`).
- A cascade repair reads the child at the source by its name as it is now. If
  the child was renamed there, or swapped with another table of the same
  columns, while the mirror was behind, and a repair of it falls into that
  time, it takes the other table's rows and removes rows that one lacks. The
  table answers with them until the stream reads the rename, and is copied
  again then. There is no such copy for a source that is followed by file and
  offset once its account has lost `REPLICATION CLIENT`: without that right it
  is not told how far the log had got. This concerns children of cascading
  foreign keys, and a table compared by hand.
- The cascade pass learns of parent changes from the parent's own row
  events. A parent change the stream did not follow - while the parent
  table was quarantined, paused or being copied, or before the stream
  queued parent keys at all - is found only by the sweep a child gets on
  its first pass in a process and after such a parent is followed again,
  and the sweep finds children whose parent the replica no longer holds,
  not the children of a parent key that exists again (deleted and inserted,
  `REPLACE`d, or moved and reused). Those stay until the next reconciliation
  or a resnapshot of the child table.
- When a parent table was copied again, a child whose own key contains the
  parent's and moves with it (`ON UPDATE CASCADE`) is compared with the source
  in full. That runs inside a replication cycle, so replication of the whole
  database waits for it: 36 seconds for a child of two million rows with a
  source on the same machine, longer across a network. The log names the
  table and its rows when the comparison starts and when it ends. Two or more
  tables that cascade into each other in a circle can call for each other's
  comparison again and again for as long as they are written to.
- A cascade-affected child table without a primary or unique key cannot be
  repaired a row at a time: any delete or key change of a parent it
  references marks it `needs_resync`, and it stays quarantined until the
  `auto_resync` keyless policy or an operator recopies it.
- The apply half of a cascade pass runs inside the database's replication
  cycle: while it verifies the candidate children against the source and
  stores the repairs, no change reaches any table of that database. Its
  time grows with the candidates - the children of the parents deleted or
  re-keyed since the last pass - not with the table: 48 ms for the 11,000
  children of 100 deleted parents in a 1,000,000-row child
  (`benchmark/evidence/fk-cascade-drift.md`).
- Cursor-less keyed checksums can re-dump adjacent chunks when inserts or
  deletes shift chunk boundaries; correctness holds, but repair work can exceed
  the number of rows that changed.
- A polled table without a key is compared by the values of its rows. Which row
  an UPDATE or a DELETE at the source changed is not known: a changed row is
  one row removed and another one added.
- The secondary-UNIQUE read policy (polling databases, and CDC tables
  flagged for periodic reconciliation) holds a table's whole projected scan
  in memory, bounded by the query memory ceiling, to find the collisions it
  hides; a table whose projection exceeds that ceiling cannot be queried
  under it. The policy also inherits the collation approximation above.
- ALTER handling evolves in place for pure ADD/DROP COLUMN, pure column
  RENAME (verified mid-stream: stable column IDs carry across, rows before
  and after the rename stay intact with no resync), storage-compatible
  MODIFY/CHANGE type changes, index-only changes, and table RENAME within
  the schema (the store directory and every metadata row keyed by the name
  move at the binlog position; no recopy). A MODIFY/CHANGE is
  storage-compatible only when the source's own declaration says the change
  leaves stored values alone, which the mapped Pintail type cannot decide on
  its own: a narrowing integer, a shrinking string, `DATETIME` becoming
  `TIMESTAMP`, a dropped `ENUM` member, a reordered `SET`, a tightened
  nullability and a rewritten generated expression all keep one mapped type
  while the source rewrites rows underneath it. What still marks the table
  `needs_resync`: those where a stored value was rewritten or the rows
  cannot say (next entry), other storage-incompatible type changes, and
  key-strategy changes. A rename into another schema is treated as a drop.
- A `MODIFY`/`CHANGE` that rewrites the values the source already holds
  marks the table `needs_resync` rather than evolving in place, because an
  `ALTER` carries no row events for the rows it rewrote. Four rewrites are
  ruled out by reading the mirror's own rows as the statement found them,
  and the table is adopted in place when none is one the change touches: a
  new `NOT NULL` over a column holding no NULL, a narrower integer of the
  same signedness around values inside its range, a shorter `CHAR`,
  `VARCHAR`, `TEXT`, `VARBINARY` or `BLOB` around values that fit, and an
  `ENUM` member dropped that no row holds. The resync is still charged,
  even when the rewrite was empty in practice, for every other family
  (a `DECIMAL` losing digits, fractional seconds dropped, a `BIT` narrowed,
  a signedness change, a `SET` reordered, a variable-width column made
  fixed-width, a generated expression); for a string whose character set
  changes or is not utf8mb4, utf8mb3, latin1 or ASCII; for a statement
  whose redeclaration carries a key or a generated value, or whose type the
  statement alone does not spell the way the catalogue does (`TIMESTAMP`,
  `BIT`, `FLOAT(M,D)`); for a MariaDB source; for a table being copied; and
  for a statement the stream reads after the source has changed the column
  again. The reading scans the redeclared columns of the whole table
  inside the replication cycle.
- An `ADD COLUMN` evolves in place only when the mirror can reproduce what
  the source filled into the rows it already held. These still mark the
  table `needs_resync`, with the reason logged: an expression default
  (including every `JSON` and `BLOB`/`TEXT` default), a `STORED` or
  `VIRTUAL` generated column, `AUTO_INCREMENT`, a `FLOAT(M,D)` default
  written with more fractional digits than its scale, a `CURRENT_TIMESTAMP`
  default with fractional seconds whose binlog event carries no
  microseconds, a `TIMESTAMP` literal or `CURRENT_TIMESTAMP` default learned
  without its statement (schema drift healed from a row image), a literal
  the source normalised (rounded, re-cased) whose default has changed again
  before the stream read the `ADD`, and on MariaDB sources any added column
  with a default or `NOT NULL`.
- A text column declared without a character set takes the table's default
  as it stood when the statement ran. The mirror records that default when
  it copies a table and follows every statement that changes it; a table
  last copied by an older release has none recorded, and there the
  source's current default stands in, refused when the table holds text
  in another set. A table with no other text column is still judged by the
  current default: `ALTER TABLE t ADD COLUMN c VARCHAR(20)`, rows written,
  then `ALTER TABLE t DEFAULT CHARACTER SET latin1` and `ALTER TABLE t
  MODIFY c VARCHAR(20)`, all read after the source ran them, adopts `c` as
  latin1 and reads the rows written in between with it. Recopying such a
  table records its default.
- Readers that opened a table's snapshot before a `RENAME TABLE` keep the
  old directory and fail their next read; a client retries and the new
  name answers. The window is the moment the rename applies.
- In polling mode a `RENAME TABLE` is not observed (there is no binlog to
  carry it): the next poll finds the old name gone and retires it, and the
  next probe that is stored adopts the new name as a table the source
  added and copies it afresh.
- In polling mode a table that is new at the source is not mirrored by
  itself. The next probe that is stored brings it in: an operator's, or the
  one that a copy takes. It is copied after the poll that follows, or up to
  ten minutes later when tables were brought in this way just before.
- In polling mode a table that is dropped and made again between two polls is
  read as the same table with other rows. One that a poll found gone is
  copied again at the next reconciliation after it is back, and answers with
  its old rows until then.
- Foreign keys and a table's engine are known from the latest probe, not from
  the statements in the stream. One that was changed further on in the log
  counts from the probe on: rows that a cascade dropped there still changed
  before are not repaired by it, and the bounds of a statement on a table
  without transactions follow the engine the table has now.
- A table that is dropped and made again with another key, or is given
  another key, further on in the log than the stream has read, is taken by
  its new key from the next probe on. Until the stream has read the
  statements it can refuse queries, or be copied an extra time. The copy those
  statements lead to ends either.
- While a statement replaces a table, the source's catalogue may not show it:
  an `ALTER TABLE` or a swapping `RENAME TABLE` of a `MyISAM` table on
  `MySQL`, and on `MariaDB` also a copying `ALTER TABLE`, a swapping `RENAME
  TABLE` or a `CREATE OR REPLACE TABLE` of an `InnoDB` one. A new table is
  then mirrored, and one that a full copy or a resync set aside at that
  moment is copied again, after the next look at the source's tables, once in
  a reconciliation interval.
- A table that is dropped by a statement the binary log does not have
  (`sql_log_bin = 0`) stays as it was, or as a retired one if it was never
  copied, until an operator removes it.
- Two probes that read the source at the same time cannot be put in order.
  When a table was given another key, foreign key or engine between the two
  readings, the one that began later counts, though it may have read the table
  first. The table can then refuse queries until the stream has read that
  statement, which takes a probe of its own; under polling, until the next
  probe.
- Under polling, a dropped table that a probe had missed stays listed until
  the next probe when the poll that finds it gone fails at another table.
- A table whose key got the same columns in another order is told from its
  rows and copied again when it is opened next. Eight rows at most are looked
  at, the first and last of the table and of its oldest and newest files: a
  table where each of those holds the same value in the key's columns opens
  under the new order, and a change to another row can add a second version of
  it. A resync of the table puts it right.
- When the purged part of a log made a table again with another key, or gave
  it one, the automatic recovery fails; a full copy of the database follows by
  itself.
- With change capture, a table that a copy of the whole database did not find
  at the source, because it was dropped or because a grant was missing, is
  retired: it keeps its last rows, and the database can read as caught up. If
  it is back without a `CREATE TABLE` or `RENAME TABLE` in the log, as when a
  missing grant is given, that is noticed by the next probe of the source,
  after a reconcile interval at the latest. The table is then copied again,
  and the database does not read as caught up until it is.
- A per-table pause applies from the next supervisor cycle, not the
  instant the request is answered; a row event already in the cycle's
  batch still lands. Changes skipped while a table is paused are not
  kept anywhere: resuming recopies the table instead of replaying them,
  and for a keyless table that recopy waits on the keyless policy the
  same way a quarantine does. The pause stays when the table is dropped and
  created again, which is copied as it is then, and moves with a rename. On a
  source that tells `foo` from `Foo`, a new table whose name differs only in
  case from a dropped paused one takes over its pause.
- Adding or removing a stable key is therefore a safe resnapshot boundary, not
  an in-place identity change. After the replacement generation is published,
  the refreshed probe promotes the table to row-level primary/unique-key CDC or
  demotes it to the keyless policy; ambiguous changes are never partially
  applied.
- If several schema changes occur while Pintail is offline and the final source
  schema no longer represents an event's intermediate shape, Pintail
  quarantines the incompatible table rather than reconstructing historical
  layouts from SQL text. A table resnapshot is then required.
- Auto-inclusion uses case-insensitive exact allow/deny names and requires a
  writable target root; glob patterns and dashboard rule editing are not
  implemented. DROP TABLE retains the replica as an orphan, and so does a
  table renamed while its copy was cut short; an operator removes either
  with Remove on the database page.
- A dropped source DATABASE that is not made again is surfaced, not
  modelled: replication fails loudly (`Unknown database` connection errors,
  database state `error`), and the replica keeps serving the retained rows
  as current until the database is back or an operator acts. Once it is
  back, the stream reads the DROP and sets aside every table it held, except
  one copied after it; a table made again under the same name is followed
  only when auto-inclusion takes it.
- A partition statement that moves rows (DROP, TRUNCATE, EXCHANGE, DISCARD
  or IMPORT PARTITION) copies the whole table again: the mirror keeps no
  partitions of its own.
- A `DROP INDEX` is checked against the source as it is when the stream
  reads it: a column change the source made right after it shows another
  table, and the table is copied once.

## HTTP API and dashboard

- The HTTP surface serializes binary values as lowercase `0x` hex strings, and
  JSON columns remain canonical JSON text rather than nested response objects.
- The embedded dashboard is a local control plane, not a multi-tenant security
  boundary. Network exposure and TLS are deployment responsibilities.

## MySQL wire protocol

- `CAST(json AS CHAR)` and `CONCAT(json, '')` are described to the client
  as `VAR_STRING`, where MySQL describes them as `LONGTEXT` (type 251, and
  for `CONCAT` a different length and flag). The values are the same.
- A user variable holds the literal its expression answered, so one assigned
  from a DATE or DATETIME reads back as that text rather than as a temporal
  value. The HTTP query API has no session and does not keep them.

- `DATABASE()` and `SCHEMA()` selected beside a table answer the session's
  database, but their result metadata is that of the name itself: `NOT
  NULL` and as long as the name, where MySQL reports a nullable column as
  long as the longest name it allows. `GET_FORMAT` is declared `NOT NULL`,
  too, and so are `USER()`, `CHARSET()` and `COLLATION()` under a strict
  `sql_mode`, where MySQL says nullable. `MAKE_SET` and `EXPORT_SET` are
  declared nullable, where MySQL says `NOT NULL`. Without a strict `sql_mode`,
  text functions such as `CONCAT` and `REPEAT` over a `TEXT`, `BLOB` or
  `VARBINARY` column, or over another text function, are declared `NOT NULL`
  also where MySQL, by the longest text there can be, says nullable. If the
  answer is longer than `max_allowed_packet` it is a NULL in such a column.
- `FROM_DAYS(n)` is NULL for `n` from 3,652,425 to 3,652,499, as in MySQL, but
  `FROM_DAYS(n) NOT IN (SELECT ...)` can leave out such a row that MySQL keeps.
- `caching_sha2_password` serves both the fast-auth exchange and the
  full-authentication fallback (RSA key exchange toward a per-process
  keypair, or cleartext from a client that trusts its transport), validated
  against the stored verifiers. Keys from before metadata schema version 6
  lack both verifiers and must still be rotated.
- Combination modes `DB2`, `MAXDB`, `MSSQL`, `ORACLE`, and `POSTGRESQL` remain refused.
- Variable-width expressions outside the declaration rules use a type-derived
  `column_length` fallback of 1024. Only a
  direct `GROUP_CONCAT` projection derives that field and its VARCHAR/BLOB
  threshold from `group_concat_max_len`; wrappers and derived projections do
  not retain that aggregate provenance.
- Certificate rotation requires a restart. The HTTP endpoint still expects a
  TLS-capable ingress when exposed across a network.
- Result key/default flags and numeric `BINARY_FLAG` can differ from the
  source because they reflect temporary-field and execution-plan choices.
  They do not certify source index use or a result's updatability.
- `KILL QUERY <id>` interrupts the target connection's running statement;
  the interrupted side reports MySQL's query-interrupted error. Bare `KILL`
  and `KILL CONNECTION` reject explicitly - terminating another session is
  not meaningful on a read-only replica and pretending otherwise would leave
  clients believing a connection died that did not.
- Desktop BI application UI flows are outside the automated driver and
  Metabase smoke matrix.
- A request waiting on another request's identical execution keeps the
  admission permit it took, so sharing removes executions rather than
  freeing concurrency slots: sixteen simultaneous copies of one statement
  still occupy sixteen slots while one of them runs. It is bounded at
  sixty-four concurrent shared executions and sixty-four waiters each,
  past which a request executes on its own.
## Operations and backup

- A restored copy is not refreshed automatically and provides no failover or
  promotion. Its reported data age measures the installed backup manifest's
  creation time, excluding source replication lag and capture-to-publication
  delay; it is not a source freshness guarantee. Older restores without that
  timestamp report an unknown age.

- Memory cancellation is cooperative, and allocator RSS may stay high after
  a query releases its reservations. The watchdog waits five seconds between
  victims; prolonged pressure can still cancel successive queries. Untracked
  snapshot and response-buffer allocations cannot be attributed to a victim.

- Reserved query admission requires a warm, revalidated replica and a plan
  bounded to 256 Ki physical input rows or 32 MiB of projected fixed-width
  input, with at most 1,000 output rows. The bound counts overlapping
  segments and the pinned WAL tail, not estimated filter selectivity.
  Variable-width values qualify only through the row budget. Eligibility
  covers one table or one storage-key equality join; windows, unfiltered
  aggregates, subqueries, and sorts without a storage-key order match use
  general capacity. Tiny databases retain their existing eligibility rule.
  Cold or stale replicas also need general capacity. Classification is not
  a latency guarantee: reserved reads still share CPU, memory and storage.
  `--reserved-query-slots` / `PINTAIL_RESERVED_QUERY_SLOTS` sizes the reserve;
  zero disables it, and at least one general slot is retained.

- The supervisor is finite-cycle rather than a permanently attached stream, so
  a newly committed event may wait for the next five-second cycle.
- Default size-tier maintenance admits at most 8,000,000 input rows per
  compaction pass and closes an output segment at 4,000,000 rows or 128 MiB. A
  candidate above the admission limit remains as overlapping immutable segments
  resolved by streaming merge-on-read. The compaction-debt metric reports the
  next eligible plan, so it does not quantify an oversized deferred window.
  These storage limits are engine options rather than TOML/CLI settings in v1.
- A compaction pass is deferred, not queued, when free disk cannot cover the
  planned merge plus `compaction_disk_reserve_bytes` (64 MiB default). Nothing
  retries until the next flush makes the plan eligible again.
- Size-tier merges run on a background thread by default
  (`background_compaction`); the ingest path only spawns them and publishes
  their results. At most one merge is in flight per table, and three per
  database are started at the end of a replication cycle: while two large
  folds run, for minutes each, the other tables of that database wait for
  their turn and collect small files. A schema change that renames a table, an
  operator's action on the database and a restart of the server end a merge
  that runs, and what it had done is done again.
- A wide table with random keys, beside hundreds of tables that change as
  often, can be flushed more often than its merges take files away: a merge
  holds 79 files of a table with 100 columns open, and 20 with 400. Its files
  and its changes not yet folded then grow, and reads of it get slower. In a
  simulation with a flush a cycle this happened with 100 columns beside 460
  busy tables, and with 400 beside 230 when every fourth flush held only new
  rows; not with 400 beside 230 when all changed old rows, nor with 200.
- A table that 0.1.9 or an earlier release left with a change between the
  versions of its oldest rows is folded again once its oldest segments, as many
  as are older than all the others, fit one merge. When more of them hang
  together than a merge may hold open, its changes are merged with each other
  first, and until then its reads resolve row by row. A forced snapshot of the
  table ends it.
- Segment consolidation of disjoint key ranges waits for the live segment count
  to reach `compaction_file_pressure` (16 by default), so below that threshold
  an append-only table accumulates one segment per memtable flush.
- A segment file damaged or removed from outside while the server runs is
  not found at once: `COUNT`, `SUM`, `MIN`, `MAX` and grouped results the
  server answers from the table's manifest or a kept fold still answer,
  correctly, until something reads that file. A scan of it is refused.
- **Availability model: one process is the whole analytics tier.** Pintail is
  crash-safe and self-recovering, but not highly available. A restart or host
  failure means analytics is unavailable until the process is serving again;
  there is no standby, no replica read path, and no failover. Recovery duration
  is exported as `pintail_startup_milliseconds`. A restart costs availability,
  never data: MySQL remains the system of record.
- RSS comes from the host `ps` process table; environments without a compatible
  `ps` report zero rather than guessing. Storage and segment metrics walk the
  local data directory and can be expensive for very large deployments.
- DLQ retry performs a table reconciliation before removal. A database-level
  DLQ entry cannot be reconstructed from one row and requires a database
  resnapshot.
- Object-store authorization remains the operator's responsibility. Prefix
  validation prevents accidental cross-prefix writes; it is not tenant
  isolation.
- Backups have no automatic retention policy. Incremental generations depend on
  their parent chain, so operators must retain every ancestor referenced by a
  manifest.
- Restore is side-by-side and detached. It does not recover or expose the
  encrypted source DSN and never overwrites an active replica.
- A copied data directory must not follow the source while the original does.
  In containers both can register at MySQL under the same server id. MySQL then
  ends one of the two streams with error 1236, and the server that loses its
  stream copies its whole database again. The other can lose its own when that
  one connects again. Adding the database anew on the second server avoids it.
- With 4 GB of memory and many concurrent clients, statements can time out or
  be refused while a backlog is merged. Memory used by queries and log replay
  is not fully counted against the query budget.
- Recovery events are info level: with `PINTAIL_LOG=warn` or `error` they are
  not sent to Sentry, so a source outage that ended still looks open there.
- A Sentry event counts as sent once it is handed to the exporter. One lost
  to a failed delivery or a rate-limited project is not sent again.

## Release boundary

Pintail v1 is a single-node, read-only analytical replica. It does not provide
clustered query execution, synchronous high availability, source writes,
multi-tenant isolation, or spatial indexing. Those
boundaries are explicit rather than emulated with results that look plausible
but may be wrong.

- One source transaction may carry at most 65,535 row mutations in
  file-position mode - the per-transaction ordinal is encoded into the
  64-bit row version, and the file index and byte position leave it 16
  bits. A larger transaction quarantines its table to needs_resync; a
  per-table resync captures the data and recovers. GTID mode has no such
  limit.

- File-position mode also gives the binlog file index 16 bits of the row
  version, so replication stops with a decode error once the source's
  binlog sequence passes `.065535`. A resync does not recover it, because
  every later file is past the range; GTID mode, or a source whose binlog
  numbering has been reset, is the way out. A MariaDB source has only the
  second way out, because MariaDB always replicates in file-position mode.

- A source in GTID mode that lacks transactions the mirror holds, as after a
  failover to a replica that had not received them, is waited for: a minute in
  which it gets none of them, or an hour if it is set up to replicate from
  another server. After that replication stops until an operator decides. A
  server that holds a commit back for a semi-synchronous replica, or whose
  commit hangs in the engine, is waited for without end. Nothing is applied meanwhile, no table can be copied or
  reconciled, and the tables answer with the rows they have. The status says so
  in `waiting_for_source`.
- Replication stops at once when the source is a different server, when the
  history of its transactions or its log was started over, or when the mirror
  would have to copy from or poll a database that has no tables. A forced snapshot
  that names the server the status shows (`{"force": true, "server": "..."}`)
  copies everything from it. An empty database is taken over by a reset alone.
- Without GTIDs a server is known by its UUID, or, where it has none, as every
  MariaDB, by its host name, port, and `server_id`. By file and offset the
  mirror therefore asks after a failover to a complete replica. A server
  without a UUID that moves to another host is recognised by its log, where
  that still has the mirror's position.
- A different server is not noticed where all of those are the same and, by
  file and offset, the mirror's position is purged there.
- A polled database takes a server with a new name for a replica of the same
  data only by GTIDs. Without them it asks once for each name, and an operator
  answers that it has the same data or has everything copied from it. A MariaDB
  container has a new host name each time it is made, so it is asked about each
  time, unless the operator chose that any host name may answer. After that
  choice another MariaDB with the same port and `server_id` behind the address
  is not noticed; both have the same defaults everywhere.
- Servers a polled database knows may lag behind each other. A poll of one that
  lags can bring back older versions of rows, which stay until the next
  reconciliation. One that was restored or reset under its old name is noticed
  only with GTIDs.
- A server that has executed no transaction, and that an operator said has the
  same data, is known to a polled database by its name alone. Behind one
  address with a server that has a history it is asked about again.
- Where several servers that a polled database does not know answer at one
  address, the server it asks about can change between two looks at the status,
  and an answer that names the one before is refused. The connection has to lead
  to one of them directly while the question is answered.
- A forced snapshot that names a server fails where a balancer leads its
  connection to another one. With strict turns that can happen every time; the
  connection has to lead to that server directly for the copy.
- At the end of a cycle the address is asked where the log ends, and not the
  server whose log is read. Where a balancer leads that question to a replica
  that is behind, the database can read as caught up before the last rows of the
  source have arrived. The next cycle brings them.
- Behind a proxy that leads queries to one server and binary logs to another
  the mirror reads no log and reports the two servers as an error.
- A former primary that comes back as a replica is waited for while its
  replication status lists what it received. A replica that forgot that list,
  as after a restart with `relay_log_recovery`, is taken for one that gave the
  numbers out again, and an operator is asked.
- By file and offset, a log that was started over with `RESET BINARY LOGS`
  cannot be told from another server's, and leads to the same question.
- A server that has executed every transaction the mirror holds is taken to
  hold its data. That is wrong, and not noticed, where data was changed without
  the binary log, and where numbers were given out again while the mirror did
  not look: by a server that was restored with its binary logs and then wrote
  past the mirror's position, or by a replica of a server that was reset. A
  server that was reset and has given its lost numbers out again is not noticed
  either where nothing tells it from the one it was: under polling, whose
  servers are known by their transactions alone, and under change capture in
  the cases named under "CDC engine".
- A mirror that was last run by a release before 0.1.9, or restored from a
  backup made by one, has no record of its server. By file and offset, or while
  it is polled, the first server that answers is taken for the one.
- A source that does not say within half a minute which server it is counts as
  one that cannot be reached: no copy, comparison or polling cycle begins.
- By file and offset, releases before 0.1.9 could lose rows after the source
  had restarted. An upgrade does not bring them back: a forced snapshot does.
- Releases 0.1.7 to 0.1.9 could lose rows after a switch to another server, or
  to a new GTID tag, where the last changes before it were deletes that had been
  flushed and merged. An upgrade copies everything again where such a release
  left a trace of it, which now and then is not needed. After a first switch
  there is often no trace: take a forced snapshot once if the source changed
  servers under one of those releases.
- Transactions of a replica that is read for a while count as the mirror's
  history once one of them changed the mirrored database. Going back to a
  primary that never got them then makes the mirror wait for them, and ask in
  the end.

- A source's TLS certificate is checked only against public authorities. One
  signed by a private authority needs `verify_ca=false`, which also turns off
  the host name check.

- Every connection to a source is set to UTC and utf8mb4, `sql_mode` without
  `PAD_CHAR_TO_FULL_LENGTH` and no limit on how long a statement runs, and
  asked once for the first three. A proxy that keeps those settings for a new
  connection and loses them when a pooled one is reset is not noticed:
  TIMESTAMP values are then read in the server's own time zone, characters its
  default set lacks as `?`, and a virtual column over a `CHAR` with the
  padding. One that ignores the settings from the start is refused, with an
  error that says what it answers instead.

- A database with tables polled by a cursor reports `caught_up` only right
  after a reconciliation. Between two of them a deleted row can still be
  served, so its state is unknown and `unverified_tables` counts the tables.
  It stays unknown after a reconciliation too when rows were deleted from such
  a table while it ran, until the next one. A row updated then without a later
  value in its cursor column is not seen.

- A DOUBLE group key of negative zero prints as `0` on the packed grouping
  path, where MySQL prints the first zero the group met: `-0` for a group
  holding only negative zeros, and either for one holding both. The rows
  form the same groups as in MySQL, and counts and aggregates are the same.

- SEC_TO_TIME, MAKETIME, CONVERT_TZ and JSON_UNQUOTE/->> advertise
  MySQL's own column types (TIME, DATETIME, LONG_BLOB) as direct
  projections; wrapped in another expression they fall back to
  MYSQL_TYPE_VAR_STRING, because the wrapper's shape owns the result.

- `BETWEEN` of a text with one bound that is text and one that is a number
  compares otherwise than MySQL: `'a' BETWEEN '2' AND 1` is 1 where MySQL
  answers 0.
- `BETWEEN` whose bounds are JSON values compares by the JSON ladder, as
  `=` and `<` do. MySQL answers it another way: `j BETWEEN k AND k` is 0
  there for a `1` between two `1.0`, where `j = k` is 1.

## Local writable databases

- `UPDATE` and `DELETE` are not implemented on a local database. Rows can
  be created and inserted, and a row that is wrong can only be corrected by
  recreating the table (issue #7, phase 3).
- There are no explicit transactions: every statement is its own autocommit
  transaction (phase 4). `BEGIN`, `START TRANSACTION`, `COMMIT`, `ROLLBACK`,
  `SAVEPOINT` and `SET autocommit=0` are refused on a local database
  (MySQL error 1149) rather than accepted as no-ops - a no-op `ROLLBACK`
  reported that a stored row had been discarded. A client that needs
  atomicity across statements has no way to get it here. Replicated
  databases still accept all of them: they write nothing, so the no-op
  claims nothing false.
- A local table's text must be declared in `utf8mb4`, `utf8mb3`, `ascii`,
  `latin1`, `latin2`, `tis620` or `binary`. A column, table default or collation naming any other
  character set is refused at `CREATE TABLE`, because values are stored as
  decoded characters and would answer byte lengths, hex and ordering in the
  wrong encoding.
- A keyless local table is append-only: rows live under a generated id,
  the same model the replica uses for a keyless source table, so a
  duplicate row is simply a second row and nothing can address one later.
- `UNIQUE` beyond the primary key, foreign keys, `CHECK` and secondary
  indexes are accepted at `CREATE TABLE` and not enforced: a duplicate the
  source would refuse is stored. `AUTO_INCREMENT` is accepted but never
  assigns a value; an `INSERT` that leaves the column out is refused. A
  column `DEFAULT` must be `NULL`, a number or a string; an expression default
  such as `CURRENT_TIMESTAMP` is refused at `CREATE TABLE`.
- `INSERT` takes literal values only; an expression such as `1 + 1` or
  `NOW()` is refused rather than evaluated. A bit literal (`b'0101'`) is
  refused too; write the number.
- `CREATE TABLE` on a local database does not read `ZEROFILL` or
  `PARTITION BY` (both fail as parse errors) and refuses an `INVISIBLE`
  column by name.
- A local table cannot be joined against a replicated one. A query reaches
  exactly one database, and the two kinds are separate databases
  (deferred, not foreclosed - see `docs/decisions.md`).
