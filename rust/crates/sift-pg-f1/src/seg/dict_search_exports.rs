//! Format 1 segment dictionary search FFI entrypoints (`src/col/f1/seg/dict.c` part 2).

use super::dict_search::*;
use crate::abi::bm::SIFT_COL_FORMAT_TSIG;
use crate::core::ctest::{SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_ICONTAINS};
use crate::host::{sift_cseg_dict_asked, sift_cseg_dict_nokeep, sift_cseg_dict_spent};
use crate::seg::core::seg_read_impl;
use crate::seg::dict::{
    cdict_hash_cb, cdict_hash_pos, cdict_hash_slot, cdict_hash_slots, cseg_dict_impl,
    cseg_dict_perm_read_impl, dict_count_nb, look_code_str_impl, seg_dict_look_impl,
};
use crate::seg::{DICT_BLOCK, DICT_PARSE_COST, DictLookC, SiftColSegmentC, seg_corrupt};
use crate::table::col::api::SIFT_COLS_STR;
use crate::table::col::dict::{SiftCDictC, SiftCDictLookC, SiftColValueC};
use crate::table::col::dict_order::{sift_cdict_match, sift_cdict_str};
use crate::table::col::dict_ser::{sift_cdict_hash, sift_cdict_tsig_fill};
use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `look_str` callback.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_look_str(
    look: *const SiftCDictLookC,
    code: u32,
    len: *mut u32,
    out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    let l = look as *mut DictLookC;
    let buf = unsafe { (&mut *l).buf.as_mut_ptr() };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `look_code_str_impl`.
    let p = unsafe { look_code_str_impl(l, code, len, buf)? };
    *out = p;
    Ok(())
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_look_find(
    look: *const SiftCDictLookC,
    s: *const c_char,
    len: u32,
    out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = look as *mut DictLookC;
        let code = if (&*l).hash_at != 0 {
            look_find_hash(l, s, len)?
        } else {
            look_cache(&mut *l);
            let key = if len == 0 {
                &[][..]
            } else {
                let s_u8: *const u8 = s.cast();
                opt_slice(s_u8, len as usize)
            };
            let pos = sorted_bound(l, key, false)?;
            if pos < (&*l).n && sorted_cmp(l, pos, key)? == Ordering::Equal {
                i64::from(look_perm(l, pos)?)
            } else {
                -1
            }
        };
        *out = code;
        Ok(())
    }
}

/// FFI entrypoint for `look_match` callback.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_look_match(
    look: *const SiftCDictLookC,
    op: c_int,
    c: *const SiftColValueC,
    nvals: c_int,
    lut: *mut u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = look as *mut DictLookC;
        if colop_scans(op) {
            let mut passed = 0u32;
            let cnt = look_contains(&mut *l, op, c, nvals, lut, &mut passed)?;
            *out = cnt;
            return Ok(());
        }
        look_cache(&mut *l);
        let (from, to) = sorted_range(l, op, &*c)?;
        let lr = &*l;
        let lut_sl = opt_slice_mut(lut, (lr.n as usize).div_ceil(64));
        let mut codes = [0u32; 1024];
        for pos in (from..to).step_by(codes.len()) {
            let k = (to - pos).min(codes.len() as u32);
            cseg_dict_perm_read_impl(lr, pos, k, codes.as_mut_ptr())?;
            for &code in codes.iter().take(k as usize) {
                if code >= lr.n {
                    return Err(seg_corrupt(format!(
                        "The order of the dictionary of leaf {} names code {code} of {}.",
                        lr.col, lr.n
                    )));
                }
                lut_sl[(code >> 6) as usize] |= 1u64 << (code & 63);
            }
        }
        *out = to - from;
        Ok(())
    }
}

