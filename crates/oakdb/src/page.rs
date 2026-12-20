//! Fixed-size pages and the layout of leaf and internal pages.
//!
//! The layout follows SQLite's b-tree pages (ADR 0008): a header, then a
//! cell pointer array (slots) that grows forward in key order, then free
//! space, then cell contents filled from the end of the page backwards.
//! Field details follow `docs/research/0005-btree-page-layout.md`. Every
//! integer is little-endian.
//!
//! Leaf cells hold a key and its value. Internal cells hold a separator key
//! and, as their value, the page number (u64) of the child holding the keys
//! below it and at or above the previous separator. Keys at or above the
//! last separator are in `rightmost_child`. An internal page with no cells
//! has one child, its `rightmost_child`: what is left of a page whose other
//! children emptied out.
//!
//! Both kinds share the layout and the code that keeps cells sorted. The
//! methods that only make sense for one kind say so and check it in debug
//! builds.
//!
//! ```text
//! offset  size  field
//! 0..4    u32   checksum         CRC-32C on disk, filled in by each write (checksum.rs)
//! 4..12   u64   page_lsn         reserved for the WAL, 0 for now
//! 12      u8    kind             1 = leaf, 2 = internal (3, 4 below)
//! 13      u8    flags            must be 0
//! 14..16  u16   cell_count
//! 16..18  u16   free_start       end of the slot array
//! 18..20  u16   free_end         start of the cell content area
//! 20..22  u16   frag_bytes       bytes freed by replaced or deleted cells
//! 22..24  u16   reserved         0
//! 24..32  u64   right_sibling    leaves only, 0 = none
//! 32..40  u64   rightmost_child  internal pages only
//! 40..    [offset u16, len u16] × cell_count
//! ...     free space
//! ...4096 cells: key_len u16 | value_len u16 | key | value
//! ```
//!
//! A value too long to stay in its leaf (key plus value over
//! [`MAX_ENTRY_LEN`]) goes, whole, to a chain of overflow pages. Its leaf
//! cell then holds an [`OverflowRef`] instead, and the top bit of the
//! cell's `value_len` says so. Values that fit always stay in the leaf.
//!
//! Overflow pages (kind 4) hold the value in order, [`OVERFLOW_DATA`]
//! bytes per page, the last page holding the rest. Free pages (kind 3) are
//! pages no longer in use, chained so later writes can reuse them. Both
//! keep the 40-byte header, with these fields:
//!
//! ```text
//! offset  size  field
//! 12      u8    kind             3 = free, 4 = overflow
//! 14..16  u16   data_len         overflow only: value bytes on this page
//! 24..32  u64   next             next page of the chain, 0 = last
//! 40..    value bytes (overflow), then zeros
//! ```
//!
//! Every other byte of these pages is 0, so a freed page keeps nothing of
//! what it held.

use std::ops::Bound;

use crate::error::{corrupt, Result, MAX_ENTRY_LEN, MAX_KEY_LEN};

/// Size of every page in the data file.
pub(crate) const PAGE_SIZE: usize = 4096;

const HEADER_SIZE: usize = 40;
const SLOT_SIZE: usize = 4;
const CELL_HEADER_SIZE: usize = 4;

/// Value bytes one overflow page holds.
pub(crate) const OVERFLOW_DATA: usize = PAGE_SIZE - HEADER_SIZE;

const KIND_LEAF: u8 = 1;
const KIND_INTERNAL: u8 = 2;
const KIND_FREE: u8 = 3;
const KIND_OVERFLOW: u8 = 4;

/// Set in a leaf cell's `value_len` when the cell holds an [`OverflowRef`]
/// rather than the value itself. Values in a page are shorter than this.
const OVERFLOW_BIT: usize = 0x8000;
/// Bytes of an [`OverflowRef`] in a cell.
const REF_LEN: usize = 12;
/// Where an overflow page records how many value bytes it holds.
const DATA_LEN: usize = 14;
/// Where overflow and free pages record the next page of their chain.
const NEXT: usize = 24;

const KIND: usize = 12;
const FLAGS: usize = 13;
const CELL_COUNT: usize = 14;
const FREE_START: usize = 16;
const FREE_END: usize = 18;
const FRAG_BYTES: usize = 20;
const RESERVED: usize = 22;
const RIGHT_SIBLING: usize = 24;
const RIGHTMOST_CHILD: usize = 32;

const CHILD_LEN: usize = 8;

/// Space a cell takes in a page, its slot included.
const fn footprint(key_len: usize, value_len: usize) -> usize {
    SLOT_SIZE + CELL_HEADER_SIZE + key_len + value_len
}

// A full leaf plus one more entry always splits into two leaves that fit.
const _: () = assert!(4 * footprint(MAX_ENTRY_LEN, 0) <= PAGE_SIZE - HEADER_SIZE);
// A full internal page plus one more separator always splits into two that
// fit, each with at least one separator, once the middle one moves up.
const _: () = assert!(2 * footprint(MAX_KEY_LEN, CHILD_LEN) <= PAGE_SIZE - HEADER_SIZE);
// A cell pointing at overflow pages is never bigger than the biggest one
// allowed to stay in a leaf, so the guarantee above still holds.
const _: () = assert!(MAX_KEY_LEN + REF_LEN <= MAX_ENTRY_LEN);

/// [`Page::put`] found no room for the cell, even after compacting.
#[derive(Debug, PartialEq)]
pub(crate) struct Full;

/// Whether a cell went into a page.
pub(crate) type Fit = std::result::Result<(), Full>;

/// What a page is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Holds keys and their values, or where long values are.
    Leaf,
    /// Holds separator keys and the pages below them.
    Internal,
    /// Holds part of a value too long for its leaf.
    Overflow,
    /// Not in use, waiting to be reused.
    Free,
}

