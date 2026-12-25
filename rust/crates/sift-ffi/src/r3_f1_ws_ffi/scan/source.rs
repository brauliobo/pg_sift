//! `src/col/f1/scan/scan.c` live Rust implementation.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip2_f1::ctest::{SiftCTestC, SiftColPredC};
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip2_f1::src_zone::SiftColPruneC;
use crate::flip2_f1::{SiftCZoneC, SiftColBatchC};
use crate::r3_f1_ws_ffi::abi::{
    SiftColSelC, SiftColUnitC, r3_a_cseg_zone_try, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
};
use crate::r3_f1_ws_ffi::err_from_buf;
use crate::r3_f1_ws_ffi::scan::filter::make_test_impl;
use crate::r3_f1_ws_ffi::scan::point_scope::scan_ptid_merge_runs;
use crate::r3_f1_ws_ffi::scan::prune::{sift_rs_scan_keep_cached, sift_rs_scan_prune_segment};
use crate::r3_f1_ws_ffi::scan::unit::{
    col_nwords, col_super_take_impl, segments_current_impl, unit_clean_impl,
};
use crate::r3_f1_ws_ffi::scan::view_mem::sift_rs_scan_load_mem;
use crate::r3_f1_ws_ffi::scan::{
    COL_TEST_CACHE, COLO_TABLE, CS_OFF_AHEAD_KEPT, CS_OFF_ARENA, CS_OFF_BACK, CS_OFF_BEGUN,
    CS_OFF_BOUND, CS_OFF_BOUND_COL, CS_OFF_CAPMEM, CS_OFF_CAPPTID, CS_OFF_CHEAD, CS_OFF_CNT,
    CS_OFF_COUNTED, CS_OFF_CU, CS_OFF_DIR, CS_OFF_FLAGS, CS_OFF_GALEAF1, CS_OFF_GB, CS_OFF_GCX,
    CS_OFF_GFMEM, CS_OFF_GFSRC, CS_OFF_GMEM, CS_OFF_GPER, CS_OFF_GPIN_LEAF, CS_OFF_GPIN_N,
    CS_OFF_HEAP_SBS, CS_OFF_HSTALE, CS_OFF_HVALID, CS_OFF_KEYS, CS_OFF_MCXT, CS_OFF_MEM,
    CS_OFF_MEMSEQ, CS_OFF_NCHEAD, CS_OFF_NGB, CS_OFF_NMEM, CS_OFF_NORDER, CS_OFF_NPTID,
    CS_OFF_NSEG, CS_OFF_NTESTS, CS_OFF_NWTOK, CS_OFF_OCUR, CS_OFF_ORDER, CS_OFF_PSTREAM,
    CS_OFF_PTID, CS_OFF_PTID_UNSORTED, CS_OFF_SCAN, CS_OFF_SCHEMA, CS_OFF_SEG, CS_OFF_SIG_GEN,
    CS_OFF_SUPER, CS_OFF_TEST_RING, CS_OFF_TESTS, CS_OFF_WTOK, CSEG_OFF_NSB, CSEG_OFF_SBDIR,
    ColCursorC, ColGroupC, ColMemC, ColTestC, ColUnitC, DIR_OFF_META, DIR_OFF_PARTIAL,
    SIFT_GORD_PIN_MAX, SiftColCountersFullC, SiftColSBRefC, SiftColVisibilityC,
    alloc_in_try as r3_b_alloc_in_try, alloc_zero_in_try as r3_b_alloc_zero_in_try, bit_test,
    check_status, palloc0_try as r3_b_palloc0_try, pfree_try as r3_b_pfree_try, r3_c_bits_count,
    r3_c_bits_to_idx, r3_c_check_access_try, r3_c_chunk_mcxt, r3_c_close_pg_try, r3_c_cpu_active,
    r3_c_cseg_dict_search_try, r3_c_cseg_dirty_try, r3_c_cseg_live_try, r3_c_cseg_unit_bytes,
    r3_c_cseg_unit_head_span, r3_c_cseg_unit_sb, r3_c_jitter, r3_c_key_range_equal,
    r3_c_load_memory_pg_try, r3_c_load_stored_pg_try, r3_c_open_pg_try, r3_c_open_table_pg_try,
    r3_c_sr_ahead_attach, r3_c_test_no_roots, repalloc_try, sb_pages, set_ones,
};
use sift_host::SiftError;

