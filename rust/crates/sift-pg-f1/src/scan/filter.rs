use crate::abi::ws::{SiftColSelC, SiftColUnitC, ctest_make_try};
use crate::common::{alloc_zero_in_typed, palloc_typed, palloc0_typed, pg_free};
use crate::consts::SIFT_COL_FORMAT_KINDS;
use crate::core::SiftCChunkC;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::leaf::scan_visibility::{damage_corrupt_try, invariant_fail_try};
use crate::scan::point_scope::select_point_rows;
use crate::scan::source::{seg_test_impl, sel_alloc_impl};
#[cfg(feature = "testing")]
use crate::scan::unit::col_nwords;
use crate::scan::unit::{unit_chunk_impl, unit_chunk_raw_impl, unit_dict_impl, unit_inline_impl};
use crate::scan::{
    COL_TEST_IS_NULL, COL_TEST_RANGE, CSEG_OFF_ENTRY, ColUnitC, SiftColGroupPredC, bit_clear,
    bit_test, bits_count, filter_run_window_try, filter_tids_pg_try, host_fail, pred_is_bound,
    set_ones, status_out, tidbridge_probe_sb, unit_group_pg_try, vet_pg_try,
};
use crate::store_run::widescan::{sift_colw_is_wide_pred, sift_rs_colw_filter};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftCDictC;
use crate::wbuf::SiftSegEntryC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL, SIFT_COLS_STR, SIFT_COLTAG_BOOLEAN,
    SIFT_COLTAG_JNULL, SIFT_COLTAG_MAX, SIFT_COLTAG_NONE, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::handles::SiftTidBridge;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const TYPES_VALS: u32 =
    (1u32 << SIFT_COLTAG_STRING) | (1u32 << SIFT_COLTAG_NUMBER) | (1u32 << SIFT_COLTAG_BOOLEAN);