/// Where a value too long for its leaf is: the first of the overflow pages
/// holding it, and its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverflowRef {
    pub(crate) first: u64,
    pub(crate) len: u32,
}

impl OverflowRef {
    /// How many overflow pages hold the value.
    pub(crate) fn pages(self) -> usize {
        (self.len as usize).div_ceil(OVERFLOW_DATA)
    }

    fn encode(self) -> [u8; REF_LEN] {
        let mut bytes = [0; REF_LEN];
        bytes[..8].copy_from_slice(&self.first.to_le_bytes());
        bytes[8..].copy_from_slice(&self.len.to_le_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Self {
        OverflowRef {
            first: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            len: u32::from_le_bytes(bytes[8..REF_LEN].try_into().unwrap()),
        }
    }
}

/// A value as a leaf holds it: in the cell, or in overflow pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Value<'a> {
    /// The value itself, kept in the cell.
    Inline(&'a [u8]),
    /// Where the value is, too long to keep in the cell.
    Overflow(OverflowRef),
}

/// What [`Page::delete`] took out of a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removed {
    /// A value kept in its cell: nothing more to free.
    Inline,
    /// A value in overflow pages, which the caller frees.
    Overflow(OverflowRef),
}

impl Value<'_> {
    /// Bytes the value takes in its cell.
    fn stored_len(&self) -> usize {
        match self {
            Value::Inline(value) => value.len(),
            Value::Overflow(_) => REF_LEN,
        }
    }
}

/// A page of any [`Kind`]. Leaf and internal pages hold sorted cells.
#[derive(Clone)]
pub(crate) struct Page {
    buf: Box<[u8]>,
}

impl Page {
    /// A leaf page with no cells.
    pub(crate) fn empty_leaf() -> Self {
        Page::empty(KIND_LEAF)
    }

    /// An overflow page holding `data`, a non-empty part of a value of at
    /// most [`OVERFLOW_DATA`] bytes, followed by page `next` if any.
    pub(crate) fn overflow(data: &[u8], next: Option<u64>) -> Self {
        debug_assert!(!data.is_empty() && data.len() <= OVERFLOW_DATA);
        let mut page = Page::zeroed(KIND_OVERFLOW);
        page.write_u16(DATA_LEN, data.len());
        page.write_u64(NEXT, next.unwrap_or(0));
        page.buf[HEADER_SIZE..HEADER_SIZE + data.len()].copy_from_slice(data);
        page
    }

    /// A free page followed in the free list by page `next`, if any.
    pub(crate) fn free(next: Option<u64>) -> Self {
        let mut page = Page::zeroed(KIND_FREE);
        page.write_u64(NEXT, next.unwrap_or(0));
        page
    }

    /// A page of `kind` whose other bytes are all 0.
    fn zeroed(kind: u8) -> Self {
        let mut page = Page {
            buf: vec![0; PAGE_SIZE].into_boxed_slice(),
        };
        page.buf[KIND] = kind;
        page
    }

    /// An internal page whose keys below `separator` are in `left` and the
    /// rest in `right`.
    pub(crate) fn new_internal(left: u64, separator: &[u8], right: u64) -> Self {
        Page::internal(&[separator], &[left, right])
    }

    /// An internal page with `keys` as its separators. `children` has one
    /// more entry than `keys`: child `i` holds the keys below `keys[i]`,
    /// and the last child those at or above the last key.
    fn internal(keys: &[&[u8]], children: &[u64]) -> Self {
        debug_assert_eq!(keys.len() + 1, children.len());
        let mut page = Page::empty(KIND_INTERNAL);
        page.write_u64(RIGHTMOST_CHILD, children[keys.len()]);
        for (key, child) in keys.iter().zip(children) {
            page.put(key, &child.to_le_bytes())
                .expect("the caller checked that the separators fit");
        }
        page
    }

    fn empty(kind: u8) -> Self {
        let mut page = Page::zeroed(kind);
        page.write_u16(FREE_START, HEADER_SIZE);
        page.write_u16(FREE_END, PAGE_SIZE);
        page
    }

    /// Takes a page read from disk, refusing it if its header or contents
    /// are inconsistent, so a broken page can never send a read out of
    /// bounds.
    pub(crate) fn from_bytes(buf: Box<[u8]>) -> Result<Self> {
        if buf.len() != PAGE_SIZE {
            return Err(corrupt("page has the wrong size"));
        }
        let page = Page { buf };
        match page.buf[KIND] {
            KIND_LEAF | KIND_INTERNAL => page.check_cells()?,
            KIND_OVERFLOW => page.check_overflow()?,
            KIND_FREE => page.check_free()?,
            _ => return Err(corrupt("page has an unknown kind")),
        }
        Ok(page)
    }

    /// Overflow pages hold 1 to [`OVERFLOW_DATA`] bytes, then zeros, and
    /// nothing in their header but the kind, the length and the next page.
    fn check_overflow(&self) -> Result<()> {
        let len = self.read_u16(DATA_LEN);
        let zero = |range| self.is_zero(range);
        if len == 0 || len > OVERFLOW_DATA {
            return Err(corrupt("overflow page holds no data or too much"));
        }
        if !zero(FLAGS..DATA_LEN) || !zero(DATA_LEN + 2..NEXT) || !zero(NEXT + 8..HEADER_SIZE) {
            return Err(corrupt("overflow page has unknown header fields"));
        }
        if !zero(HEADER_SIZE + len..PAGE_SIZE) {
            return Err(corrupt("overflow page has bytes past its data"));
        }
        Ok(())
    }

    /// Free pages hold nothing but their kind and the next free page.
    fn check_free(&self) -> Result<()> {
        if !self.is_zero(FLAGS..NEXT) || !self.is_zero(NEXT + 8..PAGE_SIZE) {
            return Err(corrupt("free page is not empty"));
        }
        Ok(())
    }

