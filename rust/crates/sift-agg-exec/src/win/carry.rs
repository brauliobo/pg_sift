//! Safe open-addressing carry table mapping row tags to window target-list Datums
//! with backward-shift deletion (`#![forbid(unsafe_code)]`).
//!
//! Drained from `agg1_exec_ffi/win_carry.rs` (originally `src/agg/win/carry.c`).

use core::mem::size_of;
use sift_abi::agg::SVEC_F64;
use sift_abi::agg::SVEC_I32;
use sift_abi::agg::SVEC_I64;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;

const CARRY_FIRST_SLOTS: usize = 4096;

/// Checks whether `(typid, vec_type)` can be carried directly as a PostgreSQL `Datum`.
#[inline]
#[must_use]
pub const fn win_carry_type_ok(typid: u32, vec_type: u32) -> bool {
    match typid {
        INT2OID | INT4OID | DATEOID => vec_type == SVEC_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => vec_type == SVEC_I64,
        FLOAT8OID => vec_type == SVEC_F64,
        _ => false,
    }
}

/// Open-addressing carry table with backward-shift deletion (no tombstones).
#[derive(Debug)]
pub struct WinCarryTable {
    nvars: usize,
    col_slot: Vec<usize>,
    typid: Vec<u32>,
    slots: usize,
    max_slots: usize,
    live: usize,
    tag: Vec<u64>,
    used: Vec<u8>,
    nulls: Vec<bool>,
    val: Vec<usize>,
}

impl WinCarryTable {
    #[inline]
    const fn slot_bytes(nvars: usize) -> usize {
        size_of::<u64>() + size_of::<u8>() + nvars * (size_of::<usize>() + size_of::<bool>())
    }

    #[inline]
    const fn slot_of(&self, tag: u64) -> usize {
        ((tag.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 20) as usize) & (self.slots - 1)
    }

    /// Creates a new carry table bounded by `max_bytes`.
    #[must_use]
    pub fn new(col_slot: Vec<usize>, typid: Vec<u32>, max_bytes: u64) -> Self {
        let nvars = col_slot.len();
        let sb = Self::slot_bytes(nvars);
        let mut max_slots = 2usize;
        while ((max_slots << 1) as u64).saturating_mul(sb as u64) <= max_bytes
            && (max_slots << 1).saturating_mul(nvars * size_of::<usize>()) <= PG_MAX_ALLOC_SIZE
        {
            max_slots <<= 1;
        }
        let slots = CARRY_FIRST_SLOTS.min(max_slots);
        Self {
            nvars,
            col_slot,
            typid,
            slots,
            max_slots,
            live: 0,
            tag: vec![0; slots],
            used: vec![0; slots],
            nulls: vec![false; slots * nvars],
            val: vec![0; slots * nvars],
        }
    }

    /// Number of carried columns per row.
    #[inline]
    #[must_use]
    pub const fn nvars(&self) -> usize {
        self.nvars
    }

    /// Column slots read from each input batch.
    #[inline]
    #[must_use]
    pub fn col_slots(&self) -> &[usize] {
        &self.col_slot
    }

    /// PostgreSQL type OIDs of carried columns.
    #[inline]
    #[must_use]
    pub fn typids(&self) -> &[u32] {
        &self.typid
    }

    /// Number of live carried rows.
    #[inline]
    #[must_use]
    pub const fn live(&self) -> usize {
        self.live
    }

    /// Ensures load factor `< 0.75`; returns `false` when `max_slots` budget is reached.
    #[inline]
    pub fn ensure_room(&mut self) -> bool {
        if self.live * 4 >= self.slots * 3 {
            if (self.slots << 1) > self.max_slots {
                return false;
            }
            self.grow();
        }
        true
    }

    /// Inserts or replaces row `(tag, vals, nulls)`.
    pub fn insert_slot(&mut self, tag: u64, vals: &[usize], nulls: &[bool]) {
        let mask = self.slots - 1;
        let mut i = self.slot_of(tag);
        while self.used[i] != 0 && self.tag[i] != tag {
            i = (i + 1) & mask;
        }
        if self.used[i] == 0 {
            self.live += 1;
        }
        self.used[i] = 1;
        self.tag[i] = tag;
        let base = i * self.nvars;
        self.nulls[base..base + self.nvars].copy_from_slice(&nulls[..self.nvars]);
        self.val[base..base + self.nvars].copy_from_slice(&vals[..self.nvars]);
    }

