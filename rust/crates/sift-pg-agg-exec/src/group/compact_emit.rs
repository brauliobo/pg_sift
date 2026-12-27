//! Emit, unpack, upsert, and teardown helpers for `SiftCompact` (`src/agg/gen/gen.h`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_agg_group::keytab::compact_inline_upsert_key;
use sift_agg_group::keytab::compact_next_occupied_slot;
use sift_agg_group::keytab::compact_strk_slot_key;

use crate::abi::vec::CSiftAggSlot64;
use crate::c::sift_host_free;
use crate::group::cmp::{CSiftCompact, cmp_bytes, cmp_free_all};

use crate::abi::agg::CAggAcc;
use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::consts::{SAGG_AVG, SAGG_SUM};
use crate::group::compact::{cmp_count, state_words};
use crate::group::fast::{CSiftInlineKey16, sift_pack_get};

/// Returns the row count of a compact slot (`group_compact_count`).
///
/// # Safety
/// `set_raw` and `slot` must be valid pointers.
pub unsafe extern "C" fn group_compact_count(set_raw: *const c_void, slot: *const u64) -> u64 {
    // SAFETY: reads `set->cmp` and slot count.
    let c = unsafe { &*(*set_raw.cast::<CAggSet>()).cmp };
    // SAFETY: `slot` is valid.
    unsafe { cmp_count(c, slot) }
}

/// Advances a compact table cursor (`sift_rs_compact_next_slot`).
///
/// # Safety
/// `c_raw` and `at` must be valid pointers.
pub unsafe fn sift_rs_compact_next_slot(c_raw: *const CSiftCompact, at: *mut u64) -> *const u64 {
    // SAFETY: `c_raw`, `at`, and `c.tab[..cap*sw]` are valid per caller contract.
    unsafe {
        let c = &*c_raw;
        let cur = *at as usize;
        let cap = c.cap as usize;
        let sw = c.sw as usize;
        let cw = c.cw as usize;
        let cshift = c.cshift as u32;
        if cur < cap && !c.tab.is_null() {
            let tab = slice::from_raw_parts(c.tab, cap * sw);
            if let Some(found) = compact_next_occupied_slot(tab, cap, sw, cw, cshift, cur) {
                *at = (found + 1) as u64;
                return c.tab.add(found * sw);
            }
            *at = cap as u64;
        }
        if (*at as usize) == cap && c.kw == 1 && (c.null_group[cw] >> cshift) != 0 {
            *at = (cap + 1) as u64;
            return c.null_group.as_ptr();
        }
        ptr::null()
    }
}

/// Unpacks compact slot accumulators into `acc[0..naggs]` (`group_compact_acc`).
///
/// # Safety
/// `g_raw`, `set_raw`, `slot`, and `acc` must be valid pointers.
pub unsafe fn group_compact_acc(
    g_raw: *const c_void,
    set_raw: *const c_void,
    slot: *const u64,
    acc: *mut CAggAcc,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (c, spec) = {
            let g = &*g_raw.cast::<CSiftAggGroup>();
            let set = &*set_raw.cast::<CAggSet>();
            (&*set.cmp, &*g.spec)
        };
        let naggs = spec.naggs as usize;
        let aggs = spec.agg;
        let count = cmp_count(c, slot) as i64;

        for j in 0..naggs {
            let dst = &mut *acc.add(j);
            *dst = CAggAcc {
                n: count,
                v0: 0,
                v1: 0,
                aux: 0,
            };
            let wo = (*c.word.add(j)) as i32;
            if wo >= 0 {
                let a = &*aggs.add(j);
                let words = state_words(a) as usize;
                let kind = a.kind;
                *dst = CAggAcc::default();

                ptr::copy_nonoverlapping(
                    slot.add(wo as usize).cast::<u8>(),
                    ptr::from_mut(dst).cast::<u8>(),
                    words * 8,
                );

                if words == 2 && (kind == SAGG_SUM || kind == SAGG_AVG) {
                    dst.v1 = if (dst.v0 as i64) < 0 { -1 } else { 0 };
                }
            }
        }
    }
}