    /// Whether every byte in `range` is 0.
    fn is_zero(&self, range: std::ops::Range<usize>) -> bool {
        self.buf[range].iter().all(|&b| b == 0)
    }

    /// Leaf and internal pages: header, slots and cells agree.
    fn check_cells(&self) -> Result<()> {
        let page = self;
        if page.buf[FLAGS] != 0 || page.read_u16(RESERVED) != 0 {
            return Err(corrupt("page has unknown flags"));
        }
        if page.is_leaf() && page.read_u64(RIGHTMOST_CHILD) != 0 {
            return Err(corrupt("leaf page has a child"));
        }
        if !page.is_leaf() && page.read_u64(RIGHT_SIBLING) != 0 {
            return Err(corrupt("internal page has a sibling"));
        }
        let free_start = page.read_u16(FREE_START);
        let free_end = page.read_u16(FREE_END);
        if free_start != HEADER_SIZE + SLOT_SIZE * page.cell_count()
            || free_start > free_end
            || free_end > PAGE_SIZE
        {
            return Err(corrupt("page header is inconsistent"));
        }
        let mut cell_bytes = 0;
        for i in 0..page.cell_count() {
            let (offset, len) = page.slot(i);
            cell_bytes += len;
            if offset < free_end || offset + len > PAGE_SIZE || len < CELL_HEADER_SIZE {
                return Err(corrupt("slot points outside the cell area"));
            }
            let key_len = page.read_u16(offset);
            let raw_len = page.read_u16(offset + 2);
            let value_len = raw_len & !OVERFLOW_BIT;
            if CELL_HEADER_SIZE + key_len + value_len != len {
                return Err(corrupt("cell length does not match its slot"));
            }
            if !page.is_leaf() && (value_len != CHILD_LEN || raw_len != value_len) {
                return Err(corrupt("internal cell does not hold a page number"));
            }
            if raw_len & OVERFLOW_BIT != 0 {
                // Only values too long for the leaf leave it.
                let at = offset + CELL_HEADER_SIZE + key_len;
                let too_long = value_len == REF_LEN && {
                    let r = OverflowRef::decode(&page.buf[at..at + REF_LEN]);
                    r.first != 0 && key_len + r.len as usize > MAX_ENTRY_LEN
                };
                if !too_long {
                    return Err(corrupt("cell points at overflow pages it does not need"));
                }
            }
        }
        // Every byte of the cell area is either a live cell or a fragment.
        // This also keeps later fragment counts from overflowing.
        if cell_bytes + page.read_u16(FRAG_BYTES) != PAGE_SIZE - free_end {
            return Err(corrupt("cell area does not add up"));
        }
        for i in 1..page.cell_count() {
            if page.key_at(i - 1) >= page.key_at(i) {
                return Err(corrupt("keys are not in order"));
            }
        }
        Ok(())
    }

    /// The page's bytes, as they go to the file (before the checksum).
    pub(crate) fn as_bytes(&self) -> &[u8; PAGE_SIZE] {
        self.buf[..]
            .try_into()
            .expect("every page is made or read with PAGE_SIZE bytes")
    }

    /// What this page is for.
    pub(crate) fn kind(&self) -> Kind {
        match self.buf[KIND] {
            KIND_LEAF => Kind::Leaf,
            KIND_INTERNAL => Kind::Internal,
            KIND_OVERFLOW => Kind::Overflow,
            KIND_FREE => Kind::Free,
            other => unreachable!("Page::from_bytes refuses kind {other}"),
        }
    }

    pub(crate) fn is_leaf(&self) -> bool {
        self.buf[KIND] == KIND_LEAF
    }

    /// The next page of an overflow chain or of the free list, if any.
    pub(crate) fn next(&self) -> Option<u64> {
        debug_assert!(matches!(self.kind(), Kind::Overflow | Kind::Free));
        Some(self.read_u64(NEXT)).filter(|&page_no| page_no != 0)
    }

    /// The part of a value an overflow page holds.
    pub(crate) fn data(&self) -> &[u8] {
        debug_assert_eq!(self.kind(), Kind::Overflow);
        &self.buf[HEADER_SIZE..HEADER_SIZE + self.read_u16(DATA_LEN)]
    }

    pub(crate) fn cell_count(&self) -> usize {
        self.read_u16(CELL_COUNT)
    }

    pub(crate) fn key_at(&self, index: usize) -> &[u8] {
        let (offset, _) = self.slot(index);
        let start = offset + CELL_HEADER_SIZE;
        &self.buf[start..start + self.read_u16(offset)]
    }

    /// The next leaf to the right, if any. Leaves only.
    pub(crate) fn right_sibling(&self) -> Option<u64> {
        debug_assert!(self.is_leaf());
        Some(self.read_u64(RIGHT_SIBLING)).filter(|&page_no| page_no != 0)
    }

    pub(crate) fn set_right_sibling(&mut self, page_no: Option<u64>) {
        debug_assert!(self.is_leaf());
        self.write_u64(RIGHT_SIBLING, page_no.unwrap_or(0));
    }

    /// Which child of this internal page `key` belongs in: an index into
    /// its cells, or [`Page::cell_count`] for the rightmost child.
    pub(crate) fn child_index(&self, key: &[u8]) -> usize {
        debug_assert!(!self.is_leaf());
        match self.search(key) {
            // A key equal to a separator sorts at or above it.
            Ok(i) => i + 1,
            Err(i) => i,
        }
    }

    /// The page number of child `index`; see [`Page::child_index`].
    pub(crate) fn child_at(&self, index: usize) -> u64 {
        debug_assert!(!self.is_leaf());
        if index == self.cell_count() {
            return self.read_u64(RIGHTMOST_CHILD);
        }
        let value = self.value_at(index);
        u64::from_le_bytes(value.try_into().expect("checked when the page was read"))
    }