const AHEAD_GAP: u64 = 192 * 1024;
const AHEAD_CLUSTER: u64 = 512 * 1024;
const SIFT_COLZ_OVERFLOW: u32 = 0x8;

/// C-ABI mirror of `SiftF2Bound`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF2BoundC {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}

unsafe extern "C" {
    fn r3_c_invariant_fail_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn r3_c_vis_reset_pages(src: *mut c_void);
}

#[inline]
pub(crate) unsafe fn src_field<T: Copy>(src: *const c_void, off: usize) -> T {
    // SAFETY: Caller guarantees `src` is valid.
    unsafe { ptr::read((src as *const u8).add(off) as *const T) }
}

#[inline]
pub(crate) unsafe fn src_field_mut<T>(src: *mut c_void, off: usize) -> *mut T {
    // SAFETY: Caller guarantees `src` is valid.
    unsafe { (src as *mut u8).add(off) as *mut T }
}

#[inline]
unsafe fn src_cnt(src: *mut c_void) -> *mut SiftColCountersFullC {
    // SAFETY: Caller guarantees `src` is valid.
    unsafe { (src as *mut u8).add(CS_OFF_CNT) as *mut SiftColCountersFullC }
}

#[inline]
pub(crate) unsafe fn seg_nsb(seg: *const c_void) -> u32 {
    // SAFETY: `seg` is valid.
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_NSB) as *const u32) }
}

#[inline]
unsafe fn seg_sbdir(seg: *const c_void) -> *const SiftColSBRefC {
    // SAFETY: `seg` is valid.
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_SBDIR) as *const *const SiftColSBRefC) }
}

pub(crate) unsafe fn scan_add_mem_status(
    src: *mut c_void,
    b: *mut SiftColBatchC,
    lane: bool,
    xstamp: u32,
    roots: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `src` and `b` are valid.
    unsafe {
        let nmem = *src_field_mut::<c_int>(src, CS_OFF_NMEM);
        let capmem = *src_field_mut::<c_int>(src, CS_OFF_CAPMEM);
        let mem_ptr = src_field_mut::<*mut ColMemC>(src, CS_OFF_MEM);
        if nmem == capmem {
            let new_cap = (capmem * 2).max(16);
            let mut np = ptr::null_mut();
            let bytes = new_cap as usize * size_of::<ColMemC>();
            if (*mem_ptr).is_null() {
                check_status(r3_b_alloc_in_try(
                    src_field(src, CS_OFF_MCXT),
                    bytes,
                    &mut np,
                    err,
                ))?;
            } else {
                check_status(repalloc_try(*mem_ptr as *mut c_void, bytes, &mut np, err))?;
            }
            *mem_ptr = np as *mut ColMemC;
            *src_field_mut::<c_int>(src, CS_OFF_CAPMEM) = new_cap;
        }
        let seq = src_field_mut::<u32>(src, CS_OFF_MEMSEQ);
        *seq += 1;
        *(*mem_ptr).add(nmem as usize) = ColMemC {
            b,
            id: *seq,
            lane,
            xstamp,
            roots,
        };
        *src_field_mut::<c_int>(src, CS_OFF_NMEM) = nmem + 1;
        Ok(())
    }
}

pub(crate) unsafe fn scan_add_mem_impl(
    src: *mut c_void,
    b: *mut SiftColBatchC,
    lane: bool,
    xstamp: u32,
    roots: bool,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: Delegates to `scan_add_mem_status`.
    unsafe { scan_add_mem_status(src, b, lane, xstamp, roots, &mut eb) }
        .map_err(|st| err_from_buf(st, &eb))
}

unsafe fn same_pred(a: *const SiftColPredC, b: *const SiftColPredC) -> bool {
    // SAFETY: `a` and `b` are valid predicates.
    unsafe {
        if (*a).col != (*b).col || (*a).op != (*b).op || (*a).nvals != (*b).nvals {
            return false;
        }
        for i in 0..(*a).nvals as usize {
            let va = &*(*a).vals.add(i);
            let vb = &*(*b).vals.add(i);
            if va.len != vb.len {
                return false;
            }
            if va.len > 0
                && core::slice::from_raw_parts(va.v as *const u8, va.len as usize)
                    != core::slice::from_raw_parts(vb.v as *const u8, vb.len as usize)
            {
                return false;
            }
        }
        true
    }
}

