//! Typed columnar arrays for the vectorized executor.
//!
//! This is the foundation of the typed-array migration ratified in
//! `docs/decisions.md` ("Executor moves to typed packed arrays"): physical
//! representations with Flat/Constant/Dictionary forms, validity masks with an
//! all-valid fast path, selection vectors, and 16-byte German-string views.
//! [`pintail_types::Value`] remains the boundary representation only; kernels
//! operate on these arrays. Decimal128/Date32 physical types arrive with the
//! native decimal/date execution work and extend [`ColumnArray`] here.

use pintail_types::Value;

/// Row-visibility bitmap with an all-valid fast path: `None` means every row
/// is valid and kernels take their null-free loop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidityMask {
    words: Option<Box<[u64]>>,
    len: usize,
}

impl ValidityMask {
    /// A mask over `len` rows with every row valid.
    #[must_use]
    pub const fn all_valid(len: usize) -> Self {
        Self { words: None, len }
    }

    /// Builds a mask from a decoded column's validity. The all-valid form
    /// costs nothing: no scan, no words, just the length.
    #[must_use]
    pub fn from_column_validity(validity: &pintail_store::ColumnValidity) -> Self {
        match validity {
            pintail_store::ColumnValidity::AllValid(count) => Self::all_valid(*count),
            pintail_store::ColumnValidity::Bytes(bytes) => Self::from_bools(bytes),
        }
    }

    /// Builds a mask from per-row validity; collapses to the fast path when
    /// nothing is null.
    #[must_use]
    pub fn from_bools(bits: &[bool]) -> Self {
        if bits.iter().all(|&valid| valid) {
            return Self::all_valid(bits.len());
        }
        let mut words = vec![0u64; bits.len().div_ceil(64)].into_boxed_slice();
        for (row, &valid) in bits.iter().enumerate() {
            if valid {
                words[row / 64] |= 1 << (row % 64);
            }
        }
        Self {
            words: Some(words),
            len: bits.len(),
        }
    }

    /// Number of rows covered by the mask.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the mask covers zero rows.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The branch kernels take once per batch, not per row.
    #[must_use]
    pub const fn no_nulls(&self) -> bool {
        self.words.is_none()
    }

    /// Per-row validity (slow path; kernels should test [`Self::no_nulls`]
    /// first and use word-wise access in their null-aware loop).
    #[must_use]
    pub fn is_valid(&self, row: usize) -> bool {
        debug_assert!(row < self.len);
        match &self.words {
            None => true,
            Some(words) => words[row / 64] & (1 << (row % 64)) != 0,
        }
    }

    /// Validity of rows `64 * index ..` as one word, bit `i` for row
    /// `64 * index + i`; every bit set when nothing is null.
    #[must_use]
    pub(crate) fn word(&self, index: usize) -> u64 {
        match &self.words {
            None => u64::MAX,
            Some(words) => words[index],
        }
    }

    /// The validity word at `index` with only the bits of `rows` left set:
    /// the valid rows of `rows` that fall in that word.
    #[must_use]
    pub(crate) fn word_within(&self, index: usize, rows: &std::ops::Range<usize>) -> u64 {
        let base = index * 64;
        let low = rows.start.saturating_sub(base).min(64);
        let high = rows.end.saturating_sub(base).min(64);
        if low >= high {
            return 0;
        }
        let below_high = if high == 64 {
            u64::MAX
        } else {
            (1_u64 << high) - 1
        };
        self.word(index) & below_high & !((1_u64 << low) - 1)
    }

    /// Count of valid rows among `rows`, a word at a time.
    #[must_use]
    pub(crate) fn count_valid_in(&self, rows: std::ops::Range<usize>) -> usize {
        if self.words.is_none() || rows.is_empty() {
            return rows.len();
        }
        (rows.start / 64..=(rows.end - 1) / 64)
            .map(|index| self.word_within(index, &rows).count_ones() as usize)
            .sum()
    }

    /// Count of valid rows.
    #[must_use]
    pub fn count_valid(&self) -> usize {
        match &self.words {
            None => self.len,
            Some(words) => {
                let mut count: usize = words.iter().map(|word| word.count_ones() as usize).sum();
                // Mask off bits beyond len in the last word.
                let tail = self.len % 64;
                if tail != 0 {
                    let last = words[self.len / 64];
                    count -= (last >> tail).count_ones() as usize;
                    let _ = last;
                }
                count
            }
        }
    }
}

