# Pintail end-to-end differential gate

Measured 2026-12-29T04:07:27.677Z.

Source: `mysql:8.0` (server 8.0.46), `binlog_row_metadata=MINIMAL`, fresh container.

**8480 passed, 0 failed, 3 documented-gap warnings, 49 skipped.**

259 unique corpus queries produced 7511 corpus checks across phases; the remaining checks are convergence, battery, and control-plane assertions.

| Phase | Check | Status | Detail |
|---|---|---|---|
| snapshot | converge:Dim | PASS |  |
| snapshot | converge:Event | PASS |  |
| snapshot | converge:Fact | PASS |  |
| snapshot | converge:Person | PASS |  |
| snapshot | converge:audit_log | PASS |  |
| snapshot | converge:badges | PASS |  |
| snapshot | converge:bookings | PASS |  |
| snapshot | converge:bundle_products | PASS |  |
| snapshot | converge:checkins | PASS |  |
| snapshot | converge:counters | PASS |  |
| snapshot | converge:customers | PASS |  |
| snapshot | converge:documents | PASS |  |
| snapshot | converge:flash_sales | PASS |  |
| snapshot | converge:listing_entries | PASS |  |
| snapshot | converge:listing_groups | PASS |  |
| snapshot | converge:marketplaces | PASS |  |
| snapshot | converge:order_items | PASS |  |
| snapshot | converge:orders | PASS |  |
| snapshot | converge:phone_calls | PASS |  |
| snapshot | converge:phone_contacts | PASS |  |
| snapshot | converge:product_reviews | PASS |  |
| snapshot | converge:sellers | PASS |  |
| snapshot | converge:staff | PASS |  |
| snapshot | converge:storefront_followers | PASS |  |
| snapshot | converge:storefronts | PASS |  |
| snapshot | converge:information_schema.columns | PASS |  |
| snapshot | query:composite: one first part, ordered by the second | PASS |  |
| snapshot | query:composite: grouped by the first part | PASS |  |
| snapshot | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| snapshot | query:composite: a range on the first part with a filter on the second | PASS |  |
| snapshot | query:composite: descending key order with a limit | PASS |  |
| snapshot | query:composite: nulls in a non-key column under the key order | PASS |  |
| snapshot | query:composite: text-led key, one tenant and a user range | PASS |  |
| snapshot | query:composite: text-led key grouped by its first part | PASS |  |
| snapshot | query:composite: join on two columns across both composite tables | PASS |  |
| snapshot | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| snapshot | query:conformance: mixed-collation double grouping | PASS |  |
| snapshot | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| snapshot | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| snapshot | query:conformance: case-variant code grouping | PASS |  |
| snapshot | query:conformance: anti-join finds the event-less dimension | PASS |  |
| snapshot | query:conformance: nullable join key NULL-extends | PASS |  |
| snapshot | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| snapshot | query:conformance: date bucketing over the fact table | PASS |  |
| snapshot | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| snapshot | query:point lookup by key | PASS |  |
| snapshot | query:range scan with compound predicate | PASS |  |
| snapshot | query:inner join with aggregation | PASS |  |
| snapshot | query:join with a residual comparison between both inputs | PASS |  |
| snapshot | query:left join keeps rows whose only matches fail the residual | PASS |  |
| snapshot | query:residual comparison through coalesce on a nullable column | PASS |  |
| snapshot | query:created-by and updated-by resolve through separate aliases | PASS |  |
| snapshot | query:alias pair with the join order reversed | PASS |  |
| snapshot | query:four aliases of one table joined in a chain | PASS |  |
| snapshot | query:self-join with a single-side predicate in the ON clause | PASS |  |
| snapshot | query:self-join manager chain preserves the roots | PASS |  |
| snapshot | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| snapshot | query:aliases stay distinct when the empty side joins first | PASS |  |
| snapshot | query:left join preserves unmatched rows | PASS |  |
| snapshot | query:right join preserves unmatched rows | PASS |  |
| snapshot | query:three-way join through items | PASS |  |
| snapshot | query:union all across sources | PASS |  |
| snapshot | query:intersect customer identifiers | PASS |  |
| snapshot | query:except customer identifiers | PASS |  |
| snapshot | query:order by an expression over an aggregate | PASS |  |
| snapshot | query:order by a tree over several aggregates | PASS |  |
| snapshot | query:order by an aggregate absent from the select list | PASS |  |
| snapshot | query:group by with having | PASS |  |
| snapshot | query:conditional decimal sum keeps the fraction | PASS |  |
| snapshot | query:distinct count and min max | PASS |  |
| snapshot | query:uncorrelated in-subquery | PASS |  |
| snapshot | query:correlated exists with inner predicate | PASS |  |
| snapshot | query:correlated scalar aggregate | PASS |  |
| snapshot | query:correlated scalar unique lookup | PASS |  |
| snapshot | query:scalar subquery threshold | PASS |  |
| snapshot | query:non-recursive cte | PASS |  |
| snapshot | query:bounded recursive cte | PASS |  |
| snapshot | query:date bucketing | PASS |  |
| snapshot | query:string functions and like | PASS |  |
| snapshot | query:looker symmetric key helpers | PASS |  |
| snapshot | query:json constructor preserves json versus text | PASS |  |
| snapshot | query:json aggregate embeds documents | PASS |  |
| snapshot | query:regular expression read transforms | PASS |  |
| snapshot | query:case expression buckets | PASS |  |
| snapshot | query:null handling | PASS |  |
| snapshot | query:coalesce and ifnull | PASS |  |
| snapshot | query:enum and set filters | PASS |  |
| snapshot | query:unsigned boundary readback | PASS |  |
| snapshot | query:json: a stored document reads back as the text the source stores | PASS |  |
| snapshot | query:derived table | PASS |  |
| snapshot | query:group_concat single expression | PASS |  |
| snapshot | query:window ranking per group | PASS |  |
| snapshot | query:window share of total over grouped output | PASS |  |
| snapshot | query:window running total | PASS |  |
| snapshot | query:decimal column average beyond simple sum | PASS |  |
| snapshot | query:computed decimal rounds negative digits half away from zero | PASS |  |
| snapshot | query:json extract filter on customer meta | PASS |  |
| snapshot | query:fan-out join group concat line products | PASS |  |
| snapshot | query:outer join customers without recent orders | PASS |  |
| snapshot | query:set op union distinct tiers and statuses | PASS |  |
| snapshot | query:temporal convert and date_format grain | PASS |  |
| snapshot | query:correlated not exists open orders | PASS |  |
| snapshot | query:window lag payment-shaped totals | PASS |  |
| snapshot | query:multi-key join items to orders | PASS |  |
| snapshot | query:between and null-safe coalesce on balance | PASS |  |
| snapshot | query:intersect all-style customer buyers | PASS |  |
| snapshot | query:derived table status revenue share | PASS |  |
| snapshot | query:general_ci: equality folds ASCII case | PASS |  |
| snapshot | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| snapshot | query:unicode_ci: equality folds case and accents | PASS |  |
| snapshot | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| snapshot | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| snapshot | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| snapshot | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| snapshot | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| snapshot | query:unicode_ci: joining on a collated column | PASS |  |
| snapshot | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| snapshot | query:unicode_ci: extremes follow the collation | PASS |  |
| snapshot | query:unicode_ci: IN membership uses the collation | PASS |  |
| snapshot | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| snapshot | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| snapshot | query:general_ci: every supplementary character compares equal | PASS |  |
| snapshot | query:general_ci: grouping partitions by collated equality | PASS |  |
| snapshot | query:general_ci: ordering follows the collation, not code points | PASS |  |
| snapshot | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| snapshot | query:general_ci: joining on a collated column | PASS |  |
| snapshot | query:general_ci: representative spelling of a collated group | PASS |  |
| snapshot | query:general_ci: mixing collations across separate comparisons | PASS |  |
| snapshot | query:enum: order by ascends by declared ordinal | PASS |  |
| snapshot | query:enum: order by descends by declared ordinal | PASS |  |
| snapshot | query:enum: min and max compare as strings | PASS |  |
| snapshot | query:enum: a greater-than range compares as strings | PASS |  |
| snapshot | query:enum: a less-than range compares as strings | PASS |  |
| snapshot | query:enum: between compares as strings | PASS |  |
| snapshot | query:enum: distinct orders by ordinal | PASS |  |
| snapshot | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| snapshot | query:enum: a window order walks the ordinal | PASS |  |
| snapshot | query:collation: mixed grouping answers with per-key folds | PASS |  |
| snapshot | query:collation: distinct counts fold per column collation | PASS |  |
| snapshot | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| snapshot | query:set: order by walks the member bitmask | SKIP |  |
| snapshot | query:set: grouping orders groups by bitmask | SKIP |  |
| snapshot | query:enum: the empty member groups by its ordinal | PASS |  |
| snapshot | query:enum: the empty member sorts by its ordinal | PASS |  |
| snapshot | query:enum: the empty member is selectable by text | PASS |  |
| snapshot | query:geometry: hex round-trips the internal format | SKIP |  |
| snapshot | query:geometry: byte length includes the srid prefix | SKIP |  |
| snapshot | query:geometry: null routes filter and count | SKIP |  |
| snapshot | query:geometry: spatial functions read replicated geometry | SKIP |  |
| snapshot | query:geometry: spatial predicates filter replicated rows | SKIP |  |
| snapshot | query:set: find_in_set filters by membership | PASS |  |
| snapshot | query:set: equality is literal, not member-normalized | PASS |  |
| snapshot | query:set: distinct values walk the bitmask including empty | PASS |  |
| snapshot | query:set: grouped counts order by bitmask not text | PASS |  |
| snapshot | query:set: a range predicate compares the bitmask | PASS |  |
| snapshot | query:star: fact with dimension and two audit persons | PASS |  |
| snapshot | query:star: five-alias chain fans out through events | PASS |  |
| snapshot | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| snapshot | query:star: five tables bridge the shop and the star | PASS |  |
| snapshot | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| snapshot | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| snapshot | query:json: length and keys survive null documents | PASS |  |
| snapshot | query:json: contains_path filters the documented rows | PASS |  |
| snapshot | query:json: json_value reads a scalar with sql semantics | PASS |  |
| snapshot | query:json: object construction embeds an extracted scalar | PASS |  |
| snapshot | query:json: search locates a literal value | PASS |  |
| snapshot | query:json: grouping by an extracted scalar | PASS |  |
| snapshot | query:json: merge_patch overlays and reads back | PASS |  |
| snapshot | query:temporal: quarter, weekday and name grains agree | PASS |  |
| snapshot | query:temporal: month-end bucketing via last_day | PASS |  |
| snapshot | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| snapshot | query:temporal: datetime range keeps the year window | PASS |  |
| snapshot | query:temporal: date_sub bound in the predicate | PASS |  |
| snapshot | query:temporal: year-month split grouping | PASS |  |
| snapshot | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| snapshot | query:regex: substr extracts the mail domain | PASS |  |
| snapshot | query:regex: the REGEXP operator anchors a class | PASS |  |
| snapshot | query:regex: replace folds suffix classes before grouping | PASS |  |
| snapshot | query:bi metabase: month grain through convert_tz | PASS |  |
| snapshot | query:bi metabase: iso week bucketing | PASS |  |
| snapshot | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| snapshot | query:bi metabase: previous-period revenue window | PASS |  |
| snapshot | query:bi superset: week-start grain with a rolling average | PASS |  |
| snapshot | query:bi superset: running total over grouped revenue | PASS |  |
| snapshot | query:bi superset: lag and lead against a named window | PASS |  |
| snapshot | query:bi superset: quartile counts from ntile | PASS |  |
| snapshot | query:bi superset: first and last value over an unbounded frame | PASS |  |
| snapshot | query:bi superset: compound interval grains | PASS |  |
| snapshot | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| snapshot | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| snapshot | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| snapshot | query:bi looker: the grouped primary key determines the row | PASS |  |
| snapshot | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| snapshot | query:bi tableau: explicit cast ladder | PASS |  |
| snapshot | query:bi tableau: the stddev and variance family | PASS |  |
| snapshot | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| snapshot | query:bi shared: substring_index dimension cleanup | PASS |  |
| snapshot | query:bi shared: json validity and typed path filter | PASS |  |
| snapshot | query:bi shared: contains_path over several paths at once | PASS |  |
| snapshot | query:bi shared: maketime from extracted parts | PASS |  |
| snapshot | query:bi shared: extract year_month grouping | PASS |  |
| snapshot | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| snapshot | query:staff: three-level management chain with an inactive tail | PASS |  |
| snapshot | query:staff: active split with id extremes | PASS |  |
| snapshot | query:counters: full unsigned ladder readback | PASS |  |
| snapshot | query:counters: greatest and least across widths | PASS |  |
| snapshot | query:dim: enum status split | PASS |  |
| snapshot | query:dim: pattern filter across collated columns | PASS |  |
| snapshot | query:person: anti-join finds owners without facts | PASS |  |
| snapshot | query:person: created-fact counts through a scalar subquery | PASS |  |
| snapshot | query:event: lag over per-dimension timelines | PASS |  |
| snapshot | query:event: daily grain per dimension code | PASS |  |
| snapshot | query:order_items: product rollup without the orders table | PASS |  |
| snapshot | query:shipments: carrier value through the items bridge | SKIP |  |
| snapshot | query:json: distinct case variants survive a derived table | PASS |  |
| snapshot | query:storefront: monthly reviewed and expected per seller | PASS |  |
| snapshot | query:storefront: the per-sale rows under the report | PASS |  |
| snapshot | query:storefront: rows, matches and rating sum per sale | PASS |  |
| snapshot | query:storefront: the same membership written as EXISTS | PASS |  |
| snapshot | query:storefront: membership under a RIGHT JOIN | PASS |  |
| snapshot | query:storefront: membership keyed on shopper and locale | PASS |  |
| snapshot | query:storefront: locale membership across case variants | PASS |  |
| snapshot | query:storefront: shopper and staff reviews side by side | PASS |  |
| snapshot | query:storefront: membership correlated through the storefront alias | PASS |  |
| snapshot | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| snapshot | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| snapshot | query:storefront: membership across a storefront range | PASS |  |
| snapshot | query:storefront: membership from a grouped, joined list | PASS |  |
| snapshot | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| snapshot | query:where: a DATE column against a datetime literal with a time | PASS |  |
| snapshot | query:where: a DATE range ending on a leap day | PASS |  |
| snapshot | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| snapshot | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| snapshot | query:where: DATE() of a TIMESTAMP | PASS |  |
| snapshot | query:where: a DATE column against computed text at midnight | PASS |  |
| snapshot | query:where: a DATE column against computed text with a time | PASS |  |
| snapshot | query:where: a DATE column equal to computed text with a time | PASS |  |
| snapshot | query:where: a DATE column in a computed list | PASS |  |
| snapshot | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| snapshot | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| snapshot | query:where: a TIMESTAMP within a computed month | PASS |  |
| snapshot | query:where: DATETIME(6) between computed bounds | PASS |  |
| snapshot | query:where: DATETIME(6) against a fractional literal | PASS |  |
| snapshot | query:where: DECIMAL against a string literal | PASS |  |
| snapshot | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| snapshot | query:where: NOT IN with a NULL in the list | PASS |  |
| snapshot | query:where: null-safe equality on a nullable column | PASS |  |
| snapshot | query:where: a filter on a virtual generated column | PASS |  |
| snapshot | query:where: SET membership by FIND_IN_SET | PASS |  |
| snapshot | query:where: SET equality to a member list | PASS |  |
| snapshot | query:where: VARBINARY equality to a hex literal | PASS |  |
| snapshot | query:where: JSON path comparisons | PASS |  |
| snapshot | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| snapshot | query:where: OR with a NULL-testing branch | PASS |  |
| snapshot | query:where: row constructor IN | PASS |  |
| snapshot | query:where: ALL over a subquery | PASS |  |
| snapshot | query:where: an unsigned column against a negative literal | PASS |  |
| snapshot | query:where: a string number against an integer column | PASS |  |
| snapshot | query:where: a general_ci column under PAD SPACE | PASS |  |
| snapshot | query:left join counts over the unpaired row | PASS |  |
| snapshot | query:grouped left join counts over the unpaired row | PASS |  |
| snapshot | query:row compared with an aggregating subquery | PASS |  |
| snapshot | query:row compared with an aggregating subquery over no rows | PASS |  |
| snapshot | query:row compared with a correlated aggregating subquery | PASS |  |
| snapshot | query:the session database beside a table | PASS |  |
| snapshot | query:calls by either side: one contact | PASS |  |
| snapshot | query:calls by either side: two contacts | PASS |  |
| snapshot | query:calls by either side: a name in every spelling | PASS |  |
| snapshot | query:calls by either side: a name with trailing spaces | PASS |  |
| snapshot | query:calls by either side: a contact without a number | PASS |  |
| snapshot | query:calls by either side: no such contact | PASS |  |
| snapshot | query:calls by either side: neither contact | PASS |  |
| snapshot | query:calls by either side: a number nobody called | PASS |  |
| snapshot | query:calls by either side: text parameters | PASS |  |
| snapshot | query:calls by either side: a NULL parameter | PASS |  |
| snapshot | query:calls by either side: a number against text | PASS |  |
| snapshot | query:calls by either side: lists on both sides | PASS |  |
| snapshot | query:calls by either side: a third column of another collation | PASS |  |
| snapshot | query:calls by either side: a third column of integers | PASS |  |
| snapshot | query:calls by either side: or neither side known | PASS |  |
| snapshot | query:calls by either side: a filter beside | PASS |  |
| snapshot | query:calls by either side: the last few | PASS |  |
| snapshot | query:calls by either side: the last by key | PASS |  |
| snapshot | query:calls by either side: everyone else | PASS |  |
| snapshot | query:calls by either side: as plain text | PASS |  |
| snapshot | index:calls by either side: two contacts is read by both columns' indexes | PASS |  |
| snapshot | index:calls by either side: lists on both sides is read by both columns' indexes | PASS |  |
| snapshot | service:snapshot:no table left service unexpectedly | PASS |  |
| orm-compat | sequelize:metadata:result | PASS |  |
| orm-compat | sequelize:metadata:generated-sql | PASS |  |
| orm-compat | sequelize:point-and-filtered-reads:result | PASS |  |
| orm-compat | sequelize:point-and-filtered-reads:generated-sql | PASS |  |
| orm-compat | sequelize:relation-read:result | PASS |  |
| orm-compat | sequelize:relation-read:generated-sql | PASS |  |
| orm-compat | sequelize:grouped-aggregate:result | PASS |  |
| orm-compat | sequelize:grouped-aggregate:generated-sql | PASS |  |
| orm-compat | drizzle:introspection:result | PASS |  |
| orm-compat | drizzle:introspection:generated-sql | PASS |  |
| orm-compat | drizzle:point-and-filtered-reads:result | PASS |  |
| orm-compat | drizzle:point-and-filtered-reads:generated-sql | PASS |  |
| orm-compat | drizzle:relation-read:result | PASS |  |
| orm-compat | drizzle:relation-read:generated-sql | PASS |  |
| orm-compat | drizzle:grouped-aggregate:result | PASS |  |
| orm-compat | drizzle:grouped-aggregate:generated-sql | PASS |  |
| orm-compat | prisma:introspection:result | PASS |  |
| orm-compat | prisma:introspection:generated-sql | PASS |  |
| orm-compat | prisma:point-and-filtered-reads:result | PASS |  |
| orm-compat | prisma:point-and-filtered-reads:generated-sql | PASS |  |
| orm-compat | prisma:relation-read:result | PASS |  |
| orm-compat | prisma:relation-read:generated-sql | PASS |  |
| orm-compat | prisma:grouped-aggregate:result | PASS |  |
| orm-compat | prisma:grouped-aggregate:generated-sql | PASS |  |
| orm-compat | converge:Dim | PASS |  |
| orm-compat | converge:Event | PASS |  |
| orm-compat | converge:Fact | PASS |  |
| orm-compat | converge:Person | PASS |  |
| orm-compat | converge:audit_log | PASS |  |
| orm-compat | converge:badges | PASS |  |
| orm-compat | converge:bookings | PASS |  |
| orm-compat | converge:bundle_products | PASS |  |
| orm-compat | converge:checkins | PASS |  |
| orm-compat | converge:counters | PASS |  |
| orm-compat | converge:customers | PASS |  |
| orm-compat | converge:documents | PASS |  |
| orm-compat | converge:flash_sales | PASS |  |
| orm-compat | converge:listing_entries | PASS |  |
| orm-compat | converge:listing_groups | PASS |  |
| orm-compat | converge:marketplaces | PASS |  |
| orm-compat | converge:order_items | PASS |  |
| orm-compat | converge:orders | PASS |  |
| orm-compat | converge:phone_calls | PASS |  |
| orm-compat | converge:phone_contacts | PASS |  |
| orm-compat | converge:product_reviews | PASS |  |
| orm-compat | converge:sellers | PASS |  |
| orm-compat | converge:staff | PASS |  |
| orm-compat | converge:storefront_followers | PASS |  |
| orm-compat | converge:storefronts | PASS |  |
| orm-compat | converge:information_schema.columns | PASS |  |
| orm-compat | query:composite: one first part, ordered by the second | PASS |  |
| orm-compat | query:composite: grouped by the first part | PASS |  |
| orm-compat | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| orm-compat | query:composite: a range on the first part with a filter on the second | PASS |  |
| orm-compat | query:composite: descending key order with a limit | PASS |  |
| orm-compat | query:composite: nulls in a non-key column under the key order | PASS |  |
| orm-compat | query:composite: text-led key, one tenant and a user range | PASS |  |
| orm-compat | query:composite: text-led key grouped by its first part | PASS |  |
| orm-compat | query:composite: join on two columns across both composite tables | PASS |  |
| orm-compat | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| orm-compat | query:conformance: mixed-collation double grouping | PASS |  |
| orm-compat | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| orm-compat | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| orm-compat | query:conformance: case-variant code grouping | PASS |  |
| orm-compat | query:conformance: anti-join finds the event-less dimension | PASS |  |
| orm-compat | query:conformance: nullable join key NULL-extends | PASS |  |
| orm-compat | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| orm-compat | query:conformance: date bucketing over the fact table | PASS |  |
| orm-compat | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| orm-compat | query:point lookup by key | PASS |  |
| orm-compat | query:range scan with compound predicate | PASS |  |
| orm-compat | query:inner join with aggregation | PASS |  |
| orm-compat | query:join with a residual comparison between both inputs | PASS |  |
| orm-compat | query:left join keeps rows whose only matches fail the residual | PASS |  |
| orm-compat | query:residual comparison through coalesce on a nullable column | PASS |  |
| orm-compat | query:created-by and updated-by resolve through separate aliases | PASS |  |
| orm-compat | query:alias pair with the join order reversed | PASS |  |
| orm-compat | query:four aliases of one table joined in a chain | PASS |  |
| orm-compat | query:self-join with a single-side predicate in the ON clause | PASS |  |
| orm-compat | query:self-join manager chain preserves the roots | PASS |  |
| orm-compat | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| orm-compat | query:aliases stay distinct when the empty side joins first | PASS |  |
| orm-compat | query:left join preserves unmatched rows | PASS |  |
| orm-compat | query:right join preserves unmatched rows | PASS |  |
| orm-compat | query:three-way join through items | PASS |  |
| orm-compat | query:union all across sources | PASS |  |
| orm-compat | query:intersect customer identifiers | PASS |  |
| orm-compat | query:except customer identifiers | PASS |  |
| orm-compat | query:order by an expression over an aggregate | PASS |  |
| orm-compat | query:order by a tree over several aggregates | PASS |  |
| orm-compat | query:order by an aggregate absent from the select list | PASS |  |
| orm-compat | query:group by with having | PASS |  |
| orm-compat | query:conditional decimal sum keeps the fraction | PASS |  |
| orm-compat | query:distinct count and min max | PASS |  |
| orm-compat | query:uncorrelated in-subquery | PASS |  |
| orm-compat | query:correlated exists with inner predicate | PASS |  |
| orm-compat | query:correlated scalar aggregate | PASS |  |
| orm-compat | query:correlated scalar unique lookup | PASS |  |
| orm-compat | query:scalar subquery threshold | PASS |  |
| orm-compat | query:non-recursive cte | PASS |  |
| orm-compat | query:bounded recursive cte | PASS |  |
| orm-compat | query:date bucketing | PASS |  |
| orm-compat | query:string functions and like | PASS |  |
| orm-compat | query:looker symmetric key helpers | PASS |  |
| orm-compat | query:json constructor preserves json versus text | PASS |  |
| orm-compat | query:json aggregate embeds documents | PASS |  |
| orm-compat | query:regular expression read transforms | PASS |  |
| orm-compat | query:case expression buckets | PASS |  |
| orm-compat | query:null handling | PASS |  |
| orm-compat | query:coalesce and ifnull | PASS |  |
| orm-compat | query:enum and set filters | PASS |  |
| orm-compat | query:unsigned boundary readback | PASS |  |
| orm-compat | query:json: a stored document reads back as the text the source stores | PASS |  |
| orm-compat | query:derived table | PASS |  |
| orm-compat | query:group_concat single expression | PASS |  |
| orm-compat | query:window ranking per group | PASS |  |
| orm-compat | query:window share of total over grouped output | PASS |  |
| orm-compat | query:window running total | PASS |  |
| orm-compat | query:decimal column average beyond simple sum | PASS |  |
| orm-compat | query:computed decimal rounds negative digits half away from zero | PASS |  |
| orm-compat | query:json extract filter on customer meta | PASS |  |
| orm-compat | query:fan-out join group concat line products | PASS |  |
| orm-compat | query:outer join customers without recent orders | PASS |  |
| orm-compat | query:set op union distinct tiers and statuses | PASS |  |
| orm-compat | query:temporal convert and date_format grain | PASS |  |
| orm-compat | query:correlated not exists open orders | PASS |  |
| orm-compat | query:window lag payment-shaped totals | PASS |  |
| orm-compat | query:multi-key join items to orders | PASS |  |
| orm-compat | query:between and null-safe coalesce on balance | PASS |  |
| orm-compat | query:intersect all-style customer buyers | PASS |  |
| orm-compat | query:derived table status revenue share | PASS |  |
| orm-compat | query:general_ci: equality folds ASCII case | PASS |  |
| orm-compat | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| orm-compat | query:unicode_ci: equality folds case and accents | PASS |  |
| orm-compat | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| orm-compat | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| orm-compat | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| orm-compat | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| orm-compat | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| orm-compat | query:unicode_ci: joining on a collated column | PASS |  |
| orm-compat | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| orm-compat | query:unicode_ci: extremes follow the collation | PASS |  |
| orm-compat | query:unicode_ci: IN membership uses the collation | PASS |  |
| orm-compat | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| orm-compat | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| orm-compat | query:general_ci: every supplementary character compares equal | PASS |  |
| orm-compat | query:general_ci: grouping partitions by collated equality | PASS |  |
| orm-compat | query:general_ci: ordering follows the collation, not code points | PASS |  |
| orm-compat | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| orm-compat | query:general_ci: joining on a collated column | PASS |  |
| orm-compat | query:general_ci: representative spelling of a collated group | PASS |  |
| orm-compat | query:general_ci: mixing collations across separate comparisons | PASS |  |
| orm-compat | query:enum: order by ascends by declared ordinal | PASS |  |
| orm-compat | query:enum: order by descends by declared ordinal | PASS |  |
| orm-compat | query:enum: min and max compare as strings | PASS |  |
| orm-compat | query:enum: a greater-than range compares as strings | PASS |  |
| orm-compat | query:enum: a less-than range compares as strings | PASS |  |
| orm-compat | query:enum: between compares as strings | PASS |  |
| orm-compat | query:enum: distinct orders by ordinal | PASS |  |
| orm-compat | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| orm-compat | query:enum: a window order walks the ordinal | PASS |  |
| orm-compat | query:collation: mixed grouping answers with per-key folds | PASS |  |
| orm-compat | query:collation: distinct counts fold per column collation | PASS |  |
| orm-compat | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| orm-compat | query:set: order by walks the member bitmask | SKIP |  |
| orm-compat | query:set: grouping orders groups by bitmask | SKIP |  |
| orm-compat | query:enum: the empty member groups by its ordinal | PASS |  |
| orm-compat | query:enum: the empty member sorts by its ordinal | PASS |  |
| orm-compat | query:enum: the empty member is selectable by text | PASS |  |
| orm-compat | query:geometry: hex round-trips the internal format | SKIP |  |
| orm-compat | query:geometry: byte length includes the srid prefix | SKIP |  |
| orm-compat | query:geometry: null routes filter and count | SKIP |  |
| orm-compat | query:geometry: spatial functions read replicated geometry | SKIP |  |
| orm-compat | query:geometry: spatial predicates filter replicated rows | SKIP |  |
| orm-compat | query:set: find_in_set filters by membership | PASS |  |
| orm-compat | query:set: equality is literal, not member-normalized | PASS |  |
| orm-compat | query:set: distinct values walk the bitmask including empty | PASS |  |
| orm-compat | query:set: grouped counts order by bitmask not text | PASS |  |
| orm-compat | query:set: a range predicate compares the bitmask | PASS |  |
| orm-compat | query:star: fact with dimension and two audit persons | PASS |  |
| orm-compat | query:star: five-alias chain fans out through events | PASS |  |
| orm-compat | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| orm-compat | query:star: five tables bridge the shop and the star | PASS |  |
| orm-compat | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| orm-compat | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| orm-compat | query:json: length and keys survive null documents | PASS |  |
| orm-compat | query:json: contains_path filters the documented rows | PASS |  |
| orm-compat | query:json: json_value reads a scalar with sql semantics | PASS |  |
| orm-compat | query:json: object construction embeds an extracted scalar | PASS |  |
| orm-compat | query:json: search locates a literal value | PASS |  |
| orm-compat | query:json: grouping by an extracted scalar | PASS |  |
| orm-compat | query:json: merge_patch overlays and reads back | PASS |  |
| orm-compat | query:temporal: quarter, weekday and name grains agree | PASS |  |
| orm-compat | query:temporal: month-end bucketing via last_day | PASS |  |
| orm-compat | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| orm-compat | query:temporal: datetime range keeps the year window | PASS |  |
| orm-compat | query:temporal: date_sub bound in the predicate | PASS |  |
| orm-compat | query:temporal: year-month split grouping | PASS |  |
| orm-compat | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| orm-compat | query:regex: substr extracts the mail domain | PASS |  |
| orm-compat | query:regex: the REGEXP operator anchors a class | PASS |  |
| orm-compat | query:regex: replace folds suffix classes before grouping | PASS |  |
| orm-compat | query:bi metabase: month grain through convert_tz | PASS |  |
| orm-compat | query:bi metabase: iso week bucketing | PASS |  |
| orm-compat | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| orm-compat | query:bi metabase: previous-period revenue window | PASS |  |
| orm-compat | query:bi superset: week-start grain with a rolling average | PASS |  |
| orm-compat | query:bi superset: running total over grouped revenue | PASS |  |
| orm-compat | query:bi superset: lag and lead against a named window | PASS |  |
| orm-compat | query:bi superset: quartile counts from ntile | PASS |  |
| orm-compat | query:bi superset: first and last value over an unbounded frame | PASS |  |
| orm-compat | query:bi superset: compound interval grains | PASS |  |
| orm-compat | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| orm-compat | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| orm-compat | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| orm-compat | query:bi looker: the grouped primary key determines the row | PASS |  |
| orm-compat | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| orm-compat | query:bi tableau: explicit cast ladder | PASS |  |
| orm-compat | query:bi tableau: the stddev and variance family | PASS |  |
| orm-compat | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| orm-compat | query:bi shared: substring_index dimension cleanup | PASS |  |
| orm-compat | query:bi shared: json validity and typed path filter | PASS |  |
| orm-compat | query:bi shared: contains_path over several paths at once | PASS |  |
| orm-compat | query:bi shared: maketime from extracted parts | PASS |  |
| orm-compat | query:bi shared: extract year_month grouping | PASS |  |
| orm-compat | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| orm-compat | query:staff: three-level management chain with an inactive tail | PASS |  |
| orm-compat | query:staff: active split with id extremes | PASS |  |
| orm-compat | query:counters: full unsigned ladder readback | PASS |  |
| orm-compat | query:counters: greatest and least across widths | PASS |  |
| orm-compat | query:dim: enum status split | PASS |  |
| orm-compat | query:dim: pattern filter across collated columns | PASS |  |
| orm-compat | query:person: anti-join finds owners without facts | PASS |  |
| orm-compat | query:person: created-fact counts through a scalar subquery | PASS |  |
| orm-compat | query:event: lag over per-dimension timelines | PASS |  |
| orm-compat | query:event: daily grain per dimension code | PASS |  |
| orm-compat | query:order_items: product rollup without the orders table | PASS |  |
| orm-compat | query:shipments: carrier value through the items bridge | SKIP |  |
| orm-compat | query:json: distinct case variants survive a derived table | PASS |  |
| orm-compat | query:storefront: monthly reviewed and expected per seller | PASS |  |
| orm-compat | query:storefront: the per-sale rows under the report | PASS |  |
| orm-compat | query:storefront: rows, matches and rating sum per sale | PASS |  |
| orm-compat | query:storefront: the same membership written as EXISTS | PASS |  |
| orm-compat | query:storefront: membership under a RIGHT JOIN | PASS |  |
| orm-compat | query:storefront: membership keyed on shopper and locale | PASS |  |
| orm-compat | query:storefront: locale membership across case variants | PASS |  |
| orm-compat | query:storefront: shopper and staff reviews side by side | PASS |  |
| orm-compat | query:storefront: membership correlated through the storefront alias | PASS |  |
| orm-compat | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| orm-compat | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| orm-compat | query:storefront: membership across a storefront range | PASS |  |
| orm-compat | query:storefront: membership from a grouped, joined list | PASS |  |
| orm-compat | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| orm-compat | query:where: a DATE column against a datetime literal with a time | PASS |  |
| orm-compat | query:where: a DATE range ending on a leap day | PASS |  |
| orm-compat | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| orm-compat | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| orm-compat | query:where: DATE() of a TIMESTAMP | PASS |  |
| orm-compat | query:where: a DATE column against computed text at midnight | PASS |  |
| orm-compat | query:where: a DATE column against computed text with a time | PASS |  |
| orm-compat | query:where: a DATE column equal to computed text with a time | PASS |  |
| orm-compat | query:where: a DATE column in a computed list | PASS |  |
| orm-compat | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| orm-compat | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| orm-compat | query:where: a TIMESTAMP within a computed month | PASS |  |
| orm-compat | query:where: DATETIME(6) between computed bounds | PASS |  |
| orm-compat | query:where: DATETIME(6) against a fractional literal | PASS |  |
| orm-compat | query:where: DECIMAL against a string literal | PASS |  |
| orm-compat | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| orm-compat | query:where: NOT IN with a NULL in the list | PASS |  |
| orm-compat | query:where: null-safe equality on a nullable column | PASS |  |
| orm-compat | query:where: a filter on a virtual generated column | PASS |  |
| orm-compat | query:where: SET membership by FIND_IN_SET | PASS |  |
| orm-compat | query:where: SET equality to a member list | PASS |  |
| orm-compat | query:where: VARBINARY equality to a hex literal | PASS |  |
| orm-compat | query:where: JSON path comparisons | PASS |  |
| orm-compat | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| orm-compat | query:where: OR with a NULL-testing branch | PASS |  |
| orm-compat | query:where: row constructor IN | PASS |  |
| orm-compat | query:where: ALL over a subquery | PASS |  |
| orm-compat | query:where: an unsigned column against a negative literal | PASS |  |
| orm-compat | query:where: a string number against an integer column | PASS |  |
| orm-compat | query:where: a general_ci column under PAD SPACE | PASS |  |
| orm-compat | query:left join counts over the unpaired row | PASS |  |
| orm-compat | query:grouped left join counts over the unpaired row | PASS |  |
| orm-compat | query:row compared with an aggregating subquery | PASS |  |
| orm-compat | query:row compared with an aggregating subquery over no rows | PASS |  |
| orm-compat | query:row compared with a correlated aggregating subquery | PASS |  |
| orm-compat | query:the session database beside a table | PASS |  |
| orm-compat | query:calls by either side: one contact | PASS |  |
| orm-compat | query:calls by either side: two contacts | PASS |  |
| orm-compat | query:calls by either side: a name in every spelling | PASS |  |
| orm-compat | query:calls by either side: a name with trailing spaces | PASS |  |
| orm-compat | query:calls by either side: a contact without a number | PASS |  |
| orm-compat | query:calls by either side: no such contact | PASS |  |
| orm-compat | query:calls by either side: neither contact | PASS |  |
| orm-compat | query:calls by either side: a number nobody called | PASS |  |
| orm-compat | query:calls by either side: text parameters | PASS |  |
| orm-compat | query:calls by either side: a NULL parameter | PASS |  |
| orm-compat | query:calls by either side: a number against text | PASS |  |
| orm-compat | query:calls by either side: lists on both sides | PASS |  |
| orm-compat | query:calls by either side: a third column of another collation | PASS |  |
| orm-compat | query:calls by either side: a third column of integers | PASS |  |
| orm-compat | query:calls by either side: or neither side known | PASS |  |
| orm-compat | query:calls by either side: a filter beside | PASS |  |
| orm-compat | query:calls by either side: the last few | PASS |  |
| orm-compat | query:calls by either side: the last by key | PASS |  |
| orm-compat | query:calls by either side: everyone else | PASS |  |
| orm-compat | query:calls by either side: as plain text | PASS |  |
| orm-compat | service:orm-compat:no table left service unexpectedly | PASS |  |
| crud | converge:Dim | PASS |  |
| crud | converge:Event | PASS |  |
| crud | converge:Fact | PASS |  |
| crud | converge:Person | PASS |  |
| crud | converge:audit_log | PASS |  |
| crud | converge:badges | PASS |  |
| crud | converge:bookings | PASS |  |
| crud | converge:bundle_products | PASS |  |
| crud | converge:checkins | PASS |  |
| crud | converge:counters | PASS |  |
| crud | converge:customers | PASS |  |
| crud | converge:documents | PASS |  |
| crud | converge:flash_sales | PASS |  |
| crud | converge:listing_entries | PASS |  |
| crud | converge:listing_groups | PASS |  |
| crud | converge:marketplaces | PASS |  |
| crud | converge:order_items | PASS |  |
| crud | converge:orders | PASS |  |
| crud | converge:phone_calls | PASS |  |
| crud | converge:phone_contacts | PASS |  |
| crud | converge:product_reviews | PASS |  |
| crud | converge:sellers | PASS |  |
| crud | converge:staff | PASS |  |
| crud | converge:storefront_followers | PASS |  |
| crud | converge:storefronts | PASS |  |
| crud | converge:information_schema.columns | PASS |  |
| crud | query:composite: one first part, ordered by the second | PASS |  |
| crud | query:composite: grouped by the first part | PASS |  |
| crud | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| crud | query:composite: a range on the first part with a filter on the second | PASS |  |
| crud | query:composite: descending key order with a limit | PASS |  |
| crud | query:composite: nulls in a non-key column under the key order | PASS |  |
| crud | query:composite: text-led key, one tenant and a user range | PASS |  |
| crud | query:composite: text-led key grouped by its first part | PASS |  |
| crud | query:composite: join on two columns across both composite tables | PASS |  |
| crud | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| crud | query:conformance: mixed-collation double grouping | PASS |  |
| crud | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| crud | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| crud | query:conformance: case-variant code grouping | PASS |  |
| crud | query:conformance: anti-join finds the event-less dimension | PASS |  |
| crud | query:conformance: nullable join key NULL-extends | PASS |  |
| crud | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| crud | query:conformance: date bucketing over the fact table | PASS |  |
| crud | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| crud | query:point lookup by key | PASS |  |
| crud | query:range scan with compound predicate | PASS |  |
| crud | query:inner join with aggregation | PASS |  |
| crud | query:join with a residual comparison between both inputs | PASS |  |
| crud | query:left join keeps rows whose only matches fail the residual | PASS |  |
| crud | query:residual comparison through coalesce on a nullable column | PASS |  |
| crud | query:created-by and updated-by resolve through separate aliases | PASS |  |
| crud | query:alias pair with the join order reversed | PASS |  |
| crud | query:four aliases of one table joined in a chain | PASS |  |
| crud | query:self-join with a single-side predicate in the ON clause | PASS |  |
| crud | query:self-join manager chain preserves the roots | PASS |  |
| crud | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| crud | query:aliases stay distinct when the empty side joins first | PASS |  |
| crud | query:left join preserves unmatched rows | PASS |  |
| crud | query:right join preserves unmatched rows | PASS |  |
| crud | query:three-way join through items | PASS |  |
| crud | query:union all across sources | PASS |  |
| crud | query:intersect customer identifiers | PASS |  |
| crud | query:except customer identifiers | PASS |  |
| crud | query:order by an expression over an aggregate | PASS |  |
| crud | query:order by a tree over several aggregates | PASS |  |
| crud | query:order by an aggregate absent from the select list | PASS |  |
| crud | query:group by with having | PASS |  |
| crud | query:conditional decimal sum keeps the fraction | PASS |  |
| crud | query:distinct count and min max | PASS |  |
| crud | query:uncorrelated in-subquery | PASS |  |
| crud | query:correlated exists with inner predicate | PASS |  |
| crud | query:correlated scalar aggregate | PASS |  |
| crud | query:correlated scalar unique lookup | PASS |  |
| crud | query:scalar subquery threshold | PASS |  |
| crud | query:non-recursive cte | PASS |  |
| crud | query:bounded recursive cte | PASS |  |
| crud | query:date bucketing | PASS |  |
| crud | query:string functions and like | PASS |  |
| crud | query:looker symmetric key helpers | PASS |  |
| crud | query:json constructor preserves json versus text | PASS |  |
| crud | query:json aggregate embeds documents | PASS |  |
| crud | query:regular expression read transforms | PASS |  |
| crud | query:case expression buckets | PASS |  |
| crud | query:null handling | PASS |  |
| crud | query:coalesce and ifnull | PASS |  |
| crud | query:enum and set filters | PASS |  |
| crud | query:unsigned boundary readback | PASS |  |
| crud | query:json: a stored document reads back as the text the source stores | PASS |  |
| crud | query:derived table | PASS |  |
| crud | query:group_concat single expression | PASS |  |
| crud | query:window ranking per group | PASS |  |
| crud | query:window share of total over grouped output | PASS |  |
| crud | query:window running total | PASS |  |
| crud | query:decimal column average beyond simple sum | PASS |  |
| crud | query:computed decimal rounds negative digits half away from zero | PASS |  |
| crud | query:json extract filter on customer meta | PASS |  |
| crud | query:fan-out join group concat line products | PASS |  |
| crud | query:outer join customers without recent orders | PASS |  |
| crud | query:set op union distinct tiers and statuses | PASS |  |
| crud | query:temporal convert and date_format grain | PASS |  |
| crud | query:correlated not exists open orders | PASS |  |
| crud | query:window lag payment-shaped totals | PASS |  |
| crud | query:multi-key join items to orders | PASS |  |
| crud | query:between and null-safe coalesce on balance | PASS |  |
| crud | query:intersect all-style customer buyers | PASS |  |
| crud | query:derived table status revenue share | PASS |  |
| crud | query:general_ci: equality folds ASCII case | PASS |  |
| crud | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| crud | query:unicode_ci: equality folds case and accents | PASS |  |
| crud | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| crud | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| crud | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| crud | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| crud | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| crud | query:unicode_ci: joining on a collated column | PASS |  |
| crud | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| crud | query:unicode_ci: extremes follow the collation | PASS |  |
| crud | query:unicode_ci: IN membership uses the collation | PASS |  |
| crud | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| crud | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| crud | query:general_ci: every supplementary character compares equal | PASS |  |
| crud | query:general_ci: grouping partitions by collated equality | PASS |  |
| crud | query:general_ci: ordering follows the collation, not code points | PASS |  |
| crud | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| crud | query:general_ci: joining on a collated column | PASS |  |
| crud | query:general_ci: representative spelling of a collated group | PASS |  |
| crud | query:general_ci: mixing collations across separate comparisons | PASS |  |
| crud | query:enum: order by ascends by declared ordinal | PASS |  |
| crud | query:enum: order by descends by declared ordinal | PASS |  |
| crud | query:enum: min and max compare as strings | PASS |  |
| crud | query:enum: a greater-than range compares as strings | PASS |  |
| crud | query:enum: a less-than range compares as strings | PASS |  |
| crud | query:enum: between compares as strings | PASS |  |
| crud | query:enum: distinct orders by ordinal | PASS |  |
| crud | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| crud | query:enum: a window order walks the ordinal | PASS |  |
| crud | query:collation: mixed grouping answers with per-key folds | PASS |  |
| crud | query:collation: distinct counts fold per column collation | PASS |  |
| crud | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| crud | query:set: order by walks the member bitmask | SKIP |  |
| crud | query:set: grouping orders groups by bitmask | SKIP |  |
| crud | query:enum: the empty member groups by its ordinal | PASS |  |
| crud | query:enum: the empty member sorts by its ordinal | PASS |  |
| crud | query:enum: the empty member is selectable by text | PASS |  |
| crud | query:geometry: hex round-trips the internal format | SKIP |  |
| crud | query:geometry: byte length includes the srid prefix | SKIP |  |
| crud | query:geometry: null routes filter and count | SKIP |  |
| crud | query:geometry: spatial functions read replicated geometry | SKIP |  |
| crud | query:geometry: spatial predicates filter replicated rows | SKIP |  |
| crud | query:set: find_in_set filters by membership | PASS |  |
| crud | query:set: equality is literal, not member-normalized | PASS |  |
| crud | query:set: distinct values walk the bitmask including empty | PASS |  |
| crud | query:set: grouped counts order by bitmask not text | PASS |  |
| crud | query:set: a range predicate compares the bitmask | PASS |  |
| crud | query:star: fact with dimension and two audit persons | PASS |  |
| crud | query:star: five-alias chain fans out through events | PASS |  |
| crud | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| crud | query:star: five tables bridge the shop and the star | PASS |  |
| crud | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| crud | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| crud | query:json: length and keys survive null documents | PASS |  |
| crud | query:json: contains_path filters the documented rows | PASS |  |
| crud | query:json: json_value reads a scalar with sql semantics | PASS |  |
| crud | query:json: object construction embeds an extracted scalar | PASS |  |
| crud | query:json: search locates a literal value | PASS |  |
| crud | query:json: grouping by an extracted scalar | PASS |  |
| crud | query:json: merge_patch overlays and reads back | PASS |  |
| crud | query:temporal: quarter, weekday and name grains agree | PASS |  |
| crud | query:temporal: month-end bucketing via last_day | PASS |  |
| crud | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| crud | query:temporal: datetime range keeps the year window | PASS |  |
| crud | query:temporal: date_sub bound in the predicate | PASS |  |
| crud | query:temporal: year-month split grouping | PASS |  |
| crud | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| crud | query:regex: substr extracts the mail domain | PASS |  |
| crud | query:regex: the REGEXP operator anchors a class | PASS |  |
| crud | query:regex: replace folds suffix classes before grouping | PASS |  |
| crud | query:bi metabase: month grain through convert_tz | PASS |  |
| crud | query:bi metabase: iso week bucketing | PASS |  |
| crud | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| crud | query:bi metabase: previous-period revenue window | PASS |  |
| crud | query:bi superset: week-start grain with a rolling average | PASS |  |
| crud | query:bi superset: running total over grouped revenue | PASS |  |
| crud | query:bi superset: lag and lead against a named window | PASS |  |
| crud | query:bi superset: quartile counts from ntile | PASS |  |
| crud | query:bi superset: first and last value over an unbounded frame | PASS |  |
| crud | query:bi superset: compound interval grains | PASS |  |
| crud | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| crud | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| crud | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| crud | query:bi looker: the grouped primary key determines the row | PASS |  |
| crud | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| crud | query:bi tableau: explicit cast ladder | PASS |  |
| crud | query:bi tableau: the stddev and variance family | PASS |  |
| crud | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| crud | query:bi shared: substring_index dimension cleanup | PASS |  |
| crud | query:bi shared: json validity and typed path filter | PASS |  |
| crud | query:bi shared: contains_path over several paths at once | PASS |  |
| crud | query:bi shared: maketime from extracted parts | PASS |  |
| crud | query:bi shared: extract year_month grouping | PASS |  |
| crud | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| crud | query:staff: three-level management chain with an inactive tail | PASS |  |
| crud | query:staff: active split with id extremes | PASS |  |
| crud | query:counters: full unsigned ladder readback | PASS |  |
| crud | query:counters: greatest and least across widths | PASS |  |
| crud | query:dim: enum status split | PASS |  |
| crud | query:dim: pattern filter across collated columns | PASS |  |
| crud | query:person: anti-join finds owners without facts | PASS |  |
| crud | query:person: created-fact counts through a scalar subquery | PASS |  |
| crud | query:event: lag over per-dimension timelines | PASS |  |
| crud | query:event: daily grain per dimension code | PASS |  |
| crud | query:order_items: product rollup without the orders table | PASS |  |
| crud | query:shipments: carrier value through the items bridge | SKIP |  |
| crud | query:json: distinct case variants survive a derived table | PASS |  |
| crud | query:storefront: monthly reviewed and expected per seller | PASS |  |
| crud | query:storefront: the per-sale rows under the report | PASS |  |
| crud | query:storefront: rows, matches and rating sum per sale | PASS |  |
| crud | query:storefront: the same membership written as EXISTS | PASS |  |
| crud | query:storefront: membership under a RIGHT JOIN | PASS |  |
| crud | query:storefront: membership keyed on shopper and locale | PASS |  |
| crud | query:storefront: locale membership across case variants | PASS |  |
| crud | query:storefront: shopper and staff reviews side by side | PASS |  |
| crud | query:storefront: membership correlated through the storefront alias | PASS |  |
| crud | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| crud | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| crud | query:storefront: membership across a storefront range | PASS |  |
| crud | query:storefront: membership from a grouped, joined list | PASS |  |
| crud | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| crud | query:where: a DATE column against a datetime literal with a time | PASS |  |
| crud | query:where: a DATE range ending on a leap day | PASS |  |
| crud | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| crud | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| crud | query:where: DATE() of a TIMESTAMP | PASS |  |
| crud | query:where: a DATE column against computed text at midnight | PASS |  |
| crud | query:where: a DATE column against computed text with a time | PASS |  |
| crud | query:where: a DATE column equal to computed text with a time | PASS |  |
| crud | query:where: a DATE column in a computed list | PASS |  |
| crud | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| crud | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| crud | query:where: a TIMESTAMP within a computed month | PASS |  |
| crud | query:where: DATETIME(6) between computed bounds | PASS |  |
| crud | query:where: DATETIME(6) against a fractional literal | PASS |  |
| crud | query:where: DECIMAL against a string literal | PASS |  |
| crud | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| crud | query:where: NOT IN with a NULL in the list | PASS |  |
| crud | query:where: null-safe equality on a nullable column | PASS |  |
| crud | query:where: a filter on a virtual generated column | PASS |  |
| crud | query:where: SET membership by FIND_IN_SET | PASS |  |
| crud | query:where: SET equality to a member list | PASS |  |
| crud | query:where: VARBINARY equality to a hex literal | PASS |  |
| crud | query:where: JSON path comparisons | PASS |  |
| crud | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| crud | query:where: OR with a NULL-testing branch | PASS |  |
| crud | query:where: row constructor IN | PASS |  |
| crud | query:where: ALL over a subquery | PASS |  |
| crud | query:where: an unsigned column against a negative literal | PASS |  |
| crud | query:where: a string number against an integer column | PASS |  |
| crud | query:where: a general_ci column under PAD SPACE | PASS |  |
| crud | query:left join counts over the unpaired row | PASS |  |
| crud | query:grouped left join counts over the unpaired row | PASS |  |
| crud | query:row compared with an aggregating subquery | PASS |  |
| crud | query:row compared with an aggregating subquery over no rows | PASS |  |
| crud | query:row compared with a correlated aggregating subquery | PASS |  |
| crud | query:the session database beside a table | PASS |  |
| crud | query:calls by either side: one contact | PASS |  |
| crud | query:calls by either side: two contacts | PASS |  |
| crud | query:calls by either side: a name in every spelling | PASS |  |
| crud | query:calls by either side: a name with trailing spaces | PASS |  |
| crud | query:calls by either side: a contact without a number | PASS |  |
| crud | query:calls by either side: no such contact | PASS |  |
| crud | query:calls by either side: neither contact | PASS |  |
| crud | query:calls by either side: a number nobody called | PASS |  |
| crud | query:calls by either side: text parameters | PASS |  |
| crud | query:calls by either side: a NULL parameter | PASS |  |
| crud | query:calls by either side: a number against text | PASS |  |
| crud | query:calls by either side: lists on both sides | PASS |  |
| crud | query:calls by either side: a third column of another collation | PASS |  |
| crud | query:calls by either side: a third column of integers | PASS |  |
| crud | query:calls by either side: or neither side known | PASS |  |
| crud | query:calls by either side: a filter beside | PASS |  |
| crud | query:calls by either side: the last few | PASS |  |
| crud | query:calls by either side: the last by key | PASS |  |
| crud | query:calls by either side: everyone else | PASS |  |
| crud | query:calls by either side: as plain text | PASS |  |
| crud | index:calls by either side: two contacts is read by both columns' indexes | PASS |  |
| crud | index:calls by either side: lists on both sides is read by both columns' indexes | PASS |  |
| crud | service:crud:no table left service unexpectedly | PASS |  |
| composite-keys | converge:Dim | PASS |  |
| composite-keys | converge:Event | PASS |  |
| composite-keys | converge:Fact | PASS |  |
| composite-keys | converge:Person | PASS |  |
| composite-keys | converge:audit_log | PASS |  |
| composite-keys | converge:badges | PASS |  |
| composite-keys | converge:bookings | PASS |  |
| composite-keys | converge:bundle_products | PASS |  |
| composite-keys | converge:checkins | PASS |  |
| composite-keys | converge:counters | PASS |  |
| composite-keys | converge:customers | PASS |  |
| composite-keys | converge:documents | PASS |  |
| composite-keys | converge:flash_sales | PASS |  |
| composite-keys | converge:listing_entries | PASS |  |
| composite-keys | converge:listing_groups | PASS |  |
| composite-keys | converge:marketplaces | PASS |  |
| composite-keys | converge:order_items | PASS |  |
| composite-keys | converge:orders | PASS |  |
| composite-keys | converge:phone_calls | PASS |  |
| composite-keys | converge:phone_contacts | PASS |  |
| composite-keys | converge:product_reviews | PASS |  |
| composite-keys | converge:sellers | PASS |  |
| composite-keys | converge:staff | PASS |  |
| composite-keys | converge:storefront_followers | PASS |  |
| composite-keys | converge:storefronts | PASS |  |
| composite-keys | converge:information_schema.columns | PASS |  |
| composite-keys | query:composite: one first part, ordered by the second | PASS |  |
| composite-keys | query:composite: grouped by the first part | PASS |  |
| composite-keys | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| composite-keys | query:composite: a range on the first part with a filter on the second | PASS |  |
| composite-keys | query:composite: descending key order with a limit | PASS |  |
| composite-keys | query:composite: nulls in a non-key column under the key order | PASS |  |
| composite-keys | query:composite: text-led key, one tenant and a user range | PASS |  |
| composite-keys | query:composite: text-led key grouped by its first part | PASS |  |
| composite-keys | query:composite: join on two columns across both composite tables | PASS |  |
| composite-keys | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| composite-keys | query:conformance: mixed-collation double grouping | PASS |  |
| composite-keys | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| composite-keys | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| composite-keys | query:conformance: case-variant code grouping | PASS |  |
| composite-keys | query:conformance: anti-join finds the event-less dimension | PASS |  |
| composite-keys | query:conformance: nullable join key NULL-extends | PASS |  |
| composite-keys | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| composite-keys | query:conformance: date bucketing over the fact table | PASS |  |
| composite-keys | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| composite-keys | query:point lookup by key | PASS |  |
| composite-keys | query:range scan with compound predicate | PASS |  |
| composite-keys | query:inner join with aggregation | PASS |  |
| composite-keys | query:join with a residual comparison between both inputs | PASS |  |
| composite-keys | query:left join keeps rows whose only matches fail the residual | PASS |  |
| composite-keys | query:residual comparison through coalesce on a nullable column | PASS |  |
| composite-keys | query:created-by and updated-by resolve through separate aliases | PASS |  |
| composite-keys | query:alias pair with the join order reversed | PASS |  |
| composite-keys | query:four aliases of one table joined in a chain | PASS |  |
| composite-keys | query:self-join with a single-side predicate in the ON clause | PASS |  |
| composite-keys | query:self-join manager chain preserves the roots | PASS |  |
| composite-keys | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| composite-keys | query:aliases stay distinct when the empty side joins first | PASS |  |
| composite-keys | query:left join preserves unmatched rows | PASS |  |
| composite-keys | query:right join preserves unmatched rows | PASS |  |
| composite-keys | query:three-way join through items | PASS |  |
| composite-keys | query:union all across sources | PASS |  |
| composite-keys | query:intersect customer identifiers | PASS |  |
| composite-keys | query:except customer identifiers | PASS |  |
| composite-keys | query:order by an expression over an aggregate | PASS |  |
| composite-keys | query:order by a tree over several aggregates | PASS |  |
| composite-keys | query:order by an aggregate absent from the select list | PASS |  |
| composite-keys | query:group by with having | PASS |  |
| composite-keys | query:conditional decimal sum keeps the fraction | PASS |  |
| composite-keys | query:distinct count and min max | PASS |  |
| composite-keys | query:uncorrelated in-subquery | PASS |  |
| composite-keys | query:correlated exists with inner predicate | PASS |  |
| composite-keys | query:correlated scalar aggregate | PASS |  |
| composite-keys | query:correlated scalar unique lookup | PASS |  |
| composite-keys | query:scalar subquery threshold | PASS |  |
| composite-keys | query:non-recursive cte | PASS |  |
| composite-keys | query:bounded recursive cte | PASS |  |
| composite-keys | query:date bucketing | PASS |  |
| composite-keys | query:string functions and like | PASS |  |
| composite-keys | query:looker symmetric key helpers | PASS |  |
| composite-keys | query:json constructor preserves json versus text | PASS |  |
| composite-keys | query:json aggregate embeds documents | PASS |  |
| composite-keys | query:regular expression read transforms | PASS |  |
| composite-keys | query:case expression buckets | PASS |  |
| composite-keys | query:null handling | PASS |  |
| composite-keys | query:coalesce and ifnull | PASS |  |
| composite-keys | query:enum and set filters | PASS |  |
| composite-keys | query:unsigned boundary readback | PASS |  |
| composite-keys | query:json: a stored document reads back as the text the source stores | PASS |  |
| composite-keys | query:derived table | PASS |  |
| composite-keys | query:group_concat single expression | PASS |  |
| composite-keys | query:window ranking per group | PASS |  |
| composite-keys | query:window share of total over grouped output | PASS |  |
| composite-keys | query:window running total | PASS |  |
| composite-keys | query:decimal column average beyond simple sum | PASS |  |
| composite-keys | query:computed decimal rounds negative digits half away from zero | PASS |  |
| composite-keys | query:json extract filter on customer meta | PASS |  |
| composite-keys | query:fan-out join group concat line products | PASS |  |
| composite-keys | query:outer join customers without recent orders | PASS |  |
| composite-keys | query:set op union distinct tiers and statuses | PASS |  |
| composite-keys | query:temporal convert and date_format grain | PASS |  |
| composite-keys | query:correlated not exists open orders | PASS |  |
| composite-keys | query:window lag payment-shaped totals | PASS |  |
| composite-keys | query:multi-key join items to orders | PASS |  |
| composite-keys | query:between and null-safe coalesce on balance | PASS |  |
| composite-keys | query:intersect all-style customer buyers | PASS |  |
| composite-keys | query:derived table status revenue share | PASS |  |
| composite-keys | query:general_ci: equality folds ASCII case | PASS |  |
| composite-keys | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| composite-keys | query:unicode_ci: equality folds case and accents | PASS |  |
| composite-keys | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| composite-keys | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| composite-keys | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| composite-keys | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| composite-keys | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| composite-keys | query:unicode_ci: joining on a collated column | PASS |  |
| composite-keys | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| composite-keys | query:unicode_ci: extremes follow the collation | PASS |  |
| composite-keys | query:unicode_ci: IN membership uses the collation | PASS |  |
| composite-keys | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| composite-keys | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| composite-keys | query:general_ci: every supplementary character compares equal | PASS |  |
| composite-keys | query:general_ci: grouping partitions by collated equality | PASS |  |
| composite-keys | query:general_ci: ordering follows the collation, not code points | PASS |  |
| composite-keys | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| composite-keys | query:general_ci: joining on a collated column | PASS |  |
| composite-keys | query:general_ci: representative spelling of a collated group | PASS |  |
| composite-keys | query:general_ci: mixing collations across separate comparisons | PASS |  |
| composite-keys | query:enum: order by ascends by declared ordinal | PASS |  |
| composite-keys | query:enum: order by descends by declared ordinal | PASS |  |
| composite-keys | query:enum: min and max compare as strings | PASS |  |
| composite-keys | query:enum: a greater-than range compares as strings | PASS |  |
| composite-keys | query:enum: a less-than range compares as strings | PASS |  |
| composite-keys | query:enum: between compares as strings | PASS |  |
| composite-keys | query:enum: distinct orders by ordinal | PASS |  |
| composite-keys | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| composite-keys | query:enum: a window order walks the ordinal | PASS |  |
| composite-keys | query:collation: mixed grouping answers with per-key folds | PASS |  |
| composite-keys | query:collation: distinct counts fold per column collation | PASS |  |
| composite-keys | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| composite-keys | query:set: order by walks the member bitmask | SKIP |  |
| composite-keys | query:set: grouping orders groups by bitmask | SKIP |  |
| composite-keys | query:enum: the empty member groups by its ordinal | PASS |  |
| composite-keys | query:enum: the empty member sorts by its ordinal | PASS |  |
| composite-keys | query:enum: the empty member is selectable by text | PASS |  |
| composite-keys | query:geometry: hex round-trips the internal format | SKIP |  |
| composite-keys | query:geometry: byte length includes the srid prefix | SKIP |  |
| composite-keys | query:geometry: null routes filter and count | SKIP |  |
| composite-keys | query:geometry: spatial functions read replicated geometry | SKIP |  |
| composite-keys | query:geometry: spatial predicates filter replicated rows | SKIP |  |
| composite-keys | query:set: find_in_set filters by membership | PASS |  |
| composite-keys | query:set: equality is literal, not member-normalized | PASS |  |
| composite-keys | query:set: distinct values walk the bitmask including empty | PASS |  |
| composite-keys | query:set: grouped counts order by bitmask not text | PASS |  |
| composite-keys | query:set: a range predicate compares the bitmask | PASS |  |
| composite-keys | query:star: fact with dimension and two audit persons | PASS |  |
| composite-keys | query:star: five-alias chain fans out through events | PASS |  |
| composite-keys | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| composite-keys | query:star: five tables bridge the shop and the star | PASS |  |
| composite-keys | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| composite-keys | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| composite-keys | query:json: length and keys survive null documents | PASS |  |
| composite-keys | query:json: contains_path filters the documented rows | PASS |  |
| composite-keys | query:json: json_value reads a scalar with sql semantics | PASS |  |
| composite-keys | query:json: object construction embeds an extracted scalar | PASS |  |
| composite-keys | query:json: search locates a literal value | PASS |  |
| composite-keys | query:json: grouping by an extracted scalar | PASS |  |
| composite-keys | query:json: merge_patch overlays and reads back | PASS |  |
| composite-keys | query:temporal: quarter, weekday and name grains agree | PASS |  |
| composite-keys | query:temporal: month-end bucketing via last_day | PASS |  |
| composite-keys | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| composite-keys | query:temporal: datetime range keeps the year window | PASS |  |
| composite-keys | query:temporal: date_sub bound in the predicate | PASS |  |
| composite-keys | query:temporal: year-month split grouping | PASS |  |
| composite-keys | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| composite-keys | query:regex: substr extracts the mail domain | PASS |  |
| composite-keys | query:regex: the REGEXP operator anchors a class | PASS |  |
| composite-keys | query:regex: replace folds suffix classes before grouping | PASS |  |
| composite-keys | query:bi metabase: month grain through convert_tz | PASS |  |
| composite-keys | query:bi metabase: iso week bucketing | PASS |  |
| composite-keys | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| composite-keys | query:bi metabase: previous-period revenue window | PASS |  |
| composite-keys | query:bi superset: week-start grain with a rolling average | PASS |  |
| composite-keys | query:bi superset: running total over grouped revenue | PASS |  |
| composite-keys | query:bi superset: lag and lead against a named window | PASS |  |
| composite-keys | query:bi superset: quartile counts from ntile | PASS |  |
| composite-keys | query:bi superset: first and last value over an unbounded frame | PASS |  |
| composite-keys | query:bi superset: compound interval grains | PASS |  |
| composite-keys | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| composite-keys | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| composite-keys | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| composite-keys | query:bi looker: the grouped primary key determines the row | PASS |  |
| composite-keys | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| composite-keys | query:bi tableau: explicit cast ladder | PASS |  |
| composite-keys | query:bi tableau: the stddev and variance family | PASS |  |
| composite-keys | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| composite-keys | query:bi shared: substring_index dimension cleanup | PASS |  |
| composite-keys | query:bi shared: json validity and typed path filter | PASS |  |
| composite-keys | query:bi shared: contains_path over several paths at once | PASS |  |
| composite-keys | query:bi shared: maketime from extracted parts | PASS |  |
| composite-keys | query:bi shared: extract year_month grouping | PASS |  |
| composite-keys | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| composite-keys | query:staff: three-level management chain with an inactive tail | PASS |  |
| composite-keys | query:staff: active split with id extremes | PASS |  |
| composite-keys | query:counters: full unsigned ladder readback | PASS |  |
| composite-keys | query:counters: greatest and least across widths | PASS |  |
| composite-keys | query:dim: enum status split | PASS |  |
| composite-keys | query:dim: pattern filter across collated columns | PASS |  |
| composite-keys | query:person: anti-join finds owners without facts | PASS |  |
| composite-keys | query:person: created-fact counts through a scalar subquery | PASS |  |
| composite-keys | query:event: lag over per-dimension timelines | PASS |  |
| composite-keys | query:event: daily grain per dimension code | PASS |  |
| composite-keys | query:order_items: product rollup without the orders table | PASS |  |
| composite-keys | query:shipments: carrier value through the items bridge | SKIP |  |
| composite-keys | query:json: distinct case variants survive a derived table | PASS |  |
| composite-keys | query:storefront: monthly reviewed and expected per seller | PASS |  |
| composite-keys | query:storefront: the per-sale rows under the report | PASS |  |
| composite-keys | query:storefront: rows, matches and rating sum per sale | PASS |  |
| composite-keys | query:storefront: the same membership written as EXISTS | PASS |  |
| composite-keys | query:storefront: membership under a RIGHT JOIN | PASS |  |
| composite-keys | query:storefront: membership keyed on shopper and locale | PASS |  |
| composite-keys | query:storefront: locale membership across case variants | PASS |  |
| composite-keys | query:storefront: shopper and staff reviews side by side | PASS |  |
| composite-keys | query:storefront: membership correlated through the storefront alias | PASS |  |
| composite-keys | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| composite-keys | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| composite-keys | query:storefront: membership across a storefront range | PASS |  |
| composite-keys | query:storefront: membership from a grouped, joined list | PASS |  |
| composite-keys | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| composite-keys | query:where: a DATE column against a datetime literal with a time | PASS |  |
| composite-keys | query:where: a DATE range ending on a leap day | PASS |  |
| composite-keys | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| composite-keys | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| composite-keys | query:where: DATE() of a TIMESTAMP | PASS |  |
| composite-keys | query:where: a DATE column against computed text at midnight | PASS |  |
| composite-keys | query:where: a DATE column against computed text with a time | PASS |  |
| composite-keys | query:where: a DATE column equal to computed text with a time | PASS |  |
| composite-keys | query:where: a DATE column in a computed list | PASS |  |
| composite-keys | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| composite-keys | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| composite-keys | query:where: a TIMESTAMP within a computed month | PASS |  |
| composite-keys | query:where: DATETIME(6) between computed bounds | PASS |  |
| composite-keys | query:where: DATETIME(6) against a fractional literal | PASS |  |
| composite-keys | query:where: DECIMAL against a string literal | PASS |  |
| composite-keys | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| composite-keys | query:where: NOT IN with a NULL in the list | PASS |  |
| composite-keys | query:where: null-safe equality on a nullable column | PASS |  |
| composite-keys | query:where: a filter on a virtual generated column | PASS |  |
| composite-keys | query:where: SET membership by FIND_IN_SET | PASS |  |
| composite-keys | query:where: SET equality to a member list | PASS |  |
| composite-keys | query:where: VARBINARY equality to a hex literal | PASS |  |
| composite-keys | query:where: JSON path comparisons | PASS |  |
| composite-keys | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| composite-keys | query:where: OR with a NULL-testing branch | PASS |  |
| composite-keys | query:where: row constructor IN | PASS |  |
| composite-keys | query:where: ALL over a subquery | PASS |  |
| composite-keys | query:where: an unsigned column against a negative literal | PASS |  |
| composite-keys | query:where: a string number against an integer column | PASS |  |
| composite-keys | query:where: a general_ci column under PAD SPACE | PASS |  |
| composite-keys | query:left join counts over the unpaired row | PASS |  |
| composite-keys | query:grouped left join counts over the unpaired row | PASS |  |
| composite-keys | query:row compared with an aggregating subquery | PASS |  |
| composite-keys | query:row compared with an aggregating subquery over no rows | PASS |  |
| composite-keys | query:row compared with a correlated aggregating subquery | PASS |  |
| composite-keys | query:the session database beside a table | PASS |  |
| composite-keys | query:calls by either side: one contact | PASS |  |
| composite-keys | query:calls by either side: two contacts | PASS |  |
| composite-keys | query:calls by either side: a name in every spelling | PASS |  |
| composite-keys | query:calls by either side: a name with trailing spaces | PASS |  |
| composite-keys | query:calls by either side: a contact without a number | PASS |  |
| composite-keys | query:calls by either side: no such contact | PASS |  |
| composite-keys | query:calls by either side: neither contact | PASS |  |
| composite-keys | query:calls by either side: a number nobody called | PASS |  |
| composite-keys | query:calls by either side: text parameters | PASS |  |
| composite-keys | query:calls by either side: a NULL parameter | PASS |  |
| composite-keys | query:calls by either side: a number against text | PASS |  |
| composite-keys | query:calls by either side: lists on both sides | PASS |  |
| composite-keys | query:calls by either side: a third column of another collation | PASS |  |
| composite-keys | query:calls by either side: a third column of integers | PASS |  |
| composite-keys | query:calls by either side: or neither side known | PASS |  |
| composite-keys | query:calls by either side: a filter beside | PASS |  |
| composite-keys | query:calls by either side: the last few | PASS |  |
| composite-keys | query:calls by either side: the last by key | PASS |  |
| composite-keys | query:calls by either side: everyone else | PASS |  |
| composite-keys | query:calls by either side: as plain text | PASS |  |
| composite-keys | service:composite-keys:no table left service unexpectedly | PASS |  |
| type-edges | converge:Dim | PASS |  |
| type-edges | converge:Event | PASS |  |
| type-edges | converge:Fact | PASS |  |
| type-edges | converge:Person | PASS |  |
| type-edges | converge:audit_log | PASS |  |
| type-edges | converge:badges | PASS |  |
| type-edges | converge:bookings | PASS |  |
| type-edges | converge:bundle_products | PASS |  |
| type-edges | converge:checkins | PASS |  |
| type-edges | converge:counters | PASS |  |
| type-edges | converge:customers | PASS |  |
| type-edges | converge:documents | PASS |  |
| type-edges | converge:flash_sales | PASS |  |
| type-edges | converge:listing_entries | PASS |  |
| type-edges | converge:listing_groups | PASS |  |
| type-edges | converge:marketplaces | PASS |  |
| type-edges | converge:order_items | PASS |  |
| type-edges | converge:orders | PASS |  |
| type-edges | converge:phone_calls | PASS |  |
| type-edges | converge:phone_contacts | PASS |  |
| type-edges | converge:product_reviews | PASS |  |
| type-edges | converge:sellers | PASS |  |
| type-edges | converge:staff | PASS |  |
| type-edges | converge:storefront_followers | PASS |  |
| type-edges | converge:storefronts | PASS |  |
| type-edges | converge:information_schema.columns | PASS |  |
| type-edges | query:composite: one first part, ordered by the second | PASS |  |
| type-edges | query:composite: grouped by the first part | PASS |  |
| type-edges | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| type-edges | query:composite: a range on the first part with a filter on the second | PASS |  |
| type-edges | query:composite: descending key order with a limit | PASS |  |
| type-edges | query:composite: nulls in a non-key column under the key order | PASS |  |
| type-edges | query:composite: text-led key, one tenant and a user range | PASS |  |
| type-edges | query:composite: text-led key grouped by its first part | PASS |  |
| type-edges | query:composite: join on two columns across both composite tables | PASS |  |
| type-edges | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| type-edges | query:conformance: mixed-collation double grouping | PASS |  |
| type-edges | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| type-edges | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| type-edges | query:conformance: case-variant code grouping | PASS |  |
| type-edges | query:conformance: anti-join finds the event-less dimension | PASS |  |
| type-edges | query:conformance: nullable join key NULL-extends | PASS |  |
| type-edges | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| type-edges | query:conformance: date bucketing over the fact table | PASS |  |
| type-edges | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| type-edges | query:point lookup by key | PASS |  |
| type-edges | query:range scan with compound predicate | PASS |  |
| type-edges | query:inner join with aggregation | PASS |  |
| type-edges | query:join with a residual comparison between both inputs | PASS |  |
| type-edges | query:left join keeps rows whose only matches fail the residual | PASS |  |
| type-edges | query:residual comparison through coalesce on a nullable column | PASS |  |
| type-edges | query:created-by and updated-by resolve through separate aliases | PASS |  |
| type-edges | query:alias pair with the join order reversed | PASS |  |
| type-edges | query:four aliases of one table joined in a chain | PASS |  |
| type-edges | query:self-join with a single-side predicate in the ON clause | PASS |  |
| type-edges | query:self-join manager chain preserves the roots | PASS |  |
| type-edges | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| type-edges | query:aliases stay distinct when the empty side joins first | PASS |  |
| type-edges | query:left join preserves unmatched rows | PASS |  |
| type-edges | query:right join preserves unmatched rows | PASS |  |
| type-edges | query:three-way join through items | PASS |  |
| type-edges | query:union all across sources | PASS |  |
| type-edges | query:intersect customer identifiers | PASS |  |
| type-edges | query:except customer identifiers | PASS |  |
| type-edges | query:order by an expression over an aggregate | PASS |  |
| type-edges | query:order by a tree over several aggregates | PASS |  |
| type-edges | query:order by an aggregate absent from the select list | PASS |  |
| type-edges | query:group by with having | PASS |  |
| type-edges | query:conditional decimal sum keeps the fraction | PASS |  |
| type-edges | query:distinct count and min max | PASS |  |
| type-edges | query:uncorrelated in-subquery | PASS |  |
| type-edges | query:correlated exists with inner predicate | PASS |  |
| type-edges | query:correlated scalar aggregate | PASS |  |
| type-edges | query:correlated scalar unique lookup | PASS |  |
| type-edges | query:scalar subquery threshold | PASS |  |
| type-edges | query:non-recursive cte | PASS |  |
| type-edges | query:bounded recursive cte | PASS |  |
| type-edges | query:date bucketing | PASS |  |
| type-edges | query:string functions and like | PASS |  |
| type-edges | query:looker symmetric key helpers | PASS |  |
| type-edges | query:json constructor preserves json versus text | PASS |  |
| type-edges | query:json aggregate embeds documents | PASS |  |
| type-edges | query:regular expression read transforms | PASS |  |
| type-edges | query:case expression buckets | PASS |  |
| type-edges | query:null handling | PASS |  |
| type-edges | query:coalesce and ifnull | PASS |  |
| type-edges | query:enum and set filters | PASS |  |
| type-edges | query:unsigned boundary readback | PASS |  |
| type-edges | query:json: a stored document reads back as the text the source stores | PASS |  |
| type-edges | query:derived table | PASS |  |
| type-edges | query:group_concat single expression | PASS |  |
| type-edges | query:window ranking per group | PASS |  |
| type-edges | query:window share of total over grouped output | PASS |  |
| type-edges | query:window running total | PASS |  |
| type-edges | query:decimal column average beyond simple sum | PASS |  |
| type-edges | query:computed decimal rounds negative digits half away from zero | PASS |  |
| type-edges | query:json extract filter on customer meta | PASS |  |
| type-edges | query:fan-out join group concat line products | PASS |  |
| type-edges | query:outer join customers without recent orders | PASS |  |
| type-edges | query:set op union distinct tiers and statuses | PASS |  |
| type-edges | query:temporal convert and date_format grain | PASS |  |
| type-edges | query:correlated not exists open orders | PASS |  |
| type-edges | query:window lag payment-shaped totals | PASS |  |
| type-edges | query:multi-key join items to orders | PASS |  |
| type-edges | query:between and null-safe coalesce on balance | PASS |  |
| type-edges | query:intersect all-style customer buyers | PASS |  |
| type-edges | query:derived table status revenue share | PASS |  |
| type-edges | query:general_ci: equality folds ASCII case | PASS |  |
| type-edges | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| type-edges | query:unicode_ci: equality folds case and accents | PASS |  |
| type-edges | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| type-edges | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| type-edges | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| type-edges | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| type-edges | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| type-edges | query:unicode_ci: joining on a collated column | PASS |  |
| type-edges | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| type-edges | query:unicode_ci: extremes follow the collation | PASS |  |
| type-edges | query:unicode_ci: IN membership uses the collation | PASS |  |
| type-edges | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| type-edges | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| type-edges | query:general_ci: every supplementary character compares equal | PASS |  |
| type-edges | query:general_ci: grouping partitions by collated equality | PASS |  |
| type-edges | query:general_ci: ordering follows the collation, not code points | PASS |  |
| type-edges | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| type-edges | query:general_ci: joining on a collated column | PASS |  |
| type-edges | query:general_ci: representative spelling of a collated group | PASS |  |
| type-edges | query:general_ci: mixing collations across separate comparisons | PASS |  |
| type-edges | query:enum: order by ascends by declared ordinal | PASS |  |
| type-edges | query:enum: order by descends by declared ordinal | PASS |  |
| type-edges | query:enum: min and max compare as strings | PASS |  |
| type-edges | query:enum: a greater-than range compares as strings | PASS |  |
| type-edges | query:enum: a less-than range compares as strings | PASS |  |
| type-edges | query:enum: between compares as strings | PASS |  |
| type-edges | query:enum: distinct orders by ordinal | PASS |  |
| type-edges | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| type-edges | query:enum: a window order walks the ordinal | PASS |  |
| type-edges | query:collation: mixed grouping answers with per-key folds | PASS |  |
| type-edges | query:collation: distinct counts fold per column collation | PASS |  |
| type-edges | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| type-edges | query:set: order by walks the member bitmask | SKIP |  |
| type-edges | query:set: grouping orders groups by bitmask | SKIP |  |
| type-edges | query:enum: the empty member groups by its ordinal | PASS |  |
| type-edges | query:enum: the empty member sorts by its ordinal | PASS |  |
| type-edges | query:enum: the empty member is selectable by text | PASS |  |
| type-edges | query:geometry: hex round-trips the internal format | SKIP |  |
| type-edges | query:geometry: byte length includes the srid prefix | SKIP |  |
| type-edges | query:geometry: null routes filter and count | SKIP |  |
| type-edges | query:geometry: spatial functions read replicated geometry | SKIP |  |
| type-edges | query:geometry: spatial predicates filter replicated rows | SKIP |  |
| type-edges | query:set: find_in_set filters by membership | PASS |  |
| type-edges | query:set: equality is literal, not member-normalized | PASS |  |
| type-edges | query:set: distinct values walk the bitmask including empty | PASS |  |
| type-edges | query:set: grouped counts order by bitmask not text | PASS |  |
| type-edges | query:set: a range predicate compares the bitmask | PASS |  |
| type-edges | query:star: fact with dimension and two audit persons | PASS |  |
| type-edges | query:star: five-alias chain fans out through events | PASS |  |
| type-edges | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| type-edges | query:star: five tables bridge the shop and the star | PASS |  |
| type-edges | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| type-edges | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| type-edges | query:json: length and keys survive null documents | PASS |  |
| type-edges | query:json: contains_path filters the documented rows | PASS |  |
| type-edges | query:json: json_value reads a scalar with sql semantics | PASS |  |
| type-edges | query:json: object construction embeds an extracted scalar | PASS |  |
| type-edges | query:json: search locates a literal value | PASS |  |
| type-edges | query:json: grouping by an extracted scalar | PASS |  |
| type-edges | query:json: merge_patch overlays and reads back | PASS |  |
| type-edges | query:temporal: quarter, weekday and name grains agree | PASS |  |
| type-edges | query:temporal: month-end bucketing via last_day | PASS |  |
| type-edges | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| type-edges | query:temporal: datetime range keeps the year window | PASS |  |
| type-edges | query:temporal: date_sub bound in the predicate | PASS |  |
| type-edges | query:temporal: year-month split grouping | PASS |  |
| type-edges | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| type-edges | query:regex: substr extracts the mail domain | PASS |  |
| type-edges | query:regex: the REGEXP operator anchors a class | PASS |  |
| type-edges | query:regex: replace folds suffix classes before grouping | PASS |  |
| type-edges | query:bi metabase: month grain through convert_tz | PASS |  |
| type-edges | query:bi metabase: iso week bucketing | PASS |  |
| type-edges | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| type-edges | query:bi metabase: previous-period revenue window | PASS |  |
| type-edges | query:bi superset: week-start grain with a rolling average | PASS |  |
| type-edges | query:bi superset: running total over grouped revenue | PASS |  |
| type-edges | query:bi superset: lag and lead against a named window | PASS |  |
| type-edges | query:bi superset: quartile counts from ntile | PASS |  |
| type-edges | query:bi superset: first and last value over an unbounded frame | PASS |  |
| type-edges | query:bi superset: compound interval grains | PASS |  |
| type-edges | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| type-edges | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| type-edges | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| type-edges | query:bi looker: the grouped primary key determines the row | PASS |  |
| type-edges | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| type-edges | query:bi tableau: explicit cast ladder | PASS |  |
| type-edges | query:bi tableau: the stddev and variance family | PASS |  |
| type-edges | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| type-edges | query:bi shared: substring_index dimension cleanup | PASS |  |
| type-edges | query:bi shared: json validity and typed path filter | PASS |  |
| type-edges | query:bi shared: contains_path over several paths at once | PASS |  |
| type-edges | query:bi shared: maketime from extracted parts | PASS |  |
| type-edges | query:bi shared: extract year_month grouping | PASS |  |
| type-edges | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| type-edges | query:staff: three-level management chain with an inactive tail | PASS |  |
| type-edges | query:staff: active split with id extremes | PASS |  |
| type-edges | query:counters: full unsigned ladder readback | PASS |  |
| type-edges | query:counters: greatest and least across widths | PASS |  |
| type-edges | query:dim: enum status split | PASS |  |
| type-edges | query:dim: pattern filter across collated columns | PASS |  |
| type-edges | query:person: anti-join finds owners without facts | PASS |  |
| type-edges | query:person: created-fact counts through a scalar subquery | PASS |  |
| type-edges | query:event: lag over per-dimension timelines | PASS |  |
| type-edges | query:event: daily grain per dimension code | PASS |  |
| type-edges | query:order_items: product rollup without the orders table | PASS |  |
| type-edges | query:shipments: carrier value through the items bridge | SKIP |  |
| type-edges | query:json: distinct case variants survive a derived table | PASS |  |
| type-edges | query:storefront: monthly reviewed and expected per seller | PASS |  |
| type-edges | query:storefront: the per-sale rows under the report | PASS |  |
| type-edges | query:storefront: rows, matches and rating sum per sale | PASS |  |
| type-edges | query:storefront: the same membership written as EXISTS | PASS |  |
| type-edges | query:storefront: membership under a RIGHT JOIN | PASS |  |
| type-edges | query:storefront: membership keyed on shopper and locale | PASS |  |
| type-edges | query:storefront: locale membership across case variants | PASS |  |
| type-edges | query:storefront: shopper and staff reviews side by side | PASS |  |
| type-edges | query:storefront: membership correlated through the storefront alias | PASS |  |
| type-edges | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| type-edges | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| type-edges | query:storefront: membership across a storefront range | PASS |  |
| type-edges | query:storefront: membership from a grouped, joined list | PASS |  |
| type-edges | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| type-edges | query:where: a DATE column against a datetime literal with a time | PASS |  |
| type-edges | query:where: a DATE range ending on a leap day | PASS |  |
| type-edges | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| type-edges | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| type-edges | query:where: DATE() of a TIMESTAMP | PASS |  |
| type-edges | query:where: a DATE column against computed text at midnight | PASS |  |
| type-edges | query:where: a DATE column against computed text with a time | PASS |  |
| type-edges | query:where: a DATE column equal to computed text with a time | PASS |  |
| type-edges | query:where: a DATE column in a computed list | PASS |  |
| type-edges | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| type-edges | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| type-edges | query:where: a TIMESTAMP within a computed month | PASS |  |
| type-edges | query:where: DATETIME(6) between computed bounds | PASS |  |
| type-edges | query:where: DATETIME(6) against a fractional literal | PASS |  |
| type-edges | query:where: DECIMAL against a string literal | PASS |  |
| type-edges | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| type-edges | query:where: NOT IN with a NULL in the list | PASS |  |
| type-edges | query:where: null-safe equality on a nullable column | PASS |  |
| type-edges | query:where: a filter on a virtual generated column | PASS |  |
| type-edges | query:where: SET membership by FIND_IN_SET | PASS |  |
| type-edges | query:where: SET equality to a member list | PASS |  |
| type-edges | query:where: VARBINARY equality to a hex literal | PASS |  |
| type-edges | query:where: JSON path comparisons | PASS |  |
| type-edges | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| type-edges | query:where: OR with a NULL-testing branch | PASS |  |
| type-edges | query:where: row constructor IN | PASS |  |
| type-edges | query:where: ALL over a subquery | PASS |  |
| type-edges | query:where: an unsigned column against a negative literal | PASS |  |
| type-edges | query:where: a string number against an integer column | PASS |  |
| type-edges | query:where: a general_ci column under PAD SPACE | PASS |  |
| type-edges | query:left join counts over the unpaired row | PASS |  |
| type-edges | query:grouped left join counts over the unpaired row | PASS |  |
| type-edges | query:row compared with an aggregating subquery | PASS |  |
| type-edges | query:row compared with an aggregating subquery over no rows | PASS |  |
| type-edges | query:row compared with a correlated aggregating subquery | PASS |  |
| type-edges | query:the session database beside a table | PASS |  |
| type-edges | query:calls by either side: one contact | PASS |  |
| type-edges | query:calls by either side: two contacts | PASS |  |
| type-edges | query:calls by either side: a name in every spelling | PASS |  |
| type-edges | query:calls by either side: a name with trailing spaces | PASS |  |
| type-edges | query:calls by either side: a contact without a number | PASS |  |
| type-edges | query:calls by either side: no such contact | PASS |  |
| type-edges | query:calls by either side: neither contact | PASS |  |
| type-edges | query:calls by either side: a number nobody called | PASS |  |
| type-edges | query:calls by either side: text parameters | PASS |  |
| type-edges | query:calls by either side: a NULL parameter | PASS |  |
| type-edges | query:calls by either side: a number against text | PASS |  |
| type-edges | query:calls by either side: lists on both sides | PASS |  |
| type-edges | query:calls by either side: a third column of another collation | PASS |  |
| type-edges | query:calls by either side: a third column of integers | PASS |  |
| type-edges | query:calls by either side: or neither side known | PASS |  |
| type-edges | query:calls by either side: a filter beside | PASS |  |
| type-edges | query:calls by either side: the last few | PASS |  |
| type-edges | query:calls by either side: the last by key | PASS |  |
| type-edges | query:calls by either side: everyone else | PASS |  |
| type-edges | query:calls by either side: as plain text | PASS |  |
| type-edges | service:type-edges:no table left service unexpectedly | PASS |  |
| ddl | a virtual column added mid-stream is recopied with its values | PASS |  |
| ddl | a table created mid-stream is streaming before its rename | PASS |  |
| ddl | a renamed table follows its new name under CDC | PASS |  |
| ddl | converge:Dim | PASS |  |
| ddl | converge:Event | PASS |  |
| ddl | converge:Fact | PASS |  |
| ddl | converge:Person | PASS |  |
| ddl | converge:audit_log | PASS |  |
| ddl | converge:badges | PASS |  |
| ddl | converge:bookings | PASS |  |
| ddl | converge:bundle_products | PASS |  |
| ddl | converge:checkins | PASS |  |
| ddl | converge:counters | PASS |  |
| ddl | converge:customers | PASS |  |
| ddl | converge:documents | PASS |  |
| ddl | converge:flash_sales | PASS |  |
| ddl | converge:listing_entries | PASS |  |
| ddl | converge:listing_groups | PASS |  |
| ddl | converge:marketplaces | PASS |  |
| ddl | converge:order_items | PASS |  |
| ddl | converge:orders | PASS |  |
| ddl | converge:phone_calls | PASS |  |
| ddl | converge:phone_contacts | PASS |  |
| ddl | converge:product_reviews | PASS |  |
| ddl | converge:renamed_target | PASS |  |
| ddl | converge:sellers | PASS |  |
| ddl | converge:shipments | PASS |  |
| ddl | converge:staff | PASS |  |
| ddl | converge:storefront_followers | PASS |  |
| ddl | converge:storefronts | PASS |  |
| ddl | converge:information_schema.columns | PASS |  |
| ddl | query:composite: one first part, ordered by the second | PASS |  |
| ddl | query:composite: grouped by the first part | PASS |  |
| ddl | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| ddl | query:composite: a range on the first part with a filter on the second | PASS |  |
| ddl | query:composite: descending key order with a limit | PASS |  |
| ddl | query:composite: nulls in a non-key column under the key order | PASS |  |
| ddl | query:composite: text-led key, one tenant and a user range | PASS |  |
| ddl | query:composite: text-led key grouped by its first part | PASS |  |
| ddl | query:composite: join on two columns across both composite tables | PASS |  |
| ddl | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| ddl | query:conformance: mixed-collation double grouping | PASS |  |
| ddl | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| ddl | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| ddl | query:conformance: case-variant code grouping | PASS |  |
| ddl | query:conformance: anti-join finds the event-less dimension | PASS |  |
| ddl | query:conformance: nullable join key NULL-extends | PASS |  |
| ddl | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| ddl | query:conformance: date bucketing over the fact table | PASS |  |
| ddl | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| ddl | query:point lookup by key | PASS |  |
| ddl | query:range scan with compound predicate | PASS |  |
| ddl | query:inner join with aggregation | PASS |  |
| ddl | query:join with a residual comparison between both inputs | PASS |  |
| ddl | query:left join keeps rows whose only matches fail the residual | PASS |  |
| ddl | query:residual comparison through coalesce on a nullable column | PASS |  |
| ddl | query:created-by and updated-by resolve through separate aliases | PASS |  |
| ddl | query:alias pair with the join order reversed | PASS |  |
| ddl | query:four aliases of one table joined in a chain | PASS |  |
| ddl | query:self-join with a single-side predicate in the ON clause | PASS |  |
| ddl | query:self-join manager chain preserves the roots | PASS |  |
| ddl | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| ddl | query:aliases stay distinct when the empty side joins first | PASS |  |
| ddl | query:left join preserves unmatched rows | PASS |  |
| ddl | query:right join preserves unmatched rows | PASS |  |
| ddl | query:three-way join through items | PASS |  |
| ddl | query:union all across sources | PASS |  |
| ddl | query:intersect customer identifiers | PASS |  |
| ddl | query:except customer identifiers | PASS |  |
| ddl | query:order by an expression over an aggregate | PASS |  |
| ddl | query:order by a tree over several aggregates | PASS |  |
| ddl | query:order by an aggregate absent from the select list | PASS |  |
| ddl | query:group by with having | PASS |  |
| ddl | query:conditional decimal sum keeps the fraction | PASS |  |
| ddl | query:distinct count and min max | PASS |  |
| ddl | query:uncorrelated in-subquery | PASS |  |
| ddl | query:correlated exists with inner predicate | PASS |  |
| ddl | query:correlated scalar aggregate | PASS |  |
| ddl | query:correlated scalar unique lookup | PASS |  |
| ddl | query:scalar subquery threshold | PASS |  |
| ddl | query:non-recursive cte | PASS |  |
| ddl | query:bounded recursive cte | PASS |  |
| ddl | query:date bucketing | PASS |  |
| ddl | query:string functions and like | PASS |  |
| ddl | query:looker symmetric key helpers | PASS |  |
| ddl | query:json constructor preserves json versus text | PASS |  |
| ddl | query:json aggregate embeds documents | PASS |  |
| ddl | query:regular expression read transforms | PASS |  |
| ddl | query:case expression buckets | PASS |  |
| ddl | query:null handling | PASS |  |
| ddl | query:coalesce and ifnull | PASS |  |
| ddl | query:enum and set filters | PASS |  |
| ddl | query:unsigned boundary readback | PASS |  |
| ddl | query:json: a stored document reads back as the text the source stores | PASS |  |
| ddl | query:derived table | PASS |  |
| ddl | query:group_concat single expression | PASS |  |
| ddl | query:window ranking per group | PASS |  |
| ddl | query:window share of total over grouped output | PASS |  |
| ddl | query:window running total | PASS |  |
| ddl | query:decimal column average beyond simple sum | PASS |  |
| ddl | query:computed decimal rounds negative digits half away from zero | PASS |  |
| ddl | query:json extract filter on customer meta | PASS |  |
| ddl | query:fan-out join group concat line products | PASS |  |
| ddl | query:outer join customers without recent orders | PASS |  |
| ddl | query:set op union distinct tiers and statuses | PASS |  |
| ddl | query:temporal convert and date_format grain | PASS |  |
| ddl | query:correlated not exists open orders | PASS |  |
| ddl | query:window lag payment-shaped totals | PASS |  |
| ddl | query:multi-key join items to orders | PASS |  |
| ddl | query:between and null-safe coalesce on balance | PASS |  |
| ddl | query:intersect all-style customer buyers | PASS |  |
| ddl | query:derived table status revenue share | PASS |  |
| ddl | query:general_ci: equality folds ASCII case | PASS |  |
| ddl | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| ddl | query:unicode_ci: equality folds case and accents | PASS |  |
| ddl | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| ddl | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| ddl | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| ddl | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| ddl | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| ddl | query:unicode_ci: joining on a collated column | PASS |  |
| ddl | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| ddl | query:unicode_ci: extremes follow the collation | PASS |  |
| ddl | query:unicode_ci: IN membership uses the collation | PASS |  |
| ddl | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| ddl | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| ddl | query:general_ci: every supplementary character compares equal | PASS |  |
| ddl | query:general_ci: grouping partitions by collated equality | PASS |  |
| ddl | query:general_ci: ordering follows the collation, not code points | PASS |  |
| ddl | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| ddl | query:general_ci: joining on a collated column | PASS |  |
| ddl | query:general_ci: representative spelling of a collated group | PASS |  |
| ddl | query:general_ci: mixing collations across separate comparisons | PASS |  |
| ddl | query:enum: order by ascends by declared ordinal | PASS |  |
| ddl | query:enum: order by descends by declared ordinal | PASS |  |
| ddl | query:enum: min and max compare as strings | PASS |  |
| ddl | query:enum: a greater-than range compares as strings | PASS |  |
| ddl | query:enum: a less-than range compares as strings | PASS |  |
| ddl | query:enum: between compares as strings | PASS |  |
| ddl | query:enum: distinct orders by ordinal | PASS |  |
| ddl | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| ddl | query:enum: a window order walks the ordinal | PASS |  |
| ddl | query:collation: mixed grouping answers with per-key folds | PASS |  |
| ddl | query:collation: distinct counts fold per column collation | PASS |  |
| ddl | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| ddl | query:set: order by walks the member bitmask | PASS |  |
| ddl | query:set: grouping orders groups by bitmask | PASS |  |
| ddl | query:enum: the empty member groups by its ordinal | PASS |  |
| ddl | query:enum: the empty member sorts by its ordinal | PASS |  |
| ddl | query:enum: the empty member is selectable by text | PASS |  |
| ddl | query:geometry: hex round-trips the internal format | PASS |  |
| ddl | query:geometry: byte length includes the srid prefix | PASS |  |
| ddl | query:geometry: null routes filter and count | PASS |  |
| ddl | query:geometry: spatial functions read replicated geometry | PASS |  |
| ddl | query:geometry: spatial predicates filter replicated rows | PASS |  |
| ddl | query:set: find_in_set filters by membership | PASS |  |
| ddl | query:set: equality is literal, not member-normalized | PASS |  |
| ddl | query:set: distinct values walk the bitmask including empty | PASS |  |
| ddl | query:set: grouped counts order by bitmask not text | PASS |  |
| ddl | query:set: a range predicate compares the bitmask | PASS |  |
| ddl | query:star: fact with dimension and two audit persons | PASS |  |
| ddl | query:star: five-alias chain fans out through events | PASS |  |
| ddl | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| ddl | query:star: five tables bridge the shop and the star | PASS |  |
| ddl | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| ddl | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| ddl | query:json: length and keys survive null documents | PASS |  |
| ddl | query:json: contains_path filters the documented rows | PASS |  |
| ddl | query:json: json_value reads a scalar with sql semantics | PASS |  |
| ddl | query:json: object construction embeds an extracted scalar | PASS |  |
| ddl | query:json: search locates a literal value | PASS |  |
| ddl | query:json: grouping by an extracted scalar | PASS |  |
| ddl | query:json: merge_patch overlays and reads back | PASS |  |
| ddl | query:temporal: quarter, weekday and name grains agree | PASS |  |
| ddl | query:temporal: month-end bucketing via last_day | PASS |  |
| ddl | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| ddl | query:temporal: datetime range keeps the year window | PASS |  |
| ddl | query:temporal: date_sub bound in the predicate | PASS |  |
| ddl | query:temporal: year-month split grouping | PASS |  |
| ddl | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| ddl | query:regex: substr extracts the mail domain | PASS |  |
| ddl | query:regex: the REGEXP operator anchors a class | PASS |  |
| ddl | query:regex: replace folds suffix classes before grouping | PASS |  |
| ddl | query:bi metabase: month grain through convert_tz | PASS |  |
| ddl | query:bi metabase: iso week bucketing | PASS |  |
| ddl | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| ddl | query:bi metabase: previous-period revenue window | PASS |  |
| ddl | query:bi superset: week-start grain with a rolling average | PASS |  |
| ddl | query:bi superset: running total over grouped revenue | PASS |  |
| ddl | query:bi superset: lag and lead against a named window | PASS |  |
| ddl | query:bi superset: quartile counts from ntile | PASS |  |
| ddl | query:bi superset: first and last value over an unbounded frame | PASS |  |
| ddl | query:bi superset: compound interval grains | PASS |  |
| ddl | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| ddl | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| ddl | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| ddl | query:bi looker: the grouped primary key determines the row | PASS |  |
| ddl | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| ddl | query:bi tableau: explicit cast ladder | PASS |  |
| ddl | query:bi tableau: the stddev and variance family | PASS |  |
| ddl | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| ddl | query:bi shared: substring_index dimension cleanup | PASS |  |
| ddl | query:bi shared: json validity and typed path filter | PASS |  |
| ddl | query:bi shared: contains_path over several paths at once | PASS |  |
| ddl | query:bi shared: maketime from extracted parts | PASS |  |
| ddl | query:bi shared: extract year_month grouping | PASS |  |
| ddl | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| ddl | query:staff: three-level management chain with an inactive tail | PASS |  |
| ddl | query:staff: active split with id extremes | PASS |  |
| ddl | query:counters: full unsigned ladder readback | PASS |  |
| ddl | query:counters: greatest and least across widths | PASS |  |
| ddl | query:dim: enum status split | PASS |  |
| ddl | query:dim: pattern filter across collated columns | PASS |  |
| ddl | query:person: anti-join finds owners without facts | PASS |  |
| ddl | query:person: created-fact counts through a scalar subquery | PASS |  |
| ddl | query:event: lag over per-dimension timelines | PASS |  |
| ddl | query:event: daily grain per dimension code | PASS |  |
| ddl | query:order_items: product rollup without the orders table | PASS |  |
| ddl | query:shipments: carrier value through the items bridge | PASS |  |
| ddl | query:json: distinct case variants survive a derived table | PASS |  |
| ddl | query:storefront: monthly reviewed and expected per seller | PASS |  |
| ddl | query:storefront: the per-sale rows under the report | PASS |  |
| ddl | query:storefront: rows, matches and rating sum per sale | PASS |  |
| ddl | query:storefront: the same membership written as EXISTS | PASS |  |
| ddl | query:storefront: membership under a RIGHT JOIN | PASS |  |
| ddl | query:storefront: membership keyed on shopper and locale | PASS |  |
| ddl | query:storefront: locale membership across case variants | PASS |  |
| ddl | query:storefront: shopper and staff reviews side by side | PASS |  |
| ddl | query:storefront: membership correlated through the storefront alias | PASS |  |
| ddl | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| ddl | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| ddl | query:storefront: membership across a storefront range | PASS |  |
| ddl | query:storefront: membership from a grouped, joined list | PASS |  |
| ddl | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| ddl | query:where: a DATE column against a datetime literal with a time | PASS |  |
| ddl | query:where: a DATE range ending on a leap day | PASS |  |
| ddl | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| ddl | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| ddl | query:where: DATE() of a TIMESTAMP | PASS |  |
| ddl | query:where: a DATE column against computed text at midnight | PASS |  |
| ddl | query:where: a DATE column against computed text with a time | PASS |  |
| ddl | query:where: a DATE column equal to computed text with a time | PASS |  |
| ddl | query:where: a DATE column in a computed list | PASS |  |
| ddl | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| ddl | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| ddl | query:where: a TIMESTAMP within a computed month | PASS |  |
| ddl | query:where: DATETIME(6) between computed bounds | PASS |  |
| ddl | query:where: DATETIME(6) against a fractional literal | PASS |  |
| ddl | query:where: DECIMAL against a string literal | PASS |  |
| ddl | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| ddl | query:where: NOT IN with a NULL in the list | PASS |  |
| ddl | query:where: null-safe equality on a nullable column | PASS |  |
| ddl | query:where: a filter on a virtual generated column | PASS |  |
| ddl | query:where: SET membership by FIND_IN_SET | PASS |  |
| ddl | query:where: SET equality to a member list | PASS |  |
| ddl | query:where: VARBINARY equality to a hex literal | PASS |  |
| ddl | query:where: JSON path comparisons | PASS |  |
| ddl | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| ddl | query:where: OR with a NULL-testing branch | PASS |  |
| ddl | query:where: row constructor IN | PASS |  |
| ddl | query:where: ALL over a subquery | PASS |  |
| ddl | query:where: an unsigned column against a negative literal | PASS |  |
| ddl | query:where: a string number against an integer column | PASS |  |
| ddl | query:where: a general_ci column under PAD SPACE | PASS |  |
| ddl | query:left join counts over the unpaired row | PASS |  |
| ddl | query:grouped left join counts over the unpaired row | PASS |  |
| ddl | query:row compared with an aggregating subquery | PASS |  |
| ddl | query:row compared with an aggregating subquery over no rows | PASS |  |
| ddl | query:row compared with a correlated aggregating subquery | PASS |  |
| ddl | query:the session database beside a table | PASS |  |
| ddl | query:calls by either side: one contact | PASS |  |
| ddl | query:calls by either side: two contacts | PASS |  |
| ddl | query:calls by either side: a name in every spelling | PASS |  |
| ddl | query:calls by either side: a name with trailing spaces | PASS |  |
| ddl | query:calls by either side: a contact without a number | PASS |  |
| ddl | query:calls by either side: no such contact | PASS |  |
| ddl | query:calls by either side: neither contact | PASS |  |
| ddl | query:calls by either side: a number nobody called | PASS |  |
| ddl | query:calls by either side: text parameters | PASS |  |
| ddl | query:calls by either side: a NULL parameter | PASS |  |
| ddl | query:calls by either side: a number against text | PASS |  |
| ddl | query:calls by either side: lists on both sides | PASS |  |
| ddl | query:calls by either side: a third column of another collation | PASS |  |
| ddl | query:calls by either side: a third column of integers | PASS |  |
| ddl | query:calls by either side: or neither side known | PASS |  |
| ddl | query:calls by either side: a filter beside | PASS |  |
| ddl | query:calls by either side: the last few | PASS |  |
| ddl | query:calls by either side: the last by key | PASS |  |
| ddl | query:calls by either side: everyone else | PASS |  |
| ddl | query:calls by either side: as plain text | PASS |  |
| ddl | index:calls by either side: two contacts is read by both columns' indexes | PASS |  |
| ddl | index:calls by either side: lists on both sides is read by both columns' indexes | PASS |  |
| ddl | service:ddl:no table left service unexpectedly | PASS |  |
| schema-drift-minimal | converge:Dim | PASS |  |
| schema-drift-minimal | converge:Event | PASS |  |
| schema-drift-minimal | converge:Fact | PASS |  |
| schema-drift-minimal | converge:Person | PASS |  |
| schema-drift-minimal | converge:audit_log | PASS |  |
| schema-drift-minimal | converge:badges | PASS |  |
| schema-drift-minimal | converge:bookings | PASS |  |
| schema-drift-minimal | converge:bundle_products | PASS |  |
| schema-drift-minimal | converge:checkins | PASS |  |
| schema-drift-minimal | converge:counters | PASS |  |
| schema-drift-minimal | converge:customers | PASS |  |
| schema-drift-minimal | converge:documents | PASS |  |
| schema-drift-minimal | converge:flash_sales | PASS |  |
| schema-drift-minimal | converge:listing_entries | PASS |  |
| schema-drift-minimal | converge:listing_groups | PASS |  |
| schema-drift-minimal | converge:marketplaces | PASS |  |
| schema-drift-minimal | converge:order_items | PASS |  |
| schema-drift-minimal | converge:orders | PASS |  |
| schema-drift-minimal | converge:phone_calls | PASS |  |
| schema-drift-minimal | converge:phone_contacts | PASS |  |
| schema-drift-minimal | converge:product_reviews | PASS |  |
| schema-drift-minimal | converge:renamed_target | PASS |  |
| schema-drift-minimal | converge:sellers | PASS |  |
| schema-drift-minimal | converge:shipments | PASS |  |
| schema-drift-minimal | converge:staff | PASS |  |
| schema-drift-minimal | converge:storefront_followers | PASS |  |
| schema-drift-minimal | converge:storefronts | PASS |  |
| schema-drift-minimal | converge:information_schema.columns | PASS |  |
| schema-drift-minimal | query:composite: one first part, ordered by the second | PASS |  |
| schema-drift-minimal | query:composite: grouped by the first part | PASS |  |
| schema-drift-minimal | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| schema-drift-minimal | query:composite: a range on the first part with a filter on the second | PASS |  |
| schema-drift-minimal | query:composite: descending key order with a limit | PASS |  |
| schema-drift-minimal | query:composite: nulls in a non-key column under the key order | PASS |  |
| schema-drift-minimal | query:composite: text-led key, one tenant and a user range | PASS |  |
| schema-drift-minimal | query:composite: text-led key grouped by its first part | PASS |  |
| schema-drift-minimal | query:composite: join on two columns across both composite tables | PASS |  |
| schema-drift-minimal | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| schema-drift-minimal | query:conformance: mixed-collation double grouping | PASS |  |
| schema-drift-minimal | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| schema-drift-minimal | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| schema-drift-minimal | query:conformance: case-variant code grouping | PASS |  |
| schema-drift-minimal | query:conformance: anti-join finds the event-less dimension | PASS |  |
| schema-drift-minimal | query:conformance: nullable join key NULL-extends | PASS |  |
| schema-drift-minimal | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| schema-drift-minimal | query:conformance: date bucketing over the fact table | PASS |  |
| schema-drift-minimal | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| schema-drift-minimal | query:point lookup by key | PASS |  |
| schema-drift-minimal | query:range scan with compound predicate | PASS |  |
| schema-drift-minimal | query:inner join with aggregation | PASS |  |
| schema-drift-minimal | query:join with a residual comparison between both inputs | PASS |  |
| schema-drift-minimal | query:left join keeps rows whose only matches fail the residual | PASS |  |
| schema-drift-minimal | query:residual comparison through coalesce on a nullable column | PASS |  |
| schema-drift-minimal | query:created-by and updated-by resolve through separate aliases | PASS |  |
| schema-drift-minimal | query:alias pair with the join order reversed | PASS |  |
| schema-drift-minimal | query:four aliases of one table joined in a chain | PASS |  |
| schema-drift-minimal | query:self-join with a single-side predicate in the ON clause | PASS |  |
| schema-drift-minimal | query:self-join manager chain preserves the roots | PASS |  |
| schema-drift-minimal | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| schema-drift-minimal | query:aliases stay distinct when the empty side joins first | PASS |  |
| schema-drift-minimal | query:left join preserves unmatched rows | PASS |  |
| schema-drift-minimal | query:right join preserves unmatched rows | PASS |  |
| schema-drift-minimal | query:three-way join through items | PASS |  |
| schema-drift-minimal | query:union all across sources | PASS |  |
| schema-drift-minimal | query:intersect customer identifiers | PASS |  |
| schema-drift-minimal | query:except customer identifiers | PASS |  |
| schema-drift-minimal | query:order by an expression over an aggregate | PASS |  |
| schema-drift-minimal | query:order by a tree over several aggregates | PASS |  |
| schema-drift-minimal | query:order by an aggregate absent from the select list | PASS |  |
| schema-drift-minimal | query:group by with having | PASS |  |
| schema-drift-minimal | query:conditional decimal sum keeps the fraction | PASS |  |
| schema-drift-minimal | query:distinct count and min max | PASS |  |
| schema-drift-minimal | query:uncorrelated in-subquery | PASS |  |
| schema-drift-minimal | query:correlated exists with inner predicate | PASS |  |
| schema-drift-minimal | query:correlated scalar aggregate | PASS |  |
| schema-drift-minimal | query:correlated scalar unique lookup | PASS |  |
| schema-drift-minimal | query:scalar subquery threshold | PASS |  |
| schema-drift-minimal | query:non-recursive cte | PASS |  |
| schema-drift-minimal | query:bounded recursive cte | PASS |  |
| schema-drift-minimal | query:date bucketing | PASS |  |
| schema-drift-minimal | query:string functions and like | PASS |  |
| schema-drift-minimal | query:looker symmetric key helpers | PASS |  |
| schema-drift-minimal | query:json constructor preserves json versus text | PASS |  |
| schema-drift-minimal | query:json aggregate embeds documents | PASS |  |
| schema-drift-minimal | query:regular expression read transforms | PASS |  |
| schema-drift-minimal | query:case expression buckets | PASS |  |
| schema-drift-minimal | query:null handling | PASS |  |
| schema-drift-minimal | query:coalesce and ifnull | PASS |  |
| schema-drift-minimal | query:enum and set filters | PASS |  |
| schema-drift-minimal | query:unsigned boundary readback | PASS |  |
| schema-drift-minimal | query:json: a stored document reads back as the text the source stores | PASS |  |
| schema-drift-minimal | query:derived table | PASS |  |
| schema-drift-minimal | query:group_concat single expression | PASS |  |
| schema-drift-minimal | query:window ranking per group | PASS |  |
| schema-drift-minimal | query:window share of total over grouped output | PASS |  |
| schema-drift-minimal | query:window running total | PASS |  |
| schema-drift-minimal | query:decimal column average beyond simple sum | PASS |  |
| schema-drift-minimal | query:computed decimal rounds negative digits half away from zero | PASS |  |
| schema-drift-minimal | query:json extract filter on customer meta | PASS |  |
| schema-drift-minimal | query:fan-out join group concat line products | PASS |  |
| schema-drift-minimal | query:outer join customers without recent orders | PASS |  |
| schema-drift-minimal | query:set op union distinct tiers and statuses | PASS |  |
| schema-drift-minimal | query:temporal convert and date_format grain | PASS |  |
| schema-drift-minimal | query:correlated not exists open orders | PASS |  |
| schema-drift-minimal | query:window lag payment-shaped totals | PASS |  |
| schema-drift-minimal | query:multi-key join items to orders | PASS |  |
| schema-drift-minimal | query:between and null-safe coalesce on balance | PASS |  |
| schema-drift-minimal | query:intersect all-style customer buyers | PASS |  |
| schema-drift-minimal | query:derived table status revenue share | PASS |  |
| schema-drift-minimal | query:general_ci: equality folds ASCII case | PASS |  |
| schema-drift-minimal | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| schema-drift-minimal | query:unicode_ci: equality folds case and accents | PASS |  |
| schema-drift-minimal | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| schema-drift-minimal | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| schema-drift-minimal | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| schema-drift-minimal | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| schema-drift-minimal | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| schema-drift-minimal | query:unicode_ci: joining on a collated column | PASS |  |
| schema-drift-minimal | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| schema-drift-minimal | query:unicode_ci: extremes follow the collation | PASS |  |
| schema-drift-minimal | query:unicode_ci: IN membership uses the collation | PASS |  |
| schema-drift-minimal | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| schema-drift-minimal | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| schema-drift-minimal | query:general_ci: every supplementary character compares equal | PASS |  |
| schema-drift-minimal | query:general_ci: grouping partitions by collated equality | PASS |  |
| schema-drift-minimal | query:general_ci: ordering follows the collation, not code points | PASS |  |
| schema-drift-minimal | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| schema-drift-minimal | query:general_ci: joining on a collated column | PASS |  |
| schema-drift-minimal | query:general_ci: representative spelling of a collated group | PASS |  |
| schema-drift-minimal | query:general_ci: mixing collations across separate comparisons | PASS |  |
| schema-drift-minimal | query:enum: order by ascends by declared ordinal | PASS |  |
| schema-drift-minimal | query:enum: order by descends by declared ordinal | PASS |  |
| schema-drift-minimal | query:enum: min and max compare as strings | PASS |  |
| schema-drift-minimal | query:enum: a greater-than range compares as strings | PASS |  |
| schema-drift-minimal | query:enum: a less-than range compares as strings | PASS |  |
| schema-drift-minimal | query:enum: between compares as strings | PASS |  |
| schema-drift-minimal | query:enum: distinct orders by ordinal | PASS |  |
| schema-drift-minimal | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| schema-drift-minimal | query:enum: a window order walks the ordinal | PASS |  |
| schema-drift-minimal | query:collation: mixed grouping answers with per-key folds | PASS |  |
| schema-drift-minimal | query:collation: distinct counts fold per column collation | PASS |  |
| schema-drift-minimal | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| schema-drift-minimal | query:set: order by walks the member bitmask | PASS |  |
| schema-drift-minimal | query:set: grouping orders groups by bitmask | PASS |  |
| schema-drift-minimal | query:enum: the empty member groups by its ordinal | PASS |  |
| schema-drift-minimal | query:enum: the empty member sorts by its ordinal | PASS |  |
| schema-drift-minimal | query:enum: the empty member is selectable by text | PASS |  |
| schema-drift-minimal | query:geometry: hex round-trips the internal format | PASS |  |
| schema-drift-minimal | query:geometry: byte length includes the srid prefix | PASS |  |
| schema-drift-minimal | query:geometry: null routes filter and count | PASS |  |
| schema-drift-minimal | query:geometry: spatial functions read replicated geometry | PASS |  |
| schema-drift-minimal | query:geometry: spatial predicates filter replicated rows | PASS |  |
| schema-drift-minimal | query:set: find_in_set filters by membership | PASS |  |
| schema-drift-minimal | query:set: equality is literal, not member-normalized | PASS |  |
| schema-drift-minimal | query:set: distinct values walk the bitmask including empty | PASS |  |
| schema-drift-minimal | query:set: grouped counts order by bitmask not text | PASS |  |
| schema-drift-minimal | query:set: a range predicate compares the bitmask | PASS |  |
| schema-drift-minimal | query:star: fact with dimension and two audit persons | PASS |  |
| schema-drift-minimal | query:star: five-alias chain fans out through events | PASS |  |
| schema-drift-minimal | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| schema-drift-minimal | query:star: five tables bridge the shop and the star | PASS |  |
| schema-drift-minimal | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| schema-drift-minimal | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| schema-drift-minimal | query:json: length and keys survive null documents | PASS |  |
| schema-drift-minimal | query:json: contains_path filters the documented rows | PASS |  |
| schema-drift-minimal | query:json: json_value reads a scalar with sql semantics | PASS |  |
| schema-drift-minimal | query:json: object construction embeds an extracted scalar | PASS |  |
| schema-drift-minimal | query:json: search locates a literal value | PASS |  |
| schema-drift-minimal | query:json: grouping by an extracted scalar | PASS |  |
| schema-drift-minimal | query:json: merge_patch overlays and reads back | PASS |  |
| schema-drift-minimal | query:temporal: quarter, weekday and name grains agree | PASS |  |
| schema-drift-minimal | query:temporal: month-end bucketing via last_day | PASS |  |
| schema-drift-minimal | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| schema-drift-minimal | query:temporal: datetime range keeps the year window | PASS |  |
| schema-drift-minimal | query:temporal: date_sub bound in the predicate | PASS |  |
| schema-drift-minimal | query:temporal: year-month split grouping | PASS |  |
| schema-drift-minimal | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| schema-drift-minimal | query:regex: substr extracts the mail domain | PASS |  |
| schema-drift-minimal | query:regex: the REGEXP operator anchors a class | PASS |  |
| schema-drift-minimal | query:regex: replace folds suffix classes before grouping | PASS |  |
| schema-drift-minimal | query:bi metabase: month grain through convert_tz | PASS |  |
| schema-drift-minimal | query:bi metabase: iso week bucketing | PASS |  |
| schema-drift-minimal | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| schema-drift-minimal | query:bi metabase: previous-period revenue window | PASS |  |
| schema-drift-minimal | query:bi superset: week-start grain with a rolling average | PASS |  |
| schema-drift-minimal | query:bi superset: running total over grouped revenue | PASS |  |
| schema-drift-minimal | query:bi superset: lag and lead against a named window | PASS |  |
| schema-drift-minimal | query:bi superset: quartile counts from ntile | PASS |  |
| schema-drift-minimal | query:bi superset: first and last value over an unbounded frame | PASS |  |
| schema-drift-minimal | query:bi superset: compound interval grains | PASS |  |
| schema-drift-minimal | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| schema-drift-minimal | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| schema-drift-minimal | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| schema-drift-minimal | query:bi looker: the grouped primary key determines the row | PASS |  |
| schema-drift-minimal | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| schema-drift-minimal | query:bi tableau: explicit cast ladder | PASS |  |
| schema-drift-minimal | query:bi tableau: the stddev and variance family | PASS |  |
| schema-drift-minimal | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| schema-drift-minimal | query:bi shared: substring_index dimension cleanup | PASS |  |
| schema-drift-minimal | query:bi shared: json validity and typed path filter | PASS |  |
| schema-drift-minimal | query:bi shared: contains_path over several paths at once | PASS |  |
| schema-drift-minimal | query:bi shared: maketime from extracted parts | PASS |  |
| schema-drift-minimal | query:bi shared: extract year_month grouping | PASS |  |
| schema-drift-minimal | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| schema-drift-minimal | query:staff: three-level management chain with an inactive tail | PASS |  |
| schema-drift-minimal | query:staff: active split with id extremes | PASS |  |
| schema-drift-minimal | query:counters: full unsigned ladder readback | PASS |  |
| schema-drift-minimal | query:counters: greatest and least across widths | PASS |  |
| schema-drift-minimal | query:dim: enum status split | PASS |  |
| schema-drift-minimal | query:dim: pattern filter across collated columns | PASS |  |
| schema-drift-minimal | query:person: anti-join finds owners without facts | PASS |  |
| schema-drift-minimal | query:person: created-fact counts through a scalar subquery | PASS |  |
| schema-drift-minimal | query:event: lag over per-dimension timelines | PASS |  |
| schema-drift-minimal | query:event: daily grain per dimension code | PASS |  |
| schema-drift-minimal | query:order_items: product rollup without the orders table | PASS |  |
| schema-drift-minimal | query:shipments: carrier value through the items bridge | PASS |  |
| schema-drift-minimal | query:json: distinct case variants survive a derived table | PASS |  |
| schema-drift-minimal | query:storefront: monthly reviewed and expected per seller | PASS |  |
| schema-drift-minimal | query:storefront: the per-sale rows under the report | PASS |  |
| schema-drift-minimal | query:storefront: rows, matches and rating sum per sale | PASS |  |
| schema-drift-minimal | query:storefront: the same membership written as EXISTS | PASS |  |
| schema-drift-minimal | query:storefront: membership under a RIGHT JOIN | PASS |  |
| schema-drift-minimal | query:storefront: membership keyed on shopper and locale | PASS |  |
| schema-drift-minimal | query:storefront: locale membership across case variants | PASS |  |
| schema-drift-minimal | query:storefront: shopper and staff reviews side by side | PASS |  |
| schema-drift-minimal | query:storefront: membership correlated through the storefront alias | PASS |  |
| schema-drift-minimal | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| schema-drift-minimal | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| schema-drift-minimal | query:storefront: membership across a storefront range | PASS |  |
| schema-drift-minimal | query:storefront: membership from a grouped, joined list | PASS |  |
| schema-drift-minimal | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| schema-drift-minimal | query:where: a DATE column against a datetime literal with a time | PASS |  |
| schema-drift-minimal | query:where: a DATE range ending on a leap day | PASS |  |
| schema-drift-minimal | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| schema-drift-minimal | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| schema-drift-minimal | query:where: DATE() of a TIMESTAMP | PASS |  |
| schema-drift-minimal | query:where: a DATE column against computed text at midnight | PASS |  |
| schema-drift-minimal | query:where: a DATE column against computed text with a time | PASS |  |
| schema-drift-minimal | query:where: a DATE column equal to computed text with a time | PASS |  |
| schema-drift-minimal | query:where: a DATE column in a computed list | PASS |  |
| schema-drift-minimal | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| schema-drift-minimal | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| schema-drift-minimal | query:where: a TIMESTAMP within a computed month | PASS |  |
| schema-drift-minimal | query:where: DATETIME(6) between computed bounds | PASS |  |
| schema-drift-minimal | query:where: DATETIME(6) against a fractional literal | PASS |  |
| schema-drift-minimal | query:where: DECIMAL against a string literal | PASS |  |
| schema-drift-minimal | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| schema-drift-minimal | query:where: NOT IN with a NULL in the list | PASS |  |
| schema-drift-minimal | query:where: null-safe equality on a nullable column | PASS |  |
| schema-drift-minimal | query:where: a filter on a virtual generated column | PASS |  |
| schema-drift-minimal | query:where: SET membership by FIND_IN_SET | PASS |  |
| schema-drift-minimal | query:where: SET equality to a member list | PASS |  |
| schema-drift-minimal | query:where: VARBINARY equality to a hex literal | PASS |  |
| schema-drift-minimal | query:where: JSON path comparisons | PASS |  |
| schema-drift-minimal | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| schema-drift-minimal | query:where: OR with a NULL-testing branch | PASS |  |
| schema-drift-minimal | query:where: row constructor IN | PASS |  |
| schema-drift-minimal | query:where: ALL over a subquery | PASS |  |
| schema-drift-minimal | query:where: an unsigned column against a negative literal | PASS |  |
| schema-drift-minimal | query:where: a string number against an integer column | PASS |  |
| schema-drift-minimal | query:where: a general_ci column under PAD SPACE | PASS |  |
| schema-drift-minimal | query:left join counts over the unpaired row | PASS |  |
| schema-drift-minimal | query:grouped left join counts over the unpaired row | PASS |  |
| schema-drift-minimal | query:row compared with an aggregating subquery | PASS |  |
| schema-drift-minimal | query:row compared with an aggregating subquery over no rows | PASS |  |
| schema-drift-minimal | query:row compared with a correlated aggregating subquery | PASS |  |
| schema-drift-minimal | query:the session database beside a table | PASS |  |
| schema-drift-minimal | query:calls by either side: one contact | PASS |  |
| schema-drift-minimal | query:calls by either side: two contacts | PASS |  |
| schema-drift-minimal | query:calls by either side: a name in every spelling | PASS |  |
| schema-drift-minimal | query:calls by either side: a name with trailing spaces | PASS |  |
| schema-drift-minimal | query:calls by either side: a contact without a number | PASS |  |
| schema-drift-minimal | query:calls by either side: no such contact | PASS |  |
| schema-drift-minimal | query:calls by either side: neither contact | PASS |  |
| schema-drift-minimal | query:calls by either side: a number nobody called | PASS |  |
| schema-drift-minimal | query:calls by either side: text parameters | PASS |  |
| schema-drift-minimal | query:calls by either side: a NULL parameter | PASS |  |
| schema-drift-minimal | query:calls by either side: a number against text | PASS |  |
| schema-drift-minimal | query:calls by either side: lists on both sides | PASS |  |
| schema-drift-minimal | query:calls by either side: a third column of another collation | PASS |  |
| schema-drift-minimal | query:calls by either side: a third column of integers | PASS |  |
| schema-drift-minimal | query:calls by either side: or neither side known | PASS |  |
| schema-drift-minimal | query:calls by either side: a filter beside | PASS |  |
| schema-drift-minimal | query:calls by either side: the last few | PASS |  |
| schema-drift-minimal | query:calls by either side: the last by key | PASS |  |
| schema-drift-minimal | query:calls by either side: everyone else | PASS |  |
| schema-drift-minimal | query:calls by either side: as plain text | PASS |  |
| schema-drift-minimal | service:schema-drift-minimal:no table left service unexpectedly | PASS |  |
| schema-drift-unseen | converge:Dim | PASS |  |
| schema-drift-unseen | converge:Event | PASS |  |
| schema-drift-unseen | converge:Fact | PASS |  |
| schema-drift-unseen | converge:Person | PASS |  |
| schema-drift-unseen | converge:audit_log | PASS |  |
| schema-drift-unseen | converge:badges | PASS |  |
| schema-drift-unseen | converge:bookings | PASS |  |
| schema-drift-unseen | converge:bundle_products | PASS |  |
| schema-drift-unseen | converge:checkins | PASS |  |
| schema-drift-unseen | converge:counters | PASS |  |
| schema-drift-unseen | converge:customers | PASS |  |
| schema-drift-unseen | converge:documents | PASS |  |
| schema-drift-unseen | converge:flash_sales | PASS |  |
| schema-drift-unseen | converge:listing_entries | PASS |  |
| schema-drift-unseen | converge:listing_groups | PASS |  |
| schema-drift-unseen | converge:marketplaces | PASS |  |
| schema-drift-unseen | converge:order_items | PASS |  |
| schema-drift-unseen | converge:orders | PASS |  |
| schema-drift-unseen | converge:phone_calls | PASS |  |
| schema-drift-unseen | converge:phone_contacts | PASS |  |
| schema-drift-unseen | converge:product_reviews | PASS |  |
| schema-drift-unseen | converge:renamed_target | PASS |  |
| schema-drift-unseen | converge:sellers | PASS |  |
| schema-drift-unseen | converge:shipments | PASS |  |
| schema-drift-unseen | converge:staff | PASS |  |
| schema-drift-unseen | converge:storefront_followers | PASS |  |
| schema-drift-unseen | converge:storefronts | PASS |  |
| schema-drift-unseen | converge:information_schema.columns | PASS |  |
| schema-drift-unseen | query:composite: one first part, ordered by the second | PASS |  |
| schema-drift-unseen | query:composite: grouped by the first part | PASS |  |
| schema-drift-unseen | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| schema-drift-unseen | query:composite: a range on the first part with a filter on the second | PASS |  |
| schema-drift-unseen | query:composite: descending key order with a limit | PASS |  |
| schema-drift-unseen | query:composite: nulls in a non-key column under the key order | PASS |  |
| schema-drift-unseen | query:composite: text-led key, one tenant and a user range | PASS |  |
| schema-drift-unseen | query:composite: text-led key grouped by its first part | PASS |  |
| schema-drift-unseen | query:composite: join on two columns across both composite tables | PASS |  |
| schema-drift-unseen | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| schema-drift-unseen | query:conformance: mixed-collation double grouping | PASS |  |
| schema-drift-unseen | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| schema-drift-unseen | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| schema-drift-unseen | query:conformance: case-variant code grouping | PASS |  |
| schema-drift-unseen | query:conformance: anti-join finds the event-less dimension | PASS |  |
| schema-drift-unseen | query:conformance: nullable join key NULL-extends | PASS |  |
| schema-drift-unseen | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| schema-drift-unseen | query:conformance: date bucketing over the fact table | PASS |  |
| schema-drift-unseen | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| schema-drift-unseen | query:point lookup by key | PASS |  |
| schema-drift-unseen | query:range scan with compound predicate | PASS |  |
| schema-drift-unseen | query:inner join with aggregation | PASS |  |
| schema-drift-unseen | query:join with a residual comparison between both inputs | PASS |  |
| schema-drift-unseen | query:left join keeps rows whose only matches fail the residual | PASS |  |
| schema-drift-unseen | query:residual comparison through coalesce on a nullable column | PASS |  |
| schema-drift-unseen | query:created-by and updated-by resolve through separate aliases | PASS |  |
| schema-drift-unseen | query:alias pair with the join order reversed | PASS |  |
| schema-drift-unseen | query:four aliases of one table joined in a chain | PASS |  |
| schema-drift-unseen | query:self-join with a single-side predicate in the ON clause | PASS |  |
| schema-drift-unseen | query:self-join manager chain preserves the roots | PASS |  |
| schema-drift-unseen | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| schema-drift-unseen | query:aliases stay distinct when the empty side joins first | PASS |  |
| schema-drift-unseen | query:left join preserves unmatched rows | PASS |  |
| schema-drift-unseen | query:right join preserves unmatched rows | PASS |  |
| schema-drift-unseen | query:three-way join through items | PASS |  |
| schema-drift-unseen | query:union all across sources | PASS |  |
| schema-drift-unseen | query:intersect customer identifiers | PASS |  |
| schema-drift-unseen | query:except customer identifiers | PASS |  |
| schema-drift-unseen | query:order by an expression over an aggregate | PASS |  |
| schema-drift-unseen | query:order by a tree over several aggregates | PASS |  |
| schema-drift-unseen | query:order by an aggregate absent from the select list | PASS |  |
| schema-drift-unseen | query:group by with having | PASS |  |
| schema-drift-unseen | query:conditional decimal sum keeps the fraction | PASS |  |
| schema-drift-unseen | query:distinct count and min max | PASS |  |
| schema-drift-unseen | query:uncorrelated in-subquery | PASS |  |
| schema-drift-unseen | query:correlated exists with inner predicate | PASS |  |
| schema-drift-unseen | query:correlated scalar aggregate | PASS |  |
| schema-drift-unseen | query:correlated scalar unique lookup | PASS |  |
| schema-drift-unseen | query:scalar subquery threshold | PASS |  |
| schema-drift-unseen | query:non-recursive cte | PASS |  |
| schema-drift-unseen | query:bounded recursive cte | PASS |  |
| schema-drift-unseen | query:date bucketing | PASS |  |
| schema-drift-unseen | query:string functions and like | PASS |  |
| schema-drift-unseen | query:looker symmetric key helpers | PASS |  |
| schema-drift-unseen | query:json constructor preserves json versus text | PASS |  |
| schema-drift-unseen | query:json aggregate embeds documents | PASS |  |
| schema-drift-unseen | query:regular expression read transforms | PASS |  |
| schema-drift-unseen | query:case expression buckets | PASS |  |
| schema-drift-unseen | query:null handling | PASS |  |
| schema-drift-unseen | query:coalesce and ifnull | PASS |  |
| schema-drift-unseen | query:enum and set filters | PASS |  |
| schema-drift-unseen | query:unsigned boundary readback | PASS |  |
| schema-drift-unseen | query:json: a stored document reads back as the text the source stores | PASS |  |
| schema-drift-unseen | query:derived table | PASS |  |
| schema-drift-unseen | query:group_concat single expression | PASS |  |
| schema-drift-unseen | query:window ranking per group | PASS |  |
| schema-drift-unseen | query:window share of total over grouped output | PASS |  |
| schema-drift-unseen | query:window running total | PASS |  |
| schema-drift-unseen | query:decimal column average beyond simple sum | PASS |  |
| schema-drift-unseen | query:computed decimal rounds negative digits half away from zero | PASS |  |
| schema-drift-unseen | query:json extract filter on customer meta | PASS |  |
| schema-drift-unseen | query:fan-out join group concat line products | PASS |  |
| schema-drift-unseen | query:outer join customers without recent orders | PASS |  |
| schema-drift-unseen | query:set op union distinct tiers and statuses | PASS |  |
| schema-drift-unseen | query:temporal convert and date_format grain | PASS |  |
| schema-drift-unseen | query:correlated not exists open orders | PASS |  |
| schema-drift-unseen | query:window lag payment-shaped totals | PASS |  |
| schema-drift-unseen | query:multi-key join items to orders | PASS |  |
| schema-drift-unseen | query:between and null-safe coalesce on balance | PASS |  |
| schema-drift-unseen | query:intersect all-style customer buyers | PASS |  |
| schema-drift-unseen | query:derived table status revenue share | PASS |  |
| schema-drift-unseen | query:general_ci: equality folds ASCII case | PASS |  |
| schema-drift-unseen | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| schema-drift-unseen | query:unicode_ci: equality folds case and accents | PASS |  |
| schema-drift-unseen | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| schema-drift-unseen | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| schema-drift-unseen | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| schema-drift-unseen | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| schema-drift-unseen | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| schema-drift-unseen | query:unicode_ci: joining on a collated column | PASS |  |
| schema-drift-unseen | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| schema-drift-unseen | query:unicode_ci: extremes follow the collation | PASS |  |
| schema-drift-unseen | query:unicode_ci: IN membership uses the collation | PASS |  |
| schema-drift-unseen | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| schema-drift-unseen | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| schema-drift-unseen | query:general_ci: every supplementary character compares equal | PASS |  |
| schema-drift-unseen | query:general_ci: grouping partitions by collated equality | PASS |  |
| schema-drift-unseen | query:general_ci: ordering follows the collation, not code points | PASS |  |
| schema-drift-unseen | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| schema-drift-unseen | query:general_ci: joining on a collated column | PASS |  |
| schema-drift-unseen | query:general_ci: representative spelling of a collated group | PASS |  |
| schema-drift-unseen | query:general_ci: mixing collations across separate comparisons | PASS |  |
| schema-drift-unseen | query:enum: order by ascends by declared ordinal | PASS |  |
| schema-drift-unseen | query:enum: order by descends by declared ordinal | PASS |  |
| schema-drift-unseen | query:enum: min and max compare as strings | PASS |  |
| schema-drift-unseen | query:enum: a greater-than range compares as strings | PASS |  |
| schema-drift-unseen | query:enum: a less-than range compares as strings | PASS |  |
| schema-drift-unseen | query:enum: between compares as strings | PASS |  |
| schema-drift-unseen | query:enum: distinct orders by ordinal | PASS |  |
| schema-drift-unseen | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| schema-drift-unseen | query:enum: a window order walks the ordinal | PASS |  |
| schema-drift-unseen | query:collation: mixed grouping answers with per-key folds | PASS |  |
| schema-drift-unseen | query:collation: distinct counts fold per column collation | PASS |  |
| schema-drift-unseen | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| schema-drift-unseen | query:set: order by walks the member bitmask | PASS |  |
| schema-drift-unseen | query:set: grouping orders groups by bitmask | PASS |  |
| schema-drift-unseen | query:enum: the empty member groups by its ordinal | PASS |  |
| schema-drift-unseen | query:enum: the empty member sorts by its ordinal | PASS |  |
| schema-drift-unseen | query:enum: the empty member is selectable by text | PASS |  |
| schema-drift-unseen | query:geometry: hex round-trips the internal format | PASS |  |
| schema-drift-unseen | query:geometry: byte length includes the srid prefix | PASS |  |
| schema-drift-unseen | query:geometry: null routes filter and count | PASS |  |
| schema-drift-unseen | query:geometry: spatial functions read replicated geometry | PASS |  |
| schema-drift-unseen | query:geometry: spatial predicates filter replicated rows | PASS |  |
| schema-drift-unseen | query:set: find_in_set filters by membership | PASS |  |
| schema-drift-unseen | query:set: equality is literal, not member-normalized | PASS |  |
| schema-drift-unseen | query:set: distinct values walk the bitmask including empty | PASS |  |
| schema-drift-unseen | query:set: grouped counts order by bitmask not text | PASS |  |
| schema-drift-unseen | query:set: a range predicate compares the bitmask | PASS |  |
| schema-drift-unseen | query:star: fact with dimension and two audit persons | PASS |  |
| schema-drift-unseen | query:star: five-alias chain fans out through events | PASS |  |
| schema-drift-unseen | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| schema-drift-unseen | query:star: five tables bridge the shop and the star | PASS |  |
| schema-drift-unseen | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| schema-drift-unseen | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| schema-drift-unseen | query:json: length and keys survive null documents | PASS |  |
| schema-drift-unseen | query:json: contains_path filters the documented rows | PASS |  |
| schema-drift-unseen | query:json: json_value reads a scalar with sql semantics | PASS |  |
| schema-drift-unseen | query:json: object construction embeds an extracted scalar | PASS |  |
| schema-drift-unseen | query:json: search locates a literal value | PASS |  |
| schema-drift-unseen | query:json: grouping by an extracted scalar | PASS |  |
| schema-drift-unseen | query:json: merge_patch overlays and reads back | PASS |  |
| schema-drift-unseen | query:temporal: quarter, weekday and name grains agree | PASS |  |
| schema-drift-unseen | query:temporal: month-end bucketing via last_day | PASS |  |
| schema-drift-unseen | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| schema-drift-unseen | query:temporal: datetime range keeps the year window | PASS |  |
| schema-drift-unseen | query:temporal: date_sub bound in the predicate | PASS |  |
| schema-drift-unseen | query:temporal: year-month split grouping | PASS |  |
| schema-drift-unseen | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| schema-drift-unseen | query:regex: substr extracts the mail domain | PASS |  |
| schema-drift-unseen | query:regex: the REGEXP operator anchors a class | PASS |  |
| schema-drift-unseen | query:regex: replace folds suffix classes before grouping | PASS |  |
| schema-drift-unseen | query:bi metabase: month grain through convert_tz | PASS |  |
| schema-drift-unseen | query:bi metabase: iso week bucketing | PASS |  |
| schema-drift-unseen | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| schema-drift-unseen | query:bi metabase: previous-period revenue window | PASS |  |
| schema-drift-unseen | query:bi superset: week-start grain with a rolling average | PASS |  |
| schema-drift-unseen | query:bi superset: running total over grouped revenue | PASS |  |
| schema-drift-unseen | query:bi superset: lag and lead against a named window | PASS |  |
| schema-drift-unseen | query:bi superset: quartile counts from ntile | PASS |  |
| schema-drift-unseen | query:bi superset: first and last value over an unbounded frame | PASS |  |
| schema-drift-unseen | query:bi superset: compound interval grains | PASS |  |
| schema-drift-unseen | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| schema-drift-unseen | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| schema-drift-unseen | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| schema-drift-unseen | query:bi looker: the grouped primary key determines the row | PASS |  |
| schema-drift-unseen | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| schema-drift-unseen | query:bi tableau: explicit cast ladder | PASS |  |
| schema-drift-unseen | query:bi tableau: the stddev and variance family | PASS |  |
| schema-drift-unseen | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| schema-drift-unseen | query:bi shared: substring_index dimension cleanup | PASS |  |
| schema-drift-unseen | query:bi shared: json validity and typed path filter | PASS |  |
| schema-drift-unseen | query:bi shared: contains_path over several paths at once | PASS |  |
| schema-drift-unseen | query:bi shared: maketime from extracted parts | PASS |  |
| schema-drift-unseen | query:bi shared: extract year_month grouping | PASS |  |
| schema-drift-unseen | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| schema-drift-unseen | query:staff: three-level management chain with an inactive tail | PASS |  |
| schema-drift-unseen | query:staff: active split with id extremes | PASS |  |
| schema-drift-unseen | query:counters: full unsigned ladder readback | PASS |  |
| schema-drift-unseen | query:counters: greatest and least across widths | PASS |  |
| schema-drift-unseen | query:dim: enum status split | PASS |  |
| schema-drift-unseen | query:dim: pattern filter across collated columns | PASS |  |
| schema-drift-unseen | query:person: anti-join finds owners without facts | PASS |  |
| schema-drift-unseen | query:person: created-fact counts through a scalar subquery | PASS |  |
| schema-drift-unseen | query:event: lag over per-dimension timelines | PASS |  |
| schema-drift-unseen | query:event: daily grain per dimension code | PASS |  |
| schema-drift-unseen | query:order_items: product rollup without the orders table | PASS |  |
| schema-drift-unseen | query:shipments: carrier value through the items bridge | PASS |  |
| schema-drift-unseen | query:json: distinct case variants survive a derived table | PASS |  |
| schema-drift-unseen | query:storefront: monthly reviewed and expected per seller | PASS |  |
| schema-drift-unseen | query:storefront: the per-sale rows under the report | PASS |  |
| schema-drift-unseen | query:storefront: rows, matches and rating sum per sale | PASS |  |
| schema-drift-unseen | query:storefront: the same membership written as EXISTS | PASS |  |
| schema-drift-unseen | query:storefront: membership under a RIGHT JOIN | PASS |  |
| schema-drift-unseen | query:storefront: membership keyed on shopper and locale | PASS |  |
| schema-drift-unseen | query:storefront: locale membership across case variants | PASS |  |
| schema-drift-unseen | query:storefront: shopper and staff reviews side by side | PASS |  |
| schema-drift-unseen | query:storefront: membership correlated through the storefront alias | PASS |  |
| schema-drift-unseen | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| schema-drift-unseen | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| schema-drift-unseen | query:storefront: membership across a storefront range | PASS |  |
| schema-drift-unseen | query:storefront: membership from a grouped, joined list | PASS |  |
| schema-drift-unseen | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| schema-drift-unseen | query:where: a DATE column against a datetime literal with a time | PASS |  |
| schema-drift-unseen | query:where: a DATE range ending on a leap day | PASS |  |
| schema-drift-unseen | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| schema-drift-unseen | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| schema-drift-unseen | query:where: DATE() of a TIMESTAMP | PASS |  |
| schema-drift-unseen | query:where: a DATE column against computed text at midnight | PASS |  |
| schema-drift-unseen | query:where: a DATE column against computed text with a time | PASS |  |
| schema-drift-unseen | query:where: a DATE column equal to computed text with a time | PASS |  |
| schema-drift-unseen | query:where: a DATE column in a computed list | PASS |  |
| schema-drift-unseen | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| schema-drift-unseen | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| schema-drift-unseen | query:where: a TIMESTAMP within a computed month | PASS |  |
| schema-drift-unseen | query:where: DATETIME(6) between computed bounds | PASS |  |
| schema-drift-unseen | query:where: DATETIME(6) against a fractional literal | PASS |  |
| schema-drift-unseen | query:where: DECIMAL against a string literal | PASS |  |
| schema-drift-unseen | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| schema-drift-unseen | query:where: NOT IN with a NULL in the list | PASS |  |
| schema-drift-unseen | query:where: null-safe equality on a nullable column | PASS |  |
| schema-drift-unseen | query:where: a filter on a virtual generated column | PASS |  |
| schema-drift-unseen | query:where: SET membership by FIND_IN_SET | PASS |  |
| schema-drift-unseen | query:where: SET equality to a member list | PASS |  |
| schema-drift-unseen | query:where: VARBINARY equality to a hex literal | PASS |  |
| schema-drift-unseen | query:where: JSON path comparisons | PASS |  |
| schema-drift-unseen | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| schema-drift-unseen | query:where: OR with a NULL-testing branch | PASS |  |
| schema-drift-unseen | query:where: row constructor IN | PASS |  |
| schema-drift-unseen | query:where: ALL over a subquery | PASS |  |
| schema-drift-unseen | query:where: an unsigned column against a negative literal | PASS |  |
| schema-drift-unseen | query:where: a string number against an integer column | PASS |  |
| schema-drift-unseen | query:where: a general_ci column under PAD SPACE | PASS |  |
| schema-drift-unseen | query:left join counts over the unpaired row | PASS |  |
| schema-drift-unseen | query:grouped left join counts over the unpaired row | PASS |  |
| schema-drift-unseen | query:row compared with an aggregating subquery | PASS |  |
| schema-drift-unseen | query:row compared with an aggregating subquery over no rows | PASS |  |
| schema-drift-unseen | query:row compared with a correlated aggregating subquery | PASS |  |
| schema-drift-unseen | query:the session database beside a table | PASS |  |
| schema-drift-unseen | query:calls by either side: one contact | PASS |  |
| schema-drift-unseen | query:calls by either side: two contacts | PASS |  |
| schema-drift-unseen | query:calls by either side: a name in every spelling | PASS |  |
| schema-drift-unseen | query:calls by either side: a name with trailing spaces | PASS |  |
| schema-drift-unseen | query:calls by either side: a contact without a number | PASS |  |
| schema-drift-unseen | query:calls by either side: no such contact | PASS |  |
| schema-drift-unseen | query:calls by either side: neither contact | PASS |  |
| schema-drift-unseen | query:calls by either side: a number nobody called | PASS |  |
| schema-drift-unseen | query:calls by either side: text parameters | PASS |  |
| schema-drift-unseen | query:calls by either side: a NULL parameter | PASS |  |
| schema-drift-unseen | query:calls by either side: a number against text | PASS |  |
| schema-drift-unseen | query:calls by either side: lists on both sides | PASS |  |
| schema-drift-unseen | query:calls by either side: a third column of another collation | PASS |  |
| schema-drift-unseen | query:calls by either side: a third column of integers | PASS |  |
| schema-drift-unseen | query:calls by either side: or neither side known | PASS |  |
| schema-drift-unseen | query:calls by either side: a filter beside | PASS |  |
| schema-drift-unseen | query:calls by either side: the last few | PASS |  |
| schema-drift-unseen | query:calls by either side: the last by key | PASS |  |
| schema-drift-unseen | query:calls by either side: everyone else | PASS |  |
| schema-drift-unseen | query:calls by either side: as plain text | PASS |  |
| schema-drift-unseen | service:schema-drift-unseen:no table left service unexpectedly | PASS |  |
| churn-live | live:composite: one first part, ordered by the second | PASS |  |
| churn-live | live:composite: grouped by the first part | PASS |  |
| churn-live | live:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| churn-live | live:composite: a range on the first part with a filter on the second | PASS |  |
| churn-live | live:composite: descending key order with a limit | PASS |  |
| churn-live | live:composite: nulls in a non-key column under the key order | PASS |  |
| churn | converge:Dim | PASS |  |
| churn | converge:Event | PASS |  |
| churn | converge:Fact | PASS |  |
| churn | converge:Person | PASS |  |
| churn | converge:audit_log | PASS |  |
| churn | converge:badges | PASS |  |
| churn | converge:bookings | PASS |  |
| churn | converge:bundle_products | PASS |  |
| churn | converge:checkins | PASS |  |
| churn | converge:counters | PASS |  |
| churn | converge:customers | PASS |  |
| churn | converge:documents | PASS |  |
| churn | converge:flash_sales | PASS |  |
| churn | converge:listing_entries | PASS |  |
| churn | converge:listing_groups | PASS |  |
| churn | converge:marketplaces | PASS |  |
| churn | converge:order_items | PASS |  |
| churn | converge:orders | PASS |  |
| churn | converge:phone_calls | PASS |  |
| churn | converge:phone_contacts | PASS |  |
| churn | converge:product_reviews | PASS |  |
| churn | converge:renamed_target | PASS |  |
| churn | converge:sellers | PASS |  |
| churn | converge:shipments | PASS |  |
| churn | converge:staff | PASS |  |
| churn | converge:storefront_followers | PASS |  |
| churn | converge:storefronts | PASS |  |
| churn | converge:information_schema.columns | PASS |  |
| churn | query:composite: one first part, ordered by the second | PASS |  |
| churn | query:composite: grouped by the first part | PASS |  |
| churn | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| churn | query:composite: a range on the first part with a filter on the second | PASS |  |
| churn | query:composite: descending key order with a limit | PASS |  |
| churn | query:composite: nulls in a non-key column under the key order | PASS |  |
| churn | query:composite: text-led key, one tenant and a user range | PASS |  |
| churn | query:composite: text-led key grouped by its first part | PASS |  |
| churn | query:composite: join on two columns across both composite tables | PASS |  |
| churn | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| churn | query:conformance: mixed-collation double grouping | PASS |  |
| churn | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| churn | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| churn | query:conformance: case-variant code grouping | PASS |  |
| churn | query:conformance: anti-join finds the event-less dimension | PASS |  |
| churn | query:conformance: nullable join key NULL-extends | PASS |  |
| churn | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| churn | query:conformance: date bucketing over the fact table | PASS |  |
| churn | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| churn | query:point lookup by key | PASS |  |
| churn | query:range scan with compound predicate | PASS |  |
| churn | query:inner join with aggregation | PASS |  |
| churn | query:join with a residual comparison between both inputs | PASS |  |
| churn | query:left join keeps rows whose only matches fail the residual | PASS |  |
| churn | query:residual comparison through coalesce on a nullable column | PASS |  |
| churn | query:created-by and updated-by resolve through separate aliases | PASS |  |
| churn | query:alias pair with the join order reversed | PASS |  |
| churn | query:four aliases of one table joined in a chain | PASS |  |
| churn | query:self-join with a single-side predicate in the ON clause | PASS |  |
| churn | query:self-join manager chain preserves the roots | PASS |  |
| churn | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| churn | query:aliases stay distinct when the empty side joins first | PASS |  |
| churn | query:left join preserves unmatched rows | PASS |  |
| churn | query:right join preserves unmatched rows | PASS |  |
| churn | query:three-way join through items | PASS |  |
| churn | query:union all across sources | PASS |  |
| churn | query:intersect customer identifiers | PASS |  |
| churn | query:except customer identifiers | PASS |  |
| churn | query:order by an expression over an aggregate | PASS |  |
| churn | query:order by a tree over several aggregates | PASS |  |
| churn | query:order by an aggregate absent from the select list | PASS |  |
| churn | query:group by with having | PASS |  |
| churn | query:conditional decimal sum keeps the fraction | PASS |  |
| churn | query:distinct count and min max | PASS |  |
| churn | query:uncorrelated in-subquery | PASS |  |
| churn | query:correlated exists with inner predicate | PASS |  |
| churn | query:correlated scalar aggregate | PASS |  |
| churn | query:correlated scalar unique lookup | PASS |  |
| churn | query:scalar subquery threshold | PASS |  |
| churn | query:non-recursive cte | PASS |  |
| churn | query:bounded recursive cte | PASS |  |
| churn | query:date bucketing | PASS |  |
| churn | query:string functions and like | PASS |  |
| churn | query:looker symmetric key helpers | PASS |  |
| churn | query:json constructor preserves json versus text | PASS |  |
| churn | query:json aggregate embeds documents | PASS |  |
| churn | query:regular expression read transforms | PASS |  |
| churn | query:case expression buckets | PASS |  |
| churn | query:null handling | PASS |  |
| churn | query:coalesce and ifnull | PASS |  |
| churn | query:enum and set filters | PASS |  |
| churn | query:unsigned boundary readback | PASS |  |
| churn | query:json: a stored document reads back as the text the source stores | PASS |  |
| churn | query:derived table | PASS |  |
| churn | query:group_concat single expression | PASS |  |
| churn | query:window ranking per group | PASS |  |
| churn | query:window share of total over grouped output | PASS |  |
| churn | query:window running total | PASS |  |
| churn | query:decimal column average beyond simple sum | PASS |  |
| churn | query:computed decimal rounds negative digits half away from zero | PASS |  |
| churn | query:json extract filter on customer meta | PASS |  |
| churn | query:fan-out join group concat line products | PASS |  |
| churn | query:outer join customers without recent orders | PASS |  |
| churn | query:set op union distinct tiers and statuses | PASS |  |
| churn | query:temporal convert and date_format grain | PASS |  |
| churn | query:correlated not exists open orders | PASS |  |
| churn | query:window lag payment-shaped totals | PASS |  |
| churn | query:multi-key join items to orders | PASS |  |
| churn | query:between and null-safe coalesce on balance | PASS |  |
| churn | query:intersect all-style customer buyers | PASS |  |
| churn | query:derived table status revenue share | PASS |  |
| churn | query:general_ci: equality folds ASCII case | PASS |  |
| churn | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| churn | query:unicode_ci: equality folds case and accents | PASS |  |
| churn | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| churn | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| churn | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| churn | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| churn | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| churn | query:unicode_ci: joining on a collated column | PASS |  |
| churn | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| churn | query:unicode_ci: extremes follow the collation | PASS |  |
| churn | query:unicode_ci: IN membership uses the collation | PASS |  |
| churn | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| churn | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| churn | query:general_ci: every supplementary character compares equal | PASS |  |
| churn | query:general_ci: grouping partitions by collated equality | PASS |  |
| churn | query:general_ci: ordering follows the collation, not code points | PASS |  |
| churn | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| churn | query:general_ci: joining on a collated column | PASS |  |
| churn | query:general_ci: representative spelling of a collated group | PASS |  |
| churn | query:general_ci: mixing collations across separate comparisons | PASS |  |
| churn | query:enum: order by ascends by declared ordinal | PASS |  |
| churn | query:enum: order by descends by declared ordinal | PASS |  |
| churn | query:enum: min and max compare as strings | PASS |  |
| churn | query:enum: a greater-than range compares as strings | PASS |  |
| churn | query:enum: a less-than range compares as strings | PASS |  |
| churn | query:enum: between compares as strings | PASS |  |
| churn | query:enum: distinct orders by ordinal | PASS |  |
| churn | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| churn | query:enum: a window order walks the ordinal | PASS |  |
| churn | query:collation: mixed grouping answers with per-key folds | PASS |  |
| churn | query:collation: distinct counts fold per column collation | PASS |  |
| churn | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| churn | query:set: order by walks the member bitmask | PASS |  |
| churn | query:set: grouping orders groups by bitmask | PASS |  |
| churn | query:enum: the empty member groups by its ordinal | PASS |  |
| churn | query:enum: the empty member sorts by its ordinal | PASS |  |
| churn | query:enum: the empty member is selectable by text | PASS |  |
| churn | query:geometry: hex round-trips the internal format | PASS |  |
| churn | query:geometry: byte length includes the srid prefix | PASS |  |
| churn | query:geometry: null routes filter and count | PASS |  |
| churn | query:geometry: spatial functions read replicated geometry | PASS |  |
| churn | query:geometry: spatial predicates filter replicated rows | PASS |  |
| churn | query:set: find_in_set filters by membership | PASS |  |
| churn | query:set: equality is literal, not member-normalized | PASS |  |
| churn | query:set: distinct values walk the bitmask including empty | PASS |  |
| churn | query:set: grouped counts order by bitmask not text | PASS |  |
| churn | query:set: a range predicate compares the bitmask | PASS |  |
| churn | query:star: fact with dimension and two audit persons | PASS |  |
| churn | query:star: five-alias chain fans out through events | PASS |  |
| churn | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| churn | query:star: five tables bridge the shop and the star | PASS |  |
| churn | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| churn | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| churn | query:json: length and keys survive null documents | PASS |  |
| churn | query:json: contains_path filters the documented rows | PASS |  |
| churn | query:json: json_value reads a scalar with sql semantics | PASS |  |
| churn | query:json: object construction embeds an extracted scalar | PASS |  |
| churn | query:json: search locates a literal value | PASS |  |
| churn | query:json: grouping by an extracted scalar | PASS |  |
| churn | query:json: merge_patch overlays and reads back | PASS |  |
| churn | query:temporal: quarter, weekday and name grains agree | PASS |  |
| churn | query:temporal: month-end bucketing via last_day | PASS |  |
| churn | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| churn | query:temporal: datetime range keeps the year window | PASS |  |
| churn | query:temporal: date_sub bound in the predicate | PASS |  |
| churn | query:temporal: year-month split grouping | PASS |  |
| churn | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| churn | query:regex: substr extracts the mail domain | PASS |  |
| churn | query:regex: the REGEXP operator anchors a class | PASS |  |
| churn | query:regex: replace folds suffix classes before grouping | PASS |  |
| churn | query:bi metabase: month grain through convert_tz | PASS |  |
| churn | query:bi metabase: iso week bucketing | PASS |  |
| churn | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| churn | query:bi metabase: previous-period revenue window | PASS |  |
| churn | query:bi superset: week-start grain with a rolling average | PASS |  |
| churn | query:bi superset: running total over grouped revenue | PASS |  |
| churn | query:bi superset: lag and lead against a named window | PASS |  |
| churn | query:bi superset: quartile counts from ntile | PASS |  |
| churn | query:bi superset: first and last value over an unbounded frame | PASS |  |
| churn | query:bi superset: compound interval grains | PASS |  |
| churn | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| churn | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| churn | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| churn | query:bi looker: the grouped primary key determines the row | PASS |  |
| churn | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| churn | query:bi tableau: explicit cast ladder | PASS |  |
| churn | query:bi tableau: the stddev and variance family | PASS |  |
| churn | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| churn | query:bi shared: substring_index dimension cleanup | PASS |  |
| churn | query:bi shared: json validity and typed path filter | PASS |  |
| churn | query:bi shared: contains_path over several paths at once | PASS |  |
| churn | query:bi shared: maketime from extracted parts | PASS |  |
| churn | query:bi shared: extract year_month grouping | PASS |  |
| churn | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| churn | query:staff: three-level management chain with an inactive tail | PASS |  |
| churn | query:staff: active split with id extremes | PASS |  |
| churn | query:counters: full unsigned ladder readback | PASS |  |
| churn | query:counters: greatest and least across widths | PASS |  |
| churn | query:dim: enum status split | PASS |  |
| churn | query:dim: pattern filter across collated columns | PASS |  |
| churn | query:person: anti-join finds owners without facts | PASS |  |
| churn | query:person: created-fact counts through a scalar subquery | PASS |  |
| churn | query:event: lag over per-dimension timelines | PASS |  |
| churn | query:event: daily grain per dimension code | PASS |  |
| churn | query:order_items: product rollup without the orders table | PASS |  |
| churn | query:shipments: carrier value through the items bridge | PASS |  |
| churn | query:json: distinct case variants survive a derived table | PASS |  |
| churn | query:storefront: monthly reviewed and expected per seller | PASS |  |
| churn | query:storefront: the per-sale rows under the report | PASS |  |
| churn | query:storefront: rows, matches and rating sum per sale | PASS |  |
| churn | query:storefront: the same membership written as EXISTS | PASS |  |
| churn | query:storefront: membership under a RIGHT JOIN | PASS |  |
| churn | query:storefront: membership keyed on shopper and locale | PASS |  |
| churn | query:storefront: locale membership across case variants | PASS |  |
| churn | query:storefront: shopper and staff reviews side by side | PASS |  |
| churn | query:storefront: membership correlated through the storefront alias | PASS |  |
| churn | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| churn | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| churn | query:storefront: membership across a storefront range | PASS |  |
| churn | query:storefront: membership from a grouped, joined list | PASS |  |
| churn | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| churn | query:where: a DATE column against a datetime literal with a time | PASS |  |
| churn | query:where: a DATE range ending on a leap day | PASS |  |
| churn | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| churn | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| churn | query:where: DATE() of a TIMESTAMP | PASS |  |
| churn | query:where: a DATE column against computed text at midnight | PASS |  |
| churn | query:where: a DATE column against computed text with a time | PASS |  |
| churn | query:where: a DATE column equal to computed text with a time | PASS |  |
| churn | query:where: a DATE column in a computed list | PASS |  |
| churn | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| churn | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| churn | query:where: a TIMESTAMP within a computed month | PASS |  |
| churn | query:where: DATETIME(6) between computed bounds | PASS |  |
| churn | query:where: DATETIME(6) against a fractional literal | PASS |  |
| churn | query:where: DECIMAL against a string literal | PASS |  |
| churn | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| churn | query:where: NOT IN with a NULL in the list | PASS |  |
| churn | query:where: null-safe equality on a nullable column | PASS |  |
| churn | query:where: a filter on a virtual generated column | PASS |  |
| churn | query:where: SET membership by FIND_IN_SET | PASS |  |
| churn | query:where: SET equality to a member list | PASS |  |
| churn | query:where: VARBINARY equality to a hex literal | PASS |  |
| churn | query:where: JSON path comparisons | PASS |  |
| churn | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| churn | query:where: OR with a NULL-testing branch | PASS |  |
| churn | query:where: row constructor IN | PASS |  |
| churn | query:where: ALL over a subquery | PASS |  |
| churn | query:where: an unsigned column against a negative literal | PASS |  |
| churn | query:where: a string number against an integer column | PASS |  |
| churn | query:where: a general_ci column under PAD SPACE | PASS |  |
| churn | query:left join counts over the unpaired row | PASS |  |
| churn | query:grouped left join counts over the unpaired row | PASS |  |
| churn | query:row compared with an aggregating subquery | PASS |  |
| churn | query:row compared with an aggregating subquery over no rows | PASS |  |
| churn | query:row compared with a correlated aggregating subquery | PASS |  |
| churn | query:the session database beside a table | PASS |  |
| churn | query:calls by either side: one contact | PASS |  |
| churn | query:calls by either side: two contacts | PASS |  |
| churn | query:calls by either side: a name in every spelling | PASS |  |
| churn | query:calls by either side: a name with trailing spaces | PASS |  |
| churn | query:calls by either side: a contact without a number | PASS |  |
| churn | query:calls by either side: no such contact | PASS |  |
| churn | query:calls by either side: neither contact | PASS |  |
| churn | query:calls by either side: a number nobody called | PASS |  |
| churn | query:calls by either side: text parameters | PASS |  |
| churn | query:calls by either side: a NULL parameter | PASS |  |
| churn | query:calls by either side: a number against text | PASS |  |
| churn | query:calls by either side: lists on both sides | PASS |  |
| churn | query:calls by either side: a third column of another collation | PASS |  |
| churn | query:calls by either side: a third column of integers | PASS |  |
| churn | query:calls by either side: or neither side known | PASS |  |
| churn | query:calls by either side: a filter beside | PASS |  |
| churn | query:calls by either side: the last few | PASS |  |
| churn | query:calls by either side: the last by key | PASS |  |
| churn | query:calls by either side: everyone else | PASS |  |
| churn | query:calls by either side: as plain text | PASS |  |
| churn | service:churn:no table left service unexpectedly | PASS |  |
| contention | converge:Dim | PASS |  |
| contention | converge:Event | PASS |  |
| contention | converge:Fact | PASS |  |
| contention | converge:Person | PASS |  |
| contention | converge:audit_log | PASS |  |
| contention | converge:badges | PASS |  |
| contention | converge:bookings | PASS |  |
| contention | converge:bundle_products | PASS |  |
| contention | converge:checkins | PASS |  |
| contention | converge:counters | PASS |  |
| contention | converge:customers | PASS |  |
| contention | converge:documents | PASS |  |
| contention | converge:flash_sales | PASS |  |
| contention | converge:listing_entries | PASS |  |
| contention | converge:listing_groups | PASS |  |
| contention | converge:marketplaces | PASS |  |
| contention | converge:order_items | PASS |  |
| contention | converge:orders | PASS |  |
| contention | converge:phone_calls | PASS |  |
| contention | converge:phone_contacts | PASS |  |
| contention | converge:product_reviews | PASS |  |
| contention | converge:renamed_target | PASS |  |
| contention | converge:sellers | PASS |  |
| contention | converge:shipments | PASS |  |
| contention | converge:staff | PASS |  |
| contention | converge:storefront_followers | PASS |  |
| contention | converge:storefronts | PASS |  |
| contention | converge:information_schema.columns | PASS |  |
| contention | query:composite: one first part, ordered by the second | PASS |  |
| contention | query:composite: grouped by the first part | PASS |  |
| contention | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| contention | query:composite: a range on the first part with a filter on the second | PASS |  |
| contention | query:composite: descending key order with a limit | PASS |  |
| contention | query:composite: nulls in a non-key column under the key order | PASS |  |
| contention | query:composite: text-led key, one tenant and a user range | PASS |  |
| contention | query:composite: text-led key grouped by its first part | PASS |  |
| contention | query:composite: join on two columns across both composite tables | PASS |  |
| contention | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| contention | query:conformance: mixed-collation double grouping | PASS |  |
| contention | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| contention | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| contention | query:conformance: case-variant code grouping | PASS |  |
| contention | query:conformance: anti-join finds the event-less dimension | PASS |  |
| contention | query:conformance: nullable join key NULL-extends | PASS |  |
| contention | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| contention | query:conformance: date bucketing over the fact table | PASS |  |
| contention | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| contention | query:point lookup by key | PASS |  |
| contention | query:range scan with compound predicate | PASS |  |
| contention | query:inner join with aggregation | PASS |  |
| contention | query:join with a residual comparison between both inputs | PASS |  |
| contention | query:left join keeps rows whose only matches fail the residual | PASS |  |
| contention | query:residual comparison through coalesce on a nullable column | PASS |  |
| contention | query:created-by and updated-by resolve through separate aliases | PASS |  |
| contention | query:alias pair with the join order reversed | PASS |  |
| contention | query:four aliases of one table joined in a chain | PASS |  |
| contention | query:self-join with a single-side predicate in the ON clause | PASS |  |
| contention | query:self-join manager chain preserves the roots | PASS |  |
| contention | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| contention | query:aliases stay distinct when the empty side joins first | PASS |  |
| contention | query:left join preserves unmatched rows | PASS |  |
| contention | query:right join preserves unmatched rows | PASS |  |
| contention | query:three-way join through items | PASS |  |
| contention | query:union all across sources | PASS |  |
| contention | query:intersect customer identifiers | PASS |  |
| contention | query:except customer identifiers | PASS |  |
| contention | query:order by an expression over an aggregate | PASS |  |
| contention | query:order by a tree over several aggregates | PASS |  |
| contention | query:order by an aggregate absent from the select list | PASS |  |
| contention | query:group by with having | PASS |  |
| contention | query:conditional decimal sum keeps the fraction | PASS |  |
| contention | query:distinct count and min max | PASS |  |
| contention | query:uncorrelated in-subquery | PASS |  |
| contention | query:correlated exists with inner predicate | PASS |  |
| contention | query:correlated scalar aggregate | PASS |  |
| contention | query:correlated scalar unique lookup | PASS |  |
| contention | query:scalar subquery threshold | PASS |  |
| contention | query:non-recursive cte | PASS |  |
| contention | query:bounded recursive cte | PASS |  |
| contention | query:date bucketing | PASS |  |
| contention | query:string functions and like | PASS |  |
| contention | query:looker symmetric key helpers | PASS |  |
| contention | query:json constructor preserves json versus text | PASS |  |
| contention | query:json aggregate embeds documents | PASS |  |
| contention | query:regular expression read transforms | PASS |  |
| contention | query:case expression buckets | PASS |  |
| contention | query:null handling | PASS |  |
| contention | query:coalesce and ifnull | PASS |  |
| contention | query:enum and set filters | PASS |  |
| contention | query:unsigned boundary readback | PASS |  |
| contention | query:json: a stored document reads back as the text the source stores | PASS |  |
| contention | query:derived table | PASS |  |
| contention | query:group_concat single expression | PASS |  |
| contention | query:window ranking per group | PASS |  |
| contention | query:window share of total over grouped output | PASS |  |
| contention | query:window running total | PASS |  |
| contention | query:decimal column average beyond simple sum | PASS |  |
| contention | query:computed decimal rounds negative digits half away from zero | PASS |  |
| contention | query:json extract filter on customer meta | PASS |  |
| contention | query:fan-out join group concat line products | PASS |  |
| contention | query:outer join customers without recent orders | PASS |  |
| contention | query:set op union distinct tiers and statuses | PASS |  |
| contention | query:temporal convert and date_format grain | PASS |  |
| contention | query:correlated not exists open orders | PASS |  |
| contention | query:window lag payment-shaped totals | PASS |  |
| contention | query:multi-key join items to orders | PASS |  |
| contention | query:between and null-safe coalesce on balance | PASS |  |
| contention | query:intersect all-style customer buyers | PASS |  |
| contention | query:derived table status revenue share | PASS |  |
| contention | query:general_ci: equality folds ASCII case | PASS |  |
| contention | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| contention | query:unicode_ci: equality folds case and accents | PASS |  |
| contention | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| contention | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| contention | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| contention | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| contention | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| contention | query:unicode_ci: joining on a collated column | PASS |  |
| contention | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| contention | query:unicode_ci: extremes follow the collation | PASS |  |
| contention | query:unicode_ci: IN membership uses the collation | PASS |  |
| contention | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| contention | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| contention | query:general_ci: every supplementary character compares equal | PASS |  |
| contention | query:general_ci: grouping partitions by collated equality | PASS |  |
| contention | query:general_ci: ordering follows the collation, not code points | PASS |  |
| contention | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| contention | query:general_ci: joining on a collated column | PASS |  |
| contention | query:general_ci: representative spelling of a collated group | PASS |  |
| contention | query:general_ci: mixing collations across separate comparisons | PASS |  |
| contention | query:enum: order by ascends by declared ordinal | PASS |  |
| contention | query:enum: order by descends by declared ordinal | PASS |  |
| contention | query:enum: min and max compare as strings | PASS |  |
| contention | query:enum: a greater-than range compares as strings | PASS |  |
| contention | query:enum: a less-than range compares as strings | PASS |  |
| contention | query:enum: between compares as strings | PASS |  |
| contention | query:enum: distinct orders by ordinal | PASS |  |
| contention | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| contention | query:enum: a window order walks the ordinal | PASS |  |
| contention | query:collation: mixed grouping answers with per-key folds | PASS |  |
| contention | query:collation: distinct counts fold per column collation | PASS |  |
| contention | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| contention | query:set: order by walks the member bitmask | PASS |  |
| contention | query:set: grouping orders groups by bitmask | PASS |  |
| contention | query:enum: the empty member groups by its ordinal | PASS |  |
| contention | query:enum: the empty member sorts by its ordinal | PASS |  |
| contention | query:enum: the empty member is selectable by text | PASS |  |
| contention | query:geometry: hex round-trips the internal format | PASS |  |
| contention | query:geometry: byte length includes the srid prefix | PASS |  |
| contention | query:geometry: null routes filter and count | PASS |  |
| contention | query:geometry: spatial functions read replicated geometry | PASS |  |
| contention | query:geometry: spatial predicates filter replicated rows | PASS |  |
| contention | query:set: find_in_set filters by membership | PASS |  |
| contention | query:set: equality is literal, not member-normalized | PASS |  |
| contention | query:set: distinct values walk the bitmask including empty | PASS |  |
| contention | query:set: grouped counts order by bitmask not text | PASS |  |
| contention | query:set: a range predicate compares the bitmask | PASS |  |
| contention | query:star: fact with dimension and two audit persons | PASS |  |
| contention | query:star: five-alias chain fans out through events | PASS |  |
| contention | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| contention | query:star: five tables bridge the shop and the star | PASS |  |
| contention | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| contention | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| contention | query:json: length and keys survive null documents | PASS |  |
| contention | query:json: contains_path filters the documented rows | PASS |  |
| contention | query:json: json_value reads a scalar with sql semantics | PASS |  |
| contention | query:json: object construction embeds an extracted scalar | PASS |  |
| contention | query:json: search locates a literal value | PASS |  |
| contention | query:json: grouping by an extracted scalar | PASS |  |
| contention | query:json: merge_patch overlays and reads back | PASS |  |
| contention | query:temporal: quarter, weekday and name grains agree | PASS |  |
| contention | query:temporal: month-end bucketing via last_day | PASS |  |
| contention | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| contention | query:temporal: datetime range keeps the year window | PASS |  |
| contention | query:temporal: date_sub bound in the predicate | PASS |  |
| contention | query:temporal: year-month split grouping | PASS |  |
| contention | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| contention | query:regex: substr extracts the mail domain | PASS |  |
| contention | query:regex: the REGEXP operator anchors a class | PASS |  |
| contention | query:regex: replace folds suffix classes before grouping | PASS |  |
| contention | query:bi metabase: month grain through convert_tz | PASS |  |
| contention | query:bi metabase: iso week bucketing | PASS |  |
| contention | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| contention | query:bi metabase: previous-period revenue window | PASS |  |
| contention | query:bi superset: week-start grain with a rolling average | PASS |  |
| contention | query:bi superset: running total over grouped revenue | PASS |  |
| contention | query:bi superset: lag and lead against a named window | PASS |  |
| contention | query:bi superset: quartile counts from ntile | PASS |  |
| contention | query:bi superset: first and last value over an unbounded frame | PASS |  |
| contention | query:bi superset: compound interval grains | PASS |  |
| contention | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| contention | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| contention | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| contention | query:bi looker: the grouped primary key determines the row | PASS |  |
| contention | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| contention | query:bi tableau: explicit cast ladder | PASS |  |
| contention | query:bi tableau: the stddev and variance family | PASS |  |
| contention | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| contention | query:bi shared: substring_index dimension cleanup | PASS |  |
| contention | query:bi shared: json validity and typed path filter | PASS |  |
| contention | query:bi shared: contains_path over several paths at once | PASS |  |
| contention | query:bi shared: maketime from extracted parts | PASS |  |
| contention | query:bi shared: extract year_month grouping | PASS |  |
| contention | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| contention | query:staff: three-level management chain with an inactive tail | PASS |  |
| contention | query:staff: active split with id extremes | PASS |  |
| contention | query:counters: full unsigned ladder readback | PASS |  |
| contention | query:counters: greatest and least across widths | PASS |  |
| contention | query:dim: enum status split | PASS |  |
| contention | query:dim: pattern filter across collated columns | PASS |  |
| contention | query:person: anti-join finds owners without facts | PASS |  |
| contention | query:person: created-fact counts through a scalar subquery | PASS |  |
| contention | query:event: lag over per-dimension timelines | PASS |  |
| contention | query:event: daily grain per dimension code | PASS |  |
| contention | query:order_items: product rollup without the orders table | PASS |  |
| contention | query:shipments: carrier value through the items bridge | PASS |  |
| contention | query:json: distinct case variants survive a derived table | PASS |  |
| contention | query:storefront: monthly reviewed and expected per seller | PASS |  |
| contention | query:storefront: the per-sale rows under the report | PASS |  |
| contention | query:storefront: rows, matches and rating sum per sale | PASS |  |
| contention | query:storefront: the same membership written as EXISTS | PASS |  |
| contention | query:storefront: membership under a RIGHT JOIN | PASS |  |
| contention | query:storefront: membership keyed on shopper and locale | PASS |  |
| contention | query:storefront: locale membership across case variants | PASS |  |
| contention | query:storefront: shopper and staff reviews side by side | PASS |  |
| contention | query:storefront: membership correlated through the storefront alias | PASS |  |
| contention | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| contention | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| contention | query:storefront: membership across a storefront range | PASS |  |
| contention | query:storefront: membership from a grouped, joined list | PASS |  |
| contention | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| contention | query:where: a DATE column against a datetime literal with a time | PASS |  |
| contention | query:where: a DATE range ending on a leap day | PASS |  |
| contention | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| contention | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| contention | query:where: DATE() of a TIMESTAMP | PASS |  |
| contention | query:where: a DATE column against computed text at midnight | PASS |  |
| contention | query:where: a DATE column against computed text with a time | PASS |  |
| contention | query:where: a DATE column equal to computed text with a time | PASS |  |
| contention | query:where: a DATE column in a computed list | PASS |  |
| contention | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| contention | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| contention | query:where: a TIMESTAMP within a computed month | PASS |  |
| contention | query:where: DATETIME(6) between computed bounds | PASS |  |
| contention | query:where: DATETIME(6) against a fractional literal | PASS |  |
| contention | query:where: DECIMAL against a string literal | PASS |  |
| contention | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| contention | query:where: NOT IN with a NULL in the list | PASS |  |
| contention | query:where: null-safe equality on a nullable column | PASS |  |
| contention | query:where: a filter on a virtual generated column | PASS |  |
| contention | query:where: SET membership by FIND_IN_SET | PASS |  |
| contention | query:where: SET equality to a member list | PASS |  |
| contention | query:where: VARBINARY equality to a hex literal | PASS |  |
| contention | query:where: JSON path comparisons | PASS |  |
| contention | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| contention | query:where: OR with a NULL-testing branch | PASS |  |
| contention | query:where: row constructor IN | PASS |  |
| contention | query:where: ALL over a subquery | PASS |  |
| contention | query:where: an unsigned column against a negative literal | PASS |  |
| contention | query:where: a string number against an integer column | PASS |  |
| contention | query:where: a general_ci column under PAD SPACE | PASS |  |
| contention | query:left join counts over the unpaired row | PASS |  |
| contention | query:grouped left join counts over the unpaired row | PASS |  |
| contention | query:row compared with an aggregating subquery | PASS |  |
| contention | query:row compared with an aggregating subquery over no rows | PASS |  |
| contention | query:row compared with a correlated aggregating subquery | PASS |  |
| contention | query:the session database beside a table | PASS |  |
| contention | query:calls by either side: one contact | PASS |  |
| contention | query:calls by either side: two contacts | PASS |  |
| contention | query:calls by either side: a name in every spelling | PASS |  |
| contention | query:calls by either side: a name with trailing spaces | PASS |  |
| contention | query:calls by either side: a contact without a number | PASS |  |
| contention | query:calls by either side: no such contact | PASS |  |
| contention | query:calls by either side: neither contact | PASS |  |
| contention | query:calls by either side: a number nobody called | PASS |  |
| contention | query:calls by either side: text parameters | PASS |  |
| contention | query:calls by either side: a NULL parameter | PASS |  |
| contention | query:calls by either side: a number against text | PASS |  |
| contention | query:calls by either side: lists on both sides | PASS |  |
| contention | query:calls by either side: a third column of another collation | PASS |  |
| contention | query:calls by either side: a third column of integers | PASS |  |
| contention | query:calls by either side: or neither side known | PASS |  |
| contention | query:calls by either side: a filter beside | PASS |  |
| contention | query:calls by either side: the last few | PASS |  |
| contention | query:calls by either side: the last by key | PASS |  |
| contention | query:calls by either side: everyone else | PASS |  |
| contention | query:calls by either side: as plain text | PASS |  |
| contention | service:contention:no table left service unexpectedly | PASS |  |
| execution-budget | hint:interrupts a runaway join | PASS |  |
| execution-budget | hint:interrupts promptly | PASS |  |
| execution-budget | hint:a generous budget runs to completion | PASS |  |
| execution-budget | hint:cannot loosen the session ceiling | PASS |  |
| execution-budget | hint:an unimplemented hint rejects | PASS |  |
| execution-budget | converge:Dim | PASS |  |
| execution-budget | converge:Event | PASS |  |
| execution-budget | converge:Fact | PASS |  |
| execution-budget | converge:Person | PASS |  |
| execution-budget | converge:audit_log | PASS |  |
| execution-budget | converge:badges | PASS |  |
| execution-budget | converge:bookings | PASS |  |
| execution-budget | converge:bundle_products | PASS |  |
| execution-budget | converge:checkins | PASS |  |
| execution-budget | converge:counters | PASS |  |
| execution-budget | converge:customers | PASS |  |
| execution-budget | converge:documents | PASS |  |
| execution-budget | converge:flash_sales | PASS |  |
| execution-budget | converge:listing_entries | PASS |  |
| execution-budget | converge:listing_groups | PASS |  |
| execution-budget | converge:marketplaces | PASS |  |
| execution-budget | converge:order_items | PASS |  |
| execution-budget | converge:orders | PASS |  |
| execution-budget | converge:phone_calls | PASS |  |
| execution-budget | converge:phone_contacts | PASS |  |
| execution-budget | converge:product_reviews | PASS |  |
| execution-budget | converge:renamed_target | PASS |  |
| execution-budget | converge:sellers | PASS |  |
| execution-budget | converge:shipments | PASS |  |
| execution-budget | converge:staff | PASS |  |
| execution-budget | converge:storefront_followers | PASS |  |
| execution-budget | converge:storefronts | PASS |  |
| execution-budget | converge:information_schema.columns | PASS |  |
| execution-budget | query:composite: one first part, ordered by the second | PASS |  |
| execution-budget | query:composite: grouped by the first part | PASS |  |
| execution-budget | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| execution-budget | query:composite: a range on the first part with a filter on the second | PASS |  |
| execution-budget | query:composite: descending key order with a limit | PASS |  |
| execution-budget | query:composite: nulls in a non-key column under the key order | PASS |  |
| execution-budget | query:composite: text-led key, one tenant and a user range | PASS |  |
| execution-budget | query:composite: text-led key grouped by its first part | PASS |  |
| execution-budget | query:composite: join on two columns across both composite tables | PASS |  |
| execution-budget | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| execution-budget | query:conformance: mixed-collation double grouping | PASS |  |
| execution-budget | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| execution-budget | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| execution-budget | query:conformance: case-variant code grouping | PASS |  |
| execution-budget | query:conformance: anti-join finds the event-less dimension | PASS |  |
| execution-budget | query:conformance: nullable join key NULL-extends | PASS |  |
| execution-budget | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| execution-budget | query:conformance: date bucketing over the fact table | PASS |  |
| execution-budget | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| execution-budget | query:point lookup by key | PASS |  |
| execution-budget | query:range scan with compound predicate | PASS |  |
| execution-budget | query:inner join with aggregation | PASS |  |
| execution-budget | query:join with a residual comparison between both inputs | PASS |  |
| execution-budget | query:left join keeps rows whose only matches fail the residual | PASS |  |
| execution-budget | query:residual comparison through coalesce on a nullable column | PASS |  |
| execution-budget | query:created-by and updated-by resolve through separate aliases | PASS |  |
| execution-budget | query:alias pair with the join order reversed | PASS |  |
| execution-budget | query:four aliases of one table joined in a chain | PASS |  |
| execution-budget | query:self-join with a single-side predicate in the ON clause | PASS |  |
| execution-budget | query:self-join manager chain preserves the roots | PASS |  |
| execution-budget | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| execution-budget | query:aliases stay distinct when the empty side joins first | PASS |  |
| execution-budget | query:left join preserves unmatched rows | PASS |  |
| execution-budget | query:right join preserves unmatched rows | PASS |  |
| execution-budget | query:three-way join through items | PASS |  |
| execution-budget | query:union all across sources | PASS |  |
| execution-budget | query:intersect customer identifiers | PASS |  |
| execution-budget | query:except customer identifiers | PASS |  |
| execution-budget | query:order by an expression over an aggregate | PASS |  |
| execution-budget | query:order by a tree over several aggregates | PASS |  |
| execution-budget | query:order by an aggregate absent from the select list | PASS |  |
| execution-budget | query:group by with having | PASS |  |
| execution-budget | query:conditional decimal sum keeps the fraction | PASS |  |
| execution-budget | query:distinct count and min max | PASS |  |
| execution-budget | query:uncorrelated in-subquery | PASS |  |
| execution-budget | query:correlated exists with inner predicate | PASS |  |
| execution-budget | query:correlated scalar aggregate | PASS |  |
| execution-budget | query:correlated scalar unique lookup | PASS |  |
| execution-budget | query:scalar subquery threshold | PASS |  |
| execution-budget | query:non-recursive cte | PASS |  |
| execution-budget | query:bounded recursive cte | PASS |  |
| execution-budget | query:date bucketing | PASS |  |
| execution-budget | query:string functions and like | PASS |  |
| execution-budget | query:looker symmetric key helpers | PASS |  |
| execution-budget | query:json constructor preserves json versus text | PASS |  |
| execution-budget | query:json aggregate embeds documents | PASS |  |
| execution-budget | query:regular expression read transforms | PASS |  |
| execution-budget | query:case expression buckets | PASS |  |
| execution-budget | query:null handling | PASS |  |
| execution-budget | query:coalesce and ifnull | PASS |  |
| execution-budget | query:enum and set filters | PASS |  |
| execution-budget | query:unsigned boundary readback | PASS |  |
| execution-budget | query:json: a stored document reads back as the text the source stores | PASS |  |
| execution-budget | query:derived table | PASS |  |
| execution-budget | query:group_concat single expression | PASS |  |
| execution-budget | query:window ranking per group | PASS |  |
| execution-budget | query:window share of total over grouped output | PASS |  |
| execution-budget | query:window running total | PASS |  |
| execution-budget | query:decimal column average beyond simple sum | PASS |  |
| execution-budget | query:computed decimal rounds negative digits half away from zero | PASS |  |
| execution-budget | query:json extract filter on customer meta | PASS |  |
| execution-budget | query:fan-out join group concat line products | PASS |  |
| execution-budget | query:outer join customers without recent orders | PASS |  |
| execution-budget | query:set op union distinct tiers and statuses | PASS |  |
| execution-budget | query:temporal convert and date_format grain | PASS |  |
| execution-budget | query:correlated not exists open orders | PASS |  |
| execution-budget | query:window lag payment-shaped totals | PASS |  |
| execution-budget | query:multi-key join items to orders | PASS |  |
| execution-budget | query:between and null-safe coalesce on balance | PASS |  |
| execution-budget | query:intersect all-style customer buyers | PASS |  |
| execution-budget | query:derived table status revenue share | PASS |  |
| execution-budget | query:general_ci: equality folds ASCII case | PASS |  |
| execution-budget | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| execution-budget | query:unicode_ci: equality folds case and accents | PASS |  |
| execution-budget | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| execution-budget | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| execution-budget | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| execution-budget | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| execution-budget | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| execution-budget | query:unicode_ci: joining on a collated column | PASS |  |
| execution-budget | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| execution-budget | query:unicode_ci: extremes follow the collation | PASS |  |
| execution-budget | query:unicode_ci: IN membership uses the collation | PASS |  |
| execution-budget | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| execution-budget | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| execution-budget | query:general_ci: every supplementary character compares equal | PASS |  |
| execution-budget | query:general_ci: grouping partitions by collated equality | PASS |  |
| execution-budget | query:general_ci: ordering follows the collation, not code points | PASS |  |
| execution-budget | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| execution-budget | query:general_ci: joining on a collated column | PASS |  |
| execution-budget | query:general_ci: representative spelling of a collated group | PASS |  |
| execution-budget | query:general_ci: mixing collations across separate comparisons | PASS |  |
| execution-budget | query:enum: order by ascends by declared ordinal | PASS |  |
| execution-budget | query:enum: order by descends by declared ordinal | PASS |  |
| execution-budget | query:enum: min and max compare as strings | PASS |  |
| execution-budget | query:enum: a greater-than range compares as strings | PASS |  |
| execution-budget | query:enum: a less-than range compares as strings | PASS |  |
| execution-budget | query:enum: between compares as strings | PASS |  |
| execution-budget | query:enum: distinct orders by ordinal | PASS |  |
| execution-budget | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| execution-budget | query:enum: a window order walks the ordinal | PASS |  |
| execution-budget | query:collation: mixed grouping answers with per-key folds | PASS |  |
| execution-budget | query:collation: distinct counts fold per column collation | PASS |  |
| execution-budget | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| execution-budget | query:set: order by walks the member bitmask | PASS |  |
| execution-budget | query:set: grouping orders groups by bitmask | PASS |  |
| execution-budget | query:enum: the empty member groups by its ordinal | PASS |  |
| execution-budget | query:enum: the empty member sorts by its ordinal | PASS |  |
| execution-budget | query:enum: the empty member is selectable by text | PASS |  |
| execution-budget | query:geometry: hex round-trips the internal format | PASS |  |
| execution-budget | query:geometry: byte length includes the srid prefix | PASS |  |
| execution-budget | query:geometry: null routes filter and count | PASS |  |
| execution-budget | query:geometry: spatial functions read replicated geometry | PASS |  |
| execution-budget | query:geometry: spatial predicates filter replicated rows | PASS |  |
| execution-budget | query:set: find_in_set filters by membership | PASS |  |
| execution-budget | query:set: equality is literal, not member-normalized | PASS |  |
| execution-budget | query:set: distinct values walk the bitmask including empty | PASS |  |
| execution-budget | query:set: grouped counts order by bitmask not text | PASS |  |
| execution-budget | query:set: a range predicate compares the bitmask | PASS |  |
| execution-budget | query:star: fact with dimension and two audit persons | PASS |  |
| execution-budget | query:star: five-alias chain fans out through events | PASS |  |
| execution-budget | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| execution-budget | query:star: five tables bridge the shop and the star | PASS |  |
| execution-budget | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| execution-budget | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| execution-budget | query:json: length and keys survive null documents | PASS |  |
| execution-budget | query:json: contains_path filters the documented rows | PASS |  |
| execution-budget | query:json: json_value reads a scalar with sql semantics | PASS |  |
| execution-budget | query:json: object construction embeds an extracted scalar | PASS |  |
| execution-budget | query:json: search locates a literal value | PASS |  |
| execution-budget | query:json: grouping by an extracted scalar | PASS |  |
| execution-budget | query:json: merge_patch overlays and reads back | PASS |  |
| execution-budget | query:temporal: quarter, weekday and name grains agree | PASS |  |
| execution-budget | query:temporal: month-end bucketing via last_day | PASS |  |
| execution-budget | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| execution-budget | query:temporal: datetime range keeps the year window | PASS |  |
| execution-budget | query:temporal: date_sub bound in the predicate | PASS |  |
| execution-budget | query:temporal: year-month split grouping | PASS |  |
| execution-budget | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| execution-budget | query:regex: substr extracts the mail domain | PASS |  |
| execution-budget | query:regex: the REGEXP operator anchors a class | PASS |  |
| execution-budget | query:regex: replace folds suffix classes before grouping | PASS |  |
| execution-budget | query:bi metabase: month grain through convert_tz | PASS |  |
| execution-budget | query:bi metabase: iso week bucketing | PASS |  |
| execution-budget | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| execution-budget | query:bi metabase: previous-period revenue window | PASS |  |
| execution-budget | query:bi superset: week-start grain with a rolling average | PASS |  |
| execution-budget | query:bi superset: running total over grouped revenue | PASS |  |
| execution-budget | query:bi superset: lag and lead against a named window | PASS |  |
| execution-budget | query:bi superset: quartile counts from ntile | PASS |  |
| execution-budget | query:bi superset: first and last value over an unbounded frame | PASS |  |
| execution-budget | query:bi superset: compound interval grains | PASS |  |
| execution-budget | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| execution-budget | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| execution-budget | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| execution-budget | query:bi looker: the grouped primary key determines the row | PASS |  |
| execution-budget | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| execution-budget | query:bi tableau: explicit cast ladder | PASS |  |
| execution-budget | query:bi tableau: the stddev and variance family | PASS |  |
| execution-budget | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| execution-budget | query:bi shared: substring_index dimension cleanup | PASS |  |
| execution-budget | query:bi shared: json validity and typed path filter | PASS |  |
| execution-budget | query:bi shared: contains_path over several paths at once | PASS |  |
| execution-budget | query:bi shared: maketime from extracted parts | PASS |  |
| execution-budget | query:bi shared: extract year_month grouping | PASS |  |
| execution-budget | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| execution-budget | query:staff: three-level management chain with an inactive tail | PASS |  |
| execution-budget | query:staff: active split with id extremes | PASS |  |
| execution-budget | query:counters: full unsigned ladder readback | PASS |  |
| execution-budget | query:counters: greatest and least across widths | PASS |  |
| execution-budget | query:dim: enum status split | PASS |  |
| execution-budget | query:dim: pattern filter across collated columns | PASS |  |
| execution-budget | query:person: anti-join finds owners without facts | PASS |  |
| execution-budget | query:person: created-fact counts through a scalar subquery | PASS |  |
| execution-budget | query:event: lag over per-dimension timelines | PASS |  |
| execution-budget | query:event: daily grain per dimension code | PASS |  |
| execution-budget | query:order_items: product rollup without the orders table | PASS |  |
| execution-budget | query:shipments: carrier value through the items bridge | PASS |  |
| execution-budget | query:json: distinct case variants survive a derived table | PASS |  |
| execution-budget | query:storefront: monthly reviewed and expected per seller | PASS |  |
| execution-budget | query:storefront: the per-sale rows under the report | PASS |  |
| execution-budget | query:storefront: rows, matches and rating sum per sale | PASS |  |
| execution-budget | query:storefront: the same membership written as EXISTS | PASS |  |
| execution-budget | query:storefront: membership under a RIGHT JOIN | PASS |  |
| execution-budget | query:storefront: membership keyed on shopper and locale | PASS |  |
| execution-budget | query:storefront: locale membership across case variants | PASS |  |
| execution-budget | query:storefront: shopper and staff reviews side by side | PASS |  |
| execution-budget | query:storefront: membership correlated through the storefront alias | PASS |  |
| execution-budget | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| execution-budget | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| execution-budget | query:storefront: membership across a storefront range | PASS |  |
| execution-budget | query:storefront: membership from a grouped, joined list | PASS |  |
| execution-budget | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| execution-budget | query:where: a DATE column against a datetime literal with a time | PASS |  |
| execution-budget | query:where: a DATE range ending on a leap day | PASS |  |
| execution-budget | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| execution-budget | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| execution-budget | query:where: DATE() of a TIMESTAMP | PASS |  |
| execution-budget | query:where: a DATE column against computed text at midnight | PASS |  |
| execution-budget | query:where: a DATE column against computed text with a time | PASS |  |
| execution-budget | query:where: a DATE column equal to computed text with a time | PASS |  |
| execution-budget | query:where: a DATE column in a computed list | PASS |  |
| execution-budget | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| execution-budget | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| execution-budget | query:where: a TIMESTAMP within a computed month | PASS |  |
| execution-budget | query:where: DATETIME(6) between computed bounds | PASS |  |
| execution-budget | query:where: DATETIME(6) against a fractional literal | PASS |  |
| execution-budget | query:where: DECIMAL against a string literal | PASS |  |
| execution-budget | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| execution-budget | query:where: NOT IN with a NULL in the list | PASS |  |
| execution-budget | query:where: null-safe equality on a nullable column | PASS |  |
| execution-budget | query:where: a filter on a virtual generated column | PASS |  |
| execution-budget | query:where: SET membership by FIND_IN_SET | PASS |  |
| execution-budget | query:where: SET equality to a member list | PASS |  |
| execution-budget | query:where: VARBINARY equality to a hex literal | PASS |  |
| execution-budget | query:where: JSON path comparisons | PASS |  |
| execution-budget | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| execution-budget | query:where: OR with a NULL-testing branch | PASS |  |
| execution-budget | query:where: row constructor IN | PASS |  |
| execution-budget | query:where: ALL over a subquery | PASS |  |
| execution-budget | query:where: an unsigned column against a negative literal | PASS |  |
| execution-budget | query:where: a string number against an integer column | PASS |  |
| execution-budget | query:where: a general_ci column under PAD SPACE | PASS |  |
| execution-budget | query:left join counts over the unpaired row | PASS |  |
| execution-budget | query:grouped left join counts over the unpaired row | PASS |  |
| execution-budget | query:row compared with an aggregating subquery | PASS |  |
| execution-budget | query:row compared with an aggregating subquery over no rows | PASS |  |
| execution-budget | query:row compared with a correlated aggregating subquery | PASS |  |
| execution-budget | query:the session database beside a table | PASS |  |
| execution-budget | query:calls by either side: one contact | PASS |  |
| execution-budget | query:calls by either side: two contacts | PASS |  |
| execution-budget | query:calls by either side: a name in every spelling | PASS |  |
| execution-budget | query:calls by either side: a name with trailing spaces | PASS |  |
| execution-budget | query:calls by either side: a contact without a number | PASS |  |
| execution-budget | query:calls by either side: no such contact | PASS |  |
| execution-budget | query:calls by either side: neither contact | PASS |  |
| execution-budget | query:calls by either side: a number nobody called | PASS |  |
| execution-budget | query:calls by either side: text parameters | PASS |  |
| execution-budget | query:calls by either side: a NULL parameter | PASS |  |
| execution-budget | query:calls by either side: a number against text | PASS |  |
| execution-budget | query:calls by either side: lists on both sides | PASS |  |
| execution-budget | query:calls by either side: a third column of another collation | PASS |  |
| execution-budget | query:calls by either side: a third column of integers | PASS |  |
| execution-budget | query:calls by either side: or neither side known | PASS |  |
| execution-budget | query:calls by either side: a filter beside | PASS |  |
| execution-budget | query:calls by either side: the last few | PASS |  |
| execution-budget | query:calls by either side: the last by key | PASS |  |
| execution-budget | query:calls by either side: everyone else | PASS |  |
| execution-budget | query:calls by either side: as plain text | PASS |  |
| execution-budget | service:execution-budget:no table left service unexpectedly | PASS |  |
| connection-collation | collation:default #1 | PASS |  |
| connection-collation | collation:default #2 | PASS |  |
| connection-collation | collation:default #3 | PASS |  |
| connection-collation | collation:default #4 | PASS |  |
| connection-collation | collation:default #5 | PASS |  |
| connection-collation | collation:general_ci #1 | PASS |  |
| connection-collation | collation:general_ci #2 | PASS |  |
| connection-collation | collation:general_ci #3 | PASS |  |
| connection-collation | collation:general_ci #4 | PASS |  |
| connection-collation | collation:general_ci #5 | PASS |  |
| connection-collation | collation:unicode_ci #1 | PASS |  |
| connection-collation | collation:unicode_ci #2 | PASS |  |
| connection-collation | collation:unicode_ci #3 | PASS |  |
| connection-collation | collation:unicode_ci #4 | PASS |  |
| connection-collation | collation:unicode_ci #5 | PASS |  |
| connection-collation | collation:bin #1 | PASS |  |
| connection-collation | collation:bin #2 | PASS |  |
| connection-collation | collation:bin #3 | PASS |  |
| connection-collation | collation:bin #4 | PASS |  |
| connection-collation | collation:bin #5 | PASS |  |
| connection-collation | collation:default again #1 | PASS |  |
| connection-collation | collation:default again #2 | PASS |  |
| connection-collation | collation:default again #3 | PASS |  |
| connection-collation | collation:default again #4 | PASS |  |
| connection-collation | collation:default again #5 | PASS |  |
| connection-collation | converge:Dim | PASS |  |
| connection-collation | converge:Event | PASS |  |
| connection-collation | converge:Fact | PASS |  |
| connection-collation | converge:Person | PASS |  |
| connection-collation | converge:audit_log | PASS |  |
| connection-collation | converge:badges | PASS |  |
| connection-collation | converge:bookings | PASS |  |
| connection-collation | converge:bundle_products | PASS |  |
| connection-collation | converge:checkins | PASS |  |
| connection-collation | converge:counters | PASS |  |
| connection-collation | converge:customers | PASS |  |
| connection-collation | converge:documents | PASS |  |
| connection-collation | converge:flash_sales | PASS |  |
| connection-collation | converge:listing_entries | PASS |  |
| connection-collation | converge:listing_groups | PASS |  |
| connection-collation | converge:marketplaces | PASS |  |
| connection-collation | converge:order_items | PASS |  |
| connection-collation | converge:orders | PASS |  |
| connection-collation | converge:phone_calls | PASS |  |
| connection-collation | converge:phone_contacts | PASS |  |
| connection-collation | converge:product_reviews | PASS |  |
| connection-collation | converge:renamed_target | PASS |  |
| connection-collation | converge:sellers | PASS |  |
| connection-collation | converge:shipments | PASS |  |
| connection-collation | converge:staff | PASS |  |
| connection-collation | converge:storefront_followers | PASS |  |
| connection-collation | converge:storefronts | PASS |  |
| connection-collation | converge:information_schema.columns | PASS |  |
| connection-collation | query:composite: one first part, ordered by the second | PASS |  |
| connection-collation | query:composite: grouped by the first part | PASS |  |
| connection-collation | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| connection-collation | query:composite: a range on the first part with a filter on the second | PASS |  |
| connection-collation | query:composite: descending key order with a limit | PASS |  |
| connection-collation | query:composite: nulls in a non-key column under the key order | PASS |  |
| connection-collation | query:composite: text-led key, one tenant and a user range | PASS |  |
| connection-collation | query:composite: text-led key grouped by its first part | PASS |  |
| connection-collation | query:composite: join on two columns across both composite tables | PASS |  |
| connection-collation | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| connection-collation | query:conformance: mixed-collation double grouping | PASS |  |
| connection-collation | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| connection-collation | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| connection-collation | query:conformance: case-variant code grouping | PASS |  |
| connection-collation | query:conformance: anti-join finds the event-less dimension | PASS |  |
| connection-collation | query:conformance: nullable join key NULL-extends | PASS |  |
| connection-collation | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| connection-collation | query:conformance: date bucketing over the fact table | PASS |  |
| connection-collation | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| connection-collation | query:point lookup by key | PASS |  |
| connection-collation | query:range scan with compound predicate | PASS |  |
| connection-collation | query:inner join with aggregation | PASS |  |
| connection-collation | query:join with a residual comparison between both inputs | PASS |  |
| connection-collation | query:left join keeps rows whose only matches fail the residual | PASS |  |
| connection-collation | query:residual comparison through coalesce on a nullable column | PASS |  |
| connection-collation | query:created-by and updated-by resolve through separate aliases | PASS |  |
| connection-collation | query:alias pair with the join order reversed | PASS |  |
| connection-collation | query:four aliases of one table joined in a chain | PASS |  |
| connection-collation | query:self-join with a single-side predicate in the ON clause | PASS |  |
| connection-collation | query:self-join manager chain preserves the roots | PASS |  |
| connection-collation | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| connection-collation | query:aliases stay distinct when the empty side joins first | PASS |  |
| connection-collation | query:left join preserves unmatched rows | PASS |  |
| connection-collation | query:right join preserves unmatched rows | PASS |  |
| connection-collation | query:three-way join through items | PASS |  |
| connection-collation | query:union all across sources | PASS |  |
| connection-collation | query:intersect customer identifiers | PASS |  |
| connection-collation | query:except customer identifiers | PASS |  |
| connection-collation | query:order by an expression over an aggregate | PASS |  |
| connection-collation | query:order by a tree over several aggregates | PASS |  |
| connection-collation | query:order by an aggregate absent from the select list | PASS |  |
| connection-collation | query:group by with having | PASS |  |
| connection-collation | query:conditional decimal sum keeps the fraction | PASS |  |
| connection-collation | query:distinct count and min max | PASS |  |
| connection-collation | query:uncorrelated in-subquery | PASS |  |
| connection-collation | query:correlated exists with inner predicate | PASS |  |
| connection-collation | query:correlated scalar aggregate | PASS |  |
| connection-collation | query:correlated scalar unique lookup | PASS |  |
| connection-collation | query:scalar subquery threshold | PASS |  |
| connection-collation | query:non-recursive cte | PASS |  |
| connection-collation | query:bounded recursive cte | PASS |  |
| connection-collation | query:date bucketing | PASS |  |
| connection-collation | query:string functions and like | PASS |  |
| connection-collation | query:looker symmetric key helpers | PASS |  |
| connection-collation | query:json constructor preserves json versus text | PASS |  |
| connection-collation | query:json aggregate embeds documents | PASS |  |
| connection-collation | query:regular expression read transforms | PASS |  |
| connection-collation | query:case expression buckets | PASS |  |
| connection-collation | query:null handling | PASS |  |
| connection-collation | query:coalesce and ifnull | PASS |  |
| connection-collation | query:enum and set filters | PASS |  |
| connection-collation | query:unsigned boundary readback | PASS |  |
| connection-collation | query:json: a stored document reads back as the text the source stores | PASS |  |
| connection-collation | query:derived table | PASS |  |
| connection-collation | query:group_concat single expression | PASS |  |
| connection-collation | query:window ranking per group | PASS |  |
| connection-collation | query:window share of total over grouped output | PASS |  |
| connection-collation | query:window running total | PASS |  |
| connection-collation | query:decimal column average beyond simple sum | PASS |  |
| connection-collation | query:computed decimal rounds negative digits half away from zero | PASS |  |
| connection-collation | query:json extract filter on customer meta | PASS |  |
| connection-collation | query:fan-out join group concat line products | PASS |  |
| connection-collation | query:outer join customers without recent orders | PASS |  |
| connection-collation | query:set op union distinct tiers and statuses | PASS |  |
| connection-collation | query:temporal convert and date_format grain | PASS |  |
| connection-collation | query:correlated not exists open orders | PASS |  |
| connection-collation | query:window lag payment-shaped totals | PASS |  |
| connection-collation | query:multi-key join items to orders | PASS |  |
| connection-collation | query:between and null-safe coalesce on balance | PASS |  |
| connection-collation | query:intersect all-style customer buyers | PASS |  |
| connection-collation | query:derived table status revenue share | PASS |  |
| connection-collation | query:general_ci: equality folds ASCII case | PASS |  |
| connection-collation | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| connection-collation | query:unicode_ci: equality folds case and accents | PASS |  |
| connection-collation | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| connection-collation | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| connection-collation | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| connection-collation | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| connection-collation | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| connection-collation | query:unicode_ci: joining on a collated column | PASS |  |
| connection-collation | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| connection-collation | query:unicode_ci: extremes follow the collation | PASS |  |
| connection-collation | query:unicode_ci: IN membership uses the collation | PASS |  |
| connection-collation | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| connection-collation | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| connection-collation | query:general_ci: every supplementary character compares equal | PASS |  |
| connection-collation | query:general_ci: grouping partitions by collated equality | PASS |  |
| connection-collation | query:general_ci: ordering follows the collation, not code points | PASS |  |
| connection-collation | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| connection-collation | query:general_ci: joining on a collated column | PASS |  |
| connection-collation | query:general_ci: representative spelling of a collated group | PASS |  |
| connection-collation | query:general_ci: mixing collations across separate comparisons | PASS |  |
| connection-collation | query:enum: order by ascends by declared ordinal | PASS |  |
| connection-collation | query:enum: order by descends by declared ordinal | PASS |  |
| connection-collation | query:enum: min and max compare as strings | PASS |  |
| connection-collation | query:enum: a greater-than range compares as strings | PASS |  |
| connection-collation | query:enum: a less-than range compares as strings | PASS |  |
| connection-collation | query:enum: between compares as strings | PASS |  |
| connection-collation | query:enum: distinct orders by ordinal | PASS |  |
| connection-collation | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| connection-collation | query:enum: a window order walks the ordinal | PASS |  |
| connection-collation | query:collation: mixed grouping answers with per-key folds | PASS |  |
| connection-collation | query:collation: distinct counts fold per column collation | PASS |  |
| connection-collation | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| connection-collation | query:set: order by walks the member bitmask | PASS |  |
| connection-collation | query:set: grouping orders groups by bitmask | PASS |  |
| connection-collation | query:enum: the empty member groups by its ordinal | PASS |  |
| connection-collation | query:enum: the empty member sorts by its ordinal | PASS |  |
| connection-collation | query:enum: the empty member is selectable by text | PASS |  |
| connection-collation | query:geometry: hex round-trips the internal format | PASS |  |
| connection-collation | query:geometry: byte length includes the srid prefix | PASS |  |
| connection-collation | query:geometry: null routes filter and count | PASS |  |
| connection-collation | query:geometry: spatial functions read replicated geometry | PASS |  |
| connection-collation | query:geometry: spatial predicates filter replicated rows | PASS |  |
| connection-collation | query:set: find_in_set filters by membership | PASS |  |
| connection-collation | query:set: equality is literal, not member-normalized | PASS |  |
| connection-collation | query:set: distinct values walk the bitmask including empty | PASS |  |
| connection-collation | query:set: grouped counts order by bitmask not text | PASS |  |
| connection-collation | query:set: a range predicate compares the bitmask | PASS |  |
| connection-collation | query:star: fact with dimension and two audit persons | PASS |  |
| connection-collation | query:star: five-alias chain fans out through events | PASS |  |
| connection-collation | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| connection-collation | query:star: five tables bridge the shop and the star | PASS |  |
| connection-collation | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| connection-collation | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| connection-collation | query:json: length and keys survive null documents | PASS |  |
| connection-collation | query:json: contains_path filters the documented rows | PASS |  |
| connection-collation | query:json: json_value reads a scalar with sql semantics | PASS |  |
| connection-collation | query:json: object construction embeds an extracted scalar | PASS |  |
| connection-collation | query:json: search locates a literal value | PASS |  |
| connection-collation | query:json: grouping by an extracted scalar | PASS |  |
| connection-collation | query:json: merge_patch overlays and reads back | PASS |  |
| connection-collation | query:temporal: quarter, weekday and name grains agree | PASS |  |
| connection-collation | query:temporal: month-end bucketing via last_day | PASS |  |
| connection-collation | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| connection-collation | query:temporal: datetime range keeps the year window | PASS |  |
| connection-collation | query:temporal: date_sub bound in the predicate | PASS |  |
| connection-collation | query:temporal: year-month split grouping | PASS |  |
| connection-collation | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| connection-collation | query:regex: substr extracts the mail domain | PASS |  |
| connection-collation | query:regex: the REGEXP operator anchors a class | PASS |  |
| connection-collation | query:regex: replace folds suffix classes before grouping | PASS |  |
| connection-collation | query:bi metabase: month grain through convert_tz | PASS |  |
| connection-collation | query:bi metabase: iso week bucketing | PASS |  |
| connection-collation | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| connection-collation | query:bi metabase: previous-period revenue window | PASS |  |
| connection-collation | query:bi superset: week-start grain with a rolling average | PASS |  |
| connection-collation | query:bi superset: running total over grouped revenue | PASS |  |
| connection-collation | query:bi superset: lag and lead against a named window | PASS |  |
| connection-collation | query:bi superset: quartile counts from ntile | PASS |  |
| connection-collation | query:bi superset: first and last value over an unbounded frame | PASS |  |
| connection-collation | query:bi superset: compound interval grains | PASS |  |
| connection-collation | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| connection-collation | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| connection-collation | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| connection-collation | query:bi looker: the grouped primary key determines the row | PASS |  |
| connection-collation | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| connection-collation | query:bi tableau: explicit cast ladder | PASS |  |
| connection-collation | query:bi tableau: the stddev and variance family | PASS |  |
| connection-collation | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| connection-collation | query:bi shared: substring_index dimension cleanup | PASS |  |
| connection-collation | query:bi shared: json validity and typed path filter | PASS |  |
| connection-collation | query:bi shared: contains_path over several paths at once | PASS |  |
| connection-collation | query:bi shared: maketime from extracted parts | PASS |  |
| connection-collation | query:bi shared: extract year_month grouping | PASS |  |
| connection-collation | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| connection-collation | query:staff: three-level management chain with an inactive tail | PASS |  |
| connection-collation | query:staff: active split with id extremes | PASS |  |
| connection-collation | query:counters: full unsigned ladder readback | PASS |  |
| connection-collation | query:counters: greatest and least across widths | PASS |  |
| connection-collation | query:dim: enum status split | PASS |  |
| connection-collation | query:dim: pattern filter across collated columns | PASS |  |
| connection-collation | query:person: anti-join finds owners without facts | PASS |  |
| connection-collation | query:person: created-fact counts through a scalar subquery | PASS |  |
| connection-collation | query:event: lag over per-dimension timelines | PASS |  |
| connection-collation | query:event: daily grain per dimension code | PASS |  |
| connection-collation | query:order_items: product rollup without the orders table | PASS |  |
| connection-collation | query:shipments: carrier value through the items bridge | PASS |  |
| connection-collation | query:json: distinct case variants survive a derived table | PASS |  |
| connection-collation | query:storefront: monthly reviewed and expected per seller | PASS |  |
| connection-collation | query:storefront: the per-sale rows under the report | PASS |  |
| connection-collation | query:storefront: rows, matches and rating sum per sale | PASS |  |
| connection-collation | query:storefront: the same membership written as EXISTS | PASS |  |
| connection-collation | query:storefront: membership under a RIGHT JOIN | PASS |  |
| connection-collation | query:storefront: membership keyed on shopper and locale | PASS |  |
| connection-collation | query:storefront: locale membership across case variants | PASS |  |
| connection-collation | query:storefront: shopper and staff reviews side by side | PASS |  |
| connection-collation | query:storefront: membership correlated through the storefront alias | PASS |  |
| connection-collation | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| connection-collation | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| connection-collation | query:storefront: membership across a storefront range | PASS |  |
| connection-collation | query:storefront: membership from a grouped, joined list | PASS |  |
| connection-collation | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| connection-collation | query:where: a DATE column against a datetime literal with a time | PASS |  |
| connection-collation | query:where: a DATE range ending on a leap day | PASS |  |
| connection-collation | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| connection-collation | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| connection-collation | query:where: DATE() of a TIMESTAMP | PASS |  |
| connection-collation | query:where: a DATE column against computed text at midnight | PASS |  |
| connection-collation | query:where: a DATE column against computed text with a time | PASS |  |
| connection-collation | query:where: a DATE column equal to computed text with a time | PASS |  |
| connection-collation | query:where: a DATE column in a computed list | PASS |  |
| connection-collation | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| connection-collation | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| connection-collation | query:where: a TIMESTAMP within a computed month | PASS |  |
| connection-collation | query:where: DATETIME(6) between computed bounds | PASS |  |
| connection-collation | query:where: DATETIME(6) against a fractional literal | PASS |  |
| connection-collation | query:where: DECIMAL against a string literal | PASS |  |
| connection-collation | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| connection-collation | query:where: NOT IN with a NULL in the list | PASS |  |
| connection-collation | query:where: null-safe equality on a nullable column | PASS |  |
| connection-collation | query:where: a filter on a virtual generated column | PASS |  |
| connection-collation | query:where: SET membership by FIND_IN_SET | PASS |  |
| connection-collation | query:where: SET equality to a member list | PASS |  |
| connection-collation | query:where: VARBINARY equality to a hex literal | PASS |  |
| connection-collation | query:where: JSON path comparisons | PASS |  |
| connection-collation | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| connection-collation | query:where: OR with a NULL-testing branch | PASS |  |
| connection-collation | query:where: row constructor IN | PASS |  |
| connection-collation | query:where: ALL over a subquery | PASS |  |
| connection-collation | query:where: an unsigned column against a negative literal | PASS |  |
| connection-collation | query:where: a string number against an integer column | PASS |  |
| connection-collation | query:where: a general_ci column under PAD SPACE | PASS |  |
| connection-collation | query:left join counts over the unpaired row | PASS |  |
| connection-collation | query:grouped left join counts over the unpaired row | PASS |  |
| connection-collation | query:row compared with an aggregating subquery | PASS |  |
| connection-collation | query:row compared with an aggregating subquery over no rows | PASS |  |
| connection-collation | query:row compared with a correlated aggregating subquery | PASS |  |
| connection-collation | query:the session database beside a table | PASS |  |
| connection-collation | query:calls by either side: one contact | PASS |  |
| connection-collation | query:calls by either side: two contacts | PASS |  |
| connection-collation | query:calls by either side: a name in every spelling | PASS |  |
| connection-collation | query:calls by either side: a name with trailing spaces | PASS |  |
| connection-collation | query:calls by either side: a contact without a number | PASS |  |
| connection-collation | query:calls by either side: no such contact | PASS |  |
| connection-collation | query:calls by either side: neither contact | PASS |  |
| connection-collation | query:calls by either side: a number nobody called | PASS |  |
| connection-collation | query:calls by either side: text parameters | PASS |  |
| connection-collation | query:calls by either side: a NULL parameter | PASS |  |
| connection-collation | query:calls by either side: a number against text | PASS |  |
| connection-collation | query:calls by either side: lists on both sides | PASS |  |
| connection-collation | query:calls by either side: a third column of another collation | PASS |  |
| connection-collation | query:calls by either side: a third column of integers | PASS |  |
| connection-collation | query:calls by either side: or neither side known | PASS |  |
| connection-collation | query:calls by either side: a filter beside | PASS |  |
| connection-collation | query:calls by either side: the last few | PASS |  |
| connection-collation | query:calls by either side: the last by key | PASS |  |
| connection-collation | query:calls by either side: everyone else | PASS |  |
| connection-collation | query:calls by either side: as plain text | PASS |  |
| connection-collation | service:connection-collation:no table left service unexpectedly | PASS |  |
| spill | forced-spill:sort | PASS |  |
| spill | forced-spill:aggregate | PASS |  |
| spill | forced-spill:distinct | PASS |  |
| spill | forced-spill:join | PASS |  |
| spill | converge:Dim | PASS |  |
| spill | converge:Event | PASS |  |
| spill | converge:Fact | PASS |  |
| spill | converge:Person | PASS |  |
| spill | converge:audit_log | PASS |  |
| spill | converge:badges | PASS |  |
| spill | converge:bookings | PASS |  |
| spill | converge:bundle_products | PASS |  |
| spill | converge:checkins | PASS |  |
| spill | converge:counters | PASS |  |
| spill | converge:customers | PASS |  |
| spill | converge:documents | PASS |  |
| spill | converge:flash_sales | PASS |  |
| spill | converge:listing_entries | PASS |  |
| spill | converge:listing_groups | PASS |  |
| spill | converge:marketplaces | PASS |  |
| spill | converge:order_items | PASS |  |
| spill | converge:orders | PASS |  |
| spill | converge:phone_calls | PASS |  |
| spill | converge:phone_contacts | PASS |  |
| spill | converge:product_reviews | PASS |  |
| spill | converge:renamed_target | PASS |  |
| spill | converge:sellers | PASS |  |
| spill | converge:shipments | PASS |  |
| spill | converge:staff | PASS |  |
| spill | converge:storefront_followers | PASS |  |
| spill | converge:storefronts | PASS |  |
| spill | converge:information_schema.columns | PASS |  |
| spill | query:composite: one first part, ordered by the second | PASS |  |
| spill | query:composite: grouped by the first part | PASS |  |
| spill | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| spill | query:composite: a range on the first part with a filter on the second | PASS |  |
| spill | query:composite: descending key order with a limit | PASS |  |
| spill | query:composite: nulls in a non-key column under the key order | PASS |  |
| spill | query:composite: text-led key, one tenant and a user range | PASS |  |
| spill | query:composite: text-led key grouped by its first part | PASS |  |
| spill | query:composite: join on two columns across both composite tables | PASS |  |
| spill | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| spill | query:conformance: mixed-collation double grouping | PASS |  |
| spill | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| spill | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| spill | query:conformance: case-variant code grouping | PASS |  |
| spill | query:conformance: anti-join finds the event-less dimension | PASS |  |
| spill | query:conformance: nullable join key NULL-extends | PASS |  |
| spill | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| spill | query:conformance: date bucketing over the fact table | PASS |  |
| spill | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| spill | query:point lookup by key | PASS |  |
| spill | query:range scan with compound predicate | PASS |  |
| spill | query:inner join with aggregation | PASS |  |
| spill | query:join with a residual comparison between both inputs | PASS |  |
| spill | query:left join keeps rows whose only matches fail the residual | PASS |  |
| spill | query:residual comparison through coalesce on a nullable column | PASS |  |
| spill | query:created-by and updated-by resolve through separate aliases | PASS |  |
| spill | query:alias pair with the join order reversed | PASS |  |
| spill | query:four aliases of one table joined in a chain | PASS |  |
| spill | query:self-join with a single-side predicate in the ON clause | PASS |  |
| spill | query:self-join manager chain preserves the roots | PASS |  |
| spill | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| spill | query:aliases stay distinct when the empty side joins first | PASS |  |
| spill | query:left join preserves unmatched rows | PASS |  |
| spill | query:right join preserves unmatched rows | PASS |  |
| spill | query:three-way join through items | PASS |  |
| spill | query:union all across sources | PASS |  |
| spill | query:intersect customer identifiers | PASS |  |
| spill | query:except customer identifiers | PASS |  |
| spill | query:order by an expression over an aggregate | PASS |  |
| spill | query:order by a tree over several aggregates | PASS |  |
| spill | query:order by an aggregate absent from the select list | PASS |  |
| spill | query:group by with having | PASS |  |
| spill | query:conditional decimal sum keeps the fraction | PASS |  |
| spill | query:distinct count and min max | PASS |  |
| spill | query:uncorrelated in-subquery | PASS |  |
| spill | query:correlated exists with inner predicate | PASS |  |
| spill | query:correlated scalar aggregate | PASS |  |
| spill | query:correlated scalar unique lookup | PASS |  |
| spill | query:scalar subquery threshold | PASS |  |
| spill | query:non-recursive cte | PASS |  |
| spill | query:bounded recursive cte | PASS |  |
| spill | query:date bucketing | PASS |  |
| spill | query:string functions and like | PASS |  |
| spill | query:looker symmetric key helpers | PASS |  |
| spill | query:json constructor preserves json versus text | PASS |  |
| spill | query:json aggregate embeds documents | PASS |  |
| spill | query:regular expression read transforms | PASS |  |
| spill | query:case expression buckets | PASS |  |
| spill | query:null handling | PASS |  |
| spill | query:coalesce and ifnull | PASS |  |
| spill | query:enum and set filters | PASS |  |
| spill | query:unsigned boundary readback | PASS |  |
| spill | query:json: a stored document reads back as the text the source stores | PASS |  |
| spill | query:derived table | PASS |  |
| spill | query:group_concat single expression | PASS |  |
| spill | query:window ranking per group | PASS |  |
| spill | query:window share of total over grouped output | PASS |  |
| spill | query:window running total | PASS |  |
| spill | query:decimal column average beyond simple sum | PASS |  |
| spill | query:computed decimal rounds negative digits half away from zero | PASS |  |
| spill | query:json extract filter on customer meta | PASS |  |
| spill | query:fan-out join group concat line products | PASS |  |
| spill | query:outer join customers without recent orders | PASS |  |
| spill | query:set op union distinct tiers and statuses | PASS |  |
| spill | query:temporal convert and date_format grain | PASS |  |
| spill | query:correlated not exists open orders | PASS |  |
| spill | query:window lag payment-shaped totals | PASS |  |
| spill | query:multi-key join items to orders | PASS |  |
| spill | query:between and null-safe coalesce on balance | PASS |  |
| spill | query:intersect all-style customer buyers | PASS |  |
| spill | query:derived table status revenue share | PASS |  |
| spill | query:general_ci: equality folds ASCII case | PASS |  |
| spill | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| spill | query:unicode_ci: equality folds case and accents | PASS |  |
| spill | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| spill | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| spill | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| spill | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| spill | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| spill | query:unicode_ci: joining on a collated column | PASS |  |
| spill | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| spill | query:unicode_ci: extremes follow the collation | PASS |  |
| spill | query:unicode_ci: IN membership uses the collation | PASS |  |
| spill | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| spill | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| spill | query:general_ci: every supplementary character compares equal | PASS |  |
| spill | query:general_ci: grouping partitions by collated equality | PASS |  |
| spill | query:general_ci: ordering follows the collation, not code points | PASS |  |
| spill | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| spill | query:general_ci: joining on a collated column | PASS |  |
| spill | query:general_ci: representative spelling of a collated group | PASS |  |
| spill | query:general_ci: mixing collations across separate comparisons | PASS |  |
| spill | query:enum: order by ascends by declared ordinal | PASS |  |
| spill | query:enum: order by descends by declared ordinal | PASS |  |
| spill | query:enum: min and max compare as strings | PASS |  |
| spill | query:enum: a greater-than range compares as strings | PASS |  |
| spill | query:enum: a less-than range compares as strings | PASS |  |
| spill | query:enum: between compares as strings | PASS |  |
| spill | query:enum: distinct orders by ordinal | PASS |  |
| spill | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| spill | query:enum: a window order walks the ordinal | PASS |  |
| spill | query:collation: mixed grouping answers with per-key folds | PASS |  |
| spill | query:collation: distinct counts fold per column collation | PASS |  |
| spill | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| spill | query:set: order by walks the member bitmask | PASS |  |
| spill | query:set: grouping orders groups by bitmask | PASS |  |
| spill | query:enum: the empty member groups by its ordinal | PASS |  |
| spill | query:enum: the empty member sorts by its ordinal | PASS |  |
| spill | query:enum: the empty member is selectable by text | PASS |  |
| spill | query:geometry: hex round-trips the internal format | PASS |  |
| spill | query:geometry: byte length includes the srid prefix | PASS |  |
| spill | query:geometry: null routes filter and count | PASS |  |
| spill | query:geometry: spatial functions read replicated geometry | PASS |  |
| spill | query:geometry: spatial predicates filter replicated rows | PASS |  |
| spill | query:set: find_in_set filters by membership | PASS |  |
| spill | query:set: equality is literal, not member-normalized | PASS |  |
| spill | query:set: distinct values walk the bitmask including empty | PASS |  |
| spill | query:set: grouped counts order by bitmask not text | PASS |  |
| spill | query:set: a range predicate compares the bitmask | PASS |  |
| spill | query:star: fact with dimension and two audit persons | PASS |  |
| spill | query:star: five-alias chain fans out through events | PASS |  |
| spill | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| spill | query:star: five tables bridge the shop and the star | PASS |  |
| spill | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| spill | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| spill | query:json: length and keys survive null documents | PASS |  |
| spill | query:json: contains_path filters the documented rows | PASS |  |
| spill | query:json: json_value reads a scalar with sql semantics | PASS |  |
| spill | query:json: object construction embeds an extracted scalar | PASS |  |
| spill | query:json: search locates a literal value | PASS |  |
| spill | query:json: grouping by an extracted scalar | PASS |  |
| spill | query:json: merge_patch overlays and reads back | PASS |  |
| spill | query:temporal: quarter, weekday and name grains agree | PASS |  |
| spill | query:temporal: month-end bucketing via last_day | PASS |  |
| spill | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| spill | query:temporal: datetime range keeps the year window | PASS |  |
| spill | query:temporal: date_sub bound in the predicate | PASS |  |
| spill | query:temporal: year-month split grouping | PASS |  |
| spill | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| spill | query:regex: substr extracts the mail domain | PASS |  |
| spill | query:regex: the REGEXP operator anchors a class | PASS |  |
| spill | query:regex: replace folds suffix classes before grouping | PASS |  |
| spill | query:bi metabase: month grain through convert_tz | PASS |  |
| spill | query:bi metabase: iso week bucketing | PASS |  |
| spill | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| spill | query:bi metabase: previous-period revenue window | PASS |  |
| spill | query:bi superset: week-start grain with a rolling average | PASS |  |
| spill | query:bi superset: running total over grouped revenue | PASS |  |
| spill | query:bi superset: lag and lead against a named window | PASS |  |
| spill | query:bi superset: quartile counts from ntile | PASS |  |
| spill | query:bi superset: first and last value over an unbounded frame | PASS |  |
| spill | query:bi superset: compound interval grains | PASS |  |
| spill | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| spill | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| spill | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| spill | query:bi looker: the grouped primary key determines the row | PASS |  |
| spill | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| spill | query:bi tableau: explicit cast ladder | PASS |  |
| spill | query:bi tableau: the stddev and variance family | PASS |  |
| spill | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| spill | query:bi shared: substring_index dimension cleanup | PASS |  |
| spill | query:bi shared: json validity and typed path filter | PASS |  |
| spill | query:bi shared: contains_path over several paths at once | PASS |  |
| spill | query:bi shared: maketime from extracted parts | PASS |  |
| spill | query:bi shared: extract year_month grouping | PASS |  |
| spill | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| spill | query:staff: three-level management chain with an inactive tail | PASS |  |
| spill | query:staff: active split with id extremes | PASS |  |
| spill | query:counters: full unsigned ladder readback | PASS |  |
| spill | query:counters: greatest and least across widths | PASS |  |
| spill | query:dim: enum status split | PASS |  |
| spill | query:dim: pattern filter across collated columns | PASS |  |
| spill | query:person: anti-join finds owners without facts | PASS |  |
| spill | query:person: created-fact counts through a scalar subquery | PASS |  |
| spill | query:event: lag over per-dimension timelines | PASS |  |
| spill | query:event: daily grain per dimension code | PASS |  |
| spill | query:order_items: product rollup without the orders table | PASS |  |
| spill | query:shipments: carrier value through the items bridge | PASS |  |
| spill | query:json: distinct case variants survive a derived table | PASS |  |
| spill | query:storefront: monthly reviewed and expected per seller | PASS |  |
| spill | query:storefront: the per-sale rows under the report | PASS |  |
| spill | query:storefront: rows, matches and rating sum per sale | PASS |  |
| spill | query:storefront: the same membership written as EXISTS | PASS |  |
| spill | query:storefront: membership under a RIGHT JOIN | PASS |  |
| spill | query:storefront: membership keyed on shopper and locale | PASS |  |
| spill | query:storefront: locale membership across case variants | PASS |  |
| spill | query:storefront: shopper and staff reviews side by side | PASS |  |
| spill | query:storefront: membership correlated through the storefront alias | PASS |  |
| spill | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| spill | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| spill | query:storefront: membership across a storefront range | PASS |  |
| spill | query:storefront: membership from a grouped, joined list | PASS |  |
| spill | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| spill | query:where: a DATE column against a datetime literal with a time | PASS |  |
| spill | query:where: a DATE range ending on a leap day | PASS |  |
| spill | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| spill | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| spill | query:where: DATE() of a TIMESTAMP | PASS |  |
| spill | query:where: a DATE column against computed text at midnight | PASS |  |
| spill | query:where: a DATE column against computed text with a time | PASS |  |
| spill | query:where: a DATE column equal to computed text with a time | PASS |  |
| spill | query:where: a DATE column in a computed list | PASS |  |
| spill | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| spill | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| spill | query:where: a TIMESTAMP within a computed month | PASS |  |
| spill | query:where: DATETIME(6) between computed bounds | PASS |  |
| spill | query:where: DATETIME(6) against a fractional literal | PASS |  |
| spill | query:where: DECIMAL against a string literal | PASS |  |
| spill | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| spill | query:where: NOT IN with a NULL in the list | PASS |  |
| spill | query:where: null-safe equality on a nullable column | PASS |  |
| spill | query:where: a filter on a virtual generated column | PASS |  |
| spill | query:where: SET membership by FIND_IN_SET | PASS |  |
| spill | query:where: SET equality to a member list | PASS |  |
| spill | query:where: VARBINARY equality to a hex literal | PASS |  |
| spill | query:where: JSON path comparisons | PASS |  |
| spill | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| spill | query:where: OR with a NULL-testing branch | PASS |  |
| spill | query:where: row constructor IN | PASS |  |
| spill | query:where: ALL over a subquery | PASS |  |
| spill | query:where: an unsigned column against a negative literal | PASS |  |
| spill | query:where: a string number against an integer column | PASS |  |
| spill | query:where: a general_ci column under PAD SPACE | PASS |  |
| spill | query:left join counts over the unpaired row | PASS |  |
| spill | query:grouped left join counts over the unpaired row | PASS |  |
| spill | query:row compared with an aggregating subquery | PASS |  |
| spill | query:row compared with an aggregating subquery over no rows | PASS |  |
| spill | query:row compared with a correlated aggregating subquery | PASS |  |
| spill | query:the session database beside a table | PASS |  |
| spill | query:calls by either side: one contact | PASS |  |
| spill | query:calls by either side: two contacts | PASS |  |
| spill | query:calls by either side: a name in every spelling | PASS |  |
| spill | query:calls by either side: a name with trailing spaces | PASS |  |
| spill | query:calls by either side: a contact without a number | PASS |  |
| spill | query:calls by either side: no such contact | PASS |  |
| spill | query:calls by either side: neither contact | PASS |  |
| spill | query:calls by either side: a number nobody called | PASS |  |
| spill | query:calls by either side: text parameters | PASS |  |
| spill | query:calls by either side: a NULL parameter | PASS |  |
| spill | query:calls by either side: a number against text | PASS |  |
| spill | query:calls by either side: lists on both sides | PASS |  |
| spill | query:calls by either side: a third column of another collation | PASS |  |
| spill | query:calls by either side: a third column of integers | PASS |  |
| spill | query:calls by either side: or neither side known | PASS |  |
| spill | query:calls by either side: a filter beside | PASS |  |
| spill | query:calls by either side: the last few | PASS |  |
| spill | query:calls by either side: the last by key | PASS |  |
| spill | query:calls by either side: everyone else | PASS |  |
| spill | query:calls by either side: as plain text | PASS |  |
| spill | service:spill:no table left service unexpectedly | PASS |  |
| pooling | wire:multi-statement-setup-and-results | PASS |  |
| pooling | pool:concurrent-borrows(40 over 4) | PASS |  |
| pooling | pool:prepared-statements | PASS |  |
| pooling | pool:session-state-survives-borrow-like-mysql | PASS |  |
| pooling | converge:Dim | PASS |  |
| pooling | converge:Event | PASS |  |
| pooling | converge:Fact | PASS |  |
| pooling | converge:Person | PASS |  |
| pooling | converge:audit_log | PASS |  |
| pooling | converge:badges | PASS |  |
| pooling | converge:bookings | PASS |  |
| pooling | converge:bundle_products | PASS |  |
| pooling | converge:checkins | PASS |  |
| pooling | converge:counters | PASS |  |
| pooling | converge:customers | PASS |  |
| pooling | converge:documents | PASS |  |
| pooling | converge:flash_sales | PASS |  |
| pooling | converge:listing_entries | PASS |  |
| pooling | converge:listing_groups | PASS |  |
| pooling | converge:marketplaces | PASS |  |
| pooling | converge:order_items | PASS |  |
| pooling | converge:orders | PASS |  |
| pooling | converge:phone_calls | PASS |  |
| pooling | converge:phone_contacts | PASS |  |
| pooling | converge:product_reviews | PASS |  |
| pooling | converge:renamed_target | PASS |  |
| pooling | converge:sellers | PASS |  |
| pooling | converge:shipments | PASS |  |
| pooling | converge:staff | PASS |  |
| pooling | converge:storefront_followers | PASS |  |
| pooling | converge:storefronts | PASS |  |
| pooling | converge:information_schema.columns | PASS |  |
| pooling | query:composite: one first part, ordered by the second | PASS |  |
| pooling | query:composite: grouped by the first part | PASS |  |
| pooling | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| pooling | query:composite: a range on the first part with a filter on the second | PASS |  |
| pooling | query:composite: descending key order with a limit | PASS |  |
| pooling | query:composite: nulls in a non-key column under the key order | PASS |  |
| pooling | query:composite: text-led key, one tenant and a user range | PASS |  |
| pooling | query:composite: text-led key grouped by its first part | PASS |  |
| pooling | query:composite: join on two columns across both composite tables | PASS |  |
| pooling | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| pooling | query:conformance: mixed-collation double grouping | PASS |  |
| pooling | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| pooling | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| pooling | query:conformance: case-variant code grouping | PASS |  |
| pooling | query:conformance: anti-join finds the event-less dimension | PASS |  |
| pooling | query:conformance: nullable join key NULL-extends | PASS |  |
| pooling | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| pooling | query:conformance: date bucketing over the fact table | PASS |  |
| pooling | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| pooling | query:point lookup by key | PASS |  |
| pooling | query:range scan with compound predicate | PASS |  |
| pooling | query:inner join with aggregation | PASS |  |
| pooling | query:join with a residual comparison between both inputs | PASS |  |
| pooling | query:left join keeps rows whose only matches fail the residual | PASS |  |
| pooling | query:residual comparison through coalesce on a nullable column | PASS |  |
| pooling | query:created-by and updated-by resolve through separate aliases | PASS |  |
| pooling | query:alias pair with the join order reversed | PASS |  |
| pooling | query:four aliases of one table joined in a chain | PASS |  |
| pooling | query:self-join with a single-side predicate in the ON clause | PASS |  |
| pooling | query:self-join manager chain preserves the roots | PASS |  |
| pooling | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| pooling | query:aliases stay distinct when the empty side joins first | PASS |  |
| pooling | query:left join preserves unmatched rows | PASS |  |
| pooling | query:right join preserves unmatched rows | PASS |  |
| pooling | query:three-way join through items | PASS |  |
| pooling | query:union all across sources | PASS |  |
| pooling | query:intersect customer identifiers | PASS |  |
| pooling | query:except customer identifiers | PASS |  |
| pooling | query:order by an expression over an aggregate | PASS |  |
| pooling | query:order by a tree over several aggregates | PASS |  |
| pooling | query:order by an aggregate absent from the select list | PASS |  |
| pooling | query:group by with having | PASS |  |
| pooling | query:conditional decimal sum keeps the fraction | PASS |  |
| pooling | query:distinct count and min max | PASS |  |
| pooling | query:uncorrelated in-subquery | PASS |  |
| pooling | query:correlated exists with inner predicate | PASS |  |
| pooling | query:correlated scalar aggregate | PASS |  |
| pooling | query:correlated scalar unique lookup | PASS |  |
| pooling | query:scalar subquery threshold | PASS |  |
| pooling | query:non-recursive cte | PASS |  |
| pooling | query:bounded recursive cte | PASS |  |
| pooling | query:date bucketing | PASS |  |
| pooling | query:string functions and like | PASS |  |
| pooling | query:looker symmetric key helpers | PASS |  |
| pooling | query:json constructor preserves json versus text | PASS |  |
| pooling | query:json aggregate embeds documents | PASS |  |
| pooling | query:regular expression read transforms | PASS |  |
| pooling | query:case expression buckets | PASS |  |
| pooling | query:null handling | PASS |  |
| pooling | query:coalesce and ifnull | PASS |  |
| pooling | query:enum and set filters | PASS |  |
| pooling | query:unsigned boundary readback | PASS |  |
| pooling | query:json: a stored document reads back as the text the source stores | PASS |  |
| pooling | query:derived table | PASS |  |
| pooling | query:group_concat single expression | PASS |  |
| pooling | query:window ranking per group | PASS |  |
| pooling | query:window share of total over grouped output | PASS |  |
| pooling | query:window running total | PASS |  |
| pooling | query:decimal column average beyond simple sum | PASS |  |
| pooling | query:computed decimal rounds negative digits half away from zero | PASS |  |
| pooling | query:json extract filter on customer meta | PASS |  |
| pooling | query:fan-out join group concat line products | PASS |  |
| pooling | query:outer join customers without recent orders | PASS |  |
| pooling | query:set op union distinct tiers and statuses | PASS |  |
| pooling | query:temporal convert and date_format grain | PASS |  |
| pooling | query:correlated not exists open orders | PASS |  |
| pooling | query:window lag payment-shaped totals | PASS |  |
| pooling | query:multi-key join items to orders | PASS |  |
| pooling | query:between and null-safe coalesce on balance | PASS |  |
| pooling | query:intersect all-style customer buyers | PASS |  |
| pooling | query:derived table status revenue share | PASS |  |
| pooling | query:general_ci: equality folds ASCII case | PASS |  |
| pooling | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| pooling | query:unicode_ci: equality folds case and accents | PASS |  |
| pooling | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| pooling | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| pooling | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| pooling | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| pooling | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| pooling | query:unicode_ci: joining on a collated column | PASS |  |
| pooling | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| pooling | query:unicode_ci: extremes follow the collation | PASS |  |
| pooling | query:unicode_ci: IN membership uses the collation | PASS |  |
| pooling | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| pooling | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| pooling | query:general_ci: every supplementary character compares equal | PASS |  |
| pooling | query:general_ci: grouping partitions by collated equality | PASS |  |
| pooling | query:general_ci: ordering follows the collation, not code points | PASS |  |
| pooling | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| pooling | query:general_ci: joining on a collated column | PASS |  |
| pooling | query:general_ci: representative spelling of a collated group | PASS |  |
| pooling | query:general_ci: mixing collations across separate comparisons | PASS |  |
| pooling | query:enum: order by ascends by declared ordinal | PASS |  |
| pooling | query:enum: order by descends by declared ordinal | PASS |  |
| pooling | query:enum: min and max compare as strings | PASS |  |
| pooling | query:enum: a greater-than range compares as strings | PASS |  |
| pooling | query:enum: a less-than range compares as strings | PASS |  |
| pooling | query:enum: between compares as strings | PASS |  |
| pooling | query:enum: distinct orders by ordinal | PASS |  |
| pooling | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| pooling | query:enum: a window order walks the ordinal | PASS |  |
| pooling | query:collation: mixed grouping answers with per-key folds | PASS |  |
| pooling | query:collation: distinct counts fold per column collation | PASS |  |
| pooling | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| pooling | query:set: order by walks the member bitmask | PASS |  |
| pooling | query:set: grouping orders groups by bitmask | PASS |  |
| pooling | query:enum: the empty member groups by its ordinal | PASS |  |
| pooling | query:enum: the empty member sorts by its ordinal | PASS |  |
| pooling | query:enum: the empty member is selectable by text | PASS |  |
| pooling | query:geometry: hex round-trips the internal format | PASS |  |
| pooling | query:geometry: byte length includes the srid prefix | PASS |  |
| pooling | query:geometry: null routes filter and count | PASS |  |
| pooling | query:geometry: spatial functions read replicated geometry | PASS |  |
| pooling | query:geometry: spatial predicates filter replicated rows | PASS |  |
| pooling | query:set: find_in_set filters by membership | PASS |  |
| pooling | query:set: equality is literal, not member-normalized | PASS |  |
| pooling | query:set: distinct values walk the bitmask including empty | PASS |  |
| pooling | query:set: grouped counts order by bitmask not text | PASS |  |
| pooling | query:set: a range predicate compares the bitmask | PASS |  |
| pooling | query:star: fact with dimension and two audit persons | PASS |  |
| pooling | query:star: five-alias chain fans out through events | PASS |  |
| pooling | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| pooling | query:star: five tables bridge the shop and the star | PASS |  |
| pooling | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| pooling | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| pooling | query:json: length and keys survive null documents | PASS |  |
| pooling | query:json: contains_path filters the documented rows | PASS |  |
| pooling | query:json: json_value reads a scalar with sql semantics | PASS |  |
| pooling | query:json: object construction embeds an extracted scalar | PASS |  |
| pooling | query:json: search locates a literal value | PASS |  |
| pooling | query:json: grouping by an extracted scalar | PASS |  |
| pooling | query:json: merge_patch overlays and reads back | PASS |  |
| pooling | query:temporal: quarter, weekday and name grains agree | PASS |  |
| pooling | query:temporal: month-end bucketing via last_day | PASS |  |
| pooling | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| pooling | query:temporal: datetime range keeps the year window | PASS |  |
| pooling | query:temporal: date_sub bound in the predicate | PASS |  |
| pooling | query:temporal: year-month split grouping | PASS |  |
| pooling | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| pooling | query:regex: substr extracts the mail domain | PASS |  |
| pooling | query:regex: the REGEXP operator anchors a class | PASS |  |
| pooling | query:regex: replace folds suffix classes before grouping | PASS |  |
| pooling | query:bi metabase: month grain through convert_tz | PASS |  |
| pooling | query:bi metabase: iso week bucketing | PASS |  |
| pooling | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| pooling | query:bi metabase: previous-period revenue window | PASS |  |
| pooling | query:bi superset: week-start grain with a rolling average | PASS |  |
| pooling | query:bi superset: running total over grouped revenue | PASS |  |
| pooling | query:bi superset: lag and lead against a named window | PASS |  |
| pooling | query:bi superset: quartile counts from ntile | PASS |  |
| pooling | query:bi superset: first and last value over an unbounded frame | PASS |  |
| pooling | query:bi superset: compound interval grains | PASS |  |
| pooling | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| pooling | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| pooling | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| pooling | query:bi looker: the grouped primary key determines the row | PASS |  |
| pooling | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| pooling | query:bi tableau: explicit cast ladder | PASS |  |
| pooling | query:bi tableau: the stddev and variance family | PASS |  |
| pooling | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| pooling | query:bi shared: substring_index dimension cleanup | PASS |  |
| pooling | query:bi shared: json validity and typed path filter | PASS |  |
| pooling | query:bi shared: contains_path over several paths at once | PASS |  |
| pooling | query:bi shared: maketime from extracted parts | PASS |  |
| pooling | query:bi shared: extract year_month grouping | PASS |  |
| pooling | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| pooling | query:staff: three-level management chain with an inactive tail | PASS |  |
| pooling | query:staff: active split with id extremes | PASS |  |
| pooling | query:counters: full unsigned ladder readback | PASS |  |
| pooling | query:counters: greatest and least across widths | PASS |  |
| pooling | query:dim: enum status split | PASS |  |
| pooling | query:dim: pattern filter across collated columns | PASS |  |
| pooling | query:person: anti-join finds owners without facts | PASS |  |
| pooling | query:person: created-fact counts through a scalar subquery | PASS |  |
| pooling | query:event: lag over per-dimension timelines | PASS |  |
| pooling | query:event: daily grain per dimension code | PASS |  |
| pooling | query:order_items: product rollup without the orders table | PASS |  |
| pooling | query:shipments: carrier value through the items bridge | PASS |  |
| pooling | query:json: distinct case variants survive a derived table | PASS |  |
| pooling | query:storefront: monthly reviewed and expected per seller | PASS |  |
| pooling | query:storefront: the per-sale rows under the report | PASS |  |
| pooling | query:storefront: rows, matches and rating sum per sale | PASS |  |
| pooling | query:storefront: the same membership written as EXISTS | PASS |  |
| pooling | query:storefront: membership under a RIGHT JOIN | PASS |  |
| pooling | query:storefront: membership keyed on shopper and locale | PASS |  |
| pooling | query:storefront: locale membership across case variants | PASS |  |
| pooling | query:storefront: shopper and staff reviews side by side | PASS |  |
| pooling | query:storefront: membership correlated through the storefront alias | PASS |  |
| pooling | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| pooling | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| pooling | query:storefront: membership across a storefront range | PASS |  |
| pooling | query:storefront: membership from a grouped, joined list | PASS |  |
| pooling | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| pooling | query:where: a DATE column against a datetime literal with a time | PASS |  |
| pooling | query:where: a DATE range ending on a leap day | PASS |  |
| pooling | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| pooling | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| pooling | query:where: DATE() of a TIMESTAMP | PASS |  |
| pooling | query:where: a DATE column against computed text at midnight | PASS |  |
| pooling | query:where: a DATE column against computed text with a time | PASS |  |
| pooling | query:where: a DATE column equal to computed text with a time | PASS |  |
| pooling | query:where: a DATE column in a computed list | PASS |  |
| pooling | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| pooling | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| pooling | query:where: a TIMESTAMP within a computed month | PASS |  |
| pooling | query:where: DATETIME(6) between computed bounds | PASS |  |
| pooling | query:where: DATETIME(6) against a fractional literal | PASS |  |
| pooling | query:where: DECIMAL against a string literal | PASS |  |
| pooling | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| pooling | query:where: NOT IN with a NULL in the list | PASS |  |
| pooling | query:where: null-safe equality on a nullable column | PASS |  |
| pooling | query:where: a filter on a virtual generated column | PASS |  |
| pooling | query:where: SET membership by FIND_IN_SET | PASS |  |
| pooling | query:where: SET equality to a member list | PASS |  |
| pooling | query:where: VARBINARY equality to a hex literal | PASS |  |
| pooling | query:where: JSON path comparisons | PASS |  |
| pooling | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| pooling | query:where: OR with a NULL-testing branch | PASS |  |
| pooling | query:where: row constructor IN | PASS |  |
| pooling | query:where: ALL over a subquery | PASS |  |
| pooling | query:where: an unsigned column against a negative literal | PASS |  |
| pooling | query:where: a string number against an integer column | PASS |  |
| pooling | query:where: a general_ci column under PAD SPACE | PASS |  |
| pooling | query:left join counts over the unpaired row | PASS |  |
| pooling | query:grouped left join counts over the unpaired row | PASS |  |
| pooling | query:row compared with an aggregating subquery | PASS |  |
| pooling | query:row compared with an aggregating subquery over no rows | PASS |  |
| pooling | query:row compared with a correlated aggregating subquery | PASS |  |
| pooling | query:the session database beside a table | PASS |  |
| pooling | query:calls by either side: one contact | PASS |  |
| pooling | query:calls by either side: two contacts | PASS |  |
| pooling | query:calls by either side: a name in every spelling | PASS |  |
| pooling | query:calls by either side: a name with trailing spaces | PASS |  |
| pooling | query:calls by either side: a contact without a number | PASS |  |
| pooling | query:calls by either side: no such contact | PASS |  |
| pooling | query:calls by either side: neither contact | PASS |  |
| pooling | query:calls by either side: a number nobody called | PASS |  |
| pooling | query:calls by either side: text parameters | PASS |  |
| pooling | query:calls by either side: a NULL parameter | PASS |  |
| pooling | query:calls by either side: a number against text | PASS |  |
| pooling | query:calls by either side: lists on both sides | PASS |  |
| pooling | query:calls by either side: a third column of another collation | PASS |  |
| pooling | query:calls by either side: a third column of integers | PASS |  |
| pooling | query:calls by either side: or neither side known | PASS |  |
| pooling | query:calls by either side: a filter beside | PASS |  |
| pooling | query:calls by either side: the last few | PASS |  |
| pooling | query:calls by either side: the last by key | PASS |  |
| pooling | query:calls by either side: everyone else | PASS |  |
| pooling | query:calls by either side: as plain text | PASS |  |
| pooling | service:pooling:no table left service unexpectedly | PASS |  |
| local-database | create table returns an OK packet | PASS |  |
| local-database | insert reports its affected rows | PASS |  |
| local-database | the rows read back through the same connection | PASS |  |
| local-database | aggregates and predicates work on a local table | PASS |  |
| local-database | duplicate key is 1062 | PASS |  |
| local-database | existing table is 1050 | PASS |  |
| local-database | not-null violation is 1048 | PASS |  |
| local-database | unknown table is 1146 | PASS |  |
| local-database | unknown column is 1054 | PASS |  |
| local-database | BEGIN is refused on a local database | PASS |  |
| local-database | START TRANSACTION is refused on a local database | PASS |  |
| local-database | COMMIT is refused on a local database | PASS |  |
| local-database | ROLLBACK is refused on a local database | PASS |  |
| local-database | SET autocommit = 0 is refused on a local database | PASS |  |
| local-database | the rows an autocommit committed survive a ROLLBACK | PASS |  |
| local-database | a replicated database keeps the transaction no-op | PASS |  |
| local-database | a refused write leaves the table unchanged | PASS |  |
| local-database | the replicated database still refuses writes | PASS |  |
| local-database | a local database is not scheduled for replication | PASS |  |
| local-database | converge:Dim | PASS |  |
| local-database | converge:Event | PASS |  |
| local-database | converge:Fact | PASS |  |
| local-database | converge:Person | PASS |  |
| local-database | converge:audit_log | PASS |  |
| local-database | converge:badges | PASS |  |
| local-database | converge:bookings | PASS |  |
| local-database | converge:bundle_products | PASS |  |
| local-database | converge:checkins | PASS |  |
| local-database | converge:counters | PASS |  |
| local-database | converge:customers | PASS |  |
| local-database | converge:documents | PASS |  |
| local-database | converge:flash_sales | PASS |  |
| local-database | converge:listing_entries | PASS |  |
| local-database | converge:listing_groups | PASS |  |
| local-database | converge:marketplaces | PASS |  |
| local-database | converge:order_items | PASS |  |
| local-database | converge:orders | PASS |  |
| local-database | converge:phone_calls | PASS |  |
| local-database | converge:phone_contacts | PASS |  |
| local-database | converge:product_reviews | PASS |  |
| local-database | converge:renamed_target | PASS |  |
| local-database | converge:sellers | PASS |  |
| local-database | converge:shipments | PASS |  |
| local-database | converge:staff | PASS |  |
| local-database | converge:storefront_followers | PASS |  |
| local-database | converge:storefronts | PASS |  |
| local-database | converge:information_schema.columns | PASS |  |
| local-database | query:composite: one first part, ordered by the second | PASS |  |
| local-database | query:composite: grouped by the first part | PASS |  |
| local-database | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| local-database | query:composite: a range on the first part with a filter on the second | PASS |  |
| local-database | query:composite: descending key order with a limit | PASS |  |
| local-database | query:composite: nulls in a non-key column under the key order | PASS |  |
| local-database | query:composite: text-led key, one tenant and a user range | PASS |  |
| local-database | query:composite: text-led key grouped by its first part | PASS |  |
| local-database | query:composite: join on two columns across both composite tables | PASS |  |
| local-database | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| local-database | query:conformance: mixed-collation double grouping | PASS |  |
| local-database | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| local-database | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| local-database | query:conformance: case-variant code grouping | PASS |  |
| local-database | query:conformance: anti-join finds the event-less dimension | PASS |  |
| local-database | query:conformance: nullable join key NULL-extends | PASS |  |
| local-database | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| local-database | query:conformance: date bucketing over the fact table | PASS |  |
| local-database | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| local-database | query:point lookup by key | PASS |  |
| local-database | query:range scan with compound predicate | PASS |  |
| local-database | query:inner join with aggregation | PASS |  |
| local-database | query:join with a residual comparison between both inputs | PASS |  |
| local-database | query:left join keeps rows whose only matches fail the residual | PASS |  |
| local-database | query:residual comparison through coalesce on a nullable column | PASS |  |
| local-database | query:created-by and updated-by resolve through separate aliases | PASS |  |
| local-database | query:alias pair with the join order reversed | PASS |  |
| local-database | query:four aliases of one table joined in a chain | PASS |  |
| local-database | query:self-join with a single-side predicate in the ON clause | PASS |  |
| local-database | query:self-join manager chain preserves the roots | PASS |  |
| local-database | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| local-database | query:aliases stay distinct when the empty side joins first | PASS |  |
| local-database | query:left join preserves unmatched rows | PASS |  |
| local-database | query:right join preserves unmatched rows | PASS |  |
| local-database | query:three-way join through items | PASS |  |
| local-database | query:union all across sources | PASS |  |
| local-database | query:intersect customer identifiers | PASS |  |
| local-database | query:except customer identifiers | PASS |  |
| local-database | query:order by an expression over an aggregate | PASS |  |
| local-database | query:order by a tree over several aggregates | PASS |  |
| local-database | query:order by an aggregate absent from the select list | PASS |  |
| local-database | query:group by with having | PASS |  |
| local-database | query:conditional decimal sum keeps the fraction | PASS |  |
| local-database | query:distinct count and min max | PASS |  |
| local-database | query:uncorrelated in-subquery | PASS |  |
| local-database | query:correlated exists with inner predicate | PASS |  |
| local-database | query:correlated scalar aggregate | PASS |  |
| local-database | query:correlated scalar unique lookup | PASS |  |
| local-database | query:scalar subquery threshold | PASS |  |
| local-database | query:non-recursive cte | PASS |  |
| local-database | query:bounded recursive cte | PASS |  |
| local-database | query:date bucketing | PASS |  |
| local-database | query:string functions and like | PASS |  |
| local-database | query:looker symmetric key helpers | PASS |  |
| local-database | query:json constructor preserves json versus text | PASS |  |
| local-database | query:json aggregate embeds documents | PASS |  |
| local-database | query:regular expression read transforms | PASS |  |
| local-database | query:case expression buckets | PASS |  |
| local-database | query:null handling | PASS |  |
| local-database | query:coalesce and ifnull | PASS |  |
| local-database | query:enum and set filters | PASS |  |
| local-database | query:unsigned boundary readback | PASS |  |
| local-database | query:json: a stored document reads back as the text the source stores | PASS |  |
| local-database | query:derived table | PASS |  |
| local-database | query:group_concat single expression | PASS |  |
| local-database | query:window ranking per group | PASS |  |
| local-database | query:window share of total over grouped output | PASS |  |
| local-database | query:window running total | PASS |  |
| local-database | query:decimal column average beyond simple sum | PASS |  |
| local-database | query:computed decimal rounds negative digits half away from zero | PASS |  |
| local-database | query:json extract filter on customer meta | PASS |  |
| local-database | query:fan-out join group concat line products | PASS |  |
| local-database | query:outer join customers without recent orders | PASS |  |
| local-database | query:set op union distinct tiers and statuses | PASS |  |
| local-database | query:temporal convert and date_format grain | PASS |  |
| local-database | query:correlated not exists open orders | PASS |  |
| local-database | query:window lag payment-shaped totals | PASS |  |
| local-database | query:multi-key join items to orders | PASS |  |
| local-database | query:between and null-safe coalesce on balance | PASS |  |
| local-database | query:intersect all-style customer buyers | PASS |  |
| local-database | query:derived table status revenue share | PASS |  |
| local-database | query:general_ci: equality folds ASCII case | PASS |  |
| local-database | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| local-database | query:unicode_ci: equality folds case and accents | PASS |  |
| local-database | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| local-database | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| local-database | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| local-database | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| local-database | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| local-database | query:unicode_ci: joining on a collated column | PASS |  |
| local-database | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| local-database | query:unicode_ci: extremes follow the collation | PASS |  |
| local-database | query:unicode_ci: IN membership uses the collation | PASS |  |
| local-database | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| local-database | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| local-database | query:general_ci: every supplementary character compares equal | PASS |  |
| local-database | query:general_ci: grouping partitions by collated equality | PASS |  |
| local-database | query:general_ci: ordering follows the collation, not code points | PASS |  |
| local-database | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| local-database | query:general_ci: joining on a collated column | PASS |  |
| local-database | query:general_ci: representative spelling of a collated group | PASS |  |
| local-database | query:general_ci: mixing collations across separate comparisons | PASS |  |
| local-database | query:enum: order by ascends by declared ordinal | PASS |  |
| local-database | query:enum: order by descends by declared ordinal | PASS |  |
| local-database | query:enum: min and max compare as strings | PASS |  |
| local-database | query:enum: a greater-than range compares as strings | PASS |  |
| local-database | query:enum: a less-than range compares as strings | PASS |  |
| local-database | query:enum: between compares as strings | PASS |  |
| local-database | query:enum: distinct orders by ordinal | PASS |  |
| local-database | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| local-database | query:enum: a window order walks the ordinal | PASS |  |
| local-database | query:collation: mixed grouping answers with per-key folds | PASS |  |
| local-database | query:collation: distinct counts fold per column collation | PASS |  |
| local-database | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| local-database | query:set: order by walks the member bitmask | PASS |  |
| local-database | query:set: grouping orders groups by bitmask | PASS |  |
| local-database | query:enum: the empty member groups by its ordinal | PASS |  |
| local-database | query:enum: the empty member sorts by its ordinal | PASS |  |
| local-database | query:enum: the empty member is selectable by text | PASS |  |
| local-database | query:geometry: hex round-trips the internal format | PASS |  |
| local-database | query:geometry: byte length includes the srid prefix | PASS |  |
| local-database | query:geometry: null routes filter and count | PASS |  |
| local-database | query:geometry: spatial functions read replicated geometry | PASS |  |
| local-database | query:geometry: spatial predicates filter replicated rows | PASS |  |
| local-database | query:set: find_in_set filters by membership | PASS |  |
| local-database | query:set: equality is literal, not member-normalized | PASS |  |
| local-database | query:set: distinct values walk the bitmask including empty | PASS |  |
| local-database | query:set: grouped counts order by bitmask not text | PASS |  |
| local-database | query:set: a range predicate compares the bitmask | PASS |  |
| local-database | query:star: fact with dimension and two audit persons | PASS |  |
| local-database | query:star: five-alias chain fans out through events | PASS |  |
| local-database | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| local-database | query:star: five tables bridge the shop and the star | PASS |  |
| local-database | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| local-database | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| local-database | query:json: length and keys survive null documents | PASS |  |
| local-database | query:json: contains_path filters the documented rows | PASS |  |
| local-database | query:json: json_value reads a scalar with sql semantics | PASS |  |
| local-database | query:json: object construction embeds an extracted scalar | PASS |  |
| local-database | query:json: search locates a literal value | PASS |  |
| local-database | query:json: grouping by an extracted scalar | PASS |  |
| local-database | query:json: merge_patch overlays and reads back | PASS |  |
| local-database | query:temporal: quarter, weekday and name grains agree | PASS |  |
| local-database | query:temporal: month-end bucketing via last_day | PASS |  |
| local-database | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| local-database | query:temporal: datetime range keeps the year window | PASS |  |
| local-database | query:temporal: date_sub bound in the predicate | PASS |  |
| local-database | query:temporal: year-month split grouping | PASS |  |
| local-database | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| local-database | query:regex: substr extracts the mail domain | PASS |  |
| local-database | query:regex: the REGEXP operator anchors a class | PASS |  |
| local-database | query:regex: replace folds suffix classes before grouping | PASS |  |
| local-database | query:bi metabase: month grain through convert_tz | PASS |  |
| local-database | query:bi metabase: iso week bucketing | PASS |  |
| local-database | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| local-database | query:bi metabase: previous-period revenue window | PASS |  |
| local-database | query:bi superset: week-start grain with a rolling average | PASS |  |
| local-database | query:bi superset: running total over grouped revenue | PASS |  |
| local-database | query:bi superset: lag and lead against a named window | PASS |  |
| local-database | query:bi superset: quartile counts from ntile | PASS |  |
| local-database | query:bi superset: first and last value over an unbounded frame | PASS |  |
| local-database | query:bi superset: compound interval grains | PASS |  |
| local-database | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| local-database | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| local-database | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| local-database | query:bi looker: the grouped primary key determines the row | PASS |  |
| local-database | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| local-database | query:bi tableau: explicit cast ladder | PASS |  |
| local-database | query:bi tableau: the stddev and variance family | PASS |  |
| local-database | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| local-database | query:bi shared: substring_index dimension cleanup | PASS |  |
| local-database | query:bi shared: json validity and typed path filter | PASS |  |
| local-database | query:bi shared: contains_path over several paths at once | PASS |  |
| local-database | query:bi shared: maketime from extracted parts | PASS |  |
| local-database | query:bi shared: extract year_month grouping | PASS |  |
| local-database | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| local-database | query:staff: three-level management chain with an inactive tail | PASS |  |
| local-database | query:staff: active split with id extremes | PASS |  |
| local-database | query:counters: full unsigned ladder readback | PASS |  |
| local-database | query:counters: greatest and least across widths | PASS |  |
| local-database | query:dim: enum status split | PASS |  |
| local-database | query:dim: pattern filter across collated columns | PASS |  |
| local-database | query:person: anti-join finds owners without facts | PASS |  |
| local-database | query:person: created-fact counts through a scalar subquery | PASS |  |
| local-database | query:event: lag over per-dimension timelines | PASS |  |
| local-database | query:event: daily grain per dimension code | PASS |  |
| local-database | query:order_items: product rollup without the orders table | PASS |  |
| local-database | query:shipments: carrier value through the items bridge | PASS |  |
| local-database | query:json: distinct case variants survive a derived table | PASS |  |
| local-database | query:storefront: monthly reviewed and expected per seller | PASS |  |
| local-database | query:storefront: the per-sale rows under the report | PASS |  |
| local-database | query:storefront: rows, matches and rating sum per sale | PASS |  |
| local-database | query:storefront: the same membership written as EXISTS | PASS |  |
| local-database | query:storefront: membership under a RIGHT JOIN | PASS |  |
| local-database | query:storefront: membership keyed on shopper and locale | PASS |  |
| local-database | query:storefront: locale membership across case variants | PASS |  |
| local-database | query:storefront: shopper and staff reviews side by side | PASS |  |
| local-database | query:storefront: membership correlated through the storefront alias | PASS |  |
| local-database | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| local-database | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| local-database | query:storefront: membership across a storefront range | PASS |  |
| local-database | query:storefront: membership from a grouped, joined list | PASS |  |
| local-database | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| local-database | query:where: a DATE column against a datetime literal with a time | PASS |  |
| local-database | query:where: a DATE range ending on a leap day | PASS |  |
| local-database | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| local-database | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| local-database | query:where: DATE() of a TIMESTAMP | PASS |  |
| local-database | query:where: a DATE column against computed text at midnight | PASS |  |
| local-database | query:where: a DATE column against computed text with a time | PASS |  |
| local-database | query:where: a DATE column equal to computed text with a time | PASS |  |
| local-database | query:where: a DATE column in a computed list | PASS |  |
| local-database | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| local-database | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| local-database | query:where: a TIMESTAMP within a computed month | PASS |  |
| local-database | query:where: DATETIME(6) between computed bounds | PASS |  |
| local-database | query:where: DATETIME(6) against a fractional literal | PASS |  |
| local-database | query:where: DECIMAL against a string literal | PASS |  |
| local-database | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| local-database | query:where: NOT IN with a NULL in the list | PASS |  |
| local-database | query:where: null-safe equality on a nullable column | PASS |  |
| local-database | query:where: a filter on a virtual generated column | PASS |  |
| local-database | query:where: SET membership by FIND_IN_SET | PASS |  |
| local-database | query:where: SET equality to a member list | PASS |  |
| local-database | query:where: VARBINARY equality to a hex literal | PASS |  |
| local-database | query:where: JSON path comparisons | PASS |  |
| local-database | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| local-database | query:where: OR with a NULL-testing branch | PASS |  |
| local-database | query:where: row constructor IN | PASS |  |
| local-database | query:where: ALL over a subquery | PASS |  |
| local-database | query:where: an unsigned column against a negative literal | PASS |  |
| local-database | query:where: a string number against an integer column | PASS |  |
| local-database | query:where: a general_ci column under PAD SPACE | PASS |  |
| local-database | query:left join counts over the unpaired row | PASS |  |
| local-database | query:grouped left join counts over the unpaired row | PASS |  |
| local-database | query:row compared with an aggregating subquery | PASS |  |
| local-database | query:row compared with an aggregating subquery over no rows | PASS |  |
| local-database | query:row compared with a correlated aggregating subquery | PASS |  |
| local-database | query:the session database beside a table | PASS |  |
| local-database | query:calls by either side: one contact | PASS |  |
| local-database | query:calls by either side: two contacts | PASS |  |
| local-database | query:calls by either side: a name in every spelling | PASS |  |
| local-database | query:calls by either side: a name with trailing spaces | PASS |  |
| local-database | query:calls by either side: a contact without a number | PASS |  |
| local-database | query:calls by either side: no such contact | PASS |  |
| local-database | query:calls by either side: neither contact | PASS |  |
| local-database | query:calls by either side: a number nobody called | PASS |  |
| local-database | query:calls by either side: text parameters | PASS |  |
| local-database | query:calls by either side: a NULL parameter | PASS |  |
| local-database | query:calls by either side: a number against text | PASS |  |
| local-database | query:calls by either side: lists on both sides | PASS |  |
| local-database | query:calls by either side: a third column of another collation | PASS |  |
| local-database | query:calls by either side: a third column of integers | PASS |  |
| local-database | query:calls by either side: or neither side known | PASS |  |
| local-database | query:calls by either side: a filter beside | PASS |  |
| local-database | query:calls by either side: the last few | PASS |  |
| local-database | query:calls by either side: the last by key | PASS |  |
| local-database | query:calls by either side: everyone else | PASS |  |
| local-database | query:calls by either side: as plain text | PASS |  |
| local-database | service:local-database:no table left service unexpectedly | PASS |  |
| restart | local:rows survive a SIGKILL | PASS |  |
| restart | converge:Dim | PASS |  |
| restart | converge:Event | PASS |  |
| restart | converge:Fact | PASS |  |
| restart | converge:Person | PASS |  |
| restart | converge:audit_log | PASS |  |
| restart | converge:badges | PASS |  |
| restart | converge:bookings | PASS |  |
| restart | converge:bundle_products | PASS |  |
| restart | converge:checkins | PASS |  |
| restart | converge:counters | PASS |  |
| restart | converge:customers | PASS |  |
| restart | converge:documents | PASS |  |
| restart | converge:flash_sales | PASS |  |
| restart | converge:listing_entries | PASS |  |
| restart | converge:listing_groups | PASS |  |
| restart | converge:marketplaces | PASS |  |
| restart | converge:order_items | PASS |  |
| restart | converge:orders | PASS |  |
| restart | converge:phone_calls | PASS |  |
| restart | converge:phone_contacts | PASS |  |
| restart | converge:product_reviews | PASS |  |
| restart | converge:renamed_target | PASS |  |
| restart | converge:sellers | PASS |  |
| restart | converge:shipments | PASS |  |
| restart | converge:staff | PASS |  |
| restart | converge:storefront_followers | PASS |  |
| restart | converge:storefronts | PASS |  |
| restart | converge:information_schema.columns | PASS |  |
| restart | query:composite: one first part, ordered by the second | PASS |  |
| restart | query:composite: grouped by the first part | PASS |  |
| restart | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| restart | query:composite: a range on the first part with a filter on the second | PASS |  |
| restart | query:composite: descending key order with a limit | PASS |  |
| restart | query:composite: nulls in a non-key column under the key order | PASS |  |
| restart | query:composite: text-led key, one tenant and a user range | PASS |  |
| restart | query:composite: text-led key grouped by its first part | PASS |  |
| restart | query:composite: join on two columns across both composite tables | PASS |  |
| restart | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| restart | query:conformance: mixed-collation double grouping | PASS |  |
| restart | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| restart | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| restart | query:conformance: case-variant code grouping | PASS |  |
| restart | query:conformance: anti-join finds the event-less dimension | PASS |  |
| restart | query:conformance: nullable join key NULL-extends | PASS |  |
| restart | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| restart | query:conformance: date bucketing over the fact table | PASS |  |
| restart | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| restart | query:point lookup by key | PASS |  |
| restart | query:range scan with compound predicate | PASS |  |
| restart | query:inner join with aggregation | PASS |  |
| restart | query:join with a residual comparison between both inputs | PASS |  |
| restart | query:left join keeps rows whose only matches fail the residual | PASS |  |
| restart | query:residual comparison through coalesce on a nullable column | PASS |  |
| restart | query:created-by and updated-by resolve through separate aliases | PASS |  |
| restart | query:alias pair with the join order reversed | PASS |  |
| restart | query:four aliases of one table joined in a chain | PASS |  |
| restart | query:self-join with a single-side predicate in the ON clause | PASS |  |
| restart | query:self-join manager chain preserves the roots | PASS |  |
| restart | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| restart | query:aliases stay distinct when the empty side joins first | PASS |  |
| restart | query:left join preserves unmatched rows | PASS |  |
| restart | query:right join preserves unmatched rows | PASS |  |
| restart | query:three-way join through items | PASS |  |
| restart | query:union all across sources | PASS |  |
| restart | query:intersect customer identifiers | PASS |  |
| restart | query:except customer identifiers | PASS |  |
| restart | query:order by an expression over an aggregate | PASS |  |
| restart | query:order by a tree over several aggregates | PASS |  |
| restart | query:order by an aggregate absent from the select list | PASS |  |
| restart | query:group by with having | PASS |  |
| restart | query:conditional decimal sum keeps the fraction | PASS |  |
| restart | query:distinct count and min max | PASS |  |
| restart | query:uncorrelated in-subquery | PASS |  |
| restart | query:correlated exists with inner predicate | PASS |  |
| restart | query:correlated scalar aggregate | PASS |  |
| restart | query:correlated scalar unique lookup | PASS |  |
| restart | query:scalar subquery threshold | PASS |  |
| restart | query:non-recursive cte | PASS |  |
| restart | query:bounded recursive cte | PASS |  |
| restart | query:date bucketing | PASS |  |
| restart | query:string functions and like | PASS |  |
| restart | query:looker symmetric key helpers | PASS |  |
| restart | query:json constructor preserves json versus text | PASS |  |
| restart | query:json aggregate embeds documents | PASS |  |
| restart | query:regular expression read transforms | PASS |  |
| restart | query:case expression buckets | PASS |  |
| restart | query:null handling | PASS |  |
| restart | query:coalesce and ifnull | PASS |  |
| restart | query:enum and set filters | PASS |  |
| restart | query:unsigned boundary readback | PASS |  |
| restart | query:json: a stored document reads back as the text the source stores | PASS |  |
| restart | query:derived table | PASS |  |
| restart | query:group_concat single expression | PASS |  |
| restart | query:window ranking per group | PASS |  |
| restart | query:window share of total over grouped output | PASS |  |
| restart | query:window running total | PASS |  |
| restart | query:decimal column average beyond simple sum | PASS |  |
| restart | query:computed decimal rounds negative digits half away from zero | PASS |  |
| restart | query:json extract filter on customer meta | PASS |  |
| restart | query:fan-out join group concat line products | PASS |  |
| restart | query:outer join customers without recent orders | PASS |  |
| restart | query:set op union distinct tiers and statuses | PASS |  |
| restart | query:temporal convert and date_format grain | PASS |  |
| restart | query:correlated not exists open orders | PASS |  |
| restart | query:window lag payment-shaped totals | PASS |  |
| restart | query:multi-key join items to orders | PASS |  |
| restart | query:between and null-safe coalesce on balance | PASS |  |
| restart | query:intersect all-style customer buyers | PASS |  |
| restart | query:derived table status revenue share | PASS |  |
| restart | query:general_ci: equality folds ASCII case | PASS |  |
| restart | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| restart | query:unicode_ci: equality folds case and accents | PASS |  |
| restart | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| restart | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| restart | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| restart | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| restart | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| restart | query:unicode_ci: joining on a collated column | PASS |  |
| restart | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| restart | query:unicode_ci: extremes follow the collation | PASS |  |
| restart | query:unicode_ci: IN membership uses the collation | PASS |  |
| restart | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| restart | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| restart | query:general_ci: every supplementary character compares equal | PASS |  |
| restart | query:general_ci: grouping partitions by collated equality | PASS |  |
| restart | query:general_ci: ordering follows the collation, not code points | PASS |  |
| restart | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| restart | query:general_ci: joining on a collated column | PASS |  |
| restart | query:general_ci: representative spelling of a collated group | PASS |  |
| restart | query:general_ci: mixing collations across separate comparisons | PASS |  |
| restart | query:enum: order by ascends by declared ordinal | PASS |  |
| restart | query:enum: order by descends by declared ordinal | PASS |  |
| restart | query:enum: min and max compare as strings | PASS |  |
| restart | query:enum: a greater-than range compares as strings | PASS |  |
| restart | query:enum: a less-than range compares as strings | PASS |  |
| restart | query:enum: between compares as strings | PASS |  |
| restart | query:enum: distinct orders by ordinal | PASS |  |
| restart | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| restart | query:enum: a window order walks the ordinal | PASS |  |
| restart | query:collation: mixed grouping answers with per-key folds | PASS |  |
| restart | query:collation: distinct counts fold per column collation | PASS |  |
| restart | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| restart | query:set: order by walks the member bitmask | PASS |  |
| restart | query:set: grouping orders groups by bitmask | PASS |  |
| restart | query:enum: the empty member groups by its ordinal | PASS |  |
| restart | query:enum: the empty member sorts by its ordinal | PASS |  |
| restart | query:enum: the empty member is selectable by text | PASS |  |
| restart | query:geometry: hex round-trips the internal format | PASS |  |
| restart | query:geometry: byte length includes the srid prefix | PASS |  |
| restart | query:geometry: null routes filter and count | PASS |  |
| restart | query:geometry: spatial functions read replicated geometry | PASS |  |
| restart | query:geometry: spatial predicates filter replicated rows | PASS |  |
| restart | query:set: find_in_set filters by membership | PASS |  |
| restart | query:set: equality is literal, not member-normalized | PASS |  |
| restart | query:set: distinct values walk the bitmask including empty | PASS |  |
| restart | query:set: grouped counts order by bitmask not text | PASS |  |
| restart | query:set: a range predicate compares the bitmask | PASS |  |
| restart | query:star: fact with dimension and two audit persons | PASS |  |
| restart | query:star: five-alias chain fans out through events | PASS |  |
| restart | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| restart | query:star: five tables bridge the shop and the star | PASS |  |
| restart | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| restart | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| restart | query:json: length and keys survive null documents | PASS |  |
| restart | query:json: contains_path filters the documented rows | PASS |  |
| restart | query:json: json_value reads a scalar with sql semantics | PASS |  |
| restart | query:json: object construction embeds an extracted scalar | PASS |  |
| restart | query:json: search locates a literal value | PASS |  |
| restart | query:json: grouping by an extracted scalar | PASS |  |
| restart | query:json: merge_patch overlays and reads back | PASS |  |
| restart | query:temporal: quarter, weekday and name grains agree | PASS |  |
| restart | query:temporal: month-end bucketing via last_day | PASS |  |
| restart | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| restart | query:temporal: datetime range keeps the year window | PASS |  |
| restart | query:temporal: date_sub bound in the predicate | PASS |  |
| restart | query:temporal: year-month split grouping | PASS |  |
| restart | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| restart | query:regex: substr extracts the mail domain | PASS |  |
| restart | query:regex: the REGEXP operator anchors a class | PASS |  |
| restart | query:regex: replace folds suffix classes before grouping | PASS |  |
| restart | query:bi metabase: month grain through convert_tz | PASS |  |
| restart | query:bi metabase: iso week bucketing | PASS |  |
| restart | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| restart | query:bi metabase: previous-period revenue window | PASS |  |
| restart | query:bi superset: week-start grain with a rolling average | PASS |  |
| restart | query:bi superset: running total over grouped revenue | PASS |  |
| restart | query:bi superset: lag and lead against a named window | PASS |  |
| restart | query:bi superset: quartile counts from ntile | PASS |  |
| restart | query:bi superset: first and last value over an unbounded frame | PASS |  |
| restart | query:bi superset: compound interval grains | PASS |  |
| restart | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| restart | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| restart | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| restart | query:bi looker: the grouped primary key determines the row | PASS |  |
| restart | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| restart | query:bi tableau: explicit cast ladder | PASS |  |
| restart | query:bi tableau: the stddev and variance family | PASS |  |
| restart | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| restart | query:bi shared: substring_index dimension cleanup | PASS |  |
| restart | query:bi shared: json validity and typed path filter | PASS |  |
| restart | query:bi shared: contains_path over several paths at once | PASS |  |
| restart | query:bi shared: maketime from extracted parts | PASS |  |
| restart | query:bi shared: extract year_month grouping | PASS |  |
| restart | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| restart | query:staff: three-level management chain with an inactive tail | PASS |  |
| restart | query:staff: active split with id extremes | PASS |  |
| restart | query:counters: full unsigned ladder readback | PASS |  |
| restart | query:counters: greatest and least across widths | PASS |  |
| restart | query:dim: enum status split | PASS |  |
| restart | query:dim: pattern filter across collated columns | PASS |  |
| restart | query:person: anti-join finds owners without facts | PASS |  |
| restart | query:person: created-fact counts through a scalar subquery | PASS |  |
| restart | query:event: lag over per-dimension timelines | PASS |  |
| restart | query:event: daily grain per dimension code | PASS |  |
| restart | query:order_items: product rollup without the orders table | PASS |  |
| restart | query:shipments: carrier value through the items bridge | PASS |  |
| restart | query:json: distinct case variants survive a derived table | PASS |  |
| restart | query:storefront: monthly reviewed and expected per seller | PASS |  |
| restart | query:storefront: the per-sale rows under the report | PASS |  |
| restart | query:storefront: rows, matches and rating sum per sale | PASS |  |
| restart | query:storefront: the same membership written as EXISTS | PASS |  |
| restart | query:storefront: membership under a RIGHT JOIN | PASS |  |
| restart | query:storefront: membership keyed on shopper and locale | PASS |  |
| restart | query:storefront: locale membership across case variants | PASS |  |
| restart | query:storefront: shopper and staff reviews side by side | PASS |  |
| restart | query:storefront: membership correlated through the storefront alias | PASS |  |
| restart | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| restart | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| restart | query:storefront: membership across a storefront range | PASS |  |
| restart | query:storefront: membership from a grouped, joined list | PASS |  |
| restart | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| restart | query:where: a DATE column against a datetime literal with a time | PASS |  |
| restart | query:where: a DATE range ending on a leap day | PASS |  |
| restart | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| restart | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| restart | query:where: DATE() of a TIMESTAMP | PASS |  |
| restart | query:where: a DATE column against computed text at midnight | PASS |  |
| restart | query:where: a DATE column against computed text with a time | PASS |  |
| restart | query:where: a DATE column equal to computed text with a time | PASS |  |
| restart | query:where: a DATE column in a computed list | PASS |  |
| restart | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| restart | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| restart | query:where: a TIMESTAMP within a computed month | PASS |  |
| restart | query:where: DATETIME(6) between computed bounds | PASS |  |
| restart | query:where: DATETIME(6) against a fractional literal | PASS |  |
| restart | query:where: DECIMAL against a string literal | PASS |  |
| restart | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| restart | query:where: NOT IN with a NULL in the list | PASS |  |
| restart | query:where: null-safe equality on a nullable column | PASS |  |
| restart | query:where: a filter on a virtual generated column | PASS |  |
| restart | query:where: SET membership by FIND_IN_SET | PASS |  |
| restart | query:where: SET equality to a member list | PASS |  |
| restart | query:where: VARBINARY equality to a hex literal | PASS |  |
| restart | query:where: JSON path comparisons | PASS |  |
| restart | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| restart | query:where: OR with a NULL-testing branch | PASS |  |
| restart | query:where: row constructor IN | PASS |  |
| restart | query:where: ALL over a subquery | PASS |  |
| restart | query:where: an unsigned column against a negative literal | PASS |  |
| restart | query:where: a string number against an integer column | PASS |  |
| restart | query:where: a general_ci column under PAD SPACE | PASS |  |
| restart | query:left join counts over the unpaired row | PASS |  |
| restart | query:grouped left join counts over the unpaired row | PASS |  |
| restart | query:row compared with an aggregating subquery | PASS |  |
| restart | query:row compared with an aggregating subquery over no rows | PASS |  |
| restart | query:row compared with a correlated aggregating subquery | PASS |  |
| restart | query:the session database beside a table | PASS |  |
| restart | query:calls by either side: one contact | PASS |  |
| restart | query:calls by either side: two contacts | PASS |  |
| restart | query:calls by either side: a name in every spelling | PASS |  |
| restart | query:calls by either side: a name with trailing spaces | PASS |  |
| restart | query:calls by either side: a contact without a number | PASS |  |
| restart | query:calls by either side: no such contact | PASS |  |
| restart | query:calls by either side: neither contact | PASS |  |
| restart | query:calls by either side: a number nobody called | PASS |  |
| restart | query:calls by either side: text parameters | PASS |  |
| restart | query:calls by either side: a NULL parameter | PASS |  |
| restart | query:calls by either side: a number against text | PASS |  |
| restart | query:calls by either side: lists on both sides | PASS |  |
| restart | query:calls by either side: a third column of another collation | PASS |  |
| restart | query:calls by either side: a third column of integers | PASS |  |
| restart | query:calls by either side: or neither side known | PASS |  |
| restart | query:calls by either side: a filter beside | PASS |  |
| restart | query:calls by either side: the last few | PASS |  |
| restart | query:calls by either side: the last by key | PASS |  |
| restart | query:calls by either side: everyone else | PASS |  |
| restart | query:calls by either side: as plain text | PASS |  |
| restart | index:calls by either side: two contacts is read by both columns' indexes | PASS |  |
| restart | index:calls by either side: lists on both sides is read by both columns' indexes | PASS |  |
| restart | service:restart:no table left service unexpectedly | PASS |  |
| activity-history | activity-history:the history is in the control plane pintail reads | PASS | 150032 sync_runs rows for db_b9bd001dfe1113f2f2f399c10c7126e4 |
| activity-history | activity-history:the feed pages the full history | PASS | limit=200 returned 200 |
| activity-history | activity-history:scoped feed stays fast over a large history | PASS | p50 7ms p95 15ms over 150000 rows |
| activity-history | activity-history:workspace feed stays fast over a large history | PASS | p50 8ms p95 15ms |
| activity-history | activity-history:25 concurrent feed reads do not pile up | PASS | p50 59ms p99 83ms |
| activity-history | activity-history:health answers while the feed is hammered | PASS | health p95 80ms |
| activity-history | converge:Dim | PASS |  |
| activity-history | converge:Event | PASS |  |
| activity-history | converge:Fact | PASS |  |
| activity-history | converge:Person | PASS |  |
| activity-history | converge:audit_log | PASS |  |
| activity-history | converge:badges | PASS |  |
| activity-history | converge:bookings | PASS |  |
| activity-history | converge:bundle_products | PASS |  |
| activity-history | converge:checkins | PASS |  |
| activity-history | converge:counters | PASS |  |
| activity-history | converge:customers | PASS |  |
| activity-history | converge:documents | PASS |  |
| activity-history | converge:flash_sales | PASS |  |
| activity-history | converge:listing_entries | PASS |  |
| activity-history | converge:listing_groups | PASS |  |
| activity-history | converge:marketplaces | PASS |  |
| activity-history | converge:order_items | PASS |  |
| activity-history | converge:orders | PASS |  |
| activity-history | converge:phone_calls | PASS |  |
| activity-history | converge:phone_contacts | PASS |  |
| activity-history | converge:product_reviews | PASS |  |
| activity-history | converge:renamed_target | PASS |  |
| activity-history | converge:sellers | PASS |  |
| activity-history | converge:shipments | PASS |  |
| activity-history | converge:staff | PASS |  |
| activity-history | converge:storefront_followers | PASS |  |
| activity-history | converge:storefronts | PASS |  |
| activity-history | converge:information_schema.columns | PASS |  |
| activity-history | query:composite: one first part, ordered by the second | PASS |  |
| activity-history | query:composite: grouped by the first part | PASS |  |
| activity-history | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| activity-history | query:composite: a range on the first part with a filter on the second | PASS |  |
| activity-history | query:composite: descending key order with a limit | PASS |  |
| activity-history | query:composite: nulls in a non-key column under the key order | PASS |  |
| activity-history | query:composite: text-led key, one tenant and a user range | PASS |  |
| activity-history | query:composite: text-led key grouped by its first part | PASS |  |
| activity-history | query:composite: join on two columns across both composite tables | PASS |  |
| activity-history | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| activity-history | query:conformance: mixed-collation double grouping | PASS |  |
| activity-history | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| activity-history | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| activity-history | query:conformance: case-variant code grouping | PASS |  |
| activity-history | query:conformance: anti-join finds the event-less dimension | PASS |  |
| activity-history | query:conformance: nullable join key NULL-extends | PASS |  |
| activity-history | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| activity-history | query:conformance: date bucketing over the fact table | PASS |  |
| activity-history | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| activity-history | query:point lookup by key | PASS |  |
| activity-history | query:range scan with compound predicate | PASS |  |
| activity-history | query:inner join with aggregation | PASS |  |
| activity-history | query:join with a residual comparison between both inputs | PASS |  |
| activity-history | query:left join keeps rows whose only matches fail the residual | PASS |  |
| activity-history | query:residual comparison through coalesce on a nullable column | PASS |  |
| activity-history | query:created-by and updated-by resolve through separate aliases | PASS |  |
| activity-history | query:alias pair with the join order reversed | PASS |  |
| activity-history | query:four aliases of one table joined in a chain | PASS |  |
| activity-history | query:self-join with a single-side predicate in the ON clause | PASS |  |
| activity-history | query:self-join manager chain preserves the roots | PASS |  |
| activity-history | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| activity-history | query:aliases stay distinct when the empty side joins first | PASS |  |
| activity-history | query:left join preserves unmatched rows | PASS |  |
| activity-history | query:right join preserves unmatched rows | PASS |  |
| activity-history | query:three-way join through items | PASS |  |
| activity-history | query:union all across sources | PASS |  |
| activity-history | query:intersect customer identifiers | PASS |  |
| activity-history | query:except customer identifiers | PASS |  |
| activity-history | query:order by an expression over an aggregate | PASS |  |
| activity-history | query:order by a tree over several aggregates | PASS |  |
| activity-history | query:order by an aggregate absent from the select list | PASS |  |
| activity-history | query:group by with having | PASS |  |
| activity-history | query:conditional decimal sum keeps the fraction | PASS |  |
| activity-history | query:distinct count and min max | PASS |  |
| activity-history | query:uncorrelated in-subquery | PASS |  |
| activity-history | query:correlated exists with inner predicate | PASS |  |
| activity-history | query:correlated scalar aggregate | PASS |  |
| activity-history | query:correlated scalar unique lookup | PASS |  |
| activity-history | query:scalar subquery threshold | PASS |  |
| activity-history | query:non-recursive cte | PASS |  |
| activity-history | query:bounded recursive cte | PASS |  |
| activity-history | query:date bucketing | PASS |  |
| activity-history | query:string functions and like | PASS |  |
| activity-history | query:looker symmetric key helpers | PASS |  |
| activity-history | query:json constructor preserves json versus text | PASS |  |
| activity-history | query:json aggregate embeds documents | PASS |  |
| activity-history | query:regular expression read transforms | PASS |  |
| activity-history | query:case expression buckets | PASS |  |
| activity-history | query:null handling | PASS |  |
| activity-history | query:coalesce and ifnull | PASS |  |
| activity-history | query:enum and set filters | PASS |  |
| activity-history | query:unsigned boundary readback | PASS |  |
| activity-history | query:json: a stored document reads back as the text the source stores | PASS |  |
| activity-history | query:derived table | PASS |  |
| activity-history | query:group_concat single expression | PASS |  |
| activity-history | query:window ranking per group | PASS |  |
| activity-history | query:window share of total over grouped output | PASS |  |
| activity-history | query:window running total | PASS |  |
| activity-history | query:decimal column average beyond simple sum | PASS |  |
| activity-history | query:computed decimal rounds negative digits half away from zero | PASS |  |
| activity-history | query:json extract filter on customer meta | PASS |  |
| activity-history | query:fan-out join group concat line products | PASS |  |
| activity-history | query:outer join customers without recent orders | PASS |  |
| activity-history | query:set op union distinct tiers and statuses | PASS |  |
| activity-history | query:temporal convert and date_format grain | PASS |  |
| activity-history | query:correlated not exists open orders | PASS |  |
| activity-history | query:window lag payment-shaped totals | PASS |  |
| activity-history | query:multi-key join items to orders | PASS |  |
| activity-history | query:between and null-safe coalesce on balance | PASS |  |
| activity-history | query:intersect all-style customer buyers | PASS |  |
| activity-history | query:derived table status revenue share | PASS |  |
| activity-history | query:general_ci: equality folds ASCII case | PASS |  |
| activity-history | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| activity-history | query:unicode_ci: equality folds case and accents | PASS |  |
| activity-history | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| activity-history | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| activity-history | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| activity-history | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| activity-history | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| activity-history | query:unicode_ci: joining on a collated column | PASS |  |
| activity-history | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| activity-history | query:unicode_ci: extremes follow the collation | PASS |  |
| activity-history | query:unicode_ci: IN membership uses the collation | PASS |  |
| activity-history | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| activity-history | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| activity-history | query:general_ci: every supplementary character compares equal | PASS |  |
| activity-history | query:general_ci: grouping partitions by collated equality | PASS |  |
| activity-history | query:general_ci: ordering follows the collation, not code points | PASS |  |
| activity-history | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| activity-history | query:general_ci: joining on a collated column | PASS |  |
| activity-history | query:general_ci: representative spelling of a collated group | PASS |  |
| activity-history | query:general_ci: mixing collations across separate comparisons | PASS |  |
| activity-history | query:enum: order by ascends by declared ordinal | PASS |  |
| activity-history | query:enum: order by descends by declared ordinal | PASS |  |
| activity-history | query:enum: min and max compare as strings | PASS |  |
| activity-history | query:enum: a greater-than range compares as strings | PASS |  |
| activity-history | query:enum: a less-than range compares as strings | PASS |  |
| activity-history | query:enum: between compares as strings | PASS |  |
| activity-history | query:enum: distinct orders by ordinal | PASS |  |
| activity-history | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| activity-history | query:enum: a window order walks the ordinal | PASS |  |
| activity-history | query:collation: mixed grouping answers with per-key folds | PASS |  |
| activity-history | query:collation: distinct counts fold per column collation | PASS |  |
| activity-history | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| activity-history | query:set: order by walks the member bitmask | PASS |  |
| activity-history | query:set: grouping orders groups by bitmask | PASS |  |
| activity-history | query:enum: the empty member groups by its ordinal | PASS |  |
| activity-history | query:enum: the empty member sorts by its ordinal | PASS |  |
| activity-history | query:enum: the empty member is selectable by text | PASS |  |
| activity-history | query:geometry: hex round-trips the internal format | PASS |  |
| activity-history | query:geometry: byte length includes the srid prefix | PASS |  |
| activity-history | query:geometry: null routes filter and count | PASS |  |
| activity-history | query:geometry: spatial functions read replicated geometry | PASS |  |
| activity-history | query:geometry: spatial predicates filter replicated rows | PASS |  |
| activity-history | query:set: find_in_set filters by membership | PASS |  |
| activity-history | query:set: equality is literal, not member-normalized | PASS |  |
| activity-history | query:set: distinct values walk the bitmask including empty | PASS |  |
| activity-history | query:set: grouped counts order by bitmask not text | PASS |  |
| activity-history | query:set: a range predicate compares the bitmask | PASS |  |
| activity-history | query:star: fact with dimension and two audit persons | PASS |  |
| activity-history | query:star: five-alias chain fans out through events | PASS |  |
| activity-history | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| activity-history | query:star: five tables bridge the shop and the star | PASS |  |
| activity-history | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| activity-history | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| activity-history | query:json: length and keys survive null documents | PASS |  |
| activity-history | query:json: contains_path filters the documented rows | PASS |  |
| activity-history | query:json: json_value reads a scalar with sql semantics | PASS |  |
| activity-history | query:json: object construction embeds an extracted scalar | PASS |  |
| activity-history | query:json: search locates a literal value | PASS |  |
| activity-history | query:json: grouping by an extracted scalar | PASS |  |
| activity-history | query:json: merge_patch overlays and reads back | PASS |  |
| activity-history | query:temporal: quarter, weekday and name grains agree | PASS |  |
| activity-history | query:temporal: month-end bucketing via last_day | PASS |  |
| activity-history | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| activity-history | query:temporal: datetime range keeps the year window | PASS |  |
| activity-history | query:temporal: date_sub bound in the predicate | PASS |  |
| activity-history | query:temporal: year-month split grouping | PASS |  |
| activity-history | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| activity-history | query:regex: substr extracts the mail domain | PASS |  |
| activity-history | query:regex: the REGEXP operator anchors a class | PASS |  |
| activity-history | query:regex: replace folds suffix classes before grouping | PASS |  |
| activity-history | query:bi metabase: month grain through convert_tz | PASS |  |
| activity-history | query:bi metabase: iso week bucketing | PASS |  |
| activity-history | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| activity-history | query:bi metabase: previous-period revenue window | PASS |  |
| activity-history | query:bi superset: week-start grain with a rolling average | PASS |  |
| activity-history | query:bi superset: running total over grouped revenue | PASS |  |
| activity-history | query:bi superset: lag and lead against a named window | PASS |  |
| activity-history | query:bi superset: quartile counts from ntile | PASS |  |
| activity-history | query:bi superset: first and last value over an unbounded frame | PASS |  |
| activity-history | query:bi superset: compound interval grains | PASS |  |
| activity-history | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| activity-history | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| activity-history | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| activity-history | query:bi looker: the grouped primary key determines the row | PASS |  |
| activity-history | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| activity-history | query:bi tableau: explicit cast ladder | PASS |  |
| activity-history | query:bi tableau: the stddev and variance family | PASS |  |
| activity-history | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| activity-history | query:bi shared: substring_index dimension cleanup | PASS |  |
| activity-history | query:bi shared: json validity and typed path filter | PASS |  |
| activity-history | query:bi shared: contains_path over several paths at once | PASS |  |
| activity-history | query:bi shared: maketime from extracted parts | PASS |  |
| activity-history | query:bi shared: extract year_month grouping | PASS |  |
| activity-history | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| activity-history | query:staff: three-level management chain with an inactive tail | PASS |  |
| activity-history | query:staff: active split with id extremes | PASS |  |
| activity-history | query:counters: full unsigned ladder readback | PASS |  |
| activity-history | query:counters: greatest and least across widths | PASS |  |
| activity-history | query:dim: enum status split | PASS |  |
| activity-history | query:dim: pattern filter across collated columns | PASS |  |
| activity-history | query:person: anti-join finds owners without facts | PASS |  |
| activity-history | query:person: created-fact counts through a scalar subquery | PASS |  |
| activity-history | query:event: lag over per-dimension timelines | PASS |  |
| activity-history | query:event: daily grain per dimension code | PASS |  |
| activity-history | query:order_items: product rollup without the orders table | PASS |  |
| activity-history | query:shipments: carrier value through the items bridge | PASS |  |
| activity-history | query:json: distinct case variants survive a derived table | PASS |  |
| activity-history | query:storefront: monthly reviewed and expected per seller | PASS |  |
| activity-history | query:storefront: the per-sale rows under the report | PASS |  |
| activity-history | query:storefront: rows, matches and rating sum per sale | PASS |  |
| activity-history | query:storefront: the same membership written as EXISTS | PASS |  |
| activity-history | query:storefront: membership under a RIGHT JOIN | PASS |  |
| activity-history | query:storefront: membership keyed on shopper and locale | PASS |  |
| activity-history | query:storefront: locale membership across case variants | PASS |  |
| activity-history | query:storefront: shopper and staff reviews side by side | PASS |  |
| activity-history | query:storefront: membership correlated through the storefront alias | PASS |  |
| activity-history | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| activity-history | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| activity-history | query:storefront: membership across a storefront range | PASS |  |
| activity-history | query:storefront: membership from a grouped, joined list | PASS |  |
| activity-history | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| activity-history | query:where: a DATE column against a datetime literal with a time | PASS |  |
| activity-history | query:where: a DATE range ending on a leap day | PASS |  |
| activity-history | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| activity-history | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| activity-history | query:where: DATE() of a TIMESTAMP | PASS |  |
| activity-history | query:where: a DATE column against computed text at midnight | PASS |  |
| activity-history | query:where: a DATE column against computed text with a time | PASS |  |
| activity-history | query:where: a DATE column equal to computed text with a time | PASS |  |
| activity-history | query:where: a DATE column in a computed list | PASS |  |
| activity-history | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| activity-history | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| activity-history | query:where: a TIMESTAMP within a computed month | PASS |  |
| activity-history | query:where: DATETIME(6) between computed bounds | PASS |  |
| activity-history | query:where: DATETIME(6) against a fractional literal | PASS |  |
| activity-history | query:where: DECIMAL against a string literal | PASS |  |
| activity-history | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| activity-history | query:where: NOT IN with a NULL in the list | PASS |  |
| activity-history | query:where: null-safe equality on a nullable column | PASS |  |
| activity-history | query:where: a filter on a virtual generated column | PASS |  |
| activity-history | query:where: SET membership by FIND_IN_SET | PASS |  |
| activity-history | query:where: SET equality to a member list | PASS |  |
| activity-history | query:where: VARBINARY equality to a hex literal | PASS |  |
| activity-history | query:where: JSON path comparisons | PASS |  |
| activity-history | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| activity-history | query:where: OR with a NULL-testing branch | PASS |  |
| activity-history | query:where: row constructor IN | PASS |  |
| activity-history | query:where: ALL over a subquery | PASS |  |
| activity-history | query:where: an unsigned column against a negative literal | PASS |  |
| activity-history | query:where: a string number against an integer column | PASS |  |
| activity-history | query:where: a general_ci column under PAD SPACE | PASS |  |
| activity-history | query:left join counts over the unpaired row | PASS |  |
| activity-history | query:grouped left join counts over the unpaired row | PASS |  |
| activity-history | query:row compared with an aggregating subquery | PASS |  |
| activity-history | query:row compared with an aggregating subquery over no rows | PASS |  |
| activity-history | query:row compared with a correlated aggregating subquery | PASS |  |
| activity-history | query:the session database beside a table | PASS |  |
| activity-history | query:calls by either side: one contact | PASS |  |
| activity-history | query:calls by either side: two contacts | PASS |  |
| activity-history | query:calls by either side: a name in every spelling | PASS |  |
| activity-history | query:calls by either side: a name with trailing spaces | PASS |  |
| activity-history | query:calls by either side: a contact without a number | PASS |  |
| activity-history | query:calls by either side: no such contact | PASS |  |
| activity-history | query:calls by either side: neither contact | PASS |  |
| activity-history | query:calls by either side: a number nobody called | PASS |  |
| activity-history | query:calls by either side: text parameters | PASS |  |
| activity-history | query:calls by either side: a NULL parameter | PASS |  |
| activity-history | query:calls by either side: a number against text | PASS |  |
| activity-history | query:calls by either side: lists on both sides | PASS |  |
| activity-history | query:calls by either side: a third column of another collation | PASS |  |
| activity-history | query:calls by either side: a third column of integers | PASS |  |
| activity-history | query:calls by either side: or neither side known | PASS |  |
| activity-history | query:calls by either side: a filter beside | PASS |  |
| activity-history | query:calls by either side: the last few | PASS |  |
| activity-history | query:calls by either side: the last by key | PASS |  |
| activity-history | query:calls by either side: everyone else | PASS |  |
| activity-history | query:calls by either side: as plain text | PASS |  |
| activity-history | service:activity-history:no table left service unexpectedly | PASS |  |
| poll-storm | poll-storm:no request fails under 25 open dashboards | PASS | 0 failed of 3407 |
| poll-storm | poll-storm:latency stays bounded | PASS | 3407 requests: p50 20ms p99 250ms |
| poll-storm | poll-storm:health never stalls | PASS | health p99 260ms |
| poll-storm | poll-storm:replication keeps pace under the storm | PASS | orders replica 2643 vs source 2643 |
| poll-storm | converge:Dim | PASS |  |
| poll-storm | converge:Event | PASS |  |
| poll-storm | converge:Fact | PASS |  |
| poll-storm | converge:Person | PASS |  |
| poll-storm | converge:audit_log | PASS |  |
| poll-storm | converge:badges | PASS |  |
| poll-storm | converge:bookings | PASS |  |
| poll-storm | converge:bundle_products | PASS |  |
| poll-storm | converge:checkins | PASS |  |
| poll-storm | converge:counters | PASS |  |
| poll-storm | converge:customers | PASS |  |
| poll-storm | converge:documents | PASS |  |
| poll-storm | converge:flash_sales | PASS |  |
| poll-storm | converge:listing_entries | PASS |  |
| poll-storm | converge:listing_groups | PASS |  |
| poll-storm | converge:marketplaces | PASS |  |
| poll-storm | converge:order_items | PASS |  |
| poll-storm | converge:orders | PASS |  |
| poll-storm | converge:phone_calls | PASS |  |
| poll-storm | converge:phone_contacts | PASS |  |
| poll-storm | converge:product_reviews | PASS |  |
| poll-storm | converge:renamed_target | PASS |  |
| poll-storm | converge:sellers | PASS |  |
| poll-storm | converge:shipments | PASS |  |
| poll-storm | converge:staff | PASS |  |
| poll-storm | converge:storefront_followers | PASS |  |
| poll-storm | converge:storefronts | PASS |  |
| poll-storm | converge:information_schema.columns | PASS |  |
| poll-storm | query:composite: one first part, ordered by the second | PASS |  |
| poll-storm | query:composite: grouped by the first part | PASS |  |
| poll-storm | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| poll-storm | query:composite: a range on the first part with a filter on the second | PASS |  |
| poll-storm | query:composite: descending key order with a limit | PASS |  |
| poll-storm | query:composite: nulls in a non-key column under the key order | PASS |  |
| poll-storm | query:composite: text-led key, one tenant and a user range | PASS |  |
| poll-storm | query:composite: text-led key grouped by its first part | PASS |  |
| poll-storm | query:composite: join on two columns across both composite tables | PASS |  |
| poll-storm | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| poll-storm | query:conformance: mixed-collation double grouping | PASS |  |
| poll-storm | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| poll-storm | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| poll-storm | query:conformance: case-variant code grouping | PASS |  |
| poll-storm | query:conformance: anti-join finds the event-less dimension | PASS |  |
| poll-storm | query:conformance: nullable join key NULL-extends | PASS |  |
| poll-storm | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| poll-storm | query:conformance: date bucketing over the fact table | PASS |  |
| poll-storm | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| poll-storm | query:point lookup by key | PASS |  |
| poll-storm | query:range scan with compound predicate | PASS |  |
| poll-storm | query:inner join with aggregation | PASS |  |
| poll-storm | query:join with a residual comparison between both inputs | PASS |  |
| poll-storm | query:left join keeps rows whose only matches fail the residual | PASS |  |
| poll-storm | query:residual comparison through coalesce on a nullable column | PASS |  |
| poll-storm | query:created-by and updated-by resolve through separate aliases | PASS |  |
| poll-storm | query:alias pair with the join order reversed | PASS |  |
| poll-storm | query:four aliases of one table joined in a chain | PASS |  |
| poll-storm | query:self-join with a single-side predicate in the ON clause | PASS |  |
| poll-storm | query:self-join manager chain preserves the roots | PASS |  |
| poll-storm | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| poll-storm | query:aliases stay distinct when the empty side joins first | PASS |  |
| poll-storm | query:left join preserves unmatched rows | PASS |  |
| poll-storm | query:right join preserves unmatched rows | PASS |  |
| poll-storm | query:three-way join through items | PASS |  |
| poll-storm | query:union all across sources | PASS |  |
| poll-storm | query:intersect customer identifiers | PASS |  |
| poll-storm | query:except customer identifiers | PASS |  |
| poll-storm | query:order by an expression over an aggregate | PASS |  |
| poll-storm | query:order by a tree over several aggregates | PASS |  |
| poll-storm | query:order by an aggregate absent from the select list | PASS |  |
| poll-storm | query:group by with having | PASS |  |
| poll-storm | query:conditional decimal sum keeps the fraction | PASS |  |
| poll-storm | query:distinct count and min max | PASS |  |
| poll-storm | query:uncorrelated in-subquery | PASS |  |
| poll-storm | query:correlated exists with inner predicate | PASS |  |
| poll-storm | query:correlated scalar aggregate | PASS |  |
| poll-storm | query:correlated scalar unique lookup | PASS |  |
| poll-storm | query:scalar subquery threshold | PASS |  |
| poll-storm | query:non-recursive cte | PASS |  |
| poll-storm | query:bounded recursive cte | PASS |  |
| poll-storm | query:date bucketing | PASS |  |
| poll-storm | query:string functions and like | PASS |  |
| poll-storm | query:looker symmetric key helpers | PASS |  |
| poll-storm | query:json constructor preserves json versus text | PASS |  |
| poll-storm | query:json aggregate embeds documents | PASS |  |
| poll-storm | query:regular expression read transforms | PASS |  |
| poll-storm | query:case expression buckets | PASS |  |
| poll-storm | query:null handling | PASS |  |
| poll-storm | query:coalesce and ifnull | PASS |  |
| poll-storm | query:enum and set filters | PASS |  |
| poll-storm | query:unsigned boundary readback | PASS |  |
| poll-storm | query:json: a stored document reads back as the text the source stores | PASS |  |
| poll-storm | query:derived table | PASS |  |
| poll-storm | query:group_concat single expression | PASS |  |
| poll-storm | query:window ranking per group | PASS |  |
| poll-storm | query:window share of total over grouped output | PASS |  |
| poll-storm | query:window running total | PASS |  |
| poll-storm | query:decimal column average beyond simple sum | PASS |  |
| poll-storm | query:computed decimal rounds negative digits half away from zero | PASS |  |
| poll-storm | query:json extract filter on customer meta | PASS |  |
| poll-storm | query:fan-out join group concat line products | PASS |  |
| poll-storm | query:outer join customers without recent orders | PASS |  |
| poll-storm | query:set op union distinct tiers and statuses | PASS |  |
| poll-storm | query:temporal convert and date_format grain | PASS |  |
| poll-storm | query:correlated not exists open orders | PASS |  |
| poll-storm | query:window lag payment-shaped totals | PASS |  |
| poll-storm | query:multi-key join items to orders | PASS |  |
| poll-storm | query:between and null-safe coalesce on balance | PASS |  |
| poll-storm | query:intersect all-style customer buyers | PASS |  |
| poll-storm | query:derived table status revenue share | PASS |  |
| poll-storm | query:general_ci: equality folds ASCII case | PASS |  |
| poll-storm | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| poll-storm | query:unicode_ci: equality folds case and accents | PASS |  |
| poll-storm | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| poll-storm | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| poll-storm | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| poll-storm | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| poll-storm | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| poll-storm | query:unicode_ci: joining on a collated column | PASS |  |
| poll-storm | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| poll-storm | query:unicode_ci: extremes follow the collation | PASS |  |
| poll-storm | query:unicode_ci: IN membership uses the collation | PASS |  |
| poll-storm | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| poll-storm | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| poll-storm | query:general_ci: every supplementary character compares equal | PASS |  |
| poll-storm | query:general_ci: grouping partitions by collated equality | PASS |  |
| poll-storm | query:general_ci: ordering follows the collation, not code points | PASS |  |
| poll-storm | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| poll-storm | query:general_ci: joining on a collated column | PASS |  |
| poll-storm | query:general_ci: representative spelling of a collated group | PASS |  |
| poll-storm | query:general_ci: mixing collations across separate comparisons | PASS |  |
| poll-storm | query:enum: order by ascends by declared ordinal | PASS |  |
| poll-storm | query:enum: order by descends by declared ordinal | PASS |  |
| poll-storm | query:enum: min and max compare as strings | PASS |  |
| poll-storm | query:enum: a greater-than range compares as strings | PASS |  |
| poll-storm | query:enum: a less-than range compares as strings | PASS |  |
| poll-storm | query:enum: between compares as strings | PASS |  |
| poll-storm | query:enum: distinct orders by ordinal | PASS |  |
| poll-storm | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| poll-storm | query:enum: a window order walks the ordinal | PASS |  |
| poll-storm | query:collation: mixed grouping answers with per-key folds | PASS |  |
| poll-storm | query:collation: distinct counts fold per column collation | PASS |  |
| poll-storm | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| poll-storm | query:set: order by walks the member bitmask | PASS |  |
| poll-storm | query:set: grouping orders groups by bitmask | PASS |  |
| poll-storm | query:enum: the empty member groups by its ordinal | PASS |  |
| poll-storm | query:enum: the empty member sorts by its ordinal | PASS |  |
| poll-storm | query:enum: the empty member is selectable by text | PASS |  |
| poll-storm | query:geometry: hex round-trips the internal format | PASS |  |
| poll-storm | query:geometry: byte length includes the srid prefix | PASS |  |
| poll-storm | query:geometry: null routes filter and count | PASS |  |
| poll-storm | query:geometry: spatial functions read replicated geometry | PASS |  |
| poll-storm | query:geometry: spatial predicates filter replicated rows | PASS |  |
| poll-storm | query:set: find_in_set filters by membership | PASS |  |
| poll-storm | query:set: equality is literal, not member-normalized | PASS |  |
| poll-storm | query:set: distinct values walk the bitmask including empty | PASS |  |
| poll-storm | query:set: grouped counts order by bitmask not text | PASS |  |
| poll-storm | query:set: a range predicate compares the bitmask | PASS |  |
| poll-storm | query:star: fact with dimension and two audit persons | PASS |  |
| poll-storm | query:star: five-alias chain fans out through events | PASS |  |
| poll-storm | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| poll-storm | query:star: five tables bridge the shop and the star | PASS |  |
| poll-storm | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| poll-storm | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| poll-storm | query:json: length and keys survive null documents | PASS |  |
| poll-storm | query:json: contains_path filters the documented rows | PASS |  |
| poll-storm | query:json: json_value reads a scalar with sql semantics | PASS |  |
| poll-storm | query:json: object construction embeds an extracted scalar | PASS |  |
| poll-storm | query:json: search locates a literal value | PASS |  |
| poll-storm | query:json: grouping by an extracted scalar | PASS |  |
| poll-storm | query:json: merge_patch overlays and reads back | PASS |  |
| poll-storm | query:temporal: quarter, weekday and name grains agree | PASS |  |
| poll-storm | query:temporal: month-end bucketing via last_day | PASS |  |
| poll-storm | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| poll-storm | query:temporal: datetime range keeps the year window | PASS |  |
| poll-storm | query:temporal: date_sub bound in the predicate | PASS |  |
| poll-storm | query:temporal: year-month split grouping | PASS |  |
| poll-storm | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| poll-storm | query:regex: substr extracts the mail domain | PASS |  |
| poll-storm | query:regex: the REGEXP operator anchors a class | PASS |  |
| poll-storm | query:regex: replace folds suffix classes before grouping | PASS |  |
| poll-storm | query:bi metabase: month grain through convert_tz | PASS |  |
| poll-storm | query:bi metabase: iso week bucketing | PASS |  |
| poll-storm | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| poll-storm | query:bi metabase: previous-period revenue window | PASS |  |
| poll-storm | query:bi superset: week-start grain with a rolling average | PASS |  |
| poll-storm | query:bi superset: running total over grouped revenue | PASS |  |
| poll-storm | query:bi superset: lag and lead against a named window | PASS |  |
| poll-storm | query:bi superset: quartile counts from ntile | PASS |  |
| poll-storm | query:bi superset: first and last value over an unbounded frame | PASS |  |
| poll-storm | query:bi superset: compound interval grains | PASS |  |
| poll-storm | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| poll-storm | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| poll-storm | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| poll-storm | query:bi looker: the grouped primary key determines the row | PASS |  |
| poll-storm | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| poll-storm | query:bi tableau: explicit cast ladder | PASS |  |
| poll-storm | query:bi tableau: the stddev and variance family | PASS |  |
| poll-storm | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| poll-storm | query:bi shared: substring_index dimension cleanup | PASS |  |
| poll-storm | query:bi shared: json validity and typed path filter | PASS |  |
| poll-storm | query:bi shared: contains_path over several paths at once | PASS |  |
| poll-storm | query:bi shared: maketime from extracted parts | PASS |  |
| poll-storm | query:bi shared: extract year_month grouping | PASS |  |
| poll-storm | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| poll-storm | query:staff: three-level management chain with an inactive tail | PASS |  |
| poll-storm | query:staff: active split with id extremes | PASS |  |
| poll-storm | query:counters: full unsigned ladder readback | PASS |  |
| poll-storm | query:counters: greatest and least across widths | PASS |  |
| poll-storm | query:dim: enum status split | PASS |  |
| poll-storm | query:dim: pattern filter across collated columns | PASS |  |
| poll-storm | query:person: anti-join finds owners without facts | PASS |  |
| poll-storm | query:person: created-fact counts through a scalar subquery | PASS |  |
| poll-storm | query:event: lag over per-dimension timelines | PASS |  |
| poll-storm | query:event: daily grain per dimension code | PASS |  |
| poll-storm | query:order_items: product rollup without the orders table | PASS |  |
| poll-storm | query:shipments: carrier value through the items bridge | PASS |  |
| poll-storm | query:json: distinct case variants survive a derived table | PASS |  |
| poll-storm | query:storefront: monthly reviewed and expected per seller | PASS |  |
| poll-storm | query:storefront: the per-sale rows under the report | PASS |  |
| poll-storm | query:storefront: rows, matches and rating sum per sale | PASS |  |
| poll-storm | query:storefront: the same membership written as EXISTS | PASS |  |
| poll-storm | query:storefront: membership under a RIGHT JOIN | PASS |  |
| poll-storm | query:storefront: membership keyed on shopper and locale | PASS |  |
| poll-storm | query:storefront: locale membership across case variants | PASS |  |
| poll-storm | query:storefront: shopper and staff reviews side by side | PASS |  |
| poll-storm | query:storefront: membership correlated through the storefront alias | PASS |  |
| poll-storm | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| poll-storm | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| poll-storm | query:storefront: membership across a storefront range | PASS |  |
| poll-storm | query:storefront: membership from a grouped, joined list | PASS |  |
| poll-storm | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| poll-storm | query:where: a DATE column against a datetime literal with a time | PASS |  |
| poll-storm | query:where: a DATE range ending on a leap day | PASS |  |
| poll-storm | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| poll-storm | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| poll-storm | query:where: DATE() of a TIMESTAMP | PASS |  |
| poll-storm | query:where: a DATE column against computed text at midnight | PASS |  |
| poll-storm | query:where: a DATE column against computed text with a time | PASS |  |
| poll-storm | query:where: a DATE column equal to computed text with a time | PASS |  |
| poll-storm | query:where: a DATE column in a computed list | PASS |  |
| poll-storm | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| poll-storm | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| poll-storm | query:where: a TIMESTAMP within a computed month | PASS |  |
| poll-storm | query:where: DATETIME(6) between computed bounds | PASS |  |
| poll-storm | query:where: DATETIME(6) against a fractional literal | PASS |  |
| poll-storm | query:where: DECIMAL against a string literal | PASS |  |
| poll-storm | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| poll-storm | query:where: NOT IN with a NULL in the list | PASS |  |
| poll-storm | query:where: null-safe equality on a nullable column | PASS |  |
| poll-storm | query:where: a filter on a virtual generated column | PASS |  |
| poll-storm | query:where: SET membership by FIND_IN_SET | PASS |  |
| poll-storm | query:where: SET equality to a member list | PASS |  |
| poll-storm | query:where: VARBINARY equality to a hex literal | PASS |  |
| poll-storm | query:where: JSON path comparisons | PASS |  |
| poll-storm | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| poll-storm | query:where: OR with a NULL-testing branch | PASS |  |
| poll-storm | query:where: row constructor IN | PASS |  |
| poll-storm | query:where: ALL over a subquery | PASS |  |
| poll-storm | query:where: an unsigned column against a negative literal | PASS |  |
| poll-storm | query:where: a string number against an integer column | PASS |  |
| poll-storm | query:where: a general_ci column under PAD SPACE | PASS |  |
| poll-storm | query:left join counts over the unpaired row | PASS |  |
| poll-storm | query:grouped left join counts over the unpaired row | PASS |  |
| poll-storm | query:row compared with an aggregating subquery | PASS |  |
| poll-storm | query:row compared with an aggregating subquery over no rows | PASS |  |
| poll-storm | query:row compared with a correlated aggregating subquery | PASS |  |
| poll-storm | query:the session database beside a table | PASS |  |
| poll-storm | query:calls by either side: one contact | PASS |  |
| poll-storm | query:calls by either side: two contacts | PASS |  |
| poll-storm | query:calls by either side: a name in every spelling | PASS |  |
| poll-storm | query:calls by either side: a name with trailing spaces | PASS |  |
| poll-storm | query:calls by either side: a contact without a number | PASS |  |
| poll-storm | query:calls by either side: no such contact | PASS |  |
| poll-storm | query:calls by either side: neither contact | PASS |  |
| poll-storm | query:calls by either side: a number nobody called | PASS |  |
| poll-storm | query:calls by either side: text parameters | PASS |  |
| poll-storm | query:calls by either side: a NULL parameter | PASS |  |
| poll-storm | query:calls by either side: a number against text | PASS |  |
| poll-storm | query:calls by either side: lists on both sides | PASS |  |
| poll-storm | query:calls by either side: a third column of another collation | PASS |  |
| poll-storm | query:calls by either side: a third column of integers | PASS |  |
| poll-storm | query:calls by either side: or neither side known | PASS |  |
| poll-storm | query:calls by either side: a filter beside | PASS |  |
| poll-storm | query:calls by either side: the last few | PASS |  |
| poll-storm | query:calls by either side: the last by key | PASS |  |
| poll-storm | query:calls by either side: everyone else | PASS |  |
| poll-storm | query:calls by either side: as plain text | PASS |  |
| poll-storm | service:poll-storm:no table left service unexpectedly | PASS |  |
| control-plane | api:auth login issues a fresh token | PASS |  |
| control-plane | api:auth setup status responds | PASS |  |
| control-plane | api:health, status, and metrics respond | PASS |  |
| control-plane | api:databases list and detail agree | PASS |  |
| control-plane | api:connection test succeeds | PASS |  |
| control-plane | api:activity and dlq respond | PASS |  |
| control-plane | api:table metadata routes match the source | PASS |  |
| control-plane | api:api key disable blocks the wire, enable restores it | PASS |  |
| control-plane | api:sse event stream connects | PASS |  |
| control-plane | api:mode switches to polling and back with exact counts | PASS |  |
| control-plane | api:wire column types: temporal expressions advertise what MySQL advertises | PASS |  |
| control-plane | api:erroring queries carry MySQL errno and SQLSTATE | PASS |  |
| control-plane | api:the audit trail records the network peer of every action | PASS |  |
| control-plane | api:resync and reconcile are accepted | PASS |  |
| control-plane | api:a paused table skips its changes and is recopied on resume | PASS |  |
| control-plane | api:resync recopies only the table it names | PASS |  |
| control-plane | api:schema drift during downtime: purged DDL recovers by re-probe | PASS |  |
| control-plane | api:reset starts the mirror over with the saved connection | PASS |  |
| control-plane | api:keyless policy: ambiguity quarantines and exact multiplicity repairs | PASS |  |
| control-plane | api:a connection string carrying client driver options registers | PASS |  |
| control-plane | api:throwaway database lifecycle: create, update, delete | PASS |  |
| control-plane | converge:Dim | PASS |  |
| control-plane | converge:Event | PASS |  |
| control-plane | converge:Fact | PASS |  |
| control-plane | converge:Person | PASS |  |
| control-plane | converge:audit_log | PASS |  |
| control-plane | converge:badges | PASS |  |
| control-plane | converge:bookings | PASS |  |
| control-plane | converge:bundle_products | PASS |  |
| control-plane | converge:checkins | PASS |  |
| control-plane | converge:counters | PASS |  |
| control-plane | converge:customers | PASS |  |
| control-plane | converge:documents | PASS |  |
| control-plane | converge:flash_sales | PASS |  |
| control-plane | converge:keyless_log | PASS |  |
| control-plane | converge:listing_entries | PASS |  |
| control-plane | converge:listing_groups | PASS |  |
| control-plane | converge:marketplaces | PASS |  |
| control-plane | converge:order_items | PASS |  |
| control-plane | converge:orders | PASS |  |
| control-plane | converge:phone_calls | PASS |  |
| control-plane | converge:phone_contacts | PASS |  |
| control-plane | converge:product_reviews | PASS |  |
| control-plane | converge:renamed_target | PASS |  |
| control-plane | converge:sellers | PASS |  |
| control-plane | converge:shipments | PASS |  |
| control-plane | converge:staff | PASS |  |
| control-plane | converge:storefront_followers | PASS |  |
| control-plane | converge:storefronts | PASS |  |
| control-plane | converge:information_schema.columns | PASS |  |
| control-plane | query:composite: one first part, ordered by the second | PASS |  |
| control-plane | query:composite: grouped by the first part | PASS |  |
| control-plane | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| control-plane | query:composite: a range on the first part with a filter on the second | PASS |  |
| control-plane | query:composite: descending key order with a limit | PASS |  |
| control-plane | query:composite: nulls in a non-key column under the key order | PASS |  |
| control-plane | query:composite: text-led key, one tenant and a user range | PASS |  |
| control-plane | query:composite: text-led key grouped by its first part | PASS |  |
| control-plane | query:composite: join on two columns across both composite tables | PASS |  |
| control-plane | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| control-plane | query:conformance: mixed-collation double grouping | PASS |  |
| control-plane | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| control-plane | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| control-plane | query:conformance: case-variant code grouping | PASS |  |
| control-plane | query:conformance: anti-join finds the event-less dimension | PASS |  |
| control-plane | query:conformance: nullable join key NULL-extends | PASS |  |
| control-plane | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| control-plane | query:conformance: date bucketing over the fact table | PASS |  |
| control-plane | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| control-plane | query:point lookup by key | PASS |  |
| control-plane | query:range scan with compound predicate | PASS |  |
| control-plane | query:inner join with aggregation | PASS |  |
| control-plane | query:join with a residual comparison between both inputs | PASS |  |
| control-plane | query:left join keeps rows whose only matches fail the residual | PASS |  |
| control-plane | query:residual comparison through coalesce on a nullable column | PASS |  |
| control-plane | query:created-by and updated-by resolve through separate aliases | PASS |  |
| control-plane | query:alias pair with the join order reversed | PASS |  |
| control-plane | query:four aliases of one table joined in a chain | PASS |  |
| control-plane | query:self-join with a single-side predicate in the ON clause | PASS |  |
| control-plane | query:self-join manager chain preserves the roots | PASS |  |
| control-plane | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| control-plane | query:aliases stay distinct when the empty side joins first | PASS |  |
| control-plane | query:left join preserves unmatched rows | PASS |  |
| control-plane | query:right join preserves unmatched rows | PASS |  |
| control-plane | query:three-way join through items | PASS |  |
| control-plane | query:union all across sources | PASS |  |
| control-plane | query:intersect customer identifiers | PASS |  |
| control-plane | query:except customer identifiers | PASS |  |
| control-plane | query:order by an expression over an aggregate | PASS |  |
| control-plane | query:order by a tree over several aggregates | PASS |  |
| control-plane | query:order by an aggregate absent from the select list | PASS |  |
| control-plane | query:group by with having | PASS |  |
| control-plane | query:conditional decimal sum keeps the fraction | PASS |  |
| control-plane | query:distinct count and min max | PASS |  |
| control-plane | query:uncorrelated in-subquery | PASS |  |
| control-plane | query:correlated exists with inner predicate | PASS |  |
| control-plane | query:correlated scalar aggregate | PASS |  |
| control-plane | query:correlated scalar unique lookup | PASS |  |
| control-plane | query:scalar subquery threshold | PASS |  |
| control-plane | query:non-recursive cte | PASS |  |
| control-plane | query:bounded recursive cte | PASS |  |
| control-plane | query:date bucketing | PASS |  |
| control-plane | query:string functions and like | PASS |  |
| control-plane | query:looker symmetric key helpers | PASS |  |
| control-plane | query:json constructor preserves json versus text | PASS |  |
| control-plane | query:json aggregate embeds documents | PASS |  |
| control-plane | query:regular expression read transforms | PASS |  |
| control-plane | query:case expression buckets | PASS |  |
| control-plane | query:null handling | PASS |  |
| control-plane | query:coalesce and ifnull | PASS |  |
| control-plane | query:enum and set filters | PASS |  |
| control-plane | query:unsigned boundary readback | PASS |  |
| control-plane | query:json: a stored document reads back as the text the source stores | PASS |  |
| control-plane | query:derived table | PASS |  |
| control-plane | query:group_concat single expression | PASS |  |
| control-plane | query:window ranking per group | PASS |  |
| control-plane | query:window share of total over grouped output | PASS |  |
| control-plane | query:window running total | PASS |  |
| control-plane | query:decimal column average beyond simple sum | PASS |  |
| control-plane | query:computed decimal rounds negative digits half away from zero | PASS |  |
| control-plane | query:json extract filter on customer meta | PASS |  |
| control-plane | query:fan-out join group concat line products | PASS |  |
| control-plane | query:outer join customers without recent orders | PASS |  |
| control-plane | query:set op union distinct tiers and statuses | PASS |  |
| control-plane | query:temporal convert and date_format grain | PASS |  |
| control-plane | query:correlated not exists open orders | PASS |  |
| control-plane | query:window lag payment-shaped totals | PASS |  |
| control-plane | query:multi-key join items to orders | PASS |  |
| control-plane | query:between and null-safe coalesce on balance | PASS |  |
| control-plane | query:intersect all-style customer buyers | PASS |  |
| control-plane | query:derived table status revenue share | PASS |  |
| control-plane | query:general_ci: equality folds ASCII case | PASS |  |
| control-plane | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| control-plane | query:unicode_ci: equality folds case and accents | PASS |  |
| control-plane | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| control-plane | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| control-plane | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| control-plane | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| control-plane | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| control-plane | query:unicode_ci: joining on a collated column | PASS |  |
| control-plane | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| control-plane | query:unicode_ci: extremes follow the collation | PASS |  |
| control-plane | query:unicode_ci: IN membership uses the collation | PASS |  |
| control-plane | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| control-plane | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| control-plane | query:general_ci: every supplementary character compares equal | PASS |  |
| control-plane | query:general_ci: grouping partitions by collated equality | PASS |  |
| control-plane | query:general_ci: ordering follows the collation, not code points | PASS |  |
| control-plane | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| control-plane | query:general_ci: joining on a collated column | PASS |  |
| control-plane | query:general_ci: representative spelling of a collated group | PASS |  |
| control-plane | query:general_ci: mixing collations across separate comparisons | PASS |  |
| control-plane | query:enum: order by ascends by declared ordinal | PASS |  |
| control-plane | query:enum: order by descends by declared ordinal | PASS |  |
| control-plane | query:enum: min and max compare as strings | PASS |  |
| control-plane | query:enum: a greater-than range compares as strings | PASS |  |
| control-plane | query:enum: a less-than range compares as strings | PASS |  |
| control-plane | query:enum: between compares as strings | PASS |  |
| control-plane | query:enum: distinct orders by ordinal | PASS |  |
| control-plane | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| control-plane | query:enum: a window order walks the ordinal | PASS |  |
| control-plane | query:collation: mixed grouping answers with per-key folds | PASS |  |
| control-plane | query:collation: distinct counts fold per column collation | PASS |  |
| control-plane | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| control-plane | query:set: order by walks the member bitmask | PASS |  |
| control-plane | query:set: grouping orders groups by bitmask | PASS |  |
| control-plane | query:enum: the empty member groups by its ordinal | PASS |  |
| control-plane | query:enum: the empty member sorts by its ordinal | PASS |  |
| control-plane | query:enum: the empty member is selectable by text | PASS |  |
| control-plane | query:geometry: hex round-trips the internal format | PASS |  |
| control-plane | query:geometry: byte length includes the srid prefix | PASS |  |
| control-plane | query:geometry: null routes filter and count | PASS |  |
| control-plane | query:geometry: spatial functions read replicated geometry | PASS |  |
| control-plane | query:geometry: spatial predicates filter replicated rows | PASS |  |
| control-plane | query:set: find_in_set filters by membership | PASS |  |
| control-plane | query:set: equality is literal, not member-normalized | PASS |  |
| control-plane | query:set: distinct values walk the bitmask including empty | PASS |  |
| control-plane | query:set: grouped counts order by bitmask not text | PASS |  |
| control-plane | query:set: a range predicate compares the bitmask | PASS |  |
| control-plane | query:star: fact with dimension and two audit persons | PASS |  |
| control-plane | query:star: five-alias chain fans out through events | PASS |  |
| control-plane | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| control-plane | query:star: five tables bridge the shop and the star | PASS |  |
| control-plane | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| control-plane | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| control-plane | query:json: length and keys survive null documents | PASS |  |
| control-plane | query:json: contains_path filters the documented rows | PASS |  |
| control-plane | query:json: json_value reads a scalar with sql semantics | PASS |  |
| control-plane | query:json: object construction embeds an extracted scalar | PASS |  |
| control-plane | query:json: search locates a literal value | PASS |  |
| control-plane | query:json: grouping by an extracted scalar | PASS |  |
| control-plane | query:json: merge_patch overlays and reads back | PASS |  |
| control-plane | query:temporal: quarter, weekday and name grains agree | PASS |  |
| control-plane | query:temporal: month-end bucketing via last_day | PASS |  |
| control-plane | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| control-plane | query:temporal: datetime range keeps the year window | PASS |  |
| control-plane | query:temporal: date_sub bound in the predicate | PASS |  |
| control-plane | query:temporal: year-month split grouping | PASS |  |
| control-plane | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| control-plane | query:regex: substr extracts the mail domain | PASS |  |
| control-plane | query:regex: the REGEXP operator anchors a class | PASS |  |
| control-plane | query:regex: replace folds suffix classes before grouping | PASS |  |
| control-plane | query:bi metabase: month grain through convert_tz | PASS |  |
| control-plane | query:bi metabase: iso week bucketing | PASS |  |
| control-plane | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| control-plane | query:bi metabase: previous-period revenue window | PASS |  |
| control-plane | query:bi superset: week-start grain with a rolling average | PASS |  |
| control-plane | query:bi superset: running total over grouped revenue | PASS |  |
| control-plane | query:bi superset: lag and lead against a named window | PASS |  |
| control-plane | query:bi superset: quartile counts from ntile | PASS |  |
| control-plane | query:bi superset: first and last value over an unbounded frame | PASS |  |
| control-plane | query:bi superset: compound interval grains | PASS |  |
| control-plane | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| control-plane | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| control-plane | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| control-plane | query:bi looker: the grouped primary key determines the row | PASS |  |
| control-plane | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| control-plane | query:bi tableau: explicit cast ladder | PASS |  |
| control-plane | query:bi tableau: the stddev and variance family | PASS |  |
| control-plane | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| control-plane | query:bi shared: substring_index dimension cleanup | PASS |  |
| control-plane | query:bi shared: json validity and typed path filter | PASS |  |
| control-plane | query:bi shared: contains_path over several paths at once | PASS |  |
| control-plane | query:bi shared: maketime from extracted parts | PASS |  |
| control-plane | query:bi shared: extract year_month grouping | PASS |  |
| control-plane | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| control-plane | query:staff: three-level management chain with an inactive tail | PASS |  |
| control-plane | query:staff: active split with id extremes | PASS |  |
| control-plane | query:counters: full unsigned ladder readback | PASS |  |
| control-plane | query:counters: greatest and least across widths | PASS |  |
| control-plane | query:dim: enum status split | PASS |  |
| control-plane | query:dim: pattern filter across collated columns | PASS |  |
| control-plane | query:person: anti-join finds owners without facts | PASS |  |
| control-plane | query:person: created-fact counts through a scalar subquery | PASS |  |
| control-plane | query:event: lag over per-dimension timelines | PASS |  |
| control-plane | query:event: daily grain per dimension code | PASS |  |
| control-plane | query:order_items: product rollup without the orders table | PASS |  |
| control-plane | query:shipments: carrier value through the items bridge | PASS |  |
| control-plane | query:json: distinct case variants survive a derived table | PASS |  |
| control-plane | query:storefront: monthly reviewed and expected per seller | PASS |  |
| control-plane | query:storefront: the per-sale rows under the report | PASS |  |
| control-plane | query:storefront: rows, matches and rating sum per sale | PASS |  |
| control-plane | query:storefront: the same membership written as EXISTS | PASS |  |
| control-plane | query:storefront: membership under a RIGHT JOIN | PASS |  |
| control-plane | query:storefront: membership keyed on shopper and locale | PASS |  |
| control-plane | query:storefront: locale membership across case variants | PASS |  |
| control-plane | query:storefront: shopper and staff reviews side by side | PASS |  |
| control-plane | query:storefront: membership correlated through the storefront alias | PASS |  |
| control-plane | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| control-plane | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| control-plane | query:storefront: membership across a storefront range | PASS |  |
| control-plane | query:storefront: membership from a grouped, joined list | PASS |  |
| control-plane | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| control-plane | query:where: a DATE column against a datetime literal with a time | PASS |  |
| control-plane | query:where: a DATE range ending on a leap day | PASS |  |
| control-plane | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| control-plane | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| control-plane | query:where: DATE() of a TIMESTAMP | PASS |  |
| control-plane | query:where: a DATE column against computed text at midnight | PASS |  |
| control-plane | query:where: a DATE column against computed text with a time | PASS |  |
| control-plane | query:where: a DATE column equal to computed text with a time | PASS |  |
| control-plane | query:where: a DATE column in a computed list | PASS |  |
| control-plane | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| control-plane | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| control-plane | query:where: a TIMESTAMP within a computed month | PASS |  |
| control-plane | query:where: DATETIME(6) between computed bounds | PASS |  |
| control-plane | query:where: DATETIME(6) against a fractional literal | PASS |  |
| control-plane | query:where: DECIMAL against a string literal | PASS |  |
| control-plane | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| control-plane | query:where: NOT IN with a NULL in the list | PASS |  |
| control-plane | query:where: null-safe equality on a nullable column | PASS |  |
| control-plane | query:where: a filter on a virtual generated column | PASS |  |
| control-plane | query:where: SET membership by FIND_IN_SET | PASS |  |
| control-plane | query:where: SET equality to a member list | PASS |  |
| control-plane | query:where: VARBINARY equality to a hex literal | PASS |  |
| control-plane | query:where: JSON path comparisons | PASS |  |
| control-plane | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| control-plane | query:where: OR with a NULL-testing branch | PASS |  |
| control-plane | query:where: row constructor IN | PASS |  |
| control-plane | query:where: ALL over a subquery | PASS |  |
| control-plane | query:where: an unsigned column against a negative literal | PASS |  |
| control-plane | query:where: a string number against an integer column | PASS |  |
| control-plane | query:where: a general_ci column under PAD SPACE | PASS |  |
| control-plane | query:left join counts over the unpaired row | PASS |  |
| control-plane | query:grouped left join counts over the unpaired row | PASS |  |
| control-plane | query:row compared with an aggregating subquery | PASS |  |
| control-plane | query:row compared with an aggregating subquery over no rows | PASS |  |
| control-plane | query:row compared with a correlated aggregating subquery | PASS |  |
| control-plane | query:the session database beside a table | PASS |  |
| control-plane | query:calls by either side: one contact | PASS |  |
| control-plane | query:calls by either side: two contacts | PASS |  |
| control-plane | query:calls by either side: a name in every spelling | PASS |  |
| control-plane | query:calls by either side: a name with trailing spaces | PASS |  |
| control-plane | query:calls by either side: a contact without a number | PASS |  |
| control-plane | query:calls by either side: no such contact | PASS |  |
| control-plane | query:calls by either side: neither contact | PASS |  |
| control-plane | query:calls by either side: a number nobody called | PASS |  |
| control-plane | query:calls by either side: text parameters | PASS |  |
| control-plane | query:calls by either side: a NULL parameter | PASS |  |
| control-plane | query:calls by either side: a number against text | PASS |  |
| control-plane | query:calls by either side: lists on both sides | PASS |  |
| control-plane | query:calls by either side: a third column of another collation | PASS |  |
| control-plane | query:calls by either side: a third column of integers | PASS |  |
| control-plane | query:calls by either side: or neither side known | PASS |  |
| control-plane | query:calls by either side: a filter beside | PASS |  |
| control-plane | query:calls by either side: the last few | PASS |  |
| control-plane | query:calls by either side: the last by key | PASS |  |
| control-plane | query:calls by either side: everyone else | PASS |  |
| control-plane | query:calls by either side: as plain text | PASS |  |
| control-plane | service:control-plane:no table left service unexpectedly | PASS |  |
| snapshot-ddl-window | a table created just before a forced snapshot is still adopted | PASS |  |
| snapshot-ddl-window | converge:Dim | PASS |  |
| snapshot-ddl-window | converge:Event | PASS |  |
| snapshot-ddl-window | converge:Fact | PASS |  |
| snapshot-ddl-window | converge:Person | PASS |  |
| snapshot-ddl-window | converge:audit_log | PASS |  |
| snapshot-ddl-window | converge:badges | PASS |  |
| snapshot-ddl-window | converge:bookings | PASS |  |
| snapshot-ddl-window | converge:bundle_products | PASS |  |
| snapshot-ddl-window | converge:checkins | PASS |  |
| snapshot-ddl-window | converge:counters | PASS |  |
| snapshot-ddl-window | converge:customers | PASS |  |
| snapshot-ddl-window | converge:documents | PASS |  |
| snapshot-ddl-window | converge:flash_sales | PASS |  |
| snapshot-ddl-window | converge:keyless_log | PASS |  |
| snapshot-ddl-window | converge:listing_entries | PASS |  |
| snapshot-ddl-window | converge:listing_groups | PASS |  |
| snapshot-ddl-window | converge:marketplaces | PASS |  |
| snapshot-ddl-window | converge:order_items | PASS |  |
| snapshot-ddl-window | converge:orders | PASS |  |
| snapshot-ddl-window | converge:phone_calls | PASS |  |
| snapshot-ddl-window | converge:phone_contacts | PASS |  |
| snapshot-ddl-window | converge:product_reviews | PASS |  |
| snapshot-ddl-window | converge:renamed_target | PASS |  |
| snapshot-ddl-window | converge:sellers | PASS |  |
| snapshot-ddl-window | converge:shipments | PASS |  |
| snapshot-ddl-window | converge:staff | PASS |  |
| snapshot-ddl-window | converge:storefront_followers | PASS |  |
| snapshot-ddl-window | converge:storefronts | PASS |  |
| snapshot-ddl-window | converge:information_schema.columns | PASS |  |
| snapshot-ddl-window | query:composite: one first part, ordered by the second | PASS |  |
| snapshot-ddl-window | query:composite: grouped by the first part | PASS |  |
| snapshot-ddl-window | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| snapshot-ddl-window | query:composite: a range on the first part with a filter on the second | PASS |  |
| snapshot-ddl-window | query:composite: descending key order with a limit | PASS |  |
| snapshot-ddl-window | query:composite: nulls in a non-key column under the key order | PASS |  |
| snapshot-ddl-window | query:composite: text-led key, one tenant and a user range | PASS |  |
| snapshot-ddl-window | query:composite: text-led key grouped by its first part | PASS |  |
| snapshot-ddl-window | query:composite: join on two columns across both composite tables | PASS |  |
| snapshot-ddl-window | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| snapshot-ddl-window | query:conformance: mixed-collation double grouping | PASS |  |
| snapshot-ddl-window | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| snapshot-ddl-window | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| snapshot-ddl-window | query:conformance: case-variant code grouping | PASS |  |
| snapshot-ddl-window | query:conformance: anti-join finds the event-less dimension | PASS |  |
| snapshot-ddl-window | query:conformance: nullable join key NULL-extends | PASS |  |
| snapshot-ddl-window | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| snapshot-ddl-window | query:conformance: date bucketing over the fact table | PASS |  |
| snapshot-ddl-window | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| snapshot-ddl-window | query:point lookup by key | PASS |  |
| snapshot-ddl-window | query:range scan with compound predicate | PASS |  |
| snapshot-ddl-window | query:inner join with aggregation | PASS |  |
| snapshot-ddl-window | query:join with a residual comparison between both inputs | PASS |  |
| snapshot-ddl-window | query:left join keeps rows whose only matches fail the residual | PASS |  |
| snapshot-ddl-window | query:residual comparison through coalesce on a nullable column | PASS |  |
| snapshot-ddl-window | query:created-by and updated-by resolve through separate aliases | PASS |  |
| snapshot-ddl-window | query:alias pair with the join order reversed | PASS |  |
| snapshot-ddl-window | query:four aliases of one table joined in a chain | PASS |  |
| snapshot-ddl-window | query:self-join with a single-side predicate in the ON clause | PASS |  |
| snapshot-ddl-window | query:self-join manager chain preserves the roots | PASS |  |
| snapshot-ddl-window | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| snapshot-ddl-window | query:aliases stay distinct when the empty side joins first | PASS |  |
| snapshot-ddl-window | query:left join preserves unmatched rows | PASS |  |
| snapshot-ddl-window | query:right join preserves unmatched rows | PASS |  |
| snapshot-ddl-window | query:three-way join through items | PASS |  |
| snapshot-ddl-window | query:union all across sources | PASS |  |
| snapshot-ddl-window | query:intersect customer identifiers | PASS |  |
| snapshot-ddl-window | query:except customer identifiers | PASS |  |
| snapshot-ddl-window | query:order by an expression over an aggregate | PASS |  |
| snapshot-ddl-window | query:order by a tree over several aggregates | PASS |  |
| snapshot-ddl-window | query:order by an aggregate absent from the select list | PASS |  |
| snapshot-ddl-window | query:group by with having | PASS |  |
| snapshot-ddl-window | query:conditional decimal sum keeps the fraction | PASS |  |
| snapshot-ddl-window | query:distinct count and min max | PASS |  |
| snapshot-ddl-window | query:uncorrelated in-subquery | PASS |  |
| snapshot-ddl-window | query:correlated exists with inner predicate | PASS |  |
| snapshot-ddl-window | query:correlated scalar aggregate | PASS |  |
| snapshot-ddl-window | query:correlated scalar unique lookup | PASS |  |
| snapshot-ddl-window | query:scalar subquery threshold | PASS |  |
| snapshot-ddl-window | query:non-recursive cte | PASS |  |
| snapshot-ddl-window | query:bounded recursive cte | PASS |  |
| snapshot-ddl-window | query:date bucketing | PASS |  |
| snapshot-ddl-window | query:string functions and like | PASS |  |
| snapshot-ddl-window | query:looker symmetric key helpers | PASS |  |
| snapshot-ddl-window | query:json constructor preserves json versus text | PASS |  |
| snapshot-ddl-window | query:json aggregate embeds documents | PASS |  |
| snapshot-ddl-window | query:regular expression read transforms | PASS |  |
| snapshot-ddl-window | query:case expression buckets | PASS |  |
| snapshot-ddl-window | query:null handling | PASS |  |
| snapshot-ddl-window | query:coalesce and ifnull | PASS |  |
| snapshot-ddl-window | query:enum and set filters | PASS |  |
| snapshot-ddl-window | query:unsigned boundary readback | PASS |  |
| snapshot-ddl-window | query:json: a stored document reads back as the text the source stores | PASS |  |
| snapshot-ddl-window | query:derived table | PASS |  |
| snapshot-ddl-window | query:group_concat single expression | PASS |  |
| snapshot-ddl-window | query:window ranking per group | PASS |  |
| snapshot-ddl-window | query:window share of total over grouped output | PASS |  |
| snapshot-ddl-window | query:window running total | PASS |  |
| snapshot-ddl-window | query:decimal column average beyond simple sum | PASS |  |
| snapshot-ddl-window | query:computed decimal rounds negative digits half away from zero | PASS |  |
| snapshot-ddl-window | query:json extract filter on customer meta | PASS |  |
| snapshot-ddl-window | query:fan-out join group concat line products | PASS |  |
| snapshot-ddl-window | query:outer join customers without recent orders | PASS |  |
| snapshot-ddl-window | query:set op union distinct tiers and statuses | PASS |  |
| snapshot-ddl-window | query:temporal convert and date_format grain | PASS |  |
| snapshot-ddl-window | query:correlated not exists open orders | PASS |  |
| snapshot-ddl-window | query:window lag payment-shaped totals | PASS |  |
| snapshot-ddl-window | query:multi-key join items to orders | PASS |  |
| snapshot-ddl-window | query:between and null-safe coalesce on balance | PASS |  |
| snapshot-ddl-window | query:intersect all-style customer buyers | PASS |  |
| snapshot-ddl-window | query:derived table status revenue share | PASS |  |
| snapshot-ddl-window | query:general_ci: equality folds ASCII case | PASS |  |
| snapshot-ddl-window | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| snapshot-ddl-window | query:unicode_ci: equality folds case and accents | PASS |  |
| snapshot-ddl-window | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| snapshot-ddl-window | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| snapshot-ddl-window | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| snapshot-ddl-window | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| snapshot-ddl-window | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| snapshot-ddl-window | query:unicode_ci: joining on a collated column | PASS |  |
| snapshot-ddl-window | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| snapshot-ddl-window | query:unicode_ci: extremes follow the collation | PASS |  |
| snapshot-ddl-window | query:unicode_ci: IN membership uses the collation | PASS |  |
| snapshot-ddl-window | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| snapshot-ddl-window | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| snapshot-ddl-window | query:general_ci: every supplementary character compares equal | PASS |  |
| snapshot-ddl-window | query:general_ci: grouping partitions by collated equality | PASS |  |
| snapshot-ddl-window | query:general_ci: ordering follows the collation, not code points | PASS |  |
| snapshot-ddl-window | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| snapshot-ddl-window | query:general_ci: joining on a collated column | PASS |  |
| snapshot-ddl-window | query:general_ci: representative spelling of a collated group | PASS |  |
| snapshot-ddl-window | query:general_ci: mixing collations across separate comparisons | PASS |  |
| snapshot-ddl-window | query:enum: order by ascends by declared ordinal | PASS |  |
| snapshot-ddl-window | query:enum: order by descends by declared ordinal | PASS |  |
| snapshot-ddl-window | query:enum: min and max compare as strings | PASS |  |
| snapshot-ddl-window | query:enum: a greater-than range compares as strings | PASS |  |
| snapshot-ddl-window | query:enum: a less-than range compares as strings | PASS |  |
| snapshot-ddl-window | query:enum: between compares as strings | PASS |  |
| snapshot-ddl-window | query:enum: distinct orders by ordinal | PASS |  |
| snapshot-ddl-window | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| snapshot-ddl-window | query:enum: a window order walks the ordinal | PASS |  |
| snapshot-ddl-window | query:collation: mixed grouping answers with per-key folds | PASS |  |
| snapshot-ddl-window | query:collation: distinct counts fold per column collation | PASS |  |
| snapshot-ddl-window | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| snapshot-ddl-window | query:set: order by walks the member bitmask | PASS |  |
| snapshot-ddl-window | query:set: grouping orders groups by bitmask | PASS |  |
| snapshot-ddl-window | query:enum: the empty member groups by its ordinal | PASS |  |
| snapshot-ddl-window | query:enum: the empty member sorts by its ordinal | PASS |  |
| snapshot-ddl-window | query:enum: the empty member is selectable by text | PASS |  |
| snapshot-ddl-window | query:geometry: hex round-trips the internal format | PASS |  |
| snapshot-ddl-window | query:geometry: byte length includes the srid prefix | PASS |  |
| snapshot-ddl-window | query:geometry: null routes filter and count | PASS |  |
| snapshot-ddl-window | query:geometry: spatial functions read replicated geometry | PASS |  |
| snapshot-ddl-window | query:geometry: spatial predicates filter replicated rows | PASS |  |
| snapshot-ddl-window | query:set: find_in_set filters by membership | PASS |  |
| snapshot-ddl-window | query:set: equality is literal, not member-normalized | PASS |  |
| snapshot-ddl-window | query:set: distinct values walk the bitmask including empty | PASS |  |
| snapshot-ddl-window | query:set: grouped counts order by bitmask not text | PASS |  |
| snapshot-ddl-window | query:set: a range predicate compares the bitmask | PASS |  |
| snapshot-ddl-window | query:star: fact with dimension and two audit persons | PASS |  |
| snapshot-ddl-window | query:star: five-alias chain fans out through events | PASS |  |
| snapshot-ddl-window | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| snapshot-ddl-window | query:star: five tables bridge the shop and the star | PASS |  |
| snapshot-ddl-window | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| snapshot-ddl-window | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| snapshot-ddl-window | query:json: length and keys survive null documents | PASS |  |
| snapshot-ddl-window | query:json: contains_path filters the documented rows | PASS |  |
| snapshot-ddl-window | query:json: json_value reads a scalar with sql semantics | PASS |  |
| snapshot-ddl-window | query:json: object construction embeds an extracted scalar | PASS |  |
| snapshot-ddl-window | query:json: search locates a literal value | PASS |  |
| snapshot-ddl-window | query:json: grouping by an extracted scalar | PASS |  |
| snapshot-ddl-window | query:json: merge_patch overlays and reads back | PASS |  |
| snapshot-ddl-window | query:temporal: quarter, weekday and name grains agree | PASS |  |
| snapshot-ddl-window | query:temporal: month-end bucketing via last_day | PASS |  |
| snapshot-ddl-window | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| snapshot-ddl-window | query:temporal: datetime range keeps the year window | PASS |  |
| snapshot-ddl-window | query:temporal: date_sub bound in the predicate | PASS |  |
| snapshot-ddl-window | query:temporal: year-month split grouping | PASS |  |
| snapshot-ddl-window | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| snapshot-ddl-window | query:regex: substr extracts the mail domain | PASS |  |
| snapshot-ddl-window | query:regex: the REGEXP operator anchors a class | PASS |  |
| snapshot-ddl-window | query:regex: replace folds suffix classes before grouping | PASS |  |
| snapshot-ddl-window | query:bi metabase: month grain through convert_tz | PASS |  |
| snapshot-ddl-window | query:bi metabase: iso week bucketing | PASS |  |
| snapshot-ddl-window | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| snapshot-ddl-window | query:bi metabase: previous-period revenue window | PASS |  |
| snapshot-ddl-window | query:bi superset: week-start grain with a rolling average | PASS |  |
| snapshot-ddl-window | query:bi superset: running total over grouped revenue | PASS |  |
| snapshot-ddl-window | query:bi superset: lag and lead against a named window | PASS |  |
| snapshot-ddl-window | query:bi superset: quartile counts from ntile | PASS |  |
| snapshot-ddl-window | query:bi superset: first and last value over an unbounded frame | PASS |  |
| snapshot-ddl-window | query:bi superset: compound interval grains | PASS |  |
| snapshot-ddl-window | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| snapshot-ddl-window | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| snapshot-ddl-window | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| snapshot-ddl-window | query:bi looker: the grouped primary key determines the row | PASS |  |
| snapshot-ddl-window | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| snapshot-ddl-window | query:bi tableau: explicit cast ladder | PASS |  |
| snapshot-ddl-window | query:bi tableau: the stddev and variance family | PASS |  |
| snapshot-ddl-window | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| snapshot-ddl-window | query:bi shared: substring_index dimension cleanup | PASS |  |
| snapshot-ddl-window | query:bi shared: json validity and typed path filter | PASS |  |
| snapshot-ddl-window | query:bi shared: contains_path over several paths at once | PASS |  |
| snapshot-ddl-window | query:bi shared: maketime from extracted parts | PASS |  |
| snapshot-ddl-window | query:bi shared: extract year_month grouping | PASS |  |
| snapshot-ddl-window | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| snapshot-ddl-window | query:staff: three-level management chain with an inactive tail | PASS |  |
| snapshot-ddl-window | query:staff: active split with id extremes | PASS |  |
| snapshot-ddl-window | query:counters: full unsigned ladder readback | PASS |  |
| snapshot-ddl-window | query:counters: greatest and least across widths | PASS |  |
| snapshot-ddl-window | query:dim: enum status split | PASS |  |
| snapshot-ddl-window | query:dim: pattern filter across collated columns | PASS |  |
| snapshot-ddl-window | query:person: anti-join finds owners without facts | PASS |  |
| snapshot-ddl-window | query:person: created-fact counts through a scalar subquery | PASS |  |
| snapshot-ddl-window | query:event: lag over per-dimension timelines | PASS |  |
| snapshot-ddl-window | query:event: daily grain per dimension code | PASS |  |
| snapshot-ddl-window | query:order_items: product rollup without the orders table | PASS |  |
| snapshot-ddl-window | query:shipments: carrier value through the items bridge | PASS |  |
| snapshot-ddl-window | query:json: distinct case variants survive a derived table | PASS |  |
| snapshot-ddl-window | query:storefront: monthly reviewed and expected per seller | PASS |  |
| snapshot-ddl-window | query:storefront: the per-sale rows under the report | PASS |  |
| snapshot-ddl-window | query:storefront: rows, matches and rating sum per sale | PASS |  |
| snapshot-ddl-window | query:storefront: the same membership written as EXISTS | PASS |  |
| snapshot-ddl-window | query:storefront: membership under a RIGHT JOIN | PASS |  |
| snapshot-ddl-window | query:storefront: membership keyed on shopper and locale | PASS |  |
| snapshot-ddl-window | query:storefront: locale membership across case variants | PASS |  |
| snapshot-ddl-window | query:storefront: shopper and staff reviews side by side | PASS |  |
| snapshot-ddl-window | query:storefront: membership correlated through the storefront alias | PASS |  |
| snapshot-ddl-window | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| snapshot-ddl-window | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| snapshot-ddl-window | query:storefront: membership across a storefront range | PASS |  |
| snapshot-ddl-window | query:storefront: membership from a grouped, joined list | PASS |  |
| snapshot-ddl-window | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| snapshot-ddl-window | query:where: a DATE column against a datetime literal with a time | PASS |  |
| snapshot-ddl-window | query:where: a DATE range ending on a leap day | PASS |  |
| snapshot-ddl-window | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| snapshot-ddl-window | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| snapshot-ddl-window | query:where: DATE() of a TIMESTAMP | PASS |  |
| snapshot-ddl-window | query:where: a DATE column against computed text at midnight | PASS |  |
| snapshot-ddl-window | query:where: a DATE column against computed text with a time | PASS |  |
| snapshot-ddl-window | query:where: a DATE column equal to computed text with a time | PASS |  |
| snapshot-ddl-window | query:where: a DATE column in a computed list | PASS |  |
| snapshot-ddl-window | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| snapshot-ddl-window | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| snapshot-ddl-window | query:where: a TIMESTAMP within a computed month | PASS |  |
| snapshot-ddl-window | query:where: DATETIME(6) between computed bounds | PASS |  |
| snapshot-ddl-window | query:where: DATETIME(6) against a fractional literal | PASS |  |
| snapshot-ddl-window | query:where: DECIMAL against a string literal | PASS |  |
| snapshot-ddl-window | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| snapshot-ddl-window | query:where: NOT IN with a NULL in the list | PASS |  |
| snapshot-ddl-window | query:where: null-safe equality on a nullable column | PASS |  |
| snapshot-ddl-window | query:where: a filter on a virtual generated column | PASS |  |
| snapshot-ddl-window | query:where: SET membership by FIND_IN_SET | PASS |  |
| snapshot-ddl-window | query:where: SET equality to a member list | PASS |  |
| snapshot-ddl-window | query:where: VARBINARY equality to a hex literal | PASS |  |
| snapshot-ddl-window | query:where: JSON path comparisons | PASS |  |
| snapshot-ddl-window | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| snapshot-ddl-window | query:where: OR with a NULL-testing branch | PASS |  |
| snapshot-ddl-window | query:where: row constructor IN | PASS |  |
| snapshot-ddl-window | query:where: ALL over a subquery | PASS |  |
| snapshot-ddl-window | query:where: an unsigned column against a negative literal | PASS |  |
| snapshot-ddl-window | query:where: a string number against an integer column | PASS |  |
| snapshot-ddl-window | query:where: a general_ci column under PAD SPACE | PASS |  |
| snapshot-ddl-window | query:left join counts over the unpaired row | PASS |  |
| snapshot-ddl-window | query:grouped left join counts over the unpaired row | PASS |  |
| snapshot-ddl-window | query:row compared with an aggregating subquery | PASS |  |
| snapshot-ddl-window | query:row compared with an aggregating subquery over no rows | PASS |  |
| snapshot-ddl-window | query:row compared with a correlated aggregating subquery | PASS |  |
| snapshot-ddl-window | query:the session database beside a table | PASS |  |
| snapshot-ddl-window | query:calls by either side: one contact | PASS |  |
| snapshot-ddl-window | query:calls by either side: two contacts | PASS |  |
| snapshot-ddl-window | query:calls by either side: a name in every spelling | PASS |  |
| snapshot-ddl-window | query:calls by either side: a name with trailing spaces | PASS |  |
| snapshot-ddl-window | query:calls by either side: a contact without a number | PASS |  |
| snapshot-ddl-window | query:calls by either side: no such contact | PASS |  |
| snapshot-ddl-window | query:calls by either side: neither contact | PASS |  |
| snapshot-ddl-window | query:calls by either side: a number nobody called | PASS |  |
| snapshot-ddl-window | query:calls by either side: text parameters | PASS |  |
| snapshot-ddl-window | query:calls by either side: a NULL parameter | PASS |  |
| snapshot-ddl-window | query:calls by either side: a number against text | PASS |  |
| snapshot-ddl-window | query:calls by either side: lists on both sides | PASS |  |
| snapshot-ddl-window | query:calls by either side: a third column of another collation | PASS |  |
| snapshot-ddl-window | query:calls by either side: a third column of integers | PASS |  |
| snapshot-ddl-window | query:calls by either side: or neither side known | PASS |  |
| snapshot-ddl-window | query:calls by either side: a filter beside | PASS |  |
| snapshot-ddl-window | query:calls by either side: the last few | PASS |  |
| snapshot-ddl-window | query:calls by either side: the last by key | PASS |  |
| snapshot-ddl-window | query:calls by either side: everyone else | PASS |  |
| snapshot-ddl-window | query:calls by either side: as plain text | PASS |  |
| snapshot-ddl-window | service:snapshot-ddl-window:no table left service unexpectedly | PASS |  |
| drop-table-cdc | drop-table:replicates before the drop | PASS |  |
| drop-table-cdc | drop-table:source drop marks the table orphaned | PASS |  |
| drop-table-cdc | drop-table:the rest of the database keeps replicating | PASS |  |
| drop-table-cdc | drop-table:orphan is retired without an operator re-probe | WARN | DROP TABLE retains the replica as an orphan and does not refresh the stored probe report, so the table stays in the replica catalog until an operator re-probes (3 rows still served) |
| drop-table-cdc | drop-table:re-probe retires the orphan from the catalog | PASS |  |
| drop-table-cdc | converge:Dim | PASS |  |
| drop-table-cdc | converge:Event | PASS |  |
| drop-table-cdc | converge:Fact | PASS |  |
| drop-table-cdc | converge:Person | PASS |  |
| drop-table-cdc | converge:audit_log | PASS |  |
| drop-table-cdc | converge:badges | PASS |  |
| drop-table-cdc | converge:bookings | PASS |  |
| drop-table-cdc | converge:bundle_products | PASS |  |
| drop-table-cdc | converge:checkins | PASS |  |
| drop-table-cdc | converge:counters | PASS |  |
| drop-table-cdc | converge:customers | PASS |  |
| drop-table-cdc | converge:documents | PASS |  |
| drop-table-cdc | converge:flash_sales | PASS |  |
| drop-table-cdc | converge:keyless_log | PASS |  |
| drop-table-cdc | converge:listing_entries | PASS |  |
| drop-table-cdc | converge:listing_groups | PASS |  |
| drop-table-cdc | converge:marketplaces | PASS |  |
| drop-table-cdc | converge:order_items | PASS |  |
| drop-table-cdc | converge:orders | PASS |  |
| drop-table-cdc | converge:phone_calls | PASS |  |
| drop-table-cdc | converge:phone_contacts | PASS |  |
| drop-table-cdc | converge:product_reviews | PASS |  |
| drop-table-cdc | converge:renamed_target | PASS |  |
| drop-table-cdc | converge:sellers | PASS |  |
| drop-table-cdc | converge:shipments | PASS |  |
| drop-table-cdc | converge:staff | PASS |  |
| drop-table-cdc | converge:storefront_followers | PASS |  |
| drop-table-cdc | converge:storefronts | PASS |  |
| drop-table-cdc | converge:information_schema.columns | PASS |  |
| drop-table-cdc | query:composite: one first part, ordered by the second | PASS |  |
| drop-table-cdc | query:composite: grouped by the first part | PASS |  |
| drop-table-cdc | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| drop-table-cdc | query:composite: a range on the first part with a filter on the second | PASS |  |
| drop-table-cdc | query:composite: descending key order with a limit | PASS |  |
| drop-table-cdc | query:composite: nulls in a non-key column under the key order | PASS |  |
| drop-table-cdc | query:composite: text-led key, one tenant and a user range | PASS |  |
| drop-table-cdc | query:composite: text-led key grouped by its first part | PASS |  |
| drop-table-cdc | query:composite: join on two columns across both composite tables | PASS |  |
| drop-table-cdc | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| drop-table-cdc | query:conformance: mixed-collation double grouping | PASS |  |
| drop-table-cdc | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| drop-table-cdc | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| drop-table-cdc | query:conformance: case-variant code grouping | PASS |  |
| drop-table-cdc | query:conformance: anti-join finds the event-less dimension | PASS |  |
| drop-table-cdc | query:conformance: nullable join key NULL-extends | PASS |  |
| drop-table-cdc | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| drop-table-cdc | query:conformance: date bucketing over the fact table | PASS |  |
| drop-table-cdc | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| drop-table-cdc | query:point lookup by key | PASS |  |
| drop-table-cdc | query:range scan with compound predicate | PASS |  |
| drop-table-cdc | query:inner join with aggregation | PASS |  |
| drop-table-cdc | query:join with a residual comparison between both inputs | PASS |  |
| drop-table-cdc | query:left join keeps rows whose only matches fail the residual | PASS |  |
| drop-table-cdc | query:residual comparison through coalesce on a nullable column | PASS |  |
| drop-table-cdc | query:created-by and updated-by resolve through separate aliases | PASS |  |
| drop-table-cdc | query:alias pair with the join order reversed | PASS |  |
| drop-table-cdc | query:four aliases of one table joined in a chain | PASS |  |
| drop-table-cdc | query:self-join with a single-side predicate in the ON clause | PASS |  |
| drop-table-cdc | query:self-join manager chain preserves the roots | PASS |  |
| drop-table-cdc | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| drop-table-cdc | query:aliases stay distinct when the empty side joins first | PASS |  |
| drop-table-cdc | query:left join preserves unmatched rows | PASS |  |
| drop-table-cdc | query:right join preserves unmatched rows | PASS |  |
| drop-table-cdc | query:three-way join through items | PASS |  |
| drop-table-cdc | query:union all across sources | PASS |  |
| drop-table-cdc | query:intersect customer identifiers | PASS |  |
| drop-table-cdc | query:except customer identifiers | PASS |  |
| drop-table-cdc | query:order by an expression over an aggregate | PASS |  |
| drop-table-cdc | query:order by a tree over several aggregates | PASS |  |
| drop-table-cdc | query:order by an aggregate absent from the select list | PASS |  |
| drop-table-cdc | query:group by with having | PASS |  |
| drop-table-cdc | query:conditional decimal sum keeps the fraction | PASS |  |
| drop-table-cdc | query:distinct count and min max | PASS |  |
| drop-table-cdc | query:uncorrelated in-subquery | PASS |  |
| drop-table-cdc | query:correlated exists with inner predicate | PASS |  |
| drop-table-cdc | query:correlated scalar aggregate | PASS |  |
| drop-table-cdc | query:correlated scalar unique lookup | PASS |  |
| drop-table-cdc | query:scalar subquery threshold | PASS |  |
| drop-table-cdc | query:non-recursive cte | PASS |  |
| drop-table-cdc | query:bounded recursive cte | PASS |  |
| drop-table-cdc | query:date bucketing | PASS |  |
| drop-table-cdc | query:string functions and like | PASS |  |
| drop-table-cdc | query:looker symmetric key helpers | PASS |  |
| drop-table-cdc | query:json constructor preserves json versus text | PASS |  |
| drop-table-cdc | query:json aggregate embeds documents | PASS |  |
| drop-table-cdc | query:regular expression read transforms | PASS |  |
| drop-table-cdc | query:case expression buckets | PASS |  |
| drop-table-cdc | query:null handling | PASS |  |
| drop-table-cdc | query:coalesce and ifnull | PASS |  |
| drop-table-cdc | query:enum and set filters | PASS |  |
| drop-table-cdc | query:unsigned boundary readback | PASS |  |
| drop-table-cdc | query:json: a stored document reads back as the text the source stores | PASS |  |
| drop-table-cdc | query:derived table | PASS |  |
| drop-table-cdc | query:group_concat single expression | PASS |  |
| drop-table-cdc | query:window ranking per group | PASS |  |
| drop-table-cdc | query:window share of total over grouped output | PASS |  |
| drop-table-cdc | query:window running total | PASS |  |
| drop-table-cdc | query:decimal column average beyond simple sum | PASS |  |
| drop-table-cdc | query:computed decimal rounds negative digits half away from zero | PASS |  |
| drop-table-cdc | query:json extract filter on customer meta | PASS |  |
| drop-table-cdc | query:fan-out join group concat line products | PASS |  |
| drop-table-cdc | query:outer join customers without recent orders | PASS |  |
| drop-table-cdc | query:set op union distinct tiers and statuses | PASS |  |
| drop-table-cdc | query:temporal convert and date_format grain | PASS |  |
| drop-table-cdc | query:correlated not exists open orders | PASS |  |
| drop-table-cdc | query:window lag payment-shaped totals | PASS |  |
| drop-table-cdc | query:multi-key join items to orders | PASS |  |
| drop-table-cdc | query:between and null-safe coalesce on balance | PASS |  |
| drop-table-cdc | query:intersect all-style customer buyers | PASS |  |
| drop-table-cdc | query:derived table status revenue share | PASS |  |
| drop-table-cdc | query:general_ci: equality folds ASCII case | PASS |  |
| drop-table-cdc | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| drop-table-cdc | query:unicode_ci: equality folds case and accents | PASS |  |
| drop-table-cdc | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-table-cdc | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| drop-table-cdc | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| drop-table-cdc | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| drop-table-cdc | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-table-cdc | query:unicode_ci: joining on a collated column | PASS |  |
| drop-table-cdc | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| drop-table-cdc | query:unicode_ci: extremes follow the collation | PASS |  |
| drop-table-cdc | query:unicode_ci: IN membership uses the collation | PASS |  |
| drop-table-cdc | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| drop-table-cdc | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-table-cdc | query:general_ci: every supplementary character compares equal | PASS |  |
| drop-table-cdc | query:general_ci: grouping partitions by collated equality | PASS |  |
| drop-table-cdc | query:general_ci: ordering follows the collation, not code points | PASS |  |
| drop-table-cdc | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-table-cdc | query:general_ci: joining on a collated column | PASS |  |
| drop-table-cdc | query:general_ci: representative spelling of a collated group | PASS |  |
| drop-table-cdc | query:general_ci: mixing collations across separate comparisons | PASS |  |
| drop-table-cdc | query:enum: order by ascends by declared ordinal | PASS |  |
| drop-table-cdc | query:enum: order by descends by declared ordinal | PASS |  |
| drop-table-cdc | query:enum: min and max compare as strings | PASS |  |
| drop-table-cdc | query:enum: a greater-than range compares as strings | PASS |  |
| drop-table-cdc | query:enum: a less-than range compares as strings | PASS |  |
| drop-table-cdc | query:enum: between compares as strings | PASS |  |
| drop-table-cdc | query:enum: distinct orders by ordinal | PASS |  |
| drop-table-cdc | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| drop-table-cdc | query:enum: a window order walks the ordinal | PASS |  |
| drop-table-cdc | query:collation: mixed grouping answers with per-key folds | PASS |  |
| drop-table-cdc | query:collation: distinct counts fold per column collation | PASS |  |
| drop-table-cdc | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| drop-table-cdc | query:set: order by walks the member bitmask | PASS |  |
| drop-table-cdc | query:set: grouping orders groups by bitmask | PASS |  |
| drop-table-cdc | query:enum: the empty member groups by its ordinal | PASS |  |
| drop-table-cdc | query:enum: the empty member sorts by its ordinal | PASS |  |
| drop-table-cdc | query:enum: the empty member is selectable by text | PASS |  |
| drop-table-cdc | query:geometry: hex round-trips the internal format | PASS |  |
| drop-table-cdc | query:geometry: byte length includes the srid prefix | PASS |  |
| drop-table-cdc | query:geometry: null routes filter and count | PASS |  |
| drop-table-cdc | query:geometry: spatial functions read replicated geometry | PASS |  |
| drop-table-cdc | query:geometry: spatial predicates filter replicated rows | PASS |  |
| drop-table-cdc | query:set: find_in_set filters by membership | PASS |  |
| drop-table-cdc | query:set: equality is literal, not member-normalized | PASS |  |
| drop-table-cdc | query:set: distinct values walk the bitmask including empty | PASS |  |
| drop-table-cdc | query:set: grouped counts order by bitmask not text | PASS |  |
| drop-table-cdc | query:set: a range predicate compares the bitmask | PASS |  |
| drop-table-cdc | query:star: fact with dimension and two audit persons | PASS |  |
| drop-table-cdc | query:star: five-alias chain fans out through events | PASS |  |
| drop-table-cdc | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| drop-table-cdc | query:star: five tables bridge the shop and the star | PASS |  |
| drop-table-cdc | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| drop-table-cdc | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| drop-table-cdc | query:json: length and keys survive null documents | PASS |  |
| drop-table-cdc | query:json: contains_path filters the documented rows | PASS |  |
| drop-table-cdc | query:json: json_value reads a scalar with sql semantics | PASS |  |
| drop-table-cdc | query:json: object construction embeds an extracted scalar | PASS |  |
| drop-table-cdc | query:json: search locates a literal value | PASS |  |
| drop-table-cdc | query:json: grouping by an extracted scalar | PASS |  |
| drop-table-cdc | query:json: merge_patch overlays and reads back | PASS |  |
| drop-table-cdc | query:temporal: quarter, weekday and name grains agree | PASS |  |
| drop-table-cdc | query:temporal: month-end bucketing via last_day | PASS |  |
| drop-table-cdc | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| drop-table-cdc | query:temporal: datetime range keeps the year window | PASS |  |
| drop-table-cdc | query:temporal: date_sub bound in the predicate | PASS |  |
| drop-table-cdc | query:temporal: year-month split grouping | PASS |  |
| drop-table-cdc | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| drop-table-cdc | query:regex: substr extracts the mail domain | PASS |  |
| drop-table-cdc | query:regex: the REGEXP operator anchors a class | PASS |  |
| drop-table-cdc | query:regex: replace folds suffix classes before grouping | PASS |  |
| drop-table-cdc | query:bi metabase: month grain through convert_tz | PASS |  |
| drop-table-cdc | query:bi metabase: iso week bucketing | PASS |  |
| drop-table-cdc | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| drop-table-cdc | query:bi metabase: previous-period revenue window | PASS |  |
| drop-table-cdc | query:bi superset: week-start grain with a rolling average | PASS |  |
| drop-table-cdc | query:bi superset: running total over grouped revenue | PASS |  |
| drop-table-cdc | query:bi superset: lag and lead against a named window | PASS |  |
| drop-table-cdc | query:bi superset: quartile counts from ntile | PASS |  |
| drop-table-cdc | query:bi superset: first and last value over an unbounded frame | PASS |  |
| drop-table-cdc | query:bi superset: compound interval grains | PASS |  |
| drop-table-cdc | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| drop-table-cdc | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| drop-table-cdc | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| drop-table-cdc | query:bi looker: the grouped primary key determines the row | PASS |  |
| drop-table-cdc | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| drop-table-cdc | query:bi tableau: explicit cast ladder | PASS |  |
| drop-table-cdc | query:bi tableau: the stddev and variance family | PASS |  |
| drop-table-cdc | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| drop-table-cdc | query:bi shared: substring_index dimension cleanup | PASS |  |
| drop-table-cdc | query:bi shared: json validity and typed path filter | PASS |  |
| drop-table-cdc | query:bi shared: contains_path over several paths at once | PASS |  |
| drop-table-cdc | query:bi shared: maketime from extracted parts | PASS |  |
| drop-table-cdc | query:bi shared: extract year_month grouping | PASS |  |
| drop-table-cdc | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| drop-table-cdc | query:staff: three-level management chain with an inactive tail | PASS |  |
| drop-table-cdc | query:staff: active split with id extremes | PASS |  |
| drop-table-cdc | query:counters: full unsigned ladder readback | PASS |  |
| drop-table-cdc | query:counters: greatest and least across widths | PASS |  |
| drop-table-cdc | query:dim: enum status split | PASS |  |
| drop-table-cdc | query:dim: pattern filter across collated columns | PASS |  |
| drop-table-cdc | query:person: anti-join finds owners without facts | PASS |  |
| drop-table-cdc | query:person: created-fact counts through a scalar subquery | PASS |  |
| drop-table-cdc | query:event: lag over per-dimension timelines | PASS |  |
| drop-table-cdc | query:event: daily grain per dimension code | PASS |  |
| drop-table-cdc | query:order_items: product rollup without the orders table | PASS |  |
| drop-table-cdc | query:shipments: carrier value through the items bridge | PASS |  |
| drop-table-cdc | query:json: distinct case variants survive a derived table | PASS |  |
| drop-table-cdc | query:storefront: monthly reviewed and expected per seller | PASS |  |
| drop-table-cdc | query:storefront: the per-sale rows under the report | PASS |  |
| drop-table-cdc | query:storefront: rows, matches and rating sum per sale | PASS |  |
| drop-table-cdc | query:storefront: the same membership written as EXISTS | PASS |  |
| drop-table-cdc | query:storefront: membership under a RIGHT JOIN | PASS |  |
| drop-table-cdc | query:storefront: membership keyed on shopper and locale | PASS |  |
| drop-table-cdc | query:storefront: locale membership across case variants | PASS |  |
| drop-table-cdc | query:storefront: shopper and staff reviews side by side | PASS |  |
| drop-table-cdc | query:storefront: membership correlated through the storefront alias | PASS |  |
| drop-table-cdc | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| drop-table-cdc | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| drop-table-cdc | query:storefront: membership across a storefront range | PASS |  |
| drop-table-cdc | query:storefront: membership from a grouped, joined list | PASS |  |
| drop-table-cdc | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| drop-table-cdc | query:where: a DATE column against a datetime literal with a time | PASS |  |
| drop-table-cdc | query:where: a DATE range ending on a leap day | PASS |  |
| drop-table-cdc | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| drop-table-cdc | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| drop-table-cdc | query:where: DATE() of a TIMESTAMP | PASS |  |
| drop-table-cdc | query:where: a DATE column against computed text at midnight | PASS |  |
| drop-table-cdc | query:where: a DATE column against computed text with a time | PASS |  |
| drop-table-cdc | query:where: a DATE column equal to computed text with a time | PASS |  |
| drop-table-cdc | query:where: a DATE column in a computed list | PASS |  |
| drop-table-cdc | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| drop-table-cdc | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| drop-table-cdc | query:where: a TIMESTAMP within a computed month | PASS |  |
| drop-table-cdc | query:where: DATETIME(6) between computed bounds | PASS |  |
| drop-table-cdc | query:where: DATETIME(6) against a fractional literal | PASS |  |
| drop-table-cdc | query:where: DECIMAL against a string literal | PASS |  |
| drop-table-cdc | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| drop-table-cdc | query:where: NOT IN with a NULL in the list | PASS |  |
| drop-table-cdc | query:where: null-safe equality on a nullable column | PASS |  |
| drop-table-cdc | query:where: a filter on a virtual generated column | PASS |  |
| drop-table-cdc | query:where: SET membership by FIND_IN_SET | PASS |  |
| drop-table-cdc | query:where: SET equality to a member list | PASS |  |
| drop-table-cdc | query:where: VARBINARY equality to a hex literal | PASS |  |
| drop-table-cdc | query:where: JSON path comparisons | PASS |  |
| drop-table-cdc | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| drop-table-cdc | query:where: OR with a NULL-testing branch | PASS |  |
| drop-table-cdc | query:where: row constructor IN | PASS |  |
| drop-table-cdc | query:where: ALL over a subquery | PASS |  |
| drop-table-cdc | query:where: an unsigned column against a negative literal | PASS |  |
| drop-table-cdc | query:where: a string number against an integer column | PASS |  |
| drop-table-cdc | query:where: a general_ci column under PAD SPACE | PASS |  |
| drop-table-cdc | query:left join counts over the unpaired row | PASS |  |
| drop-table-cdc | query:grouped left join counts over the unpaired row | PASS |  |
| drop-table-cdc | query:row compared with an aggregating subquery | PASS |  |
| drop-table-cdc | query:row compared with an aggregating subquery over no rows | PASS |  |
| drop-table-cdc | query:row compared with a correlated aggregating subquery | PASS |  |
| drop-table-cdc | query:the session database beside a table | PASS |  |
| drop-table-cdc | query:calls by either side: one contact | PASS |  |
| drop-table-cdc | query:calls by either side: two contacts | PASS |  |
| drop-table-cdc | query:calls by either side: a name in every spelling | PASS |  |
| drop-table-cdc | query:calls by either side: a name with trailing spaces | PASS |  |
| drop-table-cdc | query:calls by either side: a contact without a number | PASS |  |
| drop-table-cdc | query:calls by either side: no such contact | PASS |  |
| drop-table-cdc | query:calls by either side: neither contact | PASS |  |
| drop-table-cdc | query:calls by either side: a number nobody called | PASS |  |
| drop-table-cdc | query:calls by either side: text parameters | PASS |  |
| drop-table-cdc | query:calls by either side: a NULL parameter | PASS |  |
| drop-table-cdc | query:calls by either side: a number against text | PASS |  |
| drop-table-cdc | query:calls by either side: lists on both sides | PASS |  |
| drop-table-cdc | query:calls by either side: a third column of another collation | PASS |  |
| drop-table-cdc | query:calls by either side: a third column of integers | PASS |  |
| drop-table-cdc | query:calls by either side: or neither side known | PASS |  |
| drop-table-cdc | query:calls by either side: a filter beside | PASS |  |
| drop-table-cdc | query:calls by either side: the last few | PASS |  |
| drop-table-cdc | query:calls by either side: the last by key | PASS |  |
| drop-table-cdc | query:calls by either side: everyone else | PASS |  |
| drop-table-cdc | query:calls by either side: as plain text | PASS |  |
| drop-table-cdc | service:drop-table-cdc:no table left service unexpectedly | PASS |  |
| drop-table-recreate | recreate:first generation replicates | PASS |  |
| drop-table-recreate | recreate:a table recreated under the same name replicates as a new table | PASS |  |
| drop-table-recreate | recreate:the rest of the database keeps replicating | PASS |  |
| drop-table-recreate | converge:Dim | PASS |  |
| drop-table-recreate | converge:Event | PASS |  |
| drop-table-recreate | converge:Fact | PASS |  |
| drop-table-recreate | converge:Person | PASS |  |
| drop-table-recreate | converge:audit_log | PASS |  |
| drop-table-recreate | converge:badges | PASS |  |
| drop-table-recreate | converge:bookings | PASS |  |
| drop-table-recreate | converge:bundle_products | PASS |  |
| drop-table-recreate | converge:checkins | PASS |  |
| drop-table-recreate | converge:counters | PASS |  |
| drop-table-recreate | converge:customers | PASS |  |
| drop-table-recreate | converge:documents | PASS |  |
| drop-table-recreate | converge:flash_sales | PASS |  |
| drop-table-recreate | converge:keyless_log | PASS |  |
| drop-table-recreate | converge:listing_entries | PASS |  |
| drop-table-recreate | converge:listing_groups | PASS |  |
| drop-table-recreate | converge:marketplaces | PASS |  |
| drop-table-recreate | converge:order_items | PASS |  |
| drop-table-recreate | converge:orders | PASS |  |
| drop-table-recreate | converge:phone_calls | PASS |  |
| drop-table-recreate | converge:phone_contacts | PASS |  |
| drop-table-recreate | converge:product_reviews | PASS |  |
| drop-table-recreate | converge:renamed_target | PASS |  |
| drop-table-recreate | converge:sellers | PASS |  |
| drop-table-recreate | converge:shipments | PASS |  |
| drop-table-recreate | converge:staff | PASS |  |
| drop-table-recreate | converge:storefront_followers | PASS |  |
| drop-table-recreate | converge:storefronts | PASS |  |
| drop-table-recreate | converge:information_schema.columns | PASS |  |
| drop-table-recreate | query:composite: one first part, ordered by the second | PASS |  |
| drop-table-recreate | query:composite: grouped by the first part | PASS |  |
| drop-table-recreate | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| drop-table-recreate | query:composite: a range on the first part with a filter on the second | PASS |  |
| drop-table-recreate | query:composite: descending key order with a limit | PASS |  |
| drop-table-recreate | query:composite: nulls in a non-key column under the key order | PASS |  |
| drop-table-recreate | query:composite: text-led key, one tenant and a user range | PASS |  |
| drop-table-recreate | query:composite: text-led key grouped by its first part | PASS |  |
| drop-table-recreate | query:composite: join on two columns across both composite tables | PASS |  |
| drop-table-recreate | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| drop-table-recreate | query:conformance: mixed-collation double grouping | PASS |  |
| drop-table-recreate | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| drop-table-recreate | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| drop-table-recreate | query:conformance: case-variant code grouping | PASS |  |
| drop-table-recreate | query:conformance: anti-join finds the event-less dimension | PASS |  |
| drop-table-recreate | query:conformance: nullable join key NULL-extends | PASS |  |
| drop-table-recreate | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| drop-table-recreate | query:conformance: date bucketing over the fact table | PASS |  |
| drop-table-recreate | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| drop-table-recreate | query:point lookup by key | PASS |  |
| drop-table-recreate | query:range scan with compound predicate | PASS |  |
| drop-table-recreate | query:inner join with aggregation | PASS |  |
| drop-table-recreate | query:join with a residual comparison between both inputs | PASS |  |
| drop-table-recreate | query:left join keeps rows whose only matches fail the residual | PASS |  |
| drop-table-recreate | query:residual comparison through coalesce on a nullable column | PASS |  |
| drop-table-recreate | query:created-by and updated-by resolve through separate aliases | PASS |  |
| drop-table-recreate | query:alias pair with the join order reversed | PASS |  |
| drop-table-recreate | query:four aliases of one table joined in a chain | PASS |  |
| drop-table-recreate | query:self-join with a single-side predicate in the ON clause | PASS |  |
| drop-table-recreate | query:self-join manager chain preserves the roots | PASS |  |
| drop-table-recreate | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| drop-table-recreate | query:aliases stay distinct when the empty side joins first | PASS |  |
| drop-table-recreate | query:left join preserves unmatched rows | PASS |  |
| drop-table-recreate | query:right join preserves unmatched rows | PASS |  |
| drop-table-recreate | query:three-way join through items | PASS |  |
| drop-table-recreate | query:union all across sources | PASS |  |
| drop-table-recreate | query:intersect customer identifiers | PASS |  |
| drop-table-recreate | query:except customer identifiers | PASS |  |
| drop-table-recreate | query:order by an expression over an aggregate | PASS |  |
| drop-table-recreate | query:order by a tree over several aggregates | PASS |  |
| drop-table-recreate | query:order by an aggregate absent from the select list | PASS |  |
| drop-table-recreate | query:group by with having | PASS |  |
| drop-table-recreate | query:conditional decimal sum keeps the fraction | PASS |  |
| drop-table-recreate | query:distinct count and min max | PASS |  |
| drop-table-recreate | query:uncorrelated in-subquery | PASS |  |
| drop-table-recreate | query:correlated exists with inner predicate | PASS |  |
| drop-table-recreate | query:correlated scalar aggregate | PASS |  |
| drop-table-recreate | query:correlated scalar unique lookup | PASS |  |
| drop-table-recreate | query:scalar subquery threshold | PASS |  |
| drop-table-recreate | query:non-recursive cte | PASS |  |
| drop-table-recreate | query:bounded recursive cte | PASS |  |
| drop-table-recreate | query:date bucketing | PASS |  |
| drop-table-recreate | query:string functions and like | PASS |  |
| drop-table-recreate | query:looker symmetric key helpers | PASS |  |
| drop-table-recreate | query:json constructor preserves json versus text | PASS |  |
| drop-table-recreate | query:json aggregate embeds documents | PASS |  |
| drop-table-recreate | query:regular expression read transforms | PASS |  |
| drop-table-recreate | query:case expression buckets | PASS |  |
| drop-table-recreate | query:null handling | PASS |  |
| drop-table-recreate | query:coalesce and ifnull | PASS |  |
| drop-table-recreate | query:enum and set filters | PASS |  |
| drop-table-recreate | query:unsigned boundary readback | PASS |  |
| drop-table-recreate | query:json: a stored document reads back as the text the source stores | PASS |  |
| drop-table-recreate | query:derived table | PASS |  |
| drop-table-recreate | query:group_concat single expression | PASS |  |
| drop-table-recreate | query:window ranking per group | PASS |  |
| drop-table-recreate | query:window share of total over grouped output | PASS |  |
| drop-table-recreate | query:window running total | PASS |  |
| drop-table-recreate | query:decimal column average beyond simple sum | PASS |  |
| drop-table-recreate | query:computed decimal rounds negative digits half away from zero | PASS |  |
| drop-table-recreate | query:json extract filter on customer meta | PASS |  |
| drop-table-recreate | query:fan-out join group concat line products | PASS |  |
| drop-table-recreate | query:outer join customers without recent orders | PASS |  |
| drop-table-recreate | query:set op union distinct tiers and statuses | PASS |  |
| drop-table-recreate | query:temporal convert and date_format grain | PASS |  |
| drop-table-recreate | query:correlated not exists open orders | PASS |  |
| drop-table-recreate | query:window lag payment-shaped totals | PASS |  |
| drop-table-recreate | query:multi-key join items to orders | PASS |  |
| drop-table-recreate | query:between and null-safe coalesce on balance | PASS |  |
| drop-table-recreate | query:intersect all-style customer buyers | PASS |  |
| drop-table-recreate | query:derived table status revenue share | PASS |  |
| drop-table-recreate | query:general_ci: equality folds ASCII case | PASS |  |
| drop-table-recreate | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| drop-table-recreate | query:unicode_ci: equality folds case and accents | PASS |  |
| drop-table-recreate | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-table-recreate | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| drop-table-recreate | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| drop-table-recreate | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| drop-table-recreate | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-table-recreate | query:unicode_ci: joining on a collated column | PASS |  |
| drop-table-recreate | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| drop-table-recreate | query:unicode_ci: extremes follow the collation | PASS |  |
| drop-table-recreate | query:unicode_ci: IN membership uses the collation | PASS |  |
| drop-table-recreate | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| drop-table-recreate | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-table-recreate | query:general_ci: every supplementary character compares equal | PASS |  |
| drop-table-recreate | query:general_ci: grouping partitions by collated equality | PASS |  |
| drop-table-recreate | query:general_ci: ordering follows the collation, not code points | PASS |  |
| drop-table-recreate | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-table-recreate | query:general_ci: joining on a collated column | PASS |  |
| drop-table-recreate | query:general_ci: representative spelling of a collated group | PASS |  |
| drop-table-recreate | query:general_ci: mixing collations across separate comparisons | PASS |  |
| drop-table-recreate | query:enum: order by ascends by declared ordinal | PASS |  |
| drop-table-recreate | query:enum: order by descends by declared ordinal | PASS |  |
| drop-table-recreate | query:enum: min and max compare as strings | PASS |  |
| drop-table-recreate | query:enum: a greater-than range compares as strings | PASS |  |
| drop-table-recreate | query:enum: a less-than range compares as strings | PASS |  |
| drop-table-recreate | query:enum: between compares as strings | PASS |  |
| drop-table-recreate | query:enum: distinct orders by ordinal | PASS |  |
| drop-table-recreate | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| drop-table-recreate | query:enum: a window order walks the ordinal | PASS |  |
| drop-table-recreate | query:collation: mixed grouping answers with per-key folds | PASS |  |
| drop-table-recreate | query:collation: distinct counts fold per column collation | PASS |  |
| drop-table-recreate | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| drop-table-recreate | query:set: order by walks the member bitmask | PASS |  |
| drop-table-recreate | query:set: grouping orders groups by bitmask | PASS |  |
| drop-table-recreate | query:enum: the empty member groups by its ordinal | PASS |  |
| drop-table-recreate | query:enum: the empty member sorts by its ordinal | PASS |  |
| drop-table-recreate | query:enum: the empty member is selectable by text | PASS |  |
| drop-table-recreate | query:geometry: hex round-trips the internal format | PASS |  |
| drop-table-recreate | query:geometry: byte length includes the srid prefix | PASS |  |
| drop-table-recreate | query:geometry: null routes filter and count | PASS |  |
| drop-table-recreate | query:geometry: spatial functions read replicated geometry | PASS |  |
| drop-table-recreate | query:geometry: spatial predicates filter replicated rows | PASS |  |
| drop-table-recreate | query:set: find_in_set filters by membership | PASS |  |
| drop-table-recreate | query:set: equality is literal, not member-normalized | PASS |  |
| drop-table-recreate | query:set: distinct values walk the bitmask including empty | PASS |  |
| drop-table-recreate | query:set: grouped counts order by bitmask not text | PASS |  |
| drop-table-recreate | query:set: a range predicate compares the bitmask | PASS |  |
| drop-table-recreate | query:star: fact with dimension and two audit persons | PASS |  |
| drop-table-recreate | query:star: five-alias chain fans out through events | PASS |  |
| drop-table-recreate | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| drop-table-recreate | query:star: five tables bridge the shop and the star | PASS |  |
| drop-table-recreate | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| drop-table-recreate | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| drop-table-recreate | query:json: length and keys survive null documents | PASS |  |
| drop-table-recreate | query:json: contains_path filters the documented rows | PASS |  |
| drop-table-recreate | query:json: json_value reads a scalar with sql semantics | PASS |  |
| drop-table-recreate | query:json: object construction embeds an extracted scalar | PASS |  |
| drop-table-recreate | query:json: search locates a literal value | PASS |  |
| drop-table-recreate | query:json: grouping by an extracted scalar | PASS |  |
| drop-table-recreate | query:json: merge_patch overlays and reads back | PASS |  |
| drop-table-recreate | query:temporal: quarter, weekday and name grains agree | PASS |  |
| drop-table-recreate | query:temporal: month-end bucketing via last_day | PASS |  |
| drop-table-recreate | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| drop-table-recreate | query:temporal: datetime range keeps the year window | PASS |  |
| drop-table-recreate | query:temporal: date_sub bound in the predicate | PASS |  |
| drop-table-recreate | query:temporal: year-month split grouping | PASS |  |
| drop-table-recreate | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| drop-table-recreate | query:regex: substr extracts the mail domain | PASS |  |
| drop-table-recreate | query:regex: the REGEXP operator anchors a class | PASS |  |
| drop-table-recreate | query:regex: replace folds suffix classes before grouping | PASS |  |
| drop-table-recreate | query:bi metabase: month grain through convert_tz | PASS |  |
| drop-table-recreate | query:bi metabase: iso week bucketing | PASS |  |
| drop-table-recreate | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| drop-table-recreate | query:bi metabase: previous-period revenue window | PASS |  |
| drop-table-recreate | query:bi superset: week-start grain with a rolling average | PASS |  |
| drop-table-recreate | query:bi superset: running total over grouped revenue | PASS |  |
| drop-table-recreate | query:bi superset: lag and lead against a named window | PASS |  |
| drop-table-recreate | query:bi superset: quartile counts from ntile | PASS |  |
| drop-table-recreate | query:bi superset: first and last value over an unbounded frame | PASS |  |
| drop-table-recreate | query:bi superset: compound interval grains | PASS |  |
| drop-table-recreate | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| drop-table-recreate | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| drop-table-recreate | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| drop-table-recreate | query:bi looker: the grouped primary key determines the row | PASS |  |
| drop-table-recreate | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| drop-table-recreate | query:bi tableau: explicit cast ladder | PASS |  |
| drop-table-recreate | query:bi tableau: the stddev and variance family | PASS |  |
| drop-table-recreate | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| drop-table-recreate | query:bi shared: substring_index dimension cleanup | PASS |  |
| drop-table-recreate | query:bi shared: json validity and typed path filter | PASS |  |
| drop-table-recreate | query:bi shared: contains_path over several paths at once | PASS |  |
| drop-table-recreate | query:bi shared: maketime from extracted parts | PASS |  |
| drop-table-recreate | query:bi shared: extract year_month grouping | PASS |  |
| drop-table-recreate | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| drop-table-recreate | query:staff: three-level management chain with an inactive tail | PASS |  |
| drop-table-recreate | query:staff: active split with id extremes | PASS |  |
| drop-table-recreate | query:counters: full unsigned ladder readback | PASS |  |
| drop-table-recreate | query:counters: greatest and least across widths | PASS |  |
| drop-table-recreate | query:dim: enum status split | PASS |  |
| drop-table-recreate | query:dim: pattern filter across collated columns | PASS |  |
| drop-table-recreate | query:person: anti-join finds owners without facts | PASS |  |
| drop-table-recreate | query:person: created-fact counts through a scalar subquery | PASS |  |
| drop-table-recreate | query:event: lag over per-dimension timelines | PASS |  |
| drop-table-recreate | query:event: daily grain per dimension code | PASS |  |
| drop-table-recreate | query:order_items: product rollup without the orders table | PASS |  |
| drop-table-recreate | query:shipments: carrier value through the items bridge | PASS |  |
| drop-table-recreate | query:json: distinct case variants survive a derived table | PASS |  |
| drop-table-recreate | query:storefront: monthly reviewed and expected per seller | PASS |  |
| drop-table-recreate | query:storefront: the per-sale rows under the report | PASS |  |
| drop-table-recreate | query:storefront: rows, matches and rating sum per sale | PASS |  |
| drop-table-recreate | query:storefront: the same membership written as EXISTS | PASS |  |
| drop-table-recreate | query:storefront: membership under a RIGHT JOIN | PASS |  |
| drop-table-recreate | query:storefront: membership keyed on shopper and locale | PASS |  |
| drop-table-recreate | query:storefront: locale membership across case variants | PASS |  |
| drop-table-recreate | query:storefront: shopper and staff reviews side by side | PASS |  |
| drop-table-recreate | query:storefront: membership correlated through the storefront alias | PASS |  |
| drop-table-recreate | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| drop-table-recreate | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| drop-table-recreate | query:storefront: membership across a storefront range | PASS |  |
| drop-table-recreate | query:storefront: membership from a grouped, joined list | PASS |  |
| drop-table-recreate | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| drop-table-recreate | query:where: a DATE column against a datetime literal with a time | PASS |  |
| drop-table-recreate | query:where: a DATE range ending on a leap day | PASS |  |
| drop-table-recreate | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| drop-table-recreate | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| drop-table-recreate | query:where: DATE() of a TIMESTAMP | PASS |  |
| drop-table-recreate | query:where: a DATE column against computed text at midnight | PASS |  |
| drop-table-recreate | query:where: a DATE column against computed text with a time | PASS |  |
| drop-table-recreate | query:where: a DATE column equal to computed text with a time | PASS |  |
| drop-table-recreate | query:where: a DATE column in a computed list | PASS |  |
| drop-table-recreate | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| drop-table-recreate | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| drop-table-recreate | query:where: a TIMESTAMP within a computed month | PASS |  |
| drop-table-recreate | query:where: DATETIME(6) between computed bounds | PASS |  |
| drop-table-recreate | query:where: DATETIME(6) against a fractional literal | PASS |  |
| drop-table-recreate | query:where: DECIMAL against a string literal | PASS |  |
| drop-table-recreate | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| drop-table-recreate | query:where: NOT IN with a NULL in the list | PASS |  |
| drop-table-recreate | query:where: null-safe equality on a nullable column | PASS |  |
| drop-table-recreate | query:where: a filter on a virtual generated column | PASS |  |
| drop-table-recreate | query:where: SET membership by FIND_IN_SET | PASS |  |
| drop-table-recreate | query:where: SET equality to a member list | PASS |  |
| drop-table-recreate | query:where: VARBINARY equality to a hex literal | PASS |  |
| drop-table-recreate | query:where: JSON path comparisons | PASS |  |
| drop-table-recreate | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| drop-table-recreate | query:where: OR with a NULL-testing branch | PASS |  |
| drop-table-recreate | query:where: row constructor IN | PASS |  |
| drop-table-recreate | query:where: ALL over a subquery | PASS |  |
| drop-table-recreate | query:where: an unsigned column against a negative literal | PASS |  |
| drop-table-recreate | query:where: a string number against an integer column | PASS |  |
| drop-table-recreate | query:where: a general_ci column under PAD SPACE | PASS |  |
| drop-table-recreate | query:left join counts over the unpaired row | PASS |  |
| drop-table-recreate | query:grouped left join counts over the unpaired row | PASS |  |
| drop-table-recreate | query:row compared with an aggregating subquery | PASS |  |
| drop-table-recreate | query:row compared with an aggregating subquery over no rows | PASS |  |
| drop-table-recreate | query:row compared with a correlated aggregating subquery | PASS |  |
| drop-table-recreate | query:the session database beside a table | PASS |  |
| drop-table-recreate | query:calls by either side: one contact | PASS |  |
| drop-table-recreate | query:calls by either side: two contacts | PASS |  |
| drop-table-recreate | query:calls by either side: a name in every spelling | PASS |  |
| drop-table-recreate | query:calls by either side: a name with trailing spaces | PASS |  |
| drop-table-recreate | query:calls by either side: a contact without a number | PASS |  |
| drop-table-recreate | query:calls by either side: no such contact | PASS |  |
| drop-table-recreate | query:calls by either side: neither contact | PASS |  |
| drop-table-recreate | query:calls by either side: a number nobody called | PASS |  |
| drop-table-recreate | query:calls by either side: text parameters | PASS |  |
| drop-table-recreate | query:calls by either side: a NULL parameter | PASS |  |
| drop-table-recreate | query:calls by either side: a number against text | PASS |  |
| drop-table-recreate | query:calls by either side: lists on both sides | PASS |  |
| drop-table-recreate | query:calls by either side: a third column of another collation | PASS |  |
| drop-table-recreate | query:calls by either side: a third column of integers | PASS |  |
| drop-table-recreate | query:calls by either side: or neither side known | PASS |  |
| drop-table-recreate | query:calls by either side: a filter beside | PASS |  |
| drop-table-recreate | query:calls by either side: the last few | PASS |  |
| drop-table-recreate | query:calls by either side: the last by key | PASS |  |
| drop-table-recreate | query:calls by either side: everyone else | PASS |  |
| drop-table-recreate | query:calls by either side: as plain text | PASS |  |
| drop-table-recreate | service:drop-table-recreate:no table left service unexpectedly | PASS |  |
| drop-table-polling | polling:fixtures replicate before the mode switch | PASS |  |
| drop-table-polling | polling:a poll cycle ended before anything is dropped | PASS |  |
| drop-table-polling | polling:database is healthy before the drop | PASS |  |
| drop-table-polling | polling:TRUNCATE empties the replica | PASS |  |
| drop-table-polling | polling:one dropped table does not stop the other tables | PASS |  |
| drop-table-polling | polling:re-probe restores replication for the surviving tables | PASS |  |
| drop-table-polling | drop-table:one dropped under polling leaves the catalog | PASS |  |
| drop-table-polling | drop-table:one dropped beside a probe leaves the catalog | PASS |  |
| drop-table-polling | converge:Dim | PASS |  |
| drop-table-polling | converge:Event | PASS |  |
| drop-table-polling | converge:Fact | PASS |  |
| drop-table-polling | converge:Person | PASS |  |
| drop-table-polling | converge:audit_log | PASS |  |
| drop-table-polling | converge:badges | PASS |  |
| drop-table-polling | converge:bookings | PASS |  |
| drop-table-polling | converge:bundle_products | PASS |  |
| drop-table-polling | converge:checkins | PASS |  |
| drop-table-polling | converge:counters | PASS |  |
| drop-table-polling | converge:customers | PASS |  |
| drop-table-polling | converge:documents | PASS |  |
| drop-table-polling | converge:flash_sales | PASS |  |
| drop-table-polling | converge:keyless_log | PASS |  |
| drop-table-polling | converge:listing_entries | PASS |  |
| drop-table-polling | converge:listing_groups | PASS |  |
| drop-table-polling | converge:marketplaces | PASS |  |
| drop-table-polling | converge:order_items | PASS |  |
| drop-table-polling | converge:orders | PASS |  |
| drop-table-polling | converge:phone_calls | PASS |  |
| drop-table-polling | converge:phone_contacts | PASS |  |
| drop-table-polling | converge:product_reviews | PASS |  |
| drop-table-polling | converge:renamed_target | PASS |  |
| drop-table-polling | converge:sellers | PASS |  |
| drop-table-polling | converge:shipments | PASS |  |
| drop-table-polling | converge:staff | PASS |  |
| drop-table-polling | converge:storefront_followers | PASS |  |
| drop-table-polling | converge:storefronts | PASS |  |
| drop-table-polling | converge:information_schema.columns | PASS |  |
| drop-table-polling | query:composite: one first part, ordered by the second | PASS |  |
| drop-table-polling | query:composite: grouped by the first part | PASS |  |
| drop-table-polling | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| drop-table-polling | query:composite: a range on the first part with a filter on the second | PASS |  |
| drop-table-polling | query:composite: descending key order with a limit | PASS |  |
| drop-table-polling | query:composite: nulls in a non-key column under the key order | PASS |  |
| drop-table-polling | query:composite: text-led key, one tenant and a user range | PASS |  |
| drop-table-polling | query:composite: text-led key grouped by its first part | PASS |  |
| drop-table-polling | query:composite: join on two columns across both composite tables | PASS |  |
| drop-table-polling | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| drop-table-polling | query:conformance: mixed-collation double grouping | PASS |  |
| drop-table-polling | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| drop-table-polling | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| drop-table-polling | query:conformance: case-variant code grouping | PASS |  |
| drop-table-polling | query:conformance: anti-join finds the event-less dimension | PASS |  |
| drop-table-polling | query:conformance: nullable join key NULL-extends | PASS |  |
| drop-table-polling | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| drop-table-polling | query:conformance: date bucketing over the fact table | PASS |  |
| drop-table-polling | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| drop-table-polling | query:point lookup by key | PASS |  |
| drop-table-polling | query:range scan with compound predicate | PASS |  |
| drop-table-polling | query:inner join with aggregation | PASS |  |
| drop-table-polling | query:join with a residual comparison between both inputs | PASS |  |
| drop-table-polling | query:left join keeps rows whose only matches fail the residual | PASS |  |
| drop-table-polling | query:residual comparison through coalesce on a nullable column | PASS |  |
| drop-table-polling | query:created-by and updated-by resolve through separate aliases | PASS |  |
| drop-table-polling | query:alias pair with the join order reversed | PASS |  |
| drop-table-polling | query:four aliases of one table joined in a chain | PASS |  |
| drop-table-polling | query:self-join with a single-side predicate in the ON clause | PASS |  |
| drop-table-polling | query:self-join manager chain preserves the roots | PASS |  |
| drop-table-polling | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| drop-table-polling | query:aliases stay distinct when the empty side joins first | PASS |  |
| drop-table-polling | query:left join preserves unmatched rows | PASS |  |
| drop-table-polling | query:right join preserves unmatched rows | PASS |  |
| drop-table-polling | query:three-way join through items | PASS |  |
| drop-table-polling | query:union all across sources | PASS |  |
| drop-table-polling | query:intersect customer identifiers | PASS |  |
| drop-table-polling | query:except customer identifiers | PASS |  |
| drop-table-polling | query:order by an expression over an aggregate | PASS |  |
| drop-table-polling | query:order by a tree over several aggregates | PASS |  |
| drop-table-polling | query:order by an aggregate absent from the select list | PASS |  |
| drop-table-polling | query:group by with having | PASS |  |
| drop-table-polling | query:conditional decimal sum keeps the fraction | PASS |  |
| drop-table-polling | query:distinct count and min max | PASS |  |
| drop-table-polling | query:uncorrelated in-subquery | PASS |  |
| drop-table-polling | query:correlated exists with inner predicate | PASS |  |
| drop-table-polling | query:correlated scalar aggregate | PASS |  |
| drop-table-polling | query:correlated scalar unique lookup | PASS |  |
| drop-table-polling | query:scalar subquery threshold | PASS |  |
| drop-table-polling | query:non-recursive cte | PASS |  |
| drop-table-polling | query:bounded recursive cte | PASS |  |
| drop-table-polling | query:date bucketing | PASS |  |
| drop-table-polling | query:string functions and like | PASS |  |
| drop-table-polling | query:looker symmetric key helpers | PASS |  |
| drop-table-polling | query:json constructor preserves json versus text | PASS |  |
| drop-table-polling | query:json aggregate embeds documents | PASS |  |
| drop-table-polling | query:regular expression read transforms | PASS |  |
| drop-table-polling | query:case expression buckets | PASS |  |
| drop-table-polling | query:null handling | PASS |  |
| drop-table-polling | query:coalesce and ifnull | PASS |  |
| drop-table-polling | query:enum and set filters | PASS |  |
| drop-table-polling | query:unsigned boundary readback | PASS |  |
| drop-table-polling | query:json: a stored document reads back as the text the source stores | PASS |  |
| drop-table-polling | query:derived table | PASS |  |
| drop-table-polling | query:group_concat single expression | PASS |  |
| drop-table-polling | query:window ranking per group | PASS |  |
| drop-table-polling | query:window share of total over grouped output | PASS |  |
| drop-table-polling | query:window running total | PASS |  |
| drop-table-polling | query:decimal column average beyond simple sum | PASS |  |
| drop-table-polling | query:computed decimal rounds negative digits half away from zero | PASS |  |
| drop-table-polling | query:json extract filter on customer meta | PASS |  |
| drop-table-polling | query:fan-out join group concat line products | PASS |  |
| drop-table-polling | query:outer join customers without recent orders | PASS |  |
| drop-table-polling | query:set op union distinct tiers and statuses | PASS |  |
| drop-table-polling | query:temporal convert and date_format grain | PASS |  |
| drop-table-polling | query:correlated not exists open orders | PASS |  |
| drop-table-polling | query:window lag payment-shaped totals | PASS |  |
| drop-table-polling | query:multi-key join items to orders | PASS |  |
| drop-table-polling | query:between and null-safe coalesce on balance | PASS |  |
| drop-table-polling | query:intersect all-style customer buyers | PASS |  |
| drop-table-polling | query:derived table status revenue share | PASS |  |
| drop-table-polling | query:general_ci: equality folds ASCII case | PASS |  |
| drop-table-polling | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| drop-table-polling | query:unicode_ci: equality folds case and accents | PASS |  |
| drop-table-polling | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-table-polling | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| drop-table-polling | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| drop-table-polling | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| drop-table-polling | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-table-polling | query:unicode_ci: joining on a collated column | PASS |  |
| drop-table-polling | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| drop-table-polling | query:unicode_ci: extremes follow the collation | PASS |  |
| drop-table-polling | query:unicode_ci: IN membership uses the collation | PASS |  |
| drop-table-polling | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| drop-table-polling | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-table-polling | query:general_ci: every supplementary character compares equal | PASS |  |
| drop-table-polling | query:general_ci: grouping partitions by collated equality | PASS |  |
| drop-table-polling | query:general_ci: ordering follows the collation, not code points | PASS |  |
| drop-table-polling | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-table-polling | query:general_ci: joining on a collated column | PASS |  |
| drop-table-polling | query:general_ci: representative spelling of a collated group | PASS |  |
| drop-table-polling | query:general_ci: mixing collations across separate comparisons | PASS |  |
| drop-table-polling | query:enum: order by ascends by declared ordinal | PASS |  |
| drop-table-polling | query:enum: order by descends by declared ordinal | PASS |  |
| drop-table-polling | query:enum: min and max compare as strings | PASS |  |
| drop-table-polling | query:enum: a greater-than range compares as strings | PASS |  |
| drop-table-polling | query:enum: a less-than range compares as strings | PASS |  |
| drop-table-polling | query:enum: between compares as strings | PASS |  |
| drop-table-polling | query:enum: distinct orders by ordinal | PASS |  |
| drop-table-polling | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| drop-table-polling | query:enum: a window order walks the ordinal | PASS |  |
| drop-table-polling | query:collation: mixed grouping answers with per-key folds | PASS |  |
| drop-table-polling | query:collation: distinct counts fold per column collation | PASS |  |
| drop-table-polling | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| drop-table-polling | query:set: order by walks the member bitmask | PASS |  |
| drop-table-polling | query:set: grouping orders groups by bitmask | PASS |  |
| drop-table-polling | query:enum: the empty member groups by its ordinal | PASS |  |
| drop-table-polling | query:enum: the empty member sorts by its ordinal | PASS |  |
| drop-table-polling | query:enum: the empty member is selectable by text | PASS |  |
| drop-table-polling | query:geometry: hex round-trips the internal format | PASS |  |
| drop-table-polling | query:geometry: byte length includes the srid prefix | PASS |  |
| drop-table-polling | query:geometry: null routes filter and count | PASS |  |
| drop-table-polling | query:geometry: spatial functions read replicated geometry | PASS |  |
| drop-table-polling | query:geometry: spatial predicates filter replicated rows | PASS |  |
| drop-table-polling | query:set: find_in_set filters by membership | PASS |  |
| drop-table-polling | query:set: equality is literal, not member-normalized | PASS |  |
| drop-table-polling | query:set: distinct values walk the bitmask including empty | PASS |  |
| drop-table-polling | query:set: grouped counts order by bitmask not text | PASS |  |
| drop-table-polling | query:set: a range predicate compares the bitmask | PASS |  |
| drop-table-polling | query:star: fact with dimension and two audit persons | PASS |  |
| drop-table-polling | query:star: five-alias chain fans out through events | PASS |  |
| drop-table-polling | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| drop-table-polling | query:star: five tables bridge the shop and the star | PASS |  |
| drop-table-polling | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| drop-table-polling | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| drop-table-polling | query:json: length and keys survive null documents | PASS |  |
| drop-table-polling | query:json: contains_path filters the documented rows | PASS |  |
| drop-table-polling | query:json: json_value reads a scalar with sql semantics | PASS |  |
| drop-table-polling | query:json: object construction embeds an extracted scalar | PASS |  |
| drop-table-polling | query:json: search locates a literal value | PASS |  |
| drop-table-polling | query:json: grouping by an extracted scalar | PASS |  |
| drop-table-polling | query:json: merge_patch overlays and reads back | PASS |  |
| drop-table-polling | query:temporal: quarter, weekday and name grains agree | PASS |  |
| drop-table-polling | query:temporal: month-end bucketing via last_day | PASS |  |
| drop-table-polling | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| drop-table-polling | query:temporal: datetime range keeps the year window | PASS |  |
| drop-table-polling | query:temporal: date_sub bound in the predicate | PASS |  |
| drop-table-polling | query:temporal: year-month split grouping | PASS |  |
| drop-table-polling | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| drop-table-polling | query:regex: substr extracts the mail domain | PASS |  |
| drop-table-polling | query:regex: the REGEXP operator anchors a class | PASS |  |
| drop-table-polling | query:regex: replace folds suffix classes before grouping | PASS |  |
| drop-table-polling | query:bi metabase: month grain through convert_tz | PASS |  |
| drop-table-polling | query:bi metabase: iso week bucketing | PASS |  |
| drop-table-polling | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| drop-table-polling | query:bi metabase: previous-period revenue window | PASS |  |
| drop-table-polling | query:bi superset: week-start grain with a rolling average | PASS |  |
| drop-table-polling | query:bi superset: running total over grouped revenue | PASS |  |
| drop-table-polling | query:bi superset: lag and lead against a named window | PASS |  |
| drop-table-polling | query:bi superset: quartile counts from ntile | PASS |  |
| drop-table-polling | query:bi superset: first and last value over an unbounded frame | PASS |  |
| drop-table-polling | query:bi superset: compound interval grains | PASS |  |
| drop-table-polling | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| drop-table-polling | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| drop-table-polling | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| drop-table-polling | query:bi looker: the grouped primary key determines the row | PASS |  |
| drop-table-polling | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| drop-table-polling | query:bi tableau: explicit cast ladder | PASS |  |
| drop-table-polling | query:bi tableau: the stddev and variance family | PASS |  |
| drop-table-polling | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| drop-table-polling | query:bi shared: substring_index dimension cleanup | PASS |  |
| drop-table-polling | query:bi shared: json validity and typed path filter | PASS |  |
| drop-table-polling | query:bi shared: contains_path over several paths at once | PASS |  |
| drop-table-polling | query:bi shared: maketime from extracted parts | PASS |  |
| drop-table-polling | query:bi shared: extract year_month grouping | PASS |  |
| drop-table-polling | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| drop-table-polling | query:staff: three-level management chain with an inactive tail | PASS |  |
| drop-table-polling | query:staff: active split with id extremes | PASS |  |
| drop-table-polling | query:counters: full unsigned ladder readback | PASS |  |
| drop-table-polling | query:counters: greatest and least across widths | PASS |  |
| drop-table-polling | query:dim: enum status split | PASS |  |
| drop-table-polling | query:dim: pattern filter across collated columns | PASS |  |
| drop-table-polling | query:person: anti-join finds owners without facts | PASS |  |
| drop-table-polling | query:person: created-fact counts through a scalar subquery | PASS |  |
| drop-table-polling | query:event: lag over per-dimension timelines | PASS |  |
| drop-table-polling | query:event: daily grain per dimension code | PASS |  |
| drop-table-polling | query:order_items: product rollup without the orders table | PASS |  |
| drop-table-polling | query:shipments: carrier value through the items bridge | PASS |  |
| drop-table-polling | query:json: distinct case variants survive a derived table | PASS |  |
| drop-table-polling | query:storefront: monthly reviewed and expected per seller | PASS |  |
| drop-table-polling | query:storefront: the per-sale rows under the report | PASS |  |
| drop-table-polling | query:storefront: rows, matches and rating sum per sale | PASS |  |
| drop-table-polling | query:storefront: the same membership written as EXISTS | PASS |  |
| drop-table-polling | query:storefront: membership under a RIGHT JOIN | PASS |  |
| drop-table-polling | query:storefront: membership keyed on shopper and locale | PASS |  |
| drop-table-polling | query:storefront: locale membership across case variants | PASS |  |
| drop-table-polling | query:storefront: shopper and staff reviews side by side | PASS |  |
| drop-table-polling | query:storefront: membership correlated through the storefront alias | PASS |  |
| drop-table-polling | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| drop-table-polling | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| drop-table-polling | query:storefront: membership across a storefront range | PASS |  |
| drop-table-polling | query:storefront: membership from a grouped, joined list | PASS |  |
| drop-table-polling | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| drop-table-polling | query:where: a DATE column against a datetime literal with a time | PASS |  |
| drop-table-polling | query:where: a DATE range ending on a leap day | PASS |  |
| drop-table-polling | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| drop-table-polling | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| drop-table-polling | query:where: DATE() of a TIMESTAMP | PASS |  |
| drop-table-polling | query:where: a DATE column against computed text at midnight | PASS |  |
| drop-table-polling | query:where: a DATE column against computed text with a time | PASS |  |
| drop-table-polling | query:where: a DATE column equal to computed text with a time | PASS |  |
| drop-table-polling | query:where: a DATE column in a computed list | PASS |  |
| drop-table-polling | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| drop-table-polling | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| drop-table-polling | query:where: a TIMESTAMP within a computed month | PASS |  |
| drop-table-polling | query:where: DATETIME(6) between computed bounds | PASS |  |
| drop-table-polling | query:where: DATETIME(6) against a fractional literal | PASS |  |
| drop-table-polling | query:where: DECIMAL against a string literal | PASS |  |
| drop-table-polling | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| drop-table-polling | query:where: NOT IN with a NULL in the list | PASS |  |
| drop-table-polling | query:where: null-safe equality on a nullable column | PASS |  |
| drop-table-polling | query:where: a filter on a virtual generated column | PASS |  |
| drop-table-polling | query:where: SET membership by FIND_IN_SET | PASS |  |
| drop-table-polling | query:where: SET equality to a member list | PASS |  |
| drop-table-polling | query:where: VARBINARY equality to a hex literal | PASS |  |
| drop-table-polling | query:where: JSON path comparisons | PASS |  |
| drop-table-polling | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| drop-table-polling | query:where: OR with a NULL-testing branch | PASS |  |
| drop-table-polling | query:where: row constructor IN | PASS |  |
| drop-table-polling | query:where: ALL over a subquery | PASS |  |
| drop-table-polling | query:where: an unsigned column against a negative literal | PASS |  |
| drop-table-polling | query:where: a string number against an integer column | PASS |  |
| drop-table-polling | query:where: a general_ci column under PAD SPACE | PASS |  |
| drop-table-polling | query:left join counts over the unpaired row | PASS |  |
| drop-table-polling | query:grouped left join counts over the unpaired row | PASS |  |
| drop-table-polling | query:row compared with an aggregating subquery | PASS |  |
| drop-table-polling | query:row compared with an aggregating subquery over no rows | PASS |  |
| drop-table-polling | query:row compared with a correlated aggregating subquery | PASS |  |
| drop-table-polling | query:the session database beside a table | PASS |  |
| drop-table-polling | query:calls by either side: one contact | PASS |  |
| drop-table-polling | query:calls by either side: two contacts | PASS |  |
| drop-table-polling | query:calls by either side: a name in every spelling | PASS |  |
| drop-table-polling | query:calls by either side: a name with trailing spaces | PASS |  |
| drop-table-polling | query:calls by either side: a contact without a number | PASS |  |
| drop-table-polling | query:calls by either side: no such contact | PASS |  |
| drop-table-polling | query:calls by either side: neither contact | PASS |  |
| drop-table-polling | query:calls by either side: a number nobody called | PASS |  |
| drop-table-polling | query:calls by either side: text parameters | PASS |  |
| drop-table-polling | query:calls by either side: a NULL parameter | PASS |  |
| drop-table-polling | query:calls by either side: a number against text | PASS |  |
| drop-table-polling | query:calls by either side: lists on both sides | PASS |  |
| drop-table-polling | query:calls by either side: a third column of another collation | PASS |  |
| drop-table-polling | query:calls by either side: a third column of integers | PASS |  |
| drop-table-polling | query:calls by either side: or neither side known | PASS |  |
| drop-table-polling | query:calls by either side: a filter beside | PASS |  |
| drop-table-polling | query:calls by either side: the last few | PASS |  |
| drop-table-polling | query:calls by either side: the last by key | PASS |  |
| drop-table-polling | query:calls by either side: everyone else | PASS |  |
| drop-table-polling | query:calls by either side: as plain text | PASS |  |
| drop-table-polling | service:drop-table-polling:no table left service unexpectedly | PASS |  |
| restart-during-snapshot | restart-during-snapshot:interrupts a copy in flight | PASS |  |
| restart-during-snapshot | restart-during-snapshot:the database resumes replicating on its own | PASS |  |
| restart-during-snapshot | restart-during-snapshot:every row arrives after the resume | PASS | big: 300000 of 300000 |
| restart-during-snapshot | restart-during-snapshot:no table is left quarantined | PASS |  |
| restart-during-snapshot | converge:Dim | PASS |  |
| restart-during-snapshot | converge:Event | PASS |  |
| restart-during-snapshot | converge:Fact | PASS |  |
| restart-during-snapshot | converge:Person | PASS |  |
| restart-during-snapshot | converge:audit_log | PASS |  |
| restart-during-snapshot | converge:badges | PASS |  |
| restart-during-snapshot | converge:bookings | PASS |  |
| restart-during-snapshot | converge:bundle_products | PASS |  |
| restart-during-snapshot | converge:checkins | PASS |  |
| restart-during-snapshot | converge:counters | PASS |  |
| restart-during-snapshot | converge:customers | PASS |  |
| restart-during-snapshot | converge:documents | PASS |  |
| restart-during-snapshot | converge:flash_sales | PASS |  |
| restart-during-snapshot | converge:keyless_log | PASS |  |
| restart-during-snapshot | converge:listing_entries | PASS |  |
| restart-during-snapshot | converge:listing_groups | PASS |  |
| restart-during-snapshot | converge:marketplaces | PASS |  |
| restart-during-snapshot | converge:order_items | PASS |  |
| restart-during-snapshot | converge:orders | PASS |  |
| restart-during-snapshot | converge:phone_calls | PASS |  |
| restart-during-snapshot | converge:phone_contacts | PASS |  |
| restart-during-snapshot | converge:product_reviews | PASS |  |
| restart-during-snapshot | converge:renamed_target | PASS |  |
| restart-during-snapshot | converge:sellers | PASS |  |
| restart-during-snapshot | converge:shipments | PASS |  |
| restart-during-snapshot | converge:staff | PASS |  |
| restart-during-snapshot | converge:storefront_followers | PASS |  |
| restart-during-snapshot | converge:storefronts | PASS |  |
| restart-during-snapshot | converge:information_schema.columns | PASS |  |
| restart-during-snapshot | query:composite: one first part, ordered by the second | PASS |  |
| restart-during-snapshot | query:composite: grouped by the first part | PASS |  |
| restart-during-snapshot | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| restart-during-snapshot | query:composite: a range on the first part with a filter on the second | PASS |  |
| restart-during-snapshot | query:composite: descending key order with a limit | PASS |  |
| restart-during-snapshot | query:composite: nulls in a non-key column under the key order | PASS |  |
| restart-during-snapshot | query:composite: text-led key, one tenant and a user range | PASS |  |
| restart-during-snapshot | query:composite: text-led key grouped by its first part | PASS |  |
| restart-during-snapshot | query:composite: join on two columns across both composite tables | PASS |  |
| restart-during-snapshot | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| restart-during-snapshot | query:conformance: mixed-collation double grouping | PASS |  |
| restart-during-snapshot | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| restart-during-snapshot | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| restart-during-snapshot | query:conformance: case-variant code grouping | PASS |  |
| restart-during-snapshot | query:conformance: anti-join finds the event-less dimension | PASS |  |
| restart-during-snapshot | query:conformance: nullable join key NULL-extends | PASS |  |
| restart-during-snapshot | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| restart-during-snapshot | query:conformance: date bucketing over the fact table | PASS |  |
| restart-during-snapshot | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| restart-during-snapshot | query:point lookup by key | PASS |  |
| restart-during-snapshot | query:range scan with compound predicate | PASS |  |
| restart-during-snapshot | query:inner join with aggregation | PASS |  |
| restart-during-snapshot | query:join with a residual comparison between both inputs | PASS |  |
| restart-during-snapshot | query:left join keeps rows whose only matches fail the residual | PASS |  |
| restart-during-snapshot | query:residual comparison through coalesce on a nullable column | PASS |  |
| restart-during-snapshot | query:created-by and updated-by resolve through separate aliases | PASS |  |
| restart-during-snapshot | query:alias pair with the join order reversed | PASS |  |
| restart-during-snapshot | query:four aliases of one table joined in a chain | PASS |  |
| restart-during-snapshot | query:self-join with a single-side predicate in the ON clause | PASS |  |
| restart-during-snapshot | query:self-join manager chain preserves the roots | PASS |  |
| restart-during-snapshot | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| restart-during-snapshot | query:aliases stay distinct when the empty side joins first | PASS |  |
| restart-during-snapshot | query:left join preserves unmatched rows | PASS |  |
| restart-during-snapshot | query:right join preserves unmatched rows | PASS |  |
| restart-during-snapshot | query:three-way join through items | PASS |  |
| restart-during-snapshot | query:union all across sources | PASS |  |
| restart-during-snapshot | query:intersect customer identifiers | PASS |  |
| restart-during-snapshot | query:except customer identifiers | PASS |  |
| restart-during-snapshot | query:order by an expression over an aggregate | PASS |  |
| restart-during-snapshot | query:order by a tree over several aggregates | PASS |  |
| restart-during-snapshot | query:order by an aggregate absent from the select list | PASS |  |
| restart-during-snapshot | query:group by with having | PASS |  |
| restart-during-snapshot | query:conditional decimal sum keeps the fraction | PASS |  |
| restart-during-snapshot | query:distinct count and min max | PASS |  |
| restart-during-snapshot | query:uncorrelated in-subquery | PASS |  |
| restart-during-snapshot | query:correlated exists with inner predicate | PASS |  |
| restart-during-snapshot | query:correlated scalar aggregate | PASS |  |
| restart-during-snapshot | query:correlated scalar unique lookup | PASS |  |
| restart-during-snapshot | query:scalar subquery threshold | PASS |  |
| restart-during-snapshot | query:non-recursive cte | PASS |  |
| restart-during-snapshot | query:bounded recursive cte | PASS |  |
| restart-during-snapshot | query:date bucketing | PASS |  |
| restart-during-snapshot | query:string functions and like | PASS |  |
| restart-during-snapshot | query:looker symmetric key helpers | PASS |  |
| restart-during-snapshot | query:json constructor preserves json versus text | PASS |  |
| restart-during-snapshot | query:json aggregate embeds documents | PASS |  |
| restart-during-snapshot | query:regular expression read transforms | PASS |  |
| restart-during-snapshot | query:case expression buckets | PASS |  |
| restart-during-snapshot | query:null handling | PASS |  |
| restart-during-snapshot | query:coalesce and ifnull | PASS |  |
| restart-during-snapshot | query:enum and set filters | PASS |  |
| restart-during-snapshot | query:unsigned boundary readback | PASS |  |
| restart-during-snapshot | query:json: a stored document reads back as the text the source stores | PASS |  |
| restart-during-snapshot | query:derived table | PASS |  |
| restart-during-snapshot | query:group_concat single expression | PASS |  |
| restart-during-snapshot | query:window ranking per group | PASS |  |
| restart-during-snapshot | query:window share of total over grouped output | PASS |  |
| restart-during-snapshot | query:window running total | PASS |  |
| restart-during-snapshot | query:decimal column average beyond simple sum | PASS |  |
| restart-during-snapshot | query:computed decimal rounds negative digits half away from zero | PASS |  |
| restart-during-snapshot | query:json extract filter on customer meta | PASS |  |
| restart-during-snapshot | query:fan-out join group concat line products | PASS |  |
| restart-during-snapshot | query:outer join customers without recent orders | PASS |  |
| restart-during-snapshot | query:set op union distinct tiers and statuses | PASS |  |
| restart-during-snapshot | query:temporal convert and date_format grain | PASS |  |
| restart-during-snapshot | query:correlated not exists open orders | PASS |  |
| restart-during-snapshot | query:window lag payment-shaped totals | PASS |  |
| restart-during-snapshot | query:multi-key join items to orders | PASS |  |
| restart-during-snapshot | query:between and null-safe coalesce on balance | PASS |  |
| restart-during-snapshot | query:intersect all-style customer buyers | PASS |  |
| restart-during-snapshot | query:derived table status revenue share | PASS |  |
| restart-during-snapshot | query:general_ci: equality folds ASCII case | PASS |  |
| restart-during-snapshot | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| restart-during-snapshot | query:unicode_ci: equality folds case and accents | PASS |  |
| restart-during-snapshot | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| restart-during-snapshot | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| restart-during-snapshot | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| restart-during-snapshot | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| restart-during-snapshot | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| restart-during-snapshot | query:unicode_ci: joining on a collated column | PASS |  |
| restart-during-snapshot | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| restart-during-snapshot | query:unicode_ci: extremes follow the collation | PASS |  |
| restart-during-snapshot | query:unicode_ci: IN membership uses the collation | PASS |  |
| restart-during-snapshot | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| restart-during-snapshot | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| restart-during-snapshot | query:general_ci: every supplementary character compares equal | PASS |  |
| restart-during-snapshot | query:general_ci: grouping partitions by collated equality | PASS |  |
| restart-during-snapshot | query:general_ci: ordering follows the collation, not code points | PASS |  |
| restart-during-snapshot | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| restart-during-snapshot | query:general_ci: joining on a collated column | PASS |  |
| restart-during-snapshot | query:general_ci: representative spelling of a collated group | PASS |  |
| restart-during-snapshot | query:general_ci: mixing collations across separate comparisons | PASS |  |
| restart-during-snapshot | query:enum: order by ascends by declared ordinal | PASS |  |
| restart-during-snapshot | query:enum: order by descends by declared ordinal | PASS |  |
| restart-during-snapshot | query:enum: min and max compare as strings | PASS |  |
| restart-during-snapshot | query:enum: a greater-than range compares as strings | PASS |  |
| restart-during-snapshot | query:enum: a less-than range compares as strings | PASS |  |
| restart-during-snapshot | query:enum: between compares as strings | PASS |  |
| restart-during-snapshot | query:enum: distinct orders by ordinal | PASS |  |
| restart-during-snapshot | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| restart-during-snapshot | query:enum: a window order walks the ordinal | PASS |  |
| restart-during-snapshot | query:collation: mixed grouping answers with per-key folds | PASS |  |
| restart-during-snapshot | query:collation: distinct counts fold per column collation | PASS |  |
| restart-during-snapshot | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| restart-during-snapshot | query:set: order by walks the member bitmask | PASS |  |
| restart-during-snapshot | query:set: grouping orders groups by bitmask | PASS |  |
| restart-during-snapshot | query:enum: the empty member groups by its ordinal | PASS |  |
| restart-during-snapshot | query:enum: the empty member sorts by its ordinal | PASS |  |
| restart-during-snapshot | query:enum: the empty member is selectable by text | PASS |  |
| restart-during-snapshot | query:geometry: hex round-trips the internal format | PASS |  |
| restart-during-snapshot | query:geometry: byte length includes the srid prefix | PASS |  |
| restart-during-snapshot | query:geometry: null routes filter and count | PASS |  |
| restart-during-snapshot | query:geometry: spatial functions read replicated geometry | PASS |  |
| restart-during-snapshot | query:geometry: spatial predicates filter replicated rows | PASS |  |
| restart-during-snapshot | query:set: find_in_set filters by membership | PASS |  |
| restart-during-snapshot | query:set: equality is literal, not member-normalized | PASS |  |
| restart-during-snapshot | query:set: distinct values walk the bitmask including empty | PASS |  |
| restart-during-snapshot | query:set: grouped counts order by bitmask not text | PASS |  |
| restart-during-snapshot | query:set: a range predicate compares the bitmask | PASS |  |
| restart-during-snapshot | query:star: fact with dimension and two audit persons | PASS |  |
| restart-during-snapshot | query:star: five-alias chain fans out through events | PASS |  |
| restart-during-snapshot | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| restart-during-snapshot | query:star: five tables bridge the shop and the star | PASS |  |
| restart-during-snapshot | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| restart-during-snapshot | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| restart-during-snapshot | query:json: length and keys survive null documents | PASS |  |
| restart-during-snapshot | query:json: contains_path filters the documented rows | PASS |  |
| restart-during-snapshot | query:json: json_value reads a scalar with sql semantics | PASS |  |
| restart-during-snapshot | query:json: object construction embeds an extracted scalar | PASS |  |
| restart-during-snapshot | query:json: search locates a literal value | PASS |  |
| restart-during-snapshot | query:json: grouping by an extracted scalar | PASS |  |
| restart-during-snapshot | query:json: merge_patch overlays and reads back | PASS |  |
| restart-during-snapshot | query:temporal: quarter, weekday and name grains agree | PASS |  |
| restart-during-snapshot | query:temporal: month-end bucketing via last_day | PASS |  |
| restart-during-snapshot | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| restart-during-snapshot | query:temporal: datetime range keeps the year window | PASS |  |
| restart-during-snapshot | query:temporal: date_sub bound in the predicate | PASS |  |
| restart-during-snapshot | query:temporal: year-month split grouping | PASS |  |
| restart-during-snapshot | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| restart-during-snapshot | query:regex: substr extracts the mail domain | PASS |  |
| restart-during-snapshot | query:regex: the REGEXP operator anchors a class | PASS |  |
| restart-during-snapshot | query:regex: replace folds suffix classes before grouping | PASS |  |
| restart-during-snapshot | query:bi metabase: month grain through convert_tz | PASS |  |
| restart-during-snapshot | query:bi metabase: iso week bucketing | PASS |  |
| restart-during-snapshot | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| restart-during-snapshot | query:bi metabase: previous-period revenue window | PASS |  |
| restart-during-snapshot | query:bi superset: week-start grain with a rolling average | PASS |  |
| restart-during-snapshot | query:bi superset: running total over grouped revenue | PASS |  |
| restart-during-snapshot | query:bi superset: lag and lead against a named window | PASS |  |
| restart-during-snapshot | query:bi superset: quartile counts from ntile | PASS |  |
| restart-during-snapshot | query:bi superset: first and last value over an unbounded frame | PASS |  |
| restart-during-snapshot | query:bi superset: compound interval grains | PASS |  |
| restart-during-snapshot | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| restart-during-snapshot | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| restart-during-snapshot | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| restart-during-snapshot | query:bi looker: the grouped primary key determines the row | PASS |  |
| restart-during-snapshot | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| restart-during-snapshot | query:bi tableau: explicit cast ladder | PASS |  |
| restart-during-snapshot | query:bi tableau: the stddev and variance family | PASS |  |
| restart-during-snapshot | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| restart-during-snapshot | query:bi shared: substring_index dimension cleanup | PASS |  |
| restart-during-snapshot | query:bi shared: json validity and typed path filter | PASS |  |
| restart-during-snapshot | query:bi shared: contains_path over several paths at once | PASS |  |
| restart-during-snapshot | query:bi shared: maketime from extracted parts | PASS |  |
| restart-during-snapshot | query:bi shared: extract year_month grouping | PASS |  |
| restart-during-snapshot | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| restart-during-snapshot | query:staff: three-level management chain with an inactive tail | PASS |  |
| restart-during-snapshot | query:staff: active split with id extremes | PASS |  |
| restart-during-snapshot | query:counters: full unsigned ladder readback | PASS |  |
| restart-during-snapshot | query:counters: greatest and least across widths | PASS |  |
| restart-during-snapshot | query:dim: enum status split | PASS |  |
| restart-during-snapshot | query:dim: pattern filter across collated columns | PASS |  |
| restart-during-snapshot | query:person: anti-join finds owners without facts | PASS |  |
| restart-during-snapshot | query:person: created-fact counts through a scalar subquery | PASS |  |
| restart-during-snapshot | query:event: lag over per-dimension timelines | PASS |  |
| restart-during-snapshot | query:event: daily grain per dimension code | PASS |  |
| restart-during-snapshot | query:order_items: product rollup without the orders table | PASS |  |
| restart-during-snapshot | query:shipments: carrier value through the items bridge | PASS |  |
| restart-during-snapshot | query:json: distinct case variants survive a derived table | PASS |  |
| restart-during-snapshot | query:storefront: monthly reviewed and expected per seller | PASS |  |
| restart-during-snapshot | query:storefront: the per-sale rows under the report | PASS |  |
| restart-during-snapshot | query:storefront: rows, matches and rating sum per sale | PASS |  |
| restart-during-snapshot | query:storefront: the same membership written as EXISTS | PASS |  |
| restart-during-snapshot | query:storefront: membership under a RIGHT JOIN | PASS |  |
| restart-during-snapshot | query:storefront: membership keyed on shopper and locale | PASS |  |
| restart-during-snapshot | query:storefront: locale membership across case variants | PASS |  |
| restart-during-snapshot | query:storefront: shopper and staff reviews side by side | PASS |  |
| restart-during-snapshot | query:storefront: membership correlated through the storefront alias | PASS |  |
| restart-during-snapshot | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| restart-during-snapshot | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| restart-during-snapshot | query:storefront: membership across a storefront range | PASS |  |
| restart-during-snapshot | query:storefront: membership from a grouped, joined list | PASS |  |
| restart-during-snapshot | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| restart-during-snapshot | query:where: a DATE column against a datetime literal with a time | PASS |  |
| restart-during-snapshot | query:where: a DATE range ending on a leap day | PASS |  |
| restart-during-snapshot | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| restart-during-snapshot | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| restart-during-snapshot | query:where: DATE() of a TIMESTAMP | PASS |  |
| restart-during-snapshot | query:where: a DATE column against computed text at midnight | PASS |  |
| restart-during-snapshot | query:where: a DATE column against computed text with a time | PASS |  |
| restart-during-snapshot | query:where: a DATE column equal to computed text with a time | PASS |  |
| restart-during-snapshot | query:where: a DATE column in a computed list | PASS |  |
| restart-during-snapshot | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| restart-during-snapshot | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| restart-during-snapshot | query:where: a TIMESTAMP within a computed month | PASS |  |
| restart-during-snapshot | query:where: DATETIME(6) between computed bounds | PASS |  |
| restart-during-snapshot | query:where: DATETIME(6) against a fractional literal | PASS |  |
| restart-during-snapshot | query:where: DECIMAL against a string literal | PASS |  |
| restart-during-snapshot | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| restart-during-snapshot | query:where: NOT IN with a NULL in the list | PASS |  |
| restart-during-snapshot | query:where: null-safe equality on a nullable column | PASS |  |
| restart-during-snapshot | query:where: a filter on a virtual generated column | PASS |  |
| restart-during-snapshot | query:where: SET membership by FIND_IN_SET | PASS |  |
| restart-during-snapshot | query:where: SET equality to a member list | PASS |  |
| restart-during-snapshot | query:where: VARBINARY equality to a hex literal | PASS |  |
| restart-during-snapshot | query:where: JSON path comparisons | PASS |  |
| restart-during-snapshot | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| restart-during-snapshot | query:where: OR with a NULL-testing branch | PASS |  |
| restart-during-snapshot | query:where: row constructor IN | PASS |  |
| restart-during-snapshot | query:where: ALL over a subquery | PASS |  |
| restart-during-snapshot | query:where: an unsigned column against a negative literal | PASS |  |
| restart-during-snapshot | query:where: a string number against an integer column | PASS |  |
| restart-during-snapshot | query:where: a general_ci column under PAD SPACE | PASS |  |
| restart-during-snapshot | query:left join counts over the unpaired row | PASS |  |
| restart-during-snapshot | query:grouped left join counts over the unpaired row | PASS |  |
| restart-during-snapshot | query:row compared with an aggregating subquery | PASS |  |
| restart-during-snapshot | query:row compared with an aggregating subquery over no rows | PASS |  |
| restart-during-snapshot | query:row compared with a correlated aggregating subquery | PASS |  |
| restart-during-snapshot | query:the session database beside a table | PASS |  |
| restart-during-snapshot | query:calls by either side: one contact | PASS |  |
| restart-during-snapshot | query:calls by either side: two contacts | PASS |  |
| restart-during-snapshot | query:calls by either side: a name in every spelling | PASS |  |
| restart-during-snapshot | query:calls by either side: a name with trailing spaces | PASS |  |
| restart-during-snapshot | query:calls by either side: a contact without a number | PASS |  |
| restart-during-snapshot | query:calls by either side: no such contact | PASS |  |
| restart-during-snapshot | query:calls by either side: neither contact | PASS |  |
| restart-during-snapshot | query:calls by either side: a number nobody called | PASS |  |
| restart-during-snapshot | query:calls by either side: text parameters | PASS |  |
| restart-during-snapshot | query:calls by either side: a NULL parameter | PASS |  |
| restart-during-snapshot | query:calls by either side: a number against text | PASS |  |
| restart-during-snapshot | query:calls by either side: lists on both sides | PASS |  |
| restart-during-snapshot | query:calls by either side: a third column of another collation | PASS |  |
| restart-during-snapshot | query:calls by either side: a third column of integers | PASS |  |
| restart-during-snapshot | query:calls by either side: or neither side known | PASS |  |
| restart-during-snapshot | query:calls by either side: a filter beside | PASS |  |
| restart-during-snapshot | query:calls by either side: the last few | PASS |  |
| restart-during-snapshot | query:calls by either side: the last by key | PASS |  |
| restart-during-snapshot | query:calls by either side: everyone else | PASS |  |
| restart-during-snapshot | query:calls by either side: as plain text | PASS |  |
| restart-during-snapshot | service:restart-during-snapshot:no table left service unexpectedly | PASS |  |
| restart-during-resync | restart-during-resync:interrupts a resync in flight | PASS |  |
| restart-during-resync | restart-during-resync:the interrupted table comes back on its own | PASS |  |
| restart-during-resync | restart-during-resync:the other table never leaves streaming | PASS |  |
| restart-during-resync | restart-during-resync:no whole-database snapshot ran for a one-table repair | PASS | 1 snapshot run(s) recorded; the initial copy is the only one allowed |
| restart-during-resync | restart-during-resync:the stream keeps applying while the table is repaired | PASS |  |
| restart-during-resync | restart-during-resync:every row of the repaired table arrives | PASS | big: 200000 of 200000 |
| restart-during-resync | converge:Dim | PASS |  |
| restart-during-resync | converge:Event | PASS |  |
| restart-during-resync | converge:Fact | PASS |  |
| restart-during-resync | converge:Person | PASS |  |
| restart-during-resync | converge:audit_log | PASS |  |
| restart-during-resync | converge:badges | PASS |  |
| restart-during-resync | converge:bookings | PASS |  |
| restart-during-resync | converge:bundle_products | PASS |  |
| restart-during-resync | converge:checkins | PASS |  |
| restart-during-resync | converge:counters | PASS |  |
| restart-during-resync | converge:customers | PASS |  |
| restart-during-resync | converge:documents | PASS |  |
| restart-during-resync | converge:flash_sales | PASS |  |
| restart-during-resync | converge:keyless_log | PASS |  |
| restart-during-resync | converge:listing_entries | PASS |  |
| restart-during-resync | converge:listing_groups | PASS |  |
| restart-during-resync | converge:marketplaces | PASS |  |
| restart-during-resync | converge:order_items | PASS |  |
| restart-during-resync | converge:orders | PASS |  |
| restart-during-resync | converge:phone_calls | PASS |  |
| restart-during-resync | converge:phone_contacts | PASS |  |
| restart-during-resync | converge:product_reviews | PASS |  |
| restart-during-resync | converge:renamed_target | PASS |  |
| restart-during-resync | converge:sellers | PASS |  |
| restart-during-resync | converge:shipments | PASS |  |
| restart-during-resync | converge:staff | PASS |  |
| restart-during-resync | converge:storefront_followers | PASS |  |
| restart-during-resync | converge:storefronts | PASS |  |
| restart-during-resync | converge:information_schema.columns | PASS |  |
| restart-during-resync | query:composite: one first part, ordered by the second | PASS |  |
| restart-during-resync | query:composite: grouped by the first part | PASS |  |
| restart-during-resync | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| restart-during-resync | query:composite: a range on the first part with a filter on the second | PASS |  |
| restart-during-resync | query:composite: descending key order with a limit | PASS |  |
| restart-during-resync | query:composite: nulls in a non-key column under the key order | PASS |  |
| restart-during-resync | query:composite: text-led key, one tenant and a user range | PASS |  |
| restart-during-resync | query:composite: text-led key grouped by its first part | PASS |  |
| restart-during-resync | query:composite: join on two columns across both composite tables | PASS |  |
| restart-during-resync | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| restart-during-resync | query:conformance: mixed-collation double grouping | PASS |  |
| restart-during-resync | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| restart-during-resync | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| restart-during-resync | query:conformance: case-variant code grouping | PASS |  |
| restart-during-resync | query:conformance: anti-join finds the event-less dimension | PASS |  |
| restart-during-resync | query:conformance: nullable join key NULL-extends | PASS |  |
| restart-during-resync | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| restart-during-resync | query:conformance: date bucketing over the fact table | PASS |  |
| restart-during-resync | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| restart-during-resync | query:point lookup by key | PASS |  |
| restart-during-resync | query:range scan with compound predicate | PASS |  |
| restart-during-resync | query:inner join with aggregation | PASS |  |
| restart-during-resync | query:join with a residual comparison between both inputs | PASS |  |
| restart-during-resync | query:left join keeps rows whose only matches fail the residual | PASS |  |
| restart-during-resync | query:residual comparison through coalesce on a nullable column | PASS |  |
| restart-during-resync | query:created-by and updated-by resolve through separate aliases | PASS |  |
| restart-during-resync | query:alias pair with the join order reversed | PASS |  |
| restart-during-resync | query:four aliases of one table joined in a chain | PASS |  |
| restart-during-resync | query:self-join with a single-side predicate in the ON clause | PASS |  |
| restart-during-resync | query:self-join manager chain preserves the roots | PASS |  |
| restart-during-resync | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| restart-during-resync | query:aliases stay distinct when the empty side joins first | PASS |  |
| restart-during-resync | query:left join preserves unmatched rows | PASS |  |
| restart-during-resync | query:right join preserves unmatched rows | PASS |  |
| restart-during-resync | query:three-way join through items | PASS |  |
| restart-during-resync | query:union all across sources | PASS |  |
| restart-during-resync | query:intersect customer identifiers | PASS |  |
| restart-during-resync | query:except customer identifiers | PASS |  |
| restart-during-resync | query:order by an expression over an aggregate | PASS |  |
| restart-during-resync | query:order by a tree over several aggregates | PASS |  |
| restart-during-resync | query:order by an aggregate absent from the select list | PASS |  |
| restart-during-resync | query:group by with having | PASS |  |
| restart-during-resync | query:conditional decimal sum keeps the fraction | PASS |  |
| restart-during-resync | query:distinct count and min max | PASS |  |
| restart-during-resync | query:uncorrelated in-subquery | PASS |  |
| restart-during-resync | query:correlated exists with inner predicate | PASS |  |
| restart-during-resync | query:correlated scalar aggregate | PASS |  |
| restart-during-resync | query:correlated scalar unique lookup | PASS |  |
| restart-during-resync | query:scalar subquery threshold | PASS |  |
| restart-during-resync | query:non-recursive cte | PASS |  |
| restart-during-resync | query:bounded recursive cte | PASS |  |
| restart-during-resync | query:date bucketing | PASS |  |
| restart-during-resync | query:string functions and like | PASS |  |
| restart-during-resync | query:looker symmetric key helpers | PASS |  |
| restart-during-resync | query:json constructor preserves json versus text | PASS |  |
| restart-during-resync | query:json aggregate embeds documents | PASS |  |
| restart-during-resync | query:regular expression read transforms | PASS |  |
| restart-during-resync | query:case expression buckets | PASS |  |
| restart-during-resync | query:null handling | PASS |  |
| restart-during-resync | query:coalesce and ifnull | PASS |  |
| restart-during-resync | query:enum and set filters | PASS |  |
| restart-during-resync | query:unsigned boundary readback | PASS |  |
| restart-during-resync | query:json: a stored document reads back as the text the source stores | PASS |  |
| restart-during-resync | query:derived table | PASS |  |
| restart-during-resync | query:group_concat single expression | PASS |  |
| restart-during-resync | query:window ranking per group | PASS |  |
| restart-during-resync | query:window share of total over grouped output | PASS |  |
| restart-during-resync | query:window running total | PASS |  |
| restart-during-resync | query:decimal column average beyond simple sum | PASS |  |
| restart-during-resync | query:computed decimal rounds negative digits half away from zero | PASS |  |
| restart-during-resync | query:json extract filter on customer meta | PASS |  |
| restart-during-resync | query:fan-out join group concat line products | PASS |  |
| restart-during-resync | query:outer join customers without recent orders | PASS |  |
| restart-during-resync | query:set op union distinct tiers and statuses | PASS |  |
| restart-during-resync | query:temporal convert and date_format grain | PASS |  |
| restart-during-resync | query:correlated not exists open orders | PASS |  |
| restart-during-resync | query:window lag payment-shaped totals | PASS |  |
| restart-during-resync | query:multi-key join items to orders | PASS |  |
| restart-during-resync | query:between and null-safe coalesce on balance | PASS |  |
| restart-during-resync | query:intersect all-style customer buyers | PASS |  |
| restart-during-resync | query:derived table status revenue share | PASS |  |
| restart-during-resync | query:general_ci: equality folds ASCII case | PASS |  |
| restart-during-resync | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| restart-during-resync | query:unicode_ci: equality folds case and accents | PASS |  |
| restart-during-resync | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| restart-during-resync | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| restart-during-resync | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| restart-during-resync | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| restart-during-resync | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| restart-during-resync | query:unicode_ci: joining on a collated column | PASS |  |
| restart-during-resync | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| restart-during-resync | query:unicode_ci: extremes follow the collation | PASS |  |
| restart-during-resync | query:unicode_ci: IN membership uses the collation | PASS |  |
| restart-during-resync | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| restart-during-resync | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| restart-during-resync | query:general_ci: every supplementary character compares equal | PASS |  |
| restart-during-resync | query:general_ci: grouping partitions by collated equality | PASS |  |
| restart-during-resync | query:general_ci: ordering follows the collation, not code points | PASS |  |
| restart-during-resync | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| restart-during-resync | query:general_ci: joining on a collated column | PASS |  |
| restart-during-resync | query:general_ci: representative spelling of a collated group | PASS |  |
| restart-during-resync | query:general_ci: mixing collations across separate comparisons | PASS |  |
| restart-during-resync | query:enum: order by ascends by declared ordinal | PASS |  |
| restart-during-resync | query:enum: order by descends by declared ordinal | PASS |  |
| restart-during-resync | query:enum: min and max compare as strings | PASS |  |
| restart-during-resync | query:enum: a greater-than range compares as strings | PASS |  |
| restart-during-resync | query:enum: a less-than range compares as strings | PASS |  |
| restart-during-resync | query:enum: between compares as strings | PASS |  |
| restart-during-resync | query:enum: distinct orders by ordinal | PASS |  |
| restart-during-resync | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| restart-during-resync | query:enum: a window order walks the ordinal | PASS |  |
| restart-during-resync | query:collation: mixed grouping answers with per-key folds | PASS |  |
| restart-during-resync | query:collation: distinct counts fold per column collation | PASS |  |
| restart-during-resync | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| restart-during-resync | query:set: order by walks the member bitmask | PASS |  |
| restart-during-resync | query:set: grouping orders groups by bitmask | PASS |  |
| restart-during-resync | query:enum: the empty member groups by its ordinal | PASS |  |
| restart-during-resync | query:enum: the empty member sorts by its ordinal | PASS |  |
| restart-during-resync | query:enum: the empty member is selectable by text | PASS |  |
| restart-during-resync | query:geometry: hex round-trips the internal format | PASS |  |
| restart-during-resync | query:geometry: byte length includes the srid prefix | PASS |  |
| restart-during-resync | query:geometry: null routes filter and count | PASS |  |
| restart-during-resync | query:geometry: spatial functions read replicated geometry | PASS |  |
| restart-during-resync | query:geometry: spatial predicates filter replicated rows | PASS |  |
| restart-during-resync | query:set: find_in_set filters by membership | PASS |  |
| restart-during-resync | query:set: equality is literal, not member-normalized | PASS |  |
| restart-during-resync | query:set: distinct values walk the bitmask including empty | PASS |  |
| restart-during-resync | query:set: grouped counts order by bitmask not text | PASS |  |
| restart-during-resync | query:set: a range predicate compares the bitmask | PASS |  |
| restart-during-resync | query:star: fact with dimension and two audit persons | PASS |  |
| restart-during-resync | query:star: five-alias chain fans out through events | PASS |  |
| restart-during-resync | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| restart-during-resync | query:star: five tables bridge the shop and the star | PASS |  |
| restart-during-resync | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| restart-during-resync | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| restart-during-resync | query:json: length and keys survive null documents | PASS |  |
| restart-during-resync | query:json: contains_path filters the documented rows | PASS |  |
| restart-during-resync | query:json: json_value reads a scalar with sql semantics | PASS |  |
| restart-during-resync | query:json: object construction embeds an extracted scalar | PASS |  |
| restart-during-resync | query:json: search locates a literal value | PASS |  |
| restart-during-resync | query:json: grouping by an extracted scalar | PASS |  |
| restart-during-resync | query:json: merge_patch overlays and reads back | PASS |  |
| restart-during-resync | query:temporal: quarter, weekday and name grains agree | PASS |  |
| restart-during-resync | query:temporal: month-end bucketing via last_day | PASS |  |
| restart-during-resync | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| restart-during-resync | query:temporal: datetime range keeps the year window | PASS |  |
| restart-during-resync | query:temporal: date_sub bound in the predicate | PASS |  |
| restart-during-resync | query:temporal: year-month split grouping | PASS |  |
| restart-during-resync | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| restart-during-resync | query:regex: substr extracts the mail domain | PASS |  |
| restart-during-resync | query:regex: the REGEXP operator anchors a class | PASS |  |
| restart-during-resync | query:regex: replace folds suffix classes before grouping | PASS |  |
| restart-during-resync | query:bi metabase: month grain through convert_tz | PASS |  |
| restart-during-resync | query:bi metabase: iso week bucketing | PASS |  |
| restart-during-resync | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| restart-during-resync | query:bi metabase: previous-period revenue window | PASS |  |
| restart-during-resync | query:bi superset: week-start grain with a rolling average | PASS |  |
| restart-during-resync | query:bi superset: running total over grouped revenue | PASS |  |
| restart-during-resync | query:bi superset: lag and lead against a named window | PASS |  |
| restart-during-resync | query:bi superset: quartile counts from ntile | PASS |  |
| restart-during-resync | query:bi superset: first and last value over an unbounded frame | PASS |  |
| restart-during-resync | query:bi superset: compound interval grains | PASS |  |
| restart-during-resync | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| restart-during-resync | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| restart-during-resync | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| restart-during-resync | query:bi looker: the grouped primary key determines the row | PASS |  |
| restart-during-resync | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| restart-during-resync | query:bi tableau: explicit cast ladder | PASS |  |
| restart-during-resync | query:bi tableau: the stddev and variance family | PASS |  |
| restart-during-resync | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| restart-during-resync | query:bi shared: substring_index dimension cleanup | PASS |  |
| restart-during-resync | query:bi shared: json validity and typed path filter | PASS |  |
| restart-during-resync | query:bi shared: contains_path over several paths at once | PASS |  |
| restart-during-resync | query:bi shared: maketime from extracted parts | PASS |  |
| restart-during-resync | query:bi shared: extract year_month grouping | PASS |  |
| restart-during-resync | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| restart-during-resync | query:staff: three-level management chain with an inactive tail | PASS |  |
| restart-during-resync | query:staff: active split with id extremes | PASS |  |
| restart-during-resync | query:counters: full unsigned ladder readback | PASS |  |
| restart-during-resync | query:counters: greatest and least across widths | PASS |  |
| restart-during-resync | query:dim: enum status split | PASS |  |
| restart-during-resync | query:dim: pattern filter across collated columns | PASS |  |
| restart-during-resync | query:person: anti-join finds owners without facts | PASS |  |
| restart-during-resync | query:person: created-fact counts through a scalar subquery | PASS |  |
| restart-during-resync | query:event: lag over per-dimension timelines | PASS |  |
| restart-during-resync | query:event: daily grain per dimension code | PASS |  |
| restart-during-resync | query:order_items: product rollup without the orders table | PASS |  |
| restart-during-resync | query:shipments: carrier value through the items bridge | PASS |  |
| restart-during-resync | query:json: distinct case variants survive a derived table | PASS |  |
| restart-during-resync | query:storefront: monthly reviewed and expected per seller | PASS |  |
| restart-during-resync | query:storefront: the per-sale rows under the report | PASS |  |
| restart-during-resync | query:storefront: rows, matches and rating sum per sale | PASS |  |
| restart-during-resync | query:storefront: the same membership written as EXISTS | PASS |  |
| restart-during-resync | query:storefront: membership under a RIGHT JOIN | PASS |  |
| restart-during-resync | query:storefront: membership keyed on shopper and locale | PASS |  |
| restart-during-resync | query:storefront: locale membership across case variants | PASS |  |
| restart-during-resync | query:storefront: shopper and staff reviews side by side | PASS |  |
| restart-during-resync | query:storefront: membership correlated through the storefront alias | PASS |  |
| restart-during-resync | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| restart-during-resync | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| restart-during-resync | query:storefront: membership across a storefront range | PASS |  |
| restart-during-resync | query:storefront: membership from a grouped, joined list | PASS |  |
| restart-during-resync | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| restart-during-resync | query:where: a DATE column against a datetime literal with a time | PASS |  |
| restart-during-resync | query:where: a DATE range ending on a leap day | PASS |  |
| restart-during-resync | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| restart-during-resync | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| restart-during-resync | query:where: DATE() of a TIMESTAMP | PASS |  |
| restart-during-resync | query:where: a DATE column against computed text at midnight | PASS |  |
| restart-during-resync | query:where: a DATE column against computed text with a time | PASS |  |
| restart-during-resync | query:where: a DATE column equal to computed text with a time | PASS |  |
| restart-during-resync | query:where: a DATE column in a computed list | PASS |  |
| restart-during-resync | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| restart-during-resync | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| restart-during-resync | query:where: a TIMESTAMP within a computed month | PASS |  |
| restart-during-resync | query:where: DATETIME(6) between computed bounds | PASS |  |
| restart-during-resync | query:where: DATETIME(6) against a fractional literal | PASS |  |
| restart-during-resync | query:where: DECIMAL against a string literal | PASS |  |
| restart-during-resync | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| restart-during-resync | query:where: NOT IN with a NULL in the list | PASS |  |
| restart-during-resync | query:where: null-safe equality on a nullable column | PASS |  |
| restart-during-resync | query:where: a filter on a virtual generated column | PASS |  |
| restart-during-resync | query:where: SET membership by FIND_IN_SET | PASS |  |
| restart-during-resync | query:where: SET equality to a member list | PASS |  |
| restart-during-resync | query:where: VARBINARY equality to a hex literal | PASS |  |
| restart-during-resync | query:where: JSON path comparisons | PASS |  |
| restart-during-resync | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| restart-during-resync | query:where: OR with a NULL-testing branch | PASS |  |
| restart-during-resync | query:where: row constructor IN | PASS |  |
| restart-during-resync | query:where: ALL over a subquery | PASS |  |
| restart-during-resync | query:where: an unsigned column against a negative literal | PASS |  |
| restart-during-resync | query:where: a string number against an integer column | PASS |  |
| restart-during-resync | query:where: a general_ci column under PAD SPACE | PASS |  |
| restart-during-resync | query:left join counts over the unpaired row | PASS |  |
| restart-during-resync | query:grouped left join counts over the unpaired row | PASS |  |
| restart-during-resync | query:row compared with an aggregating subquery | PASS |  |
| restart-during-resync | query:row compared with an aggregating subquery over no rows | PASS |  |
| restart-during-resync | query:row compared with a correlated aggregating subquery | PASS |  |
| restart-during-resync | query:the session database beside a table | PASS |  |
| restart-during-resync | query:calls by either side: one contact | PASS |  |
| restart-during-resync | query:calls by either side: two contacts | PASS |  |
| restart-during-resync | query:calls by either side: a name in every spelling | PASS |  |
| restart-during-resync | query:calls by either side: a name with trailing spaces | PASS |  |
| restart-during-resync | query:calls by either side: a contact without a number | PASS |  |
| restart-during-resync | query:calls by either side: no such contact | PASS |  |
| restart-during-resync | query:calls by either side: neither contact | PASS |  |
| restart-during-resync | query:calls by either side: a number nobody called | PASS |  |
| restart-during-resync | query:calls by either side: text parameters | PASS |  |
| restart-during-resync | query:calls by either side: a NULL parameter | PASS |  |
| restart-during-resync | query:calls by either side: a number against text | PASS |  |
| restart-during-resync | query:calls by either side: lists on both sides | PASS |  |
| restart-during-resync | query:calls by either side: a third column of another collation | PASS |  |
| restart-during-resync | query:calls by either side: a third column of integers | PASS |  |
| restart-during-resync | query:calls by either side: or neither side known | PASS |  |
| restart-during-resync | query:calls by either side: a filter beside | PASS |  |
| restart-during-resync | query:calls by either side: the last few | PASS |  |
| restart-during-resync | query:calls by either side: the last by key | PASS |  |
| restart-during-resync | query:calls by either side: everyone else | PASS |  |
| restart-during-resync | query:calls by either side: as plain text | PASS |  |
| restart-during-resync | service:restart-during-resync:no table left service unexpectedly | PASS |  |
| memory-pressure | memory-pressure:a CDC table with a secondary UNIQUE key streams under the ceiling | PASS | pintail 40, source 40 |
| memory-pressure | memory-pressure:the process survives the storm | PASS | wire 238 ok, http 85 ok, dashboards 196 ok; admission-refused×2 |
| memory-pressure | memory-pressure:every failure is a designed refusal | PASS | only refusals; 0 dashboard requests failed |
| memory-pressure | memory-pressure:work still gets done | PASS | wire 238 of 240, http 85 |
| memory-pressure | memory-pressure:wire queries are not starved by the HTTP surface | PASS | wire p50 447ms p99 1863ms over 238 queries |
| memory-pressure | memory-pressure:health never stalls | PASS | health p99 63ms over 16 samples |
| memory-pressure | memory-pressure:the process stays inside its ceiling | PASS | peak RSS 173MB with a 256MB budget |
| memory-pressure | memory-pressure:the replica catches up after the storm | PASS | big 201600 vs source 201600 |
| memory-pressure | memory-pressure:queries recover once the storm passes | PASS | 3 of 3 sequential queries succeeded |
| memory-pressure | converge:Dim | PASS |  |
| memory-pressure | converge:Event | PASS |  |
| memory-pressure | converge:Fact | PASS |  |
| memory-pressure | converge:Person | PASS |  |
| memory-pressure | converge:audit_log | PASS |  |
| memory-pressure | converge:badges | PASS |  |
| memory-pressure | converge:bookings | PASS |  |
| memory-pressure | converge:bundle_products | PASS |  |
| memory-pressure | converge:checkins | PASS |  |
| memory-pressure | converge:counters | PASS |  |
| memory-pressure | converge:customers | PASS |  |
| memory-pressure | converge:documents | PASS |  |
| memory-pressure | converge:flash_sales | PASS |  |
| memory-pressure | converge:keyless_log | PASS |  |
| memory-pressure | converge:listing_entries | PASS |  |
| memory-pressure | converge:listing_groups | PASS |  |
| memory-pressure | converge:marketplaces | PASS |  |
| memory-pressure | converge:order_items | PASS |  |
| memory-pressure | converge:orders | PASS |  |
| memory-pressure | converge:phone_calls | PASS |  |
| memory-pressure | converge:phone_contacts | PASS |  |
| memory-pressure | converge:product_reviews | PASS |  |
| memory-pressure | converge:renamed_target | PASS |  |
| memory-pressure | converge:sellers | PASS |  |
| memory-pressure | converge:shipments | PASS |  |
| memory-pressure | converge:staff | PASS |  |
| memory-pressure | converge:storefront_followers | PASS |  |
| memory-pressure | converge:storefronts | PASS |  |
| memory-pressure | converge:information_schema.columns | PASS |  |
| memory-pressure | query:composite: one first part, ordered by the second | PASS |  |
| memory-pressure | query:composite: grouped by the first part | PASS |  |
| memory-pressure | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| memory-pressure | query:composite: a range on the first part with a filter on the second | PASS |  |
| memory-pressure | query:composite: descending key order with a limit | PASS |  |
| memory-pressure | query:composite: nulls in a non-key column under the key order | PASS |  |
| memory-pressure | query:composite: text-led key, one tenant and a user range | PASS |  |
| memory-pressure | query:composite: text-led key grouped by its first part | PASS |  |
| memory-pressure | query:composite: join on two columns across both composite tables | PASS |  |
| memory-pressure | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| memory-pressure | query:conformance: mixed-collation double grouping | PASS |  |
| memory-pressure | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| memory-pressure | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| memory-pressure | query:conformance: case-variant code grouping | PASS |  |
| memory-pressure | query:conformance: anti-join finds the event-less dimension | PASS |  |
| memory-pressure | query:conformance: nullable join key NULL-extends | PASS |  |
| memory-pressure | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| memory-pressure | query:conformance: date bucketing over the fact table | PASS |  |
| memory-pressure | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| memory-pressure | query:point lookup by key | PASS |  |
| memory-pressure | query:range scan with compound predicate | PASS |  |
| memory-pressure | query:inner join with aggregation | PASS |  |
| memory-pressure | query:join with a residual comparison between both inputs | PASS |  |
| memory-pressure | query:left join keeps rows whose only matches fail the residual | PASS |  |
| memory-pressure | query:residual comparison through coalesce on a nullable column | PASS |  |
| memory-pressure | query:created-by and updated-by resolve through separate aliases | PASS |  |
| memory-pressure | query:alias pair with the join order reversed | PASS |  |
| memory-pressure | query:four aliases of one table joined in a chain | PASS |  |
| memory-pressure | query:self-join with a single-side predicate in the ON clause | PASS |  |
| memory-pressure | query:self-join manager chain preserves the roots | PASS |  |
| memory-pressure | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| memory-pressure | query:aliases stay distinct when the empty side joins first | PASS |  |
| memory-pressure | query:left join preserves unmatched rows | PASS |  |
| memory-pressure | query:right join preserves unmatched rows | PASS |  |
| memory-pressure | query:three-way join through items | PASS |  |
| memory-pressure | query:union all across sources | PASS |  |
| memory-pressure | query:intersect customer identifiers | PASS |  |
| memory-pressure | query:except customer identifiers | PASS |  |
| memory-pressure | query:order by an expression over an aggregate | PASS |  |
| memory-pressure | query:order by a tree over several aggregates | PASS |  |
| memory-pressure | query:order by an aggregate absent from the select list | PASS |  |
| memory-pressure | query:group by with having | PASS |  |
| memory-pressure | query:conditional decimal sum keeps the fraction | PASS |  |
| memory-pressure | query:distinct count and min max | PASS |  |
| memory-pressure | query:uncorrelated in-subquery | PASS |  |
| memory-pressure | query:correlated exists with inner predicate | PASS |  |
| memory-pressure | query:correlated scalar aggregate | PASS |  |
| memory-pressure | query:correlated scalar unique lookup | PASS |  |
| memory-pressure | query:scalar subquery threshold | PASS |  |
| memory-pressure | query:non-recursive cte | PASS |  |
| memory-pressure | query:bounded recursive cte | PASS |  |
| memory-pressure | query:date bucketing | PASS |  |
| memory-pressure | query:string functions and like | PASS |  |
| memory-pressure | query:looker symmetric key helpers | PASS |  |
| memory-pressure | query:json constructor preserves json versus text | PASS |  |
| memory-pressure | query:json aggregate embeds documents | PASS |  |
| memory-pressure | query:regular expression read transforms | PASS |  |
| memory-pressure | query:case expression buckets | PASS |  |
| memory-pressure | query:null handling | PASS |  |
| memory-pressure | query:coalesce and ifnull | PASS |  |
| memory-pressure | query:enum and set filters | PASS |  |
| memory-pressure | query:unsigned boundary readback | PASS |  |
| memory-pressure | query:json: a stored document reads back as the text the source stores | PASS |  |
| memory-pressure | query:derived table | PASS |  |
| memory-pressure | query:group_concat single expression | PASS |  |
| memory-pressure | query:window ranking per group | PASS |  |
| memory-pressure | query:window share of total over grouped output | PASS |  |
| memory-pressure | query:window running total | PASS |  |
| memory-pressure | query:decimal column average beyond simple sum | PASS |  |
| memory-pressure | query:computed decimal rounds negative digits half away from zero | PASS |  |
| memory-pressure | query:json extract filter on customer meta | PASS |  |
| memory-pressure | query:fan-out join group concat line products | PASS |  |
| memory-pressure | query:outer join customers without recent orders | PASS |  |
| memory-pressure | query:set op union distinct tiers and statuses | PASS |  |
| memory-pressure | query:temporal convert and date_format grain | PASS |  |
| memory-pressure | query:correlated not exists open orders | PASS |  |
| memory-pressure | query:window lag payment-shaped totals | PASS |  |
| memory-pressure | query:multi-key join items to orders | PASS |  |
| memory-pressure | query:between and null-safe coalesce on balance | PASS |  |
| memory-pressure | query:intersect all-style customer buyers | PASS |  |
| memory-pressure | query:derived table status revenue share | PASS |  |
| memory-pressure | query:general_ci: equality folds ASCII case | PASS |  |
| memory-pressure | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| memory-pressure | query:unicode_ci: equality folds case and accents | PASS |  |
| memory-pressure | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| memory-pressure | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| memory-pressure | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| memory-pressure | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| memory-pressure | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| memory-pressure | query:unicode_ci: joining on a collated column | PASS |  |
| memory-pressure | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| memory-pressure | query:unicode_ci: extremes follow the collation | PASS |  |
| memory-pressure | query:unicode_ci: IN membership uses the collation | PASS |  |
| memory-pressure | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| memory-pressure | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| memory-pressure | query:general_ci: every supplementary character compares equal | PASS |  |
| memory-pressure | query:general_ci: grouping partitions by collated equality | PASS |  |
| memory-pressure | query:general_ci: ordering follows the collation, not code points | PASS |  |
| memory-pressure | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| memory-pressure | query:general_ci: joining on a collated column | PASS |  |
| memory-pressure | query:general_ci: representative spelling of a collated group | PASS |  |
| memory-pressure | query:general_ci: mixing collations across separate comparisons | PASS |  |
| memory-pressure | query:enum: order by ascends by declared ordinal | PASS |  |
| memory-pressure | query:enum: order by descends by declared ordinal | PASS |  |
| memory-pressure | query:enum: min and max compare as strings | PASS |  |
| memory-pressure | query:enum: a greater-than range compares as strings | PASS |  |
| memory-pressure | query:enum: a less-than range compares as strings | PASS |  |
| memory-pressure | query:enum: between compares as strings | PASS |  |
| memory-pressure | query:enum: distinct orders by ordinal | PASS |  |
| memory-pressure | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| memory-pressure | query:enum: a window order walks the ordinal | PASS |  |
| memory-pressure | query:collation: mixed grouping answers with per-key folds | PASS |  |
| memory-pressure | query:collation: distinct counts fold per column collation | PASS |  |
| memory-pressure | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| memory-pressure | query:set: order by walks the member bitmask | PASS |  |
| memory-pressure | query:set: grouping orders groups by bitmask | PASS |  |
| memory-pressure | query:enum: the empty member groups by its ordinal | PASS |  |
| memory-pressure | query:enum: the empty member sorts by its ordinal | PASS |  |
| memory-pressure | query:enum: the empty member is selectable by text | PASS |  |
| memory-pressure | query:geometry: hex round-trips the internal format | PASS |  |
| memory-pressure | query:geometry: byte length includes the srid prefix | PASS |  |
| memory-pressure | query:geometry: null routes filter and count | PASS |  |
| memory-pressure | query:geometry: spatial functions read replicated geometry | PASS |  |
| memory-pressure | query:geometry: spatial predicates filter replicated rows | PASS |  |
| memory-pressure | query:set: find_in_set filters by membership | PASS |  |
| memory-pressure | query:set: equality is literal, not member-normalized | PASS |  |
| memory-pressure | query:set: distinct values walk the bitmask including empty | PASS |  |
| memory-pressure | query:set: grouped counts order by bitmask not text | PASS |  |
| memory-pressure | query:set: a range predicate compares the bitmask | PASS |  |
| memory-pressure | query:star: fact with dimension and two audit persons | PASS |  |
| memory-pressure | query:star: five-alias chain fans out through events | PASS |  |
| memory-pressure | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| memory-pressure | query:star: five tables bridge the shop and the star | PASS |  |
| memory-pressure | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| memory-pressure | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| memory-pressure | query:json: length and keys survive null documents | PASS |  |
| memory-pressure | query:json: contains_path filters the documented rows | PASS |  |
| memory-pressure | query:json: json_value reads a scalar with sql semantics | PASS |  |
| memory-pressure | query:json: object construction embeds an extracted scalar | PASS |  |
| memory-pressure | query:json: search locates a literal value | PASS |  |
| memory-pressure | query:json: grouping by an extracted scalar | PASS |  |
| memory-pressure | query:json: merge_patch overlays and reads back | PASS |  |
| memory-pressure | query:temporal: quarter, weekday and name grains agree | PASS |  |
| memory-pressure | query:temporal: month-end bucketing via last_day | PASS |  |
| memory-pressure | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| memory-pressure | query:temporal: datetime range keeps the year window | PASS |  |
| memory-pressure | query:temporal: date_sub bound in the predicate | PASS |  |
| memory-pressure | query:temporal: year-month split grouping | PASS |  |
| memory-pressure | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| memory-pressure | query:regex: substr extracts the mail domain | PASS |  |
| memory-pressure | query:regex: the REGEXP operator anchors a class | PASS |  |
| memory-pressure | query:regex: replace folds suffix classes before grouping | PASS |  |
| memory-pressure | query:bi metabase: month grain through convert_tz | PASS |  |
| memory-pressure | query:bi metabase: iso week bucketing | PASS |  |
| memory-pressure | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| memory-pressure | query:bi metabase: previous-period revenue window | PASS |  |
| memory-pressure | query:bi superset: week-start grain with a rolling average | PASS |  |
| memory-pressure | query:bi superset: running total over grouped revenue | PASS |  |
| memory-pressure | query:bi superset: lag and lead against a named window | PASS |  |
| memory-pressure | query:bi superset: quartile counts from ntile | PASS |  |
| memory-pressure | query:bi superset: first and last value over an unbounded frame | PASS |  |
| memory-pressure | query:bi superset: compound interval grains | PASS |  |
| memory-pressure | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| memory-pressure | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| memory-pressure | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| memory-pressure | query:bi looker: the grouped primary key determines the row | PASS |  |
| memory-pressure | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| memory-pressure | query:bi tableau: explicit cast ladder | PASS |  |
| memory-pressure | query:bi tableau: the stddev and variance family | PASS |  |
| memory-pressure | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| memory-pressure | query:bi shared: substring_index dimension cleanup | PASS |  |
| memory-pressure | query:bi shared: json validity and typed path filter | PASS |  |
| memory-pressure | query:bi shared: contains_path over several paths at once | PASS |  |
| memory-pressure | query:bi shared: maketime from extracted parts | PASS |  |
| memory-pressure | query:bi shared: extract year_month grouping | PASS |  |
| memory-pressure | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| memory-pressure | query:staff: three-level management chain with an inactive tail | PASS |  |
| memory-pressure | query:staff: active split with id extremes | PASS |  |
| memory-pressure | query:counters: full unsigned ladder readback | PASS |  |
| memory-pressure | query:counters: greatest and least across widths | PASS |  |
| memory-pressure | query:dim: enum status split | PASS |  |
| memory-pressure | query:dim: pattern filter across collated columns | PASS |  |
| memory-pressure | query:person: anti-join finds owners without facts | PASS |  |
| memory-pressure | query:person: created-fact counts through a scalar subquery | PASS |  |
| memory-pressure | query:event: lag over per-dimension timelines | PASS |  |
| memory-pressure | query:event: daily grain per dimension code | PASS |  |
| memory-pressure | query:order_items: product rollup without the orders table | PASS |  |
| memory-pressure | query:shipments: carrier value through the items bridge | PASS |  |
| memory-pressure | query:json: distinct case variants survive a derived table | PASS |  |
| memory-pressure | query:storefront: monthly reviewed and expected per seller | PASS |  |
| memory-pressure | query:storefront: the per-sale rows under the report | PASS |  |
| memory-pressure | query:storefront: rows, matches and rating sum per sale | PASS |  |
| memory-pressure | query:storefront: the same membership written as EXISTS | PASS |  |
| memory-pressure | query:storefront: membership under a RIGHT JOIN | PASS |  |
| memory-pressure | query:storefront: membership keyed on shopper and locale | PASS |  |
| memory-pressure | query:storefront: locale membership across case variants | PASS |  |
| memory-pressure | query:storefront: shopper and staff reviews side by side | PASS |  |
| memory-pressure | query:storefront: membership correlated through the storefront alias | PASS |  |
| memory-pressure | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| memory-pressure | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| memory-pressure | query:storefront: membership across a storefront range | PASS |  |
| memory-pressure | query:storefront: membership from a grouped, joined list | PASS |  |
| memory-pressure | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| memory-pressure | query:where: a DATE column against a datetime literal with a time | PASS |  |
| memory-pressure | query:where: a DATE range ending on a leap day | PASS |  |
| memory-pressure | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| memory-pressure | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| memory-pressure | query:where: DATE() of a TIMESTAMP | PASS |  |
| memory-pressure | query:where: a DATE column against computed text at midnight | PASS |  |
| memory-pressure | query:where: a DATE column against computed text with a time | PASS |  |
| memory-pressure | query:where: a DATE column equal to computed text with a time | PASS |  |
| memory-pressure | query:where: a DATE column in a computed list | PASS |  |
| memory-pressure | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| memory-pressure | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| memory-pressure | query:where: a TIMESTAMP within a computed month | PASS |  |
| memory-pressure | query:where: DATETIME(6) between computed bounds | PASS |  |
| memory-pressure | query:where: DATETIME(6) against a fractional literal | PASS |  |
| memory-pressure | query:where: DECIMAL against a string literal | PASS |  |
| memory-pressure | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| memory-pressure | query:where: NOT IN with a NULL in the list | PASS |  |
| memory-pressure | query:where: null-safe equality on a nullable column | PASS |  |
| memory-pressure | query:where: a filter on a virtual generated column | PASS |  |
| memory-pressure | query:where: SET membership by FIND_IN_SET | PASS |  |
| memory-pressure | query:where: SET equality to a member list | PASS |  |
| memory-pressure | query:where: VARBINARY equality to a hex literal | PASS |  |
| memory-pressure | query:where: JSON path comparisons | PASS |  |
| memory-pressure | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| memory-pressure | query:where: OR with a NULL-testing branch | PASS |  |
| memory-pressure | query:where: row constructor IN | PASS |  |
| memory-pressure | query:where: ALL over a subquery | PASS |  |
| memory-pressure | query:where: an unsigned column against a negative literal | PASS |  |
| memory-pressure | query:where: a string number against an integer column | PASS |  |
| memory-pressure | query:where: a general_ci column under PAD SPACE | PASS |  |
| memory-pressure | query:left join counts over the unpaired row | PASS |  |
| memory-pressure | query:grouped left join counts over the unpaired row | PASS |  |
| memory-pressure | query:row compared with an aggregating subquery | PASS |  |
| memory-pressure | query:row compared with an aggregating subquery over no rows | PASS |  |
| memory-pressure | query:row compared with a correlated aggregating subquery | PASS |  |
| memory-pressure | query:the session database beside a table | PASS |  |
| memory-pressure | query:calls by either side: one contact | PASS |  |
| memory-pressure | query:calls by either side: two contacts | PASS |  |
| memory-pressure | query:calls by either side: a name in every spelling | PASS |  |
| memory-pressure | query:calls by either side: a name with trailing spaces | PASS |  |
| memory-pressure | query:calls by either side: a contact without a number | PASS |  |
| memory-pressure | query:calls by either side: no such contact | PASS |  |
| memory-pressure | query:calls by either side: neither contact | PASS |  |
| memory-pressure | query:calls by either side: a number nobody called | PASS |  |
| memory-pressure | query:calls by either side: text parameters | PASS |  |
| memory-pressure | query:calls by either side: a NULL parameter | PASS |  |
| memory-pressure | query:calls by either side: a number against text | PASS |  |
| memory-pressure | query:calls by either side: lists on both sides | PASS |  |
| memory-pressure | query:calls by either side: a third column of another collation | PASS |  |
| memory-pressure | query:calls by either side: a third column of integers | PASS |  |
| memory-pressure | query:calls by either side: or neither side known | PASS |  |
| memory-pressure | query:calls by either side: a filter beside | PASS |  |
| memory-pressure | query:calls by either side: the last few | PASS |  |
| memory-pressure | query:calls by either side: the last by key | PASS |  |
| memory-pressure | query:calls by either side: everyone else | PASS |  |
| memory-pressure | query:calls by either side: as plain text | PASS |  |
| memory-pressure | service:memory-pressure:no table left service unexpectedly | PASS |  |
| reconcile-memory | reconcile-memory:the source holds the large child table | PASS | 2000000 rows |
| reconcile-memory | reconcile-memory:every child row arrives | PASS | 2000000 of 2000000 |
| reconcile-memory | reconcile-memory:the cascade removed the deleted parents' children | PASS | 1800000 remain |
| reconcile-memory | reconcile-memory:reconciliation converges the replica on the source | PASS | child 1800000 vs source 1800000 after 18.0s |
| reconcile-memory | reconcile-memory:reconciliation is bounded in memory | PASS | RSS 77MB before, peak 449MB during (margin 768MB) |
| reconcile-memory | converge:Dim | PASS |  |
| reconcile-memory | converge:Event | PASS |  |
| reconcile-memory | converge:Fact | PASS |  |
| reconcile-memory | converge:Person | PASS |  |
| reconcile-memory | converge:audit_log | PASS |  |
| reconcile-memory | converge:badges | PASS |  |
| reconcile-memory | converge:bookings | PASS |  |
| reconcile-memory | converge:bundle_products | PASS |  |
| reconcile-memory | converge:checkins | PASS |  |
| reconcile-memory | converge:counters | PASS |  |
| reconcile-memory | converge:customers | PASS |  |
| reconcile-memory | converge:documents | PASS |  |
| reconcile-memory | converge:flash_sales | PASS |  |
| reconcile-memory | converge:keyless_log | PASS |  |
| reconcile-memory | converge:listing_entries | PASS |  |
| reconcile-memory | converge:listing_groups | PASS |  |
| reconcile-memory | converge:marketplaces | PASS |  |
| reconcile-memory | converge:order_items | PASS |  |
| reconcile-memory | converge:orders | PASS |  |
| reconcile-memory | converge:phone_calls | PASS |  |
| reconcile-memory | converge:phone_contacts | PASS |  |
| reconcile-memory | converge:product_reviews | PASS |  |
| reconcile-memory | converge:renamed_target | PASS |  |
| reconcile-memory | converge:sellers | PASS |  |
| reconcile-memory | converge:shipments | PASS |  |
| reconcile-memory | converge:staff | PASS |  |
| reconcile-memory | converge:storefront_followers | PASS |  |
| reconcile-memory | converge:storefronts | PASS |  |
| reconcile-memory | converge:information_schema.columns | PASS |  |
| reconcile-memory | query:composite: one first part, ordered by the second | PASS |  |
| reconcile-memory | query:composite: grouped by the first part | PASS |  |
| reconcile-memory | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| reconcile-memory | query:composite: a range on the first part with a filter on the second | PASS |  |
| reconcile-memory | query:composite: descending key order with a limit | PASS |  |
| reconcile-memory | query:composite: nulls in a non-key column under the key order | PASS |  |
| reconcile-memory | query:composite: text-led key, one tenant and a user range | PASS |  |
| reconcile-memory | query:composite: text-led key grouped by its first part | PASS |  |
| reconcile-memory | query:composite: join on two columns across both composite tables | PASS |  |
| reconcile-memory | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| reconcile-memory | query:conformance: mixed-collation double grouping | PASS |  |
| reconcile-memory | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| reconcile-memory | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| reconcile-memory | query:conformance: case-variant code grouping | PASS |  |
| reconcile-memory | query:conformance: anti-join finds the event-less dimension | PASS |  |
| reconcile-memory | query:conformance: nullable join key NULL-extends | PASS |  |
| reconcile-memory | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| reconcile-memory | query:conformance: date bucketing over the fact table | PASS |  |
| reconcile-memory | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| reconcile-memory | query:point lookup by key | PASS |  |
| reconcile-memory | query:range scan with compound predicate | PASS |  |
| reconcile-memory | query:inner join with aggregation | PASS |  |
| reconcile-memory | query:join with a residual comparison between both inputs | PASS |  |
| reconcile-memory | query:left join keeps rows whose only matches fail the residual | PASS |  |
| reconcile-memory | query:residual comparison through coalesce on a nullable column | PASS |  |
| reconcile-memory | query:created-by and updated-by resolve through separate aliases | PASS |  |
| reconcile-memory | query:alias pair with the join order reversed | PASS |  |
| reconcile-memory | query:four aliases of one table joined in a chain | PASS |  |
| reconcile-memory | query:self-join with a single-side predicate in the ON clause | PASS |  |
| reconcile-memory | query:self-join manager chain preserves the roots | PASS |  |
| reconcile-memory | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| reconcile-memory | query:aliases stay distinct when the empty side joins first | PASS |  |
| reconcile-memory | query:left join preserves unmatched rows | PASS |  |
| reconcile-memory | query:right join preserves unmatched rows | PASS |  |
| reconcile-memory | query:three-way join through items | PASS |  |
| reconcile-memory | query:union all across sources | PASS |  |
| reconcile-memory | query:intersect customer identifiers | PASS |  |
| reconcile-memory | query:except customer identifiers | PASS |  |
| reconcile-memory | query:order by an expression over an aggregate | PASS |  |
| reconcile-memory | query:order by a tree over several aggregates | PASS |  |
| reconcile-memory | query:order by an aggregate absent from the select list | PASS |  |
| reconcile-memory | query:group by with having | PASS |  |
| reconcile-memory | query:conditional decimal sum keeps the fraction | PASS |  |
| reconcile-memory | query:distinct count and min max | PASS |  |
| reconcile-memory | query:uncorrelated in-subquery | PASS |  |
| reconcile-memory | query:correlated exists with inner predicate | PASS |  |
| reconcile-memory | query:correlated scalar aggregate | PASS |  |
| reconcile-memory | query:correlated scalar unique lookup | PASS |  |
| reconcile-memory | query:scalar subquery threshold | PASS |  |
| reconcile-memory | query:non-recursive cte | PASS |  |
| reconcile-memory | query:bounded recursive cte | PASS |  |
| reconcile-memory | query:date bucketing | PASS |  |
| reconcile-memory | query:string functions and like | PASS |  |
| reconcile-memory | query:looker symmetric key helpers | PASS |  |
| reconcile-memory | query:json constructor preserves json versus text | PASS |  |
| reconcile-memory | query:json aggregate embeds documents | PASS |  |
| reconcile-memory | query:regular expression read transforms | PASS |  |
| reconcile-memory | query:case expression buckets | PASS |  |
| reconcile-memory | query:null handling | PASS |  |
| reconcile-memory | query:coalesce and ifnull | PASS |  |
| reconcile-memory | query:enum and set filters | PASS |  |
| reconcile-memory | query:unsigned boundary readback | PASS |  |
| reconcile-memory | query:json: a stored document reads back as the text the source stores | PASS |  |
| reconcile-memory | query:derived table | PASS |  |
| reconcile-memory | query:group_concat single expression | PASS |  |
| reconcile-memory | query:window ranking per group | PASS |  |
| reconcile-memory | query:window share of total over grouped output | PASS |  |
| reconcile-memory | query:window running total | PASS |  |
| reconcile-memory | query:decimal column average beyond simple sum | PASS |  |
| reconcile-memory | query:computed decimal rounds negative digits half away from zero | PASS |  |
| reconcile-memory | query:json extract filter on customer meta | PASS |  |
| reconcile-memory | query:fan-out join group concat line products | PASS |  |
| reconcile-memory | query:outer join customers without recent orders | PASS |  |
| reconcile-memory | query:set op union distinct tiers and statuses | PASS |  |
| reconcile-memory | query:temporal convert and date_format grain | PASS |  |
| reconcile-memory | query:correlated not exists open orders | PASS |  |
| reconcile-memory | query:window lag payment-shaped totals | PASS |  |
| reconcile-memory | query:multi-key join items to orders | PASS |  |
| reconcile-memory | query:between and null-safe coalesce on balance | PASS |  |
| reconcile-memory | query:intersect all-style customer buyers | PASS |  |
| reconcile-memory | query:derived table status revenue share | PASS |  |
| reconcile-memory | query:general_ci: equality folds ASCII case | PASS |  |
| reconcile-memory | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| reconcile-memory | query:unicode_ci: equality folds case and accents | PASS |  |
| reconcile-memory | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| reconcile-memory | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| reconcile-memory | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| reconcile-memory | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| reconcile-memory | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| reconcile-memory | query:unicode_ci: joining on a collated column | PASS |  |
| reconcile-memory | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| reconcile-memory | query:unicode_ci: extremes follow the collation | PASS |  |
| reconcile-memory | query:unicode_ci: IN membership uses the collation | PASS |  |
| reconcile-memory | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| reconcile-memory | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| reconcile-memory | query:general_ci: every supplementary character compares equal | PASS |  |
| reconcile-memory | query:general_ci: grouping partitions by collated equality | PASS |  |
| reconcile-memory | query:general_ci: ordering follows the collation, not code points | PASS |  |
| reconcile-memory | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| reconcile-memory | query:general_ci: joining on a collated column | PASS |  |
| reconcile-memory | query:general_ci: representative spelling of a collated group | PASS |  |
| reconcile-memory | query:general_ci: mixing collations across separate comparisons | PASS |  |
| reconcile-memory | query:enum: order by ascends by declared ordinal | PASS |  |
| reconcile-memory | query:enum: order by descends by declared ordinal | PASS |  |
| reconcile-memory | query:enum: min and max compare as strings | PASS |  |
| reconcile-memory | query:enum: a greater-than range compares as strings | PASS |  |
| reconcile-memory | query:enum: a less-than range compares as strings | PASS |  |
| reconcile-memory | query:enum: between compares as strings | PASS |  |
| reconcile-memory | query:enum: distinct orders by ordinal | PASS |  |
| reconcile-memory | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| reconcile-memory | query:enum: a window order walks the ordinal | PASS |  |
| reconcile-memory | query:collation: mixed grouping answers with per-key folds | PASS |  |
| reconcile-memory | query:collation: distinct counts fold per column collation | PASS |  |
| reconcile-memory | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| reconcile-memory | query:set: order by walks the member bitmask | PASS |  |
| reconcile-memory | query:set: grouping orders groups by bitmask | PASS |  |
| reconcile-memory | query:enum: the empty member groups by its ordinal | PASS |  |
| reconcile-memory | query:enum: the empty member sorts by its ordinal | PASS |  |
| reconcile-memory | query:enum: the empty member is selectable by text | PASS |  |
| reconcile-memory | query:geometry: hex round-trips the internal format | PASS |  |
| reconcile-memory | query:geometry: byte length includes the srid prefix | PASS |  |
| reconcile-memory | query:geometry: null routes filter and count | PASS |  |
| reconcile-memory | query:geometry: spatial functions read replicated geometry | PASS |  |
| reconcile-memory | query:geometry: spatial predicates filter replicated rows | PASS |  |
| reconcile-memory | query:set: find_in_set filters by membership | PASS |  |
| reconcile-memory | query:set: equality is literal, not member-normalized | PASS |  |
| reconcile-memory | query:set: distinct values walk the bitmask including empty | PASS |  |
| reconcile-memory | query:set: grouped counts order by bitmask not text | PASS |  |
| reconcile-memory | query:set: a range predicate compares the bitmask | PASS |  |
| reconcile-memory | query:star: fact with dimension and two audit persons | PASS |  |
| reconcile-memory | query:star: five-alias chain fans out through events | PASS |  |
| reconcile-memory | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| reconcile-memory | query:star: five tables bridge the shop and the star | PASS |  |
| reconcile-memory | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| reconcile-memory | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| reconcile-memory | query:json: length and keys survive null documents | PASS |  |
| reconcile-memory | query:json: contains_path filters the documented rows | PASS |  |
| reconcile-memory | query:json: json_value reads a scalar with sql semantics | PASS |  |
| reconcile-memory | query:json: object construction embeds an extracted scalar | PASS |  |
| reconcile-memory | query:json: search locates a literal value | PASS |  |
| reconcile-memory | query:json: grouping by an extracted scalar | PASS |  |
| reconcile-memory | query:json: merge_patch overlays and reads back | PASS |  |
| reconcile-memory | query:temporal: quarter, weekday and name grains agree | PASS |  |
| reconcile-memory | query:temporal: month-end bucketing via last_day | PASS |  |
| reconcile-memory | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| reconcile-memory | query:temporal: datetime range keeps the year window | PASS |  |
| reconcile-memory | query:temporal: date_sub bound in the predicate | PASS |  |
| reconcile-memory | query:temporal: year-month split grouping | PASS |  |
| reconcile-memory | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| reconcile-memory | query:regex: substr extracts the mail domain | PASS |  |
| reconcile-memory | query:regex: the REGEXP operator anchors a class | PASS |  |
| reconcile-memory | query:regex: replace folds suffix classes before grouping | PASS |  |
| reconcile-memory | query:bi metabase: month grain through convert_tz | PASS |  |
| reconcile-memory | query:bi metabase: iso week bucketing | PASS |  |
| reconcile-memory | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| reconcile-memory | query:bi metabase: previous-period revenue window | PASS |  |
| reconcile-memory | query:bi superset: week-start grain with a rolling average | PASS |  |
| reconcile-memory | query:bi superset: running total over grouped revenue | PASS |  |
| reconcile-memory | query:bi superset: lag and lead against a named window | PASS |  |
| reconcile-memory | query:bi superset: quartile counts from ntile | PASS |  |
| reconcile-memory | query:bi superset: first and last value over an unbounded frame | PASS |  |
| reconcile-memory | query:bi superset: compound interval grains | PASS |  |
| reconcile-memory | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| reconcile-memory | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| reconcile-memory | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| reconcile-memory | query:bi looker: the grouped primary key determines the row | PASS |  |
| reconcile-memory | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| reconcile-memory | query:bi tableau: explicit cast ladder | PASS |  |
| reconcile-memory | query:bi tableau: the stddev and variance family | PASS |  |
| reconcile-memory | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| reconcile-memory | query:bi shared: substring_index dimension cleanup | PASS |  |
| reconcile-memory | query:bi shared: json validity and typed path filter | PASS |  |
| reconcile-memory | query:bi shared: contains_path over several paths at once | PASS |  |
| reconcile-memory | query:bi shared: maketime from extracted parts | PASS |  |
| reconcile-memory | query:bi shared: extract year_month grouping | PASS |  |
| reconcile-memory | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| reconcile-memory | query:staff: three-level management chain with an inactive tail | PASS |  |
| reconcile-memory | query:staff: active split with id extremes | PASS |  |
| reconcile-memory | query:counters: full unsigned ladder readback | PASS |  |
| reconcile-memory | query:counters: greatest and least across widths | PASS |  |
| reconcile-memory | query:dim: enum status split | PASS |  |
| reconcile-memory | query:dim: pattern filter across collated columns | PASS |  |
| reconcile-memory | query:person: anti-join finds owners without facts | PASS |  |
| reconcile-memory | query:person: created-fact counts through a scalar subquery | PASS |  |
| reconcile-memory | query:event: lag over per-dimension timelines | PASS |  |
| reconcile-memory | query:event: daily grain per dimension code | PASS |  |
| reconcile-memory | query:order_items: product rollup without the orders table | PASS |  |
| reconcile-memory | query:shipments: carrier value through the items bridge | PASS |  |
| reconcile-memory | query:json: distinct case variants survive a derived table | PASS |  |
| reconcile-memory | query:storefront: monthly reviewed and expected per seller | PASS |  |
| reconcile-memory | query:storefront: the per-sale rows under the report | PASS |  |
| reconcile-memory | query:storefront: rows, matches and rating sum per sale | PASS |  |
| reconcile-memory | query:storefront: the same membership written as EXISTS | PASS |  |
| reconcile-memory | query:storefront: membership under a RIGHT JOIN | PASS |  |
| reconcile-memory | query:storefront: membership keyed on shopper and locale | PASS |  |
| reconcile-memory | query:storefront: locale membership across case variants | PASS |  |
| reconcile-memory | query:storefront: shopper and staff reviews side by side | PASS |  |
| reconcile-memory | query:storefront: membership correlated through the storefront alias | PASS |  |
| reconcile-memory | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| reconcile-memory | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| reconcile-memory | query:storefront: membership across a storefront range | PASS |  |
| reconcile-memory | query:storefront: membership from a grouped, joined list | PASS |  |
| reconcile-memory | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| reconcile-memory | query:where: a DATE column against a datetime literal with a time | PASS |  |
| reconcile-memory | query:where: a DATE range ending on a leap day | PASS |  |
| reconcile-memory | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| reconcile-memory | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| reconcile-memory | query:where: DATE() of a TIMESTAMP | PASS |  |
| reconcile-memory | query:where: a DATE column against computed text at midnight | PASS |  |
| reconcile-memory | query:where: a DATE column against computed text with a time | PASS |  |
| reconcile-memory | query:where: a DATE column equal to computed text with a time | PASS |  |
| reconcile-memory | query:where: a DATE column in a computed list | PASS |  |
| reconcile-memory | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| reconcile-memory | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| reconcile-memory | query:where: a TIMESTAMP within a computed month | PASS |  |
| reconcile-memory | query:where: DATETIME(6) between computed bounds | PASS |  |
| reconcile-memory | query:where: DATETIME(6) against a fractional literal | PASS |  |
| reconcile-memory | query:where: DECIMAL against a string literal | PASS |  |
| reconcile-memory | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| reconcile-memory | query:where: NOT IN with a NULL in the list | PASS |  |
| reconcile-memory | query:where: null-safe equality on a nullable column | PASS |  |
| reconcile-memory | query:where: a filter on a virtual generated column | PASS |  |
| reconcile-memory | query:where: SET membership by FIND_IN_SET | PASS |  |
| reconcile-memory | query:where: SET equality to a member list | PASS |  |
| reconcile-memory | query:where: VARBINARY equality to a hex literal | PASS |  |
| reconcile-memory | query:where: JSON path comparisons | PASS |  |
| reconcile-memory | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| reconcile-memory | query:where: OR with a NULL-testing branch | PASS |  |
| reconcile-memory | query:where: row constructor IN | PASS |  |
| reconcile-memory | query:where: ALL over a subquery | PASS |  |
| reconcile-memory | query:where: an unsigned column against a negative literal | PASS |  |
| reconcile-memory | query:where: a string number against an integer column | PASS |  |
| reconcile-memory | query:where: a general_ci column under PAD SPACE | PASS |  |
| reconcile-memory | query:left join counts over the unpaired row | PASS |  |
| reconcile-memory | query:grouped left join counts over the unpaired row | PASS |  |
| reconcile-memory | query:row compared with an aggregating subquery | PASS |  |
| reconcile-memory | query:row compared with an aggregating subquery over no rows | PASS |  |
| reconcile-memory | query:row compared with a correlated aggregating subquery | PASS |  |
| reconcile-memory | query:the session database beside a table | PASS |  |
| reconcile-memory | query:calls by either side: one contact | PASS |  |
| reconcile-memory | query:calls by either side: two contacts | PASS |  |
| reconcile-memory | query:calls by either side: a name in every spelling | PASS |  |
| reconcile-memory | query:calls by either side: a name with trailing spaces | PASS |  |
| reconcile-memory | query:calls by either side: a contact without a number | PASS |  |
| reconcile-memory | query:calls by either side: no such contact | PASS |  |
| reconcile-memory | query:calls by either side: neither contact | PASS |  |
| reconcile-memory | query:calls by either side: a number nobody called | PASS |  |
| reconcile-memory | query:calls by either side: text parameters | PASS |  |
| reconcile-memory | query:calls by either side: a NULL parameter | PASS |  |
| reconcile-memory | query:calls by either side: a number against text | PASS |  |
| reconcile-memory | query:calls by either side: lists on both sides | PASS |  |
| reconcile-memory | query:calls by either side: a third column of another collation | PASS |  |
| reconcile-memory | query:calls by either side: a third column of integers | PASS |  |
| reconcile-memory | query:calls by either side: or neither side known | PASS |  |
| reconcile-memory | query:calls by either side: a filter beside | PASS |  |
| reconcile-memory | query:calls by either side: the last few | PASS |  |
| reconcile-memory | query:calls by either side: the last by key | PASS |  |
| reconcile-memory | query:calls by either side: everyone else | PASS |  |
| reconcile-memory | query:calls by either side: as plain text | PASS |  |
| reconcile-memory | service:reconcile-memory:no table left service unexpectedly | PASS |  |
| drop-database | cross-schema:same-named table replicates first | PASS |  |
| drop-database | cross-schema:dropping another schema's table leaves this one replicating | PASS |  |
| drop-database | drop-database:second database snapshots | PASS |  |
| drop-database | drop-database:second database serves its rows | PASS |  |
| drop-database | drop-database:the deleted source is surfaced, not served silently | PASS |  |
| drop-database | drop-database:re-probing a deleted source fails loudly | PASS |  |
| drop-database | drop-database:polling reports the deleted source as an error | PASS |  |
| drop-database | drop-database:reads against a deleted source do not claim to be current | WARN | 3 rows are still served from the replica of a database MySQL no longer has, with nothing on the read path marking them stale |
| drop-database | converge:Dim | PASS |  |
| drop-database | converge:Event | PASS |  |
| drop-database | converge:Fact | PASS |  |
| drop-database | converge:Person | PASS |  |
| drop-database | converge:audit_log | PASS |  |
| drop-database | converge:badges | PASS |  |
| drop-database | converge:bookings | PASS |  |
| drop-database | converge:bundle_products | PASS |  |
| drop-database | converge:checkins | PASS |  |
| drop-database | converge:counters | PASS |  |
| drop-database | converge:customers | PASS |  |
| drop-database | converge:documents | PASS |  |
| drop-database | converge:flash_sales | PASS |  |
| drop-database | converge:keyless_log | PASS |  |
| drop-database | converge:listing_entries | PASS |  |
| drop-database | converge:listing_groups | PASS |  |
| drop-database | converge:marketplaces | PASS |  |
| drop-database | converge:order_items | PASS |  |
| drop-database | converge:orders | PASS |  |
| drop-database | converge:phone_calls | PASS |  |
| drop-database | converge:phone_contacts | PASS |  |
| drop-database | converge:product_reviews | PASS |  |
| drop-database | converge:renamed_target | PASS |  |
| drop-database | converge:sellers | PASS |  |
| drop-database | converge:shipments | PASS |  |
| drop-database | converge:staff | PASS |  |
| drop-database | converge:storefront_followers | PASS |  |
| drop-database | converge:storefronts | PASS |  |
| drop-database | converge:information_schema.columns | PASS |  |
| drop-database | query:composite: one first part, ordered by the second | PASS |  |
| drop-database | query:composite: grouped by the first part | PASS |  |
| drop-database | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| drop-database | query:composite: a range on the first part with a filter on the second | PASS |  |
| drop-database | query:composite: descending key order with a limit | PASS |  |
| drop-database | query:composite: nulls in a non-key column under the key order | PASS |  |
| drop-database | query:composite: text-led key, one tenant and a user range | PASS |  |
| drop-database | query:composite: text-led key grouped by its first part | PASS |  |
| drop-database | query:composite: join on two columns across both composite tables | PASS |  |
| drop-database | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| drop-database | query:conformance: mixed-collation double grouping | PASS |  |
| drop-database | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| drop-database | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| drop-database | query:conformance: case-variant code grouping | PASS |  |
| drop-database | query:conformance: anti-join finds the event-less dimension | PASS |  |
| drop-database | query:conformance: nullable join key NULL-extends | PASS |  |
| drop-database | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| drop-database | query:conformance: date bucketing over the fact table | PASS |  |
| drop-database | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| drop-database | query:point lookup by key | PASS |  |
| drop-database | query:range scan with compound predicate | PASS |  |
| drop-database | query:inner join with aggregation | PASS |  |
| drop-database | query:join with a residual comparison between both inputs | PASS |  |
| drop-database | query:left join keeps rows whose only matches fail the residual | PASS |  |
| drop-database | query:residual comparison through coalesce on a nullable column | PASS |  |
| drop-database | query:created-by and updated-by resolve through separate aliases | PASS |  |
| drop-database | query:alias pair with the join order reversed | PASS |  |
| drop-database | query:four aliases of one table joined in a chain | PASS |  |
| drop-database | query:self-join with a single-side predicate in the ON clause | PASS |  |
| drop-database | query:self-join manager chain preserves the roots | PASS |  |
| drop-database | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| drop-database | query:aliases stay distinct when the empty side joins first | PASS |  |
| drop-database | query:left join preserves unmatched rows | PASS |  |
| drop-database | query:right join preserves unmatched rows | PASS |  |
| drop-database | query:three-way join through items | PASS |  |
| drop-database | query:union all across sources | PASS |  |
| drop-database | query:intersect customer identifiers | PASS |  |
| drop-database | query:except customer identifiers | PASS |  |
| drop-database | query:order by an expression over an aggregate | PASS |  |
| drop-database | query:order by a tree over several aggregates | PASS |  |
| drop-database | query:order by an aggregate absent from the select list | PASS |  |
| drop-database | query:group by with having | PASS |  |
| drop-database | query:conditional decimal sum keeps the fraction | PASS |  |
| drop-database | query:distinct count and min max | PASS |  |
| drop-database | query:uncorrelated in-subquery | PASS |  |
| drop-database | query:correlated exists with inner predicate | PASS |  |
| drop-database | query:correlated scalar aggregate | PASS |  |
| drop-database | query:correlated scalar unique lookup | PASS |  |
| drop-database | query:scalar subquery threshold | PASS |  |
| drop-database | query:non-recursive cte | PASS |  |
| drop-database | query:bounded recursive cte | PASS |  |
| drop-database | query:date bucketing | PASS |  |
| drop-database | query:string functions and like | PASS |  |
| drop-database | query:looker symmetric key helpers | PASS |  |
| drop-database | query:json constructor preserves json versus text | PASS |  |
| drop-database | query:json aggregate embeds documents | PASS |  |
| drop-database | query:regular expression read transforms | PASS |  |
| drop-database | query:case expression buckets | PASS |  |
| drop-database | query:null handling | PASS |  |
| drop-database | query:coalesce and ifnull | PASS |  |
| drop-database | query:enum and set filters | PASS |  |
| drop-database | query:unsigned boundary readback | PASS |  |
| drop-database | query:json: a stored document reads back as the text the source stores | PASS |  |
| drop-database | query:derived table | PASS |  |
| drop-database | query:group_concat single expression | PASS |  |
| drop-database | query:window ranking per group | PASS |  |
| drop-database | query:window share of total over grouped output | PASS |  |
| drop-database | query:window running total | PASS |  |
| drop-database | query:decimal column average beyond simple sum | PASS |  |
| drop-database | query:computed decimal rounds negative digits half away from zero | PASS |  |
| drop-database | query:json extract filter on customer meta | PASS |  |
| drop-database | query:fan-out join group concat line products | PASS |  |
| drop-database | query:outer join customers without recent orders | PASS |  |
| drop-database | query:set op union distinct tiers and statuses | PASS |  |
| drop-database | query:temporal convert and date_format grain | PASS |  |
| drop-database | query:correlated not exists open orders | PASS |  |
| drop-database | query:window lag payment-shaped totals | PASS |  |
| drop-database | query:multi-key join items to orders | PASS |  |
| drop-database | query:between and null-safe coalesce on balance | PASS |  |
| drop-database | query:intersect all-style customer buyers | PASS |  |
| drop-database | query:derived table status revenue share | PASS |  |
| drop-database | query:general_ci: equality folds ASCII case | PASS |  |
| drop-database | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| drop-database | query:unicode_ci: equality folds case and accents | PASS |  |
| drop-database | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-database | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| drop-database | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| drop-database | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| drop-database | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-database | query:unicode_ci: joining on a collated column | PASS |  |
| drop-database | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| drop-database | query:unicode_ci: extremes follow the collation | PASS |  |
| drop-database | query:unicode_ci: IN membership uses the collation | PASS |  |
| drop-database | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| drop-database | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| drop-database | query:general_ci: every supplementary character compares equal | PASS |  |
| drop-database | query:general_ci: grouping partitions by collated equality | PASS |  |
| drop-database | query:general_ci: ordering follows the collation, not code points | PASS |  |
| drop-database | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| drop-database | query:general_ci: joining on a collated column | PASS |  |
| drop-database | query:general_ci: representative spelling of a collated group | PASS |  |
| drop-database | query:general_ci: mixing collations across separate comparisons | PASS |  |
| drop-database | query:enum: order by ascends by declared ordinal | PASS |  |
| drop-database | query:enum: order by descends by declared ordinal | PASS |  |
| drop-database | query:enum: min and max compare as strings | PASS |  |
| drop-database | query:enum: a greater-than range compares as strings | PASS |  |
| drop-database | query:enum: a less-than range compares as strings | PASS |  |
| drop-database | query:enum: between compares as strings | PASS |  |
| drop-database | query:enum: distinct orders by ordinal | PASS |  |
| drop-database | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| drop-database | query:enum: a window order walks the ordinal | PASS |  |
| drop-database | query:collation: mixed grouping answers with per-key folds | PASS |  |
| drop-database | query:collation: distinct counts fold per column collation | PASS |  |
| drop-database | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| drop-database | query:set: order by walks the member bitmask | PASS |  |
| drop-database | query:set: grouping orders groups by bitmask | PASS |  |
| drop-database | query:enum: the empty member groups by its ordinal | PASS |  |
| drop-database | query:enum: the empty member sorts by its ordinal | PASS |  |
| drop-database | query:enum: the empty member is selectable by text | PASS |  |
| drop-database | query:geometry: hex round-trips the internal format | PASS |  |
| drop-database | query:geometry: byte length includes the srid prefix | PASS |  |
| drop-database | query:geometry: null routes filter and count | PASS |  |
| drop-database | query:geometry: spatial functions read replicated geometry | PASS |  |
| drop-database | query:geometry: spatial predicates filter replicated rows | PASS |  |
| drop-database | query:set: find_in_set filters by membership | PASS |  |
| drop-database | query:set: equality is literal, not member-normalized | PASS |  |
| drop-database | query:set: distinct values walk the bitmask including empty | PASS |  |
| drop-database | query:set: grouped counts order by bitmask not text | PASS |  |
| drop-database | query:set: a range predicate compares the bitmask | PASS |  |
| drop-database | query:star: fact with dimension and two audit persons | PASS |  |
| drop-database | query:star: five-alias chain fans out through events | PASS |  |
| drop-database | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| drop-database | query:star: five tables bridge the shop and the star | PASS |  |
| drop-database | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| drop-database | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| drop-database | query:json: length and keys survive null documents | PASS |  |
| drop-database | query:json: contains_path filters the documented rows | PASS |  |
| drop-database | query:json: json_value reads a scalar with sql semantics | PASS |  |
| drop-database | query:json: object construction embeds an extracted scalar | PASS |  |
| drop-database | query:json: search locates a literal value | PASS |  |
| drop-database | query:json: grouping by an extracted scalar | PASS |  |
| drop-database | query:json: merge_patch overlays and reads back | PASS |  |
| drop-database | query:temporal: quarter, weekday and name grains agree | PASS |  |
| drop-database | query:temporal: month-end bucketing via last_day | PASS |  |
| drop-database | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| drop-database | query:temporal: datetime range keeps the year window | PASS |  |
| drop-database | query:temporal: date_sub bound in the predicate | PASS |  |
| drop-database | query:temporal: year-month split grouping | PASS |  |
| drop-database | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| drop-database | query:regex: substr extracts the mail domain | PASS |  |
| drop-database | query:regex: the REGEXP operator anchors a class | PASS |  |
| drop-database | query:regex: replace folds suffix classes before grouping | PASS |  |
| drop-database | query:bi metabase: month grain through convert_tz | PASS |  |
| drop-database | query:bi metabase: iso week bucketing | PASS |  |
| drop-database | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| drop-database | query:bi metabase: previous-period revenue window | PASS |  |
| drop-database | query:bi superset: week-start grain with a rolling average | PASS |  |
| drop-database | query:bi superset: running total over grouped revenue | PASS |  |
| drop-database | query:bi superset: lag and lead against a named window | PASS |  |
| drop-database | query:bi superset: quartile counts from ntile | PASS |  |
| drop-database | query:bi superset: first and last value over an unbounded frame | PASS |  |
| drop-database | query:bi superset: compound interval grains | PASS |  |
| drop-database | query:bi looker: symmetric aggregate across a fanned-out join | PASS |  |
| drop-database | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| drop-database | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| drop-database | query:bi looker: the grouped primary key determines the row | PASS |  |
| drop-database | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| drop-database | query:bi tableau: explicit cast ladder | PASS |  |
| drop-database | query:bi tableau: the stddev and variance family | PASS |  |
| drop-database | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| drop-database | query:bi shared: substring_index dimension cleanup | PASS |  |
| drop-database | query:bi shared: json validity and typed path filter | PASS |  |
| drop-database | query:bi shared: contains_path over several paths at once | PASS |  |
| drop-database | query:bi shared: maketime from extracted parts | PASS |  |
| drop-database | query:bi shared: extract year_month grouping | PASS |  |
| drop-database | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| drop-database | query:staff: three-level management chain with an inactive tail | PASS |  |
| drop-database | query:staff: active split with id extremes | PASS |  |
| drop-database | query:counters: full unsigned ladder readback | PASS |  |
| drop-database | query:counters: greatest and least across widths | PASS |  |
| drop-database | query:dim: enum status split | PASS |  |
| drop-database | query:dim: pattern filter across collated columns | PASS |  |
| drop-database | query:person: anti-join finds owners without facts | PASS |  |
| drop-database | query:person: created-fact counts through a scalar subquery | PASS |  |
| drop-database | query:event: lag over per-dimension timelines | PASS |  |
| drop-database | query:event: daily grain per dimension code | PASS |  |
| drop-database | query:order_items: product rollup without the orders table | PASS |  |
| drop-database | query:shipments: carrier value through the items bridge | PASS |  |
| drop-database | query:json: distinct case variants survive a derived table | PASS |  |
| drop-database | query:storefront: monthly reviewed and expected per seller | PASS |  |
| drop-database | query:storefront: the per-sale rows under the report | PASS |  |
| drop-database | query:storefront: rows, matches and rating sum per sale | PASS |  |
| drop-database | query:storefront: the same membership written as EXISTS | PASS |  |
| drop-database | query:storefront: membership under a RIGHT JOIN | PASS |  |
| drop-database | query:storefront: membership keyed on shopper and locale | PASS |  |
| drop-database | query:storefront: locale membership across case variants | PASS |  |
| drop-database | query:storefront: shopper and staff reviews side by side | PASS |  |
| drop-database | query:storefront: membership correlated through the storefront alias | PASS |  |
| drop-database | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| drop-database | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| drop-database | query:storefront: membership across a storefront range | PASS |  |
| drop-database | query:storefront: membership from a grouped, joined list | PASS |  |
| drop-database | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| drop-database | query:where: a DATE column against a datetime literal with a time | PASS |  |
| drop-database | query:where: a DATE range ending on a leap day | PASS |  |
| drop-database | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| drop-database | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| drop-database | query:where: DATE() of a TIMESTAMP | PASS |  |
| drop-database | query:where: a DATE column against computed text at midnight | PASS |  |
| drop-database | query:where: a DATE column against computed text with a time | PASS |  |
| drop-database | query:where: a DATE column equal to computed text with a time | PASS |  |
| drop-database | query:where: a DATE column in a computed list | PASS |  |
| drop-database | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| drop-database | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| drop-database | query:where: a TIMESTAMP within a computed month | PASS |  |
| drop-database | query:where: DATETIME(6) between computed bounds | PASS |  |
| drop-database | query:where: DATETIME(6) against a fractional literal | PASS |  |
| drop-database | query:where: DECIMAL against a string literal | PASS |  |
| drop-database | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| drop-database | query:where: NOT IN with a NULL in the list | PASS |  |
| drop-database | query:where: null-safe equality on a nullable column | PASS |  |
| drop-database | query:where: a filter on a virtual generated column | PASS |  |
| drop-database | query:where: SET membership by FIND_IN_SET | PASS |  |
| drop-database | query:where: SET equality to a member list | PASS |  |
| drop-database | query:where: VARBINARY equality to a hex literal | PASS |  |
| drop-database | query:where: JSON path comparisons | PASS |  |
| drop-database | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| drop-database | query:where: OR with a NULL-testing branch | PASS |  |
| drop-database | query:where: row constructor IN | PASS |  |
| drop-database | query:where: ALL over a subquery | PASS |  |
| drop-database | query:where: an unsigned column against a negative literal | PASS |  |
| drop-database | query:where: a string number against an integer column | PASS |  |
| drop-database | query:where: a general_ci column under PAD SPACE | PASS |  |
| drop-database | query:left join counts over the unpaired row | PASS |  |
| drop-database | query:grouped left join counts over the unpaired row | PASS |  |
| drop-database | query:row compared with an aggregating subquery | PASS |  |
| drop-database | query:row compared with an aggregating subquery over no rows | PASS |  |
| drop-database | query:row compared with a correlated aggregating subquery | PASS |  |
| drop-database | query:the session database beside a table | PASS |  |
| drop-database | query:calls by either side: one contact | PASS |  |
| drop-database | query:calls by either side: two contacts | PASS |  |
| drop-database | query:calls by either side: a name in every spelling | PASS |  |
| drop-database | query:calls by either side: a name with trailing spaces | PASS |  |
| drop-database | query:calls by either side: a contact without a number | PASS |  |
| drop-database | query:calls by either side: no such contact | PASS |  |
| drop-database | query:calls by either side: neither contact | PASS |  |
| drop-database | query:calls by either side: a number nobody called | PASS |  |
| drop-database | query:calls by either side: text parameters | PASS |  |
| drop-database | query:calls by either side: a NULL parameter | PASS |  |
| drop-database | query:calls by either side: a number against text | PASS |  |
| drop-database | query:calls by either side: lists on both sides | PASS |  |
| drop-database | query:calls by either side: a third column of another collation | PASS |  |
| drop-database | query:calls by either side: a third column of integers | PASS |  |
| drop-database | query:calls by either side: or neither side known | PASS |  |
| drop-database | query:calls by either side: a filter beside | PASS |  |
| drop-database | query:calls by either side: the last few | PASS |  |
| drop-database | query:calls by either side: the last by key | PASS |  |
| drop-database | query:calls by either side: everyone else | PASS |  |
| drop-database | query:calls by either side: as plain text | PASS |  |
| drop-database | service:drop-database:no table left service unexpectedly | PASS |  |
| ddl-documented-gaps | converge:Dim | PASS |  |
| ddl-documented-gaps | converge:Event | PASS |  |
| ddl-documented-gaps | converge:Fact | PASS |  |
| ddl-documented-gaps | converge:Person | PASS |  |
| ddl-documented-gaps | converge:audit_history | WARN | pintail query failed: Error: unknown table e2e_db.audit_history |
| ddl-documented-gaps | converge:badges | PASS |  |
| ddl-documented-gaps | converge:bookings | PASS |  |
| ddl-documented-gaps | converge:bundle_products | PASS |  |
| ddl-documented-gaps | converge:checkins | PASS |  |
| ddl-documented-gaps | converge:counters | PASS |  |
| ddl-documented-gaps | converge:customers | PASS |  |
| ddl-documented-gaps | converge:documents | PASS |  |
| ddl-documented-gaps | converge:flash_sales | PASS |  |
| ddl-documented-gaps | converge:keyless_log | PASS |  |
| ddl-documented-gaps | converge:listing_entries | PASS |  |
| ddl-documented-gaps | converge:listing_groups | PASS |  |
| ddl-documented-gaps | converge:marketplaces | PASS |  |
| ddl-documented-gaps | converge:order_items | PASS |  |
| ddl-documented-gaps | converge:orders | PASS |  |
| ddl-documented-gaps | converge:phone_calls | PASS |  |
| ddl-documented-gaps | converge:phone_contacts | PASS |  |
| ddl-documented-gaps | converge:product_reviews | PASS |  |
| ddl-documented-gaps | converge:renamed_target | PASS |  |
| ddl-documented-gaps | converge:sellers | PASS |  |
| ddl-documented-gaps | converge:shipments | PASS |  |
| ddl-documented-gaps | converge:staff | PASS |  |
| ddl-documented-gaps | converge:storefront_followers | PASS |  |
| ddl-documented-gaps | converge:storefronts | PASS |  |
| ddl-documented-gaps | converge:information_schema.columns | PASS |  |
| ddl-documented-gaps | query:composite: one first part, ordered by the second | PASS |  |
| ddl-documented-gaps | query:composite: grouped by the first part | PASS |  |
| ddl-documented-gaps | query:composite: exact key pairs, deleted and reinserted among them | PASS |  |
| ddl-documented-gaps | query:composite: a range on the first part with a filter on the second | PASS |  |
| ddl-documented-gaps | query:composite: descending key order with a limit | PASS |  |
| ddl-documented-gaps | query:composite: nulls in a non-key column under the key order | PASS |  |
| ddl-documented-gaps | query:composite: text-led key, one tenant and a user range | PASS |  |
| ddl-documented-gaps | query:composite: text-led key grouped by its first part | PASS |  |
| ddl-documented-gaps | query:composite: join on two columns across both composite tables | PASS |  |
| ddl-documented-gaps | query:conformance: triple-alias person join with a dangling FK | PASS |  |
| ddl-documented-gaps | query:conformance: mixed-collation double grouping | PASS |  |
| ddl-documented-gaps | query:conformance: enum ordinal ordering disagrees with labels | PASS |  |
| ddl-documented-gaps | query:conformance: trailing-space grouping under PAD semantics | PASS |  |
| ddl-documented-gaps | query:conformance: case-variant code grouping | PASS |  |
| ddl-documented-gaps | query:conformance: anti-join finds the event-less dimension | PASS |  |
| ddl-documented-gaps | query:conformance: nullable join key NULL-extends | PASS |  |
| ddl-documented-gaps | query:conformance: timestamp ties page deterministically with a tiebreaker | PASS |  |
| ddl-documented-gaps | query:conformance: date bucketing over the fact table | PASS |  |
| ddl-documented-gaps | query:conformance: decimal aggregate spanning negatives and zero | PASS |  |
| ddl-documented-gaps | query:point lookup by key | PASS |  |
| ddl-documented-gaps | query:range scan with compound predicate | PASS |  |
| ddl-documented-gaps | query:inner join with aggregation | PASS |  |
| ddl-documented-gaps | query:join with a residual comparison between both inputs | SKIP |  |
| ddl-documented-gaps | query:left join keeps rows whose only matches fail the residual | SKIP |  |
| ddl-documented-gaps | query:residual comparison through coalesce on a nullable column | PASS |  |
| ddl-documented-gaps | query:created-by and updated-by resolve through separate aliases | PASS |  |
| ddl-documented-gaps | query:alias pair with the join order reversed | PASS |  |
| ddl-documented-gaps | query:four aliases of one table joined in a chain | PASS |  |
| ddl-documented-gaps | query:self-join with a single-side predicate in the ON clause | PASS |  |
| ddl-documented-gaps | query:self-join manager chain preserves the roots | PASS |  |
| ddl-documented-gaps | query:a table joined twice under two aliases keeps them distinct | PASS |  |
| ddl-documented-gaps | query:aliases stay distinct when the empty side joins first | PASS |  |
| ddl-documented-gaps | query:left join preserves unmatched rows | PASS |  |
| ddl-documented-gaps | query:right join preserves unmatched rows | PASS |  |
| ddl-documented-gaps | query:three-way join through items | SKIP |  |
| ddl-documented-gaps | query:union all across sources | PASS |  |
| ddl-documented-gaps | query:intersect customer identifiers | PASS |  |
| ddl-documented-gaps | query:except customer identifiers | PASS |  |
| ddl-documented-gaps | query:order by an expression over an aggregate | PASS |  |
| ddl-documented-gaps | query:order by a tree over several aggregates | PASS |  |
| ddl-documented-gaps | query:order by an aggregate absent from the select list | PASS |  |
| ddl-documented-gaps | query:group by with having | PASS |  |
| ddl-documented-gaps | query:conditional decimal sum keeps the fraction | PASS |  |
| ddl-documented-gaps | query:distinct count and min max | PASS |  |
| ddl-documented-gaps | query:uncorrelated in-subquery | PASS |  |
| ddl-documented-gaps | query:correlated exists with inner predicate | PASS |  |
| ddl-documented-gaps | query:correlated scalar aggregate | PASS |  |
| ddl-documented-gaps | query:correlated scalar unique lookup | PASS |  |
| ddl-documented-gaps | query:scalar subquery threshold | PASS |  |
| ddl-documented-gaps | query:non-recursive cte | PASS |  |
| ddl-documented-gaps | query:bounded recursive cte | PASS |  |
| ddl-documented-gaps | query:date bucketing | PASS |  |
| ddl-documented-gaps | query:string functions and like | PASS |  |
| ddl-documented-gaps | query:looker symmetric key helpers | PASS |  |
| ddl-documented-gaps | query:json constructor preserves json versus text | PASS |  |
| ddl-documented-gaps | query:json aggregate embeds documents | PASS |  |
| ddl-documented-gaps | query:regular expression read transforms | PASS |  |
| ddl-documented-gaps | query:case expression buckets | PASS |  |
| ddl-documented-gaps | query:null handling | PASS |  |
| ddl-documented-gaps | query:coalesce and ifnull | PASS |  |
| ddl-documented-gaps | query:enum and set filters | PASS |  |
| ddl-documented-gaps | query:unsigned boundary readback | PASS |  |
| ddl-documented-gaps | query:json: a stored document reads back as the text the source stores | PASS |  |
| ddl-documented-gaps | query:derived table | PASS |  |
| ddl-documented-gaps | query:group_concat single expression | PASS |  |
| ddl-documented-gaps | query:window ranking per group | PASS |  |
| ddl-documented-gaps | query:window share of total over grouped output | PASS |  |
| ddl-documented-gaps | query:window running total | PASS |  |
| ddl-documented-gaps | query:decimal column average beyond simple sum | PASS |  |
| ddl-documented-gaps | query:computed decimal rounds negative digits half away from zero | PASS |  |
| ddl-documented-gaps | query:json extract filter on customer meta | PASS |  |
| ddl-documented-gaps | query:fan-out join group concat line products | SKIP |  |
| ddl-documented-gaps | query:outer join customers without recent orders | PASS |  |
| ddl-documented-gaps | query:set op union distinct tiers and statuses | PASS |  |
| ddl-documented-gaps | query:temporal convert and date_format grain | PASS |  |
| ddl-documented-gaps | query:correlated not exists open orders | PASS |  |
| ddl-documented-gaps | query:window lag payment-shaped totals | PASS |  |
| ddl-documented-gaps | query:multi-key join items to orders | SKIP |  |
| ddl-documented-gaps | query:between and null-safe coalesce on balance | PASS |  |
| ddl-documented-gaps | query:intersect all-style customer buyers | PASS |  |
| ddl-documented-gaps | query:derived table status revenue share | PASS |  |
| ddl-documented-gaps | query:general_ci: equality folds ASCII case | PASS |  |
| ddl-documented-gaps | query:unicode_ci: equality expands the characters MySQL expands | PASS |  |
| ddl-documented-gaps | query:unicode_ci: equality folds case and accents | PASS |  |
| ddl-documented-gaps | query:unicode_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| ddl-documented-gaps | query:unicode_ci: a combining mark weighs nothing | PASS |  |
| ddl-documented-gaps | query:unicode_ci: grouping partitions by collated equality | PASS |  |
| ddl-documented-gaps | query:unicode_ci: ordering follows the collation, not code points | PASS |  |
| ddl-documented-gaps | query:unicode_ci: DISTINCT collapses collation-equal values | PASS |  |
| ddl-documented-gaps | query:unicode_ci: joining on a collated column | PASS |  |
| ddl-documented-gaps | query:unicode_ci: folds a different set than general_ci does | PASS |  |
| ddl-documented-gaps | query:unicode_ci: extremes follow the collation | PASS |  |
| ddl-documented-gaps | query:unicode_ci: IN membership uses the collation | PASS |  |
| ddl-documented-gaps | query:general_ci: equality folds Latin-1 accents onto the base letter | PASS |  |
| ddl-documented-gaps | query:general_ci: trailing spaces are insignificant (PAD SPACE) | PASS |  |
| ddl-documented-gaps | query:general_ci: every supplementary character compares equal | PASS |  |
| ddl-documented-gaps | query:general_ci: grouping partitions by collated equality | PASS |  |
| ddl-documented-gaps | query:general_ci: ordering follows the collation, not code points | PASS |  |
| ddl-documented-gaps | query:general_ci: DISTINCT collapses collation-equal values | PASS |  |
| ddl-documented-gaps | query:general_ci: joining on a collated column | PASS |  |
| ddl-documented-gaps | query:general_ci: representative spelling of a collated group | PASS |  |
| ddl-documented-gaps | query:general_ci: mixing collations across separate comparisons | PASS |  |
| ddl-documented-gaps | query:enum: order by ascends by declared ordinal | PASS |  |
| ddl-documented-gaps | query:enum: order by descends by declared ordinal | PASS |  |
| ddl-documented-gaps | query:enum: min and max compare as strings | PASS |  |
| ddl-documented-gaps | query:enum: a greater-than range compares as strings | PASS |  |
| ddl-documented-gaps | query:enum: a less-than range compares as strings | PASS |  |
| ddl-documented-gaps | query:enum: between compares as strings | PASS |  |
| ddl-documented-gaps | query:enum: distinct orders by ordinal | PASS |  |
| ddl-documented-gaps | query:enum: a limited sort keeps the lowest ordinals | PASS |  |
| ddl-documented-gaps | query:enum: a window order walks the ordinal | PASS |  |
| ddl-documented-gaps | query:collation: mixed grouping answers with per-key folds | PASS |  |
| ddl-documented-gaps | query:collation: distinct counts fold per column collation | PASS |  |
| ddl-documented-gaps | query:collation: regrouping a mixed grouping stays exact | PASS |  |
| ddl-documented-gaps | query:set: order by walks the member bitmask | PASS |  |
| ddl-documented-gaps | query:set: grouping orders groups by bitmask | PASS |  |
| ddl-documented-gaps | query:enum: the empty member groups by its ordinal | PASS |  |
| ddl-documented-gaps | query:enum: the empty member sorts by its ordinal | PASS |  |
| ddl-documented-gaps | query:enum: the empty member is selectable by text | PASS |  |
| ddl-documented-gaps | query:geometry: hex round-trips the internal format | PASS |  |
| ddl-documented-gaps | query:geometry: byte length includes the srid prefix | PASS |  |
| ddl-documented-gaps | query:geometry: null routes filter and count | PASS |  |
| ddl-documented-gaps | query:geometry: spatial functions read replicated geometry | PASS |  |
| ddl-documented-gaps | query:geometry: spatial predicates filter replicated rows | PASS |  |
| ddl-documented-gaps | query:set: find_in_set filters by membership | PASS |  |
| ddl-documented-gaps | query:set: equality is literal, not member-normalized | PASS |  |
| ddl-documented-gaps | query:set: distinct values walk the bitmask including empty | PASS |  |
| ddl-documented-gaps | query:set: grouped counts order by bitmask not text | PASS |  |
| ddl-documented-gaps | query:set: a range predicate compares the bitmask | PASS |  |
| ddl-documented-gaps | query:star: fact with dimension and two audit persons | PASS |  |
| ddl-documented-gaps | query:star: five-alias chain fans out through events | PASS |  |
| ddl-documented-gaps | query:star: grouped rollup counts facts and events per dimension | PASS |  |
| ddl-documented-gaps | query:star: five tables bridge the shop and the star | SKIP |  |
| ddl-documented-gaps | query:star: null join keys stay unmatched through a four-table chain | PASS |  |
| ddl-documented-gaps | query:star: date-windowed join keeps only overlapping activity | PASS |  |
| ddl-documented-gaps | query:json: length and keys survive null documents | PASS |  |
| ddl-documented-gaps | query:json: contains_path filters the documented rows | PASS |  |
| ddl-documented-gaps | query:json: json_value reads a scalar with sql semantics | PASS |  |
| ddl-documented-gaps | query:json: object construction embeds an extracted scalar | PASS |  |
| ddl-documented-gaps | query:json: search locates a literal value | PASS |  |
| ddl-documented-gaps | query:json: grouping by an extracted scalar | PASS |  |
| ddl-documented-gaps | query:json: merge_patch overlays and reads back | PASS |  |
| ddl-documented-gaps | query:temporal: quarter, weekday and name grains agree | PASS |  |
| ddl-documented-gaps | query:temporal: month-end bucketing via last_day | PASS |  |
| ddl-documented-gaps | query:temporal: timestampdiff spans date and datetime operands | PASS |  |
| ddl-documented-gaps | query:temporal: datetime range keeps the year window | PASS |  |
| ddl-documented-gaps | query:temporal: date_sub bound in the predicate | PASS |  |
| ddl-documented-gaps | query:temporal: year-month split grouping | PASS |  |
| ddl-documented-gaps | query:temporal: sub-day grains on a microsecond timestamp | PASS |  |
| ddl-documented-gaps | query:regex: substr extracts the mail domain | PASS |  |
| ddl-documented-gaps | query:regex: the REGEXP operator anchors a class | PASS |  |
| ddl-documented-gaps | query:regex: replace folds suffix classes before grouping | PASS |  |
| ddl-documented-gaps | query:bi metabase: month grain through convert_tz | PASS |  |
| ddl-documented-gaps | query:bi metabase: iso week bucketing | PASS |  |
| ddl-documented-gaps | query:bi metabase: display formats for weekday, pretty date and clock | PASS |  |
| ddl-documented-gaps | query:bi metabase: previous-period revenue window | PASS |  |
| ddl-documented-gaps | query:bi superset: week-start grain with a rolling average | PASS |  |
| ddl-documented-gaps | query:bi superset: running total over grouped revenue | PASS |  |
| ddl-documented-gaps | query:bi superset: lag and lead against a named window | PASS |  |
| ddl-documented-gaps | query:bi superset: quartile counts from ntile | PASS |  |
| ddl-documented-gaps | query:bi superset: first and last value over an unbounded frame | PASS |  |
| ddl-documented-gaps | query:bi superset: compound interval grains | PASS |  |
| ddl-documented-gaps | query:bi looker: symmetric aggregate across a fanned-out join | SKIP |  |
| ddl-documented-gaps | query:bi looker: any_value reads a functionally dependent column | PASS |  |
| ddl-documented-gaps | query:bi looker: a grouped foreign key reads the joined dimension | PASS |  |
| ddl-documented-gaps | query:bi looker: the grouped primary key determines the row | PASS |  |
| ddl-documented-gaps | query:bi looker: a grouped self-join key reads the managers row | PASS |  |
| ddl-documented-gaps | query:bi tableau: explicit cast ladder | PASS |  |
| ddl-documented-gaps | query:bi tableau: the stddev and variance family | PASS |  |
| ddl-documented-gaps | query:bi tableau: bit aggregates over an unsigned flag column | PASS |  |
| ddl-documented-gaps | query:bi shared: substring_index dimension cleanup | PASS |  |
| ddl-documented-gaps | query:bi shared: json validity and typed path filter | PASS |  |
| ddl-documented-gaps | query:bi shared: contains_path over several paths at once | PASS |  |
| ddl-documented-gaps | query:bi shared: maketime from extracted parts | PASS |  |
| ddl-documented-gaps | query:bi shared: extract year_month grouping | PASS |  |
| ddl-documented-gaps | query:bi shared: keyset-free pagination with limit offset | PASS |  |
| ddl-documented-gaps | query:staff: three-level management chain with an inactive tail | PASS |  |
| ddl-documented-gaps | query:staff: active split with id extremes | PASS |  |
| ddl-documented-gaps | query:counters: full unsigned ladder readback | PASS |  |
| ddl-documented-gaps | query:counters: greatest and least across widths | PASS |  |
| ddl-documented-gaps | query:dim: enum status split | PASS |  |
| ddl-documented-gaps | query:dim: pattern filter across collated columns | PASS |  |
| ddl-documented-gaps | query:person: anti-join finds owners without facts | PASS |  |
| ddl-documented-gaps | query:person: created-fact counts through a scalar subquery | PASS |  |
| ddl-documented-gaps | query:event: lag over per-dimension timelines | PASS |  |
| ddl-documented-gaps | query:event: daily grain per dimension code | PASS |  |
| ddl-documented-gaps | query:order_items: product rollup without the orders table | SKIP |  |
| ddl-documented-gaps | query:shipments: carrier value through the items bridge | SKIP |  |
| ddl-documented-gaps | query:json: distinct case variants survive a derived table | PASS |  |
| ddl-documented-gaps | query:storefront: monthly reviewed and expected per seller | PASS |  |
| ddl-documented-gaps | query:storefront: the per-sale rows under the report | PASS |  |
| ddl-documented-gaps | query:storefront: rows, matches and rating sum per sale | PASS |  |
| ddl-documented-gaps | query:storefront: the same membership written as EXISTS | PASS |  |
| ddl-documented-gaps | query:storefront: membership under a RIGHT JOIN | PASS |  |
| ddl-documented-gaps | query:storefront: membership keyed on shopper and locale | PASS |  |
| ddl-documented-gaps | query:storefront: locale membership across case variants | PASS |  |
| ddl-documented-gaps | query:storefront: shopper and staff reviews side by side | PASS |  |
| ddl-documented-gaps | query:storefront: membership correlated through the storefront alias | PASS |  |
| ddl-documented-gaps | query:storefront: reviews from outside the storefront (NOT IN) | PASS |  |
| ddl-documented-gaps | query:storefront: reviews from outside the storefront (NOT EXISTS) | PASS |  |
| ddl-documented-gaps | query:storefront: membership across a storefront range | PASS |  |
| ddl-documented-gaps | query:storefront: membership from a grouped, joined list | PASS |  |
| ddl-documented-gaps | query:where: a DATE column against a datetime literal at midnight | PASS |  |
| ddl-documented-gaps | query:where: a DATE column against a datetime literal with a time | PASS |  |
| ddl-documented-gaps | query:where: a DATE range ending on a leap day | PASS |  |
| ddl-documented-gaps | query:where: TIMESTAMP(6) at a microsecond boundary | PASS |  |
| ddl-documented-gaps | query:where: TIMESTAMP BETWEEN a date and a datetime | PASS |  |
| ddl-documented-gaps | query:where: DATE() of a TIMESTAMP | PASS |  |
| ddl-documented-gaps | query:where: a DATE column against computed text at midnight | PASS |  |
| ddl-documented-gaps | query:where: a DATE column against computed text with a time | PASS |  |
| ddl-documented-gaps | query:where: a DATE column equal to computed text with a time | PASS |  |
| ddl-documented-gaps | query:where: a DATE column in a computed list | PASS |  |
| ddl-documented-gaps | query:where: DATE() of a TIMESTAMP against a formatted day | PASS |  |
| ddl-documented-gaps | query:where: DATE() of a TIMESTAMP against today, formatted | PASS |  |
| ddl-documented-gaps | query:where: a TIMESTAMP within a computed month | PASS |  |
| ddl-documented-gaps | query:where: DATETIME(6) between computed bounds | PASS |  |
| ddl-documented-gaps | query:where: DATETIME(6) against a fractional literal | PASS |  |
| ddl-documented-gaps | query:where: DECIMAL against a string literal | PASS |  |
| ddl-documented-gaps | query:where: DECIMAL BETWEEN two negatives | PASS |  |
| ddl-documented-gaps | query:where: NOT IN with a NULL in the list | PASS |  |
| ddl-documented-gaps | query:where: null-safe equality on a nullable column | PASS |  |
| ddl-documented-gaps | query:where: a filter on a virtual generated column | PASS |  |
| ddl-documented-gaps | query:where: SET membership by FIND_IN_SET | PASS |  |
| ddl-documented-gaps | query:where: SET equality to a member list | PASS |  |
| ddl-documented-gaps | query:where: VARBINARY equality to a hex literal | PASS |  |
| ddl-documented-gaps | query:where: JSON path comparisons | PASS |  |
| ddl-documented-gaps | query:where: ENUM IN beside an ENUM LIKE | PASS |  |
| ddl-documented-gaps | query:where: OR with a NULL-testing branch | PASS |  |
| ddl-documented-gaps | query:where: row constructor IN | PASS |  |
| ddl-documented-gaps | query:where: ALL over a subquery | PASS |  |
| ddl-documented-gaps | query:where: an unsigned column against a negative literal | PASS |  |
| ddl-documented-gaps | query:where: a string number against an integer column | PASS |  |
| ddl-documented-gaps | query:where: a general_ci column under PAD SPACE | PASS |  |
| ddl-documented-gaps | query:left join counts over the unpaired row | PASS |  |
| ddl-documented-gaps | query:grouped left join counts over the unpaired row | PASS |  |
| ddl-documented-gaps | query:row compared with an aggregating subquery | PASS |  |
| ddl-documented-gaps | query:row compared with an aggregating subquery over no rows | PASS |  |
| ddl-documented-gaps | query:row compared with a correlated aggregating subquery | PASS |  |
| ddl-documented-gaps | query:the session database beside a table | PASS |  |
| ddl-documented-gaps | query:calls by either side: one contact | PASS |  |
| ddl-documented-gaps | query:calls by either side: two contacts | PASS |  |
| ddl-documented-gaps | query:calls by either side: a name in every spelling | PASS |  |
| ddl-documented-gaps | query:calls by either side: a name with trailing spaces | PASS |  |
| ddl-documented-gaps | query:calls by either side: a contact without a number | PASS |  |
| ddl-documented-gaps | query:calls by either side: no such contact | PASS |  |
| ddl-documented-gaps | query:calls by either side: neither contact | PASS |  |
| ddl-documented-gaps | query:calls by either side: a number nobody called | PASS |  |
| ddl-documented-gaps | query:calls by either side: text parameters | PASS |  |
| ddl-documented-gaps | query:calls by either side: a NULL parameter | PASS |  |
| ddl-documented-gaps | query:calls by either side: a number against text | PASS |  |
| ddl-documented-gaps | query:calls by either side: lists on both sides | PASS |  |
| ddl-documented-gaps | query:calls by either side: a third column of another collation | PASS |  |
| ddl-documented-gaps | query:calls by either side: a third column of integers | PASS |  |
| ddl-documented-gaps | query:calls by either side: or neither side known | PASS |  |
| ddl-documented-gaps | query:calls by either side: a filter beside | PASS |  |
| ddl-documented-gaps | query:calls by either side: the last few | PASS |  |
| ddl-documented-gaps | query:calls by either side: the last by key | PASS |  |
| ddl-documented-gaps | query:calls by either side: everyone else | PASS |  |
| ddl-documented-gaps | query:calls by either side: as plain text | PASS |  |
| ddl-documented-gaps | service:ddl-documented-gaps:no table left service unexpectedly | PASS |  |

## Timing

| Phase | run s | converge s | corpus s |
|---|---|---|---|
| snapshot | 0.0 | 0.8 | 2.1 |
| orm-compat | 5.1 | 0.4 | 1.8 |
| crud | 0.1 | 0.3 | 1.7 |
| composite-keys | 0.0 | 0.3 | 1.6 |
| type-edges | 0.0 | 0.5 | 1.9 |
| ddl | 3.9 | 0.9 | 2.2 |
| schema-drift-minimal | 0.0 | 1.5 | 1.7 |
| schema-drift-unseen | 0.1 | 3.2 | 1.6 |
| churn | 1.3 | 0.3 | 1.9 |
| contention | 13.1 | 0.5 | 2.4 |
| execution-budget | 0.0 | 0.3 | 1.8 |
| connection-collation | 0.3 | 0.3 | 1.8 |
| spill | 4.4 | 0.8 | 2.1 |
| pooling | 0.3 | 0.3 | 2.2 |
| local-database | 0.2 | 0.3 | 2.2 |
| restart | 0.6 | 0.4 | 2.3 |
| activity-history | 2.1 | 0.7 | 3.0 |
| poll-storm | 22.7 | 0.4 | 2.4 |
| control-plane | 23.4 | 0.6 | 1.9 |
| snapshot-ddl-window | 0.8 | 1.3 | 2.0 |
| drop-table-cdc | 6.2 | 0.4 | 2.0 |
| drop-table-recreate | 5.9 | 0.6 | 1.8 |
| drop-table-polling | 20.7 | 0.5 | 1.7 |
| restart-during-snapshot | 4.1 | 0.4 | 1.8 |
| restart-during-resync | 5.6 | 0.6 | 1.9 |
| memory-pressure | 13.8 | 0.6 | 2.0 |
| reconcile-memory | 68.5 | 0.5 | 1.8 |
| drop-database | 9.0 | 0.5 | 2.0 |
| ddl-documented-gaps | 0.0 | 0.5 | 1.7 |
| total | 212.3 | 18.6 | 57.5 |