#[inline]
unsafe fn range_any(bits: *const u64, lo: u32, hi: u32) -> bool {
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
    src: &mut crate::abi::src::SiftColSourceC,
    def: *const SiftColDef,
    dict: *mut SiftCDictC,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
) -> Result<(), SiftError> {
    unsafe {
        (*src).cnt.tests_made += 1;
        host_result!(ctest_make_try(def, (dict as *mut u8).cast(), p, t))
    }
}
unsafe fn chunk_filter_impl(
    cu: *mut ColUnitC,
    p: *const SiftColPredC,
    p2: *const SiftColPredC,
    sel: *mut SiftColSelC,
    ovf: *mut u64,
    merged: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let src = (*cu).src;
        let schema: *const SiftColSchema = (*src).schema;
        let def = (*schema).cols.add((*p).col as usize);
        let nulltest =
            ((*p).op as u32) == SIFT_COL_CMP_ISNULL || ((*p).op as u32) == SIFT_COL_CMP_NOTNULL;
        let inl = !nulltest && unit_inline_impl(cu, (*p).col)?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*src).arena);
        let body = (|| -> Result<bool, SiftError> {
            let mut t = <SiftCTestC as FromZeros>::new_zeroed();
            if inl {
                crate::core::ctest::sift_ctest_make_strs(p, &raw mut t);
            } else if !(*cu).seg.is_null() && !nulltest && (*def).store == SIFT_COLS_STR {
                seg_test_impl(src, (*cu).seg, def, p, &mut t)?;
            } else {
                let d = if nulltest {
                    ptr::null_mut()
                } else {
                    unit_dict_impl(cu, (*p).col)?
                };
                make_test_impl(&mut *src, def, d, p, &mut t)?;
            }
            let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
            let has = if inl {
                unit_chunk_raw_impl(cu, (*p).col, &mut c)?
            } else {
                unit_chunk_impl(cu, (*p).col, &mut c)?
            };
            if !has {
                if t.kind != COL_TEST_IS_NULL {
                    sift_pg_base::zero::zero_slice((*sel).bits, (*sel).nwords as usize);
                }
            } else {
                if c.n != (*sel).n {
                    return Err(host_fail(|eb| {
                        damage_corrupt_try(c"chunk value count mismatch".as_ptr(), eb)
                    }));
                }
                let mut save: *mut u64 = ptr::null_mut();
                if !c.ovf.is_null() {
                    save = palloc_typed::<u64>((*sel).nwords as usize)?;
                    sift_pg_base::guard::copy_opt((*sel).bits, save, (*sel).nwords as usize);
                }
                let mut m = t;
                let mut window = false;
                if t.kind == COL_TEST_RANGE && !(*cu).seg.is_null() && c.ovf.is_null() {
                    if !p2.is_null() && !inl {
                        let mut t2 = <SiftCTestC as FromZeros>::new_zeroed();
                        let d2 = unit_dict_impl(cu, (*p2).col)?;
                        make_test_impl(&mut *src, def, d2, p2, &mut t2)?;
                        if t2.kind == COL_TEST_RANGE {
                            m.lo = t.lo.max(t2.lo);
                            m.hi = t.hi.min(t2.hi);
                            filter_run_window_try(cu, (*p).col, &m, &c, sel, &mut window)?;
                            *merged = window;
                        }
                    } else if ((*p).op as u32) == SIFT_COL_CMP_EQ {
                        filter_run_window_try(cu, (*p).col, &m, &c, sel, &mut window)?;
                    }
                }
                if !window {
                    host_result!(crate::core::ctest_run::sift_rs_ctest_run(
                        &raw const t,
                        &c,
                        (*sel).bits
                    ))?;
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
                (*src).cnt.bytes_decoded += c.paylen as u64;
            }
            (*sel).count = bits_count((*sel).bits, (*sel).nwords);
            Ok((*sel).count > 0)
        })();
        drop(_old_mcxt);
        body
    }
}
pub(crate) unsafe fn filter_impl(
    unit: *const SiftColUnitC,
    preds: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = (*(*cu).src).schema;
        let mut taken = 0u64;
        for i in 0..npreds {
            if i < 64 && ((taken >> i) & 1) != 0 {
                continue;
            }
            let pi = &*preds.add(i as usize);
            let def = (*schema).cols.add(pi.col as usize);
            if (*def).parent >= 0 {
                return Err(host_fail(|eb| {
                    invariant_fail_try(
                        c"sift_col: element column requires group filters".as_ptr(),
                        eb,
                    )
                }));
            }
            if sift_colw_is_wide_pred(def, &*pi) {
                let mut kept = false;
                sift_rs_colw_filter(unit, &*pi, sel, &mut kept)?;
                if !kept {
                    return Ok(false);
                }
                continue;
            }
            let (mut other, mut j) = (ptr::null(), i + 1);
            if pred_is_bound(pi) {
                let lim = npreds.min(64);
                for k in (i + 1)..lim {
                    let pj = &*preds.add(k as usize);
                    if pj.col == pi.col && pred_is_bound(pj) {
                        other = pj as *const SiftColPredC;
                        j = k;
                        break;
                    }
                }
            }
            let mut merged = false;
            if !chunk_filter_impl(cu, pi, other, sel, ptr::null_mut(), &mut merged)? {
                return Ok(false);
            }
            if merged {
                taken |= 1u64 << j;
            }
        }
        Ok((*sel).count > 0)
    }
}
fn unit_kinds(cu: &ColUnitC) -> bool {
    unsafe {
        if cu.seg.is_null() {
            crate::core::batch_copy::sift_cbatch_kinds_exact(cu.batch)
        } else {
            let ent = &*((cu.seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC);
            u16::from(ent.format) >= SIFT_COL_FORMAT_KINDS
        }
    }
}
unsafe fn types_known(
    cu: &ColUnitC,
    c: *const SiftCChunkC,
    mask: u32,
    mixed: bool,
    sel: *const u64,
) -> Result<bool, SiftError> {
    unsafe {
        let nw = (*c).n.div_ceil(64);
        let tagged = palloc_typed::<u64>((nw as usize).max(1))?;
        crate::core::chunk::sift_cchunk_tag_bits(c, SIFT_COLTAG_UNKNOWN, tagged);
        let (mut unknown, mut nulls_in, mut vals_in) = (0u64, 0u64, 0u64);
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
        pg_free(tagged);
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
pub unsafe fn sift_rs_col_filter(
    unit: *const SiftColUnitC,
    preds: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { status_out(filter_impl(unit, preds, npreds, sel), out, err) }
}
pub unsafe fn sift_rs_col_filter_points(
    unit: *const SiftColUnitC,
    preds: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
    used: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = &*(*unit).priv_ptr.cast::<ColUnitC>();
        let skip = if cu.prow.is_null() {
            -1
        } else {
            if let Err(e) = select_point_rows(cu, &mut *sel) {
                return crate::guard::write_error(err, &e);
            }
            crate::scan::source::sift_col_sel_count(sel);
            cu.ppred
        };
        *used = skip >= 0;
        if skip < 0 {
            return status_out(filter_impl(unit, preds, npreds, sel), out, err);
        }
        let arena = (*(*unit).src.cast::<crate::abi::src::SiftColSourceC>()).arena;
        let count = npreds.max(0) as usize;
        let rest = match sift_pg_base::pg::mem::alloc_typed_in::<SiftColPredC>(arena, count, false)
        {
            Ok(rest) => rest,
            Err(e) => return crate::guard::write_error(err, &e),
        };
        let before = count.min(skip as usize);
        let after = count.saturating_sub(before + 1);
        crate::guard::copy_opt(preds, rest, before);
        if after > 0 {
            crate::guard::copy_opt(preds.add(before + 1), rest.add(before), after);
        }
        status_out(
            filter_impl(unit, rest, (before + after) as c_int, sel),
            out,
            err,
        )
    }
}
pub(crate) unsafe fn sift_rs_col_filter_lane(
    unit: *const SiftColUnitC,
    p: *const SiftColPredC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut merged = false;
        status_out(
            chunk_filter_impl(
                (*unit).priv_ptr as *mut ColUnitC,
                p,
                ptr::null(),
                sel,
                ptr::null_mut(),
                &mut merged,
            ),
            out,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_filter_types(
    unit: *const SiftColUnitC,
    col: c_int,
    tagmask: u32,
    deftag: u8,
    mixed: bool,
    sel: *mut SiftColSelC,
    known: &mut bool,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_out(
            (|| -> Result<bool, SiftError> {
                let cu = (*unit).priv_ptr as *mut ColUnitC;
                let schema: *const SiftColSchema = (*(*cu).src).schema;
                if (*(*schema).cols.add(col as usize)).parent >= 0 {
                    return Err(host_fail(|eb| {
                        invariant_fail_try(
                            c"sift_col: element column types not read per row".as_ptr(),
                            eb,
                        )
                    }));
                }
                *known = true;
                let nwords = ((*sel).nwords as usize).max(1);
                let keep = palloc0_typed::<u64>(nwords)?;
                let tagged = match palloc_typed::<u64>(nwords) {
                    Ok(p) => p,
                    Err(e) => {
                        pg_free(keep);
                        return Err(e);
                    }
                };
                let nw = (*sel).n.div_ceil(64);
                let body = (|| -> Result<bool, SiftError> {
                    let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
                    if !unit_chunk_impl(cu, col, &mut c)? {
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
                            return Err(host_fail(|eb| {
                                damage_corrupt_try(c"chunk value count mismatch".as_ptr(), eb)
                            }));
                        }
                        for tag in SIFT_COLTAG_STRING..=SIFT_COLTAG_MAX {
                            crate::core::chunk::sift_cchunk_tag_bits(&raw const c, tag, tagged);
                            if ((tagmask >> tag) & 1) != 0 {
                                for w in 0..nw as usize {
                                    *keep.add(w) |= *tagged.add(w);
                                }
                            }
                        }
                        crate::core::chunk::sift_cchunk_tag_bits(
                            &raw const c,
                            SIFT_COLTAG_JNULL,
                            tagged,
                        );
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
                        *known = types_known(&*cu, &c, tagmask, mixed, (*sel).bits)?;
                    }
                    for w in 0..(*sel).nwords as usize {
                        *(*sel).bits.add(w) &= *keep.add(w);
                    }
                    (*sel).count = bits_count((*sel).bits, (*sel).nwords);
                    Ok((*sel).count > 0)
                })();
                pg_free(tagged);
                pg_free(keep);
                body
            })(),
            out,
            err,
        )
    }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_col_ovf_bits(
    unit: *const SiftColUnitC,
    col: c_int,
    bits: *mut u64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_out(
            (|| -> Result<bool, SiftError> {
                let cu = (*unit).priv_ptr as *mut ColUnitC;
                sift_pg_base::zero::zero_slice(bits, col_nwords((*unit).nrows));
                let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
                if !unit_chunk_impl(cu, col, &mut c)? || c.ovf.is_null() {
                    return Ok(false);
                }
                if c.n != (*unit).nrows {
                    return Err(host_fail(|eb| {
                        damage_corrupt_try(c"chunk value count mismatch".as_ptr(), eb)
                    }));
                }
                sift_pg_base::guard::copy_opt(c.ovf, bits, c.n.div_ceil(64) as usize);
                Ok(true)
            })(),
            out,
            err,
        )
    }
}
pub unsafe extern "C" fn sift_rs_col_filter_group(
    unit: *const SiftColUnitC,
    gp: *const SiftColGroupPredC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        status_out(
            (|| -> Result<bool, SiftError> {
                let g = (*cu).grp.add((*gp).group as usize);
                if !(*g).ready {
                    host_result!(unit_group_pg_try(cu, (*gp).group))?;
                }
                let mut el = <SiftColSelC as FromZeros>::new_zeroed();
                sel_alloc_impl((*cu).src, (*g).nelems, &mut el)?;
                set_ones(el.bits, (*g).nelems);
                let unknown = alloc_zero_in_typed::<u64>((*(*cu).src).arena, el.nwords as usize)?;
                let schema: *const SiftColSchema = (*(*cu).src).schema;
                for i in 0..(*gp).npreds {
                    let pi = (*gp).preds.add(i as usize);
                    if i32::from((*(*schema).cols.add((*pi).col as usize)).parent) != (*gp).group {
                        return Err(host_fail(|eb| {
                            invariant_fail_try(
                                c"sift_col: leaf is not an element of group".as_ptr(),
                                eb,
                            )
                        }));
                    }
                    let mut merged = false;
                    if !chunk_filter_impl(cu, pi, ptr::null(), &mut el, unknown, &mut merged)? {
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
                (*sel).count = bits_count((*sel).bits, (*sel).nwords);
                Ok((*sel).count > 0)
            })(),
            out,
            err,
        )
    }
}
pub unsafe fn sift_rs_col_filter_tids(
    unit: *const SiftColUnitC,
    filter: *const c_void,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        filter_tids_pg_try(
            (*unit).priv_ptr as *mut ColUnitC,
            filter.cast(),
            sel,
            out,
            err,
        )
    }
}
pub unsafe extern "C" fn sift_rs_col_vet(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { vet_pg_try(unit, sel, out, err) }
}
pub unsafe extern "C" fn sift_col_unit_bridge_may(
    unit: *const SiftColUnitC,
    bridge: *const SiftTidBridge,
) -> bool {
    unsafe {
        let cu = (*unit).priv_ptr as *const ColUnitC;
        (*cu).v.keyed || tidbridge_probe_sb(bridge.cast(), (*cu).sb)
    }
}