unsafe fn test_drop(e: *mut ColTestC, err: *mut SiftErrBuf) {
    // SAFETY: `e` is a valid cache slot.
    unsafe {
        if (*e).seg.is_null() {
            return;
        }
        for i in 0..(*e).pred.nvals as usize {
            let _ = r3_b_pfree_try((*(*e).vals.add(i)).v as *mut c_void, err);
        }
        let _ = r3_b_pfree_try((*e).vals as *mut c_void, err);
        if !(*e).t.lut.is_null() {
            let _ = r3_b_pfree_try((*e).t.lut as *mut c_void, err);
        }
        if !(*e).t.set.is_null() {
            let _ = r3_b_pfree_try((*e).t.set as *mut c_void, err);
        }
    }
}

unsafe fn test_copy(
    src: *mut c_void,
    seg: *const c_void,
    p: *const SiftColPredC,
    err: *mut SiftErrBuf,
) -> Result<*mut ColTestC, SiftStatus> {
    // SAFETY: `src`, `seg`, `p` are valid.
    unsafe {
        let ring = src_field_mut::<u32>(src, CS_OFF_TEST_RING);
        let slot = (*ring as usize) % COL_TEST_CACHE;
        *ring = (*ring).wrapping_add(1);
        let tests = src_field_mut::<ColTestC>(src, CS_OFF_TESTS);
        let e = tests.add(slot);
        let ntests = src_field_mut::<c_int>(src, CS_OFF_NTESTS);
        if *ntests == COL_TEST_CACHE as c_int {
            test_drop(e, err);
        } else {
            *ntests += 1;
        }
        (*e).seg = seg;
        (*e).pred = *p;
        let mcxt = src_field(src, CS_OFF_MCXT);
        let mut vp = ptr::null_mut();
        check_status(r3_b_alloc_in_try(
            mcxt,
            (*p).nvals.max(1) as usize * size_of::<SiftColValueC>(),
            &mut vp,
            err,
        ))?;
        (*e).vals = vp as *mut SiftColValueC;
        for i in 0..(*p).nvals as usize {
            let src_v = &*(*p).vals.add(i);
            let dst_v = &mut *(*e).vals.add(i);
            *dst_v = *src_v;
            let mut sp = ptr::null_mut();
            check_status(r3_b_alloc_in_try(
                mcxt,
                src_v.len as usize + 1,
                &mut sp,
                err,
            ))?;
            if src_v.len > 0 {
                ptr::copy_nonoverlapping(src_v.v as *const u8, sp as *mut u8, src_v.len as usize);
            }
            dst_v.v = sp as usize;
        }
        (*e).pred.vals = (*e).vals;
        Ok(e)
    }
}

pub(crate) unsafe fn seg_test_status(
    src: *mut c_void,
    seg: *mut c_void,
    def: *const SiftColDef,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `src`, `seg`, `def`, `p`, `t` are valid.
    unsafe {
        if (*p).nvals < 1 {
            let mut d = ptr::null_mut();
            check_status(r3_c_cseg_dict_search_try(
                seg,
                (*p).col,
                (*p).op,
                &mut d,
                err,
            ))?;
            return make_test_impl(src, def, d, p, t, err);
        }
        let ntests: c_int = src_field(src, CS_OFF_NTESTS);
        let tests = src_field_mut::<ColTestC>(src, CS_OFF_TESTS);
        let mut e: *mut ColTestC = ptr::null_mut();
        for i in 0..ntests as usize {
            let cand = tests.add(i);
            if (*cand).seg == seg && same_pred(&(*cand).pred, p) {
                e = cand;
                break;
            }
        }
        if e.is_null() {
            let old = sift_r3_mcxt_switch(src_field(src, CS_OFF_MCXT));
            let res = (|| -> Result<*mut ColTestC, SiftStatus> {
                let ne = test_copy(src, seg, p, err)?;
                let mut d = ptr::null_mut();
                check_status(r3_c_cseg_dict_search_try(
                    seg,
                    (*p).col,
                    (*p).op,
                    &mut d,
                    err,
                ))?;
                make_test_impl(src, def, d, &(*ne).pred, &mut (*ne).t, err)?;
                Ok(ne)
            })();
            sift_r3_mcxt_switch(old);
            e = res?;
        }
        *t = (*e).t;
        (*t).pred = p;
        Ok(())
    }
}