    /// Points child `index` at another page, keeping its key range.
    pub(crate) fn set_child_at(&mut self, index: usize, page_no: u64) {
        debug_assert!(!self.is_leaf());
        if index == self.cell_count() {
            self.write_u64(RIGHTMOST_CHILD, page_no);
        } else {
            let (offset, len) = self.slot(index);
            self.write_u64(offset + len - CHILD_LEN, page_no);
        }
    }

    /// Records that child `index` of this internal page split: it keeps the
    /// keys below `separator`, and `right` holds the rest of its range. On
    /// [`Full`] the page is left unchanged; see [`Page::split_internal`].
    pub(crate) fn insert_split_child(&mut self, index: usize, separator: &[u8], right: u64) -> Fit {
        let left = self.child_at(index);
        // The separator sorts between the keys around child `index`, so its
        // cell becomes cell `index` and the old child moves to `index + 1`.
        self.put(separator, &left.to_le_bytes())?;
        self.set_child_at(index + 1, right);
        Ok(())
    }

    /// Splits this internal page, with child `index` split as
    /// [`Page::insert_split_child`] describes, into a left and a right
    /// page with about the same number of bytes each. Returns them with the
    /// separator between them, which moves up to the parent and stays in
    /// neither.
    pub(crate) fn split_internal(
        &self,
        index: usize,
        separator: &[u8],
        right: u64,
    ) -> (Page, Vec<u8>, Page) {
        debug_assert!(!self.is_leaf());
        let count = self.cell_count();
        let mut keys: Vec<&[u8]> = (0..count).map(|i| self.key_at(i)).collect();
        let mut children: Vec<u64> = (0..=count).map(|i| self.child_at(i)).collect();
        keys.insert(index, separator);
        children.insert(index + 1, right);
        let sizes: Vec<usize> = keys.iter().map(|k| footprint(k.len(), CHILD_LEN)).collect();
        let total: usize = sizes.iter().sum();
        // Keys before `mid` go left, after it go right. Pick the split that
        // leaves the fuller page as empty as possible, with at least one
        // key on each side.
        let (mut left, mut mid, mut fuller) = (sizes[0], 1, usize::MAX);
        for (i, &size) in sizes.iter().enumerate().take(keys.len() - 1).skip(1) {
            let right = total - left - size;
            if left.max(right) < fuller {
                (mid, fuller) = (i, left.max(right));
            }
            left += size;
        }
        (
            Page::internal(&keys[..mid], &children[..=mid]),
            keys[mid].to_vec(),
            Page::internal(&keys[mid + 1..], &children[mid + 1..]),
        )
    }

    /// Takes child `index` out of this internal page, along with one of the
    /// separators beside it. Its neighbour takes over its key range.
    pub(crate) fn remove_child(&mut self, index: usize) {
        debug_assert!(!self.is_leaf());
        let count = self.cell_count();
        if index == count {
            // The last cell's child becomes the rightmost one.
            self.write_u64(RIGHTMOST_CHILD, self.child_at(count - 1));
            self.remove_slot(count - 1);
        } else {
            self.remove_slot(index);
        }
    }

