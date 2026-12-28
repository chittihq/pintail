//! Per-statement counts of value-at-a-time work, for measurement runs.
//!
//! The executor's columns are typed, but several paths turn them into
//! `Value`s a cell at a time. These counters say how much of that one
//! statement did on the thread that ran it; the wire's query trace reports
//! them. Each is bumped once per batch, or once per row on a path that
//! already allocates that row, so they stay on without a switch. Work done
//! on a parallel pool's threads is not counted.

use std::cell::Cell;

/// What one statement's execution materialized on this thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExecCounters {
    /// Cells materialized from a typed column into `Value`s.
    pub values_materialized: u64,
    /// Rows the scalar projection path evaluated expression by expression.
    pub rows_projected_scalar: u64,
    /// Distinct inputs evaluated by a repeated temporal column kernel.
    pub temporal_values_evaluated: u64,
    /// Rows a sort buffered as a vector of values.
    pub rows_sorted: u64,
    /// Cells copied from rows back into columns.
    pub cells_regathered: u64,
    /// Aggregates answered from a settled-memo entry without reading a row.
    pub settled_memo_hits: u64,
    /// Aggregates answered by merging an insert-only memtable delta onto a
    /// memoized settled result, rather than reading the table.
    pub settled_delta_merges: u64,
    /// Limited sorts over a settled aggregate answered from the rows the
    /// memo kept for them, without replaying the groups or ordering them.
    pub settled_top_k_hits: u64,
    /// Segment spans a grouped aggregate folded because no cached fold
    /// could be reused.
    pub grouped_spans_folded: u64,
    /// Segment spans a grouped aggregate took from the fold cache.
    pub grouped_spans_reused: u64,
    /// Answers put together from finished parts that were given up for the
    /// general path, because a part or the whole did not fit.
    pub partial_folds_given_up: u64,
    /// Text sort keys prepared as collation weight keys, once per row.
    pub sort_keys_prepared: u64,
    /// Sort keys over a calendar column the store kept as text, ordered by
    /// the units its canonical text spells in place of collating the text.
    pub sort_keys_spelled: u64,
    /// Text sort keys left on the comparator because the query ceiling had
    /// no room to hold weight keys for every row.
    pub sort_keys_unprepared: u64,
    /// Hash indexes a dependent `EXISTS` or scalar subquery built so outer
    /// rows look their correlation keys up instead of each executing the
    /// inner query.
    pub dependent_index_builds: u64,
    /// Outer rows a dependent subquery index answered.
    pub dependent_index_probes: u64,
    /// Driving rows a key lookup join turned into values to join them.
    pub lookup_rows_joined: u64,
    /// Rows an `IN (subquery)` conjunct tested by looking their value up by
    /// the subquery table's key, in place of building the set.
    pub membership_rows_looked_up: u64,
    /// `IN (subquery)` tests of a constant answered by asking the subquery
    /// about that constant alone.
    pub membership_point_queries: u64,
    /// Rounds a join probed on the pool and ended early, as their output
    /// had no room.
    pub probe_rounds_cut: u64,
    /// Row constructor `IN (subquery)` tests whose members were read once
    /// and compared with each outer row, in place of a subquery per row.
    pub row_members_expanded: u64,
    /// Windows an integer-range fold took whole against the range it
    /// already had, checking each key as its slot was computed.
    pub range_windows_in_range: u64,
    /// Windows an integer-range fold read key bounds for ahead of folding:
    /// the first one, and any whose keys left the range.
    pub range_windows_bounded: u64,
    /// Rounds of a scan an aggregate folded in place: each worker decoded a
    /// slice of the table and folded it itself.
    pub fused_rounds: u64,
    /// Batches those rounds folded whole.
    pub fused_batches: u64,
    /// Rounds a scan ran long: several times the slices of a first round,
    /// after a round that handed no batch back.
    pub fused_long_rounds: u64,
    /// Batches a projection with computed expressions evaluated on a
    /// worker of a fused round, rather than on the query's own thread.
    pub projected_batches_on_workers: u64,
    /// Stored `TIMESTAMP` texts a session-zone kernel read as canonical
    /// text, without the general time zone conversion.
    pub session_texts_read: u64,
    /// Batches whose packed calendar column the copy check passed whole.
    pub calendar_copies_packed: u64,
    /// Rows whose `UNIX_TIMESTAMP` was read from a stored `TIMESTAMP`'s
    /// instant, without spelling it as text and converting that.
    pub instants_read: u64,
    /// Rows a multi-argument `COUNT(DISTINCT)` read a batch at a time to
    /// spell their keys from the components' packed columns.
    pub tuple_keys_spelled: u64,
    /// Correlated `IN (subquery)` slots whose members differ for every
    /// outer row, given indexes that answer them by yes-or-no questions of
    /// the subquery's table.
    pub membership_probe_builds: u64,
    /// Outer rows those indexes answered without reading a member.
    pub membership_probes: u64,
    /// Pairs of an inner equality join a `COUNT(*)` counted from how many
    /// build rows each key holds, without producing them.
    pub join_pairs_counted: u64,
    /// Right rows an equality join under a grouped `COUNT` indexed before
    /// it proved to hold too few rows per key to be counted, and so was
    /// left to read them again as a join.
    pub counted_join_declined_rows: u64,
    /// Joins given the sides their count had read before it was given up,
    /// which were not built a second time for them.
    pub counted_join_sides_handed: u64,
    /// Right rows a join's grouped `COUNT`s were taken from. Of an equality
    /// join with a small left side, those that carry one of its keys.
    pub counted_join_right_rows: u64,
    /// Left sides of such joins read for their keys and let go, to be read
    /// again.
    pub counted_join_looks_dropped: u64,
    /// Left rows of a join with no hashable equality key whose candidate
    /// right rows came from a search of the sorted right input.
    pub range_join_searches: u64,
    /// Of those, left rows a second inequality over another right column
    /// narrowed further.
    pub range_join_second_bounds: u64,
    /// Candidate pairs such a join tested against its condition.
    pub range_join_pairs_tested: u64,
    /// Batches whose exact decimal comparison with a constant was answered
    /// as one integer comparison over the column's packed units.
    pub decimal_masks_packed: u64,
    /// Batches a limited sort left out whole because the extremes of their
    /// first key's packed values order after its k-th row so far.
    pub top_k_batches_passed_over: u64,
    /// Batches a `TIME` function answered from the column's packed
    /// microseconds, without reading each value as text.
    pub time_kernel_batches: u64,
    /// JSON reader calls that took the document another call had parsed,
    /// without parsing it again.
    pub json_documents_reused: u64,
    /// Values a `SUM(DISTINCT)` of a DECIMAL column keyed and added by
    /// their packed units, with no text built.
    pub distinct_units_summed: u64,
    /// Rows a spilled window read back a batch at a time to evaluate its
    /// keys over columns.
    pub window_spill_rows_batched: u64,
    /// Batches whose decimal `+`, `-` and `*` chain was computed on its
    /// operands' scaled units, with no exact fraction built per row.
    pub decimal_unit_batches: u64,
    /// Decimal subtrees an expression took from another one evaluated over
    /// the same batch, without computing them again.
    pub decimal_lanes_shared: u64,
    /// Filter batches whose predicate was answered as packed three-valued
    /// masks, a connective's second side asked only about the rows its
    /// first side left open.
    pub filter_truth_batches: u64,
    /// Rows such a connective decided from its first side alone, without
    /// asking its second side about them.
    pub filter_truth_rows_skipped: u64,
    /// Inner and semi joins whose build side finished empty, so their
    /// probe side was never read.
    pub probes_skipped_empty_build: u64,
    /// Joins that handed their probe scan the build's exact integer keys as
    /// a membership test, so rows no build key matches stay in storage.
    pub probe_memberships: u64,
    /// Items a `GROUP_CONCAT` read to answer its groups and frames.
    pub concat_items_read: u64,
    /// Rows folded to answer the written frames of aggregate window
    /// functions, once for each frame that folded them anew. A moving
    /// variance, which also takes rows out again, is not counted.
    pub window_rows_folded: u64,
    /// Pairs of rows a window compared by its ordering keys to find peers.
    pub window_peers_compared: u64,
}

