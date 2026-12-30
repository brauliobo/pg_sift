use crate::abi::ws::{SiftColSelC, SiftColUnitC, cseg_zone_try, sift_r3_mcxt_reset};
use crate::common::err_from_buf;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::SiftColPruneC;
use crate::core::{SiftCZoneC, SiftColBatchC};
use crate::scan::filter::make_test_impl;
use crate::scan::point_scope::scan_ptid_merge_runs;
use crate::scan::prune::{sift_rs_scan_keep_cached, sift_rs_scan_prune_segment};
use crate::scan::unit::{col_nwords, col_super_take_impl, segments_current_impl, unit_clean_impl};
use crate::scan::view_mem::sift_rs_scan_load_mem;
use crate::scan::{
    COL_TEST_CACHE, COLO_TABLE, ColCursorC, ColGroupC, ColMemC, ColTestC, ColUnitC, DIR_OFF_META,
    DIR_OFF_PARTIAL, SiftColCountersC, SiftColVisibilityC, alloc_in_try, alloc_zero_in_try,
    bit_test, bits_count, bits_to_idx, check_access_try, check_status, chunk_mcxt, close_pg_try,
    cpu_active, cseg_dict_search_try, cseg_live_try, cseg_unit_sb, jitter, load_memory_pg_try,
    load_stored_pg_try, open_pg_try, open_table_pg_try, palloc0_try, pfree_try, repalloc_try,
    sb_pages, set_ones, sr_ahead_attach, test_no_roots,
};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const AHEAD_GAP: u64 = 192 * 1024;
const AHEAD_CLUSTER: u64 = 512 * 1024;
use crate::consts::SIFT_COLZ_OVERFLOW;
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
use crate::leaf::scan_visibility::{invariant_fail_try, vis_reset_pages};
#[inline]
pub(crate) fn seg_nsb(seg: &sift_pg_col::host::types::SiftColSegmentC) -> u32 {
    seg.nsb
}
pub(crate) unsafe fn scan_add_mem_status(
    src: *mut crate::abi::src::SiftColSourceC,
    b: *mut SiftColBatchC,
    lane: bool,
    xstamp: u32,
    roots: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let nmem = (*src).nmem;
        let capmem = (*src).capmem;
        let mem_ptr = &raw mut (*src).mem;
        if nmem == capmem {
            let new_cap = (capmem * 2).max(16);
            let mut np = ptr::null_mut();
            let bytes = new_cap as usize * size_of::<ColMemC>();
            if (*mem_ptr).is_null() {
                check_status(alloc_in_try((*src).mcxt, bytes, &mut np, err))?;
            } else {
                check_status(repalloc_try(
                    (*mem_ptr as *mut u8).cast(),
                    bytes,
                    &mut np,
                    err,
                ))?;
            }
            *mem_ptr = np as *mut ColMemC;
            (*src).capmem = new_cap;
        }
        let seq = &raw mut (*src).memseq;
        *seq += 1;
        *(*mem_ptr).add(nmem as usize) = ColMemC {
            b,
            id: *seq,
            lane,
            xstamp,
            roots,
        };
        (*src).nmem = nmem + 1;
        Ok(())
    }
}
pub(crate) unsafe fn scan_add_mem_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    b: *mut SiftColBatchC,
    lane: bool,
    xstamp: u32,
    roots: bool,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    unsafe { scan_add_mem_status(src, b, lane, xstamp, roots, &mut eb) }
        .map_err(|st| err_from_buf(st, &eb))
}
unsafe fn same_pred(a: *const SiftColPredC, b: *const SiftColPredC) -> bool {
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
                && crate::guard::opt_slice(va.v as *const u8, va.len as usize)
                    != crate::guard::opt_slice(vb.v as *const u8, vb.len as usize)
            {
                return false;
            }
        }
        true
    }
}
unsafe fn test_drop(e: *mut ColTestC, err: &mut SiftErrBuf) {
    unsafe {
        if (*e).seg.is_null() {
            return;
        }
        for i in 0..(*e).pred.nvals as usize {
            let _ = pfree_try(((*(*e).vals.add(i)).v as *mut u8).cast(), err);
        }
        let _ = pfree_try(((*e).vals as *mut u8).cast(), err);
        if !(*e).t.lut.is_null() {
            let _ = pfree_try(((*e).t.lut as *mut u8).cast(), err);
        }
        if !(*e).t.set.is_null() {
            let _ = pfree_try(((*e).t.set as *mut u8).cast(), err);
        }
    }
}
unsafe fn test_copy(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    p: *const SiftColPredC,
    err: &mut SiftErrBuf,
) -> Result<*mut ColTestC, SiftStatus> {
    unsafe {
        let ring = &mut (*src).test_ring.count;
        let slot = (*ring as usize) % COL_TEST_CACHE;
        *ring = ring.wrapping_add(1);
        let tests = (*src).tests.as_mut_ptr();
        let e = tests.add(slot);
        let ntests = &raw mut (*src).ntests;
        if *ntests == COL_TEST_CACHE as i32 {
            test_drop(e, err);
        } else {
            *ntests += 1;
        }
        (*e).seg = seg;
        (*e).pred = *p;
        let mcxt = (*src).mcxt;
        let mut vp = ptr::null_mut();
        check_status(alloc_in_try(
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
            check_status(alloc_in_try(mcxt, src_v.len as usize + 1, &mut sp, err))?;
            if src_v.len > 0 {
                sift_pg_base::guard::copy_opt(
                    src_v.v as *const u8,
                    sp as *mut u8,
                    src_v.len as usize,
                );
            }
            dst_v.v = sp as usize;
        }
        (*e).pred.vals = (*e).vals;
        Ok(e)
    }
}
pub(crate) unsafe fn seg_test_status(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    def: *const SiftColDef,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if (*p).nvals < 1 {
            let mut d = ptr::null_mut();
            check_status(cseg_dict_search_try(seg, (*p).col, (*p).op, &mut d, err))?;
            return make_test_impl(&mut *src, def, d, p, t, err);
        }
        let ntests: c_int = (*src).ntests;
        let tests = (*src).tests.as_mut_ptr();
        let mut e: *mut ColTestC = ptr::null_mut();
        for i in 0..ntests as usize {
            let cand = tests.add(i);
            if (*cand).seg == seg && same_pred(&(*cand).pred, p) {
                e = cand;
                break;
            }
        }
        if e.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*src).mcxt);
            let res = (|| -> Result<*mut ColTestC, SiftStatus> {
                let ne = test_copy(src, seg, p, err)?;
                let mut d = ptr::null_mut();
                check_status(cseg_dict_search_try(seg, (*p).col, (*p).op, &mut d, err))?;
                make_test_impl(&mut *src, def, d, &(*ne).pred, &mut (*ne).t, err)?;
                Ok(ne)
            })();
            drop(_old_mcxt);
            e = res?;
        }
        *t = (*e).t;
        (*t).pred = p;
        Ok(())
    }
}
pub(crate) unsafe fn seg_test_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    def: *const SiftColDef,
    p: *const SiftColPredC,
    t: &mut SiftCTestC,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    unsafe { seg_test_status(src, seg, def, p, t, &mut eb) }.map_err(|st| err_from_buf(st, &eb))
}
unsafe fn next_ahead_unit(c: *const ColCursorC, u: u32) -> u32 {
    unsafe {
        let nsb = seg_nsb(&*(*c).seg);
        let sbdir = (*(*c).seg).sbdir;
        let kept: *const u64 = (*(*c).src).ahead_kept;
        (u..nsb)
            .find(|&x| bit_test(kept, (*sbdir.add(x as usize)).id))
            .unwrap_or(nsb)
    }
}
pub unsafe extern "C" fn sift_rs_cursor_ahead(
    arg: *mut c_void,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    unsafe {
        let c = arg as *mut ColCursorC;
        let seg = (*c).seg;
        let nsb = seg_nsb(&*seg);
        let sbdir = (*seg).sbdir;
        if (*(*c).src).super_flag {
            return false;
        }
        let mut u = next_ahead_unit(c, (*c).ahead.max((*c).cur));
        loop {
            if u >= nsb {
                break;
            }
            if u >= (*c).ahead_end {
                let mut v = u;
                let u_ref = &*sbdir.add(u as usize);
                let mut end = u_ref.off + u_ref.len as u64;
                let mut kept = u_ref.len as u64;
                let mut w = next_ahead_unit(c, u + 1);
                loop {
                    if w >= nsb || (*sbdir.add(w as usize)).off.saturating_sub(end) >= AHEAD_GAP {
                        break;
                    }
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
                crate::seg::core::sift_cseg_unit_head_span(&*seg, u, off, len);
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
unsafe fn best_at_end(
    src: *mut crate::abi::src::SiftColSourceC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let nseg: c_int = (*src).nseg;
        let segs: *mut ColCursorC = (*src).seg;
        let bound = &*(*src).bound.cast::<SiftF2BoundC>();
        let bcol: c_int = (*src).bound_col;
        let mut votes = 0i32;
        for i in 0..nseg as usize {
            let seg = (*segs.add(i)).seg;
            let nsb = seg_nsb(&*seg);
            if nsb < 2 {
                continue;
            }
            let (mut first, mut last) = (SiftCZoneC::default(), SiftCZoneC::default());
            check_status(cseg_zone_try(seg, bcol, 0, &mut first, err))?;
            check_status(cseg_zone_try(seg, bcol, nsb - 1, &mut last, err))?;
            votes += i32::from(zone_better(bound, &last, &first))
                - i32::from(zone_better(bound, &first, &last));
        }
        Ok(votes > 0)
    }
}
unsafe fn bound_excludes(
    src: *const crate::abi::src::SiftColSourceC,
    c: *mut ColCursorC,
    u: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let bp = (*src).bound.cast::<SiftF2BoundC>();
        if bp.is_null() || !(*bp).active {
            return Ok(false);
        }
        let b = &*bp;
        let bcol: c_int = (*src).bound_col;
        let mut z = SiftCZoneC::default();
        check_status(cseg_zone_try((*c).seg, bcol, u, &mut z, err))?;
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
unsafe fn cursor_fwd(src: *mut crate::abi::src::SiftColSourceC, c: *mut ColCursorC) -> bool {
    unsafe {
        let counted: u32 = (*src).counted;
        let sig_gen: u32 = (*src).sig_gen;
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
                let cnt = &raw mut (*src).cnt;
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
unsafe fn cursor_prev(src: *mut crate::abi::src::SiftColSourceC, c: *mut ColCursorC) -> bool {
    unsafe {
        let counted: u32 = (*src).counted;
        let sig_gen: u32 = (*src).sig_gen;
        let count_em = counted == 0 || counted != sig_gen;
        while (*c).end > (*c).cur {
            let u = (*c).end - 1;
            if bit_test((*c).keep, u) {
                break;
            }
            if count_em {
                let cnt = &raw mut (*src).cnt;
                (*cnt).units_pruned += 1;
                (*cnt).units_set += u64::from(bit_test((*c).setcut, u));
            }
            (*c).end -= 1;
        }
        (*c).end > (*c).cur
    }
}
#[inline]
unsafe fn cursor_unit(src: *const crate::abi::src::SiftColSourceC, c: *const ColCursorC) -> u32 {
    unsafe { if (*src).back { (*c).end - 1 } else { (*c).cur } }
}
#[inline]
unsafe fn cursor_step(src: *const crate::abi::src::SiftColSourceC, c: *mut ColCursorC) {
    unsafe {
        if (*src).back {
            (*c).end -= 1;
        } else {
            (*c).cur += 1;
        }
    }
}
#[inline]
unsafe fn walk_rank(src: *const crate::abi::src::SiftColSourceC, sb: u32) -> u32 {
    unsafe { if (*src).back { u32::MAX - 1 - sb } else { sb } }
}
unsafe fn cursor_head(
    src: *mut crate::abi::src::SiftColSourceC,
    c: *mut ColCursorC,
    rank: &mut u32,
) -> bool {
    unsafe {
        let ok = if (*src).back {
            cursor_prev(src, c)
        } else {
            cursor_fwd(src, c)
        };
        if !ok {
            return false;
        }
        let u = cursor_unit(src, c);
        *rank = walk_rank(src, (*(*(*c).seg).sbdir.add(u as usize)).id);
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
unsafe fn cursor_heap_top(
    src: *mut crate::abi::src::SiftColSourceC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let chead_p = &raw mut (*src).chead;
        let nseg: c_int = (*src).nseg;
        let segs: *mut ColCursorC = (*src).seg;
        if (*chead_p).is_null() {
            let mut p = ptr::null_mut();
            check_status(alloc_in_try(
                chunk_mcxt((segs as *const u8).cast()),
                nseg.max(1) as usize * size_of::<u64>(),
                &mut p,
                err,
            ))?;
            *chead_p = p as *mut u64;
        }
        let chead = *chead_p;
        let nchead = &raw mut (*src).nchead;
        let hvalid = &raw mut (*src).hvalid;
        let hstale = &raw mut (*src).hstale;
        let mut rank = 0u32;
        if !*hvalid {
            *nchead = 0;
            for i in 0..nseg {
                if cursor_head(src, segs.add(i as usize), &mut rank) {
                    *chead.add(*nchead as usize) = ((rank as u64) << 32) | (i as u32 as u64);
                    *nchead += 1;
                }
            }
            let slice = crate::guard::opt_slice_mut(chead, (*nchead).max(0) as usize);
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
                heap_sift_down(
                    crate::guard::opt_slice_mut(chead, (*nchead).max(0) as usize),
                    0,
                );
            }
        }
        *hstale = false;
        Ok(())
    }
}
unsafe fn cursor_best(
    src: *mut crate::abi::src::SiftColSourceC,
    err: &mut SiftErrBuf,
) -> Result<*mut ColCursorC, SiftStatus> {
    unsafe {
        let segs: *mut ColCursorC = (*src).seg;
        loop {
            cursor_heap_top(src, err)?;
            let nchead: c_int = (*src).nchead;
            if nchead <= 0 {
                return Ok(ptr::null_mut());
            }
            let chead: *const u64 = (*src).chead;
            let c = segs.add((*chead as u32) as usize);
            if !bound_excludes(src, c, cursor_unit(src, c), err)? {
                return Ok(c);
            }
            (*src).cnt.units_pruned += 1;
            cursor_step(src, c);
            (*src).hstale = true;
        }
    }
}
unsafe fn cursor_next_kept(c: *const ColCursorC, u: u32) -> u32 {
    unsafe {
        if (*(*c).src).back {
            return ((*c).cur..u)
                .rev()
                .find(|&x| bit_test((*c).keep, x))
                .unwrap_or(u32::MAX);
        }
        let start = u + 1;
        if let Some(found) = (start..(*c).end).find(|&x| bit_test((*c).keep, x)) {
            return found;
        }
        if !(*(*c).src).ahead_kept.is_null() {
            let nu = next_ahead_unit(c, start.max((*c).end));
            if nu < seg_nsb(&*(*c).seg) {
                return nu;
            }
        }
        u32::MAX
    }
}
pub(crate) unsafe fn sel_alloc_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    n: u32,
    sel: *mut SiftColSelC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        (*sel).n = n;
        (*sel).nwords = col_nwords(n) as u32;
        let mut p = ptr::null_mut();
        check_status(alloc_zero_in_try(
            (*src).arena,
            ((*sel).nwords as usize + 1) * size_of::<u64>(),
            &mut p,
            err,
        ))?;
        (*sel).bits = p as *mut u64;
        (*sel).count = 0;
        Ok(())
    }
}
pub mod ops;
pub use ops::*;