pub(crate) unsafe fn seg_test_impl(
    src: *mut c_void,
    seg: *mut c_void,
    def: *const SiftColDef,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: Delegates to `seg_test_status`.
    unsafe { seg_test_status(src, seg, def, p, t, &mut eb) }.map_err(|st| err_from_buf(st, &eb))
}

unsafe fn next_ahead_unit(c: *const ColCursorC, mut u: u32) -> u32 {
    // SAFETY: `c` and `ahead_kept` are valid.
    unsafe {
        let nsb = seg_nsb((*c).seg);
        let sbdir = seg_sbdir((*c).seg);
        let kept: *const u64 = src_field((*c).src, CS_OFF_AHEAD_KEPT);
        while u < nsb && !bit_test(kept, (*sbdir.add(u as usize)).id) {
            u += 1;
        }
        u
    }
}

/// # Safety
/// Called by `sift_sr_ahead` with a valid `ColCursorC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cursor_ahead(
    arg: *mut c_void,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    // SAFETY: `arg` is a valid `ColCursorC`.
    unsafe {
        let c = arg as *mut ColCursorC;
        let seg = (*c).seg;
        let nsb = seg_nsb(seg);
        let sbdir = seg_sbdir(seg);
        if src_field::<bool>((*c).src, CS_OFF_SUPER) {
            return false;
        }
        let mut u = next_ahead_unit(c, (*c).ahead.max((*c).cur));
        while u < nsb {
            if u >= (*c).ahead_end {
                let mut v = u;
                let u_ref = &*sbdir.add(u as usize);
                let mut end = u_ref.off + u_ref.len as u64;
                let mut kept = u_ref.len as u64;
                let mut w = next_ahead_unit(c, u + 1);
                while w < nsb && (*sbdir.add(w as usize)).off.saturating_sub(end) < AHEAD_GAP {
                    let w_ref = &*sbdir.add(w as usize);
                    v = w;
                    end = w_ref.off + w_ref.len as u64;
                    kept += w_ref.len as u64;
                    w = next_ahead_unit(c, w + 1);
                }
                (*c).ahead_end = v + 1;
                let span = end - u_ref.off;
                (*c).ahead_skip = span > AHEAD_CLUSTER && kept * 2 >= span;
            }
            if !(*c).ahead_skip {
                r3_c_cseg_unit_head_span(seg, u, off, len);
                (*c).ahead = u + 1;
                return true;
            }
            (*c).ahead = (*c).ahead_end;
            u = next_ahead_unit(c, (*c).ahead_end);
        }
        (*c).ahead = nsb;
        false
    }
}

#[inline]
fn zone_better(b: &SiftF2BoundC, x: &SiftCZoneC, y: &SiftCZoneC) -> bool {
    if b.desc { x.max > y.max } else { x.min < y.min }
}

unsafe fn best_at_end(src: *mut c_void, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        let bound = &*src_field::<*const SiftF2BoundC>(src, CS_OFF_BOUND);
        let bcol: c_int = src_field(src, CS_OFF_BOUND_COL);
        let mut votes = 0i32;
        for i in 0..nseg as usize {
            let seg = (*segs.add(i)).seg;
            let nsb = seg_nsb(seg);
            if nsb < 2 {
                continue;
            }
            let mut first = SiftCZoneC::default();
            let mut last = SiftCZoneC::default();
            check_status(r3_a_cseg_zone_try(seg, bcol, 0, &mut first, err))?;
            check_status(r3_a_cseg_zone_try(seg, bcol, nsb - 1, &mut last, err))?;
            votes += i32::from(zone_better(bound, &last, &first))
                - i32::from(zone_better(bound, &first, &last));
        }
        Ok(votes > 0)
    }
}

