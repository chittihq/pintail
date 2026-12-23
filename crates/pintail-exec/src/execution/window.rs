//! Window function compilation and evaluation.

use std::cmp::Ordering;
use std::collections::VecDeque;

use crate::RecordBatch;
use crate::batch::ColumnVector;
use crate::collation::Collation;

use pintail_sql::{
    AggregateFunction, BoundColumn, BoundExpr, BoundExprKind, BoundOrderKey, BoundWindow,
    OrderValueKind, WindowFunction,
};
use pintail_types::{DataType, Value};

use super::{
    AggregateState, CompiledAggregate, ExecError, MaterializedRows, MemoryTracker, PullOperator,
    compare_decimal_text, compare_sort_values, estimated_row_payload_bytes,
};
use crate::expression::CompiledExpr;

/// One window computation compiled against its input's column layout.
pub(super) struct CompiledWindow {
    function: CompiledWindowFunction,
    partition: Vec<CompiledExpr>,
    /// Order keys with `(ascending, nulls_first, value kind)`: a DECIMAL
    /// or TIME key travels as text and compares as the value it spells.
    order: Vec<(CompiledExpr, bool, bool, OrderValueKind)>,
    /// Explicit `ROWS`/`RANGE` frame; `None` keeps `MySQL`'s default frame.
    frame: Option<pintail_sql::BoundWindowFrame>,
    high_precision: bool,
    /// The declared type of each of [`Self::key_exprs`], where one is known.
    key_types: Vec<Option<DataType>>,
    /// The collation each partition key, then each order key, compares its
    /// text under: the key's own column's or its written `COLLATE`. `None`
    /// leaves the key on the plan's collation.
    key_collations: Vec<Option<&'static str>>,
}

enum CompiledWindowFunction {
    RowNumber,
    Rank,
    DenseRank,
    /// The aggregate plus its compiled argument; `COUNT(*)` compiles a
    /// constant 1 so every row counts.
    Aggregate(CompiledAggregate, CompiledExpr),
    /// `LAG`/`LEAD` with its compiled value expression; the default is
    /// compiled alongside so the edge substitution is a plain lookup.
    Offset {
        lead: bool,
        offset: u64,
        argument: CompiledExpr,
        default: Option<CompiledExpr>,
    },
    NTile(u64),
    Extreme {
        last: bool,
        nth: u64,
        argument: CompiledExpr,
    },
}

impl CompiledWindow {
    pub(super) fn compile(
        window: &BoundWindow,
        columns: &[BoundColumn],
        collation: Collation,
    ) -> Result<Self, ExecError> {
        let mut key_types = window
            .partition_by
            .iter()
            .map(|expr| expr.data_type)
            .chain(window.order_by.iter().map(|key| key.expr.data_type))
            .collect::<Vec<_>>();
        match &window.function {
            WindowFunction::Offset { expr, default, .. } => {
                key_types.push(expr.data_type);
                if let Some(default) = default {
                    key_types.push(default.data_type);
                }
            }
            WindowFunction::Extreme { expr, .. } => key_types.push(expr.data_type),
            WindowFunction::Aggregate(aggregate) => key_types.push(
                aggregate
                    .expr
                    .as_ref()
                    .map_or(Some(DataType::Int64), |expr| expr.data_type),
            ),
            WindowFunction::RowNumber
            | WindowFunction::Rank
            | WindowFunction::DenseRank
            | WindowFunction::NTile(_) => {}
        }
        let function = match &window.function {
            WindowFunction::Offset {
                lead,
                expr,
                offset,
                default,
            } => CompiledWindowFunction::Offset {
                lead: *lead,
                offset: *offset,
                argument: CompiledExpr::compile(expr, columns, collation)?,
                default: default
                    .as_ref()
                    .map(|value| CompiledExpr::compile(value, columns, collation))
                    .transpose()?,
            },
            WindowFunction::NTile(buckets) => CompiledWindowFunction::NTile(*buckets),
            WindowFunction::Extreme { last, nth, expr } => CompiledWindowFunction::Extreme {
                last: *last,
                nth: *nth,
                argument: CompiledExpr::compile(expr, columns, collation)?,
            },
            WindowFunction::RowNumber => CompiledWindowFunction::RowNumber,
            WindowFunction::Rank => CompiledWindowFunction::Rank,
            WindowFunction::DenseRank => CompiledWindowFunction::DenseRank,
            WindowFunction::Aggregate(aggregate) => {
                let argument = match &aggregate.expr {
                    Some(expr) => CompiledExpr::compile(expr, columns, collation)?,
                    None => CompiledExpr::compile(
                        &BoundExpr {
                            kind: BoundExprKind::Literal(Value::Int64(1)),
                            data_type: Some(DataType::Int64),
                            nullable: false,
                        },
                        columns,
                        collation,
                    )?,
                };
                CompiledWindowFunction::Aggregate(
                    CompiledAggregate::compile(aggregate, columns, collation)?,
                    argument,
                )
            }
        };
        Ok(Self {
            function,
            partition: window
                .partition_by
                .iter()
                .map(|expr| CompiledExpr::compile(expr, columns, collation))
                .collect::<Result<Vec<_>, _>>()?,
            order: window
                .order_by
                .iter()
                .map(|key| {
                    Ok::<_, ExecError>((
                        CompiledExpr::compile(&key.expr, columns, collation)?,
                        key.ascending,
                        key.nulls_first,
                        OrderValueKind::from_type(key.expr.data_type),
                    ))
                })
                .collect::<Result<Vec<_>, _>>()?,
            frame: window.frame,
            high_precision: super::session_window_high_precision(),
            key_types,
            key_collations: key_collations(window),
        })
    }

    /// The collation the key at `position` compares under, counting the
    /// partition keys first and the order keys after them.
    fn key_collation(&self, position: usize) -> Option<&'static str> {
        self.key_collations.get(position).copied().flatten()
    }

    /// Whether the input column at `position` is one of this window's
    /// partition keys, as the column itself.
    pub(super) fn partitions_by_column(&self, position: usize) -> bool {
        self.partition
            .iter()
            .any(|expr| expr.column_index() == Some(position))
    }

    /// The expressions each row's keys hold, in the order
    /// [`compute_window_column`] reads them: partition, order, then the
    /// function's arguments.
    fn key_exprs(&self) -> Vec<&CompiledExpr> {
        let mut exprs = self
            .partition
            .iter()
            .chain(self.order.iter().map(|(expr, _, _, _)| expr))
            .collect::<Vec<_>>();
        match &self.function {
            CompiledWindowFunction::Aggregate(_, argument)
            | CompiledWindowFunction::Extreme { argument, .. } => exprs.push(argument),
            CompiledWindowFunction::Offset {
                argument, default, ..
            } => {
                exprs.push(argument);
                exprs.extend(default);
            }
            CompiledWindowFunction::RowNumber
            | CompiledWindowFunction::Rank
            | CompiledWindowFunction::DenseRank
            | CompiledWindowFunction::NTile(_) => {}
        }
        exprs
    }

    /// The sort keys ordering this window's rows: its partition keys, then
    /// its order keys, by their positions among [`Self::key_exprs`].
    fn sort_keys(&self) -> Vec<BoundOrderKey> {
        self.sort_keys_from(0)
    }

    /// [`Self::sort_keys`] for rows that hold the keys from column `start`.
    fn sort_keys_from(&self, start: usize) -> Vec<BoundOrderKey> {
        let partition = self.partition.len();
        (0..partition)
            .map(|index| plain_order_key(start + index, self.key_collation(index)))
            .chain(self.order.iter().enumerate().map(
                |(index, (_, ascending, nulls_first, decimal))| {
                    window_order_key(
                        start + partition + index,
                        *ascending,
                        *nulls_first,
                        *decimal,
                        self.key_collation(partition + index),
                    )
                },
            ))
            .collect()
    }
}

