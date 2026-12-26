//! Emit, unpack, upsert, and teardown helpers for `SiftCompact` (`src/agg/group/compact.h`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_group::keytab_ops::{
    compact_inline_upsert_key, compact_next_occupied_slot, compact_strk_slot_key,
};
use sift_ht::hash::{hash_bytes, hash1};

use crate::agg::exec::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::agg::exec::group::cmp::{CSiftCompact, cmp_bytes, cmp_free_all};
use crate::agg::exec::hash::table::{
    sift_rs_ht_reserve, sift_rs_ht_upsert_batch, sift_rs_ht_upsert_wide,
};
use crate::c_host::sift_host_free;

use crate::agg::exec::abi::agg::{CAggSet, CSiftAggGroup};
use crate::agg::exec::group::compact::{cmp_count, state_words};
use crate::agg::exec::group::fast::{CSiftInlineKey16, sift_pack_get};
use crate::agg::exec::{
    abi::agg::CAggAcc,
    consts::{SAGG_AVG, SAGG_SUM},
};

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
pub(crate) unsafe fn sift_rs_compact_next_slot(
    c_raw: *const CSiftCompact,
    at: *mut u64,
) -> *const u64 {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_compact_acc(
    g_raw: *const c_void,
    set_raw: *const c_void,
    slot: *const u64,
    acc: *mut CAggAcc,
) {
    // SAFETY: caller guarantees `g_raw`, `set_raw`, `set->cmp`, and `g->spec` are valid.
    let (c, spec) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        let set = &*set_raw.cast::<CAggSet>();
        (&*set.cmp, &*g.spec)
    };
    let naggs = spec.naggs as usize;
    let aggs = spec.agg;
    // SAFETY: reads slot count.
    let count = unsafe { cmp_count(c, slot) } as i64;

    for j in 0..naggs {
        // SAFETY: initializes `acc[j]`.
        let dst = unsafe { &mut *acc.add(j) };
        *dst = CAggAcc {
            n: count,
            v0: 0,
            v1: 0,
            aux: 0,
        };
        // SAFETY: reads `c.word[j]`.
        let wo = unsafe { *c.word.add(j) } as i32;
        if wo >= 0 {
            // SAFETY: reads `spec->agg[j]` and copies state words.
            let a = unsafe { &*aggs.add(j) };
            let words = state_words(a) as usize;
            let kind = a.kind;
            *dst = CAggAcc::default();
            // SAFETY: copies `words` `u64`s into `dst`.
            unsafe {
                ptr::copy_nonoverlapping(
                    slot.add(wo as usize).cast::<u8>(),
                    ptr::from_mut(dst).cast::<u8>(),
                    words * 8,
                );
            }
            if words == 2 && (kind == SAGG_SUM || kind == SAGG_AVG) {
                dst.v1 = if (dst.v0 as i64) < 0 { -1 } else { 0 };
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
    // SAFETY: `c_raw` is valid.
    let c = unsafe { &*c_raw };
    if c.strm {
        // SAFETY: `slot` has 2 words; `c.intern.arena` covers `off..off+len`.
        unsafe {
            let off = (*slot >> 32) as u32;
            let len = *slot.add(1) as u32;
            *p_out = c.intern.arena.add(off as usize);
            *len_out = len;
        }
    } else {
        // SAFETY: `c.intern.str_arr` covers `id`.
        unsafe {
            let entry = &*c.intern.str_arr.add(id as usize);
            *p_out = c.intern.arena.add(entry.off as usize);
            *len_out = entry.len;
        }
    }
}

unsafe fn hbytes_put(
    hb: &mut crate::agg::exec::abi::agg::CSiftHugeBytes,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to shared `hbytes_put_rec`.
    unsafe { crate::agg::exec::group::rec::hbytes_put_rec(hb, data, len, err) }
}

/// Upserts one compact slot's key into `set->ht` (`sift_rs_compact_upsert`).
///
/// # Safety
/// `g_raw`, `set_raw`, `c_raw`, `slot`, `out_slot`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_compact_upsert(
    g_raw: *mut c_void,
    set_raw: *mut c_void,
    c_raw: *const CSiftCompact,
    slot: *const u64,
    out_slot: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `g_raw`, `set_raw`, and `c_raw` are valid.
    let (g, set, c) = unsafe {
        (
            &mut *g_raw.cast::<CSiftAggGroup>(),
            &mut *set_raw.cast::<CAggSet>(),
            &*c_raw,
        )
    };
    let ht: *mut CSiftSaltedHT = &mut set.ht;
    // SAFETY: reserves 1 slot in `ht`.
    let st = unsafe { sift_rs_ht_reserve(ht, 1, err) };
    if !st.is_ok() {
        return st;
    }
    if c.strk < 0 {
        // SAFETY: `slot` has at least `c.kw` readable words.
        let (s0, s1_raw) = unsafe { (*slot, if c.kw > 1 { *slot.add(1) } else { 0 }) };
        let (u64s, h) =
            compact_inline_upsert_key(c.kw, c.cnt_hi, slot == c.null_group.as_ptr(), s0, s1_raw);
        let key = CSiftInlineKey16 { u64s };
        let mut created = 0u32;
        // SAFETY: upserts single inline key into `ht`.
        return unsafe {
            sift_rs_ht_upsert_batch(
                ht,
                &h,
                ptr::from_ref(&key).cast(),
                1,
                out_slot,
                &mut created,
                err,
            )
        };
    }

    let kbuf = &mut g.kbuf;
    kbuf.len = 0;
    let nk = set.nk;
    let mut nulls = 0u64;
    for i in 0..nk {
        let mut x = 0i64;
        // SAFETY: extracts key `i` from `slot`.
        if !unsafe { sift_rs_compact_slot_key(c_raw, slot, i, &mut x) } {
            nulls |= 1u64 << (i as u32);
        } else if i == c.strk {
            let mut p: *const c_char = ptr::null();
            let mut slen = 0u32;
            // SAFETY: extracts text slice.
            unsafe { sift_rs_compact_slot_text(c_raw, slot, x, &mut p, &mut slen) };
            // SAFETY: appends length + bytes to `kbuf`.
            let st = unsafe { hbytes_put(kbuf, slen.to_ne_bytes().as_ptr(), 4, err) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: appends string bytes.
            let st = unsafe { hbytes_put(kbuf, p.cast(), slen as usize, err) };
            if !st.is_ok() {
                return st;
            }
        } else {
            // SAFETY: appends 8-byte integer key.
            let st = unsafe { hbytes_put(kbuf, x.to_ne_bytes().as_ptr(), 8, err) };
            if !st.is_ok() {
                return st;
            }
        }
    }
    // SAFETY: hashes `kbuf` bytes and upserts wide key.
    let gh = hash1(hash_bytes(unsafe { slice::from_raw_parts(kbuf.buf, kbuf.len) }) ^ nulls);
    let mut found = false;
    // SAFETY: upserts wide key into `ht`.
    unsafe {
        sift_rs_ht_upsert_wide(
            ht,
            gh,
            kbuf.buf.cast(),
            kbuf.len as u32,
            nulls,
            false,
            &mut found,
            out_slot,
            err,
        )
    }
}

/// Returns total bytes held by the compact table (`group_compact_bytes`).
///
/// # Safety
/// `set_raw` must be a valid `AggSet *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_compact_bytes(set_raw: *const c_void) -> u64 {
    // SAFETY: reads `set->cmp`.
    let c = unsafe { (*set_raw.cast::<CAggSet>()).cmp };
    if c.is_null() {
        0
    } else {
        // SAFETY: `c` is valid.
        unsafe { cmp_bytes(c) }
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
            sift_host_free(c.code_id.cast());
        }
        if !c.code_ent.is_null() {
            sift_host_free(c.code_ent.cast());
        }
        if !c.rowk.is_null() {
            sift_host_free(c.rowk.cast());
        }
        if !c.word.is_null() {
            sift_host_free(c.word.cast());
        }
        sift_host_free(c_ptr.cast());
    }
    set.cmp = ptr::null_mut();
}
