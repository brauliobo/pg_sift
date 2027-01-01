use crate::abi::ws::{SiftColSelC, SiftColUnitC, ctest_make_try};
use crate::common::alloc_zero_in_typed;
use crate::consts::SIFT_COL_FORMAT_KINDS;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::leaf::scan_visibility::{damage_corrupt_try, invariant_fail_try};
use crate::scan::source::{seg_test_impl, sel_alloc_impl};
use crate::scan::unit::ScanUnit;
#[cfg(feature = "testing")]
use crate::scan::unit::col_nwords;
use crate::scan::{
    COL_TEST_IS_NULL, COL_TEST_RANGE, CSEG_OFF_ENTRY, ColUnitC, SiftColGroupPredC, bit_clear, bit_test, bits_count,
    host_fail, pred_is_bound, set_ones, status_out, tidbridge_probe_sb,
};
use crate::store_run::widescan::{colw_filter_impl, sift_colw_is_wide_pred};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftCDictC;
use crate::wbuf::SiftSegEntryC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL, SIFT_COLS_STR, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL,
    SIFT_COLTAG_MAX, SIFT_COLTAG_NONE, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};
use sift_abi::handles::SiftTidBridge;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const TYPES_VALS: u32 = (1u32 << SIFT_COLTAG_STRING) | (1u32 << SIFT_COLTAG_NUMBER) | (1u32 << SIFT_COLTAG_BOOLEAN);
#[inline]
fn range_any(bits: &[u64], lo: u32, hi: u32) -> bool {
    for i in lo..hi {
        if ((bits[(i / 64) as usize] >> (i % 64)) & 1) != 0 {
            return true;
        }
    }
    false
}
pub(crate) unsafe fn make_test_impl(
    tests_made: &mut u64,
    def: *const SiftColDef,
    dict: *mut SiftCDictC,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
) -> Result<(), SiftError> {
    unsafe {
        *tests_made += 1;
        host_result!(ctest_make_try(def, (dict as *mut u8).cast(), p, t))
    }
}
impl ScanUnit<'_> {
    fn unit_kinds(&self) -> bool {
        let cu = self.cu();
        unsafe {
            if cu.seg.is_null() {
                crate::core::batch_copy::sift_cbatch_kinds_exact(cu.batch.as_ref())
            } else {
                let ent = &*((cu.seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC);
                u16::from(ent.format) >= SIFT_COL_FORMAT_KINDS
            }
        }
    }
    fn types_known(&self, c: &Chunk<'_>, mask: u32, mixed: bool, sel: &[u64]) -> bool {
        let mut tagged = vec![0; c.n.div_ceil(64) as usize];
        c.rows_of_tag(SIFT_COLTAG_UNKNOWN, &mut tagged);
        let (mut unknown, mut nulls_in, mut vals_in) = (0u64, 0u64, 0u64);
        for (w, (tagged, sel)) in tagged.iter().zip(sel).enumerate() {
            let rows = sel & if w as u32 == c.n / 64 { (1 << (c.n % 64)) - 1 } else { u64::MAX };
            unknown |= tagged & rows;
            nulls_in |= c.nulls.word(w) & !c.ovf.word(w) & rows;
            vals_in |= !c.nulls.word(w) & rows;
        }
        let none_bit = (mask >> SIFT_COLTAG_NONE) & 1;
        let jnull_bit = (mask >> SIFT_COLTAG_JNULL) & 1;
        unknown == 0
            && (self.unit_kinds()
                || !(nulls_in != 0 && none_bit != jnull_bit)
                    && !(mixed && vals_in != 0 && (mask & TYPES_VALS) != 0 && (mask & TYPES_VALS) != TYPES_VALS))
    }
    unsafe fn chunk_filter(
        &mut self,
        p: *const SiftColPredC,
        p2: *const SiftColPredC,
        sel: *mut SiftColSelC,
        ovf: *mut u64,
        merged: &mut bool,
    ) -> Result<bool, SiftError> {
        unsafe {
            let schema: *const SiftColSchema = self.src().schema;
            let def = (*schema).cols_ptr().add((*p).col as usize);
            let nulltest = ((*p).op as u32) == SIFT_COL_CMP_ISNULL || ((*p).op as u32) == SIFT_COL_CMP_NOTNULL;
            let inl = !nulltest && self.is_inline((*p).col)?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.src().arena);
            let body = (|| -> Result<bool, SiftError> {
                let mut t = <SiftCTestC as FromZeros>::new_zeroed();
                if inl {
                    crate::core::ctest::sift_ctest_make_strs(p, &raw mut t);
                } else if !self.cu().seg.is_null() && !nulltest && (*def).store == SIFT_COLS_STR {
                    let (src, cu) = self.parts_mut();
                    seg_test_impl(src, cu.seg, def, p, &mut t)?;
                } else {
                    let d = if nulltest { ptr::null_mut() } else { self.dict((*p).col)? };
                    make_test_impl(&mut self.src_mut().cnt.tests_made, def, d, p, &mut t)?;
                }
                let bits = opt_slice_mut((*sel).bits, (*sel).nwords as usize);
                let chunk = if inl { self.chunk_raw((*p).col)? } else { self.chunk((*p).col)? };
                if let Some(c) = chunk {
                    if c.n != (*sel).n {
                        return Err(host_fail(|eb| damage_corrupt_try(c"chunk value count mismatch".as_ptr(), eb)));
                    }
                    let undecided = bits.iter().zip(c.ovf.words()).map(|(bits, ovf)| bits & ovf).collect::<Vec<_>>();
                    let mut m = t;
                    let mut window = false;
                    if t.kind == COL_TEST_RANGE && !self.cu().seg.is_null() && c.ovf.is_empty() {
                        if !p2.is_null() && !inl {
                            let mut t2 = <SiftCTestC as FromZeros>::new_zeroed();
                            let d2 = self.dict((*p2).col)?;
                            make_test_impl(&mut self.src_mut().cnt.tests_made, def, d2, p2, &mut t2)?;
                            if t2.kind == COL_TEST_RANGE {
                                m.lo = t.lo.max(t2.lo);
                                m.hi = t.hi.min(t2.hi);
                                window = self.filter_run_window((*p).col, &m, &c, bits)?;
                                *merged = window;
                            }
                        } else if ((*p).op as u32) == SIFT_COL_CMP_EQ {
                            window = self.filter_run_window((*p).col, &m, &c, bits)?;
                        }
                    }
                    if !window {
                        crate::core::ctest_run::ctest_run(&t, &c, bits)?;
                    }
                    bits.iter_mut().zip(undecided).for_each(|(bits, undecided)| *bits |= undecided);
                    if !ovf.is_null() {
                        let ovf = opt_slice_mut(ovf, bits.len());
                        ovf.iter_mut().zip(c.ovf.words()).for_each(|(all, ovf)| *all |= ovf);
                    }
                    self.src_mut().cnt.bytes_decoded += c.payload.len() as u64;
                } else if t.kind != COL_TEST_IS_NULL {
                    bits.fill(0);
                }
                (*sel).count = bits_count((*sel).bits, (*sel).nwords);
                Ok((*sel).count > 0)
            })();
            drop(_old_mcxt);
            body
        }
    }
    fn filter_types(
        &mut self,
        col: c_int,
        tagmask: u32,
        deftag: u8,
        mixed: bool,
        bits: &mut [u64],
        n: u32,
    ) -> Result<(u32, bool), SiftError> {
        unsafe {
            if (*(*self.src().schema).cols_ptr().add(col as usize)).parent >= 0 {
                return Err(host_fail(|eb| {
                    invariant_fail_try(c"sift_col: element column types not read per row".as_ptr(), eb)
                }));
            }
        }
        let mut known = true;
        let rows = n.div_ceil(64) as usize;
        let mut keep = vec![0; bits.len()];
        if let Some(c) = self.chunk(col)? {
            if c.n != n {
                return Err(host_fail(|eb| unsafe { damage_corrupt_try(c"chunk value count mismatch".as_ptr(), eb) }));
            }
            rows_of_types(&c, tagmask, deftag, &mut keep[..rows]);
            known = self.types_known(&c, tagmask, mixed, bits);
        } else if ((tagmask >> SIFT_COLTAG_NONE) & 1) != 0 {
            keep[..rows].fill(u64::MAX);
        }
        bits.iter_mut().zip(keep).for_each(|(bits, keep)| *bits &= keep);
        let count = bits.iter().map(|w| w.count_ones()).sum();
        Ok((count, known))
    }
    #[cfg(feature = "testing")]
    fn ovf_bits(&mut self, col: c_int, bits: &mut [u64], nrows: u32) -> Result<bool, SiftError> {
        bits.fill(0);
        let Some(c) = self.chunk(col)?.filter(|c| !c.ovf.is_empty()) else {
            return Ok(false);
        };
        if c.n != nrows {
            return Err(host_fail(|eb| unsafe { damage_corrupt_try(c"chunk value count mismatch".as_ptr(), eb) }));
        }
        bits.iter_mut().zip(c.ovf.words()).for_each(|(bits, ovf)| *bits = ovf);
        Ok(true)
    }
}
pub(crate) unsafe fn filter_impl(
    unit: *const SiftColUnitC,
    preds: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        let schema: *const SiftColSchema = r.src().schema;
        let mut taken = 0u64;
        for i in 0..npreds {
            if i < 64 && ((taken >> i) & 1) != 0 {
                continue;
            }
            let pi = &*preds.add(i as usize);
            let def = (*schema).cols_ptr().add(pi.col as usize);
            if (*def).parent >= 0 {
                return Err(host_fail(|eb| {
                    invariant_fail_try(c"sift_col: element column requires group filters".as_ptr(), eb)
                }));
            }
            if sift_colw_is_wide_pred(&*def, &*pi) {
                if !colw_filter_impl(&*unit, pi, &mut *sel)? {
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
            if !r.chunk_filter(pi, other, sel, ptr::null_mut(), &mut merged)? {
                return Ok(false);
            }
            if merged {
                taken |= 1u64 << j;
            }
        }
        Ok((*sel).count > 0)
    }
}
/// The rows whose type is in `mask`.
fn rows_of_types(c: &Chunk<'_>, mask: u32, default: u8, keep: &mut [u64]) {
    let wants = |tag: u8| (mask >> tag) & 1 != 0;
    let mut tagged = vec![0; c.n.div_ceil(64) as usize];
    for tag in (SIFT_COLTAG_STRING..=SIFT_COLTAG_MAX).filter(|tag| wants(*tag)) {
        c.rows_of_tag(tag, &mut tagged);
        keep.iter_mut().zip(&tagged).for_each(|(keep, tagged)| *keep |= tagged);
    }
    c.rows_of_tag(SIFT_COLTAG_JNULL, &mut tagged);
    for (w, (keep, jnull)) in keep.iter_mut().zip(&tagged).enumerate() {
        let nulls = c.nulls.word(w);
        if wants(default) {
            let typed = (SIFT_COLTAG_STRING..=SIFT_COLTAG_BOOLEAN).fold(0, |all, tag| all | c.kind(tag).word(w));
            *keep |= !nulls & !typed;
        }
        if wants(SIFT_COLTAG_NONE) {
            *keep |= nulls & !c.ovf.word(w) & !jnull;
        }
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
        let r = ScanUnit::from_unit(unit);
        let skip = if r.cu().prow.is_null() {
            -1
        } else {
            let bits = opt_slice_mut((*sel).bits, (*sel).nwords as usize);
            if let Err(e) = r.select_point_rows(bits, (*sel).n) {
                return crate::guard::write_error(err, &e);
            }
            crate::scan::source::sift_col_sel_count(sel);
            r.cu().ppred
        };
        let arena = r.src().arena;
        drop(r);
        *used = skip >= 0;
        if skip < 0 {
            return status_out(filter_impl(unit, preds, npreds, sel), out, err);
        }
        let count = npreds.max(0) as usize;
        let rest = match sift_pg_base::pg::mem::alloc_typed_in::<SiftColPredC>(arena, count, false) {
            Ok(rest) => rest,
            Err(e) => return crate::guard::write_error(err, &e),
        };
        let before = count.min(skip as usize);
        let after = count.saturating_sub(before + 1);
        crate::guard::copy_opt(preds, rest, before);
        if after > 0 {
            crate::guard::copy_opt(preds.add(before + 1), rest.add(before), after);
        }
        status_out(filter_impl(unit, rest, (before + after) as c_int, sel), out, err)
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
        let mut r = ScanUnit::from_unit(unit);
        let mut merged = false;
        status_out(r.chunk_filter(p, ptr::null(), sel, ptr::null_mut(), &mut merged), out, err)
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
        let mut r = ScanUnit::from_unit(unit);
        let bits = opt_slice_mut((*sel).bits, (*sel).nwords as usize);
        status_out(
            r.filter_types(col, tagmask, deftag, mixed, bits, (*sel).n).map(|(count, k)| {
                *known = k;
                (*sel).count = count;
                count > 0
            }),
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
        let mut r = ScanUnit::from_unit(unit);
        let bits = opt_slice_mut(bits, col_nwords((*unit).nrows));
        status_out(r.ovf_bits(col, bits, (*unit).nrows), out, err)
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
        let mut r = ScanUnit::from_unit(unit);
        status_out(
            (|| -> Result<bool, SiftError> {
                if !(*r.cu().grp.add((*gp).group as usize)).ready {
                    r.ensure_group_loaded((*gp).group)?;
                }
                let g = r.cu().grp.add((*gp).group as usize);
                let mut el = <SiftColSelC as FromZeros>::new_zeroed();
                sel_alloc_impl(r.src_mut(), (*g).nelems, &mut el)?;
                set_ones(el.bits, (*g).nelems);
                let unknown = alloc_zero_in_typed::<u64>(r.src().arena, el.nwords as usize)?;
                let schema: *const SiftColSchema = r.src().schema;
                for i in 0..(*gp).npreds {
                    let pi = (*gp).preds.add(i as usize);
                    if i32::from((*(*schema).cols_ptr().add((*pi).col as usize)).parent) != (*gp).group {
                        return Err(host_fail(|eb| {
                            invariant_fail_try(c"sift_col: leaf is not an element of group".as_ptr(), eb)
                        }));
                    }
                    let mut merged = false;
                    if !r.chunk_filter(pi, ptr::null(), &mut el, unknown, &mut merged)? {
                        break;
                    }
                }
                let el_bits = opt_slice(el.bits, el.nwords as usize);
                let unk_bits = opt_slice(unknown, el.nwords as usize);
                let nw = (*sel).n.div_ceil(64);
                for w in 0..nw {
                    let mut x = *(*sel).bits.add(w as usize);
                    while x != 0 {
                        let row = w * 64 + x.trailing_zeros();
                        let lo = *(*g).eoff.add(row as usize);
                        let hi = *(*g).eoff.add(row as usize + 1);
                        let any = range_any(el_bits, lo, hi);
                        let maybe = range_any(unk_bits, lo, hi) || (!(*g).ovf.is_null() && bit_test((*g).ovf, row));
                        if !maybe && any == (*gp).negate {
                            bit_clear((*sel).bits, row);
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
    unsafe { crate::scan::filter_tids_pg_try(unit, filter.cast(), sel, out, err) }
}
pub unsafe extern "C" fn sift_rs_col_vet(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::scan::vet_pg_try(unit, sel, out, err) }
}
pub unsafe fn sift_col_unit_bridge_may(unit: *const SiftColUnitC, bridge: *const SiftTidBridge) -> bool {
    unsafe {
        let cu = (*unit).priv_ptr as *const ColUnitC;
        (*cu).v.keyed || tidbridge_probe_sb(bridge.cast(), (*cu).sb)
    }
}
