//! Safe algorithms for `SEC_SCOPE_ABSORBED` (`0x0423`): settled deleted rows
//! and absorbed column-delta cells, validation, binary search, merging, and
//! digest calculation.

use core::cmp::Ordering;

pub const GRANULE_ROWS_MAX: u64 = 8192;
pub const ABSORBED_MAGIC: u32 = 0x5341_4253;
pub const ABSORBED_DELTAS_MAGIC: u32 = 0x5341_4244;

/// Zero-copy trait for absorbed granule-rows entries.
pub trait AbsorbedEntLike: Copy {
    fn part_gen(&self) -> u64;
    fn granule(&self) -> u32;
    fn count(&self) -> u32;
    fn off(&self) -> u64;
}

/// Zero-copy trait for absorbed column-delta part descriptors.
pub trait AbsorbedDeltaLike: Copy {
    fn part_gen(&self) -> u64;
    fn digest(&self) -> u64;
    fn off(&self) -> u64;
    fn count(&self) -> u64;
}

/// Zero-copy trait for absorbed column-delta cell records.
pub trait AbsorbedCellLike: Copy {
    fn granule(&self) -> u32;
    fn row(&self) -> u16;
    fn attnum(&self) -> i16;
    fn flags(&self) -> u8;
    fn val(&self) -> i64;
}

/// Pure Rust representation of an absorbed granule-rows entry.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AbsorbedEnt {
    pub part_gen: u64,
    pub granule: u32,
    pub n: u32,
    pub off: u64,
}

impl AbsorbedEntLike for AbsorbedEnt {
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn granule(&self) -> u32 {
        self.granule
    }
    #[inline]
    fn count(&self) -> u32 {
        self.n
    }
    #[inline]
    fn off(&self) -> u64 {
        self.off
    }
}

/// Pure Rust representation of an absorbed column-delta part header.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AbsorbedDelta {
    pub part_gen: u64,
    pub digest: u64,
    pub off: u64,
    pub n: u64,
}

impl AbsorbedDeltaLike for AbsorbedDelta {
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn digest(&self) -> u64 {
        self.digest
    }
    #[inline]
    fn off(&self) -> u64 {
        self.off
    }
    #[inline]
    fn count(&self) -> u64 {
        self.n
    }
}

/// Pure Rust representation of one absorbed column-delta cell.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AbsorbedCellRec {
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub flags: u8,
    pub val: i64,
}

impl AbsorbedCellLike for AbsorbedCellRec {
    #[inline]
    fn granule(&self) -> u32 {
        self.granule
    }
    #[inline]
    fn row(&self) -> u16 {
        self.row
    }
    #[inline]
    fn attnum(&self) -> i16 {
        self.attnum
    }
    #[inline]
    fn flags(&self) -> u8 {
        self.flags
    }
    #[inline]
    fn val(&self) -> i64 {
        self.val
    }
}

/// Aligns `v` up to an 8-byte boundary.
pub use sift_abi::align::align8_u64;

#[inline]
pub fn ent_cmp<E: AbsorbedEntLike>(part_gen: u64, granule: u32, e: &E) -> Ordering {
    part_gen
        .cmp(&e.part_gen())
        .then_with(|| granule.cmp(&e.granule()))
}

#[inline]
pub fn cell_cmp<C: AbsorbedCellLike>(a: &C, b: &C) -> Ordering {
    a.granule()
        .cmp(&b.granule())
        .then_with(|| a.attnum().cmp(&b.attnum()))
        .then_with(|| a.row().cmp(&b.row()))
}