unsafe fn bound_excludes(
    src: *const c_void,
    c: *mut ColCursorC,
    u: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `c` are valid.
    unsafe {
        let bp: *const SiftF2BoundC = src_field(src, CS_OFF_BOUND);
        if bp.is_null() || !(*bp).active {
            return Ok(false);
        }
        let b = &*bp;
        let bcol: c_int = src_field(src, CS_OFF_BOUND_COL);
        let mut z = SiftCZoneC::default();
        check_status(r3_a_cseg_zone_try((*c).seg, bcol, u, &mut z, err))?;
        if (z.flags & SIFT_COLZ_OVERFLOW) != 0
            || z.nnull >= z.nvals
            || (b.nulls_first && z.nnull > 0)
        {
            return Ok(false);
        }
        if b.ties {
            Ok(if b.desc {
                z.max < b.value
            } else {
                z.min > b.value
            })
        } else {
            Ok(if b.desc {
                z.max <= b.value
            } else {
                z.min >= b.value
            })
        }
    }
}

unsafe fn cursor_fwd(src: *mut c_void, c: *mut ColCursorC) -> bool {
    // SAFETY: `src` and `c` are valid.
    unsafe {
        let counted: u32 = src_field(src, CS_OFF_COUNTED);
        let sig_gen: u32 = src_field(src, CS_OFF_SIG_GEN);
        let count_em = counted == 0 || counted != sig_gen;
        while (*c).cur < (*c).end {
            let w = ((*c).cur / 64) as usize;
            let b = (*c).cur % 64;
            let kept = *(*c).keep.add(w) >> b;
            if (kept & 1) != 0 {
                break;
            }
            let step = if kept != 0 {
                kept.trailing_zeros()
            } else {
                64 - b
            };
            let run = step.min((*c).end - (*c).cur);
            if count_em {
                let cnt = src_cnt(src);
                (*cnt).units_pruned += run as u64;
                let mask = if run == 64 {
                    u64::MAX
                } else {
                    (1u64 << run) - 1
                };
                (*cnt).units_set += ((*(*c).setcut.add(w) >> b) & mask).count_ones() as u64;
            }
            (*c).cur += run;
        }
        (*c).cur < (*c).end
    }
}

unsafe fn cursor_prev(src: *mut c_void, c: *mut ColCursorC) -> bool {
    // SAFETY: `src` and `c` are valid.
    unsafe {
        let counted: u32 = src_field(src, CS_OFF_COUNTED);
        let sig_gen: u32 = src_field(src, CS_OFF_SIG_GEN);
        let count_em = counted == 0 || counted != sig_gen;
        while (*c).end > (*c).cur {
            let u = (*c).end - 1;
            if bit_test((*c).keep, u) {
                break;
            }
            if count_em {
                let cnt = src_cnt(src);
                (*cnt).units_pruned += 1;
                (*cnt).units_set += u64::from(bit_test((*c).setcut, u));
            }
            (*c).end -= 1;
        }
        (*c).end > (*c).cur
    }
}

#[inline]
unsafe fn cursor_unit(src: *const c_void, c: *const ColCursorC) -> u32 {
    // SAFETY: `src` and `c` are valid.
    unsafe {
        if src_field::<bool>(src, CS_OFF_BACK) {
            (*c).end - 1
        } else {
            (*c).cur
        }
    }
}

#[inline]
unsafe fn cursor_step(src: *const c_void, c: *mut ColCursorC) {
    // SAFETY: `src` and `c` are valid.
    unsafe {
        if src_field::<bool>(src, CS_OFF_BACK) {
            (*c).end -= 1;
        } else {
            (*c).cur += 1;
        }
    }
}

#[inline]
unsafe fn walk_rank(src: *const c_void, sb: u32) -> u32 {
    // SAFETY: `src` is valid.
    unsafe {
        if src_field::<bool>(src, CS_OFF_BACK) {
            u32::MAX - 1 - sb
        } else {
            sb
        }
    }
}

unsafe fn cursor_head(src: *mut c_void, c: *mut ColCursorC, rank: &mut u32) -> bool {
    // SAFETY: `src` and `c` are valid.
    unsafe {
        let ok = if src_field::<bool>(src, CS_OFF_BACK) {
            cursor_prev(src, c)
        } else {
            cursor_fwd(src, c)
        };
        if !ok {
            return false;
        }
        let u = cursor_unit(src, c);
        *rank = walk_rank(src, (*seg_sbdir((*c).seg).add(u as usize)).id);
        true
    }
}

fn heap_sift_down(a: &mut [u64], mut i: usize) {
    let n = a.len();
    loop {
        let l = 2 * i + 1;
        if l >= n {
            break;
        }
        let r = l + 1;
        let smallest = if r < n && a[r] < a[l] { r } else { l };
        if a[smallest] < a[i] {
            a.swap(i, smallest);
            i = smallest;
        } else {
            break;
        }
    }
}