/// Keeps small inputs on the memory path and stages larger inputs for one
/// partition at a time. An ordinal survives every sort so independent windows
/// append their values to the same input row and preserve encounter-order ties.
pub(super) fn build_window(
    input: &mut PullOperator,
    windows: &[CompiledWindow],
    column_types: &[DataType],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<super::SortedRows, ExecError> {
    let input_types = &column_types[..column_types.len() - windows.len()];
    let mut pending = match over_batches(input, windows, column_types, memory, collation)? {
        Ok(answered) => return Ok(answered),
        Err(pending) => pending.into_iter(),
    };
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut reserved = 0;
    let mut writer = None;
    let mut ordinal = 0_u64;
    while let Some(batch) = match pending.next() {
        Some(batch) => Some(batch),
        None => input.next_batch(memory)?,
    } {
        for row in batch.selection().selected_rows() {
            let values = super::batch_row(&batch, row)?;
            let bytes = estimated_row_payload_bytes(&values);
            if writer.is_none() && reserved + bytes > memory.limit() / 8 {
                let mut run = window_writer(memory)?;
                for (index, mut buffered) in rows.drain(..).enumerate() {
                    buffered.push(Value::UInt64(index as u64));
                    write_window_row(&mut run, &buffered)?;
                }
                rows = Vec::new();
                memory.release(reserved);
                reserved = 0;
                writer = Some(run);
            }
            if let Some(run) = &mut writer {
                let mut values = values;
                values.push(Value::UInt64(ordinal));
                memory.ensure_transient(
                    batch.estimated_bytes() + estimated_row_payload_bytes(&values),
                )?;
                write_window_row(run, &values)?;
            } else {
                reserved += super::reserve_vec_elements(&mut rows, 1, 0, memory)?;
                memory.reserve(bytes)?;
                reserved += bytes;
                rows.push(values);
            }
            ordinal += 1;
        }
    }
    let writer = if let Some(writer) = writer {
        writer
    } else {
        let mut source = PullOperator::Rows {
            rows,
            cursor: 0,
            column_types: input_types.to_vec(),
        };
        let before = memory.used();
        match build_memory_window(&mut source, windows, memory, collation) {
            Ok(output) => {
                drop(source);
                memory.release(reserved);
                return Ok(super::SortedRows::Memory(output));
            }
            Err(ExecError::MemoryLimitExceeded { .. }) => {
                // Frame values can grow far beyond their input. The raw
                // rows remain replayable if the memory attempt fails.
                memory.release(memory.used().saturating_sub(before));
                let PullOperator::Rows { rows, .. } = source else {
                    unreachable!()
                };
                let mut writer = window_writer(memory)?;
                for (index, mut row) in rows.into_iter().enumerate() {
                    row.push(Value::UInt64(index as u64));
                    write_window_row(&mut writer, &row)?;
                }
                memory.release(reserved);
                writer
            }
            Err(error) => return Err(error),
        }
    };
    let mut run = writer.finish().map_err(window_io)?;
    for (index, window) in windows.iter().enumerate() {
        run = evaluate_spilled_window(
            run,
            window,
            input_types,
            input_types.len() + index,
            memory,
            collation,
        )?;
    }
    let width = column_types.len();
    let keys = vec![plain_order_key(width, None)];
    let mut sorter = WindowSorter::new(keys, collation);
    let mut reader = run.open().map_err(window_io)?;
    while let Some(payload) = reader.next().map_err(window_io)? {
        sorter.push(
            crate::spill::Decoder::new(payload)
                .values()
                .map_err(ExecError::Source)?,
            memory,
        )?;
    }
    sorter
        .finish(Some(width), memory)
        .map(super::SortedRows::Spilled)
}

/// The windows answered over the input's own batches, when the input ends
/// within the memory path's share of the ceiling and every key column
/// builds; otherwise `Err` with the batches read so far, which the row
/// path continues from.
fn over_batches(
    input: &mut PullOperator,
    windows: &[CompiledWindow],
    column_types: &[DataType],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<Result<super::SortedRows, Vec<RecordBatch>>, ExecError> {
    let mut kept = Vec::new();
    let mut kept_bytes = 0_usize;
    while let Some(batch) = input.next_batch(memory)? {
        let bytes = batch.estimated_bytes();
        if kept_bytes.saturating_add(bytes) > memory.limit() / 8 || memory.reserve(bytes).is_err() {
            memory.release(kept_bytes);
            kept.push(batch);
            return Ok(Err(kept));
        }
        kept_bytes += bytes;
        kept.push(batch);
    }
    let before = memory.used();
    match columnar_window(&kept, windows, column_types, memory, collation) {
        Ok(Some(batches)) => Ok(Ok(super::SortedRows::Batches { batches, next: 0 })),
        // Keys the columnar path declined, or frames that outgrew the
        // ceiling: the rows go the row path's way.
        Ok(None) | Err(ExecError::MemoryLimitExceeded { .. }) => {
            memory.release(
                memory
                    .used()
                    .saturating_sub(before)
                    .saturating_add(kept_bytes),
            );
            Ok(Err(kept))
        }
        Err(error) => Err(error),
    }
}

/// The memory path over the input's own batches. Each window's keys are
/// evaluated a column at a time, the rows are ordered by the columnar
/// sort's packed keys - the row sort's exact order, ties in arrival order,
/// as the row path orders them - and each window's values join the batches
/// as a trailing column. The row path copied every input cell into a row
/// and ordered the rows by comparing values. `None` when a key column
/// cannot be built from the values its expression gives; the row path
/// answers then.
fn columnar_window(
    batches: &[RecordBatch],
    windows: &[CompiledWindow],
    column_types: &[DataType],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<Option<VecDeque<RecordBatch>>, ExecError> {
    let input_width = column_types.len() - windows.len();
    // Each batch's selected rows take consecutive indexes, in arrival order.
    let mut offsets = Vec::with_capacity(batches.len());
    let mut row_count = 0_usize;
    for batch in batches {
        offsets.push(row_count);
        row_count += batch.visible_row_count();
    }
    let mut results = Vec::with_capacity(windows.len());
    let mut results_bytes = 0_usize;
    for window in windows {
        let held = memory.used();
        let mut key_batches = Vec::with_capacity(batches.len());
        // One row handle per input row, allocated up front.
        memory.reserve(row_count.saturating_mul(size_of::<Vec<Value>>()))?;
        let mut keys = Vec::with_capacity(row_count);
        for batch in batches {
            let mut columns = Vec::with_capacity(window.key_types.len());
            for (expr, data_type) in window.key_exprs().into_iter().zip(&window.key_types) {
                let Some(column) = key_column(expr, *data_type, batch)? else {
                    return Ok(None);
                };
                columns.push(column);
            }
            let mut key_batch = RecordBatch::new(batch.row_count(), columns)?;
            key_batch.set_selection(batch.selection().clone())?;
            key_batches.push(key_batch);
        }
        intern_text_partitions(window, &mut key_batches, collation)?;
        for key_batch in &key_batches {
            for row in key_batch.selection().selected_rows() {
                let values = key_batch
                    .columns()
                    .iter()
                    .map(|column| {
                        column.value_owned(row).ok_or(ExecError::InvalidBatch(
                            "window row is outside an input column",
                        ))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                memory.reserve(estimated_row_payload_bytes(&values))?;
                keys.push(values);
            }
            // Charged after the rows are read: reading a typed column by row
            // materializes its values, which the batch then holds as well.
            memory.reserve(key_batch.estimated_bytes())?;
        }
        let order = match small_partition_order(window, &keys, memory, collation)? {
            Some(order) => {
                drop(key_batches);
                order
            }
            None => columnar_order(window, key_batches, &offsets, memory, collation)?,
        };
        let result = compute_window_column(window, &keys, row_count, &order, memory, collation)?;
        // The computed column is held, beside the keys at first, until every
        // output batch has copied its share out of it.
        let bytes = result
            .capacity()
            .saturating_mul(size_of::<Value>())
            .saturating_add(result.iter().map(Value::heap_bytes).sum::<usize>());
        memory.reserve(bytes)?;
        results.push(result);
        results_bytes = results_bytes.saturating_add(bytes);
        drop(keys);
        memory.release(memory.used().saturating_sub(held).saturating_sub(bytes));
    }
    let mut output = VecDeque::with_capacity(batches.len());
    for (batch, offset) in batches.iter().zip(offsets) {
        let mut columns = batch.columns().to_vec();
        for (index, result) in results.iter().enumerate() {
            let data_type = column_types[input_width + index];
            if hands_out_whole_totals(&windows[index])
                && matches!(data_type, DataType::Decimal { scale: 0, .. })
            {
                memory.reserve(batch.row_count().saturating_mul(size_of::<i128>()))?;
                columns.push(whole_total_column(data_type, batch, result, offset)?);
                continue;
            }
            let mut values = vec![Value::Null; batch.row_count()];
            for (position, row) in batch.selection().selected_rows().enumerate() {
                values[row] = result[offset + position].clone();
            }
            memory.reserve(estimated_row_payload_bytes(&values))?;
            columns.push(ColumnVector::new(
                column_types[input_width + index],
                values,
            )?);
        }
        let mut answered = RecordBatch::new(batch.row_count(), columns)?;
        answered.set_selection(batch.selection().clone())?;
        output.push_back(answered);
    }
    drop(results);
    memory.release(results_bytes);
    Ok(Some(output))
}

/// Replaces each text partition key column with a number per distinct
/// value under `collation`, NULL staying NULL.
///
/// A window only needs rows of one partition to be adjacent and its values
/// go back to the rows in arrival order, so which partition comes first is
/// never seen. Ordering partitions by their text built a collation sort key
/// per row and compared the texts again at every partition boundary; a
/// number per distinct value sorts and compares as an integer. Two texts
/// share a number exactly when the collation holds them equal: by their
/// printable-ASCII ranks where the collation has them and every value is
/// printable ASCII, by their collation sort keys otherwise. A column that
/// is not plain text is left as it is.
fn intern_text_partitions(
    window: &CompiledWindow,
    key_batches: &mut [RecordBatch],
    collation: Collation,
) -> Result<(), ExecError> {
    use crate::batch::Cell;
    let fallback = collation;
    for position in 0..window.partition.len() {
        let collation = window
            .key_collation(position)
            .and_then(Collation::from_mysql_name)
            .unwrap_or(fallback);
        if !key_batches.iter().all(|batch| {
            batch
                .column(position)
                .is_some_and(|column| column.data_type() == DataType::Utf8)
        }) {
            continue;
        }
        // The cell's text, `None` for NULL; `Err` for a cell that is not
        // plain text.
        let text_of = |cell: Cell<'_>| -> Result<Option<Vec<u8>>, ()> {
            match cell {
                Cell::Null | Cell::Value(Value::Null) => Ok(None),
                Cell::Text(text) => Ok(Some(text.to_vec())),
                Cell::Value(Value::Utf8(text)) => Ok(Some(text.as_bytes().to_vec())),
                _ => Err(()),
            }
        };
        // The rank form holds only when every value is printable ASCII: a
        // text outside it can equal one inside it (an accented letter and
        // its base), and the two forms' keys are not comparable.
        let ranks = super::ungrouped_fold::printable_ascii_ranks(collation).filter(|_| {
            key_batches.iter().all(|batch| {
                let column = &batch.columns()[position];
                batch.selection().selected_rows().all(|row| {
                    column.with_cell(row, |cell| match cell {
                        Cell::Text(text) => text.iter().all(|byte| (0x20..0x7f).contains(byte)),
                        Cell::Value(Value::Utf8(text)) => {
                            text.bytes().all(|byte| (0x20..0x7f).contains(&byte))
                        }
                        _ => true,
                    })
                })
            })
        });
        let mut ids: std::collections::HashMap<Vec<u8>, u64> = std::collections::HashMap::new();
        let mut replaced = Vec::with_capacity(key_batches.len());
        let mut declined = false;
        'batches: for batch in key_batches.iter() {
            let column = &batch.columns()[position];
            let mut values = vec![Value::Null; batch.row_count()];
            for row in batch.selection().selected_rows() {
                let Ok(text) = column.with_cell(row, text_of) else {
                    declined = true;
                    break 'batches;
                };
                let Some(mut key) = text else {
                    continue;
                };
                if let Some(ranks) = ranks {
                    for byte in &mut key {
                        *byte = ranks[usize::from(*byte)];
                    }
                } else {
                    let Ok(text) = std::str::from_utf8(&key) else {
                        return Err(ExecError::InvalidBatch("window key text is not UTF-8"));
                    };
                    key = super::join::collation_sort_key(text, collation);
                }
                let next = ids.len() as u64;
                values[row] = Value::UInt64(*ids.entry(key).or_insert(next));
            }
            replaced.push(values);
        }
        if declined {
            continue;
        }
        for (batch, values) in key_batches.iter_mut().zip(replaced) {
            let mut columns = batch.columns().to_vec();
            columns[position] = ColumnVector::new(DataType::UInt64, values)?;
            let mut interned = RecordBatch::new(batch.row_count(), columns)?;
            interned.set_selection(batch.selection().clone())?;
            *batch = interned;
        }
    }
    Ok(())
}

/// Rows per partition, on average, up to which a window's rows are ordered
/// partition by partition rather than by one sort over every key.
const SMALL_PARTITION_ROWS: usize = 8;

/// The window's rows in (partition, order) order when it partitions by one
/// integer key (a text key arrives here as its interned number) into many
/// small partitions: the rows are grouped by that key, in arrival order,
/// and each partition of more than one row is then ordered by the window's
/// order keys with the row sort's own comparison, ties in arrival order.
///
/// One sort over every key builds a packed key per row from every order
/// column, a collation key for each text one among them, though a
/// partition of one row never compares anything and a partition of two
/// compares once. `None` when the window has no single integer partition
/// key or its partitions are large, where the one sort is the faster.
fn small_partition_order(
    window: &CompiledWindow,
    keys: &[Vec<Value>],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<Option<Vec<usize>>, ExecError> {
    if window.partition.len() != 1 || keys.is_empty() {
        return Ok(None);
    }
    memory.reserve(
        keys.len()
            .saturating_mul(size_of::<usize>() + size_of::<(u8, u64)>()),
    )?;
    // NULL is a partition of its own; a signed and an unsigned value that
    // are the same number are the same partition.
    let mut partitions = Vec::with_capacity(keys.len());
    for row in keys {
        partitions.push(match row.first() {
            Some(Value::Null) => (0_u8, 0_u64),
            Some(Value::UInt64(value)) => (2, *value),
            Some(Value::Int64(value)) => (if *value < 0 { 1 } else { 2 }, value.cast_unsigned()),
            _ => return Ok(None),
        });
    }
    let mut order = (0..keys.len()).collect::<Vec<_>>();
    order.sort_by_key(|row| partitions[*row]);
    let count = 1 + order
        .windows(2)
        .filter(|pair| partitions[pair[0]] != partitions[pair[1]])
        .count();
    if keys.len() / count > SMALL_PARTITION_ROWS {
        return Ok(None);
    }
    let order_key =
        |ascending: bool, nulls_first: bool, value_kind: OrderValueKind, position: usize| {
            window_order_key(
                0,
                ascending,
                nulls_first,
                value_kind,
                window.key_collation(position),
            )
        };
    let compare_rows = |left: &usize, right: &usize| {
        for (position, (_, ascending, nulls_first, decimal)) in window.order.iter().enumerate() {
            let ordering = compare_sort_values(
                &keys[*left][1 + position],
                &keys[*right][1 + position],
                order_key(*ascending, *nulls_first, *decimal, 1 + position),
                collation,
            );
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        Ordering::Equal
    };
    let mut start = 0;
    while start < order.len() {
        let mut end = start + 1;
        while end < order.len() && partitions[order[end]] == partitions[order[start]] {
            end += 1;
        }
        if end - start > 1 && !window.order.is_empty() {
            order[start..end].sort_by(compare_rows);
        }
        start = end;
    }
    Ok(Some(order))
}

/// One window key over `batch` as a column: from the batch kernels where
/// they answer, else row by row over the selected rows. `None` when the
/// values do not fit the key's declared type.
fn key_column(
    expr: &CompiledExpr,
    data_type: Option<DataType>,
    batch: &RecordBatch,
) -> Result<Option<ColumnVector>, ExecError> {
    if let Some(column) = expr.evaluate_column(batch, None) {
        return Ok(Some(column));
    }
    let values = (0..batch.row_count())
        .map(|row| {
            if batch.selection().is_selected(row) {
                expr.evaluate(batch, row)
            } else {
                Ok(Value::Null)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let data_type = data_type
        .or_else(|| values.iter().find_map(Value::data_type))
        .unwrap_or(DataType::Utf8);
    Ok(ColumnVector::new(data_type, values).ok())
}

/// The window's rows in (partition, order) order, as indexes of the rows
/// `offsets` number: the columnar sort over the key batches, whose stable
/// order keeps rows with equal keys in the order they arrived.
fn columnar_order(
    window: &CompiledWindow,
    key_batches: Vec<RecordBatch>,
    offsets: &[usize],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<Vec<usize>, ExecError> {
    // Each row's index among its batch's selected rows.
    let positions = key_batches
        .iter()
        .map(|batch| {
            let mut positions = vec![0_usize; batch.row_count()];
            for (position, row) in batch.selection().selected_rows().enumerate() {
                positions[row] = position;
            }
            positions
        })
        .collect::<Vec<_>>();
    let rows = key_batches
        .iter()
        .map(RecordBatch::visible_row_count)
        .sum::<usize>();
    memory.reserve(rows.saturating_mul(size_of::<usize>() + size_of::<(u32, u32)>()))?;
    Ok(super::columnar_sort::ColumnarSorted::new(
        key_batches,
        &window.sort_keys(),
        None,
        collation,
        None,
        memory,
    )?
    .into_order()
    .into_iter()
    .map(|(batch, row)| offsets[batch as usize] + positions[batch as usize][row as usize])
    .collect())
}

// Result::map_err passes ownership of its error to this adapter.
#[allow(clippy::needless_pass_by_value)]
fn window_io(error: std::io::Error) -> ExecError {
    ExecError::Source(format!("window spill: {error}"))
}

fn window_writer(memory: &MemoryTracker) -> Result<crate::spill::RunWriter, ExecError> {
    crate::spill::RunWriter::create("pintail-window-", memory.spill()).map_err(window_io)
}

fn write_window_row(writer: &mut crate::spill::RunWriter, row: &[Value]) -> Result<(), ExecError> {
    let mut encoder = crate::spill::Encoder::new();
    encoder.values(row);
    writer.write(&encoder.finish()).map_err(window_io)
}

/// The collation each of a window's partition keys, then each of its order
/// keys, compares text under. JSON keys order by the JSON ladder instead.
fn key_collations(window: &BoundWindow) -> Vec<Option<&'static str>> {
    window
        .partition_by
        .iter()
        .chain(window.order_by.iter().map(|key| &key.expr))
        .map(|expr| {
            (expr.data_type != Some(DataType::Json))
                .then(|| expr.text_collation())
                .flatten()
        })
        .collect()
}

/// An ascending, NULLs-first key over a value that compares as it is: a
/// partition key, or the position that keeps a sort stable.
fn plain_order_key(index: usize, collation: Option<&'static str>) -> BoundOrderKey {
    window_order_key(index, true, true, OrderValueKind::Ordinary, collation)
}

fn window_order_key(
    index: usize,
    ascending: bool,
    nulls_first: bool,
    value_kind: OrderValueKind,
    collation: Option<&'static str>,
) -> BoundOrderKey {
    BoundOrderKey {
        value_kind,
        index,
        ascending,
        nulls_first,
        collation,
    }
}

struct WindowSorter {
    rows: Vec<Vec<Value>>,
    runs: Vec<crate::spill::ClosedRun>,
    reserved: usize,
    keys: Vec<BoundOrderKey>,
    collation: Collation,
}

impl WindowSorter {
    fn new(keys: Vec<BoundOrderKey>, collation: Collation) -> Self {
        Self {
            rows: Vec::new(),
            runs: Vec::new(),
            reserved: 0,
            keys,
            collation,
        }
    }

    fn flush(&mut self, memory: &MemoryTracker) -> Result<(), ExecError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        self.rows.sort_by(|left, right| {
            super::sort::compare_sort_rows(left, right, &self.keys, self.collation)
        });
        self.runs
            .push(super::sort::write_sorted_run(&self.rows, memory)?);
        self.rows = Vec::new();
        memory.release(self.reserved);
        self.reserved = 0;
        Ok(())
    }

    fn push(&mut self, row: Vec<Value>, memory: &MemoryTracker) -> Result<(), ExecError> {
        let bytes = estimated_row_payload_bytes(&row);
        if self.reserved + bytes > memory.limit() / 8 {
            self.flush(memory)?;
        }
        self.reserved += super::reserve_vec_elements(&mut self.rows, 1, 0, memory)?;
        memory.reserve(bytes)?;
        self.reserved += bytes;
        self.rows.push(row);
        Ok(())
    }

    fn finish(
        mut self,
        trim: Option<usize>,
        memory: &MemoryTracker,
    ) -> Result<super::sort::SpilledMerge, ExecError> {
        self.flush(memory)?;
        super::sort::SpilledMerge::new(self.runs, &[], self.keys, trim, self.collation, memory)
    }
}

/// Rows of a spilled run read back together to evaluate a window's keys.
const SPILLED_KEY_ROWS: usize = 1024;

/// Reads a spilled run back, appends each row's partition keys, order keys
/// and arguments, and hands the rows to the sort that orders them.
///
/// The rows are read `SPILLED_KEY_ROWS` at a time and the expressions are
/// evaluated over one batch of them: a batch built per row was most of what
/// this cost. With `weigh`, a plain text key is replaced by its collation
/// weights, which order and compare equal exactly as the text does under
/// that collation; the sort then compares bytes where it weighed both texts
/// at every comparison. `None`, with `weigh`, when a weighed key column
/// also holds an ENUM value.
#[allow(clippy::too_many_arguments)]
fn stage_spilled_rows(
    run: &crate::spill::ClosedRun,
    window: &CompiledWindow,
    input_types: &[DataType],
    width: usize,
    memory: &MemoryTracker,
    collation: Collation,
    weigh: bool,
) -> Result<Option<WindowSorter>, ExecError> {
    let key_start = width + 1;
    let key_count = window.partition.len() + window.order.len();
    // The collation each key is weighed under, for the keys that are.
    let weighed = (0..key_count)
        .map(|position| {
            let ordinary = position < window.partition.len()
                || window.order[position - window.partition.len()].3 == OrderValueKind::Ordinary;
            (weigh && ordinary && window.key_types.get(position) == Some(&Some(DataType::Utf8)))
                .then(|| {
                    window
                        .key_collation(position)
                        .and_then(Collation::from_mysql_name)
                        .unwrap_or(collation)
                })
        })
        .collect::<Vec<_>>();
    let mut order = window.sort_keys_from(key_start);
    for (key, weighed) in order.iter_mut().zip(&weighed) {
        if weighed.is_some() {
            // Weights compare as bytes.
            key.collation = None;
        }
    }
    order.push(plain_order_key(width, None));
    let mut sorter = WindowSorter::new(order, collation);
    let mut reader = run.open().map_err(window_io)?;
    let mut rows: Vec<Vec<Value>> = Vec::with_capacity(SPILLED_KEY_ROWS);
    loop {
        memory.check_interruption()?;
        rows.clear();
        // Fewer rows at a time under a small ceiling: the rows read back
        // are held twice while their keys are evaluated.
        let mut held = 0_usize;
        while rows.len() < SPILLED_KEY_ROWS
            && held <= memory.limit() / 64
            && let Some(payload) = reader.next().map_err(window_io)?
        {
            let row = crate::spill::Decoder::new(payload)
                .values()
                .map_err(ExecError::Source)?;
            held = held.saturating_add(estimated_row_payload_bytes(&row));
            rows.push(row);
        }
        if rows.is_empty() {
            break;
        }
        let inputs = rows
            .iter()
            .map(|row| row[..input_types.len()].to_vec())
            .collect::<Vec<_>>();
        let batch =
            crate::RecordBatch::new(rows.len(), super::rows_to_columns(&inputs, input_types)?)?;
        drop(inputs);
        memory.ensure_transient(batch.estimated_bytes().saturating_add(held))?;
        crate::counters::count(|counters| {
            counters.window_spill_rows_batched = counters
                .window_spill_rows_batched
                .saturating_add(rows.len() as u64);
        });
        for (index, mut row) in rows.drain(..).enumerate() {
            let keys = window
                .partition
                .iter()
                .chain(window.order.iter().map(|(expr, _, _, _)| expr));
            for (expr, weighed) in keys.zip(&weighed) {
                let value = expr.evaluate(&batch, index)?;
                row.push(match (weighed, value) {
                    (Some(collation), Value::Utf8(text)) => {
                        Value::Binary(super::join::collation_sort_key(&text, *collation))
                    }
                    (None, value) | (Some(_), value @ Value::Null) => value,
                    // Anything else orders against text by rules of its
                    // own.
                    (Some(_), _) => return Ok(None),
                });
            }
            match &window.function {
                CompiledWindowFunction::Aggregate(_, argument)
                | CompiledWindowFunction::Extreme { argument, .. } => {
                    row.push(argument.evaluate(&batch, index)?);
                }
                CompiledWindowFunction::Offset {
                    argument, default, ..
                } => {
                    row.push(argument.evaluate(&batch, index)?);
                    if let Some(default) = default {
                        row.push(default.evaluate(&batch, index)?);
                    }
                }
                _ => {}
            }
            memory.ensure_transient(estimated_row_payload_bytes(&row))?;
            sorter.push(row, memory)?;
        }
    }
    Ok(Some(sorter))
}

fn evaluate_spilled_window(
    run: crate::spill::ClosedRun,
    window: &CompiledWindow,
    input_types: &[DataType],
    width: usize,
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<crate::spill::ClosedRun, ExecError> {
    let key_start = width + 1;
    // Text keys go into the sort as their collation weights, built once a
    // row. A key column that turns out to hold ENUM values beside plain
    // text is the one case weights cannot stand in for - an ENUM orders
    // against text by its label - and the run is then staged again with
    // the values as they are.
    let sorter =
        match stage_spilled_rows(&run, window, input_types, width, memory, collation, true)? {
            Some(sorter) => sorter,
            None => stage_spilled_rows(&run, window, input_types, width, memory, collation, false)?
                .ok_or(ExecError::InvalidPhysicalPlan(
                    "a spilled window staged without weights declined",
                ))?,
        };
    drop(run);
    let mut merged = sorter.finish(None, memory)?;
    let mut writer = window_writer(memory)?;
    let mut partition: Vec<Vec<Value>> = Vec::new();
    let mut reserved = 0;
    while let Some(row) = merged.next_row()? {
        let same = partition.first().is_none_or(|first| {
            (0..window.partition.len()).all(|index| {
                compare_sort_values(
                    &first[key_start + index],
                    &row[key_start + index],
                    plain_order_key(0, window.key_collation(index)),
                    collation,
                )
                .is_eq()
            })
        });
        if !same {
            finish_window_partition(
                &mut partition,
                window,
                key_start,
                &mut writer,
                memory,
                collation,
            )?;
            partition = Vec::new();
            memory.release(reserved);
            reserved = 0;
        }
        let bytes = estimated_row_payload_bytes(&row);
        reserved += super::reserve_vec_elements(&mut partition, 1, 0, memory)?;
        memory.reserve(bytes)?;
        reserved += bytes;
        partition.push(row);
    }
    finish_window_partition(
        &mut partition,
        window,
        key_start,
        &mut writer,
        memory,
        collation,
    )?;
    memory.release(reserved);
    writer.finish().map_err(window_io)
}

fn finish_window_partition(
    rows: &mut Vec<Vec<Value>>,
    window: &CompiledWindow,
    key_start: usize,
    writer: &mut crate::spill::RunWriter,
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<(), ExecError> {
    if rows.is_empty() {
        return Ok(());
    }
    let before = memory.used();
    let key_bytes = rows
        .iter()
        .map(|row| estimated_row_payload_bytes(&row[key_start..]))
        .sum::<usize>();
    memory.reserve(key_bytes.saturating_add(rows.len().saturating_mul(size_of::<Vec<Value>>())))?;
    let keys = rows
        .iter()
        .map(|row| row[key_start..].to_vec())
        .collect::<Vec<_>>();
    memory.reserve(rows.len() * size_of::<Value>())?;
    let order = window_order(window, &keys, memory, collation)?;
    let mut results = compute_window_column(window, &keys, rows.len(), &order, memory, collation)?;
    spell_whole_totals(window, &mut results);
    for (mut row, value) in rows.drain(..).zip(results) {
        row.truncate(key_start);
        let ordinal = row.pop().expect("window ordinal");
        row.push(value);
        row.push(ordinal);
        memory.ensure_transient(estimated_row_payload_bytes(&row))?;
        write_window_row(writer, &row)?;
    }
    memory.release(memory.used().saturating_sub(before));
    Ok(())
}

/// Materializes the input, computes every window over its partitions, and
/// returns rows with the window results appended as trailing columns.
fn build_memory_window(
    input: &mut PullOperator,
    windows: &[CompiledWindow],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<MaterializedRows, ExecError> {
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut keys: Vec<Vec<Vec<Value>>> = windows.iter().map(|_| Vec::new()).collect();
    while let Some(batch) = input.next_batch(memory)? {
        let batch_bytes = batch.estimated_bytes();
        for row in batch.selection().selected_rows() {
            memory.ensure_transient(batch_bytes)?;
            let values = batch
                .columns()
                .iter()
                .map(|column| {
                    column.value(row).cloned().ok_or(ExecError::InvalidBatch(
                        "window row is outside an input column",
                    ))
                })
                .collect::<Result<Vec<_>, _>>()?;
            memory.reserve(estimated_row_payload_bytes(&values))?;
            for (index, window) in windows.iter().enumerate() {
                let mut row_keys =
                    Vec::with_capacity(window.partition.len() + window.order.len() + 1);
                for expr in &window.partition {
                    row_keys.push(expr.evaluate(&batch, row)?);
                }
                for (expr, _, _, _) in &window.order {
                    row_keys.push(expr.evaluate(&batch, row)?);
                }
                match &window.function {
                    CompiledWindowFunction::Aggregate(_, argument)
                    | CompiledWindowFunction::Extreme { argument, .. } => {
                        row_keys.push(argument.evaluate(&batch, row)?);
                    }
                    // LAG/LEAD carry the value and, when present, the edge
                    // default, so both are read positionally later.
                    CompiledWindowFunction::Offset {
                        argument, default, ..
                    } => {
                        row_keys.push(argument.evaluate(&batch, row)?);
                        if let Some(default) = default {
                            row_keys.push(default.evaluate(&batch, row)?);
                        }
                    }
                    CompiledWindowFunction::RowNumber
                    | CompiledWindowFunction::Rank
                    | CompiledWindowFunction::DenseRank
                    | CompiledWindowFunction::NTile(_) => {}
                }
                memory.reserve(estimated_row_payload_bytes(&row_keys))?;
                keys[index].push(row_keys);
            }
            rows.push(values);
        }
    }
    let row_count = rows.len();
    for (index, window) in windows.iter().enumerate() {
        let order = window_order(window, &keys[index], memory, collation)?;
        let mut result =
            compute_window_column(window, &keys[index], row_count, &order, memory, collation)?;
        spell_whole_totals(window, &mut result);
        for (row, value) in rows.iter_mut().zip(&result) {
            memory.reserve(value.heap_bytes().saturating_add(size_of::<Value>()))?;
            row.push(value.clone());
        }
    }
    Ok(MaterializedRows {
        rows,
        position: 0,
        spilled: None,
        ready: None,
    })
}

enum NumericRangeTarget {
    NegativeInfinity,
    ExactDecimal { units: i128, scale: u8 },
    Value(Value),
    PositiveInfinity,
}

#[allow(clippy::cast_precision_loss)] // Float ordering keys are approximate by definition.
fn numeric_range_target(
    current: &Value,
    offset_units: i128,
    offset_scale: u8,
    add: bool,
    decimal: bool,
) -> Result<NumericRangeTarget, ExecError> {
    let overflow = || {
        if add {
            NumericRangeTarget::PositiveInfinity
        } else {
            NumericRangeTarget::NegativeInfinity
        }
    };
    let target = match current {
        Value::Int64(value) => 10_i128
            .checked_pow(u32::from(offset_scale))
            .and_then(|factor| i128::from(*value).checked_mul(factor))
            .and_then(|value| {
                if add {
                    value.checked_add(offset_units)
                } else {
                    value.checked_sub(offset_units)
                }
            })
            .map_or_else(overflow, |units| NumericRangeTarget::ExactDecimal {
                units,
                scale: offset_scale,
            }),
        Value::UInt64(value) => 10_i128
            .checked_pow(u32::from(offset_scale))
            .and_then(|factor| i128::from(*value).checked_mul(factor))
            .and_then(|value| {
                if add {
                    value.checked_add(offset_units)
                } else {
                    value.checked_sub(offset_units)
                }
            })
            .map_or_else(overflow, |units| NumericRangeTarget::ExactDecimal {
                units,
                scale: offset_scale,
            }),
        Value::Float64(value) => {
            let offset = offset_units as f64 / 10_f64.powi(i32::from(offset_scale));
            let value = if add {
                value.get() + offset
            } else {
                value.get() - offset
            };
            if value.is_finite() {
                NumericRangeTarget::Value(Value::float64(value))
            } else {
                overflow()
            }
        }
        value if decimal && value.text().is_some() => {
            let text = value.text().expect("guarded text");
            let current_scale = text
                .split_once('.')
                .map_or(0, |(_, fraction)| fraction.len());
            let current_scale =
                u8::try_from(current_scale).map_err(|_| ExecError::NumericOverflow)?;
            let scale = current_scale.max(offset_scale);
            let units = pintail_types::parse_decimal_scaled(text, current_scale)
                .ok_or(ExecError::InvalidExpressionType)?;
            let rescale = |units: i128, from: u8| {
                10_i128
                    .checked_pow(u32::from(scale - from))
                    .and_then(|factor| units.checked_mul(factor))
            };
            let offset = rescale(units, current_scale)
                .zip(rescale(offset_units, offset_scale))
                .and_then(|(units, offset)| {
                    if add {
                        units.checked_add(offset)
                    } else {
                        units.checked_sub(offset)
                    }
                });
            offset.map_or_else(overflow, |units| NumericRangeTarget::ExactDecimal {
                units,
                scale,
            })
        }
        _ => return Err(ExecError::InvalidExpressionType),
    };
    Ok(target)
}

// The frame a RANGE bound resolves to depends on the window, the sorted keys,
// the row it is measured from, the offset, its direction, and how text compares.
// Bundling them into a struct would move the same values behind one more name.
#[allow(clippy::too_many_arguments)]
fn numeric_range_bound(
    window: &CompiledWindow,
    keys: &[Vec<Value>],
    partition: &[usize],
    current: usize,
    offset: (i128, u8),
    preceding: bool,
    upper: bool,
    collation: Collation,
) -> Result<usize, ExecError> {
    let Some((_, ascending, _, decimal)) = window.order.first() else {
        return Err(ExecError::InvalidExpressionType);
    };
    let key_position = window.partition.len();
    let current_value = &keys[partition[current]][key_position];
    let target = numeric_range_target(
        current_value,
        offset.0,
        offset.1,
        if *ascending { !preceding } else { preceding },
        *decimal == OrderValueKind::Decimal,
    )?;
    range_bound_for_target(window, keys, partition, &target, upper, collation)
}

// The frame a RANGE bound resolves to depends on the window, the sorted keys,
// the row it is measured from, the offset, its direction, and how text compares.
// Bundling them into a struct would move the same values behind one more name.
#[allow(clippy::too_many_arguments)]
fn temporal_range_bound(
    window: &CompiledWindow,
    keys: &[Vec<Value>],
    partition: &[usize],
    current: usize,
    interval: (u64, pintail_sql::IntervalUnit),
    preceding: bool,
    upper: bool,
    collation: Collation,
) -> Result<usize, ExecError> {
    let Some((_, ascending, _, value_kind)) = window.order.first() else {
        return Err(ExecError::InvalidExpressionType);
    };
    let key_position = window.partition.len();
    let current_value = &keys[partition[current]][key_position];
    let later = if *ascending { !preceding } else { preceding };
    let target = if *value_kind == OrderValueKind::Time {
        shift_time_value(current_value, interval.0, interval.1, later)?
    } else {
        NumericRangeTarget::Value(crate::expression::shift_temporal_value(
            current_value,
            interval.0,
            interval.1,
            later,
        )?)
    };
    range_bound_for_target(window, keys, partition, &target, upper, collation)
}

/// The largest TIME, in microseconds.
const MAX_TIME_MICROS: i64 = (838 * 3_600 + 59 * 60 + 59) * 1_000_000;

/// A TIME key moved by a clock interval, in microseconds; `None` for an
/// interval of another unit or a key that is no TIME.
fn shifted_time_micros(
    value: &Value,
    amount: u64,
    unit: pintail_sql::IntervalUnit,
    later: bool,
) -> Option<i64> {
    let micros = pintail_types::parse_time_micros(value.text()?)?;
    let seconds: i64 = match unit {
        pintail_sql::IntervalUnit::Hour => 3_600,
        pintail_sql::IntervalUnit::Minute => 60,
        pintail_sql::IntervalUnit::Second => 1,
        _ => return None,
    };
    let span = i64::try_from(amount)
        .ok()
        .and_then(|amount| amount.checked_mul(seconds))
        .and_then(|span| span.checked_mul(1_000_000))
        .unwrap_or(i64::MAX);
    Some(if later {
        micros.saturating_add(span)
    } else {
        micros.saturating_sub(span)
    })
}

/// The bound a TIME key moved by a clock interval makes, spelled with the
/// fractional digits the key itself carries so it compares against the keys
/// it bounds. A bound past the largest TIME lies beyond every key, which is
/// how `MySQL` measures it; one below the smallest is answered before any
/// bound is searched for (see [`first_time_underflow`]).
fn shift_time_value(
    value: &Value,
    amount: u64,
    unit: pintail_sql::IntervalUnit,
    later: bool,
) -> Result<NumericRangeTarget, ExecError> {
    let shifted =
        shifted_time_micros(value, amount, unit, later).ok_or(ExecError::InvalidDateTime)?;
    if shifted > MAX_TIME_MICROS {
        return Ok(NumericRangeTarget::PositiveInfinity);
    }
    if shifted < -MAX_TIME_MICROS {
        return Ok(NumericRangeTarget::NegativeInfinity);
    }
    let fsp = value
        .text()
        .and_then(|text| text.rsplit_once('.'))
        .map_or(0, |(_, fraction)| {
            u8::try_from(fraction.len().min(6)).unwrap_or(6)
        });
    Ok(NumericRangeTarget::Value(Value::Utf8(
        pintail_types::format_time_micros(shifted, fsp),
    )))
}

/// The first row of a partition whose RANGE frame has a bound below the
/// smallest TIME. `MySQL` computes that bound as it reaches the row, finds
/// no TIME to hold it, and from that row on gives every row of the
/// partition an empty frame; rows it reached earlier keep theirs, and so
/// do rows whose key is NULL. `None`
/// when the frame is not measured in clock intervals over a TIME key or no
/// bound falls that low.
fn first_time_underflow(
    window: &CompiledWindow,
    keys: &[Vec<Value>],
    partition: &[usize],
) -> Option<usize> {
    use pintail_sql::{BoundFrameBound as Edge, BoundFrameOffset as Offset};
    let frame = window.frame.filter(|frame| frame.range)?;
    let (_, ascending, _, value_kind) = window.order.first()?;
    if *value_kind != OrderValueKind::Time {
        return None;
    }
    let earlier = |edge: Edge| match edge {
        Edge::Preceding(Offset::Interval { value, unit }) if *ascending => Some((value, unit)),
        Edge::Following(Offset::Interval { value, unit }) if !*ascending => Some((value, unit)),
        _ => None,
    };
    let bounds = [earlier(frame.start), earlier(frame.end)];
    if bounds.iter().all(Option::is_none) {
        return None;
    }
    let key_position = window.partition.len();
    partition.iter().position(|row| {
        bounds.iter().flatten().any(|(value, unit)| {
            shifted_time_micros(&keys[*row][key_position], *value, *unit, false)
                .is_some_and(|shifted| shifted < -MAX_TIME_MICROS)
        })
    })
}

// The frame a RANGE bound resolves to depends on the window, the sorted keys,
// the row it is measured from, the offset, its direction, and how text compares.
// Bundling them into a struct would move the same values behind one more name.
#[allow(clippy::too_many_arguments)]
fn range_bound_for_target(
    window: &CompiledWindow,
    keys: &[Vec<Value>],
    partition: &[usize],
    target: &NumericRangeTarget,
    upper: bool,
    collation: Collation,
) -> Result<usize, ExecError> {
    let Some((_, ascending, nulls_first, decimal)) = window.order.first() else {
        return Err(ExecError::InvalidExpressionType);
    };
    let key_position = window.partition.len();
    let compare = |candidate: &Value| {
        if matches!(candidate, Value::Null) {
            return if *nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let natural = match &target {
            NumericRangeTarget::NegativeInfinity => Ordering::Greater,
            NumericRangeTarget::PositiveInfinity => Ordering::Less,
            NumericRangeTarget::ExactDecimal { units, scale } => {
                // An integer key compares with the target in units, without
                // rendering either side as text.
                let integer = match candidate {
                    Value::Boolean(value) => Some(i128::from(*value)),
                    Value::Int64(value) => Some(i128::from(*value)),
                    Value::UInt64(value) => Some(i128::from(*value)),
                    _ => None,
                }
                .and_then(|integer| {
                    10_i128
                        .checked_pow(u32::from(*scale))
                        .and_then(|factor| integer.checked_mul(factor))
                });
                let ordering = if let Some(integer) = integer {
                    integer.cmp(units)
                } else {
                    let candidate = match candidate {
                        Value::Boolean(value) => i8::from(*value).to_string(),
                        Value::Int64(value) => value.to_string(),
                        Value::UInt64(value) => value.to_string(),
                        value if *decimal == OrderValueKind::Decimal && value.text().is_some() => {
                            value.text().expect("guarded text").to_owned()
                        }
                        _ => return Ordering::Equal,
                    };
                    compare_decimal_text(
                        &candidate,
                        &pintail_types::format_decimal_scaled(*units, *scale),
                    )
                    .unwrap_or(Ordering::Equal)
                };
                if *ascending {
                    ordering
                } else {
                    ordering.reverse()
                }
            }
            NumericRangeTarget::Value(target) => compare_sort_values(
                candidate,
                target,
                BoundOrderKey {
                    value_kind: *decimal,
                    index: 0,
                    ascending: *ascending,
                    nulls_first: *nulls_first,
                    collation: window.key_collation(key_position),
                },
                collation,
            ),
        };
        match target {
            NumericRangeTarget::Value(_) | NumericRangeTarget::ExactDecimal { .. } => natural,
            _ if *ascending => natural,
            _ => natural.reverse(),
        }
    };
    let mut low = 0;
    let mut high = partition.len();
    while low < high {
        let middle = low + (high - low) / 2;
        let ordering = compare(&keys[partition[middle]][key_position]);
        let before_boundary = if upper {
            ordering != Ordering::Greater
        } else {
            ordering == Ordering::Less
        };
        if before_boundary {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    Ok(low)
}

/// The rows of `keys` in (partition, order) order, rows with equal keys in
/// the order they arrived.
fn window_order(
    window: &CompiledWindow,
    keys: &[Vec<Value>],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<Vec<usize>, ExecError> {
    let partition_len = window.partition.len();
    let order_key =
        |ascending: bool, nulls_first: bool, value_kind: OrderValueKind, position: usize| {
            window_order_key(
                0,
                ascending,
                nulls_first,
                value_kind,
                window.key_collation(position),
            )
        };
    let compare_rows = |left: usize, right: usize| {
        let left_keys = &keys[left];
        let right_keys = &keys[right];
        for position in 0..partition_len {
            let ordering = compare_sort_values(
                &left_keys[position],
                &right_keys[position],
                order_key(true, true, OrderValueKind::Ordinary, position),
                collation,
            );
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        for (position, (_, ascending, nulls_first, decimal)) in window.order.iter().enumerate() {
            let ordering = compare_sort_values(
                &left_keys[partition_len + position],
                &right_keys[partition_len + position],
                order_key(*ascending, *nulls_first, *decimal, partition_len + position),
                collation,
            );
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        Ordering::Equal
    };
    let mut order = (0..keys.len()).collect::<Vec<_>>();
    memory.reserve(keys.len().saturating_mul(size_of::<usize>()))?;
    order.sort_by(|left, right| compare_rows(*left, *right));
    Ok(order)
}

/// Computes one window's value per row, given the rows in (partition,
/// order) order: walks each partition assigning ranks or aggregate frames
/// (whole partition without ORDER BY; running frame including the current
/// row's peers with it — `MySQL`'s default frames).
#[allow(clippy::too_many_lines)]
fn compute_window_column(
    window: &CompiledWindow,
    keys: &[Vec<Value>],
    row_count: usize,
    order: &[usize],
    memory: &MemoryTracker,
    collation: Collation,
) -> Result<Vec<Value>, ExecError> {
    let partition_len = window.partition.len();
    let order_key =
        |ascending: bool, nulls_first: bool, value_kind: OrderValueKind, position: usize| {
            window_order_key(
                0,
                ascending,
                nulls_first,
                value_kind,
                window.key_collation(position),
            )
        };
    let same_partition = |left: usize, right: usize| {
        (0..partition_len).all(|position| {
            compare_sort_values(
                &keys[left][position],
                &keys[right][position],
                order_key(true, true, OrderValueKind::Ordinary, position),
                collation,
            ) == Ordering::Equal
        })
    };
    let peers_compared = std::cell::Cell::new(0_u64);
    let same_peers = |left: usize, right: usize| {
        peers_compared.set(peers_compared.get() + 1);
        window.order.iter().enumerate().all(|(position, key)| {
            compare_sort_values(
                &keys[left][partition_len + position],
                &keys[right][partition_len + position],
                order_key(key.1, key.2, key.3, partition_len + position),
                collation,
            ) == Ordering::Equal
        })
    };

    let mut results = vec![Value::Null; row_count];
    let mut rows_folded = 0;
    let mut start = 0;
    while start < row_count {
        let mut end = start + 1;
        while end < row_count && same_partition(order[start], order[end]) {
            end += 1;
        }
        let partition = &order[start..end];
        // Each row's peer group, found once per partition: a RANGE bound at
        // CURRENT ROW reads it for every row, and walking the group each
        // time made a low-cardinality ordering key quadratic.
        let (peer_firsts, peer_ends) = if window.frame.is_some() {
            peer_groups(partition, &same_peers)
        } else {
            (Vec::new(), Vec::new())
        };
        let peer_bytes = peer_firsts.len().saturating_mul(2 * size_of::<usize>());
        memory.reserve(peer_bytes)?;
        let peer_start = |from: usize| peer_firsts[from];
        let peer_end = |from: usize| peer_ends[from];
        // A RANGE frame's extent follows from the row's ordering value alone,
        // so the rows of one peer group share it. Resolving an offset bound
        // per row repeated two searches for every peer.
        let range_extent =
            std::cell::Cell::new(None::<(usize, pintail_sql::BoundWindowFrame, (usize, usize))>);
        let time_underflow = first_time_underflow(window, keys, partition);
        let frame_extent = |frame: pintail_sql::BoundWindowFrame,
                            index: usize|
         -> Result<(usize, usize), ExecError> {
            use pintail_sql::{BoundFrameBound as Edge, BoundFrameOffset as Offset};

            if frame.range
                && let Some((peer, cached, extent)) = range_extent.get()
                && cached == frame
                && peer == peer_start(index)
            {
                return Ok(extent);
            }
            let len = partition.len();
            let row_offset = |offset: Offset| match offset {
                Offset::Rows(value) => Ok(usize::try_from(value).unwrap_or(usize::MAX)),
                _ => Err(ExecError::InvalidPhysicalPlan(
                    "non-row offset reached a ROWS frame",
                )),
            };
            let range_bound = |offset: Offset, preceding: bool, upper: bool| match offset {
                Offset::Numeric { units, scale } => numeric_range_bound(
                    window,
                    keys,
                    partition,
                    index,
                    (units, scale),
                    preceding,
                    upper,
                    collation,
                ),
                Offset::Interval { value, unit } => temporal_range_bound(
                    window,
                    keys,
                    partition,
                    index,
                    (value, unit),
                    preceding,
                    upper,
                    collation,
                ),
                Offset::Rows(_) => Err(ExecError::InvalidPhysicalPlan(
                    "row offset reached a RANGE frame",
                )),
            };
            let current_is_null = window
                .order
                .first()
                .is_some_and(|_| matches!(keys[partition[index]][partition_len], Value::Null));
            // A NULL key is framed by its peers whatever came before it.
            if !current_is_null && time_underflow.is_some_and(|first| index >= first) {
                return Ok((index, index));
            }
            let start = match frame.start {
                Edge::UnboundedPreceding => 0,
                Edge::Preceding(_) | Edge::Following(_) if frame.range && current_is_null => {
                    peer_start(index)
                }
                Edge::Preceding(offset) if frame.range => range_bound(offset, true, false)?,
                Edge::Following(offset) if frame.range => range_bound(offset, false, false)?,
                Edge::Preceding(offset) => index.saturating_sub(row_offset(offset)?),
                Edge::CurrentRow if frame.range => peer_start(index),
                Edge::CurrentRow => index,
                Edge::Following(offset) => index.saturating_add(row_offset(offset)?).min(len),
                Edge::UnboundedFollowing => len,
            };
            let end = match frame.end {
                Edge::UnboundedPreceding => 0,
                Edge::Preceding(_) | Edge::Following(_) if frame.range && current_is_null => {
                    peer_end(index)
                }
                Edge::Preceding(offset) if frame.range => range_bound(offset, true, true)?,
                Edge::Following(offset) if frame.range => range_bound(offset, false, true)?,
                Edge::Preceding(offset) => index
                    .checked_sub(row_offset(offset)?)
                    .map_or(0, |row| row + 1),
                Edge::CurrentRow if frame.range => peer_end(index),
                Edge::CurrentRow => index + 1,
                Edge::Following(offset) => index
                    .saturating_add(row_offset(offset)?)
                    .saturating_add(1)
                    .min(len),
                Edge::UnboundedFollowing => len,
            };
            // Two bounds on one side written the wrong way round make a
            // frame with no rows in it.
            let end = end.max(start);
            if frame.range {
                range_extent.set(Some((peer_start(index), frame, (start, end))));
            }
            Ok((start, end))
        };
        match &window.function {
            CompiledWindowFunction::RowNumber
            | CompiledWindowFunction::Rank
            | CompiledWindowFunction::DenseRank => {
                let mut rank = 0_u64;
                let mut dense = 0_u64;
                for (position, row) in partition.iter().enumerate() {
                    let number = u64::try_from(position + 1).unwrap_or(u64::MAX);
                    if position == 0 || !same_peers(partition[position - 1], *row) {
                        rank = number;
                        dense += 1;
                    }
                    results[*row] = Value::UInt64(match window.function {
                        CompiledWindowFunction::RowNumber => number,
                        CompiledWindowFunction::Rank => rank,
                        _ => dense,
                    });
                }
            }
            CompiledWindowFunction::Offset {
                lead,
                offset,
                default,
                ..
            } => {
                let value_position = partition_len + window.order.len();
                let offset = usize::try_from(*offset).unwrap_or(usize::MAX);
                for (index, row) in partition.iter().enumerate() {
                    let source = if *lead {
                        index.checked_add(offset)
                    } else {
                        index.checked_sub(offset)
                    };
                    let value = match source.filter(|source| *source < partition.len()) {
                        Some(source) => keys[partition[source]][value_position].clone(),
                        // Past the partition edge MySQL substitutes the
                        // default, evaluated on the current row, and NULL
                        // when none was given.
                        None if default.is_some() => keys[*row][value_position + 1].clone(),
                        None => Value::Null,
                    };
                    memory.reserve(value.heap_bytes())?;
                    results[*row] = value;
                }
            }
            CompiledWindowFunction::NTile(buckets) => {
                // MySQL gives the larger buckets to the earlier positions:
                // the first (len % buckets) buckets take one extra row.
                // More buckets than rows means every row is its own bucket
                // and the rest are empty; capping at the row count keeps
                // NTILE(18446744073709551615) from walking 2^64 of them.
                let buckets = usize::try_from(*buckets)
                    .unwrap_or(usize::MAX)
                    .max(1)
                    .min(partition.len().max(1));
                let base = partition.len() / buckets;
                let wide = partition.len() % buckets;
                let mut assigned = 0;
                for bucket in 0..buckets {
                    let size = base + usize::from(bucket < wide);
                    for row in partition.iter().skip(assigned).take(size) {
                        results[*row] = Value::UInt64(bucket as u64 + 1);
                    }
                    assigned += size;
                }
            }
            CompiledWindowFunction::Extreme { last, nth, .. } => {
                let value_position = partition_len + window.order.len();
                // The framed row counted from the frame's first, from zero.
                let skipped = usize::try_from(*nth - 1).unwrap_or(usize::MAX);
                if let Some(frame) = window.frame {
                    // An explicit frame governs which row is read. Binding a
                    // frame and then ignoring it would answer the default
                    // frame's question under the caller's syntax.
                    for index in 0..partition.len() {
                        let (start, end) = frame_extent(frame, index)?;
                        // An empty frame has no value to read, and neither
                        // has one shorter than the row asked for.
                        let source = if *last {
                            end.checked_sub(1)
                        } else {
                            start.checked_add(skipped)
                        };
                        let value = match source {
                            Some(source) if start <= source && source < end => {
                                keys[partition[source]][value_position].clone()
                            }
                            _ => Value::Null,
                        };
                        memory.reserve(value.heap_bytes())?;
                        results[partition[index]] = value;
                    }
                } else if window.order.is_empty() || (!*last && skipped == 0) {
                    // FIRST_VALUE reads the partition's first row; without
                    // ORDER BY the frame is the whole partition, so
                    // LAST_VALUE reads its last and NTH_VALUE the row it
                    // counts to, when the partition is that long.
                    let source = if *last {
                        partition.last()
                    } else {
                        partition.get(skipped)
                    };
                    let value =
                        source.map_or(Value::Null, |source| keys[*source][value_position].clone());
                    for row in partition {
                        memory.reserve(value.heap_bytes())?;
                        results[*row] = value.clone();
                    }
                } else {
                    // Under MySQL's default frame LAST_VALUE is the last row
                    // of the CURRENT PEER GROUP, not of the partition. This
                    // surprises people, and matching it is the whole point of
                    // pinning it against the oracle. NTH_VALUE reads the
                    // same frame: its row exists once the frame reaches it.
                    let mut group_start = 0;
                    while group_start < partition.len() {
                        let mut group_end = group_start + 1;
                        while group_end < partition.len()
                            && same_peers(partition[group_start], partition[group_end])
                        {
                            group_end += 1;
                        }
                        let source = if *last {
                            Some(group_end - 1)
                        } else {
                            Some(skipped).filter(|source| *source < group_end)
                        };
                        let value = source.map_or(Value::Null, |source| {
                            keys[partition[source]][value_position].clone()
                        });
                        for row in &partition[group_start..group_end] {
                            memory.reserve(value.heap_bytes())?;
                            results[*row] = value.clone();
                        }
                        group_start = group_end;
                    }
                }
            }
            CompiledWindowFunction::Aggregate(aggregate, _) => {
                let argument_position = partition_len + window.order.len();
                if let Some(frame) = window.frame {
                    use pintail_sql::BoundFrameBound as Edge;
                    // A frame anchored at UNBOUNDED PRECEDING accumulates
                    // once across the partition; anything else is a sliding
                    // window recomputed over its own width. MIN/MAX cannot be
                    // un-accumulated, so a bounded start has no cheaper form
                    // without a monotonic deque per aggregate kind.
                    // The incremental path needs the frame end to advance
                    // monotonically, which holds for both ROWS and RANGE when
                    // the start is anchored — peer-group ends are also
                    // non-decreasing across a sorted partition.
                    let running = matches!(frame.start, Edge::UnboundedPreceding);
                    // A frame running to UNBOUNDED FOLLOWING is the mirror
                    // image: its start only moves back as the rows do, so it
                    // folds once from the partition's end, for aggregates
                    // whose answer does not depend on the order rows arrive in.
                    let trailing = !running
                        && matches!(frame.end, Edge::UnboundedFollowing)
                        && order_insensitive(aggregate);
                    let moving = if !window.high_precision
                        && !frame.range
                        && !running
                        && !aggregate.distinct
                    {
                        match aggregate.function {
                            AggregateFunction::Variance { sample } => Some((sample, false)),
                            AggregateFunction::StdDev { sample } => Some((sample, true)),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let mut moments = super::window_moments::MovingMoments::default();
                    let mut state = AggregateState::new(aggregate);
                    let mut accumulated = if trailing { partition.len() } else { 0 };
                    // A row whose frame is the previous row's shares its
                    // value: under RANGE every peer has the same frame.
                    // The previous row's frame and where its value is kept:
                    // a value is cloned only for a row that shares it.
                    let mut previous: Option<(usize, usize, usize)> = None;
                    let indexes: Vec<usize> = if trailing {
                        (0..partition.len()).rev().collect()
                    } else {
                        (0..partition.len()).collect()
                    };
                    for index in indexes {
                        // Under RANGE, CURRENT ROW covers the whole peer
                        // group rather than the single row: the frame is
                        // defined over the ordering key's values, and peers
                        // share one value.
                        let (start, end) = frame_extent(frame, index)?;
                        let value = match previous {
                            Some((first, last, kept)) if (first, last) == (start, end) => {
                                results[kept].clone()
                            }
                            _ if moving.is_some() => {
                                moments.advance(keys, partition, argument_position, start..end)?;
                                let (sample, stddev) = moving.expect("moving moments selected");
                                moments.finish(sample, stddev)
                            }
                            _ if running => {
                                rows_folded += end.saturating_sub(accumulated);
                                while accumulated < end {
                                    state.update(
                                        aggregate,
                                        &keys[partition[accumulated]][argument_position],
                                        memory,
                                    )?;
                                    accumulated += 1;
                                }
                                running_value(&state, memory)?
                            }
                            _ if trailing && start <= accumulated && end == partition.len() => {
                                rows_folded += accumulated - start;
                                while accumulated > start {
                                    accumulated -= 1;
                                    state.update(
                                        aggregate,
                                        &keys[partition[accumulated]][argument_position],
                                        memory,
                                    )?;
                                }
                                running_value(&state, memory)?
                            }
                            _ => {
                                rows_folded += end.saturating_sub(start);
                                let mut framed = AggregateState::new(aggregate);
                                for row in partition.iter().take(end).skip(start) {
                                    framed.update(
                                        aggregate,
                                        &keys[*row][argument_position],
                                        memory,
                                    )?;
                                }
                                finished_value(framed, memory)?
                            }
                        };
                        memory.reserve(value.heap_bytes())?;
                        results[partition[index]] = value;
                        previous = Some((start, end, partition[index]));
                    }
                } else if window.order.is_empty() {
                    // Whole-partition frame.
                    let mut state = AggregateState::new(aggregate);
                    for row in partition {
                        state.update(aggregate, &keys[*row][argument_position], memory)?;
                    }
                    let value = finished_value(state, memory)?;
                    for row in partition {
                        memory.reserve(value.heap_bytes())?;
                        results[*row] = value.clone();
                    }
                } else {
                    // Running frame including the current row's peers.
                    let mut state = AggregateState::new(aggregate);
                    let mut group_start = 0;
                    while group_start < partition.len() {
                        let mut group_end = group_start + 1;
                        while group_end < partition.len()
                            && same_peers(partition[group_start], partition[group_end])
                        {
                            group_end += 1;
                        }
                        for row in &partition[group_start..group_end] {
                            state.update(aggregate, &keys[*row][argument_position], memory)?;
                        }
                        let value = running_value(&state, memory)?;
                        // The last peer takes the value itself: a group of
                        // one row, the usual case, clones nothing.
                        for row in &partition[group_start..group_end - 1] {
                            memory.reserve(value.heap_bytes())?;
                            results[*row] = value.clone();
                        }
                        memory.reserve(value.heap_bytes())?;
                        results[partition[group_end - 1]] = value;
                        group_start = group_end;
                    }
                }
            }
        }
        memory.release(peer_bytes);
        start = end;
    }
    crate::counters::count(|counters| {
        counters.window_rows_folded = counters
            .window_rows_folded
            .saturating_add(u64::try_from(rows_folded).unwrap_or(u64::MAX));
        counters.window_peers_compared = counters
            .window_peers_compared
            .saturating_add(peers_compared.get());
    });
    Ok(results)
}

/// The value of the frame `state` has folded so far, the state kept for
/// the next row. An integer SUM answered as a DECIMAL hands out its whole
/// total as the number it is: the window's column is packed from those
/// numbers, and none is spelled or cloned per row.
fn running_value(state: &AggregateState, memory: &MemoryTracker) -> Result<Value, ExecError> {
    if let Some(total) = state.whole_total() {
        return Ok(Value::Int64(total));
    }
    if let Some(joined) = state.running_concat(memory) {
        return Ok(materialize_window_value(joined?));
    }
    Ok(materialize_window_value(state.clone().finish(memory)?))
}

/// The value of a frame whose state is done with.
fn finished_value(state: AggregateState, memory: &MemoryTracker) -> Result<Value, ExecError> {
    match state.whole_total() {
        Some(total) => Ok(Value::Int64(total)),
        None => Ok(materialize_window_value(state.finish(memory)?)),
    }
}

/// Whether `window`'s values may be whole totals handed out as numbers.
fn hands_out_whole_totals(window: &CompiledWindow) -> bool {
    matches!(
        &window.function,
        CompiledWindowFunction::Aggregate(aggregate, _)
            if super::aggregate::decimal_integer_total(aggregate)
    )
}

/// Spells the whole totals `window` handed out as numbers, for a consumer
/// that keeps the window's values as rows of cells: a DECIMAL cell is its
/// digits.
fn spell_whole_totals(window: &CompiledWindow, values: &mut [Value]) {
    if !hands_out_whole_totals(window) {
        return;
    }
    for value in values {
        if let Value::Int64(total) = value {
            *value = Value::Utf8(total.to_string());
        }
    }
}

/// One batch's share of a window of whole totals as a packed scale-0
/// decimal column: 64-bit units where every total fits them, the full
/// width where a total was handed out as text because it does not.
fn whole_total_column(
    data_type: DataType,
    batch: &RecordBatch,
    result: &[Value],
    offset: usize,
) -> Result<ColumnVector, ExecError> {
    const MISPLACED: ExecError =
        ExecError::InvalidBatch("a window total that is not a whole number");
    let mut units = vec![0_i128; batch.row_count()];
    let mut valid = vec![false; batch.row_count()];
    for (position, row) in batch.selection().selected_rows().enumerate() {
        units[row] = match &result[offset + position] {
            Value::Null => continue,
            Value::Int64(total) => i128::from(*total),
            Value::Utf8(text) => text.parse().map_err(|_| MISPLACED)?,
            _ => return Err(MISPLACED),
        };
        valid[row] = true;
    }
    let values = units
        .iter()
        .map(|total| i64::try_from(*total).ok())
        .collect::<Option<Vec<_>>>()
        .map_or_else(
            || crate::batch::DecimalUnits::Wide(units.clone()),
            crate::batch::DecimalUnits::Narrow,
        );
    Ok(ColumnVector::from_typed(
        data_type,
        crate::batch::TypedValues::Decimal128 {
            values,
            scale: 0,
            text: crate::batch::LazyText::decimal(0),
        },
        crate::array::ValidityMask::from_bools(&valid),
    ))
}

/// Window output is materialized at its declared scale before a surrounding
/// expression consumes it; an aggregate's internal quotient must not escape.
fn materialize_window_value(value: Value) -> Value {
    match value {
        Value::DecimalAverage(average) => Value::Utf8(average.label),
        other => other,
    }
}

/// The first position and the end of each row's peer group, by position in
/// the sorted partition.
fn peer_groups(
    partition: &[usize],
    same_peers: &impl Fn(usize, usize) -> bool,
) -> (Vec<usize>, Vec<usize>) {
    let len = partition.len();
    let mut firsts = vec![0; len];
    for (index, pair) in partition.windows(2).enumerate() {
        firsts[index + 1] = if same_peers(pair[0], pair[1]) {
            firsts[index]
        } else {
            index + 1
        };
    }
    let mut ends = vec![len; len];
    for (index, pair) in partition.windows(2).enumerate().rev() {
        ends[index] = if same_peers(pair[0], pair[1]) {
            ends[index + 1]
        } else {
            index + 1
        };
    }
    (firsts, ends)
}

/// Whether folding a frame's rows in reverse gives the answer folding them
/// forward does. Counts, bit folds, exact sums and averages, and extremes of
/// anything but text do not depend on arrival order; a float sum rounds by
/// it, a text extreme keeps the first of values that compare equal, and a
/// concatenation reads back in it.
fn order_insensitive(aggregate: &CompiledAggregate) -> bool {
    let float = |data_type: Option<DataType>| {
        matches!(
            data_type,
            None | Some(DataType::Float32 | DataType::Float64)
        )
    };
    match aggregate.function {
        AggregateFunction::Count
        | AggregateFunction::BitAnd
        | AggregateFunction::BitOr
        | AggregateFunction::BitXor => true,
        AggregateFunction::Sum | AggregateFunction::Average => {
            !float(aggregate.input_type) && !float(aggregate.data_type)
        }
        AggregateFunction::Minimum | AggregateFunction::Maximum => {
            !float(aggregate.input_type)
                && !matches!(
                    aggregate.input_type,
                    Some(DataType::Utf8 | DataType::Json | DataType::Binary)
                )
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use pintail_catalog::{
        CatalogSnapshot, DatabaseEntry, DatabaseId, TableEntry, TableId, TableStatistics,
    };
    use pintail_sql::{Binder, parse_statement};
    use pintail_types::{Column, DataType, TableSchema, Value};

    use super::{CompiledWindow, build_memory_window, columnar_window};
    use crate::RecordBatch;
    use crate::batch::{ColumnVector, SelectionMask};
    use crate::collation::Collation;
    use crate::execution::{MemoryTracker, PhysicalPlan, PhysicalPlanner, PullOperator};
    use crate::{LogicalPlanner, Optimizer};

    const ROWS: usize = 3_000;

    fn schema() -> TableSchema {
        TableSchema::new(
            1,
            vec![
                Column::new(1, "id", DataType::Int64, false),
                Column::new(2, "grp", DataType::Int64, true),
                Column::new(3, "note", DataType::Utf8, true),
                Column::new(
                    4,
                    "amount",
                    DataType::Decimal {
                        precision: 10,
                        scale: 2,
                    },
                    true,
                ),
                Column::new(5, "seen", DataType::DateTime64 { fsp: 0 }, true),
            ],
        )
        .expect("schema")
    }

    /// Column `id` of row `row`, with NULLs, ties and text that folds under
    /// the collation.
    fn cell(id: u32, row: usize) -> Value {
        let spread = (row * 7_919) % 1_009;
        let null = |every: usize| spread.is_multiple_of(every);
        match id {
            1 => Value::Int64(i64::try_from(row).expect("small")),
            2 if null(13) => Value::Null,
            2 => Value::Int64(i64::try_from(spread % 7).expect("small")),
            3 if null(11) => Value::Null,
            3 => Value::Utf8(["b", "B", "a", "\u{e9}", "e"][spread % 5].to_owned()),
            4 if null(17) => Value::Null,
            4 => Value::Utf8(format!(
                "{}.{:02}",
                i64::try_from(spread % 40).expect("small") - 20,
                spread % 100
            )),
            5 if null(19) => Value::Null,
            5 => Value::Utf8(format!("2026-01-{:02} 10:00:00", spread % 28 + 1)),
            _ => unreachable!("five columns"),
        }
    }

    /// The window node of `sql`'s plan, its windows compiled against its
    /// input, and that input as batches of `batch_rows` rows with every
    /// seventh row unselected.
    fn window_input(
        sql: &str,
        batch_rows: usize,
    ) -> (Vec<CompiledWindow>, Vec<DataType>, Vec<RecordBatch>) {
        let table = TableEntry::new(
            TableId::new(1),
            "t",
            schema(),
            TableStatistics::with_row_count(ROWS as u64),
        )
        .expect("table");
        let catalog =
            CatalogSnapshot::new([
                DatabaseEntry::new(DatabaseId::new(1), "app", [table]).expect("database")
            ])
            .expect("catalog");
        let bound = Binder::new(&catalog, Some("app"))
            .bind(&parse_statement(sql).expect("parse"))
            .expect("bind");
        let mut plan = PhysicalPlanner::plan(
            Optimizer::optimize(LogicalPlanner::plan(bound)),
            Collation::default(),
        )
        .expect("plan");
        let (scan, windows, outputs) = loop {
            match plan {
                PhysicalPlan::Window {
                    input,
                    windows,
                    outputs,
                } => match *input {
                    PhysicalPlan::Scan(scan) => break (scan, windows, outputs),
                    other => panic!("window over {other:?}"),
                },
                PhysicalPlan::Project { input, .. } | PhysicalPlan::Sort { input, .. } => {
                    plan = *input;
                }
                other => panic!("no window in {other:?}"),
            }
        };
        let columns = scan
            .projected_column_ids
            .iter()
            .map(|id| {
                scan.table
                    .columns
                    .iter()
                    .find(|column| column.column_id == *id)
                    .cloned()
                    .expect("column")
            })
            .collect::<Vec<_>>();
        let compiled = windows
            .iter()
            .map(|window| CompiledWindow::compile(window, &columns, Collation::default()))
            .collect::<Result<Vec<_>, _>>()
            .expect("compile");
        let types = columns
            .iter()
            .chain(&outputs)
            .map(|column| column.data_type)
            .collect::<Vec<_>>();
        let batches = (0..ROWS)
            .step_by(batch_rows)
            .map(|first| {
                let rows = first..(first + batch_rows).min(ROWS);
                let mut batch = RecordBatch::new(
                    rows.len(),
                    columns
                        .iter()
                        .map(|column| {
                            ColumnVector::new(
                                column.data_type,
                                rows.clone()
                                    .map(|row| cell(column.column_id, row))
                                    .collect(),
                            )
                            .expect("column")
                        })
                        .collect(),
                )
                .expect("batch");
                let mut selection = SelectionMask::all(rows.len());
                for (position, row) in rows.enumerate() {
                    if row % 7 == 3 {
                        selection.set(position, false).expect("row");
                    }
                }
                batch.set_selection(selection).expect("selection");
                batch
            })
            .collect();
        (compiled, types, batches)
    }

    fn rows_of(batch: &RecordBatch) -> Vec<Vec<Value>> {
        batch
            .selection()
            .selected_rows()
            .map(|row| {
                batch
                    .columns()
                    .iter()
                    .map(|column| column.value(row).cloned().unwrap_or(Value::Null))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn windows_over_batches_answer_as_the_row_path_does() {
        let memory = MemoryTracker::new(usize::MAX);
        for window in [
            "ROW_NUMBER() OVER (ORDER BY amount, id)",
            "ROW_NUMBER() OVER (PARTITION BY note ORDER BY seen DESC, id)",
            "RANK() OVER (PARTITION BY grp ORDER BY note)",
            "DENSE_RANK() OVER (ORDER BY amount DESC)",
            "SUM(amount) OVER (PARTITION BY grp ORDER BY id)",
            "SUM(amount) OVER (PARTITION BY note)",
            "COUNT(*) OVER (PARTITION BY grp, note ORDER BY seen)",
            "AVG(amount) OVER (ORDER BY id ROWS BETWEEN 3 PRECEDING AND 2 FOLLOWING)",
            "MAX(note) OVER (PARTITION BY grp ORDER BY amount \
             RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)",
            "LAG(note, 2, 'none') OVER (PARTITION BY grp ORDER BY id)",
            "LEAD(amount) OVER (ORDER BY seen, id)",
            "FIRST_VALUE(id) OVER (PARTITION BY note ORDER BY amount)",
            "LAST_VALUE(id) OVER (PARTITION BY grp ORDER BY note)",
            "NTILE(7) OVER (PARTITION BY note ORDER BY id)",
            "SUM(grp) OVER (ORDER BY amount RANGE BETWEEN 2 PRECEDING AND 1 FOLLOWING)",
            "MIN(id + grp) OVER (PARTITION BY grp % 3 ORDER BY amount * 2)",
        ] {
            let sql = format!(
                "SELECT id, {window} AS w, ROW_NUMBER() OVER (PARTITION BY grp ORDER BY id) AS r \
                 FROM t"
            );
            for batch_rows in [ROWS, 700] {
                let (windows, types, batches) = window_input(&sql, batch_rows);
                let input_types = types[..types.len() - windows.len()].to_vec();
                let mut rows = PullOperator::Rows {
                    rows: batches.iter().flat_map(rows_of).collect(),
                    cursor: 0,
                    column_types: input_types,
                };
                let expected =
                    build_memory_window(&mut rows, &windows, &memory, Collation::default())
                        .expect("row path")
                        .rows;
                let answered =
                    columnar_window(&batches, &windows, &types, &memory, Collation::default())
                        .expect("columnar path")
                        .expect("key columns build");
                let actual = answered.iter().flat_map(rows_of).collect::<Vec<_>>();
                assert_eq!(actual.len(), expected.len(), "{sql}");
                assert!(
                    actual == expected,
                    "{sql} over batches of {batch_rows}: the answers differ"
                );
            }
        }
    }
}
