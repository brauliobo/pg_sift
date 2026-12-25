//! Format 1 segment dictionary search FFI entrypoints (`src/col/f1/seg/dict.c` part 2).

use super::dict_search::*;
use crate::am_table_ffi::col_api::SIFT_COLS_STR;
use crate::am_table_ffi::f1_dict::{SiftCDictC, SiftCDictLookC, SiftColValueC};
use crate::am_table_ffi::f1_dict_order::{sift_cdict_match, sift_cdict_str};
use crate::am_table_ffi::f1_dict_ser::{sift_cdict_hash, sift_cdict_tsig_fill};
use crate::c_host::sift_host_check_interrupts;
use crate::flip2_f1::ctest::{SIFT_COLOP_CONTAINS, SIFT_COLOP_ICONTAINS};
use crate::flip7_core_root::col_dictcache_api::{
    sift_cseg_dict_asked, sift_cseg_dict_nokeep, sift_cseg_dict_spent,
};
use crate::r3_f1_bm_ffi::abi::SIFT_COL_FORMAT_TSIG;
use crate::r3_f1_bm_ffi::seg::dict::{
    cdict_hash_cb, cdict_hash_pos, cdict_hash_slot, cdict_hash_slots, cseg_dict_impl,
    cseg_dict_perm_read_impl, dict_count_nb, look_code_str_impl, seg_dict_look_impl,
};
use crate::r3_f1_bm_ffi::seg::seg_core::seg_read_impl;
use crate::r3_f1_bm_ffi::seg::{
    DICT_BLOCK, DICT_PARSE_COST, DictLookC, SiftColSegmentC, seg_corrupt,
};
use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `look_str` callback.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_look_str(
    look: *const SiftCDictLookC,
    code: u32,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let l = look as *mut DictLookC;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_code_str_impl`.
        let p = unsafe { look_code_str_impl(l, code, len, (*l).buf.as_mut_ptr())? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `seg_look_find` callback.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_look_find(
    look: *const SiftCDictLookC,
    s: *const c_char,
    len: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let l = look as *mut DictLookC;
        // SAFETY: `l` is valid and non-null per caller contract.
        let code = if unsafe { (*l).hash_at } != 0 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_find_hash`.
            unsafe { look_find_hash(l, s, len)? }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_cache`.
            unsafe { look_cache(l) };
            let key = if len == 0 {
                &[][..]
            } else {
                // SAFETY: `s.cast::<u8>()` is valid and readable for the slice length.
                unsafe { core::slice::from_raw_parts(s.cast::<u8>(), len as usize) }
            };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_bound`.
            let pos = unsafe { sorted_bound(l, key, false)? };
            // SAFETY: `l` is valid and non-null per caller contract.
            if pos < unsafe { (*l).n } && unsafe { sorted_cmp(l, pos, key)? } == Ordering::Equal {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_perm`.
                i64::from(unsafe { look_perm(l, pos)? })
            } else {
                -1
            }
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = code };
        Ok(())
    })
}

/// FFI entrypoint for `look_match` callback.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_look_match(
    look: *const SiftCDictLookC,
    op: c_int,
    c: *const SiftColValueC,
    nvals: c_int,
    lut: *mut u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let l = look as *mut DictLookC;
        if colop_scans(op) {
            let mut passed = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_contains`.
            let cnt = unsafe { look_contains(l, op, c, nvals, lut, &mut passed)? };
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = cnt };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_cache`.
        unsafe { look_cache(l) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sorted_range`.
        let (from, to) = unsafe { sorted_range(l, op, &*c)? };
        // SAFETY: `l` is valid and properly aligned per caller contract.
        let lr = unsafe { &*l };
        let mut codes = [0u32; 1024];
        let mut pos = from;
        while pos < to {
            let k = (to - pos).min(1024);
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_perm_read_impl`.
            unsafe { cseg_dict_perm_read_impl(l, pos, k, codes.as_mut_ptr())? };
            for &code in codes.iter().take(k as usize) {
                if code >= lr.n {
                    return Err(seg_corrupt(format!(
                        "The order of the dictionary of leaf {} names code {code} of {}.",
                        lr.col, lr.n
                    )));
                }
                // SAFETY: `lut.add` is valid and within bounds per caller contract.
                unsafe { *lut.add((code >> 6) as usize) |= 1u64 << (code & 63) };
            }
            pos += k;
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = to - from };
        Ok(())
    })
}

/// FFI entrypoint for `look_match_blocks` callback.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_look_match_blocks(
    look: *const SiftCDictLookC,
    op: c_int,
    c: *const SiftColValueC,
    nvals: c_int,
    lut: *mut u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let l = look as *mut DictLookC;
        let cnt = if (op as u32) == SIFT_COLOP_CONTAINS || (op as u32) == SIFT_COLOP_ICONTAINS {
            let mut passed = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_contains`.
            unsafe { look_contains(l, op, c, nvals, lut, &mut passed)? }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
            let d = unsafe { cseg_dict_impl((*l).seg, (*l).col)? };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_match`.
            unsafe { sift_cdict_match(d, op, c, nvals, lut) }
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = cnt };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_verify_hash`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dict_verify_hash(
    seg: *mut SiftColSegmentC,
    col: c_int,
    d: *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
        let l = unsafe { seg_dict_look_impl(seg, col)? };
        // SAFETY: `l` is valid and non-null per caller contract.
        if l.is_null() || unsafe { (*l).hash_at } == 0 {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} has no hash."
            )));
        }
        // SAFETY: `d` is valid and non-null per caller contract.
        let n = unsafe { (*d).n };
        let ns = cdict_hash_slots(n);
        let cb = cdict_hash_cb(n);
        let mut slot = vec![0u32; ns as usize];
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
        unsafe {
            seg_read_impl(
                seg,
                (*l).hash_at,
                (ns as usize) * 4,
                slot.as_mut_ptr().cast(),
            )?
        };
        let used = slot.iter().filter(|&&x| x != 0).count() as u32;
        if used != n {
            return Err(seg_corrupt(format!(
                "The hash of the dictionary of leaf {col} holds {used} strings, the dictionary {n}."
            )));
        }
        for c in 0..n {
            let mut slen = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_str`.
            let s = unsafe { sift_cdict_str(d, c, &mut slen) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_hash`.
            let h = unsafe { sift_cdict_hash(s, slen) };
            let want = cdict_hash_slot(h, cb, c);
            let mut i = cdict_hash_pos(h, ns);
            while slot[i as usize] != 0 && slot[i as usize] != want {
                i = if i + 1 == ns { 0 } else { i + 1 };
            }
            if slot[i as usize] == 0 {
                return Err(seg_corrupt(format!(
                    "The hash of the dictionary of leaf {col} does not hold code {c}."
                )));
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_count_check`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dict_count_check(
    seg: *mut SiftColSegmentC,
    col: c_int,
    rows: *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
        let l = unsafe { &*seg_dict_look_impl(seg, col)? };
        let nb = dict_count_nb(l.n);
        let mut cum = 0u32;
        let mut vals = [0u32; DICT_BLOCK];
        let mut codes = [0u32; DICT_BLOCK];
        for b in 0..nb {
            let lo = b * (DICT_BLOCK as u32);
            let k = (l.n - lo).min(DICT_BLOCK as u32);
            let mut base = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `count_block`.
            unsafe { count_block(l, b, &mut base, &mut vals)? };
            if base != cum {
                return Err(seg_corrupt(format!(
                    "The row counts of the dictionary of leaf {col} start block {b} at {base} rows, not the {cum} before it."
                )));
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_perm_read_impl`.
            unsafe { cseg_dict_perm_read_impl(l, lo, k, codes.as_mut_ptr())? };
            for i in 0..(k as usize) {
                let code = codes[i];
                // SAFETY: `rows.add` is valid and within bounds per caller contract.
                if code >= l.n || vals[i] != unsafe { *rows.add(code as usize) } {
                    return Err(seg_corrupt(format!(
                        "The row count of the string at place {} of the dictionary of leaf {col} is not the rows of its code.",
                        lo + (i as u32)
                    )));
                }
                cum += vals[i];
            }
            // SAFETY: checks interrupts.
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_host_check_interrupts`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
        }
        let mut last = [0u32; 2];
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
        unsafe {
            seg_read_impl(
                seg,
                l.cum_at + u64::from(nb) * 8,
                8,
                last.as_mut_ptr().cast(),
            )?
        };
        if last[0] != cum {
            return Err(seg_corrupt(format!(
                "The row counts of the dictionary of leaf {col} end at {} rows, not the {cum} they add up to.",
                last[0]
            )));
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_places`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dict_places(
    seg: *mut SiftColSegmentC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    from: *mut u32,
    to: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and non-null per caller contract.
        if unsafe { (*(*(*seg).schema).cols.add(col as usize)).store } != SIFT_COLS_STR {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
        let l = unsafe { seg_dict_look_impl(seg, col)? };
        // SAFETY: `l` is valid and non-null per caller contract.
        if l.is_null() || !unsafe { (*l).searchable } {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `dict_places`.
        let (f, t) = unsafe { dict_places(l, op, &*c)? };
        // SAFETY: `from` is valid and within bounds per caller contract.
        unsafe {
            *from = f;
            *to = t;
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_count`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dict_count(
    seg: *mut SiftColSegmentC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and non-null per caller contract.
        if unsafe { (*(*(*seg).schema).cols.add(col as usize)).store } != SIFT_COLS_STR {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
        let l = unsafe { seg_dict_look_impl(seg, col)? };
        // SAFETY: `l` is valid and non-null per caller contract.
        if l.is_null() || unsafe { (*l).cum_at } == 0 {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `dict_places`.
        let (from, to) = unsafe { dict_places(l, op, &*c)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_cum`.
        let c0 = unsafe { look_cum(&*l, from)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_cum`.
        let c1 = unsafe { look_cum(&*l, to)? };
        // SAFETY: `seg` is valid and non-null per caller contract.
        if c1 < c0 || u64::from(c1) > unsafe { (*seg).entry.ndocs } {
            return Err(seg_corrupt(format!(
                "The row counts of the dictionary of leaf {col} are not ascending."
            )));
        }
        // SAFETY: `rows` is valid and within bounds per caller contract.
        unsafe {
            *rows = u64::from(c1 - c0);
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_search`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dict_search(
    seg: *mut SiftColSegmentC,
    col: c_int,
    op: c_int,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: peeks cached dict or opens lazy lookup.
        let l = match unsafe { super::dict_ffi::dict_peek_or_look(seg, col)? } {
            super::dict_ffi::DictPeekResult::NotStr => {
                // SAFETY: `out` is valid.
                unsafe { *out = ptr::null_mut() };
                return Ok(());
            }
            super::dict_ffi::DictPeekResult::Cached(d) => {
                // SAFETY: `out` is valid.
                unsafe { *out = d };
                return Ok(());
            }
            super::dict_ffi::DictPeekResult::Look(l) => l,
        };
        if !l.is_null() {
            // SAFETY: `l` is valid and properly aligned per caller contract.
            let lr = unsafe { &mut *l };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cseg_dict_nokeep`.
            let nokeep = unsafe { sift_cseg_dict_nokeep(seg.cast(), col) };
            let can_in_place = lr.searchable
                || lr.hash_at != 0
                || (colop_scans(op) && lr.blocked && (lr.sig_at != 0 || nokeep));
            if can_in_place {
                let parse_cost = u64::from(lr.n) * DICT_PARSE_COST;
                let under_cost = if lr.hash_at != 0 {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cseg_dict_spent`.
                    let spent = unsafe { sift_cseg_dict_spent(seg.cast(), col, 0) };
                    spent < parse_cost
                } else if !lr.bc.is_null() {
                    // SAFETY: `lr.bc` is valid and non-null per caller contract.
                    let spent = unsafe { (*lr.bc).spent };
                    spent < parse_cost
                } else {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cseg_dict_asked`.
                    let asked = unsafe { sift_cseg_dict_asked(seg.cast(), col) };
                    asked <= DICT_PARSE_AFTER
                };
                if under_cost || nokeep {
                    // SAFETY: `out` is valid and within bounds per caller contract.
                    unsafe { *out = &mut lr.stub };
                    return Ok(());
                }
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
        let d = unsafe { cseg_dict_impl(seg, col)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = d };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_tsig_check`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dict_tsig_check(
    seg: *mut SiftColSegmentC,
    col: c_int,
    d: *const SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
        let l = unsafe { seg_dict_look_impl(seg, col)? };
        // SAFETY: `l` is valid and non-null per caller contract.
        if l.is_null() || unsafe { (*l).sig_at } == 0 {
            return Ok(());
        }
        // SAFETY: `l` is valid and properly aligned per caller contract.
        let lr = unsafe { &*l };
        // SAFETY: `seg` is valid and non-null per caller contract.
        let fmt = unsafe { (*seg).entry.format };
        if fmt < SIFT_COL_FORMAT_TSIG {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} has trigram signatures in a segment of column format 1.{fmt}."
            )));
        }
        let bytes =
            (lr.n.div_ceil(DICT_BLOCK as u32) as usize) * (((1u32 << lr.sig_lg) / 8) as usize);
        let mut want = vec![0u8; bytes];
        let mut have = vec![0u8; bytes];
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_tsig_fill`, `seg_read_impl`.
        unsafe {
            sift_cdict_tsig_fill(d, lr.sig_lg, want.as_mut_ptr());
            seg_read_impl(seg, lr.sig_at, bytes, have.as_mut_ptr())?;
        }
        if want != have {
            return Err(seg_corrupt(format!(
                "The trigram signatures of the dictionary of leaf {col} are not those of its strings."
            )));
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dict_tsig`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dict_tsig(
    seg: *mut SiftColSegmentC,
    col: c_int,
    needle: *const c_char,
    len: u32,
    passed: *mut u32,
    total: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid and non-null per caller contract.
        let l = if unsafe { (*(*(*seg).schema).cols.add(col as usize)).store } == SIFT_COLS_STR {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_dict_look_impl`.
            unsafe { seg_dict_look_impl(seg, col)? }
        } else {
            ptr::null_mut()
        };
        // SAFETY: `l` is valid and non-null per caller contract.
        if l.is_null() || unsafe { (*l).sig_at } == 0 {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `l` is valid and non-null per caller contract.
        let n = unsafe { (*l).n };
        let mut lut = vec![0u64; crate::r3_f1_bm_ffi::seg::net::col_nwords(n).max(8)];
        let c = SiftColValueC {
            v: needle as usize,
            len,
            lo: 0,
            isnull: false,
            overflow: false,
            xp: ptr::null(),
            xplen: 0,
            tag: 0,
        };
        let mut p = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_contains`.
        let _ = unsafe {
            look_contains(
                l,
                SIFT_COLOP_CONTAINS as c_int,
                &c,
                1,
                lut.as_mut_ptr(),
                &mut p,
            )?
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `div_ceil`.
        unsafe {
            *passed = p;
            *total = n.div_ceil(DICT_BLOCK as u32);
            *out = true;
        }
        Ok(())
    })
}
