//! Safe hash/probe helpers for worker `SiftKeyTab` and single-string `SiftCompact` tables
//! (`#![forbid(unsafe_code)]`).
//!

use sift_ht::hash::{du64_mix, hash_lenpfx, hash1};

/// Sentinel length denoting a SQL NULL string key in parallel key tables.
pub const STR_NULL_LEN: u32 = u32::MAX;
/// Number of header `u64` words preceding key words in each `SiftKeyTab` entry.
pub const KEY_HEAD_WORDS: usize = 3;

/// Computes the 64-bit hash of a worker `SiftKeyTab` key (`sift_key_hash`).
#[must_use]
pub fn keytab_hash_key(words: &[u64], str_col: bool, str_bytes: Option<&[u8]>) -> u64 {
    let mut h = 0u64;
    for &word in words {
        h = du64_mix(h.wrapping_add(word).wrapping_add(0x9e37_79b9_7f4a_7c15));
    }
    if str_col {
        let shash = match str_bytes {
            None => 0x517c_c1b7_2722_0a95,
            Some(bytes) => hash_lenpfx(bytes),
        };
        hash1(h ^ shash)
    } else {
        h
    }
}

/// Extracts the 0-based entry index from an occupied slot word (`s != 0`).
#[inline]
#[must_use]
pub(crate) const fn keytab_slot_id(s: u64) -> u32 {
    (s as u32) - 1
}

/// Packs `(hash_hi32, id + 1)` into a `SiftKeyTab` slot word.
#[inline]
#[must_use]
pub const fn keytab_slot_of(h: u64, id: u32) -> u64 {
    (h & !0xffff_ffffu64) | ((id + 1) as u64)
}

/// Finds the first empty slot in `slots` starting at `h & (slots.len() - 1)`.
#[inline]
#[must_use]
pub fn keytab_find_empty(slots: &[u64], h: u64) -> usize {
    let mask = (slots.len() - 1) as u64;
    let mut j = h & mask;
    while slots[j as usize] != 0 {
        j = (j + 1) & mask;
    }
    j as usize
}

/// Rehashes `count` entries (each `ew` words, hash at word 0) into a freshly zeroed `slots` table.
pub fn keytab_rehash_slots(ents: &[u64], ew: usize, count: u32, slots: &mut [u64]) {
    for id in 0..count {
        let h = ents[(id as usize) * ew];
        let pos = keytab_find_empty(slots, h);
        slots[pos] = keytab_slot_of(h, id);
    }
}

/// Probes `slots` for an entry matching `(h, key_words, str_len)` and invokes `str_eq`
/// when `str_len` is a non-empty non-null string.
pub fn keytab_probe<F>(
    slots: &[u64],
    ents: &[u64],
    ew: usize,
    h: u64,
    key_words: &[u64],
    str_len: u32,
    mut str_eq: F,
) -> Option<u32>
where
    F: FnMut(u64) -> bool,
{
    let mask = (slots.len() - 1) as u64;
    let mut j = h & mask;
    let hi = (h >> 32) as u32;
    loop {
        let s = slots[j as usize];
        if s == 0 {
            return None;
        }
        if (s >> 32) as u32 == hi {
            let id = keytab_slot_id(s);
            let base = (id as usize) * ew;
            let mut diff = ents[base] ^ h;
            for (i, &kw) in key_words.iter().enumerate() {
                diff |= ents[base + KEY_HEAD_WORDS + i] ^ kw;
            }
            if diff == 0 {
                let elen = ents[base + 2] as u32;
                if elen == str_len
                    && (str_len == 0 || str_len == STR_NULL_LEN || str_eq(ents[base + 1]))
                {
                    return Some(id);
                }
            }
        }
        j = (j + 1) & mask;
    }
}

/// Non-zero 32-bit compact string hash tag (`cmp_h32`).
#[inline]
#[must_use]
pub const fn compact_str_h32(h: u64) -> u32 {
    let lo = h as u32;
    if lo != 0 { lo } else { 1 }
}

/// Computes compact string hash tag for `bytes`.
#[inline]
#[must_use]
pub fn compact_str_tag(bytes: &[u8]) -> u32 {
    compact_str_h32(hash1(hash_lenpfx(bytes)))
}

#[derive(Debug)]
pub struct HashDict32CompactBatchArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub sel: &'a0 [u16],
    pub all_valid: bool,
    pub valid: Option<&'a1 [u64]>,
    pub codes: &'a2 [u32],
    pub dict_off: &'a3 [u32],
    pub dict_bytes: &'a4 [u8],
    pub code_ent: &'a5 mut [u64],
    pub hashes: &'a6 mut [u64],
}
/// Hashes a `DICT32` batch into `hashes`, caching computed `h32` tags in `code_ent`.
pub fn hash_dict32_compact_batch(
    HashDict32CompactBatchArgs {
        sel,
        all_valid,
        valid,
        codes,
        dict_off,
        dict_bytes,
        code_ent,
        hashes,
    }: HashDict32CompactBatchArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    for (k, &r16) in sel.iter().enumerate() {
        let r = usize::from(r16);
        let is_valid = all_valid || valid.is_some_and(|v| ((v[r >> 6] >> (r & 63)) & 1) != 0);
        if !is_valid {
            hashes[k] = 0;
            continue;
        }
        let code = codes[r] as usize;
        let ent = code_ent[code];
        let h32 = if ent == 0 {
            let off = dict_off[code] as usize;
            let next = dict_off[code + 1] as usize;
            let h = compact_str_tag(&dict_bytes[off..next]);
            code_ent[code] = u64::from(h);
            h
        } else {
            ent as u32
        };
        hashes[k] = u64::from(h32);
    }
}