/// Positions selected out of a batch by a filter, in ascending order.
/// `None` denotes identity (all rows selected) with zero indirection cost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionVector {
    positions: Option<Vec<u32>>,
    len: usize,
}

impl SelectionVector {
    /// Identity selection over `len` rows.
    #[must_use]
    pub const fn identity(len: usize) -> Self {
        Self {
            positions: None,
            len,
        }
    }

    /// Explicit selected positions (must be ascending).
    #[must_use]
    pub fn from_positions(positions: Vec<u32>, source_len: usize) -> Self {
        debug_assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        debug_assert!(
            positions
                .last()
                .is_none_or(|&last| (last as usize) < source_len)
        );
        let _ = source_len;
        let len = positions.len();
        Self {
            positions: Some(positions),
            len,
        }
    }

    /// Number of selected rows.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether nothing is selected.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether this is the zero-cost identity selection.
    #[must_use]
    pub const fn is_identity(&self) -> bool {
        self.positions.is_none()
    }

    /// The physical row for logical position `index`.
    #[must_use]
    pub fn get(&self, index: usize) -> usize {
        debug_assert!(index < self.len);
        match &self.positions {
            None => index,
            Some(positions) => positions[index] as usize,
        }
    }
}

/// A 16-byte string view: length, 4-byte prefix, and either the remaining
/// bytes inline (len <= 12) or an offset into the column heap. Equality
/// resolves on (len, prefix) without touching the heap for most mismatches
/// (experiments/RESULTS.md e07).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrView {
    len: u32,
    prefix: [u8; 4],
    tail: [u8; 8],
}

const INLINE_LEN: usize = 12;

impl StrView {
    fn new(bytes: &[u8], heap: &mut Vec<u8>) -> Self {
        let len = u32::try_from(bytes.len()).expect("string length fits u32");
        let mut prefix = [0u8; 4];
        let prefix_len = bytes.len().min(4);
        prefix[..prefix_len].copy_from_slice(&bytes[..prefix_len]);
        let mut tail = [0u8; 8];
        if bytes.len() <= INLINE_LEN {
            if bytes.len() > 4 {
                tail[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
            }
        } else {
            let offset = u64::try_from(heap.len()).expect("heap offset fits u64");
            heap.extend_from_slice(bytes);
            tail = offset.to_le_bytes();
        }
        Self { len, prefix, tail }
    }

    /// Equality against a needle prepared once per batch.
    ///
    /// # Panics
    ///
    /// Panics if a long-string heap offset exceeds the platform pointer width.
    #[must_use]
    pub fn eq_bytes(&self, needle: &StrView, needle_bytes: &[u8], heap: &[u8]) -> bool {
        if self.len != needle.len || self.prefix != needle.prefix {
            return false;
        }
        if self.len as usize <= INLINE_LEN {
            self.tail == needle.tail
        } else {
            let offset = usize::try_from(u64::from_le_bytes(self.tail)).expect("heap offset");
            &heap[offset..offset + self.len as usize] == needle_bytes
        }
    }
}

impl StrView {
    /// The view's fixed-width words for cheap hashing: `(len | prefix, tail)`.
    /// For inline strings this covers the full content; long strings expose
    /// their heap offset, which is stable within one column — equal long
    /// strings at different offsets may hash apart, which only costs an extra
    /// local group later unified by the normalized-key merge.
    #[must_use]
    pub(crate) fn hash_words(&self) -> (u64, u64) {
        (
            (u64::from(self.len) << 32) | u64::from(u32::from_le_bytes(self.prefix)),
            u64::from_le_bytes(self.tail),
        )
    }

    /// Byte equality between two views over the SAME column heap. Inline
    /// strings compare by their fixed words; heap strings compare content
    /// (equal strings may live at different offsets).
    ///
    /// # Panics
    ///
    /// Panics if a long-string heap offset exceeds the platform pointer width.
    #[must_use]
    pub(crate) fn same_bytes(&self, other: &Self, heap: &[u8]) -> bool {
        if self.len != other.len || self.prefix != other.prefix {
            return false;
        }
        if self.len as usize <= INLINE_LEN {
            self.tail == other.tail
        } else {
            let left = usize::try_from(u64::from_le_bytes(self.tail)).expect("heap offset");
            let right = usize::try_from(u64::from_le_bytes(other.tail)).expect("heap offset");
            heap[left..left + self.len as usize] == heap[right..right + self.len as usize]
        }
    }