/// Computes the deterministic splitmix64 digest of one absorbed cell.
#[inline]
pub fn absorbed_cell_digest(granule: u32, row: u16, attnum: i16, flags: u8, val: i64) -> u64 {
    let lo_key = (u64::from(granule) << 32) | (u64::from(row) << 16) | u64::from(attnum as u16);
    let hi_key = ((u64::from(flags) << 56) ^ (val as u64)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut x = lo_key ^ hi_key;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Computes the additive digest across a slice of absorbed cells.
pub fn absorbed_cells_digest<C: AbsorbedCellLike>(cells: &[C]) -> u64 {
    let mut digest = 0u64;
    for c in cells {
        digest = digest.wrapping_add(absorbed_cell_digest(
            c.granule(),
            c.row(),
            c.attnum(),
            c.flags(),
            c.val(),
        ));
    }
    digest
}

/// Lower bound in sorted `entries` for `(part_gen, granule)`.
#[inline]
pub fn ent_lower_bound<E: AbsorbedEntLike>(entries: &[E], part_gen: u64, granule: u32) -> usize {
    entries.partition_point(|e| ent_cmp(part_gen, granule, e) == Ordering::Greater)
}

/// Lower bound in sorted `deltas` for `part_gen`.
#[inline]
pub fn delta_lower_bound<D: AbsorbedDeltaLike>(deltas: &[D], part_gen: u64) -> usize {
    deltas.partition_point(|d| d.part_gen() < part_gen)
}

/// Validates absorbed row entries and strictly ascending row ordinals.
pub fn validate_absorbed_rows<E: AbsorbedEntLike>(
    entries: &[E],
    rows: &[u16],
) -> Result<(), &'static str> {
    let nrows = rows.len() as u64;
    let mut prev_end = 0u64;
    for (i, e) in entries.iter().enumerate() {
        let order_bad =
            i > 0 && ent_cmp(e.part_gen(), e.granule(), &entries[i - 1]) != Ordering::Greater;
        if e.count() == 0
            || e.off() != prev_end
            || e.off() + u64::from(e.count()) > nrows
            || order_bad
        {
            return Err("corrupt scope object: absorbed rows entry is out of order");
        }
        let start = e.off() as usize;
        let end = start + (e.count() as usize);
        for w in rows[start..end].windows(2) {
            if w[1] <= w[0] {
                return Err("corrupt scope object: absorbed rows of entry are not ascending");
            }
        }
        prev_end = e.off() + u64::from(e.count());
    }
    Ok(())
}

/// Validates absorbed delta part entries, cell ordering, and per-part cell digest.
pub fn validate_absorbed_deltas<D: AbsorbedDeltaLike, C: AbsorbedCellLike>(
    deltas: &[D],
    cells: &[C],
    mut on_part_check: impl FnMut(),
) -> Result<(), &'static str> {
    let ncells = cells.len() as u64;
    for (i, d) in deltas.iter().enumerate() {
        on_part_check();
        let expected_off = if i > 0 {
            let prev = &deltas[i - 1];
            if d.part_gen() <= prev.part_gen() {
                return Err(
                    "corrupt scope object: absorbed column deltas of part are out of order",
                );
            }
            prev.off() + prev.count()
        } else {
            0
        };
        if d.count() == 0 || d.off() != expected_off || d.off() + d.count() > ncells {
            return Err("corrupt scope object: absorbed column deltas of part are out of order");
        }
        let start = d.off() as usize;
        let end = (d.off() + d.count()) as usize;
        let mut digest = 0u64;
        for (k, cur) in cells[start..end].iter().enumerate() {
            if k > 0 && cell_cmp(&cells[start + k - 1], cur) != Ordering::Less {
                return Err("corrupt scope object: absorbed cells of part are out of order");
            }
            digest = digest.wrapping_add(absorbed_cell_digest(
                cur.granule(),
                cur.row(),
                cur.attnum(),
                cur.flags(),
                cur.val(),
            ));
        }
        if digest != d.digest() {
            return Err("corrupt scope object: absorbed cells of part do not sum to its digest");
        }
    }
    if let Some(last) = deltas.last()
        && last.off() + last.count() != ncells
    {
        return Err("corrupt scope object: absorbed cells belong to no part");
    }
    Ok(())
}

/// Counts total absorbed rows in granules `[first, first + count)` of `part_gen`.
pub fn absorbed_span_rows<E: AbsorbedEntLike>(
    entries: &[E],
    part_gen: u64,
    first: u32,
    count: u32,
) -> u64 {
    let end = u64::from(first) + u64::from(count);
    let mut total = 0u64;
    let mut i = ent_lower_bound(entries, part_gen, first);
    while i < entries.len() {
        let e = &entries[i];
        if e.part_gen() != part_gen || u64::from(e.granule()) >= end {
            break;
        }
        total += u64::from(e.count());
        i += 1;
    }
    total
}

/// Merges two sorted `u16` row slices `old` and `added` into a newly allocated Vec.
pub fn merge_sorted_u16_rows(old: &[u16], added: &[u16]) -> Vec<u16> {
    let mut merged = Vec::with_capacity(old.len() + added.len());
    let mut x = 0usize;
    let mut y = 0usize;
    while x < old.len() || y < added.len() {
        if y == added.len() || (x < old.len() && old[x] < added[y]) {
            merged.push(old[x]);
            x += 1;
        } else {
            merged.push(added[y]);
            y += 1;
        }
    }
    merged
}

/// Finds the `[start, end)` range of cells belonging to `granule` inside a
/// part's sorted cell slice `part_cells`.
pub fn absorbed_granule_cell_range<C: AbsorbedCellLike>(
    part_cells: &[C],
    granule: u32,
) -> (usize, usize) {
    let lo = part_cells.partition_point(|c| c.granule() < granule);
    let mut end = lo;
    while end < part_cells.len() && part_cells[end].granule() == granule {
        end += 1;
    }
    (lo, end)
}