    fn grow(&mut self) {
        let old_slots = self.slots;
        let old_tag = core::mem::replace(&mut self.tag, vec![0; old_slots << 1]);
        let old_used = core::mem::replace(&mut self.used, vec![0; old_slots << 1]);
        let old_nulls =
            core::mem::replace(&mut self.nulls, vec![false; (old_slots << 1) * self.nvars]);
        let old_val = core::mem::replace(&mut self.val, vec![0; (old_slots << 1) * self.nvars]);
        self.slots = old_slots << 1;
        self.live = 0;
        let nvars = self.nvars;
        for i in 0..old_slots {
            if old_used[i] != 0 {
                let base = i * nvars;
                self.insert_slot(
                    old_tag[i],
                    &old_val[base..base + nvars],
                    &old_nulls[base..base + nvars],
                );
            }
        }
    }

    /// Retrieves and removes row `tag` via backward-shift deletion.
    pub fn take(&mut self, tag: u64, values: &mut [usize], isnull: &mut [bool]) -> bool {
        let mask = self.slots - 1;
        let mut i = self.slot_of(tag);
        while self.used[i] != 0 && self.tag[i] != tag {
            i = (i + 1) & mask;
        }
        if self.used[i] == 0 {
            return false;
        }
        let nvars = self.nvars;
        let base = i * nvars;
        values[..nvars].copy_from_slice(&self.val[base..base + nvars]);
        isnull[..nvars].copy_from_slice(&self.nulls[base..base + nvars]);

        let mut hole = i;
        let mut j = (i + 1) & mask;
        while self.used[j] != 0 {
            let home = self.slot_of(self.tag[j]);
            if ((j.wrapping_sub(home)) & mask) >= ((j.wrapping_sub(hole)) & mask) {
                self.tag[hole] = self.tag[j];
                let h_base = hole * nvars;
                let j_base = j * nvars;
                self.nulls.copy_within(j_base..j_base + nvars, h_base);
                self.val.copy_within(j_base..j_base + nvars, h_base);
                hole = j;
            }
            j = (j + 1) & mask;
        }
        self.used[hole] = 0;
        self.live -= 1;
        true
    }
}

/// Safe open-addressing hash-table helpers for `SiftWinDict` (`agg1_exec_ffi/win_dict.rs`).
pub fn win_dict_rehash(hashes: &[u64], nht: &mut [u32]) {
    let mask = nht.len() - 1;
    for (c, &h) in hashes.iter().enumerate() {
        let mut slot = (h as usize) & mask;
        while nht[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        nht[slot] = (c + 1) as u32;
    }
}

/// Inserts `code + 1` for hash `h` into open-addressed `ht`.
#[inline]
pub fn win_dict_insert_slot(ht: &mut [u32], h: u64, code: u32) {
    let mask = ht.len() - 1;
    let mut slot = (h as usize) & mask;
    while ht[slot] != 0 {
        slot = (slot + 1) & mask;
    }
    ht[slot] = code + 1;
}

/// Decodes PostgreSQL 1-byte or 4-byte varlena header `(header_len, total_size)`.
#[inline]
#[must_use]
pub const fn pg_varlena_header(hdr4: [u8; 4]) -> (usize, usize) {
    if (hdr4[0] & 1) != 0 {
        (1, (hdr4[0] >> 1) as usize)
    } else {
        (4, (u32::from_ne_bytes(hdr4) >> 2) as usize)
    }
}

/// Probes `ht` for `(h, len)` with custom equality predicate `val_eq(code)`.
pub fn win_dict_probe<F>(
    ht: &[u32],
    hashes: &[u64],
    lens: &[u32],
    h: u64,
    len: u32,
    mut val_eq: F,
) -> Option<u32>
where
    F: FnMut(usize) -> bool,
{
    if ht.is_empty() {
        return None;
    }
    let mask = ht.len() - 1;
    let mut slot = (h as usize) & mask;
    loop {
        let ent = ht[slot];
        if ent == 0 {
            return None;
        }
        let c = (ent - 1) as usize;
        if hashes[c] == h && lens[c] == len && (len == 0 || val_eq(c)) {
            return Some(c as u32);
        }
        slot = (slot + 1) & mask;
    }
}
