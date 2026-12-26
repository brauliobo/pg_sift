//! Live C-ABI export for `src/agg/group/cmp.h` (`sstr_batch`), replacing
//! `src/agg/group/str.c` (86 LOC).
//!
//! Thin FFI boundary delegating hashing/probing to `#![forbid(unsafe_code)]`
//! `sift_agg_group::keytab_ops`.

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_agg_group::keytab_ops::{
    compact_str_find_off, compact_str_probe, compact_str_tag, hash_dict32_compact_batch,
};

use crate::agg::exec::abi::vec::{CSiftStrView, CSiftVec, SVEC_DICT32};

use crate::agg::exec::abi::vec::CSiftGranuleDict;
use crate::agg::exec::group::cmp::{CSiftCompact, sstr_put};

#[inline]
pub(crate) unsafe fn sstr_upsert(c: &mut CSiftCompact, h32: u32, bytes: &[u8]) -> *mut u64 {
    let tab_words = (c.cap as usize) * 2;
    let arena_used = c.intern.used;
    // SAFETY: `c.tab` has `2 * c.cap` words; `c.intern.arena` has `arena_used` readable bytes.
    let (base, is_empty) = unsafe {
        let tab = slice::from_raw_parts(c.tab, tab_words);
        let arena = if arena_used == 0 || c.intern.arena.is_null() {
            &[]
        } else {
            slice::from_raw_parts(c.intern.arena.cast::<u8>(), arena_used)
        };
        compact_str_probe(
            tab,
            c.mask,
            c.cw as usize,
            c.cshift as u32,
            arena,
            h32,
            bytes,
        )
    };
    if is_empty {
        let off = c.intern.used as u64;
        // SAFETY: appends string bytes into intern arena.
        if !unsafe { sstr_put(c, bytes.as_ptr().cast(), bytes.len() as u32) } {
            return ptr::null_mut();
        }
        // SAFETY: initializes slot `base` with `(h32 | off<<32, len)`.
        unsafe {
            let s = c.tab.add(base);
            *s = u64::from(h32) | (off << 32);
            *s.add(1) = bytes.len() as u64;
        }
        c.count += 1;
    }
    // SAFETY: `base < tab_words`.
    unsafe { c.tab.add(base) }
}

/// Inserts `n` rows from text vector `kv` into single-text-key `SiftCompact` (`sstr_batch`).
///
/// # Safety
/// `c`, `g_raw` (`SiftAggGroup *`), and `kv` must be valid pointers.
pub unsafe extern "C" fn sstr_batch(
    c: *mut CSiftCompact,
    g_raw: *mut c_void,
    kv: *const CSiftVec,
    n: u16,
) {
    let n_u = usize::from(n);
    // SAFETY: caller guarantees valid `c`, `g_raw` (`sel` at 1472, `hash` at 5584), and `kv`.
    let (t, vec, sel, hashes) = unsafe {
        let g_base = g_raw.cast::<u8>();
        (
            &mut *c,
            &*kv,
            slice::from_raw_parts(g_base.add(1472).cast::<u16>(), n_u),
            slice::from_raw_parts_mut(g_base.add(5584).cast::<u64>(), n_u),
        )
    };
    let max_row = sel
        .iter()
        .copied()
        .map(usize::from)
        .max()
        .map_or(0, |m| m + 1);
    let valid_words = max_row.div_ceil(64);
    let valid = if vec.all_valid || vec.valid.is_null() || valid_words == 0 {
        None
    } else {
        // SAFETY: `vec.valid` covers `valid_words` `u64`s.
        Some(unsafe { slice::from_raw_parts(vec.valid, valid_words) })
    };

    if vec.r#type == SVEC_DICT32 {
        // SAFETY: `vec.dict`, `vec.data`, and `t.code_ent` cover dictionary and row bounds.
        let (codes, dict_off, dict_bytes, code_ent) = unsafe {
            let dict = &*vec.dict.cast::<CSiftGranuleDict>();
            let dn = dict.n as usize;
            let off = slice::from_raw_parts(dict.off, dn + 1);
            let total = off[dn] as usize;
            let bytes = if total == 0 || dict.bytes.is_null() {
                &[]
            } else {
                slice::from_raw_parts(dict.bytes.cast::<u8>(), total)
            };
            let codes = slice::from_raw_parts(vec.data.cast::<u32>(), max_row);
            let code_ent = slice::from_raw_parts_mut(t.code_ent, dn);
            (codes, off, bytes, code_ent)
        };
        hash_dict32_compact_batch(
            sel,
            vec.all_valid,
            valid,
            codes,
            dict_off,
            dict_bytes,
            code_ent,
            hashes,
        );
        let cw = t.cw as usize;
        let cshift = t.cshift as u32;
        let cinc = t.cinc;
        for (k, &h) in hashes.iter().enumerate() {
            let s = if h == 0 {
                t.null_group.as_mut_ptr()
            } else {
                let h32 = h as u32;
                let code = codes[usize::from(sel[k])] as usize;
                let ent = code_ent[code];
                if (ent >> 32) != 0 {
                    // SAFETY: `t.tab` has `2 * t.cap` words; finds cached slot.
                    let base = unsafe {
                        let tab = slice::from_raw_parts(t.tab, (t.cap as usize) * 2);
                        compact_str_find_off(tab, t.mask, cw, cshift, h32, ((ent >> 32) as u32) - 1)
                    };
                    // SAFETY: `base < 2 * t.cap`.
                    unsafe { t.tab.add(base) }
                } else {
                    let off = dict_off[code] as usize;
                    let next = dict_off[code + 1] as usize;
                    // SAFETY: upserts dictionary string and caches its arena offset.
                    let slot = unsafe { sstr_upsert(t, h32, &dict_bytes[off..next]) };
                    // SAFETY: `slot` is valid and non-null.
                    let sl_off = (unsafe { *slot } >> 32) as u32;
                    code_ent[code] = u64::from(h32) | (u64::from(sl_off + 1) << 32);
                    t.map_filled += 1;
                    slot
                }
            };
            // SAFETY: increments slot count word `cw`.
            unsafe { *s.add(cw) = (*s.add(cw)).wrapping_add(cinc) };
        }
        return;
    }

    // SAFETY: `vec.data` holds `max_row` `CSiftStrView` lanes.
    let views = unsafe { slice::from_raw_parts(vec.data.cast::<CSiftStrView>(), max_row) };
    for (k, &r16) in sel.iter().enumerate() {
        let r = usize::from(r16);
        let is_valid = vec.all_valid || valid.is_some_and(|v| ((v[r >> 6] >> (r & 63)) & 1) != 0);
        if !is_valid {
            hashes[k] = 0;
            continue;
        }
        // SAFETY: `views[r]` bytes are valid.
        let bytes = unsafe { views[r].as_bytes() };
        hashes[k] = u64::from(compact_str_tag(bytes));
    }
    let cw = t.cw as usize;
    let cinc = t.cinc;
    for (k, &h) in hashes.iter().enumerate() {
        let s = if h == 0 {
            t.null_group.as_mut_ptr()
        } else {
            let r = usize::from(sel[k]);
            // SAFETY: `views[r]` bytes are valid and `sstr_upsert` returns a valid slot.
            unsafe {
                let bytes = views[r].as_bytes();
                sstr_upsert(t, h as u32, bytes)
            }
        };
        // SAFETY: increments slot count word `cw`.
        unsafe { *s.add(cw) = (*s.add(cw)).wrapping_add(cinc) };
    }
}