    /// Splits this leaf, with `key` and `value` added, into a left and a
    /// right leaf with about the same number of bytes each. Returns them
    /// with the first key of the right leaf, which separates the two.
    ///
    /// Siblings are left for the caller to set.
    pub(crate) fn split_leaf(&self, key: &[u8], value: Value<'_>) -> (Page, Vec<u8>, Page) {
        debug_assert!(self.is_leaf());
        debug_assert!(key.len() + value.stored_len() <= MAX_ENTRY_LEN);
        let mut entries: Vec<(&[u8], Value<'_>)> =
            (0..self.cell_count()).map(|i| self.entry_at(i)).collect();
        match self.search(key) {
            Ok(i) => entries[i] = (key, value),
            Err(i) => entries.insert(i, (key, value)),
        }
        let size = |(k, v): &(&[u8], Value<'_>)| footprint(k.len(), v.stored_len());
        let total: usize = entries.iter().map(size).sum();
        // The first `mid` entries go left. Pick the split that leaves the
        // fuller leaf as empty as possible, with at least one entry on
        // each side.
        let (mut left, mut mid, mut fuller) = (0, 0, usize::MAX);
        for (i, entry) in entries[..entries.len() - 1].iter().enumerate() {
            left += size(entry);
            if left.max(total - left) < fuller {
                (mid, fuller) = (i + 1, left.max(total - left));
            }
        }
        let build = |entries: &[(&[u8], Value<'_>)]| {
            let mut page = Page::empty_leaf();
            for &(k, v) in entries {
                page.put_value(k, v)
                    .expect("half of a split fits in a page");
            }
            page
        };
        let separator = entries[mid].0.to_vec();
        (build(&entries[..mid]), separator, build(&entries[mid..]))
    }

    /// The key and value of entry `index`. Leaves only.
    pub(crate) fn entry_at(&self, index: usize) -> (&[u8], Value<'_>) {
        (self.key_at(index), self.value(index))
    }

    /// The value of entry `index`. Leaves only.
    pub(crate) fn value(&self, index: usize) -> Value<'_> {
        debug_assert!(self.is_leaf());
        let (offset, len) = self.slot(index);
        let start = offset + CELL_HEADER_SIZE + self.read_u16(offset);
        let stored = &self.buf[start..offset + len];
        if self.read_u16(offset + 2) & OVERFLOW_BIT == 0 {
            Value::Inline(stored)
        } else {
            Value::Overflow(OverflowRef::decode(stored))
        }
    }

    /// The index of the first entry that is not below `start`: the first
    /// at or after an included key, or after an excluded one. Leaves only.
    pub(crate) fn start_index(&self, start: Bound<&[u8]>) -> usize {
        debug_assert!(self.is_leaf());
        match start {
            Bound::Unbounded => 0,
            Bound::Included(key) => self.search(key).unwrap_or_else(|i| i),
            Bound::Excluded(key) => self.search(key).map_or_else(|i| i, |i| i + 1),
        }
    }

    /// The value stored under `key`, if any. Leaves only.
    pub(crate) fn get(&self, key: &[u8]) -> Option<Value<'_>> {
        let i = self.search(key).ok()?;
        Some(self.value(i))
    }

    /// Stores `value` in the cell for `key`, replacing any value already
    /// there; see [`Page::put_value`].
    pub(crate) fn put(&mut self, key: &[u8], value: &[u8]) -> Fit {
        self.put_value(key, Value::Inline(value)).map(drop)
    }

    /// Stores `value` under `key`, replacing any value already there, and
    /// returns where the replaced value's overflow pages are, if it had
    /// any, for the caller to free. A value in overflow pages only goes in
    /// leaves.
    ///
    /// Bytes left behind by replaced cells are reclaimed by compacting the
    /// page when the new cell does not fit otherwise. On [`Full`] the page
    /// is left unchanged.
    pub(crate) fn put_value(
        &mut self,
        key: &[u8],
        value: Value<'_>,
    ) -> std::result::Result<Option<OverflowRef>, Full> {
        let encoded;
        let (value, flag) = match value {
            Value::Inline(value) => (value, 0),
            Value::Overflow(r) => {
                debug_assert!(self.is_leaf());
                encoded = r.encode();
                (&encoded[..], OVERFLOW_BIT)
            }
        };
        // A value that fits is shorter than a page, so its length never
        // reaches `OVERFLOW_BIT`.
        let cell_len = CELL_HEADER_SIZE + key.len() + value.len();
        let found = self.search(key);
        // Replacing a cell gives back its slot and its bytes.
        let replaced = match found {
            Ok(i) => SLOT_SIZE + self.slot(i).1,
            Err(_) => 0,
        };
        let reclaimable = self.free_space() + self.read_u16(FRAG_BYTES) + replaced;
        if SLOT_SIZE + cell_len > reclaimable {
            return Err(Full);
        }

        let (index, old) = match found {
            Ok(i) => {
                let old = self.overflow_at(i);
                self.remove_slot(i);
                (i, old)
            }
            Err(i) => (i, None),
        };
        if SLOT_SIZE + cell_len > self.free_space() {
            self.compact();
        }

        let offset = self.read_u16(FREE_END) - cell_len;
        self.write_u16(offset, key.len());
        self.write_u16(offset + 2, value.len() | flag);
        let key_start = offset + CELL_HEADER_SIZE;
        self.buf[key_start..key_start + key.len()].copy_from_slice(key);
        self.buf[key_start + key.len()..offset + cell_len].copy_from_slice(value);
        self.write_u16(FREE_END, offset);

        let free_start = self.read_u16(FREE_START);
        let slot = slot_pos(index);
        self.buf.copy_within(slot..free_start, slot + SLOT_SIZE);
        self.write_u16(slot, offset);
        self.write_u16(slot + 2, cell_len);
        self.write_u16(FREE_START, free_start + SLOT_SIZE);
        self.write_u16(CELL_COUNT, self.cell_count() + 1);
        Ok(old)
    }

    /// Removes `key` and its value, and says what was removed, or `None`
    /// if `key` was not there.
    ///
    /// The cell's bytes are zeroed and count as fragmented until a later
    /// put compacts the page.
    pub(crate) fn delete(&mut self, key: &[u8]) -> Option<Removed> {
        let i = self.search(key).ok()?;
        let removed = match self.overflow_at(i) {
            Some(r) => Removed::Overflow(r),
            None => Removed::Inline,
        };
        self.remove_slot(i);
        Some(removed)
    }

    /// The overflow pages of cell `index`'s value, if it is in any.
    fn overflow_at(&self, index: usize) -> Option<OverflowRef> {
        match self.is_leaf().then(|| self.value(index))? {
            Value::Overflow(r) => Some(r),
            Value::Inline(_) => None,
        }
    }

    /// Takes slot `index` out and zeroes its cell, so a deleted or
    /// replaced value does not ride along in later copies of the page
    /// (#121, design 0042). The cell's bytes count as fragmented until a
    /// compaction joins them to the free space.
    fn remove_slot(&mut self, index: usize) {
        let (offset, len) = self.slot(index);
        self.buf[offset..offset + len].fill(0);
        let free_start = self.read_u16(FREE_START);
        let slot = slot_pos(index);
        self.buf.copy_within(slot + SLOT_SIZE..free_start, slot);
        self.buf[free_start - SLOT_SIZE..free_start].fill(0);
        self.write_u16(FREE_START, free_start - SLOT_SIZE);
        self.write_u16(CELL_COUNT, self.cell_count() - 1);
        self.write_u16(FRAG_BYTES, self.read_u16(FRAG_BYTES) + len);
    }

    /// Moves every live cell to the end of the page, back to back, so the
    /// fragments between them join the free space. Slots keep their order.
    fn compact(&mut self) {
        let old = self.buf.clone();
        let mut end = PAGE_SIZE;
        for i in 0..self.cell_count() {
            let (offset, len) = self.slot(i);
            end -= len;
            self.buf[end..end + len].copy_from_slice(&old[offset..offset + len]);
            self.write_u16(slot_pos(i), end);
        }
        let free_start = self.read_u16(FREE_START);
        self.buf[free_start..end].fill(0);
        self.write_u16(FREE_END, end);
        self.write_u16(FRAG_BYTES, 0);
    }

    /// Binary search over the slots: `Ok(i)` if slot `i` holds `key`,
    /// otherwise `Err(i)` where `key` would be inserted.
    fn search(&self, key: &[u8]) -> std::result::Result<usize, usize> {
        let (mut low, mut high) = (0, self.cell_count());
        while low < high {
            let mid = low + (high - low) / 2;
            match self.key_at(mid).cmp(key) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return Ok(mid),
            }
        }
        Err(low)
    }

