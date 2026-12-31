//! Format 1 segment dictionary search operations and callback entrypoints.

use super::dict_exports::{DictPeekResult, dict_peek_or_look};
use super::dict_search::*;
use crate::abi::bm::SIFT_COL_FORMAT_TSIG;
use crate::core::ctest::{SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_ICONTAINS};
use crate::host::{sift_cseg_dict_asked, sift_cseg_dict_nokeep, sift_cseg_dict_spent};
use crate::seg::dict::{
    cdict_hash_cb, cdict_hash_pos, cdict_hash_slot, cdict_hash_slots, cseg_dict, dict_count_nb, dict_look,
    dict_perm_read, look_code_str_impl,
};
use crate::seg::segment::Segment;
use crate::seg::{DICT_BLOCK, DICT_PARSE_COST, DictLookC, seg_corrupt};
use crate::table::col::dict::{SiftCDictC, SiftCDictLookC, SiftColValueC};
use crate::table::col::dict_order::{sift_cdict_match, sift_cdict_str};
use crate::table::col::dict_ser::{sift_cdict_hash, sift_cdict_tsig_fill};
use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_host::SiftError;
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
) -> Result<(), SiftError> {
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
) -> Result<(), SiftError> {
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
) -> Result<(), SiftError> {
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
            dict_perm_read(lr, pos, &mut codes[..k as usize])?;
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
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = look as *mut DictLookC;
        let cnt = if (op as u32) == SIFT_COL_CMP_CONTAINS || (op as u32) == SIFT_COL_CMP_ICONTAINS {
            let mut passed = 0u32;
            look_contains(&mut *l, op, c, nvals, lut, &mut passed)?
        } else {
            let lr = &*l;
            let d = cseg_dict(Segment::from_raw(lr.seg), lr.col)?;
            sift_cdict_match(d, op, c, nvals, lut)
        };
        *out = cnt;
        Ok(())
    }
}

/// # Safety
/// `d` must point to a valid `SiftCDictC`.
pub(crate) unsafe fn dict_verify_hash(seg: Segment<'_>, col: c_int, d: *mut SiftCDictC) -> Result<(), SiftError> {
    let l = dict_look(seg, col)?;
    // SAFETY: `dict_look` returns null or a valid `DictLookC` allocated in `seg.mcxt`.
    let Some(lr) = (unsafe { l.as_ref() }) else {
        return Err(seg_corrupt(format!("The dictionary of leaf {col} has no hash.")));
    };
    if lr.hash_at == 0 {
        return Err(seg_corrupt(format!("The dictionary of leaf {col} has no hash.")));
    }
    // SAFETY: `d` is valid per caller.
    let n = unsafe { (&*d).n };
    let ns = cdict_hash_slots(n);
    let cb = cdict_hash_cb(n);
    let mut slot = vec![0u32; ns as usize];
    seg.read(lr.hash_at, &mut slot)?;
    let used = slot.iter().filter(|&&x| x != 0).count() as u32;
    if used != n {
        return Err(seg_corrupt(format!(
            "The hash of the dictionary of leaf {col} holds {used} strings, the dictionary {n}."
        )));
    }
    for c in 0..n {
        let mut slen = 0u32;
        // SAFETY: `d` is valid and `c < n`.
        let h = unsafe {
            let s = sift_cdict_str(d, c, &mut slen);
            sift_cdict_hash(s, slen)
        };
        let want = cdict_hash_slot(h, cb, c);
        let mut i = cdict_hash_pos(h, ns);
        while slot[i as usize] != 0 && slot[i as usize] != want {
            i = if i + 1 == ns { 0 } else { i + 1 };
        }
        if slot[i as usize] == 0 {
            return Err(seg_corrupt(format!("The hash of the dictionary of leaf {col} does not hold code {c}.")));
        }
    }
    Ok(())
}

pub(crate) fn dict_count_check(seg: Segment<'_>, col: c_int, rows: &[u32]) -> Result<(), SiftError> {
    let l = dict_look(seg, col)?;
    // SAFETY: `dict_look` returns a valid `DictLookC` allocated in `seg.mcxt`.
    let Some(l) = (unsafe { l.as_ref() }) else {
        return Err(seg_corrupt(format!("The dictionary of leaf {col} has no row counts.")));
    };
    let nb = dict_count_nb(l.n);
    let mut cum = 0u32;
    let mut vals = [0u32; DICT_BLOCK];
    let mut codes = [0u32; DICT_BLOCK];
    for b in 0..nb {
        let lo = b * (DICT_BLOCK as u32);
        let k = (l.n - lo).min(DICT_BLOCK as u32);
        let mut base = 0u32;
        count_block(seg, l, b, &mut base, &mut vals)?;
        if base != cum {
            return Err(seg_corrupt(format!(
                "The row counts of the dictionary of leaf {col} start block {b} at {base} rows, not the {cum} before it."
            )));
        }
        // SAFETY: `l` belongs to `seg`, which is open.
        unsafe { dict_perm_read(l, lo, &mut codes[..k as usize])? };
        for i in 0..(k as usize) {
            let code = codes[i];
            if code >= l.n || vals[i] != rows[code as usize] {
                return Err(seg_corrupt(format!(
                    "The row count of the string at place {} of the dictionary of leaf {col} is not the rows of its code.",
                    lo + (i as u32)
                )));
            }
            cum += vals[i];
        }
        sift_pg_base::pg::check_interrupts()?;
    }
    let last: [u32; 2] = seg.read_one(l.cum_at + u64::from(nb) * 8)?;
    if last[0] != cum {
        return Err(seg_corrupt(format!(
            "The row counts of the dictionary of leaf {col} end at {} rows, not the {cum} they add up to.",
            last[0]
        )));
    }
    Ok(())
}