/// Finds an existing slot index (`0..cap`) in compact string table `tab` by `(h32, arena_off)`.
#[must_use]
pub fn compact_str_find_off(
    tab: &[u64],
    mask: u64,
    cw: usize,
    cshift: u32,
    h32: u32,
    off: u32,
) -> usize {
    let mut i = u64::from(h32) & mask;
    loop {
        let base = (i as usize) * 2;
        let w0 = tab[base];
        let cnt = tab[base + cw] >> cshift;
        if (w0 as u32) == h32 && ((w0 >> 32) as u32) == off && cnt != 0 {
            return base;
        }
        i = (i + 1) & mask;
    }
}

/// Probes compact string table `tab` for `(h32, bytes)`, returning `(slot_word_offset, is_empty)`.
#[must_use]
pub fn compact_str_probe(
    tab: &[u64],
    mask: u64,
    cw: usize,
    cshift: u32,
    arena: &[u8],
    h32: u32,
    bytes: &[u8],
) -> (usize, bool) {
    let len = bytes.len() as u32;
    let mut i = u64::from(h32) & mask;
    loop {
        let base = (i as usize) * 2;
        if (tab[base + cw] >> cshift) == 0 {
            return (base, true);
        }
        let w0 = tab[base];
        let w1 = tab[base + 1];
        if (w0 as u32) == h32 && (w1 as u32) == len {
            let off = (w0 >> 32) as usize;
            if len == 0 || &arena[off..off + (len as usize)] == bytes {
                return (base, false);
            }
        }
        i = (i + 1) & mask;
    }
}

/// Finds the next occupied slot index (`cur..cap`) in `SiftCompact.tab` where
/// `(tab[idx * sw + cw] >> cshift) != 0`. Returns `Some(idx)` or `None`.
#[must_use]
pub fn compact_next_occupied_slot(
    tab: &[u64],
    cap: usize,
    sw: usize,
    cw: usize,
    cshift: u32,
    start: usize,
) -> Option<usize> {
    (start..cap).find(|&cur| (tab[cur * sw + cw] >> cshift) != 0)
}

/// Decodes key word `idx` from a string-keyed compact slot (`c.strk >= 0`).
/// Returns `(value, is_non_null)`.
#[inline]
#[must_use]
pub const fn compact_strk_slot_key(slot: &[u64], idx: usize, strk: usize) -> (i64, bool) {
    let wi = slot[idx];
    let ws = slot[strk];
    let val = if idx == strk {
        (wi & (u32::MAX as u64)) as i64
    } else {
        wi as i64
    };
    let non_null = ((ws >> (32 + idx)) & 1) == 0;
    (val, non_null)
}

/// Computes inline `(u64s, hash)` for upserting a non-string compact slot into `SiftSaltedHT`.
#[inline]
#[must_use]
pub const fn compact_inline_upsert_key(
    kw: i32,
    cnt_hi: bool,
    is_null_group: bool,
    s0: u64,
    s1_raw: u64,
) -> ([u64; 2], u64) {
    if kw == 1 {
        let x = if is_null_group { 0 } else { s0 };
        ([x, if is_null_group { 1 } else { 0 }], hash1(x))
    } else {
        let s1 = if cnt_hi { s1_raw as u32 as u64 } else { s1_raw };
        ([s0, s1], hash1(s0 ^ hash1(s1)))
    }
}

/// Inserts a non-zero `u64` into an open-addressed `SiftDistSet` cell slice.
/// Returns `true` if newly inserted.
#[inline]
pub fn dist_cells_insert_u64(cells: &mut [u64], v: u64) -> bool {
    let mask = (cells.len() - 1) as u32;
    let mut i = (hash1(v) as u32) & mask;
    while cells[i as usize] != 0 {
        if cells[i as usize] == v {
            return false;
        }
        i = (i + 1) & mask;
    }
    cells[i as usize] = v;
    true
}

/// Advances `*pos` to the next occupied `SiftDistSet` cell or zero sentinel.
#[inline]
pub fn dist_cells_next_u64(cells: &[u64], has_zero: bool, pos: &mut u32) -> Option<u64> {
    let cap = cells.len() as u32;
    while *pos < cap {
        let cv = cells[*pos as usize];
        *pos += 1;
        if cv != 0 {
            return Some(cv);
        }
    }
    if *pos == cap {
        *pos += 1;
        if has_zero {
            return Some(0);
        }
    }
    None
}

/// Advances `*pos` to the next non-zero wide entry cell handle in `SiftDistSet`.
#[inline]
pub fn dist_cells_next_wide(cells: &[u64], pos: &mut u32) -> Option<u64> {
    let cap = cells.len() as u32;
    while *pos < cap {
        let cv = cells[*pos as usize];
        *pos += 1;
        if cv != 0 {
            return Some(cv);
        }
    }
    None
}