    /// Bytes between the slot array and the cell content area.
    fn free_space(&self) -> usize {
        self.read_u16(FREE_END) - self.read_u16(FREE_START)
    }

    fn slot(&self, index: usize) -> (usize, usize) {
        let slot = slot_pos(index);
        (self.read_u16(slot), self.read_u16(slot + 2))
    }

    fn value_at(&self, index: usize) -> &[u8] {
        let (offset, len) = self.slot(index);
        let start = offset + CELL_HEADER_SIZE + self.read_u16(offset);
        &self.buf[start..offset + len]
    }

    fn read_u16(&self, at: usize) -> usize {
        usize::from(u16::from_le_bytes([self.buf[at], self.buf[at + 1]]))
    }

    fn write_u16(&mut self, at: usize, value: usize) {
        let value = u16::try_from(value).expect("page offsets fit in u16");
        self.buf[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn read_u64(&self, at: usize) -> u64 {
        u64::from_le_bytes(self.buf[at..at + 8].try_into().unwrap())
    }

    fn write_u64(&mut self, at: usize, value: u64) {
        self.buf[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
}

/// Where slot `index` starts in the page.
fn slot_pos(index: usize) -> usize {
    HEADER_SIZE + index * SLOT_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;

    #[test]
    fn an_empty_leaf_has_all_space_free() {
        let page = Page::empty_leaf();

        assert_eq!(page.buf[KIND], 1);
        assert_eq!(page.read_u16(CELL_COUNT), 0);
        assert_eq!(page.read_u16(FREE_START), 40);
        assert_eq!(page.read_u16(FREE_END), 4096);
    }

    #[test]
    fn slots_grow_forward_in_key_order_and_cells_fill_from_the_end() {
        let mut page = Page::empty_leaf();
        page.put(b"b", b"22").unwrap();
        page.put(b"a", b"1").unwrap();

        // "b" went in first, so its cell sits at the very end of the page.
        assert_eq!(&page.buf[4096 - 7..], b"\x01\x00\x02\x00b22");
        assert_eq!(&page.buf[4096 - 13..4096 - 7], b"\x01\x00\x01\x00a1");
        // Slots are in key order: "a" first, then "b".
        assert_eq!(&page.buf[40..48], &[0xF3, 0x0F, 6, 0, 0xF9, 0x0F, 7, 0]);
        assert_eq!(page.read_u16(CELL_COUNT), 2);
        assert_eq!(page.read_u16(FREE_START), 48);
        assert_eq!(page.read_u16(FREE_END), 4096 - 13);
    }

    #[test]
    fn replacing_a_value_counts_the_old_cell_as_fragmented() {
        let mut page = Page::empty_leaf();
        page.put(b"a", b"old").unwrap();
        page.put(b"a", b"newer").unwrap();

        assert_eq!(page.get(b"a"), Some(Value::Inline(&b"newer"[..])));
        assert_eq!(page.read_u16(CELL_COUNT), 1);
        assert_eq!(page.read_u16(FRAG_BYTES), 8);
    }

    #[test]
    fn compacting_reclaims_fragments_and_keeps_every_value() {
        let mut page = Page::empty_leaf();
        for key in 0u8..10 {
            page.put(&[key], &[key; 300]).unwrap();
        }
        for key in (0u8..10).step_by(2) {
            page.put(&[key], &[key]).unwrap();
        }
        let fragments = page.read_u16(FRAG_BYTES);
        let free = page.free_space();

        page.compact();

        assert_eq!(page.read_u16(FRAG_BYTES), 0);
        assert_eq!(page.free_space(), free + fragments);
        for key in 0u8..10 {
            let len = if key % 2 == 0 { 1 } else { 300 };
            assert_eq!(page.get(&[key]), Some(Value::Inline(&vec![key; len][..])));
        }
        Page::from_bytes(page.as_bytes()[..].into()).unwrap();
    }

    #[test]
    fn a_replaced_cell_makes_room_for_its_bigger_replacement() {
        let mut page = Page::empty_leaf();
        page.put(b"a", &[1; 3000]).unwrap();
        page.put(b"b", &[2; 900]).unwrap();

        page.put(b"a", &[3; 3100]).unwrap();

        assert_eq!(page.get(b"a"), Some(Value::Inline(&[3; 3100][..])));
        assert_eq!(page.get(b"b"), Some(Value::Inline(&[2; 900][..])));
    }

    #[test]
    fn random_puts_match_a_btreemap() {
        let mut seed: u64 = 0x0a4b_d0b1;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut page = Page::empty_leaf();
        let mut model = std::collections::BTreeMap::new();
        for step in 0..20_000 {
            let key = [next(40) as u8];
            let value = vec![step as u8; next(400) as usize];
            let before = page.clone();
            match page.put(&key, &value) {
                Ok(()) => {
                    model.insert(key, value);
                }
                Err(Full) => assert_eq!(page.as_bytes(), before.as_bytes()),
            }
            if step % 500 == 0 {
                page = Page::from_bytes(page.as_bytes()[..].into()).unwrap();
            }
        }
        for key in 0..40u8 {
            assert_eq!(
                page.get(&[key]),
                model.get(&[key]).map(|v| Value::Inline(v))
            );
        }
    }

    #[test]
    fn a_deleted_cell_is_gone_and_its_bytes_count_as_fragmented() {
        let mut page = Page::empty_leaf();
        page.put(b"a", b"1").unwrap();
        page.put(b"b", b"22").unwrap();

        assert!(page.delete(b"a").is_some());
        assert!(page.delete(b"a").is_none());

        assert_eq!(page.get(b"a"), None);
        assert_eq!(page.get(b"b"), Some(Value::Inline(&b"22"[..])));
        assert_eq!(page.read_u16(CELL_COUNT), 1);
        assert_eq!(page.read_u16(FRAG_BYTES), 6);
        Page::from_bytes(page.as_bytes()[..].into()).unwrap();
    }

    fn holds(page: &Page, needle: &[u8]) -> bool {
        page.as_bytes().windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn a_deleted_or_replaced_cell_leaves_no_bytes_behind() {
        let mut page = Page::empty_leaf();
        page.put(b"keep", b"kept-value").unwrap();
        page.put(b"gone", b"deleted-secret").unwrap();
        page.put(b"swap", b"replaced-secret").unwrap();

        page.delete(b"gone").unwrap();
        page.put(b"swap", b"new").unwrap();

        assert!(!holds(&page, b"deleted-secret"));
        assert!(!holds(&page, b"replaced-secret"));
        // The whole cell is zeroed, key included, in this page. Copies of
        // the key elsewhere, such as a separator in an internal page, are
        // not: only values are promised (design 0042).
        assert!(!holds(&page, b"gone"));
        assert!(holds(&page, b"kept-value"));
        // Still fragmented, not yet free space: zeroing changes no counts.
        assert_eq!(
            page.read_u16(FRAG_BYTES),
            CELL_HEADER_SIZE * 2 + 4 + 14 + 4 + 15
        );
        Page::from_bytes(page.as_bytes()[..].into()).unwrap();
    }

    #[test]
    fn a_removed_child_leaves_no_separator_behind() {
        let mut page = Page::new_internal(1, b"sep-one", 2);
        page.insert_split_child(1, b"sep-two", 3).unwrap();

        page.remove_child(1);

        assert!(!holds(&page, b"sep-two"));
        assert!(holds(&page, b"sep-one"));
        Page::from_bytes(page.as_bytes()[..].into()).unwrap();
    }

    #[test]
    fn deleting_every_cell_frees_the_whole_page() {
        let mut page = Page::empty_leaf();
        for key in 0u8..10 {
            page.put(&[key], &[key; 350]).unwrap();
        }
        for key in 0u8..10 {
            assert!(page.delete(&[key]).is_some());
        }

        page.put(b"a", &[1; 4047]).unwrap();

        assert_eq!(page.get(b"a"), Some(Value::Inline(&[1; 4047][..])));
    }

    #[test]
    fn a_full_page_is_left_unchanged() {
        let mut page = Page::empty_leaf();
        page.put(b"a", &[0; 4000]).unwrap();
        let before = page.clone();

        assert!(matches!(page.put(b"b", &[0; 100]), Err(Full)));
        assert_eq!(page.as_bytes(), before.as_bytes());
    }

    #[test]
    fn a_value_bigger_than_a_page_does_not_fit() {
        let mut page = Page::empty_leaf();

        assert!(matches!(page.put(b"a", &[0; 70_000]), Err(Full)));
    }

    #[test]
    fn a_page_round_trips_through_its_bytes() {
        let mut page = Page::empty_leaf();
        page.put(b"oak", b"tree").unwrap();
        page.put(b"acorn", b"seed").unwrap();

        let read = Page::from_bytes(page.as_bytes()[..].into()).unwrap();

        assert_eq!(read.get(b"oak"), Some(Value::Inline(&b"tree"[..])));
        assert_eq!(read.get(b"acorn"), Some(Value::Inline(&b"seed"[..])));
        assert_eq!(read.get(b"elm"), None);
    }

    fn assert_refused(mut bytes: Vec<u8>, break_it: impl FnOnce(&mut [u8])) {
        break_it(&mut bytes);
        let result = Page::from_bytes(bytes.into());
        assert!(matches!(result, Err(Error::Corrupt(_))));
    }

    #[test]
    fn inconsistent_pages_are_refused() {
        let mut page = Page::empty_leaf();
        page.put(b"a", b"1").unwrap();
        page.put(b"b", b"2").unwrap();
        let bytes = page.as_bytes().to_vec();

        assert_refused(bytes.clone(), |b| b[KIND] = 2);
        assert_refused(bytes.clone(), |b| b[FLAGS] = 1);
        assert_refused(bytes.clone(), |b| b[CELL_COUNT] = 3);
        assert_refused(bytes.clone(), |b| b[FREE_END..FREE_END + 2].fill(0xFF));
        // First slot's offset points into the free space.
        assert_refused(bytes.clone(), |b| {
            b[40..42].copy_from_slice(&100u16.to_le_bytes())
        });
        // "b" went in last, so its cell starts 6 + 6 bytes before the end.
        // Make it claim a longer key than its slot allows.
        assert_refused(bytes.clone(), |b| b[4096 - 12] = 9);
        // Swap the two slots so the keys are out of order.
        assert_refused(bytes.clone(), |b| {
            let first: [u8; 4] = b[40..44].try_into().unwrap();
            b.copy_within(44..48, 40);
            b[44..48].copy_from_slice(&first);
        });
        assert_refused(bytes[..100].to_vec(), |_| {});
        // Cell area bytes no longer add up to live cells + fragments.
        assert_refused(bytes.clone(), |b| b[FRAG_BYTES..FRAG_BYTES + 2].fill(0xFF));
        assert_refused(bytes.clone(), |b| b[22] = 1);
        assert_refused(bytes.clone(), |b| b[39] = 1);
    }

    #[test]
    fn a_page_with_fragments_round_trips() {
        let mut page = Page::empty_leaf();
        page.put(b"a", b"old").unwrap();
        page.put(b"a", b"new").unwrap();

        let mut read = Page::from_bytes(page.as_bytes()[..].into()).unwrap();
        read.put(b"a", b"newest").unwrap();

        assert_eq!(read.get(b"a"), Some(Value::Inline(&b"newest"[..])));
    }

    #[test]
    fn an_overflow_page_round_trips_through_its_bytes() {
        let page = Page::overflow(b"part of a value", Some(9));

        let read = Page::from_bytes(page.as_bytes()[..].into()).unwrap();

        assert_eq!(read.kind(), Kind::Overflow);
        assert_eq!(read.data(), b"part of a value");
        assert_eq!(read.next(), Some(9));
        let full = Page::overflow(&[7; OVERFLOW_DATA], None);
        let read = Page::from_bytes(full.as_bytes()[..].into()).unwrap();
        assert_eq!(read.data(), &[7; OVERFLOW_DATA][..]);
        assert_eq!(read.next(), None);
    }

    #[test]
    fn a_free_page_round_trips_and_holds_nothing_else() {
        let page = Page::free(Some(5));

        let read = Page::from_bytes(page.as_bytes()[..].into()).unwrap();

        assert_eq!(read.kind(), Kind::Free);
        assert_eq!(read.next(), Some(5));
        assert!(page.as_bytes()[..12].iter().all(|&b| b == 0));
        assert!(page.as_bytes()[32..].iter().all(|&b| b == 0));
    }

    #[test]
    fn broken_overflow_and_free_pages_are_refused() {
        let overflow = Page::overflow(b"abc", Some(4)).as_bytes().to_vec();
        assert_refused(overflow.clone(), |b| b[DATA_LEN..DATA_LEN + 2].fill(0));
        assert_refused(overflow.clone(), |b| {
            b[DATA_LEN..DATA_LEN + 2].copy_from_slice(&(OVERFLOW_DATA as u16 + 1).to_le_bytes())
        });
        // A byte past the data, and header fields that must be 0.
        assert_refused(overflow.clone(), |b| b[HEADER_SIZE + 3] = 1);
        assert_refused(overflow.clone(), |b| b[FLAGS] = 1);
        assert_refused(overflow.clone(), |b| b[16] = 1);
        assert_refused(overflow.clone(), |b| b[39] = 1);
        let free = Page::free(None).as_bytes().to_vec();
        assert_refused(free.clone(), |b| b[100] = 1);
        assert_refused(free.clone(), |b| b[FLAGS] = 1);
        assert_refused(free.clone(), |b| b[KIND] = 5);
        assert_refused(free.clone(), |b| b[KIND] = 0);
    }

    #[test]
    fn a_cell_can_point_at_overflow_pages_instead_of_holding_its_value() {
        let r = OverflowRef {
            first: 7,
            len: 5000,
        };
        let mut page = Page::empty_leaf();
        page.put(b"a", b"short").unwrap();
        page.put_value(b"b", Value::Overflow(r)).unwrap();

        let read = Page::from_bytes(page.as_bytes()[..].into()).unwrap();

        assert_eq!(read.get(b"a"), Some(Value::Inline(&b"short"[..])));
        assert_eq!(read.get(b"b"), Some(Value::Overflow(r)));
        // The cell holds 12 bytes, flagged in the top bit of value_len.
        let (offset, len) = read.slot(1);
        assert_eq!(len, CELL_HEADER_SIZE + 1 + REF_LEN);
        assert_eq!(read.read_u16(offset + 2), REF_LEN | OVERFLOW_BIT);
    }

    #[test]
    fn cells_that_point_at_overflow_pages_they_should_not_are_refused() {
        let leaf_with = |key: &[u8], r: OverflowRef| {
            let mut page = Page::empty_leaf();
            page.put_value(key, Value::Overflow(r)).unwrap();
            page.as_bytes().to_vec()
        };
        let r = OverflowRef {
            first: 7,
            len: 5000,
        };
        let good = leaf_with(b"a", r);
        Page::from_bytes(good.clone().into()).unwrap();
        // The cell is the only one, at the very end of the page.
        let cell = PAGE_SIZE - (CELL_HEADER_SIZE + 1 + REF_LEN);
        // No first page.
        assert_refused(good.clone(), |b| b[cell + 5..cell + 13].fill(0));
        // A value short enough to stay in the leaf.
        assert_refused(
            leaf_with(
                b"a",
                OverflowRef {
                    first: 7,
                    len: 1005,
                },
            ),
            |_| {},
        );
        // The flag on an internal cell.
        let mut internal = Page::new_internal(3, b"m", 4);
        let (offset, _) = internal.slot(0);
        internal.write_u16(offset + 2, CHILD_LEN | OVERFLOW_BIT);
        assert_refused(internal.as_bytes().to_vec(), |_| {});
        // The flag on a cell whose value is not a reference.
        let mut leaf = Page::empty_leaf();
        leaf.put(b"a", b"0123456789").unwrap();
        let (offset, _) = leaf.slot(0);
        leaf.write_u16(offset + 2, 10 | OVERFLOW_BIT);
        assert_refused(leaf.as_bytes().to_vec(), |_| {});
    }

    #[test]
    fn a_split_leaf_keeps_which_values_are_in_overflow_pages() {
        let r = OverflowRef {
            first: 99,
            len: 70_000,
        };
        let mut page = Page::empty_leaf();
        for key in 0u8..9 {
            page.put(&[key], &[key; 400]).unwrap();
        }
        page.put_value(&[4, 1], Value::Overflow(r)).unwrap();

        let (left, _, right) = page.split_leaf(&[9], Value::Inline(&[9; 400]));

        let both = [&left, &right];
        let found: Vec<Value<'_>> = both.iter().filter_map(|p| p.get(&[4, 1])).collect();
        assert_eq!(found, [Value::Overflow(r)]);
        for key in 0u8..10 {
            let value: Vec<Value<'_>> = both.iter().filter_map(|p| p.get(&[key])).collect();
            assert_eq!(value, [Value::Inline(&[key; 400][..])]);
        }
    }
}