    /// Whether the view holds all of the string's bytes itself, so that two
    /// inline views are equal exactly when their strings are.
    #[must_use]
    pub(crate) const fn is_inline(&self) -> bool {
        self.len as usize <= INLINE_LEN
    }

    /// The bytes of a string longer than a view holds, in `heap`.
    ///
    /// # Panics
    ///
    /// Panics if the view is inline or its heap offset exceeds the platform
    /// pointer width.
    #[must_use]
    pub(crate) fn long_bytes<'heap>(&self, heap: &'heap [u8]) -> &'heap [u8] {
        assert!(!self.is_inline(), "an inline view has no heap bytes");
        let offset = usize::try_from(u64::from_le_bytes(self.tail)).expect("heap offset");
        &heap[offset..offset + self.len as usize]
    }

    /// Runs `f` over the string's bytes without allocating, copying at most
    /// 12 inline bytes to the stack.
    ///
    /// # Panics
    ///
    /// Panics if a long-string heap offset exceeds the platform pointer width.
    pub fn with_bytes<R>(&self, heap: &[u8], f: impl FnOnce(&[u8]) -> R) -> R {
        let len = self.len as usize;
        if len <= INLINE_LEN {
            let mut stack = [0u8; INLINE_LEN];
            stack[..4.min(len)].copy_from_slice(&self.prefix[..4.min(len)]);
            if len > 4 {
                stack[4..len].copy_from_slice(&self.tail[..len - 4]);
            }
            f(&stack[..len])
        } else {
            let offset = usize::try_from(u64::from_le_bytes(self.tail)).expect("heap offset");
            f(&heap[offset..offset + len])
        }
    }
}

/// A string column: fixed-stride views plus a shared heap for long strings.
#[derive(Clone, Debug, Default)]
pub struct StrColumn {
    views: Vec<StrView>,
    heap: Vec<u8>,
    /// Dictionary provenance when built from coded blocks: per-row codes
    /// plus the (small) distinct values, so group-by can key on integers.
    dict: Option<StrDictionary>,
    /// Per-row views materialize on first TEXT touch when the column came
    /// from codes: predicates, group keys and DISTINCT read codes only, so
    /// a 20M-row low-cardinality column never builds 20M views (issue #6).
    lazy: Option<Box<std::sync::OnceLock<StrBody>>>,
    /// Source SET members in declaration order, when the column is a SET.
    /// The read path derives each value's member bitmask - what `MySQL`
    /// sorts a SET by - from these, exactly as `enum_labels` carries the
    /// ENUM ordinal.
    set_members: Option<std::sync::Arc<Vec<String>>>,
    /// Source ENUM labels in declaration order, when the column is an ENUM.
    ///
    /// Carried here rather than in a new `ColumnVector` variant so no match
    /// site has to learn about ENUM: this is optional provenance exactly
    /// like `dict` and `lazy`. Its only effect is that `value_at` returns a
    /// `Value::Enum` carrying the declaration index, which is what `MySQL`
    /// orders and compares by. Sorting the label instead - which is what
    /// happens without this - is alphabetical and silently wrong.
    enum_labels: Option<std::sync::Arc<Vec<String>>>,
    /// Whether `enum_labels` is the COMPLETE declaration. Declared tables
    /// from the catalog are; a table reconstructed from observed
    /// `Value::Enum` indices during a batch repack may have gaps, and a
    /// gap is stored as an empty string - indistinguishable from a
    /// declared `''` member (`ENUM('', ...)` is legal `MySQL`), so empty
    /// labels only resolve an ordinal against a complete table.
    enum_labels_exhaustive: bool,
}

/// Materialized per-row views and their heap.
#[derive(Clone, Debug, Default)]
struct StrBody {
    views: Vec<StrView>,
    heap: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct StrDictionary {
    codes: Vec<u32>,
    values: Vec<String>,
    /// The column's own validity: all-valid as a row count, so a NOT NULL
    /// coded column carries no per-row bytes.
    validity: ValidityMask,
}

impl StrColumn {
    /// Attaches source ENUM labels in declaration order — the complete
    /// declaration, as the catalog carries it.
    #[must_use]
    pub fn with_enum_labels(mut self, labels: Option<std::sync::Arc<Vec<String>>>) -> Self {
        self.enum_labels = labels;
        self.enum_labels_exhaustive = true;
        self
    }

