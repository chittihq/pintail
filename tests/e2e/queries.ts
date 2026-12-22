/// Differential query corpus: every statement runs over the MySQL wire
/// protocol on MySQL and Pintail after each workload phase, and the normalized
/// results must be identical. Queries stay inside the supported SQL surface
/// documented in `docs/limitations.md`.
///
/// Every ORDER BY ends with a unique key so ordering is fully determined;
/// the comparison is order-sensitive.

export interface DifferentialQuery {
  name: string
  sql: string
  /// Table names the query touches. A query is skipped while any of its
  /// tables is under a documented-gap operation (e.g. renamed away).
  tables: string[]
  /// Zero-based result columns holding comma-separated aggregates
  /// (GROUP_CONCAT) whose element order MySQL leaves unspecified; elements
  /// are sorted before comparison.
  csvColumns?: number[]
  /// Divergence is a documented limitation (docs/limitations.md), reported
  /// as WARN so regressions stay visible and a fix flips it to PASS.
  documentedGap?: string
  /// MySQL optimizer switches the SOURCE side runs this query under, where
  /// MySQL's defaults answer it wrongly. Pintail runs the statement as
  /// written; the reference is MySQL answering the same statement correctly.
  mysqlOptimizerSwitch?: string
  /// Parameters of the statement, which then runs prepared on both sides.
  values?: (string | number | null)[]
}

/// The storefront report (seedStorefrontSales in run.ts): flash sales
/// joined through their bundles and listings, reviews OUTER-joined with a
/// correlated IN in the ON that scopes them to the shoppers following the
/// sale's own storefront. The subquery reaches the LEFT side of its join,
/// so it is answered by widening the join's right input.
///
/// MySQL 8.4's semi-join transformation materializes such a subquery
/// without its own non-correlated filters - the role and status tests
/// vanish, so shoppers who left and staff are counted as members - so the
/// source answers these with semi-joins off, which is MySQL answering the
/// statement as written.
const storefrontSwitch = 'semijoin=off'
const storefrontTables = [
  'flash_sales',
  'sellers',
  'storefronts',
  'marketplaces',
  'bundle_products',
  'listing_entries',
  'listing_groups',
  'product_reviews',
  'storefront_followers',
]
const storefrontSellers =
  '8800000000037,8800000000074,8800000000111,8800000000148,' +
  '8800000000185,8800000000222,8800000000259,8800000000296,8800000000999'
/// One row per sale: products offered, reviews from the storefront's own
/// active shoppers, bucketed by the month the sale starts in after a
/// half-hour time zone shift.
const storefrontPerSale =
  'SELECT fs.sale_id, fs.seller_id, fs.storefront_id, ' +
  "YEAR(CONVERT_TZ(fs.starts_at, '+00:00', '+09:30')) AS year, " +
  "MONTH(CONVERT_TZ(fs.starts_at, '+00:00', '+09:30')) AS month, " +
  'COUNT(DISTINCT bp.product_id) AS product_count, ' +
  'COUNT(DISTINCT pr.review_id) AS reviewed_count ' +
  'FROM flash_sales fs ' +
  'JOIN sellers se ON se.seller_id = fs.seller_id ' +
  'JOIN storefronts sf ON sf.storefront_id = fs.storefront_id ' +
  'JOIN marketplaces mp ON mp.marketplace_id = sf.marketplace_id ' +
  "JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id AND bp.status = 'live' " +
  'JOIN listing_entries le ON le.product_id = bp.product_id ' +
  "AND le.status = 'live' AND le.entry_type = 'product' " +
  'JOIN listing_groups lg ON lg.listing_group_id = le.listing_group_id ' +
  'AND lg.collection_id = fs.collection_id ' +
  'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
  "AND pr.status NOT IN ('flagged', 'withdrawn') " +
  'AND pr.shopper_id IN (' +
  'SELECT sfo.shopper_id FROM storefront_followers sfo ' +
  'WHERE sfo.storefront_id = fs.storefront_id ' +
  "AND sfo.role = 'shopper' AND sfo.status = 'active') " +
  "WHERE fs.status = 'completed' AND fs.channel IN ('web','app','popup','partner','other') " +
  "AND fs.starts_at >= '2025-12-31 14:30:00' AND fs.starts_at < '2026-09-30 14:30:00' " +
  `AND fs.seller_id IN (${storefrontSellers}) ` +
  'GROUP BY fs.sale_id, fs.seller_id, fs.storefront_id, year, month'

/// A call looked up by either side at once: the shape MySQL answers from two
/// indexes. `held` is the number a contact holds, which a statement reads
/// with a subquery beside each side.
const held = '(SELECT CONCAT(prefix, local_no) FROM phone_contacts WHERE id = ?)'
const eitherSide = `from_no = ${held} OR to_no = ${held}`
const callTables = ['phone_calls', 'phone_contacts']
const callsByEitherSide: DifferentialQuery[] = (
  [
    ['one contact', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [1, 1]],
    ['two contacts', `SELECT id, to_no FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [1, 2]],
    ['a name in every spelling', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [4, 5]],
    ['a name with trailing spaces', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [6, 6]],
    ['a contact without a number', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [3, 1]],
    ['no such contact', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [1, 99]],
    ['neither contact', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [3, 99]],
    ['a number nobody called', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id`, [7, 7]],
    ['text parameters', 'SELECT id, from_no FROM phone_calls WHERE from_no = ? OR to_no = ? ORDER BY id', ['+15550001', 'Zoe']],
    ['a NULL parameter', 'SELECT id FROM phone_calls WHERE from_no = ? OR to_no = ? ORDER BY id', [null, 'moved']],
    ['a number against text', 'SELECT COUNT(*), SUM(id) FROM phone_calls WHERE from_no = ? OR to_no = ?', [15550001, 15550003]],
    ['lists on both sides', 'SELECT id FROM phone_calls WHERE from_no IN (?, ?, ?) OR to_no IN (?, ?) ORDER BY id', ['+15550001', '+15550001', null, 'zoe', '']],
    ['a third column of another collation', `SELECT id FROM phone_calls WHERE ${eitherSide} OR alias = ? ORDER BY id`, [1, 2, 'ZOE ']],
    ['a third column of integers', `SELECT id FROM phone_calls WHERE ${eitherSide} OR line_id = ? ORDER BY id`, [1, 2, 5]],
    ['or neither side known', `SELECT COUNT(*), SUM(id) FROM phone_calls WHERE ${eitherSide} OR to_no IS NULL`, [1, 2]],
    ['a filter beside', `SELECT id FROM phone_calls WHERE (${eitherSide}) AND seconds < ? AND from_no IS NOT NULL ORDER BY id`, [1, 4, 300]],
    ['the last few', `SELECT id, seconds FROM phone_calls WHERE ${eitherSide} ORDER BY seconds DESC, id LIMIT 5 OFFSET 2`, [1, 4]],
    ['the last by key', `SELECT id FROM phone_calls WHERE ${eitherSide} ORDER BY id DESC LIMIT 5`, [1, 4]],
    ['everyone else', 'SELECT COUNT(*), SUM(id) FROM phone_calls WHERE NOT (from_no = ? OR to_no = ?)', ['+15550001', 'zoe']],
  ] as [string, string, (string | number | null)[]][]
).map(([name, sql, values]) => ({ name: `calls by either side: ${name}`, sql, tables: callTables, values }))