/// Extracts key column `i` from a compact slot (`sift_rs_compact_slot_key`).
///
/// # Safety
/// `c_raw`, `slot`, and `x` must be valid pointers.
pub unsafe extern "C" fn sift_rs_compact_slot_key(
    c_raw: *const CSiftCompact,
    slot: *const u64,
    i: c_int,
    x: *mut i64,
) -> bool {
    // SAFETY: `c_raw`, `slot[..c.kw]`, and `x` are valid per caller contract.
    unsafe {
        let c = &*c_raw;
        if c.kw == 1 {
            *x = *slot as i64;
            return slot != c.null_group.as_ptr();
        }
        if c.strk >= 0 {
            let sw = slice::from_raw_parts(slot, c.kw as usize);
            let (val, non_null) = compact_strk_slot_key(sw, i as usize, c.strk as usize);
            *x = val;
            return non_null;
        }
        let s0 = *slot;
        let s1_raw = *slot.add(1);
        let k = CSiftInlineKey16 {
            u64s: [
                s0,
                if c.cnt_hi {
                    u64::from(s1_raw as u32)
                } else {
                    s1_raw
                },
            ],
        };
        sift_pack_get(&c.pack, &k, i, x)
    }
}

/// Extracts the string slice for a text key in a compact slot (`sift_rs_compact_slot_text`).
///
/// # Safety
/// `c_raw`, `slot`, `p_out`, and `len_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_compact_slot_text(
    c_raw: *const CSiftCompact,
    slot: *const u64,
    id: i64,
    p_out: *mut *const c_char,
    len_out: *mut u32,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &*c_raw;
        if c.strm {
            {
                let off = (*slot >> 32) as u32;
                let len = *slot.add(1) as u32;
                *p_out = c.intern.arena.add(off as usize);
                *len_out = len;
            }
        } else {
            let entry = &*c.intern.str_arr.add(id as usize);
            *p_out = c.intern.arena.add(entry.off as usize);
            *len_out = entry.len;
        }
    }
}

pub(crate) unsafe fn compact_upsert(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    c: &CSiftCompact,
    slot: *const u64,
) -> Result<*mut CSiftAggSlot64, sift_host::SiftError> {
    use crate::hash::table::{reserve, upsert_batch};
    unsafe {
        let ht = &mut (*set).ht;
        reserve(ht, 1)?;
        if c.strk < 0 {
            let second = if c.kw > 1 { *slot.add(1) } else { 0 };
            let (key, hash) = compact_inline_upsert_key(
                c.kw,
                c.cnt_hi,
                slot == c.null_group.as_ptr(),
                *slot,
                second,
            );
            let mut result = ptr::null_mut();
            upsert_batch(ht, &hash, &key, 1, &mut result)?;
            return Ok(result);
        }
        let buf = &raw mut (*g).kbuf;
        (*buf).len = 0;
        let mut nulls = 0;
        for i in 0..(*set).nk {
            let mut value = 0;
            if !sift_rs_compact_slot_key(c, slot, i, &mut value) {
                nulls |= 1u64 << i;
            } else if i == c.strk {
                let mut text = ptr::null();
                let mut len = 0;
                sift_rs_compact_slot_text(c, slot, value, &mut text, &mut len);
                crate::leaf::append_text_key(buf, text.cast(), len)?;
            } else {
                crate::leaf::append_bytes(buf, &value.to_ne_bytes())?;
            }
        }
        crate::spill::group::insert_wide(ht, &*buf, nulls)
    }
}

/// Returns total bytes held by the compact table (`group_compact_bytes`).
///
/// # Safety
/// `set_raw` must be a valid `AggSet *`.
pub unsafe fn group_compact_bytes(set_raw: *const c_void) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = (*set_raw.cast::<CAggSet>()).cmp;
        if c.is_null() { 0 } else { cmp_bytes(c) }
    }
}

/// Frees the compact table attached to `set` (`group_compact_free`).
///
/// # Safety
/// `set_raw` must be a valid `AggSet *`.
pub unsafe extern "C" fn group_compact_free(set_raw: *mut c_void) {
    // SAFETY: `set_raw` points to a valid `CAggSet`.
    let set = unsafe { &mut *set_raw.cast::<CAggSet>() };
    let c_ptr = set.cmp;
    if c_ptr.is_null() {
        return;
    }
    // SAFETY: `c_ptr` is valid and owns all its sub-allocations.
    unsafe {
        cmp_free_all(c_ptr);
        let c = &*c_ptr;
        if !c.emit_acc.is_null() {
            sift_host_free(c.emit_acc);
        }
        if !c.code_id.is_null() {
            sift_host_free(c.code_id);
        }
        if !c.code_ent.is_null() {
            sift_host_free(c.code_ent);
        }
        if !c.rowk.is_null() {
            sift_host_free(c.rowk);
        }
        if !c.word.is_null() {
            sift_host_free(c.word);
        }
        sift_host_free(c_ptr);
    }
    set.cmp = ptr::null_mut();
}