    /// Attaches a label table reconstructed from observed `Value::Enum`
    /// indices. `exhaustive` says every slot was observed; a gappy table
    /// keeps empty strings in its unseen slots and must not resolve an
    /// empty label against them.
    #[must_use]
    pub fn with_reconstructed_enum_labels(
        mut self,
        labels: Option<std::sync::Arc<Vec<String>>>,
        exhaustive: bool,
    ) -> Self {
        self.enum_labels = labels;
        self.enum_labels_exhaustive = exhaustive;
        self
    }

    /// The same text as plain strings: no ENUM labels and no SET members,
    /// so a value read from it carries no declared ordinal.
    #[must_use]
    pub(crate) fn without_declaration(mut self) -> Self {
        self.enum_labels = None;
        self.enum_labels_exhaustive = false;
        self.set_members = None;
        self
    }

    /// Attaches source SET members in declaration order.
    #[must_use]
    pub fn with_set_members(mut self, members: Option<std::sync::Arc<Vec<String>>>) -> Self {
        self.set_members = members;
        self
    }

    /// The declared ordinal `MySQL` sorts this column's value by: an ENUM
    /// label's one-based declaration index, or a SET value's member
    /// bitmask. `None` leaves the value a plain string.
    #[must_use]
    pub(crate) fn declared_ordinal(&self, text: &str) -> Option<u64> {
        if let Some(index) = self.enum_index_of(text) {
            return Some(index);
        }
        let members = self.set_members.as_ref()?;
        // The empty SET is mask 0; anything undeclared refuses, exactly as
        // an undeclared ENUM label does.
        let mut mask = 0_u64;
        for member in text.split(',').filter(|member| !member.is_empty()) {
            let position = members.iter().position(|declared| declared == member)?;
            if position >= 64 {
                return None;
            }
            mask |= 1_u64 << position;
        }
        Some(mask)
    }

    /// The declared ENUM labels this column carries, if any.
    #[must_use]
    pub(crate) fn declared_enum_labels(&self) -> Option<&std::sync::Arc<Vec<String>>> {
        self.enum_labels.as_ref()
    }

    /// Whether the attached label table is the complete declaration (see
    /// the field doc); decides whether an empty label may resolve.
    pub(crate) const fn enum_labels_exhaustive(&self) -> bool {
        self.enum_labels_exhaustive
    }

    /// The declared SET members this column carries, if any.
    #[must_use]
    pub(crate) fn declared_set_members(&self) -> Option<&std::sync::Arc<Vec<String>>> {
        self.set_members.as_ref()
    }

    /// The one-based declaration index of `label`, when this column is an
    /// ENUM and the label is declared.
    ///
    /// A value absent from the declaration keeps `None` and stays a plain
    /// string: it cannot be ordered by an index it does not have, and
    /// inventing one would order it confidently and wrongly.
    #[must_use]
    pub(crate) fn enum_index_of(&self, label: &str) -> Option<u64> {
        // An empty label resolves only against a complete declaration:
        // `ENUM('', ...)` is legal MySQL and `''` there is a real member,
        // but a gappy reconstructed table keeps unseen slots as empty
        // strings, and neither the empty SET ("", mask 0) nor a genuine
        // `''` member may inherit a gap's ordinal.
        if label.is_empty() && !self.enum_labels_exhaustive {
            return None;
        }
        self.enum_labels.as_ref().and_then(|labels| {
            labels
                .iter()
                .position(|declared| declared == label)
                .and_then(|position| u64::try_from(position + 1).ok())
        })
    }

    /// A column pre-sized for strings of the given lengths, so building it
    /// by `push` never grows: a column grown by doubling can hold twice its
    /// bytes in slack, and every batch of a scan retained that slack.
    #[must_use]
    pub(crate) fn with_capacity_for_lengths(lengths: impl Iterator<Item = usize>) -> Self {
        let mut rows = 0_usize;
        let mut heap_bytes = 0_usize;
        for length in lengths {
            rows += 1;
            if length > INLINE_LEN {
                heap_bytes = heap_bytes.saturating_add(length);
            }
        }
        let mut column = Self::default();
        column.views.reserve_exact(rows);
        column.heap.reserve_exact(heap_bytes);
        column
    }

