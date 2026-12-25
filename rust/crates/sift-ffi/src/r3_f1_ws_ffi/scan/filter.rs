//! `src/col/f1/scan/filter.c` live Rust implementation.

use crate::r3_f1_ws_ffi::scan::source::src_field;
use crate::st_try;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLTAG_BOOLEAN;
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::col::SIFT_COLTAG_MAX;
use sift_abi::col::SIFT_COLTAG_NONE;
use sift_abi::col::SIFT_COLTAG_NUMBER;
use sift_abi::col::SIFT_COLTAG_STRING;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::flip2_f1::SiftCChunkC;
use crate::flip2_f1::ctest::{SiftCTestC, SiftColPredC};
use crate::r3_f1_ws_ffi::abi::{
    SiftColSelC, SiftColUnitC, r3_a_ctest_make_try, sift_r3_mcxt_switch as r3_b_mcxt_switch,
};
use crate::r3_f1_ws_ffi::scan::point_scope::sift_rs_col_point_sel;
use crate::r3_f1_ws_ffi::scan::source::{seg_test_status, sel_alloc_impl};
use crate::r3_f1_ws_ffi::scan::unit::{
    col_nwords, unit_chunk_impl, unit_chunk_raw_impl, unit_dict_impl, unit_inline_impl,
};
use crate::r3_f1_ws_ffi::scan::{
    CS_OFF_ARENA, CS_OFF_CNT, CS_OFF_SCHEMA, CSEG_OFF_ENTRY, ColUnitC, SIFT_CT_ISNULL,
    SIFT_CT_RANGE, SiftColCountersFullC, SiftColGroupPredC, alloc_in_try as r3_b_alloc_in_try,
    alloc_zero_in_try as r3_b_alloc_zero_in_try, bit_clear, bit_test, check_status,
    palloc_try as r3_b_palloc_try, palloc0_try as r3_b_palloc0_try, pfree_try as r3_b_pfree_try,
    r3_c_bits_count, r3_c_cchunk_tag_bits, r3_c_ctest_make_strs, r3_c_ctest_run_try,
    r3_c_filter_run_window_try, r3_c_filter_tids_pg_try, r3_c_pred_is_bound,
    r3_c_tidbridge_probe_sb, r3_c_unit_group_pg_try, r3_c_vet_pg_try, set_ones,
};
use crate::r3_f1_ws_ffi::wbuf::{
    SiftSegEntryC, r3_b_cbatch_kinds_exact as r3_a_cbatch_kinds_exact,
};
use crate::r3_f1_ws_ffi::widescan::{sift_colw_is_wide_pred, sift_rs_colw_filter};

use sift_abi::col::SIFT_COLOP_EQ;
use sift_abi::col::SIFT_COLOP_ISNULL;
use sift_abi::col::SIFT_COLOP_NOTNULL;
const SIFT_COL_FORMAT_KINDS: u16 = 6;
const TYPES_VALS: u32 =
    (1u32 << SIFT_COLTAG_STRING) | (1u32 << SIFT_COLTAG_NUMBER) | (1u32 << SIFT_COLTAG_BOOLEAN);

unsafe extern "C" {
    fn r3_c_damage_corrupt_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn r3_c_invariant_fail_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
unsafe fn src_cnt(src: *mut c_void) -> *mut SiftColCountersFullC {
    // SAFETY: Caller guarantees `src` is valid.
    unsafe { (src as *mut u8).add(CS_OFF_CNT) as *mut SiftColCountersFullC }
}

#[inline]
unsafe fn range_any(bits: *const u64, lo: u32, hi: u32) -> bool {
    // SAFETY: `bits` covers `lo..hi`.
    unsafe {
        for i in lo..hi {
            if bit_test(bits, i) {
                return true;
            }
        }
        false
    }
}

pub(crate) unsafe fn make_test_impl(
    src: *mut c_void,
    def: *const SiftColDef,
    dict: *mut SiftCDictC,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        (*src_cnt(src)).tests_made += 1;
        check_status(r3_a_ctest_make_try(def, dict as *mut c_void, p, t, err))
    }
}