/// # Safety
/// `c` must hold a valid string pointer for `c.len` bytes.
pub(crate) unsafe fn dict_places_range(
    seg: Segment<'_>,
    col: c_int,
    op: c_int,
    c: &SiftColValueC,
) -> Result<Option<(u32, u32)>, SiftError> {
    if !seg.is_str(col) {
        return Ok(None);
    }
    let l = dict_look(seg, col)?;
    // SAFETY: `l` is null or allocated in `seg.mcxt`; `c` is valid per caller.
    unsafe {
        if l.is_null() || !(&*l).searchable {
            return Ok(None);
        }
        Ok(Some(dict_places(l, op, c)?))
    }
}

/// # Safety
/// `c` must hold a valid string pointer for `c.len` bytes.
pub(crate) unsafe fn dict_count(
    seg: Segment<'_>,
    col: c_int,
    op: c_int,
    c: &SiftColValueC,
) -> Result<Option<u64>, SiftError> {
    if !seg.is_str(col) {
        return Ok(None);
    }
    let l = dict_look(seg, col)?;
    // SAFETY: `l` is null or allocated in `seg.mcxt`; `c` is valid per caller.
    unsafe {
        if l.is_null() || (&*l).cum_at == 0 {
            return Ok(None);
        }
        let (from, to) = dict_places(l, op, c)?;
        let c0 = look_cum(seg, &*l, from)?;
        let c1 = look_cum(seg, &*l, to)?;
        if c1 < c0 || u64::from(c1) > seg.entry.ndocs {
            return Err(seg_corrupt(format!("The row counts of the dictionary of leaf {col} are not ascending.")));
        }
        Ok(Some(u64::from(c1 - c0)))
    }
}

pub(crate) fn dict_search(seg: Segment<'_>, col: c_int, op: c_int) -> Result<*mut SiftCDictC, SiftError> {
    let l = match dict_peek_or_look(seg, col)? {
        DictPeekResult::NotStr => return Ok(ptr::null_mut()),
        DictPeekResult::Cached(d) => return Ok(d),
        DictPeekResult::Look(l) => l,
    };
    // SAFETY: `l` is null or allocated in `seg.mcxt`; `seg` is open.
    unsafe {
        if let Some(lr) = l.as_mut() {
            let nokeep = sift_cseg_dict_nokeep(seg.as_ptr().cast(), col);
            let can_in_place =
                lr.searchable || lr.hash_at != 0 || (colop_scans(op) && lr.blocked && (lr.sig_at != 0 || nokeep));
            if can_in_place {
                let parse_cost = u64::from(lr.n) * DICT_PARSE_COST;
                let under_cost = if lr.hash_at != 0 {
                    sift_cseg_dict_spent(seg.as_ptr().cast(), col, 0) < parse_cost
                } else if !lr.bc.is_null() {
                    (&*lr.bc).spent < parse_cost
                } else {
                    sift_cseg_dict_asked(seg.as_ptr().cast(), col) <= DICT_PARSE_THRESHOLD
                };
                if under_cost || nokeep {
                    return Ok(&mut lr.stub);
                }
            }
        }
    }
    cseg_dict(seg, col)
}

/// # Safety
/// `d` must point to a valid `SiftCDictC`.
pub(crate) unsafe fn dict_tsig_check(seg: Segment<'_>, col: c_int, d: *const SiftCDictC) -> Result<(), SiftError> {
    let l = dict_look(seg, col)?;
    // SAFETY: `l` is null or allocated in `seg.mcxt`.
    let Some(lr) = (unsafe { l.as_ref() }) else {
        return Ok(());
    };
    if lr.sig_at == 0 {
        return Ok(());
    }
    let fmt = seg.entry.format;
    if fmt < SIFT_COL_FORMAT_TSIG {
        return Err(seg_corrupt(format!(
            "The dictionary of leaf {col} has trigram signatures in a segment of column format 1.{fmt}."
        )));
    }
    let bytes = (lr.n.div_ceil(DICT_BLOCK as u32) as usize) * (((1u32 << lr.sig_lg) / 8) as usize);
    let mut want = vec![0u8; bytes];
    let mut have = vec![0u8; bytes];
    // SAFETY: `d` is valid per caller and `want` has `bytes` bytes.
    unsafe { sift_cdict_tsig_fill(d, lr.sig_lg, want.as_mut_ptr()) };
    seg.read(lr.sig_at, &mut have)?;
    if want != have {
        return Err(seg_corrupt(format!(
            "The trigram signatures of the dictionary of leaf {col} are not those of its strings."
        )));
    }
    Ok(())
}

#[cfg(feature = "testing")]
pub(crate) fn dict_tsig(seg: Segment<'_>, col: c_int, needle: &[u8]) -> Result<Option<(u32, u32)>, SiftError> {
    if !seg.is_str(col) {
        return Ok(None);
    }
    let l = dict_look(seg, col)?;
    // SAFETY: `l` is null or allocated in `seg.mcxt`.
    let Some(lr) = (unsafe { l.as_mut() }) else {
        return Ok(None);
    };
    if lr.sig_at == 0 {
        return Ok(None);
    }
    let n = lr.n;
    let mut lut = vec![0u64; crate::seg::net::col_nwords(n).max(8)];
    let c = SiftColValueC {
        v: needle.as_ptr() as usize,
        len: needle.len() as u32,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    };
    let mut p = 0u32;
    // SAFETY: `lr` belongs to `seg`, `c` points to `needle`, and `lut` has room for `n` bits.
    unsafe { look_contains(lr, SIFT_COL_CMP_CONTAINS as i32, &c, 1, lut.as_mut_ptr(), &mut p)? };
    Ok(Some((p, n.div_ceil(DICT_BLOCK as u32))))
}