    /// Appends one string.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.lazy.is_some() {
            let body = self.body().cloned().unwrap_or_default();
            self.views = body.views;
            self.heap = body.heap;
            self.dict = None;
            self.lazy = None;
        }
        let view = StrView::new(bytes, &mut self.heap);
        self.views.push(view);
    }

    /// Number of strings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.dict
            .as_ref()
            .map_or_else(|| self.views.len(), |dict| dict.codes.len())
    }

    /// Whether the column is empty. A dictionary-encoded column holds its
    /// rows as codes and may have no views of its own, so emptiness is read
    /// from the row count, not the views.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The views for kernel iteration.
    #[must_use]
    pub fn views(&self) -> &[StrView] {
        self.body().map_or(&self.views, |body| &body.views)
    }

    /// The shared long-string heap.
    #[must_use]
    pub fn heap(&self) -> &[u8] {
        self.body().map_or(&self.heap, |body| &body.heap)
    }

    /// Builds a column from dictionary codes: one template view per distinct
    /// entry, then one 16-byte view copy per row — no per-row string bytes.
    /// Null rows receive an empty view; callers carry validity separately.
    /// Dictionary provenance: per-row codes and the distinct values, when
    /// this column came from coded blocks.
    #[must_use]
    pub fn dictionary(&self) -> Option<(&[u32], &[String])> {
        self.dict
            .as_ref()
            .map(|dict| (dict.codes.as_slice(), dict.values.as_slice()))
    }

    /// This column's distinct values mapped through `f`, over the same
    /// codes; `None` when the column carries no dictionary.
    ///
    /// A function of a coded column is a function of its distinct values: a
    /// hundred thousand rows of ten distinct names uppercase ten strings,
    /// not a hundred thousand, and the answer stays coded for whatever
    /// reads it next. The mapped values are plain text, so ENUM and SET
    /// provenance does not carry: `UPPER` of an ENUM is a string, and
    /// `MySQL` orders it as one.
    #[must_use]
    pub fn map_dictionary(&self, f: impl FnMut(&str) -> String) -> Option<Self> {
        let dict = self.dict.as_ref()?;
        let mut f = f;
        Some(Self {
            views: Vec::new(),
            heap: Vec::new(),
            dict: Some(StrDictionary {
                codes: dict.codes.clone(),
                values: dict.values.iter().map(|value| f(value)).collect(),
                validity: dict.validity.clone(),
            }),
            lazy: Some(Box::new(std::sync::OnceLock::new())),
            enum_labels: None,
            enum_labels_exhaustive: false,
            set_members: None,
        })
    }

    /// A coded column over the decoded codes, adopted without copying them.
    #[must_use]
    pub fn from_dictionary(
        dict_heap: &[u8],
        dict_offsets: &[usize],
        codes: Vec<u32>,
        validity: ValidityMask,
    ) -> Self {
        Self {
            views: Vec::new(),
            heap: Vec::new(),
            dict: Some(StrDictionary {
                codes,
                values: dict_offsets
                    .windows(2)
                    .map(|pair| String::from_utf8_lossy(&dict_heap[pair[0]..pair[1]]).into_owned())
                    .collect(),
                validity,
            }),
            lazy: Some(Box::new(std::sync::OnceLock::new())),
            enum_labels: None,
            enum_labels_exhaustive: false,
            set_members: None,
        }
    }

    /// Builds the per-row views on first text touch: one template view per
    /// distinct entry, then one 16-byte view copy per row.
    fn body(&self) -> Option<&StrBody> {
        let lazy = self.lazy.as_ref()?;
        let dict = self.dict.as_ref()?;
        Some(lazy.get_or_init(|| {
            let mut body = StrBody::default();
            let templates = dict
                .values
                .iter()
                .map(|value| StrView::new(value.as_bytes(), &mut body.heap))
                .collect::<Vec<_>>();
            let empty = StrView::new(&[], &mut body.heap);
            body.views = dict
                .codes
                .iter()
                .enumerate()
                .map(|(row, code)| {
                    if dict.validity.is_valid(row) {
                        templates[*code as usize]
                    } else {
                        empty
                    }
                })
                .collect();
            body
        }))
    }

    /// Retained bytes WITHOUT forcing materialization: the memory tracker
    /// must never be the thing that defeats laziness.
    #[must_use]
    pub fn byte_size(&self) -> usize {
        if let Some(dict) = &self.dict {
            let coded = dict.codes.len() * size_of::<u32>()
                + dict.validity.len().div_ceil(64) * size_of::<u64>()
                + dict.values.iter().map(String::len).sum::<usize>();
            let built = self
                .lazy
                .as_ref()
                .and_then(|lazy| lazy.get())
                .map_or(0, |body| body.views.len() * 16 + body.heap.len());
            return coded + built;
        }
        self.views.len() * 16 + self.heap.len()
    }

    /// Prepares a comparison needle sharing no storage with the column.
    #[must_use]
    pub fn needle(bytes: &[u8]) -> (StrView, Vec<u8>) {
        let mut heap = Vec::new();
        let view = StrView::new(bytes, &mut heap);
        // For long needles the view's offset points into this private heap,
        // but eq_bytes compares against the caller-provided needle bytes, so
        // the heap itself is unused after construction.
        let _ = &heap;
        (view, bytes.to_vec())
    }
}