unsafe fn chunk_filter_impl(
    cu: *mut ColUnitC,
    p: *const SiftColPredC,
    p2: *const SiftColPredC,
    sel: *mut SiftColSelC,
    ovf: *mut u64,
    merged: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cu`, `p`, `sel` are valid.
    unsafe {
        let src = (*cu).src;
        let schema: *const SiftColSchema = src_field(src, CS_OFF_SCHEMA);
        let def = (*schema).cols.add((*p).col as usize);
        let nulltest =
            ((*p).op as u32) == SIFT_COLOP_ISNULL || ((*p).op as u32) == SIFT_COLOP_NOTNULL;
        let inl = !nulltest && unit_inline_impl(cu, (*p).col, err)?;
        let old = r3_b_mcxt_switch(src_field(src, CS_OFF_ARENA));
        let body = (|| -> Result<bool, SiftStatus> {
            let mut t = core::mem::zeroed::<SiftCTestC>();
            if inl {
                r3_c_ctest_make_strs(p, &mut t);
            } else if !(*cu).seg.is_null() && !nulltest && (*def).store == SIFT_COLS_STR {
                seg_test_status(src, (*cu).seg, def, p, &mut t, err)?;
            } else {
                let d = if nulltest {
                    ptr::null_mut()
                } else {
                    unit_dict_impl(cu, (*p).col, err)?
                };
                make_test_impl(src, def, d, p, &mut t, err)?;
            }
            let mut c = core::mem::zeroed::<SiftCChunkC>();
            let has = if inl {
                unit_chunk_raw_impl(cu, (*p).col, &mut c, err)?
            } else {
                unit_chunk_impl(cu, (*p).col, &mut c, err)?
            };
            if !has {
                if t.kind != SIFT_CT_ISNULL {
                    ptr::write_bytes((*sel).bits, 0, (*sel).nwords as usize);
                }
            } else {
                if c.n != (*sel).n {
                    return Err(r3_c_damage_corrupt_try(
                        c"chunk value count mismatch".as_ptr(),
                        err,
                    ));
                }
                let mut save: *mut u64 = ptr::null_mut();
                if !c.ovf.is_null() {
                    let mut sp = ptr::null_mut();
                    check_status(r3_b_palloc_try(
                        (*sel).nwords as usize * size_of::<u64>(),
                        &mut sp,
                        err,
                    ))?;
                    save = sp as *mut u64;
                    ptr::copy_nonoverlapping((*sel).bits, save, (*sel).nwords as usize);
                }
                let mut m = t;
                let mut window = false;
                if t.kind == SIFT_CT_RANGE && !(*cu).seg.is_null() && c.ovf.is_null() {
                    if !p2.is_null() && !inl {
                        let mut t2 = core::mem::zeroed::<SiftCTestC>();
                        let d2 = unit_dict_impl(cu, (*p2).col, err)?;
                        make_test_impl(src, def, d2, p2, &mut t2, err)?;
                        if t2.kind == SIFT_CT_RANGE {
                            m.lo = t.lo.max(t2.lo);
                            m.hi = t.hi.min(t2.hi);
                            check_status(r3_c_filter_run_window_try(
                                cu,
                                (*p).col,
                                &m,
                                &c,
                                sel,
                                &mut window,
                                err,
                            ))?;
                            *merged = window;
                        }
                    } else if ((*p).op as u32) == SIFT_COLOP_EQ {
                        check_status(r3_c_filter_run_window_try(
                            cu,
                            (*p).col,
                            &m,
                            &c,
                            sel,
                            &mut window,
                            err,
                        ))?;
                    }
                }
                if !window {
                    check_status(r3_c_ctest_run_try(&t, &c, (*sel).bits, err))?;
                }
                if !c.ovf.is_null() {
                    let nw = (*sel).n.div_ceil(64);
                    for w in 0..nw as usize {
                        *(*sel).bits.add(w) |= *save.add(w) & *c.ovf.add(w);
                        if !ovf.is_null() {
                            *ovf.add(w) |= *c.ovf.add(w);
                        }
                    }
                }
                (*src_cnt(src)).bytes_decoded += c.paylen as u64;
            }
            (*sel).count = r3_c_bits_count((*sel).bits, (*sel).nwords);
            Ok((*sel).count > 0)
        })();
        r3_b_mcxt_switch(old);
        body
    }
}

pub(crate) unsafe fn filter_impl(
    unit: *const SiftColUnitC,
    preds: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `unit`, `preds`, `sel` are valid.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        let mut taken = 0u64;
        for i in 0..npreds {
            if i < 64 && ((taken >> i) & 1) != 0 {
                continue;
            }
            let pi = &*preds.add(i as usize);
            let def = (*schema).cols.add(pi.col as usize);
            if (*def).parent >= 0 {
                return Err(r3_c_invariant_fail_try(
                    c"sift_col: element column requires group filters".as_ptr(),
                    err,
                ));
            }
            if sift_colw_is_wide_pred(def, pi) {
                let mut kept = false;
                check_status(sift_rs_colw_filter(unit, pi, sel, &mut kept, err))?;
                if !kept {
                    return Ok(false);
                }
                continue;
            }
            let mut other = ptr::null();
            let mut j = i + 1;
            if r3_c_pred_is_bound(pi) {
                let lim = npreds.min(64);
                while j < lim {
                    let pj = &*preds.add(j as usize);
                    if pj.col == pi.col && r3_c_pred_is_bound(pj) {
                        other = pj as *const SiftColPredC;
                        break;
                    }
                    j += 1;
                }
            }
            let mut merged = false;
            if !chunk_filter_impl(cu, pi, other, sel, ptr::null_mut(), &mut merged, err)? {
                return Ok(false);
            }
            if merged {
                taken |= 1u64 << j;
            }
        }
        Ok((*sel).count > 0)
    }
}

unsafe fn unit_kinds(cu: *const ColUnitC) -> bool {
    // SAFETY: `cu` is valid.
    unsafe {
        if (*cu).seg.is_null() {
            r3_a_cbatch_kinds_exact((*cu).batch)
        } else {
            let ent = &*(((*cu).seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC);
            u16::from(ent.format) >= SIFT_COL_FORMAT_KINDS
        }
    }
}

unsafe fn types_known(
    cu: *const ColUnitC,
    c: *const SiftCChunkC,
    mask: u32,
    mixed: bool,
    sel: *const u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cu` and `c` are valid.
    unsafe {
        let nw = (*c).n.div_ceil(64);
        let mut tp = ptr::null_mut();
        check_status(r3_b_palloc_try(
            (nw as usize).max(1) * size_of::<u64>(),
            &mut tp,
            err,
        ))?;
        let tagged = tp as *mut u64;
        r3_c_cchunk_tag_bits(c, SIFT_COLTAG_UNKNOWN, tagged);
        let mut unknown = 0u64;
        let mut nulls_in = 0u64;
        let mut vals_in = 0u64;
        for w in 0..nw {
            let tail = if w == (*c).n / 64 {
                (1u64 << ((*c).n % 64)) - 1
            } else {
                u64::MAX
            };
            let inc = (if !sel.is_null() {
                *sel.add(w as usize)
            } else {
                u64::MAX
            }) & tail;
            let nul = if !(*c).nulls.is_null() {
                *(*c).nulls.add(w as usize)
            } else {
                0
            };
            let ovf = if !(*c).ovf.is_null() {
                *(*c).ovf.add(w as usize)
            } else {
                0
            };
            unknown |= *tagged.add(w as usize) & inc;
            nulls_in |= nul & !ovf & inc;
            vals_in |= !nul & inc;
        }
        let _ = r3_b_pfree_try(tp, err);
        if unit_kinds(cu) {
            return Ok(unknown == 0);
        }
        let none_bit = (mask >> SIFT_COLTAG_NONE) & 1;
        let jnull_bit = (mask >> SIFT_COLTAG_JNULL) & 1;
        Ok(unknown == 0
            && !(nulls_in != 0 && none_bit != jnull_bit)
            && !(mixed
                && vals_in != 0
                && (mask & TYPES_VALS) != 0
                && (mask & TYPES_VALS) != TYPES_VALS))
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_filter(
    unit: *const SiftColUnitC,
    preds: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match filter_impl(unit, preds, npreds, sel, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_filter_points(
    unit: *const SiftColUnitC,
    preds: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
    used: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut skip = -1;
        st_try!(sift_rs_col_point_sel(unit, sel, &mut skip, err));
        *used = skip >= 0;
        if skip < 0 {
            return sift_rs_col_filter(unit, preds, npreds, sel, out, err);
        }
        let mut rp = ptr::null_mut();
        st_try!(r3_b_alloc_in_try(
            src_field((*unit).src, CS_OFF_ARENA),
            npreds.max(1) as usize * size_of::<SiftColPredC>(),
            &mut rp,
            err,
        ));
        let rest = rp as *mut SiftColPredC;
        let mut n = 0;
        for i in 0..npreds {
            if i != skip {
                *rest.add(n as usize) = *preds.add(i as usize);
                n += 1;
            }
        }
        sift_rs_col_filter(unit, rest, n, sel, out, err)
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_filter_lane(
    unit: *const SiftColUnitC,
    p: *const SiftColPredC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut merged = false;
        match chunk_filter_impl(
            (*unit).priv_ptr as *mut ColUnitC,
            p,
            ptr::null(),
            sel,
            ptr::null_mut(),
            &mut merged,
            err,
        ) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_filter_types(
    unit: *const SiftColUnitC,
    col: c_int,
    tagmask: u32,
    deftag: u8,
    mixed: bool,
    sel: *mut SiftColSelC,
    known: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        if (*(*schema).cols.add(col as usize)).parent >= 0 {
            return r3_c_invariant_fail_try(
                c"sift_col: element column types not read per row".as_ptr(),
                err,
            );
        }
        *known = true;
        let bytes = ((*sel).nwords as usize).max(1) * size_of::<u64>();
        let mut kp = ptr::null_mut();
        let mut tp = ptr::null_mut();
        st_try!(r3_b_palloc0_try(bytes, &mut kp, err));
        let st2 = r3_b_palloc_try(bytes, &mut tp, err);
        if st2 != SiftStatus::Ok {
            let _ = r3_b_pfree_try(kp, err);
            return st2;
        }
        let keep = kp as *mut u64;
        let tagged = tp as *mut u64;
        let nw = (*sel).n.div_ceil(64);
        let body = (|| -> Result<bool, SiftStatus> {
            let mut c = core::mem::zeroed::<SiftCChunkC>();
            if !unit_chunk_impl(cu, col, &mut c, err)? {
                let fill = if ((tagmask >> SIFT_COLTAG_NONE) & 1) != 0 {
                    u64::MAX
                } else {
                    0
                };
                for w in 0..nw as usize {
                    *keep.add(w) = fill;
                }
            } else {
                if c.n != (*sel).n {
                    return Err(r3_c_damage_corrupt_try(
                        c"chunk value count mismatch".as_ptr(),
                        err,
                    ));
                }
                for tag in SIFT_COLTAG_STRING..=SIFT_COLTAG_MAX {
                    r3_c_cchunk_tag_bits(&c, tag, tagged);
                    if ((tagmask >> tag) & 1) != 0 {
                        for w in 0..nw as usize {
                            *keep.add(w) |= *tagged.add(w);
                        }
                    }
                }
                r3_c_cchunk_tag_bits(&c, SIFT_COLTAG_JNULL, tagged);
                let has_def = ((tagmask >> deftag) & 1) != 0;
                let has_none = ((tagmask >> SIFT_COLTAG_NONE) & 1) != 0;
                for w in 0..nw as usize {
                    let nul = if !c.nulls.is_null() {
                        *c.nulls.add(w)
                    } else {
                        0
                    };
                    let ovf = if !c.ovf.is_null() { *c.ovf.add(w) } else { 0 };
                    let mut kind = 0u64;
                    for tag in SIFT_COLTAG_STRING..=SIFT_COLTAG_BOOLEAN {
                        let p = c.kind[tag as usize];
                        if !p.is_null() {
                            kind |= *p.add(w);
                        }
                    }
                    let mut extra = 0u64;
                    if has_def {
                        extra |= !nul & !kind;
                    }
                    if has_none {
                        extra |= nul & !ovf & !*tagged.add(w);
                    }
                    *keep.add(w) |= extra;
                }
                *known = types_known(cu, &c, tagmask, mixed, (*sel).bits, err)?;
            }
            for w in 0..(*sel).nwords as usize {
                *(*sel).bits.add(w) &= *keep.add(w);
            }
            (*sel).count = r3_c_bits_count((*sel).bits, (*sel).nwords);
            Ok((*sel).count > 0)
        })();
        let _ = r3_b_pfree_try(tp, err);
        let _ = r3_b_pfree_try(kp, err);
        match body {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ovf_bits(
    unit: *const SiftColUnitC,
    col: c_int,
    bits: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        ptr::write_bytes(bits, 0, col_nwords((*unit).nrows));
        let mut c = core::mem::zeroed::<SiftCChunkC>();
        match unit_chunk_impl(cu, col, &mut c, err) {
            Ok(false) => {
                *out = false;
                SiftStatus::Ok
            }
            Ok(true) => {
                if c.ovf.is_null() {
                    *out = false;
                    return SiftStatus::Ok;
                }
                if c.n != (*unit).nrows {
                    return r3_c_damage_corrupt_try(c"chunk value count mismatch".as_ptr(), err);
                }
                ptr::copy_nonoverlapping(c.ovf, bits, c.n.div_ceil(64) as usize);
                *out = true;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_filter_group(
    unit: *const SiftColUnitC,
    gp: *const SiftColGroupPredC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let res = (|| -> Result<bool, SiftStatus> {
            let g = (*cu).grp.add((*gp).group as usize);
            if !(*g).ready {
                check_status(r3_c_unit_group_pg_try(cu, (*gp).group, err))?;
            }
            let mut el = core::mem::zeroed::<SiftColSelC>();
            sel_alloc_impl((*cu).src, (*g).nelems, &mut el, err)?;
            set_ones(el.bits, (*g).nelems);
            let mut up = ptr::null_mut();
            check_status(r3_b_alloc_zero_in_try(
                src_field((*cu).src, CS_OFF_ARENA),
                el.nwords as usize * size_of::<u64>(),
                &mut up,
                err,
            ))?;
            let unknown = up as *mut u64;
            let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
            for i in 0..(*gp).npreds {
                let pi = (*gp).preds.add(i as usize);
                if (*(*schema).cols.add((*pi).col as usize)).parent as c_int != (*gp).group {
                    return Err(r3_c_invariant_fail_try(
                        c"sift_col: leaf is not an element of group".as_ptr(),
                        err,
                    ));
                }
                let mut merged = false;
                if !chunk_filter_impl(cu, pi, ptr::null(), &mut el, unknown, &mut merged, err)? {
                    break;
                }
            }
            let nw = (*sel).n.div_ceil(64);
            for w in 0..nw {
                let mut x = *(*sel).bits.add(w as usize);
                while x != 0 {
                    let r = w * 64 + x.trailing_zeros();
                    let lo = *(*g).eoff.add(r as usize);
                    let hi = *(*g).eoff.add(r as usize + 1);
                    let any = range_any(el.bits, lo, hi);
                    let maybe = range_any(unknown, lo, hi)
                        || (!(*g).ovf.is_null() && bit_test((*g).ovf, r));
                    if !maybe && any == (*gp).negate {
                        bit_clear((*sel).bits, r);
                    }
                    x &= x - 1;
                }
            }
            (*sel).count = r3_c_bits_count((*sel).bits, (*sel).nwords);
            Ok((*sel).count > 0)
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_filter_tids(
    unit: *const SiftColUnitC,
    filter: *const c_void,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { r3_c_filter_tids_pg_try((*unit).priv_ptr as *mut ColUnitC, filter, sel, out, err) }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_vet(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { r3_c_vet_pg_try(unit, sel, out, err) }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_bridge_may(
    unit: *const SiftColUnitC,
    bridge: *const c_void,
) -> bool {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *const ColUnitC;
        (*cu).v.keyed || r3_c_tidbridge_probe_sb(bridge, (*cu).sb)
    }
}