/// FFI entrypoint for `look_match_blocks` callback.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_look_match_blocks(
    look: *const SiftCDictLookC,
    op: c_int,
    c: *const SiftColValueC,
    nvals: c_int,
    lut: *mut u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = look as *mut DictLookC;
        let cnt = if (op as u32) == SIFT_COL_CMP_CONTAINS || (op as u32) == SIFT_COL_CMP_ICONTAINS {
            let mut passed = 0u32;
            look_contains(&mut *l, op, c, nvals, lut, &mut passed)?
        } else {
            let lr = &*l;
            let d = cseg_dict_impl(lr.seg, lr.col)?;
            sift_cdict_match(d, op, c, nvals, lut)
        };
        *out = cnt;
        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_verify_hash(
    seg: *mut SiftColSegmentC,
    col: c_int,
    d: *mut SiftCDictC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = seg_dict_look_impl(seg, col)?;
        let Some(lr) = l.as_ref() else {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} has no hash."
            )));
        };
        if lr.hash_at == 0 {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} has no hash."
            )));
        }
        let n = (&*d).n;
        let ns = cdict_hash_slots(n);
        let cb = cdict_hash_cb(n);
        let mut slot = vec![0u32; ns as usize];

        seg_read_impl(
            seg,
            lr.hash_at,
            (ns as usize) * 4,
            slot.as_mut_ptr().cast(),
        )?;
        let used = slot.iter().filter(|&&x| x != 0).count() as u32;
        if used != n {
            return Err(seg_corrupt(format!(
                "The hash of the dictionary of leaf {col} holds {used} strings, the dictionary {n}."
            )));
        }
        for c in 0..n {
            let mut slen = 0u32;
            let s = sift_cdict_str(d, c, &mut slen);
            let h = sift_cdict_hash(s, slen);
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
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_count_check(
    seg: *mut SiftColSegmentC,
    col: c_int,
    rows: *const u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = &*seg_dict_look_impl(seg, col)?;
        let rows_sl = opt_slice(rows, l.n as usize);
        let nb = dict_count_nb(l.n);
        let mut cum = 0u32;
        let mut vals = [0u32; DICT_BLOCK];
        let mut codes = [0u32; DICT_BLOCK];
        for b in 0..nb {
            let lo = b * (DICT_BLOCK as u32);
            let k = (l.n - lo).min(DICT_BLOCK as u32);
            let mut base = 0u32;
            count_block(l, b, &mut base, &mut vals)?;
            if base != cum {
                return Err(seg_corrupt(format!(
                    "The row counts of the dictionary of leaf {col} start block {b} at {base} rows, not the {cum} before it."
                )));
            }
            cseg_dict_perm_read_impl(l, lo, k, codes.as_mut_ptr())?;
            for i in 0..(k as usize) {
                let code = codes[i];
                if code >= l.n || vals[i] != rows_sl[code as usize] {
                    return Err(seg_corrupt(format!(
                        "The row count of the string at place {} of the dictionary of leaf {col} is not the rows of its code.",
                        lo + (i as u32)
                    )));
                }
                cum += vals[i];
            }
            sift_pg_base::pg::check_interrupts()?;
        }
        let mut last = [0u32; 2];

        seg_read_impl(
            seg,
            l.cum_at + u64::from(nb) * 8,
            8,
            last.as_mut_ptr().cast(),
        )?;
        if last[0] != cum {
            return Err(seg_corrupt(format!(
                "The row counts of the dictionary of leaf {col} end at {} rows, not the {cum} they add up to.",
                last[0]
            )));
        }
        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_dict_places`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_places(
    seg: *mut SiftColSegmentC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    from: &mut u32,
    to: &mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sc = &*(&*seg).schema;
        if opt_slice(sc.cols, sc.ncols as usize)[col as usize].store != SIFT_COLS_STR {
            *out = false;
            return Ok(());
        }
        let l = seg_dict_look_impl(seg, col)?;
        if l.is_null() || !(&*l).searchable {
            *out = false;
            return Ok(());
        }
        let (f, t) = dict_places(l, op, &*c)?;

        *from = f;
        *to = t;
        *out = true;

        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_cseg_dict_count(
    seg: *mut SiftColSegmentC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sc = &*(&*seg).schema;
        if opt_slice(sc.cols, sc.ncols as usize)[col as usize].store != SIFT_COLS_STR {
            *out = false;
            return Ok(());
        }
        let l = seg_dict_look_impl(seg, col)?;
        if l.is_null() || (&*l).cum_at == 0 {
            *out = false;
            return Ok(());
        }
        let (from, to) = dict_places(l, op, &*c)?;
        let c0 = look_cum(&*l, from)?;
        let c1 = look_cum(&*l, to)?;
        if c1 < c0 || u64::from(c1) > (&*seg).entry.ndocs {
            return Err(seg_corrupt(format!(
                "The row counts of the dictionary of leaf {col} are not ascending."
            )));
        }

        *rows = u64::from(c1 - c0);
        *out = true;

        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_dict_search`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_search(
    seg: *mut SiftColSegmentC,
    col: c_int,
    op: c_int,
    out: &mut *mut SiftCDictC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = match super::dict_exports::dict_peek_or_look(seg, col)? {
            super::dict_exports::DictPeekResult::NotStr => {
                *out = ptr::null_mut();
                return Ok(());
            }
            super::dict_exports::DictPeekResult::Cached(d) => {
                *out = d;
                return Ok(());
            }
            super::dict_exports::DictPeekResult::Look(l) => l,
        };
        if !l.is_null() {
            let lr = &mut *l;
            let nokeep = sift_cseg_dict_nokeep(seg.cast(), col);
            let can_in_place = lr.searchable
                || lr.hash_at != 0
                || (colop_scans(op) && lr.blocked && (lr.sig_at != 0 || nokeep));
            if can_in_place {
                let parse_cost = u64::from(lr.n) * DICT_PARSE_COST;
                let under_cost = if lr.hash_at != 0 {
                    let spent = sift_cseg_dict_spent(seg.cast(), col, 0);
                    spent < parse_cost
                } else if !lr.bc.is_null() {
                    let spent = (&*lr.bc).spent;
                    spent < parse_cost
                } else {
                    let asked = sift_cseg_dict_asked(seg.cast(), col);
                    asked <= DICT_PARSE_THRESHOLD
                };
                if under_cost || nokeep {
                    *out = &mut lr.stub;
                    return Ok(());
                }
            }
        }
        let d = cseg_dict_impl(seg, col)?;
        *out = d;
        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_dict_tsig_check(
    seg: *mut SiftColSegmentC,
    col: c_int,
    d: *const SiftCDictC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = seg_dict_look_impl(seg, col)?;
        let Some(lr) = l.as_ref() else {
            return Ok(());
        };
        if lr.sig_at == 0 {
            return Ok(());
        }
        let fmt = (&*seg).entry.format;
        if fmt < SIFT_COL_FORMAT_TSIG {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} has trigram signatures in a segment of column format 1.{fmt}."
            )));
        }
        let bytes =
            (lr.n.div_ceil(DICT_BLOCK as u32) as usize) * (((1u32 << lr.sig_lg) / 8) as usize);
        let mut want = vec![0u8; bytes];
        let mut have = vec![0u8; bytes];

        sift_cdict_tsig_fill(d, lr.sig_lg, want.as_mut_ptr());
        seg_read_impl(seg, lr.sig_at, bytes, have.as_mut_ptr())?;

        if want != have {
            return Err(seg_corrupt(format!(
                "The trigram signatures of the dictionary of leaf {col} are not those of its strings."
            )));
        }
        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_cseg_dict_tsig(
    seg: *mut SiftColSegmentC,
    col: c_int,
    needle: *const c_char,
    len: u32,
    passed: &mut u32,
    total: &mut u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sc = &*(&*seg).schema;
        let l = if opt_slice(sc.cols, sc.ncols as usize)[col as usize].store == SIFT_COLS_STR {
            seg_dict_look_impl(seg, col)?
        } else {
            ptr::null_mut()
        };
        if l.is_null() || (&*l).sig_at == 0 {
            *out = false;
            return Ok(());
        }
        let n = (&*l).n;
        let mut lut = vec![0u64; crate::seg::net::col_nwords(n).max(8)];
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
        let _ = look_contains(
            &mut *l,
            SIFT_COL_CMP_CONTAINS as i32,
            &c,
            1,
            lut.as_mut_ptr(),
            &mut p,
        )?;

        *passed = p;
        *total = n.div_ceil(DICT_BLOCK as u32);
        *out = true;

        Ok(())
    }
}