/// Physical column representations for one batch.
///
/// `Flat` variants are packed vectors; `Constant` holds one value for the
/// whole batch; `Dictionary` keeps codes plus a (much smaller) values array
/// so low-cardinality columns execute on codes.
#[derive(Clone, Debug)]
pub enum ColumnArray {
    Boolean {
        values: Vec<bool>,
        validity: ValidityMask,
    },
    Int64 {
        values: Vec<i64>,
        validity: ValidityMask,
    },
    UInt64 {
        values: Vec<u64>,
        validity: ValidityMask,
    },
    Float64 {
        values: Vec<f64>,
        validity: ValidityMask,
    },
    Utf8 {
        values: StrColumn,
        validity: ValidityMask,
    },
    Binary {
        values: Vec<Vec<u8>>,
        validity: ValidityMask,
    },
    Constant {
        value: Value,
        len: usize,
    },
    Dictionary {
        codes: Vec<u32>,
        values: Box<ColumnArray>,
        validity: ValidityMask,
    },
}

impl ColumnArray {
    /// Number of rows in the batch.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Boolean { values, .. } => values.len(),
            Self::Int64 { values, .. } => values.len(),
            Self::UInt64 { values, .. } => values.len(),
            Self::Float64 { values, .. } => values.len(),
            Self::Utf8 { values, .. } => values.len(),
            Self::Binary { values, .. } => values.len(),
            Self::Constant { len, .. } => *len,
            Self::Dictionary { codes, .. } => codes.len(),
        }
    }

    /// Whether the batch has zero rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Builds the tightest homogeneous representation from boundary values.
    ///
    /// Mixed-type batches (beyond NULL) fall back to `Binary`-free encoding
    /// via `Utf8` never — they return `None` and the caller keeps row values;
    /// the migration converts call sites incrementally.
    #[must_use]
    pub fn from_values(values: &[Value]) -> Option<Self> {
        #[derive(PartialEq, Eq, Clone, Copy)]
        enum Kind {
            Unknown,
            Boolean,
            Int64,
            UInt64,
            Float64,
            Utf8,
            Binary,
        }
        let mut kind = Kind::Unknown;
        for value in values {
            let observed = match value {
                Value::DecimalAverage(_) => return None,
                Value::Null => continue,
                Value::Boolean(_) => Kind::Boolean,
                Value::Int64(_) => Kind::Int64,
                Value::UInt64(_) => Kind::UInt64,
                Value::Float64(_) => Kind::Float64,
                // An ENUM is stored and typed as its label.
                Value::Utf8(_) | Value::Enum { .. } => Kind::Utf8,
                Value::Binary(_) => Kind::Binary,
            };
            if kind == Kind::Unknown {
                kind = observed;
            } else if kind != observed {
                return None;
            }
        }
        let validity = ValidityMask::from_bools(
            &values
                .iter()
                .map(|v| !matches!(v, Value::Null))
                .collect::<Vec<_>>(),
        );
        Some(match kind {
            Kind::Unknown => Self::Constant {
                value: Value::Null,
                len: values.len(),
            },
            Kind::Boolean => Self::Boolean {
                values: values
                    .iter()
                    .map(|v| matches!(v, Value::Boolean(true)))
                    .collect(),
                validity,
            },
            Kind::Int64 => Self::Int64 {
                values: values
                    .iter()
                    .map(|v| if let Value::Int64(i) = v { *i } else { 0 })
                    .collect(),
                validity,
            },
            Kind::UInt64 => Self::UInt64 {
                values: values
                    .iter()
                    .map(|v| if let Value::UInt64(u) = v { *u } else { 0 })
                    .collect(),
                validity,
            },
            Kind::Float64 => Self::Float64 {
                values: values
                    .iter()
                    .map(|v| {
                        if let Value::Float64(f) = v {
                            f.get()
                        } else {
                            0.0
                        }
                    })
                    .collect(),
                validity,
            },
            Kind::Utf8 => {
                let mut column = StrColumn::default();
                for value in values {
                    match value {
                        Value::Utf8(text) => column.push(text.as_bytes()),
                        _ => column.push(&[]),
                    }
                }
                Self::Utf8 {
                    values: column,
                    validity,
                }
            }
            Kind::Binary => Self::Binary {
                values: values
                    .iter()
                    .map(|v| {
                        if let Value::Binary(b) = v {
                            b.clone()
                        } else {
                            Vec::new()
                        }
                    })
                    .collect(),
                validity,
            },
        })
    }

    /// Boundary conversion back to a row value.
    #[must_use]
    pub fn value_at(&self, row: usize) -> Value {
        match self {
            Self::Boolean { values, validity } => {
                if !validity.is_valid(row) {
                    return Value::Null;
                }
                Value::Boolean(values[row])
            }
            Self::Int64 { values, validity } => {
                if !validity.is_valid(row) {
                    return Value::Null;
                }
                Value::Int64(values[row])
            }
            Self::UInt64 { values, validity } => {
                if !validity.is_valid(row) {
                    return Value::Null;
                }
                Value::UInt64(values[row])
            }
            Self::Float64 { values, validity } => {
                if !validity.is_valid(row) {
                    return Value::Null;
                }
                Value::float64(values[row])
            }
            Self::Utf8 { values, validity } => {
                if !validity.is_valid(row) {
                    return Value::Null;
                }
                values.views()[row].with_bytes(values.heap(), |bytes| {
                    let text = String::from_utf8_lossy(bytes).into_owned();
                    values.declared_ordinal(&text).map_or_else(
                        || Value::Utf8(text.clone()),
                        |index| Value::Enum {
                            index,
                            label: text.clone(),
                        },
                    )
                })
            }
            Self::Binary { values, validity } => {
                if !validity.is_valid(row) {
                    return Value::Null;
                }
                Value::Binary(values[row].clone())
            }
            Self::Constant { value, .. } => value.clone(),
            Self::Dictionary {
                codes,
                values,
                validity,
            } => {
                if !validity.is_valid(row) {
                    return Value::Null;
                }
                values.value_at(codes[row] as usize)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dictionary-coded column has rows and no views of its own until its
    /// text is touched; it is not empty.
    #[test]
    fn a_coded_column_with_rows_is_not_empty() {
        let column = StrColumn::from_dictionary(
            b"ab",
            &[0, 1, 2],
            vec![0, 1, 1],
            ValidityMask::all_valid(3),
        );
        assert_eq!(column.len(), 3);
        assert!(!column.is_empty());
    }

    #[test]
    fn an_enum_column_materializes_its_declaration_index_and_sorts_by_it() {
        use std::sync::Arc;
        // MySQL orders an ENUM by declaration index. These labels are
        // deliberately in an order where alphabetical and declaration order
        // disagree, so sorting the label alone gives the wrong answer.
        let labels = Arc::new(vec![
            "pending".to_owned(),
            "delivered".to_owned(),
            "cancelled".to_owned(),
        ]);
        let mut column = StrColumn::default();
        for label in ["delivered", "pending", "cancelled"] {
            column.push(label.as_bytes());
        }
        let vector = ColumnArray::Utf8 {
            values: column.with_enum_labels(Some(Arc::clone(&labels))),
            validity: ValidityMask::from_bools(&[true, true, true]),
        };

        assert_eq!(
            vector.value_at(0),
            Value::Enum {
                index: 2,
                label: "delivered".to_owned()
            }
        );
        assert_eq!(
            vector.value_at(1),
            Value::Enum {
                index: 1,
                label: "pending".to_owned()
            }
        );

        // Derived Ord compares index before label, so declaration order wins
        // over the alphabetical order the label alone would give.
        let mut values = [vector.value_at(0), vector.value_at(1), vector.value_at(2)];
        values.sort();
        let ordered: Vec<_> = values.iter().filter_map(Value::text).collect();
        assert_eq!(
            ordered,
            ["pending", "delivered", "cancelled"],
            "must follow declaration order, not alphabetical"
        );
    }

    #[test]
    fn a_value_outside_the_declaration_stays_plain_text() {
        use std::sync::Arc;
        // An undeclared label has no index. Inventing one would order it
        // confidently and wrongly, so it stays a plain string.
        let labels = Arc::new(vec!["a".to_owned(), "b".to_owned()]);
        let mut column = StrColumn::default();
        column.push(b"zzz");
        let vector = ColumnArray::Utf8 {
            values: column.with_enum_labels(Some(labels)),
            validity: ValidityMask::from_bools(&[true]),
        };
        assert_eq!(vector.value_at(0), Value::Utf8("zzz".to_owned()));
    }

    #[test]
    fn a_column_without_labels_is_unchanged() {
        let mut column = StrColumn::default();
        column.push(b"shipped");
        let vector = ColumnArray::Utf8 {
            values: column,
            validity: ValidityMask::from_bools(&[true]),
        };
        assert_eq!(vector.value_at(0), Value::Utf8("shipped".to_owned()));
    }

    #[test]
    fn validity_all_valid_fast_path_and_counts() {
        let mask = ValidityMask::from_bools(&[true, true, true]);
        assert!(mask.no_nulls());
        assert_eq!(mask.count_valid(), 3);
        let mixed = ValidityMask::from_bools(&[true, false, true]);
        assert!(!mixed.no_nulls());
        assert!(mixed.is_valid(0));
        assert!(!mixed.is_valid(1));
        assert_eq!(mixed.count_valid(), 2);
    }

    #[test]
    fn selection_identity_and_positions() {
        let identity = SelectionVector::identity(4);
        assert!(identity.is_identity());
        assert_eq!(identity.get(3), 3);
        let picked = SelectionVector::from_positions(vec![1, 3], 4);
        assert_eq!(picked.len(), 2);
        assert_eq!(picked.get(0), 1);
        assert_eq!(picked.get(1), 3);
    }

    #[test]
    fn string_views_inline_and_heap_round_trip() {
        let mut column = StrColumn::default();
        column.push(b"IN");
        column.push(b"shipped");
        column.push(b"a-very-long-string-beyond-inline");
        assert!(column.heap().len() >= 32);
        let texts: Vec<String> = column
            .views()
            .iter()
            .map(|view| view.with_bytes(column.heap(), |b| String::from_utf8_lossy(b).into_owned()))
            .collect();
        assert_eq!(texts, ["IN", "shipped", "a-very-long-string-beyond-inline"]);
        let (needle, needle_bytes) = StrColumn::needle(b"shipped");
        let matches: Vec<bool> = column
            .views()
            .iter()
            .map(|view| view.eq_bytes(&needle, &needle_bytes, column.heap()))
            .collect();
        assert_eq!(matches, [false, true, false]);
    }

    #[test]
    fn from_values_round_trips_via_value_at() {
        let values = vec![Value::Int64(5), Value::Null, Value::Int64(-9)];
        let array = ColumnArray::from_values(&values).expect("homogeneous");
        assert_eq!(array.len(), 3);
        assert_eq!(array.value_at(0), Value::Int64(5));
        assert_eq!(array.value_at(1), Value::Null);
        assert_eq!(array.value_at(2), Value::Int64(-9));
    }

    #[test]
    fn dictionary_resolves_through_codes() {
        let mut dict_values = StrColumn::default();
        dict_values.push(b"pending");
        dict_values.push(b"shipped");
        let dictionary = ColumnArray::Dictionary {
            codes: vec![0, 1, 1, 0],
            values: Box::new(ColumnArray::Utf8 {
                values: dict_values,
                validity: ValidityMask::all_valid(2),
            }),
            validity: ValidityMask::all_valid(4),
        };
        assert_eq!(dictionary.value_at(2), Value::Utf8("shipped".into()));
        assert_eq!(dictionary.len(), 4);
    }

    #[test]
    fn mixed_types_refuse_array_form() {
        assert!(ColumnArray::from_values(&[Value::Int64(1), Value::Utf8("x".into())]).is_none());
    }
}