thread_local! {
    static COUNTERS: Cell<ExecCounters> = const {
        Cell::new(ExecCounters {
            values_materialized: 0,
            rows_projected_scalar: 0,
            temporal_values_evaluated: 0,
            rows_sorted: 0,
            cells_regathered: 0,
            settled_memo_hits: 0,
            settled_delta_merges: 0,
            settled_top_k_hits: 0,
            grouped_spans_folded: 0,
            grouped_spans_reused: 0,
            partial_folds_given_up: 0,
            sort_keys_prepared: 0,
            sort_keys_spelled: 0,
            sort_keys_unprepared: 0,
            dependent_index_builds: 0,
            dependent_index_probes: 0,
            lookup_rows_joined: 0,
            membership_rows_looked_up: 0,
            membership_point_queries: 0,
            probe_rounds_cut: 0,
            row_members_expanded: 0,
            range_windows_in_range: 0,
            range_windows_bounded: 0,
            fused_rounds: 0,
            fused_batches: 0,
            fused_long_rounds: 0,
            projected_batches_on_workers: 0,
            session_texts_read: 0,
            calendar_copies_packed: 0,
            instants_read: 0,
            tuple_keys_spelled: 0,
            membership_probe_builds: 0,
            membership_probes: 0,
            join_pairs_counted: 0,
            counted_join_declined_rows: 0,
            counted_join_sides_handed: 0,
            counted_join_right_rows: 0,
            counted_join_looks_dropped: 0,
            range_join_searches: 0,
            range_join_second_bounds: 0,
            range_join_pairs_tested: 0,
            decimal_masks_packed: 0,
            top_k_batches_passed_over: 0,
            time_kernel_batches: 0,
            json_documents_reused: 0,
            distinct_units_summed: 0,
            window_spill_rows_batched: 0,
            decimal_unit_batches: 0,
            decimal_lanes_shared: 0,
            filter_truth_batches: 0,
            filter_truth_rows_skipped: 0,
            probes_skipped_empty_build: 0,
            probe_memberships: 0,
            concat_items_read: 0,
            window_rows_folded: 0,
            window_peers_compared: 0,
        })
    };
}

/// Adds to this thread's counts.
pub(crate) fn count(update: impl FnOnce(&mut ExecCounters)) {
    COUNTERS.with(|cell| {
        let mut counters = cell.get();
        update(&mut counters);
        cell.set(counters);
    });
}

/// Takes the counts this thread accumulated since the last take.
#[must_use]
pub fn take_exec_counters() -> ExecCounters {
    COUNTERS.with(|cell| cell.replace(ExecCounters::default()))
}