export const differentialQueries: DifferentialQuery[] = [
  // composite keys: an all-integer pair (overlay path) and a text-led triple
  // (merge path), churned under replication by the composite-keys phase.
  {
    name: 'composite: one first part, ordered by the second',
    sql: 'SELECT slot_id, user_id, minutes, joined_at FROM checkins WHERE slot_id = 7 ORDER BY user_id',
    tables: ['checkins'],
  },
  {
    name: 'composite: grouped by the first part',
    sql: 'SELECT slot_id, COUNT(*) AS n, SUM(minutes) AS total, MAX(user_id) AS last_user FROM checkins GROUP BY slot_id ORDER BY slot_id',
    tables: ['checkins'],
  },
  {
    name: 'composite: exact key pairs, deleted and reinserted among them',
    sql:
      'SELECT slot_id, user_id, minutes FROM checkins ' +
      'WHERE (slot_id = 7 AND user_id = 3) OR (slot_id = 12 AND user_id = 25) OR (slot_id = 30 AND user_id = 15) ' +
      'OR (slot_id = 61 AND user_id = 2) OR (slot_id = 45 AND user_id = 30) ORDER BY slot_id, user_id',
    tables: ['checkins'],
  },
  {
    name: 'composite: a range on the first part with a filter on the second',
    sql: 'SELECT slot_id, user_id, minutes FROM checkins WHERE slot_id BETWEEN 10 AND 20 AND user_id > 20 ORDER BY slot_id, user_id',
    tables: ['checkins'],
  },
  {
    name: 'composite: descending key order with a limit',
    sql: 'SELECT slot_id, user_id FROM checkins ORDER BY slot_id DESC, user_id DESC LIMIT 15',
    tables: ['checkins'],
  },
  {
    name: 'composite: nulls in a non-key column under the key order',
    sql: 'SELECT slot_id, user_id FROM checkins WHERE joined_at IS NULL ORDER BY slot_id, user_id',
    tables: ['checkins'],
  },
  {
    name: 'composite: text-led key, one tenant and a user range',
    sql: 'SELECT tenant, user_id, harbor_id, progress FROM bookings WHERE tenant = \'t1\' AND user_id BETWEEN 3 AND 8 ORDER BY user_id, harbor_id',
    tables: ['bookings'],
  },
  {
    name: 'composite: text-led key grouped by its first part',
    sql: 'SELECT tenant, COUNT(*) AS n, SUM(progress) AS total FROM bookings GROUP BY tenant ORDER BY tenant',
    tables: ['bookings'],
  },
  {
    name: 'composite: join on two columns across both composite tables',
    sql:
      'SELECT a.slot_id, a.user_id, e.progress FROM checkins a ' +
      'JOIN bookings e ON e.user_id = a.user_id AND e.harbor_id = a.slot_id ' +
      "WHERE e.tenant = 't2' ORDER BY a.slot_id, a.user_id",
    tables: ['checkins', 'bookings'],
  },
  // conformance: a user's adversarial seed, exercised by design intent.
  {
    name: 'conformance: triple-alias person join with a dangling FK',
    sql:
      'SELECT f.factId, c.name AS created_by, u.name AS updated_by, o.name AS owned_by ' +
      'FROM Fact f LEFT JOIN Person c ON c.personId = f.createdBy ' +
      'LEFT JOIN Person u ON u.personId = f.updatedBy ' +
      'LEFT JOIN Person o ON o.personId = f.ownedBy ORDER BY f.factId',
    tables: ['Fact', 'Person'],
  },
  {
    // Which equal spelling represents a ci group is undefined in MySQL
    // itself, so the projection folds it: both engines must agree on the
    // groups, counts and sums, never on an unspecified representative.
    name: 'conformance: mixed-collation double grouping',
    sql:
      'SELECT UPPER(d.code) AS code_key, UPPER(d.label) AS label_key, ' +
      'COUNT(*) AS n, ROUND(SUM(f.amount), 2) AS total ' +
      'FROM Dim d JOIN Fact f ON f.dimId = d.dimId ' +
      'GROUP BY d.code, d.label ORDER BY code_key, label_key, n',
    tables: ['Dim', 'Fact'],
  },
  {
    name: 'conformance: enum ordinal ordering disagrees with labels',
    sql: 'SELECT dimId, status FROM Dim ORDER BY status, dimId',
    tables: ['Dim'],
  },
  {
    // TRIM folds the PAD-space representative the same way UPPER folds case.
    name: 'conformance: trailing-space grouping under PAD semantics',
    sql: "SELECT CONCAT('[', TRIM(padded), ']') AS k, COUNT(*) AS n FROM Dim GROUP BY padded ORDER BY k, n",
    tables: ['Dim'],
  },
  {
    name: 'conformance: case-variant code grouping',
    sql: 'SELECT UPPER(code) AS code_key, COUNT(*) AS n FROM Fact GROUP BY code ORDER BY code_key, n',
    tables: ['Fact'],
  },
  {
    name: 'conformance: anti-join finds the event-less dimension',
    sql:
      'SELECT d.dimId FROM Dim d LEFT JOIN Event e ON e.dimId = d.dimId ' +
      'WHERE e.eventId IS NULL ORDER BY d.dimId',
    tables: ['Dim', 'Event'],
  },
  {
    name: 'conformance: nullable join key NULL-extends',
    sql:
      'SELECT f.factId, d.code FROM Fact f LEFT JOIN Dim d ON d.dimId = f.nullableDimId ' +
      'ORDER BY f.factId',
    tables: ['Fact', 'Dim'],
  },
  {
    name: 'conformance: timestamp ties page deterministically with a tiebreaker',
    sql: 'SELECT factId, createdAt FROM Fact ORDER BY createdAt DESC, factId DESC LIMIT 5',
    tables: ['Fact'],
  },
  {
    name: 'conformance: date bucketing over the fact table',
    sql:
      'SELECT DATE(createdAt) AS d, COUNT(*) AS n, ROUND(SUM(amount), 2) AS total ' +
      'FROM Fact GROUP BY DATE(createdAt) ORDER BY d',
    tables: ['Fact'],
  },
  {
    name: 'conformance: decimal aggregate spanning negatives and zero',
    sql:
      'SELECT ROUND(SUM(amount), 2), ROUND(MIN(amount), 2), ROUND(MAX(amount), 2), COUNT(*) FROM Fact',
    tables: ['Fact'],
  },
  {
    name: 'point lookup by key',
    sql: 'SELECT id, name, email, tier, balance FROM customers WHERE id = 7',
    tables: ['customers'],
  },
  {
    name: 'range scan with compound predicate',
    sql:
      "SELECT id, customer_id, status, total FROM orders " +
      "WHERE total > 50 AND status <> 'cancelled' ORDER BY id LIMIT 50",
    tables: ['orders'],
  },
  {
    name: 'inner join with aggregation',
    sql:
      'SELECT c.tier, COUNT(*) AS orders_count, ROUND(SUM(o.total), 2) AS revenue ' +
      'FROM orders o JOIN customers c ON o.customer_id = c.id ' +
      'GROUP BY c.tier ORDER BY revenue DESC, c.tier',
    tables: ['orders', 'customers'],
  },
  {
    // A reported join shape, reduced to this fixture: an ON clause carrying BOTH an
    // equality and a comparison between the two inputs. The equality is what
    // the hash join keys on; the comparison is a residual tested per
    // candidate pair. Pintail rejected the whole join for the residual.
    name: 'join with a residual comparison between both inputs',
    sql:
      'SELECT COUNT(*) AS n FROM orders o ' +
      'JOIN order_items i ON i.order_id = o.id AND i.price <= o.total',
    tables: ['orders', 'order_items'],
  },
  {
    // The half that makes the residual load-bearing rather than cosmetic. An
    // order whose every item fails the residual must SURVIVE as a
    // NULL-extended row; moving the same predicate into WHERE drops it
    // instead, which is why the user had no semantics-preserving workaround.
    name: 'left join keeps rows whose only matches fail the residual',
    sql:
      'SELECT o.id, COUNT(i.order_id) AS kept ' +
      'FROM orders o LEFT JOIN order_items i ' +
      '  ON i.order_id = o.id AND i.price > o.total ' +
      'GROUP BY o.id ORDER BY o.id LIMIT 40',
    tables: ['orders', 'order_items'],
  },
  {
    // A residual referencing a nullable left column through COALESCE, which
    // is the exact shape of their liveClassEffectiveFrom predicate.
    name: 'residual comparison through coalesce on a nullable column',
    sql:
      'SELECT COUNT(*) AS n FROM customers c ' +
      'LEFT JOIN orders o ON o.customer_id = c.id ' +
      "  AND o.placed_on >= COALESCE(c.created_at, '1900-01-01')",
    tables: ['customers', 'orders'],
  },
  {
    // The reported production shape verbatim: one table read through TWO
    // aliases whose values differ per row, with references that are NULL or
    // DANGLING. Every failure mode is visible in the values: collapsing the
    // aliases changes names, and a dangling reference must come back NULL
    // rather than as the other alias's row.
    name: 'created-by and updated-by resolve through separate aliases',
    sql:
      'SELECT s.id, s.name, c.name AS created_by_name, u.name AS updated_by_name ' +
      'FROM staff s ' +
      'LEFT JOIN staff c ON c.id = s.created_by ' +
      'LEFT JOIN staff u ON u.id = s.updated_by ' +
      'ORDER BY s.id',
    tables: ['staff'],
  },
  {
    // The same pair with the join order reversed - the reporter established
    // the misattribution follows POSITION, not name.
    name: 'alias pair with the join order reversed',
    sql:
      'SELECT s.id, u.name AS updated_by_name, c.name AS created_by_name ' +
      'FROM staff s ' +
      'LEFT JOIN staff u ON u.id = s.updated_by ' +
      'LEFT JOIN staff c ON c.id = s.created_by ' +
      'ORDER BY s.id',
    tables: ['staff'],
  },
  {
    // The four-alias chain from the execution-budget phase, at a size where
    // the answer is byte-checkable. This is the shape where key ORIENTATION
    // goes wrong: with table-level provenance both sides of every conjunct
    // look identical, and a key compiled against the wrong side either
    // resolves to the wrong alias (same physical column, silently fine) or
    // fails to resolve at all.
    name: 'four aliases of one table joined in a chain',
    sql:
      'SELECT COUNT(*) AS n FROM staff a ' +
      'JOIN staff b ON a.manager_id = b.manager_id ' +
      'JOIN staff c ON c.manager_id = b.manager_id ' +
      'JOIN staff d ON d.manager_id = c.manager_id',
    tables: ['staff'],
  },
  {
    // A single-side conjunct on a self-join ON clause. Relation-instance
    // provenance is what lets this split to one input; before, a self-join
    // bailed out of splitting entirely because its sides looked identical.
    name: 'self-join with a single-side predicate in the ON clause',
    sql:
      'SELECT e.id, e.name, m.name AS manager_name ' +
      'FROM staff e ' +
      'JOIN staff m ON m.id = e.manager_id AND m.active = 1 ' +
      'ORDER BY e.id',
    tables: ['staff'],
  },
  {
    // Manager chain two levels up, LEFT so the roots survive NULL-extended.
    name: 'self-join manager chain preserves the roots',
    sql:
      'SELECT e.id, e.name, m.name AS manager, mm.name AS grand_manager ' +
      'FROM staff e ' +
      'LEFT JOIN staff m ON m.id = e.manager_id ' +
      'LEFT JOIN staff mm ON mm.id = m.manager_id ' +
      'ORDER BY e.id',
    tables: ['staff'],
  },
  {
    // A table joined twice under two aliases. Physically the two inputs are
    // the same database, table and column ids, so a resolver keyed on those
    // alone returns the FIRST alias for both - silently, with plausible
    // values. Reported against a staging table where 605 of 4067 rows
    // attributed an activity to the wrong person.
    //
    // The second alias deliberately matches NOTHING, so the correct answer
    // is NULL and the wrong answer is the first alias's row. A count would
    // not catch it; only the values do.
    name: 'a table joined twice under two aliases keeps them distinct',
    sql:
      'SELECT o.id, c1.name AS placer, c2.name AS phantom ' +
      'FROM orders o ' +
      'LEFT JOIN customers c1 ON c1.id = o.customer_id ' +
      'LEFT JOIN customers c2 ON c2.id = o.id + 100000 ' +
      'ORDER BY o.id LIMIT 30',
    tables: ['orders', 'customers'],
  },
  {
    // The same shape with the aliases reversed: the reporter found the bug
    // followed the JOIN POSITION rather than the name, so both orders have
    // to be covered.
    name: 'aliases stay distinct when the empty side joins first',
    sql:
      'SELECT o.id, c1.name AS phantom, c2.name AS placer ' +
      'FROM orders o ' +
      'LEFT JOIN customers c1 ON c1.id = o.id + 100000 ' +
      'LEFT JOIN customers c2 ON c2.id = o.customer_id ' +
      'ORDER BY o.id LIMIT 30',
    tables: ['orders', 'customers'],
  },
  {
    name: 'left join preserves unmatched rows',
    sql:
      'SELECT c.id, c.name, COUNT(o.id) AS order_count ' +
      'FROM customers c LEFT JOIN orders o ON o.customer_id = c.id ' +
      'GROUP BY c.id, c.name ORDER BY order_count DESC, c.id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'right join preserves unmatched rows',
    sql:
      'SELECT c.id, c.name, COUNT(o.id) AS order_count ' +
      'FROM orders o RIGHT JOIN customers c ON o.customer_id = c.id ' +
      'GROUP BY c.id, c.name ORDER BY order_count DESC, c.id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'three-way join through items',
    sql:
      'SELECT c.name, i.product, i.qty, ROUND(i.qty * i.price, 2) AS line_total ' +
      'FROM order_items i ' +
      'JOIN orders o ON i.order_id = o.id ' +
      'JOIN customers c ON o.customer_id = c.id ' +
      'ORDER BY line_total DESC, o.id, i.line_no LIMIT 40',
    tables: ['order_items', 'orders', 'customers'],
  },
  {
    name: 'union all across sources',
    sql:
      "SELECT id AS entity_id, 'customer' AS kind FROM customers WHERE tier = 'enterprise' " +
      'UNION ALL ' +
      "SELECT id AS entity_id, 'order' AS kind FROM orders WHERE total > 900 " +
      'ORDER BY kind, entity_id',
    tables: ['customers', 'orders'],
  },
  {
    name: 'intersect customer identifiers',
    sql:
      'SELECT id FROM customers WHERE id <= 30 ' +
      'INTERSECT SELECT customer_id FROM orders WHERE customer_id <= 30 ORDER BY id',
    tables: ['customers', 'orders'],
  },
  {
    name: 'except customer identifiers',
    sql:
      'SELECT id FROM customers WHERE id <= 30 ' +
      'EXCEPT SELECT customer_id FROM orders WHERE customer_id <= 30 ORDER BY id',
    tables: ['customers', 'orders'],
  },
  {
    // A reported shape: an ORDER BY expression over an aggregate. Neither an
    // output name nor a source column, so it needs a hidden projection
    // evaluated after grouping. Their workarounds - ORDER BY alias and
    // ORDER BY ordinal - already worked, which is what proved the aggregate
    // itself was reachable and only the expression form was not.
    // Tie-broken on status, an ENUM: the tie order proves the declared
    // ordinal governs the sort (it was retargeted to customer_id while
    // ENUM ordering diverged, and restored with the ordinal fix).
    name: 'order by an expression over an aggregate',
    sql:
      'SELECT status, COUNT(*) AS c FROM orders GROUP BY status ' +
      'ORDER BY COALESCE(COUNT(*), 0) DESC, status',
    tables: ['orders'],
  },
  {
    // A reporting shape: a whole tree over several
    // different aggregates, not a single wrapped call.
    name: 'order by a tree over several aggregates',
    sql:
      'SELECT o.customer_id, COUNT(*) AS orders_count FROM orders o ' +
      'GROUP BY o.customer_id ' +
      'ORDER BY (LEAST(30, COUNT(*) * 3.0) + LEAST(20, COALESCE(SUM(o.total), 0) / 100)) DESC, ' +
      '  o.customer_id LIMIT 25',
    tables: ['orders'],
  },
  {
    // An aggregate that appears ONLY in ORDER BY must still be computed
    // rather than left dangling.
    name: 'order by an aggregate absent from the select list',
    sql:
      'SELECT status FROM orders GROUP BY status ' +
      'ORDER BY SUM(total) DESC, status',
    tables: ['orders'],
  },
  {
    name: 'group by with having',
    sql:
      'SELECT customer_id, COUNT(*) AS n, ROUND(AVG(total), 2) AS avg_total ' +
      'FROM orders GROUP BY customer_id HAVING COUNT(*) >= 2 ' +
      'ORDER BY n DESC, customer_id LIMIT 30',
    tables: ['orders'],
  },
  {
    name: 'conditional decimal sum keeps the fraction',
    sql:
      'SELECT CAST(status AS CHAR) AS status_text, COUNT(*) AS n, ' +
      'SUM(CASE WHEN total > 100 THEN total ELSE 0 END) AS big_orders, ' +
      'SUM(CASE WHEN total > 100 THEN 1 ELSE 0 END) / COUNT(*) AS big_share ' +
      'FROM orders GROUP BY status_text ORDER BY status_text',
    tables: ['orders'],
  },
  {
    name: 'distinct count and min max',
    sql:
      'SELECT COUNT(DISTINCT customer_id) AS buyers, ' +
      'ROUND(MIN(total), 2) AS min_total, ROUND(MAX(total), 2) AS max_total FROM orders',
    tables: ['orders'],
  },
  {
    name: 'uncorrelated in-subquery',
    sql:
      'SELECT id, name FROM customers ' +
      "WHERE id IN (SELECT customer_id FROM orders WHERE status = 'delivered') " +
      'ORDER BY id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'correlated exists with inner predicate',
    sql:
      'SELECT c.id, c.name FROM customers c ' +
      "WHERE EXISTS (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.status = 'delivered') " +
      'ORDER BY c.id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'correlated scalar aggregate',
    sql:
      'SELECT c.id, (SELECT COUNT(*) FROM orders o WHERE o.customer_id = c.id) AS order_count ' +
      'FROM customers c ORDER BY c.id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'correlated scalar unique lookup',
    sql:
      'SELECT c.id, (SELECT o.total FROM orders o WHERE o.id = c.id) AS matching_total ' +
      'FROM customers c ORDER BY c.id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'scalar subquery threshold',
    sql:
      'SELECT id, total FROM orders ' +
      'WHERE total > (SELECT AVG(total) FROM orders) ORDER BY total DESC, id LIMIT 20',
    tables: ['orders'],
  },
  {
    name: 'non-recursive cte',
    sql:
      'WITH spend AS (' +
      '  SELECT customer_id, SUM(total) AS lifetime FROM orders GROUP BY customer_id' +
      ') ' +
      'SELECT c.id, c.name, ROUND(s.lifetime, 2) AS lifetime ' +
      'FROM customers c JOIN spend s ON s.customer_id = c.id ' +
      'ORDER BY lifetime DESC, c.id LIMIT 15',
    tables: ['customers', 'orders'],
  },
  {
    name: 'bounded recursive cte',
    sql:
      'WITH RECURSIVE seq(n) AS (' +
      'SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 10' +
      ') SELECT n FROM seq ORDER BY n',
    tables: [],
  },
  {
    name: 'date bucketing',
    sql:
      'SELECT YEAR(placed_on) AS yr, MONTH(placed_on) AS mo, COUNT(*) AS n ' +
      'FROM orders GROUP BY yr, mo ORDER BY yr, mo',
    tables: ['orders'],
  },
  {
    name: 'string functions and like',
    sql:
      "SELECT id, UPPER(name) AS shout, CHAR_LENGTH(name) AS len FROM customers " +
      "WHERE name LIKE '%a%' ORDER BY id LIMIT 25",
    tables: ['customers'],
  },
  {
    name: 'looker symmetric key helpers',
    sql:
      'SELECT id, MD5(CAST(id AS CHAR)) AS digest, ' +
      'CONV(SUBSTRING(MD5(CAST(id AS CHAR)), 1, 15), 16, 10) AS numeric_key, ' +
      "SUBSTRING_INDEX(email, '@', -1) AS email_domain " +
      'FROM customers ORDER BY id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'json constructor preserves json versus text',
    sql:
      "SELECT id, JSON_OBJECT('json', meta, 'text', CAST(meta AS CHAR)) AS object_value, " +
      'JSON_ARRAY(meta, CAST(meta AS CHAR)) AS array_value ' +
      'FROM customers ORDER BY id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'json aggregate embeds documents',
    sql:
      'SELECT id, JSON_ARRAYAGG(meta) AS documents FROM customers ' +
      'GROUP BY id ORDER BY id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'regular expression read transforms',
    sql:
      "SELECT id, REGEXP_LIKE(name, '^[[:alpha:]]'), " +
      "REGEXP_INSTR(name, '[0-9]+'), REGEXP_REPLACE(name, '[0-9]+', '#') " +
      'FROM customers ORDER BY id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'case expression buckets',
    sql:
      'SELECT CASE WHEN total >= 500 THEN \'high\' WHEN total >= 100 THEN \'mid\' ' +
      "ELSE 'low' END AS bucket, COUNT(*) AS n " +
      'FROM orders GROUP BY bucket ORDER BY bucket',
    tables: ['orders'],
  },
  {
    name: 'null handling',
    sql:
      'SELECT COUNT(*) AS with_null FROM orders WHERE updated_at IS NULL',
    tables: ['orders'],
  },
  {
    name: 'coalesce and ifnull',
    sql:
      "SELECT id, COALESCE(email, '<none>') AS contact FROM customers ORDER BY id LIMIT 25",
    tables: ['customers'],
  },
  {
    name: 'enum and set filters',
    sql:
      "SELECT id, tier, tags FROM customers WHERE tier IN ('pro', 'enterprise') " +
      'ORDER BY id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'unsigned boundary readback',
    sql: 'SELECT id, u8, u16, u32, u64, s64 FROM counters ORDER BY id',
    tables: ['counters'],
  },
  {
    name: 'json: a stored document reads back as the text the source stores',
    sql:
      // The two texts ride in a JSON array: what is checked here is what
      // they say, and a bare CAST(json AS CHAR) is a LONGTEXT on the wire.
      "SELECT id, note, body, JSON_ARRAY(CAST(body AS CHAR), CONCAT(body, '')) AS written, SHA(body) AS digest, " +
      "LENGTH(body) AS bytes, JSON_EXTRACT(body, '$.k') AS k, body ->> '$.k' AS k_text, body -> '$.n' AS n, " +
      "body -> '$[6]' AS wide " +
      'FROM documents ORDER BY id',
    tables: ['documents'],
  },
  {
    name: 'derived table',
    sql:
      'SELECT bucket_day, COUNT(*) AS orders_that_day FROM (' +
      '  SELECT id, placed_on AS bucket_day FROM orders' +
      ') d GROUP BY bucket_day ORDER BY orders_that_day DESC, bucket_day LIMIT 15',
    tables: ['orders'],
  },
  {
    name: 'group_concat single expression',
    sql:
      'SELECT customer_id, GROUP_CONCAT(DISTINCT status) AS statuses ' +
      'FROM orders GROUP BY customer_id ORDER BY customer_id LIMIT 10',
    tables: ['orders'],
    csvColumns: [1],
  },
  {
    name: 'window ranking per group',
    sql:
      'SELECT id, customer_id, ROW_NUMBER() OVER (PARTITION BY customer_id ORDER BY id) AS seq ' +
      'FROM orders ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'window share of total over grouped output',
    sql:
      // CAST the ENUM tiebreaker: MySQL orders bare ENUMs by declaration
      // index while Pintail orders them as text (documented limitation).
      'SELECT status, COUNT(*) AS n, ' +
      'ROUND(COUNT(*) * 100 / SUM(COUNT(*)) OVER (), 2) AS pct, ' +
      'ROW_NUMBER() OVER (ORDER BY COUNT(*) DESC, CAST(status AS CHAR)) AS busiest ' +
      'FROM orders GROUP BY status ORDER BY busiest',
    tables: ['orders'],
  },
  {
    name: 'window running total',
    sql:
      'SELECT id, ROUND(SUM(total) OVER (ORDER BY id), 2) AS running ' +
      'FROM orders ORDER BY id LIMIT 30',
    tables: ['orders'],
  },
  // --- diversify batch: typed / multi-join / reject-adjacent product shapes ---
  {
    name: 'decimal column average beyond simple sum',
    sql:
      'SELECT customer_id, ROUND(AVG(total), 4) AS avg_total, ' +
      'ROUND(SUM(total) / COUNT(*), 4) AS mean_check ' +
      'FROM orders GROUP BY customer_id HAVING COUNT(*) >= 2 ' +
      'ORDER BY avg_total DESC, customer_id LIMIT 20',
    tables: ['orders'],
  },
  {
    // The high-volume generated oracle found that SQL's unary-minus AST
    // around `-2` sent an exact computed DECIMAL through approximate
    // nearest-even rounding: the seeded 50.00 row returned 0, not 100.
    name: 'computed decimal rounds negative digits half away from zero',
    sql:
      'SELECT id, total, ROUND(total + 0.00, -2) AS rounded, ' +
      'TRUNCATE(total + 0.00, -2) AS truncated FROM orders ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'json extract filter on customer meta',
    sql:
      "SELECT id, meta ->> '$.tier' AS tier_path, JSON_TYPE(meta) AS meta_type " +
      'FROM customers WHERE meta IS NOT NULL ORDER BY id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'fan-out join group concat line products',
    sql:
      'SELECT o.id, o.customer_id, COUNT(i.line_no) AS line_count, ' +
      'ROUND(SUM(i.qty * i.price), 2) AS items_total ' +
      'FROM orders o JOIN order_items i ON i.order_id = o.id ' +
      'GROUP BY o.id, o.customer_id HAVING COUNT(i.line_no) >= 1 ' +
      'ORDER BY items_total DESC, o.id LIMIT 30',
    tables: ['orders', 'order_items'],
  },
  {
    name: 'outer join customers without recent orders',
    sql:
      'SELECT c.id, c.name, o.id AS order_id ' +
      'FROM customers c LEFT JOIN orders o ON o.customer_id = c.id AND o.total > 500 ' +
      'WHERE o.id IS NULL ORDER BY c.id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'set op union distinct tiers and statuses',
    sql:
      "SELECT CAST(tier AS CHAR) AS label FROM customers WHERE id <= 20 " +
      'UNION ' +
      "SELECT CAST(status AS CHAR) AS label FROM orders WHERE id <= 20 " +
      'ORDER BY label',
    tables: ['customers', 'orders'],
  },
  {
    name: 'temporal convert and date_format grain',
    sql:
      "SELECT DATE_FORMAT(placed_on, '%Y-%m-01') AS month_grain, COUNT(*) AS n, " +
      'ROUND(SUM(total), 2) AS revenue FROM orders ' +
      "GROUP BY month_grain ORDER BY month_grain",
    tables: ['orders'],
  },
  {
    name: 'correlated not exists open orders',
    sql:
      'SELECT c.id, c.name FROM customers c ' +
      "WHERE NOT EXISTS (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.status = 'pending') " +
      'ORDER BY c.id LIMIT 25',
    tables: ['customers', 'orders'],
  },
  {
    name: 'window lag payment-shaped totals',
    sql:
      'SELECT id, customer_id, total, ' +
      'LAG(total) OVER (PARTITION BY customer_id ORDER BY id) AS prev_total ' +
      'FROM orders ORDER BY customer_id, id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'multi-key join items to orders',
    sql:
      'SELECT i.order_id, i.line_no, o.status, ROUND(i.qty * i.price, 2) AS line_total ' +
      'FROM order_items i JOIN orders o ' +
      'ON i.order_id = o.id AND o.customer_id = o.customer_id ' +
      "WHERE o.status IN ('delivered', 'shipped') " +
      'ORDER BY line_total DESC, i.order_id, i.line_no LIMIT 40',
    tables: ['order_items', 'orders'],
  },
  {
    name: 'between and null-safe coalesce on balance',
    sql:
      'SELECT id, name, COALESCE(balance, 0) AS bal FROM customers ' +
      'WHERE COALESCE(balance, 0) BETWEEN 0 AND 500 ORDER BY bal DESC, id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'intersect all-style customer buyers',
    sql:
      'SELECT customer_id AS id FROM orders WHERE total > 10 ' +
      'INTERSECT ' +
      'SELECT id FROM customers WHERE id <= 50 ' +
      'ORDER BY id LIMIT 30',
    tables: ['orders', 'customers'],
  },
  {
    name: 'derived table status revenue share',
    sql:
      'SELECT status, revenue, ' +
      'ROUND(revenue * 100 / SUM(revenue) OVER (), 2) AS pct ' +
      'FROM (' +
      '  SELECT CAST(status AS CHAR) AS status, SUM(total) AS revenue FROM orders GROUP BY status' +
      ') s ORDER BY revenue DESC, status',
    tables: ['orders'],
  },
  // --- utf8mb4_general_ci ---
  //
  // The executor compares one collation, utf8mb4_0900_ai_ci, and refuses the
  // rest at bind time. general_ci is MySQL 5.x's default and most existing
  // schemas still carry it, so these run against a column declared with it.
  // They WARN until the executor can compare it, then flip to PASS - which is
  // what makes the fix verifiable rather than asserted.
  {
    name: 'general_ci: equality folds ASCII case',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE legacy_label = 'active'",
    tables: ['customers'],
  },
  // utf8mb4_unicode_ci is UCA 4.0.0 - the collation a pre-8 schema names
  // explicitly. These run against a column declared with it, and each one
  // asks for behaviour general_ci cannot produce, so a fallback to either
  // neighbouring collation fails them rather than passing quietly.
  {
    // straße = strasse: one character weighing two.
    name: 'unicode_ci: equality expands the characters MySQL expands',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE unicode_label = 'strasse'",
    tables: ['customers'],
  },
  {
    name: 'unicode_ci: equality folds case and accents',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE unicode_label = 'arger'",
    tables: ['customers'],
  },
  {
    // Matches 'a' and 'a ' and the no-break space, but NOT 'a<tab>': the pad
    // puts a space against the tab and a space outweighs it.
    name: 'unicode_ci: trailing spaces are insignificant (PAD SPACE)',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE unicode_label = 'a'",
    tables: ['customers'],
  },
  {
    // A combining mark weighs nothing, so the decomposed form equals the
    // composed one and both equal the bare letter.
    name: 'unicode_ci: a combining mark weighs nothing',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE unicode_label = '\u{e1}'",
    tables: ['customers'],
  },
  {
    name: 'unicode_ci: grouping partitions by collated equality',
    sql: 'SELECT unicode_label, COUNT(*) AS n FROM customers GROUP BY unicode_label ORDER BY n DESC, unicode_label',
    tables: ['customers'],
  },
  {
    // Latin sorts below a CJK ideograph, which weighs from its code point.
    name: 'unicode_ci: ordering follows the collation, not code points',
    sql: 'SELECT unicode_label FROM customers WHERE unicode_label IS NOT NULL ORDER BY unicode_label, id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'unicode_ci: DISTINCT collapses collation-equal values',
    sql: 'SELECT DISTINCT unicode_label FROM customers ORDER BY unicode_label',
    tables: ['customers'],
  },
  {
    name: 'unicode_ci: joining on a collated column',
    sql: 'SELECT COUNT(*) AS n FROM customers c JOIN customers d ON c.unicode_label = d.unicode_label',
    tables: ['customers'],
  },
  {
    // The two collations fold different sets, so the counts differ - which
    // is the check that each column is compared under its OWN collation
    // rather than one applied to both.
    name: 'unicode_ci: folds a different set than general_ci does',
    sql: 'SELECT COUNT(DISTINCT unicode_label) AS uca_folds, COUNT(DISTINCT legacy_label) AS ci_folds FROM customers',
    tables: ['customers'],
  },
  {
    name: 'unicode_ci: extremes follow the collation',
    sql: 'SELECT MIN(unicode_label) AS lo, MAX(unicode_label) AS hi FROM customers',
    tables: ['customers'],
  },
  {
    name: 'unicode_ci: IN membership uses the collation',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE unicode_label IN ('STRASSE', 'aether')",
    tables: ['customers'],
  },
  {
    name: 'general_ci: equality folds Latin-1 accents onto the base letter',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE legacy_label = 'arger'",
    tables: ['customers'],
  },
  {
    name: 'general_ci: trailing spaces are insignificant (PAD SPACE)',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE legacy_label = 'pending'",
    tables: ['customers'],
  },
  {
    name: 'general_ci: every supplementary character compares equal',
    sql: "SELECT COUNT(*) AS n FROM customers WHERE legacy_label = '\u{1f600}'",
    tables: ['customers'],
  },
  {
    name: 'general_ci: grouping partitions by collated equality',
    sql: 'SELECT legacy_label, COUNT(*) AS n FROM customers GROUP BY legacy_label ORDER BY n DESC, legacy_label',
    tables: ['customers'],
  },
  {
    name: 'general_ci: ordering follows the collation, not code points',
    sql: 'SELECT legacy_label FROM customers WHERE legacy_label IS NOT NULL ORDER BY legacy_label, id LIMIT 25',
    tables: ['customers'],
  },
  {
    name: 'general_ci: DISTINCT collapses collation-equal values',
    sql: 'SELECT DISTINCT legacy_label FROM customers ORDER BY legacy_label',
    tables: ['customers'],
  },
  {
    // Counts only. Which SPELLING a case-insensitive group reports is the
    // separate case below; this one asserts that the join matches the right
    // rows, which is what the collation decides.
    name: 'general_ci: joining on a collated column',
    sql: 'SELECT COUNT(*) AS n FROM customers c JOIN customers d ON c.legacy_label = d.legacy_label',
    tables: ['customers'],
  },
  {
    // 'Active' and 'active' are one group under general_ci, and both engines
    // agree on its size - the counts match exactly. They disagree on which of
    // the two spellings represents it, because each reports the first one its
    // own scan happened to reach, and the scans do not share an order. MySQL
    // does not define this either; matching it would mean matching its row
    // order, which is not something a different storage engine can promise.
    name: 'general_ci: representative spelling of a collated group',
    sql: 'SELECT legacy_label, COUNT(*) AS n FROM customers GROUP BY legacy_label ORDER BY n, legacy_label',
    tables: ['customers'],
    documentedGap:
      'the spelling reported for a case-insensitively equal group follows scan order, which differs from MySQL (#10)',
  },
  {
    // Every comparison here is internally consistent - the join compares two
    // general_ci columns, the grouping compares one 0900_ai_ci column - and
    // MySQL answers it. Pintail resolves ONE collation per query, so it
    // refuses. A real limitation of that choice, kept visible rather than
    // written out of the corpus.
    name: 'general_ci: mixing collations across separate comparisons',
    sql: 'SELECT c.tier, COUNT(*) AS n FROM customers c JOIN customers d ON c.legacy_label = d.legacy_label GROUP BY c.tier ORDER BY c.tier',
    tables: ['customers'],
    documentedGap:
      'a query whose comparisons use different collations is refused; pintail resolves one collation per query (#10)',
  },
  {
    // MySQL orders an ENUM by its DECLARED ordinal - for orders.status that
    // is pending, processing, shipped, delivered, cancelled - never by the
    // label text. The whole family below pins the ordinal rule across every
    // surface it governs; label ordering passes none of them, because the
    // declaration order and the alphabetical order disagree everywhere.
    name: 'enum: order by ascends by declared ordinal',
    sql: 'SELECT id, status FROM orders ORDER BY status, id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'enum: order by descends by declared ordinal',
    sql: 'SELECT id, status FROM orders ORDER BY status DESC, id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'enum: min and max compare as strings',
    sql: 'SELECT MIN(status), MAX(status) FROM orders',
    tables: ['orders'],
  },
  {
    // MySQL compares an ENUM to a string constant AS A STRING (confirmed
    // differentially); only sorting follows the declared ordinal.
    name: 'enum: a greater-than range compares as strings',
    sql: "SELECT COUNT(*) FROM orders WHERE status > 'processing'",
    tables: ['orders'],
  },
  {
    name: 'enum: a less-than range compares as strings',
    sql: "SELECT COUNT(*) FROM orders WHERE status < 'delivered'",
    tables: ['orders'],
  },
  {
    name: 'enum: between compares as strings',
    sql: "SELECT COUNT(*) FROM orders WHERE status BETWEEN 'processing' AND 'delivered'",
    tables: ['orders'],
  },
  {
    name: 'enum: distinct orders by ordinal',
    sql: 'SELECT DISTINCT status FROM orders ORDER BY status',
    tables: ['orders'],
  },
  {
    name: 'enum: a limited sort keeps the lowest ordinals',
    sql: 'SELECT id, status FROM orders ORDER BY status, id LIMIT 5',
    tables: ['orders'],
  },
  {
    name: 'enum: a window order walks the ordinal',
    sql:
      'SELECT id, status, ROW_NUMBER() OVER (ORDER BY status, id) AS r ' +
      'FROM orders ORDER BY r LIMIT 40',
    tables: ['orders'],
  },
  {
    // Grouping keys of two collations answers, each key folded by its own
    // rules (the 0.0.3 refusal on two grouped text keys of different collations).
    // Wrapped in a count so the assertion is fold arithmetic, not the
    // representative spelling documented as gap #10.
    name: 'collation: mixed grouping answers with per-key folds',
    sql:
      'SELECT COUNT(*) AS n_groups FROM ' +
      '(SELECT legacy_label, tier FROM customers GROUP BY legacy_label, tier) g',
    tables: ['customers'],
  },
  {
    // Each DISTINCT folds under its own column's collation in one query:
    // legacy_label under general_ci, name under 0900_ai_ci.
    name: 'collation: distinct counts fold per column collation',
    sql: 'SELECT COUNT(DISTINCT legacy_label) AS ci_folds, COUNT(DISTINCT name) AS ai_folds FROM customers',
    tables: ['customers'],
  },
  {
    name: 'collation: regrouping a mixed grouping stays exact',
    sql:
      'SELECT tier, COUNT(*) AS n FROM ' +
      '(SELECT legacy_label, tier FROM customers GROUP BY legacy_label, tier) g ' +
      'GROUP BY tier ORDER BY tier',
    tables: ['customers'],
  },
  {
    // MySQL orders a SET by its member bitmask ('fragile'=1 before
    // 'tracked'=8, 'fragile,priority'=5 between), never alphabetically.
    name: 'set: order by walks the member bitmask',
    sql: 'SELECT id, services FROM shipments ORDER BY services, id',
    tables: ['shipments'],
  },
  {
    name: 'set: grouping orders groups by bitmask',
    sql: 'SELECT services, COUNT(*) FROM shipments GROUP BY services ORDER BY services',
    tables: ['shipments'],
  },
  {
    // ENUM('') has a REAL empty member at ordinal 1: it sorts and groups
    // FIRST by declaration index, and 'zz' (2) stays ahead of 'aa' (3) —
    // a path that demotes '' to plain text goes alphabetical instead.
    name: 'enum: the empty member groups by its ordinal',
    sql: 'SELECT v, COUNT(*) AS n FROM badges GROUP BY v ORDER BY v',
    tables: ['badges'],
  },
  {
    name: 'enum: the empty member sorts by its ordinal',
    sql: 'SELECT id FROM badges ORDER BY v, id',
    tables: ['badges'],
  },
  {
    name: 'enum: the empty member is selectable by text',
    sql: "SELECT COUNT(*) AS n FROM badges WHERE v = ''",
    tables: ['badges'],
  },
  {
    // GEOMETRY reads back byte-identical to MySQL: internal SRID + WKB.
    name: 'geometry: hex round-trips the internal format',
    sql: 'SELECT id, HEX(route) FROM shipments ORDER BY id',
    tables: ['shipments'],
  },
  {
    // MySQL's LENGTH of a geometry is the WKB byte count plus the 4-byte
    // SRID prefix; both engines must agree on the exact byte size.
    name: 'geometry: byte length includes the srid prefix',
    sql: 'SELECT id, LENGTH(route) AS bytes FROM shipments ORDER BY id',
    tables: ['shipments'],
  },
  {
    name: 'geometry: null routes filter and count',
    sql:
      'SELECT COUNT(*) AS total, COUNT(route) AS routed FROM shipments',
    tables: ['shipments'],
  },
  {
    name: 'geometry: spatial functions read replicated geometry',
    sql:
      'SELECT id, ST_AsText(route) AS wkt, ST_GeometryType(route) AS kind, ' +
      'ST_SRID(route) AS srid, ST_Length(route) AS length FROM shipments ORDER BY id',
    tables: ['shipments'],
  },
  {
    name: 'geometry: spatial predicates filter replicated rows',
    sql:
      'SELECT id FROM shipments ' +
      "WHERE ST_Intersects(route, ST_GeomFromText('POLYGON((0 0,3 0,3 3,0 3,0 0))')) " +
      "OR ST_Distance(route, ST_GeomFromText('POINT(-112 50)')) < 1 ORDER BY id",
    tables: ['shipments'],
  },
  {
    name: 'set: find_in_set filters by membership',
    sql:
      "SELECT id, tags FROM customers WHERE FIND_IN_SET('vip', tags) > 0 ORDER BY id",
    tables: ['customers'],
  },
  {
    // Confirmed against live 8.4: comparing a SET to a string does NOT
    // reorder members - 'vip,alpha' matches nothing, only the stored
    // declaration-order spelling 'alpha,vip' matches. Both directions
    // are pinned so neither engine starts normalizing.
    name: 'set: equality is literal, not member-normalized',
    sql:
      "SELECT SUM(tags = 'vip,alpha') AS reversed_hits, SUM(tags = 'alpha,vip') AS declared_hits " +
      'FROM customers',
    tables: ['customers'],
  },
  {
    name: 'set: distinct values walk the bitmask including empty',
    sql: 'SELECT DISTINCT tags FROM customers ORDER BY tags',
    tables: ['customers'],
  },
  {
    name: 'set: grouped counts order by bitmask not text',
    sql: 'SELECT tags, COUNT(*) AS n FROM customers GROUP BY tags ORDER BY tags',
    tables: ['customers'],
  },
  {
    // MySQL compares SET values numerically (by member bitmask), so a
    // range predicate over tags is a bitmask range, not a string range.
    name: 'set: a range predicate compares the bitmask',
    sql: "SELECT id, tags FROM customers WHERE tags > 'alpha' ORDER BY tags, id",
    tables: ['customers'],
  },

  // -------------------------------------------------------------------------
  // Corpus rebalancing (2026-08-21 audit): the shapes below widen the thin
  // spots the diversity audit named - joins past three tables, JSON reads
  // beyond one extract, temporal grains beyond DATE_FORMAT, and regex beyond
  // a single query. The star schema (Fact/Dim/Person/Event) carries the
  // high-arity joins; the row counts stay small so the sweep stays fast.

  { // 4 aliases, 3 tables: the star's audit columns resolve through two
    // Person aliases while the dimension inner-joins.
    name: 'star: fact with dimension and two audit persons',
    sql:
      'SELECT f.factId, d.code, pc.name AS created_by, pu.name AS updated_by ' +
      'FROM Fact f JOIN Dim d ON d.dimId = f.dimId ' +
      'LEFT JOIN Person pc ON pc.personId = f.createdBy ' +
      'LEFT JOIN Person pu ON pu.personId = f.updatedBy ORDER BY f.factId',
    tables: ['Fact', 'Dim', 'Person'],
  },
  {
    name: 'star: five-alias chain fans out through events',
    sql:
      'SELECT f.factId, d.code, e.eventId, p.name AS owner ' +
      'FROM Fact f JOIN Dim d ON d.dimId = f.dimId ' +
      'LEFT JOIN Event e ON e.dimId = d.dimId ' +
      'LEFT JOIN Person p ON p.personId = f.ownedBy ' +
      'ORDER BY f.factId, e.eventId, d.code',
    tables: ['Fact', 'Dim', 'Event', 'Person'],
  },
  {
    name: 'star: grouped rollup counts facts and events per dimension',
    sql:
      'SELECT d.dimId, UPPER(d.code) AS code_key, COUNT(DISTINCT f.factId) AS facts, ' +
      'COUNT(DISTINCT e.eventId) AS events ' +
      'FROM Dim d LEFT JOIN Fact f ON f.dimId = d.dimId ' +
      'LEFT JOIN Event e ON e.dimId = d.dimId ' +
      'GROUP BY d.dimId, code_key ORDER BY d.dimId',
    tables: ['Dim', 'Fact', 'Event'],
  },
  {
    name: 'star: five tables bridge the shop and the star',
    sql:
      'SELECT i.order_id, i.line_no, c.name AS customer, f.code AS fact_code, d.code AS dim_code ' +
      'FROM order_items i JOIN orders o ON o.id = i.order_id ' +
      'JOIN customers c ON c.id = o.customer_id ' +
      'JOIN Fact f ON f.factId = i.line_no ' +
      'LEFT JOIN Dim d ON d.dimId = f.dimId ' +
      'ORDER BY i.order_id, i.line_no',
    tables: ['order_items', 'orders', 'customers', 'Fact', 'Dim'],
  },
  {
    name: 'star: null join keys stay unmatched through a four-table chain',
    sql:
      'SELECT f.factId, d2.code AS nullable_dim, p.name AS owner, e.eventId ' +
      'FROM Fact f LEFT JOIN Dim d2 ON d2.dimId = f.nullableDimId ' +
      'LEFT JOIN Person p ON p.personId = f.ownedBy ' +
      'LEFT JOIN Event e ON e.dimId = f.nullableDimId ' +
      'ORDER BY f.factId, e.eventId',
    tables: ['Fact', 'Dim', 'Person', 'Event'],
  },
  {
    name: 'star: date-windowed join keeps only overlapping activity',
    sql:
      'SELECT f.factId, e.eventId, e.at FROM Fact f JOIN Event e ON e.dimId = f.dimId ' +
      "WHERE e.at >= '2025-01-01' AND f.createdAt < '2025-07-23' " +
      'ORDER BY f.factId, e.eventId',
    tables: ['Fact', 'Event'],
  },
  {
    name: 'json: length and keys survive null documents',
    sql: 'SELECT id, JSON_LENGTH(meta) AS len, JSON_KEYS(meta) AS ks FROM customers ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'json: contains_path filters the documented rows',
    sql:
      "SELECT id FROM customers WHERE JSON_CONTAINS_PATH(meta, 'one', '$.score') ORDER BY id",
    tables: ['customers'],
  },
  {
    name: 'json: json_value reads a scalar with sql semantics',
    sql:
      "SELECT id, JSON_VALUE(meta, '$.score') AS score FROM customers " +
      'WHERE meta IS NOT NULL ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'json: object construction embeds an extracted scalar',
    sql:
      "SELECT id, JSON_OBJECT('tier', tier, 'score', meta -> '$.score') AS doc " +
      'FROM customers ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'json: search locates a literal value',
    sql: "SELECT id, JSON_SEARCH(meta, 'one', 'en') AS hit FROM customers ORDER BY id",
    tables: ['customers'],
  },
  {
    name: 'json: grouping by an extracted scalar',
    sql:
      "SELECT meta ->> '$.lang' AS lang, COUNT(*) AS n FROM customers GROUP BY lang ORDER BY lang",
    tables: ['customers'],
  },
  {
    name: 'json: merge_patch overlays and reads back',
    sql:
      'SELECT id, JSON_TYPE(JSON_MERGE_PATCH(meta, \'{"seen":true}\')) AS t, ' +
      "JSON_UNQUOTE(JSON_EXTRACT(JSON_MERGE_PATCH(meta, '{\"seen\":true}'), '$.seen')) AS seen " +
      'FROM customers WHERE meta IS NOT NULL ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'temporal: quarter, weekday and name grains agree',
    sql:
      'SELECT id, QUARTER(placed_on) AS q, DAYOFWEEK(placed_on) AS dw, ' +
      'DAYNAME(placed_on) AS dn, MONTHNAME(placed_on) AS mn FROM orders ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'temporal: month-end bucketing via last_day',
    sql:
      'SELECT LAST_DAY(placed_on) AS month_end, COUNT(*) AS n FROM orders ' +
      'GROUP BY month_end ORDER BY month_end',
    tables: ['orders'],
  },
  {
    name: 'temporal: timestampdiff spans date and datetime operands',
    sql:
      'SELECT factId, TIMESTAMPDIFF(DAY, effectiveFrom, createdAt) AS age_days ' +
      'FROM Fact ORDER BY factId',
    tables: ['Fact'],
  },
  {
    name: 'temporal: datetime range keeps the year window',
    sql:
      "SELECT eventId, at FROM Event WHERE at BETWEEN '2025-01-01' AND '2025-12-31 23:59:59' " +
      'ORDER BY eventId',
    tables: ['Event'],
  },
  {
    name: 'temporal: date_sub bound in the predicate',
    sql:
      "SELECT id FROM orders WHERE placed_on >= DATE_SUB('2024-12-31', INTERVAL 6 MONTH) " +
      'ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'temporal: year-month split grouping',
    sql:
      'SELECT YEAR(placed_on) AS y, MONTH(placed_on) AS m, COUNT(*) AS n FROM orders ' +
      'GROUP BY y, m ORDER BY y, m',
    tables: ['orders'],
  },
  {
    name: 'temporal: sub-day grains on a microsecond timestamp',
    sql:
      'SELECT id, HOUR(updated_at) AS h, MINUTE(updated_at) AS mi FROM orders ' +
      'WHERE updated_at IS NOT NULL ORDER BY id LIMIT 30',
    tables: ['orders'],
  },
  {
    name: 'regex: substr extracts the mail domain',
    sql: "SELECT id, REGEXP_SUBSTR(email, '@[a-z.]+') AS domain FROM customers ORDER BY id",
    tables: ['customers'],
  },
  {
    name: 'regex: the REGEXP operator anchors a class',
    sql: "SELECT id, name FROM customers WHERE name REGEXP '^[A-G]' ORDER BY id",
    tables: ['customers'],
  },
  {
    name: 'regex: replace folds suffix classes before grouping',
    sql:
      "SELECT REGEXP_REPLACE(status, '(ing|ed)$', '*') AS s, COUNT(*) AS n FROM orders " +
      'GROUP BY status ORDER BY s, n',
    tables: ['orders'],
  },

  // -------------------------------------------------------------------------
  // BI-tool shapes (tests/corpus/bi-shapes.sql), previously an optional
  // side harness, now gate queries. Each is the documented compilation
  // pattern of Metabase, Superset, Looker or Tableau, adapted to the gate
  // schema with deterministic anchors: fixed dates replace CURDATE(),
  // ties order through id, and ANY_VALUE reads a group-constant column.

  {
    name: 'bi metabase: month grain through convert_tz',
    sql:
      "SELECT DATE_FORMAT(CONVERT_TZ(updated_at, '+00:00', '-05:00'), '%Y-%m-01') AS grain, " +
      'COUNT(*) AS n, ROUND(SUM(total), 2) AS revenue FROM orders ' +
      'WHERE updated_at IS NOT NULL GROUP BY grain ORDER BY grain',
    tables: ['orders'],
  },
  {
    name: 'bi metabase: iso week bucketing',
    sql:
      "SELECT DATE_FORMAT(placed_on, '%x-%v') AS iso_week, COUNT(*) AS n FROM orders " +
      'GROUP BY iso_week ORDER BY iso_week',
    tables: ['orders'],
  },
  {
    name: 'bi metabase: display formats for weekday, pretty date and clock',
    sql:
      "SELECT id, DATE_FORMAT(placed_on, '%W') AS weekday_name, " +
      "DATE_FORMAT(placed_on, '%b %e, %Y') AS pretty, DATE_FORMAT(updated_at, '%r') AS clock " +
      'FROM orders ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'bi metabase: previous-period revenue window',
    sql:
      'SELECT ROUND(COALESCE(SUM(total), 0), 2) AS revenue FROM orders ' +
      "WHERE placed_on >= DATE_ADD('2024-07-01', INTERVAL -1 MONTH) AND placed_on < '2024-07-01'",
    tables: ['orders'],
  },
  {
    name: 'bi superset: week-start grain with a rolling average',
    sql:
      'SELECT DATE_ADD(placed_on, INTERVAL -WEEKDAY(placed_on) DAY) AS week_start, ' +
      'ROUND(SUM(total), 2) AS revenue, ' +
      'ROUND(AVG(SUM(total)) OVER (ORDER BY DATE_ADD(placed_on, INTERVAL -WEEKDAY(placed_on) DAY) ' +
      'ROWS BETWEEN 6 PRECEDING AND CURRENT ROW), 2) AS rolling_7 ' +
      'FROM orders GROUP BY week_start ORDER BY week_start',
    tables: ['orders'],
  },
  {
    name: 'bi superset: running total over grouped revenue',
    sql:
      'SELECT customer_id, ROUND(SUM(total), 2) AS revenue, ' +
      'ROUND(SUM(SUM(total)) OVER (ORDER BY customer_id ' +
      'ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW), 2) AS running ' +
      'FROM orders GROUP BY customer_id ORDER BY customer_id',
    tables: ['orders'],
  },
  {
    name: 'bi superset: lag and lead against a named window',
    sql:
      'SELECT id, total, LAG(total, 1, 0) OVER w AS prev_total, LEAD(total) OVER w AS next_total ' +
      'FROM orders WINDOW w AS (PARTITION BY customer_id ORDER BY placed_on, id) ' +
      'ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'bi superset: quartile counts from ntile',
    sql:
      'SELECT quartile, COUNT(*) AS n FROM ' +
      '(SELECT NTILE(4) OVER (ORDER BY total, id) AS quartile FROM orders) q ' +
      'GROUP BY quartile ORDER BY quartile',
    tables: ['orders'],
  },
  {
    name: 'bi superset: first and last value over an unbounded frame',
    sql:
      'SELECT id, FIRST_VALUE(status) OVER w AS first_status, LAST_VALUE(status) OVER w AS last_status ' +
      'FROM orders WINDOW w AS (PARTITION BY customer_id ORDER BY placed_on, id ' +
      'ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'bi superset: compound interval grains',
    sql:
      "SELECT id, DATE_ADD(updated_at, INTERVAL '1-2' YEAR_MONTH) AS shifted, " +
      "DATE_SUB(updated_at, INTERVAL '3 4:00:00' DAY_SECOND) AS backdated " +
      'FROM orders WHERE updated_at IS NOT NULL ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    // Looker's symmetric aggregate: MD5 the key, CONV a 15-hex-digit
    // prefix to decimal, scale, and reassemble a fan-out-safe SUM.
    name: 'bi looker: symmetric aggregate across a fanned-out join',
    sql:
      'SELECT COALESCE(CAST(SUM(DISTINCT CAST(CONV(SUBSTR(MD5(o.id), 1, 15), 16, 10) AS DECIMAL(38,0)) * 1000000000 ' +
      '+ CAST(o.total * 100 AS DECIMAL(38,0))) ' +
      '- SUM(DISTINCT CAST(CONV(SUBSTR(MD5(o.id), 1, 15), 16, 10) AS DECIMAL(38,0)) * 1000000000) ' +
      'AS DECIMAL(38,0)) / 100, 0) AS total_revenue ' +
      'FROM orders o LEFT JOIN order_items i ON i.order_id = o.id',
    tables: ['orders', 'order_items'],
  },
  {
    // ANY_VALUE over a group-constant column so both engines must agree.
    name: 'bi looker: any_value reads a functionally dependent column',
    sql:
      'SELECT id, ANY_VALUE(status) AS a_status, COUNT(*) AS n FROM orders ' +
      'GROUP BY id ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    // A dashboard's analytics endpoint, in this corpus's tables: group by the
    // foreign key, read the LEFT JOINed dimension's name. MySQL proves the
    // name single-valued through customers' primary key; Pintail refused the
    // whole family with ER_WRONG_FIELD_WITH_GROUP until it proved the same.
    name: 'bi looker: a grouped foreign key reads the joined dimension',
    sql:
      'SELECT c.name AS customer, ' +
      "COUNT(DISTINCT CASE WHEN o.status IN ('shipped', 'delivered') THEN o.id END) AS done, " +
      'COUNT(*) AS n FROM orders o LEFT JOIN customers c ON c.id = o.customer_id ' +
      'GROUP BY o.customer_id ORDER BY o.customer_id LIMIT 40',
    tables: ['orders', 'customers'],
  },
  {
    // The primary key fixes every other column of its own row.
    name: 'bi looker: the grouped primary key determines the row',
    sql:
      'SELECT o.id, o.status, o.total, COUNT(*) AS n FROM orders o ' +
      'GROUP BY o.id ORDER BY o.id LIMIT 40',
    tables: ['orders'],
  },
  {
    // Same rule across a self-join, where the determination has to be kept
    // per ALIAS: both sides are the same table, and grouping by the
    // manager's id says nothing about the employee's own columns.
    name: 'bi looker: a grouped self-join key reads the managers row',
    sql:
      'SELECT m.name AS manager, m.active AS manager_active, COUNT(*) AS reports ' +
      'FROM staff s LEFT JOIN staff m ON m.id = s.manager_id ' +
      'GROUP BY s.manager_id ORDER BY s.manager_id',
    tables: ['staff'],
  },
  {
    name: 'bi tableau: explicit cast ladder',
    sql:
      'SELECT id, CAST(total AS DECIMAL(18,4)) AS amt, CAST(updated_at AS DATE) AS d, ' +
      'CAST(customer_id AS CHAR(32)) AS t, CONVERT(status, CHAR) AS s ' +
      'FROM orders ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'bi tableau: the stddev and variance family',
    sql:
      'SELECT ROUND(STDDEV(total), 2) AS sd, ROUND(STDDEV_POP(total), 2) AS sdp, ' +
      'ROUND(STDDEV_SAMP(total), 2) AS sds, ROUND(VARIANCE(total) * 1E-12, 6) AS v, ' +
      'ROUND(VAR_POP(total) * 1E-12, 6) AS vp, ROUND(VAR_SAMP(total) * 1E-12, 6) AS vs FROM orders',
    tables: ['orders'],
  },
  {
    name: 'bi tableau: bit aggregates over an unsigned flag column',
    sql: 'SELECT BIT_OR(u8) AS any_flag, BIT_AND(u8) AS all_flags, BIT_XOR(u8) AS parity FROM counters',
    tables: ['counters'],
  },
  {
    name: 'bi shared: substring_index dimension cleanup',
    sql:
      "SELECT id, SUBSTRING_INDEX(email, '@', -1) AS domain, " +
      "SUBSTRING_INDEX(SUBSTRING_INDEX(email, '@', 1), '.', 1) AS localpart " +
      'FROM customers ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'bi shared: json validity and typed path filter',
    sql:
      'SELECT id FROM customers WHERE JSON_VALID(meta) ' +
      "AND JSON_CONTAINS(meta, '\"en\"', '$.lang') " +
      "AND JSON_TYPE(JSON_EXTRACT(meta, '$.score')) = 'INTEGER' ORDER BY id",
    tables: ['customers'],
  },
  {
    name: 'bi shared: contains_path over several paths at once',
    sql:
      "SELECT id, JSON_CONTAINS_PATH(meta, 'all', '$.lang', '$.score') AS has_both " +
      'FROM customers ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'bi shared: maketime from extracted parts',
    sql:
      'SELECT id, MAKETIME(HOUR(updated_at), MINUTE(updated_at), 0) AS t FROM orders ' +
      'WHERE updated_at IS NOT NULL ORDER BY id LIMIT 30',
    tables: ['orders'],
  },
  {
    name: 'bi shared: extract year_month grouping',
    sql:
      'SELECT EXTRACT(YEAR_MONTH FROM placed_on) AS ym, COUNT(*) AS n FROM orders ' +
      'GROUP BY ym ORDER BY ym',
    tables: ['orders'],
  },
  {
    name: 'bi shared: keyset-free pagination with limit offset',
    sql: 'SELECT id, total FROM orders ORDER BY total DESC, id LIMIT 10 OFFSET 10',
    tables: ['orders'],
  },

  // -------------------------------------------------------------------------
  // Concentration rebalancing (review 2026-08-21): 112 of 147 queries were
  // single-table and orders/customers carried most of the load. These
  // twelve spread reads across staff, counters, audit_log, Person, Event,
  // Dim, order_items and shipments, seven of them through joins.

  {
    name: 'staff: three-level management chain with an inactive tail',
    sql:
      'SELECT s.id, s.name, s.active, m.name AS manager, gm.name AS grand_manager ' +
      'FROM staff s LEFT JOIN staff m ON m.id = s.manager_id ' +
      'LEFT JOIN staff gm ON gm.id = m.manager_id ORDER BY s.id',
    tables: ['staff'],
  },
  {
    name: 'staff: active split with id extremes',
    sql:
      'SELECT active, COUNT(*) AS n, MIN(id) AS lo, MAX(id) AS hi FROM staff ' +
      'GROUP BY active ORDER BY active',
    tables: ['staff'],
  },
  {
    name: 'counters: full unsigned ladder readback',
    sql: 'SELECT id, u8, u16, u32, u64, s64 FROM counters ORDER BY id',
    tables: ['counters'],
  },
  {
    name: 'counters: greatest and least across widths',
    sql: 'SELECT id, GREATEST(u8, u16) AS g, LEAST(u32, u64) AS l FROM counters ORDER BY id',
    tables: ['counters'],
  },
  {
    name: 'dim: enum status split',
    sql: 'SELECT status, COUNT(*) AS n FROM Dim GROUP BY status ORDER BY status',
    tables: ['Dim'],
  },
  {
    name: 'dim: pattern filter across collated columns',
    sql: "SELECT dimId, code, label FROM Dim WHERE code LIKE '%a%' ORDER BY dimId",
    tables: ['Dim'],
  },
  {
    name: 'person: anti-join finds owners without facts',
    sql:
      'SELECT p.personId, p.name FROM Person p ' +
      'LEFT JOIN Fact f ON f.ownedBy = p.personId ' +
      'WHERE f.factId IS NULL ORDER BY p.personId',
    tables: ['Person', 'Fact'],
  },
  {
    name: 'person: created-fact counts through a scalar subquery',
    sql:
      'SELECT p.personId, p.name, ' +
      '(SELECT COUNT(*) FROM Fact f WHERE f.createdBy = p.personId) AS created ' +
      'FROM Person p ORDER BY p.personId',
    tables: ['Person', 'Fact'],
  },
  {
    name: 'event: lag over per-dimension timelines',
    sql:
      'SELECT eventId, dimId, LAG(at) OVER (PARTITION BY dimId ORDER BY at, eventId) AS prev_at ' +
      'FROM Event ORDER BY eventId',
    tables: ['Event'],
  },
  {
    name: 'event: daily grain per dimension code',
    sql:
      'SELECT d.code, DATE(e.at) AS day, COUNT(*) AS n FROM Event e ' +
      'JOIN Dim d ON d.dimId = e.dimId GROUP BY d.code, day ORDER BY d.code, day',
    tables: ['Event', 'Dim'],
  },
  {
    name: 'order_items: product rollup without the orders table',
    sql:
      'SELECT product, SUM(qty) AS units, ROUND(SUM(qty * price), 2) AS revenue ' +
      'FROM order_items GROUP BY product ORDER BY product',
    tables: ['order_items'],
  },
  {
    name: 'shipments: carrier value through the items bridge',
    sql:
      'SELECT s.carrier, COUNT(DISTINCT s.order_id) AS shipped_orders, ' +
      'ROUND(SUM(i.qty * i.price), 2) AS shipped_value ' +
      'FROM shipments s JOIN order_items i ON i.order_id = s.order_id ' +
      'GROUP BY s.carrier ORDER BY s.carrier',
    tables: ['shipments', 'order_items'],
  },
  {
    // A reported collation case: JSON-extracted strings compare utf8mb4_bin, and
    // that collation must survive a derived-table boundary - DISTINCT
    // above it keeps "Google" and "google" apart exactly as MySQL does.
    name: 'json: distinct case variants survive a derived table',
    sql:
      "SELECT COUNT(DISTINCT s) AS variants FROM " +
      "(SELECT meta->>'$.lang' AS s FROM customers WHERE meta IS NOT NULL) d",
    tables: ['customers'],
  },
  // Outer-join ON membership: a correlated IN or EXISTS in a LEFT or RIGHT
  // join's ON that reaches the join's preserved side. The first is the
  // whole report; the rest take it apart so a divergence names its cause.
  {
    name: 'storefront: monthly reviewed and expected per seller',
    sql:
      'SELECT t.seller_id AS sellerId, t.year, t.month, ' +
      'SUM(t.reviewed_count) AS reviewed, SUM(t.product_count * fol.cnt) AS expected ' +
      `FROM (${storefrontPerSale}) t ` +
      'JOIN (SELECT storefront_id, COUNT(*) AS cnt FROM storefront_followers ' +
      "WHERE role = 'shopper' AND status = 'active' GROUP BY storefront_id) fol " +
      'ON fol.storefront_id = t.storefront_id ' +
      'GROUP BY t.seller_id, t.year, t.month ORDER BY t.seller_id, t.year, t.month',
    tables: storefrontTables,
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    name: 'storefront: the per-sale rows under the report',
    sql: `SELECT * FROM (${storefrontPerSale}) t ORDER BY t.sale_id`,
    tables: storefrontTables,
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // Null-extended rows against matched ones, and a SUM beside them:
    // COUNT(DISTINCT) hides a duplicated match, the SUM does not.
    name: 'storefront: rows, matches and rating sum per sale',
    sql:
      'SELECT fs.sale_id, COUNT(*) AS row_count, COUNT(pr.review_id) AS matched, ' +
      'SUM(pr.rating) AS rating_sum FROM flash_sales fs ' +
      'JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND pr.shopper_id IN (SELECT sfo.shopper_id FROM storefront_followers sfo ' +
      "WHERE sfo.storefront_id = fs.storefront_id AND sfo.status = 'active') " +
      'WHERE fs.sale_id <= 60 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    name: 'storefront: the same membership written as EXISTS',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched, SUM(pr.rating) AS rating_sum ' +
      'FROM flash_sales fs JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND EXISTS (SELECT 1 FROM storefront_followers sfo ' +
      'WHERE sfo.shopper_id = pr.shopper_id AND sfo.storefront_id = fs.storefront_id ' +
      "AND sfo.role = 'shopper' AND sfo.status = 'active') " +
      'WHERE fs.sale_id <= 60 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // RIGHT JOIN is the LEFT JOIN with its inputs swapped; the preserved
    // side is now the one written second.
    name: 'storefront: membership under a RIGHT JOIN',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched, SUM(pr.rating) AS rating_sum ' +
      'FROM product_reviews pr RIGHT JOIN flash_sales fs ' +
      'ON pr.product_id = fs.bundle_id ' +
      'AND pr.shopper_id IN (SELECT sfo.shopper_id FROM storefront_followers sfo ' +
      "WHERE sfo.storefront_id = fs.storefront_id AND sfo.status = 'active') " +
      'GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // Two equalities anchor the membership to the reviews: the shopper,
    // and the locale under the source's case-insensitive, no-pad collation
    // ('EN' matches 'en'; 'de ' does not match 'de').
    name: 'storefront: membership keyed on shopper and locale',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched, SUM(pr.rating) AS rating_sum ' +
      'FROM flash_sales fs JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND pr.shopper_id IN (SELECT sfo.shopper_id FROM storefront_followers sfo ' +
      'WHERE sfo.storefront_id = fs.storefront_id AND sfo.locale = pr.locale) ' +
      'WHERE fs.sale_id <= 60 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // A text membership: the DISTINCT that widens the join must keep what
    // the collation calls one value as one, or 'en' and 'EN' both match.
    name: 'storefront: locale membership across case variants',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched, SUM(pr.rating) AS rating_sum ' +
      'FROM flash_sales fs JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND pr.locale IN (SELECT sfo.locale FROM storefront_followers sfo ' +
      "WHERE sfo.storefront_id = fs.storefront_id AND sfo.status = 'active') " +
      'WHERE fs.sale_id <= 60 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // Two outer joins, each scoped by its own membership list.
    name: 'storefront: shopper and staff reviews side by side',
    sql:
      'SELECT fs.sale_id, COUNT(DISTINCT pr.review_id) AS shopper_reviews, ' +
      'COUNT(DISTINCT st.review_id) AS staff_reviews FROM flash_sales fs ' +
      'JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND pr.shopper_id IN (SELECT sfo.shopper_id FROM storefront_followers sfo ' +
      "WHERE sfo.storefront_id = fs.storefront_id AND sfo.role = 'shopper') " +
      'LEFT JOIN product_reviews st ON st.product_id = bp.product_id ' +
      'AND st.shopper_id IN (SELECT sfs.shopper_id FROM storefront_followers sfs ' +
      "WHERE sfs.storefront_id = fs.storefront_id AND sfs.role = 'staff') " +
      'WHERE fs.sale_id <= 40 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // Correlated to a different table of the preserved side: the
    // storefront reached through the join chain, not the sale itself.
    name: 'storefront: membership correlated through the storefront alias',
    sql:
      'SELECT sf.marketplace_id, COUNT(DISTINCT pr.review_id) AS reviewed, ' +
      'COUNT(DISTINCT fs.sale_id) AS sales FROM flash_sales fs ' +
      'JOIN storefronts sf ON sf.storefront_id = fs.storefront_id ' +
      'JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      "AND pr.status = 'published' " +
      'AND pr.shopper_id IN (SELECT sfo.shopper_id FROM storefront_followers sfo ' +
      "WHERE sfo.storefront_id = sf.storefront_id AND sfo.status = 'active') " +
      'GROUP BY sf.marketplace_id ORDER BY sf.marketplace_id',
    tables: ['flash_sales', 'storefronts', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  // Shapes the widening does not take: they run on the dependent join path.
  {
    // Reviews from anyone NOT following the storefront. A review with no
    // shopper makes NOT IN unknown, which the ON reads as no match.
    name: 'storefront: reviews from outside the storefront (NOT IN)',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched, SUM(pr.rating) AS rating_sum ' +
      'FROM flash_sales fs JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND pr.shopper_id NOT IN (SELECT sfo.shopper_id FROM storefront_followers sfo ' +
      "WHERE sfo.storefront_id = fs.storefront_id AND sfo.status = 'active') " +
      'WHERE fs.sale_id <= 40 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    name: 'storefront: reviews from outside the storefront (NOT EXISTS)',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched, SUM(pr.rating) AS rating_sum ' +
      'FROM flash_sales fs JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND NOT EXISTS (SELECT 1 FROM storefront_followers sfo ' +
      'WHERE sfo.shopper_id = pr.shopper_id AND sfo.storefront_id = fs.storefront_id ' +
      "AND sfo.status = 'active') " +
      'WHERE fs.sale_id <= 40 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // An inequality correlation: followers of any storefront numbered at
    // or below the sale's own.
    name: 'storefront: membership across a storefront range',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched FROM flash_sales fs ' +
      'JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND EXISTS (SELECT 1 FROM storefront_followers sfo ' +
      'WHERE sfo.shopper_id = pr.shopper_id AND sfo.storefront_id <= fs.storefront_id) ' +
      'WHERE fs.sale_id <= 40 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  {
    // A membership list with its own join and grouping.
    name: 'storefront: membership from a grouped, joined list',
    sql:
      'SELECT fs.sale_id, COUNT(pr.review_id) AS matched FROM flash_sales fs ' +
      'JOIN bundle_products bp ON bp.bundle_id = fs.bundle_id ' +
      'LEFT JOIN product_reviews pr ON pr.product_id = bp.product_id ' +
      'AND pr.shopper_id IN (SELECT sfo.shopper_id FROM storefront_followers sfo ' +
      'JOIN storefronts sf2 ON sf2.storefront_id = sfo.storefront_id ' +
      "WHERE sf2.storefront_id = fs.storefront_id AND sfo.status = 'active' " +
      'GROUP BY sfo.shopper_id HAVING COUNT(*) >= 1) ' +
      'WHERE fs.sale_id <= 40 GROUP BY fs.sale_id ORDER BY fs.sale_id',
    tables: ['flash_sales', 'bundle_products', 'product_reviews', 'storefront_followers', 'storefronts'],
    mysqlOptimizerSwitch: storefrontSwitch,
  },
  // WHERE clauses at their edges, over replicated rows that CRUD has
  // updated and deleted: temporal literals against DATE, DATETIME(6) and
  // TIMESTAMP(6) columns, implicit casts, NULL in IN lists, SET, binary,
  // latin1, generated and JSON columns, and PAD SPACE.
  {
    name: 'where: a DATE column against a datetime literal at midnight',
    sql: 'SELECT id FROM orders WHERE placed_on = \'2024-03-05 00:00:00\' ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: a DATE column against a datetime literal with a time',
    sql: 'SELECT id FROM orders WHERE placed_on > \'2024-06-15 12:00:00\' ORDER BY id LIMIT 40',
    tables: ['orders'],
  },
  {
    name: 'where: a DATE range ending on a leap day',
    sql: 'SELECT id FROM orders WHERE placed_on BETWEEN \'2024-02-01\' AND \'2024-02-29\' ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: TIMESTAMP(6) at a microsecond boundary',
    sql: 'SELECT id, updated_at FROM orders WHERE updated_at >= \'2025-03-15 08:05:00.000001\' ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: TIMESTAMP BETWEEN a date and a datetime',
    sql: 'SELECT id FROM orders WHERE updated_at BETWEEN \'2025-02-01\' AND \'2025-06-01 12:00:00\' ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: DATE() of a TIMESTAMP',
    sql: 'SELECT id FROM orders WHERE DATE(updated_at) = \'2025-06-01\' ORDER BY id',
    tables: ['orders'],
  },
  // The same comparisons with the constant computed rather than written,
  // as a report assembles its day or month: the text is read as a DATETIME
  // whatever spells it, and a DATE meets it at its own midnight.
  {
    name: 'where: a DATE column against computed text at midnight',
    sql: "SELECT id FROM orders WHERE placed_on = CONCAT('2024-03-05', ' 00:00:00') ORDER BY id",
    tables: ['orders'],
  },
  {
    name: 'where: a DATE column against computed text with a time',
    sql: "SELECT id FROM orders WHERE placed_on >= CONCAT('2024-06-15', ' 00:00:01') ORDER BY id LIMIT 40",
    tables: ['orders'],
  },
  {
    name: 'where: a DATE column equal to computed text with a time',
    sql: "SELECT COUNT(*) AS n FROM orders WHERE placed_on = CONCAT('2024-03-05', ' 12:00:00')",
    tables: ['orders'],
  },
  {
    name: 'where: a DATE column in a computed list',
    sql:
      "SELECT id FROM orders WHERE placed_on IN (CONCAT('2024-03-05', ''), CONCAT('2024-02-29', ' 00:00:00'), 'no date') " +
      'ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: DATE() of a TIMESTAMP against a formatted day',
    sql:
      "SELECT id FROM orders WHERE DATE(updated_at) = DATE_FORMAT('2025-06-01 09:30:00', '%Y-%m-%d') ORDER BY id",
    tables: ['orders'],
  },
  {
    name: 'where: DATE() of a TIMESTAMP against today, formatted',
    sql:
      "SELECT COUNT(*) AS n FROM orders WHERE DATE(updated_at) = DATE_FORMAT(NOW(), '%Y-%m-%d') " +
      'OR DATE(updated_at) = CURDATE()',
    tables: ['orders'],
  },
  {
    name: 'where: a TIMESTAMP within a computed month',
    sql:
      "SELECT id FROM orders WHERE updated_at >= CONCAT(DATE_FORMAT('2025-06-15', '%Y-%m'), '-01') " +
      "AND updated_at < CONCAT('2025-07-01', ' 00:00:00') ORDER BY id",
    tables: ['orders'],
  },
  {
    name: 'where: DATETIME(6) between computed bounds',
    sql:
      "SELECT COUNT(*) AS n FROM customers WHERE created_at BETWEEN CONCAT('2020-01-01', '') " +
      "AND CONCAT('2030-01-01', ' 00:00:00.000001')",
    tables: ['customers'],
  },
  {
    name: 'where: DATETIME(6) against a fractional literal',
    sql: 'SELECT COUNT(*) AS n FROM customers WHERE created_at > \'2020-01-01 00:00:00.000001\'',
    tables: ['customers'],
  },
  {
    name: 'where: DECIMAL against a string literal',
    sql: 'SELECT id FROM customers WHERE balance > \'100.5\' ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'where: DECIMAL BETWEEN two negatives',
    sql: 'SELECT id FROM customers WHERE balance BETWEEN -500 AND -0.01 ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'where: NOT IN with a NULL in the list',
    sql: 'SELECT COUNT(*) AS n FROM customers WHERE tier NOT IN (\'free\', NULL)',
    tables: ['customers'],
  },
  {
    name: 'where: null-safe equality on a nullable column',
    sql: 'SELECT id FROM customers WHERE email <=> NULL ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'where: a filter on a virtual generated column',
    sql: 'SELECT COUNT(*) AS n FROM customers WHERE email_domain = \'example.com\'',
    tables: ['customers'],
  },
  {
    name: 'where: SET membership by FIND_IN_SET',
    sql: 'SELECT id FROM customers WHERE FIND_IN_SET(\'vip\', tags) > 0 ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'where: SET equality to a member list',
    sql: 'SELECT id FROM customers WHERE tags = \'alpha,vip\' ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'where: VARBINARY equality to a hex literal',
    sql: 'SELECT id FROM customers WHERE avatar = X\'0001beef\' ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'where: JSON path comparisons',
    sql: 'SELECT id FROM customers WHERE meta->>\'$.lang\' = \'en\' AND JSON_EXTRACT(meta, \'$.score\') >= 50 ORDER BY id',
    tables: ['customers'],
  },
  {
    name: 'where: ENUM IN beside an ENUM LIKE',
    sql: 'SELECT id FROM orders WHERE status IN (\'shipped\', \'delivered\') AND status LIKE \'%ed\' ORDER BY id LIMIT 50',
    tables: ['orders'],
  },
  {
    name: 'where: OR with a NULL-testing branch',
    sql: 'SELECT id FROM orders WHERE updated_at IS NULL OR total > 900 ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: row constructor IN',
    sql: 'SELECT id FROM orders WHERE (customer_id, status) IN ((2, \'pending\'), (3, \'shipped\')) ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: ALL over a subquery',
    sql: 'SELECT id FROM orders WHERE total > ALL (SELECT total FROM orders WHERE customer_id = 2) ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: an unsigned column against a negative literal',
    sql: 'SELECT COUNT(*) AS n FROM counters WHERE u8 > -1',
    tables: ['counters'],
  },
  {
    name: 'where: a string number against an integer column',
    sql: 'SELECT id FROM orders WHERE customer_id = \'7\' ORDER BY id',
    tables: ['orders'],
  },
  {
    name: 'where: a general_ci column under PAD SPACE',
    sql: 'SELECT id FROM customers WHERE legacy_label = \'pending \' ORDER BY id',
    tables: ['customers'],
  },
  {
    // A left join counted rather than run: a left row with no pair is one
    // row whose right side is NULL, so it counts for an expression that is
    // not NULL there and not for the column itself.
    name: 'left join counts over the unpaired row',
    sql:
      'SELECT COUNT(*), COUNT(b.id), COUNT(COALESCE(b.id, 0)), COUNT(b.id IS NULL) ' +
      'FROM customers a LEFT JOIN customers b ON b.id < a.id',
    tables: ['customers'],
  },
  {
    name: 'grouped left join counts over the unpaired row',
    sql:
      'SELECT c.id, COUNT(*), COUNT(o.id), COUNT(COALESCE(o.id, 0)), COUNT(o.id IS NULL) ' +
      'FROM customers c LEFT JOIN orders o ON o.customer_id = c.id AND o.total > 400 ' +
      'GROUP BY c.id ORDER BY c.id',
    tables: ['customers', 'orders'],
  },
  {
    // A row compared with a subquery that aggregates beside a plain value:
    // the subquery is one row whatever it reads.
    name: 'row compared with an aggregating subquery',
    sql:
      'SELECT COUNT(*) FROM customers c ' +
      'WHERE ((SELECT COUNT(*) FROM orders), 7) = (SELECT COUNT(*), 7 FROM orders)',
    tables: ['customers', 'orders'],
  },
  {
    name: 'row compared with an aggregating subquery over no rows',
    sql: 'SELECT COUNT(*) FROM customers c WHERE (0, 7) = (SELECT COUNT(*), 7 FROM orders WHERE id < 0)',
    tables: ['customers', 'orders'],
  },
  {
    name: 'row compared with a correlated aggregating subquery',
    sql:
      'SELECT c.id FROM customers c ' +
      'WHERE (0, 7) = (SELECT COUNT(*), 7 FROM orders o WHERE o.customer_id = c.id) ORDER BY c.id',
    tables: ['customers', 'orders'],
  },
  {
    name: 'the session database beside a table',
    // Compared rather than selected: the mirror reports the name as a
    // string of its own length where the source reports a nullable
    // VARCHAR of the longest name it allows (docs/limitations.md).
    sql:
      "SELECT COUNT(*) AS n, SUM(DATABASE() = 'e2e_db') AS here, SUM(SCHEMA() = DATABASE()) AS same " +
      'FROM orders WHERE DATABASE() IS NOT NULL',
    tables: ['orders'],
  },
  ...callsByEitherSide,
  {
    name: 'calls by either side: as plain text',
    sql:
      'SELECT id, from_no, to_no FROM phone_calls ' +
      'WHERE from_no = (SELECT CONCAT(prefix, local_no) FROM phone_contacts WHERE id = 1) ' +
      'OR to_no = (SELECT CONCAT(prefix, local_no) FROM phone_contacts WHERE id = 5) ORDER BY id',
    tables: callTables,
  },
]