unsafe fn cursor_heap_top(src: *mut c_void, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let chead_p = src_field_mut::<*mut u64>(src, CS_OFF_CHEAD);
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        if (*chead_p).is_null() {
            let mut p = ptr::null_mut();
            check_status(r3_b_alloc_in_try(
                r3_c_chunk_mcxt(segs as *const c_void),
                nseg.max(1) as usize * size_of::<u64>(),
                &mut p,
                err,
            ))?;
            *chead_p = p as *mut u64;
        }
        let chead = *chead_p;
        let nchead = src_field_mut::<c_int>(src, CS_OFF_NCHEAD);
        let hvalid = src_field_mut::<bool>(src, CS_OFF_HVALID);
        let hstale = src_field_mut::<bool>(src, CS_OFF_HSTALE);
        let mut rank = 0u32;
        if !*hvalid {
            *nchead = 0;
            for i in 0..nseg {
                if cursor_head(src, segs.add(i as usize), &mut rank) {
                    *chead.add(*nchead as usize) = ((rank as u64) << 32) | (i as u32 as u64);
                    *nchead += 1;
                }
            }
            let slice = core::slice::from_raw_parts_mut(chead, *nchead as usize);
            for i in (0..slice.len() / 2).rev() {
                heap_sift_down(slice, i);
            }
            *hvalid = true;
        } else if *hstale {
            let i = (*chead as u32) as usize;
            if cursor_head(src, segs.add(i), &mut rank) {
                *chead = ((rank as u64) << 32) | (i as u32 as u64);
            } else {
                *nchead -= 1;
                *chead = *chead.add(*nchead as usize);
            }
            if *nchead > 0 {
                heap_sift_down(core::slice::from_raw_parts_mut(chead, *nchead as usize), 0);
            }
        }
        *hstale = false;
        Ok(())
    }
}

unsafe fn cursor_best(
    src: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut ColCursorC, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        loop {
            cursor_heap_top(src, err)?;
            let nchead: c_int = src_field(src, CS_OFF_NCHEAD);
            if nchead <= 0 {
                return Ok(ptr::null_mut());
            }
            let chead: *const u64 = src_field(src, CS_OFF_CHEAD);
            let c = segs.add((*chead as u32) as usize);
            if !bound_excludes(src, c, cursor_unit(src, c), err)? {
                return Ok(c);
            }
            (*src_cnt(src)).units_pruned += 1;
            cursor_step(src, c);
            *src_field_mut::<bool>(src, CS_OFF_HSTALE) = true;
        }
    }
}

unsafe fn cursor_next_kept(c: *const ColCursorC, mut u: u32) -> u32 {
    // SAFETY: `c` is valid.
    unsafe {
        if src_field::<bool>((*c).src, CS_OFF_BACK) {
            while u > (*c).cur {
                u -= 1;
                if bit_test((*c).keep, u) {
                    return u;
                }
            }
            return u32::MAX;
        }
        u += 1;
        while u < (*c).end {
            if bit_test((*c).keep, u) {
                return u;
            }
            u += 1;
        }
        if !src_field::<*mut u64>((*c).src, CS_OFF_AHEAD_KEPT).is_null() {
            let nu = next_ahead_unit(c, u);
            if nu < seg_nsb((*c).seg) {
                return nu;
            }
        }
        u32::MAX
    }
}

pub(crate) unsafe fn sel_alloc_impl(
    src: *mut c_void,
    n: u32,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `src` and `sel` are valid.
    unsafe {
        (*sel).n = n;
        (*sel).nwords = col_nwords(n) as u32;
        let mut p = ptr::null_mut();
        // +1 guard word because `flip2_f1::ctest::col_nwords` writes `ceil(n/64)+1` words
        // when `n % 512 > 448` (exceeding `SIFT_COL_NWORDS(n)` by 1 word).
        check_status(r3_b_alloc_zero_in_try(
            src_field(src, CS_OFF_ARENA),
            ((*sel).nwords as usize + 1) * size_of::<u64>(),
            &mut p,
            err,
        ))?;
        (*sel).bits = p as *mut u64;
        (*sel).count = 0;
        Ok(())
    }
}

pub(crate) mod ops;
pub use ops::*;
