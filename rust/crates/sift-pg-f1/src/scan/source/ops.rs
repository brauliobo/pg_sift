use super::*;
use crate::scan::ColUnit;
use crate::scan::ahead;
use crate::scan::unit::arena_filled;
use sift_abi::handles::SiftMetaPageData;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub fn sift_rs_col_check_access(heap: &sift_abi::HostRel, flags: u32, err: &mut SiftErrBuf) -> SiftStatus {
    check_access_try(heap, flags, err)
}
pub use crate::leaf::scan_open::sift_rs_col_open;
pub unsafe extern "C" fn sift_rs_col_close(src: *mut sift_abi::HostColSource, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { close_pg_try(&mut *src.cast(), &mut *err) }
}
pub fn sift_col_unit_bytes(src: &SiftColSourceC) -> usize {
    src.cursors.iter().map(|c| crate::seg::unitbuf::sift_cseg_unit_bytes(c.segment().record())).sum()
}
pub unsafe fn sift_col_covers(src: &SiftColSourceC, keys: Option<&SiftKeyRangeC>) -> bool {
    unsafe {
        if !src.directory().partial {
            return true;
        }
        use sift_pg_core::sys::root::range::SiftKeyRange;
        keys.is_some_and(|key| {
            (&*(&raw const src.keys).cast::<SiftKeyRange>()).equal(&*ptr::from_ref(key).cast::<SiftKeyRange>())
        })
    }
}
pub(crate) unsafe fn sift_rs_col_current(src: &mut SiftColSourceC) -> Result<bool, SiftError> {
    Ok(src.flags & COLO_TABLE == 0 && unsafe { segments_current_impl(src)? })
}
pub(crate) unsafe fn sift_rs_col_rescan(src: &mut SiftColSourceC) -> Result<bool, SiftError> {
    unsafe {
        if src.begun || src.super_flag || (src.flags & COLO_TABLE) != 0 || !segments_current_impl(src)? {
            return Ok(false);
        }
        src.release_unit();
        src.gmem = Default::default();
        src.gfmem = Default::default();
        let gcx = src.gcx;
        if !gcx.is_null() {
            sift_r3_mcxt_reset(gcx);
        }
        src.gb.clear();
        src.gfsrc = false;
        src.gpin_leaf = -1;
        src.galeaf1 = 0;
        src.gpin_n = 0;
        src.gper = 0;
        sift_pg_base::zero::zero_slice(&raw mut src.cnt, 1);
        src.cnt.segments = src.cursors.len() as u64;
        vis_reset_pages(src);
        Ok(true)
    }
}
pub unsafe fn sift_col_ncols(src: &sift_abi::HostColSource) -> c_int {
    unsafe { (*(*ptr::from_ref(src).cast::<SiftColSourceC>()).schema).ncols_raw() }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_def(src: *const sift_abi::HostColSource, col: c_int) -> *const SiftColDef {
    unsafe { &(*src.cast::<SiftColSourceC>()).schema().cols()[col as usize] }
}
pub fn sift_col_heap_sbs(src: &SiftColSourceC) -> u32 {
    src.heap_sbs
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_source_meta(src: *const SiftColSourceC) -> *const SiftMetaPageData {
    unsafe { (&raw const (*(*src).dir).meta).cast() }
}
pub unsafe fn sift_col_counters(src: &sift_abi::HostColSource) -> SiftColCountersC {
    let mut counters = unsafe { (*ptr::from_ref(src).cast::<SiftColSourceC>()).cnt };
    counters.simd = sift_pg_base::cpu::active();
    counters
}
pub unsafe fn sift_col_drop_batches(src: &mut SiftColSourceC, sb_lo: u32, sb_hi: u32) {
    src.mem.retain(|m| (sb_lo..sb_hi).contains(&unsafe { m.b.as_ref() }.sb));
}
pub(crate) unsafe fn add_batch(src: &mut SiftColSourceC, batch: &SiftColBatchC) -> Result<(), SiftError> {
    src.wtok = None;
    unsafe { scan_add_mem_impl(src, batch, false, 0) };
    Ok(())
}
pub unsafe fn sift_col_set_bound(src: &mut SiftColSourceC, col: c_int, bound: &SiftF2BoundC) {
    src.bound = Some((col, core::ptr::NonNull::from(bound)));
}
pub unsafe fn sift_rs_col_begin_zones(
    src: &mut SiftColSourceC,
    preds: &[SiftColPredC],
    zones: &[SiftColPruneC],
    sb_lo: u32,
    sb_hi: u32,
) -> Result<(), SiftError> {
    unsafe {
        src.release_unit();
        src.begun = true;
        ahead::set(src, false);
        for cursor in &mut src.cursors {
            cursor.lazy = None;
        }
        let scan_cx = src.scan;
        sift_r3_mcxt_reset(scan_cx);
        McxtRef::from_raw(scan_cx).switch(|| {
            let ncols = src.schema().ncols_raw();
            for pred in preds {
                let col = pred.col;
                if col < 0 || col >= ncols {
                    return Err(host_fail(|eb| invariant_fail_try(c"sift_col: predicate column out of range", eb)));
                }
            }
            let tree = crate::scan::prune::Pruning::new(preds, zones);
            let cached = scan_keep_cached_impl(src, tree)?;
            src.back = best_at_end(src)?;
            src.ptid.clear();
            src.ptid_unsorted = false;
            src.pstream = 0;
            let mut cursors = core::mem::take(&mut src.cursors);
            let result = cursors
                .iter_mut()
                .try_for_each(|cursor| scan_prune_segment_impl(src, cursor, tree, sb_lo, sb_hi, cached));
            src.cursors = cursors;
            result?;
            ahead::set(src, true);
            if src.ptid_unsorted {
                src.ptid.sort_unstable();
            }
            sift_rs_scan_load_mem(src, preds)?;
            src.order.clear();
            for (i, member) in src.mem.iter().enumerate() {
                let batch = member.b.as_ref();
                if batch.nrows > 0 && (sb_lo..sb_hi).contains(&batch.sb) {
                    src.order.push(i);
                }
            }
            sift_host::sort::sort_by_key(&mut src.order, |&i| {
                let m = &src.mem[i];
                (m.b.as_ref().sb, m.id)
            });
            src.ocur = 0;
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_col_next(src: &mut SiftColSourceC, unit: &mut SiftColUnitC) -> Result<bool, SiftError> {
    unsafe {
        let arena = src.unit.arena().as_ptr();
        sift_r3_mcxt_reset(arena);
        let arena = McxtRef::from_raw(arena);
        arena.switch(|| {
            let best = cursor_best(src)?;
            let mut brank = u32::MAX;
            let mut bsb = 0u32;
            let mut u = 0u32;
            let mut mem = false;
            if let Some(best) = best.map(|i| &src.cursors[i]) {
                brank = (src.chead[0] >> 32) as u32;
                u = cursor_unit(src.back, best);
                bsb = best.segment().units()[u as usize].id;
            }
            let back = src.back;
            let next =
                if back { src.order.iter().rev().nth(src.ocur) } else { src.order.get(src.ocur) }.map(|&i| src.mem[i]);
            if let Some(mn) = next {
                let msb = mn.b.as_ref().sb;
                let mr = walk_rank(src.back, msb);
                if mr < brank {
                    mem = true;
                    bsb = msb;
                    brank = mr;
                }
            }
            if brank == u32::MAX {
                src.release_unit();
                return Ok(false);
            }
            let schema = src.schema();
            let groups = (schema.ngroups_raw() > 0).then(|| schema.ncols());
            let cu = arena.alloc(ColUnit::default())?;
            if let Some(mn) = next.filter(|_| mem) {
                src.release_unit();
                ScanUnit::from_parts(src, cu, arena).load_memory(&mn)?;
                src.ocur += 1;
                src.cnt.wbuf_rows += cu.v.nrows() as u64;
            } else if let Some(i) = best {
                if src.super_flag
                    && !back
                    && src.cursors[i].prow.is_none()
                    && src.cursors[i].ptidv.is_none()
                    && col_super_take_impl(src, i, cu)?
                {
                    src.release_unit();
                    src.cnt.units += (cu.nsu - 1) as u64;
                } else {
                    let next_k = cursor_next_kept(back, &src.cursors[i], u);
                    ScanUnit::from_parts(src, cu, arena).load_stored(i, u, next_k)?;
                    let best = &mut src.cursors[i];
                    let dirty = crate::seg::core::unit_dirty(best.segment(), u)?;
                    if dirty {
                        src.cnt.dirty_rows += best.segment().units()[u as usize].nrows as u64;
                    }
                    cursor_step(back, best);
                }
                src.hstale = true;
            }
            jitter();
            if cu.nsu == 0 {
                if let Some(ncols) = groups {
                    cu.groups = arena_filled(arena, ncols)?;
                }
                src.cnt.rows_scanned += cu.v.nrows() as u64;
            }
            src.cnt.units += 1;
            unit.src = ptr::from_mut(src).cast();
            unit.sb = bsb;
            unit.nrows = cu.v.nrows();
            unit.in_wbuf = mem;
            unit.nsu = cu.nsu;
            unit.except = -1;
            unit.priv_ptr = ptr::from_mut(cu).cast();
            Ok(true)
        })
    }
}
pub fn sift_col_super(src: &mut SiftColSourceC, on: bool) {
    src.super_flag = on && (src.flags & COLO_TABLE) == 0;
}
pub unsafe fn sift_col_unit_split(src: &mut SiftColSourceC, unit: &SiftColUnitC) {
    unsafe {
        let cu = ColUnit::borrow(unit);
        for cursor in &mut src.cursors {
            if cu.seg.is_some_and(|seg| core::ptr::eq(seg.record(), cursor.segment().record())) {
                cursor.cur = cu.u;
                cursor.nosuper_to = cu.u + cu.nsu;
                src.hvalid = false;
            }
        }
        src.cnt.units -= cu.nsu as u64;
    }
}
pub unsafe fn sift_rs_col_sel_all(unit: &SiftColUnitC, sel: &mut SiftColSelC) -> Result<(), SiftError> {
    unsafe {
        let mut r = ScanUnit::from_unit(unit);
        *sel = sift_rs_col_sel_alloc(r.src(), r.cu().v.nrows())?;
        let mut bits =
            crate::common::row_mask(crate::guard::opt_slice_mut(sel.bits, sel.nwords as usize), sel.n as usize)?;
        if r.is_clean()? {
            set_ones(&mut bits, sel.n);
        } else if let Some(live) = &r.cu().live {
            bits.copy_from_slice(live);
        } else {
            let seg = r.cu().seg.ok_or_else(|| SiftError::invariant("a stored unit without its segment"))?;
            cseg_live_try(seg, r.cu().u, &mut bits)?;
        }
        sel.count = bits_count(sel);
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sel_count(sel: *mut SiftColSelC) -> u32 {
    unsafe {
        (*sel).count = bits_count(&*sel);
        (*sel).count
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sel_idx(sel: *const SiftColSelC, idx: *mut u32) -> u32 {
    unsafe {
        let bits = crate::guard::opt_slice((*sel).bits, (*sel).nwords as usize);
        let count = (*sel).count as usize;
        sift_pg_base::zero::zero_slice(idx, count);
        let out = crate::guard::opt_slice_mut(idx, count);
        crate::core::enc::selected_indices(bits, out).len() as u32
    }
}
