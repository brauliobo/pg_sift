use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_host::SiftError;

use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::CScanBatchView;
use crate::f2::storage::l0::zone_verdict::{ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::part::prune::{sift_f2_entry_overlaps, sift_f2_part_overlaps};
use crate::host::{CSiftStoreTimeWindow, sift_store_gen_skipped, sift_store_time_may_hold};
use crate::host::{
    sift_col_delta_scan_set_attnums, sift_col_delta_scan_set_tail, sift_col_delta_scan_set_view,
};

use super::scan_filter::{
    store_filter_compile, store_filter_part_init, store_partition_dirty_impl,
    store_partition_in_window_impl,
};
pub(crate) use super::scan_part::store_part_phys_impl;
use super::scan_part::{
    INDEX_VIS, TABLE_VIS, dlist_foreach_parts, dlist_init, granule_load, part_close, part_new,
    part_open_pin, part_read_begin, part_release_granule, part_release_pin, pending_index,
    scan_pins_gone_cb, store_granule_answered_impl, store_part_next_impl, tid_excludes,
};
use super::scan_rows::granule_batch;
use super::scan_views::store_scan_init_phys;
use super::types::{
    CMemCtxCallback, CMorselPart, CPlanSnapshot, CSiftF2ColMap, CSiftParPartRef, CSiftStorePart,
    CSiftStoreScan, CSiftStoreScanOpts, SIFT_COLK_GROUP, SIFT_ERRCTX_BYTES, SIFT_F2_HOST_TABLE,
    SIFT_KEY_PLAN_EMPTY, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PRED_SET_BYTES, StoreMcxtGuard, cd_att_bit, pg_alloc,
    pg_alloc0, pg_check_interrupts, pg_free, pg_mcxt_switch, pin_gdir, run_store,
};
use crate::storage::store::pg::pg_errctx_pop;
use crate::storage::store::pg::pg_errctx_push;
use crate::storage::store::pg::pg_exc_blocks_pred;
use crate::storage::store::pg::pg_invoke_sink;
use crate::storage::store::pg::pg_list_ptrs;
use crate::storage::store::pg::pg_pin_ensure_read_page;
use crate::storage::store::pg::pg_pin_exc;
use crate::storage::store::pg::pg_pin_open_and_attach;
use crate::storage::store::pg::pg_pin_zones;

use super::op_dispatch::{
    cmap_direct_col as sift_cmap_direct_col, pred_nleaves as sift_f2_pred_nleaves,
};

unsafe extern "C" fn scan_part_match_cb(e: *const CSiftPartitionEntry, arg: *mut c_void) -> bool {
    let s = arg.cast::<CSiftStoreScan>();
    // SAFETY: `e` and `s` are valid.
    unsafe { sift_f2_entry_overlaps(e.cast(), (*s).ks.as_ptr().cast()) }
}

fn scan_view(s: *mut CSiftStoreScan) -> Result<*const CPlanSnapshot, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (o, cur_view) = (&*(*s).o, (*s).view);
        let mut view = cur_view;
        if view.is_null() {
            view = if !o.plan.is_null() {
                o.plan
            } else {
                let vm_view = super::op_dispatch_scan::matching_view(
                    o.rel,
                    (*s).store,
                    (scan_part_match_cb as *const ()).cast_mut().cast(),
                    s.cast(),
                    (*s).cx,
                )?;
                vm_view.cast()
            };
        }
        let hy_hydrated = super::op_dispatch::hydrate_plan(o.rel, view.cast_mut().cast(), (*s).cx)?;
        view = hy_hydrated.cast();

        (*s).view = view;
        sift_col_delta_scan_set_view((*s).delta.cast(), view.cast());

        Ok(view)
    }
}

fn run_add_partition(s: *mut CSiftStoreScan, idx: c_int) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (e, tv, plist) = {
            let v = &*(*s).view;
            (
                v.partitions.add(idx as usize),
                v.tails.add(idx as usize),
                &*v.partlists.add(idx as usize),
            )
        };
        let mut dirty = [false; 2];
        store_partition_dirty_impl(&*tv, &mut dirty);
        if !store_partition_in_window_impl(&*s, &*tv, &*e, &dirty) {
            return Ok(());
        }
        let px = pending_index(&*s, (*e).part_id, (*tv).pd_head)?;
        let apx_updated = super::op_dispatch_scan::append((*s).pxs, px)?;
        (*s).pxs = apx_updated;
        let parts = crate::guard::opt_slice(plist.parts, plist.nparts.max(0) as usize);
        let has_cd = (*tv).has_col_delta;
        for d in parts {
            if store_part_wanted_impl(&*s, has_cd, d, &dirty)? {
                let p = part_new(s, e, d, px)?;
                let ar_updated = super::op_dispatch_scan::append((*s).run, p.cast())?;
                (*s).run = ar_updated;
            }
        }
        Ok(())
    }
}

fn store_part_wanted_impl(
    s: &CSiftStoreScan,
    has_cd: bool,
    d: &CSiftPartDesc,
    dirty: &[bool; 2],
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        super::op_dispatch::sift_f2st_phase_visit(2);
        let o = &*s.o;
        if sift_store_gen_skipped(o.skip_gens, o.nskip_gens, d.part_gen)
            || !sift_f2_part_overlaps(core::ptr::from_ref(d).cast(), s.ks.as_ptr().cast())
            || tid_excludes(s, has_cd, d.tid_min, d.tid_max)
        {
            return Ok(false);
        }
        for k in 0..2 {
            let w = CSiftStoreTimeWindow {
                r#use: s.tw.ruse[k],
                lo: s.tw.lo[k],
                hi: s.tw.hi[k],
            };
            let flag = if k == 0 {
                SIFT_PART_FLAG_HAS_TIME0 as u16
            } else {
                SIFT_PART_FLAG_HAS_TIME1 as u16
            };
            if !sift_store_time_may_hold(
                &w,
                (d.flags & flag) != 0,
                d.time_min[k],
                d.time_max[k],
                dirty[k],
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn store_scan_open_impl(o: *const CSiftStoreScanOpts) -> Result<*mut CSiftStoreScan, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (oref, store, ncols, table) = {
            let oref = &*o;
            let st = &*oref.store;
            (
                oref,
                oref.store,
                st.ncols.max(0) as usize,
                (*st.host).host_kind == SIFT_F2_HOST_TABLE,
            )
        };
        let mut cx_guard = StoreMcxtGuard::new_allocset(ptr::null_mut(), c"sift f2 store scan")?;
        let cx = cx_guard.cx;
        let s = pg_alloc0(cx, size_of::<CSiftStoreScan>())?.cast::<CSiftStoreScan>();
        {
            (*s).o = o;
            (*s).store = store;
            (*s).cx = cx;
            dlist_init(&raw mut (*s).live);
            (*s).cb = CMemCtxCallback {
                func: Some(scan_pins_gone_cb),
                arg: s.cast(),
                next: ptr::null_mut(),
            };
            super::op_dispatch::register_reset(cx, (&raw mut (*s).cb).cast())?;
            (*s).vis = if table {
                &raw const TABLE_VIS
            } else {
                &raw const INDEX_VIS
            };
            (*s).want = pg_alloc0(cx, ncols.max(1))?.cast();
            (*s).out_want = pg_alloc0(cx, ncols.max(1))?.cast();
            (*s).pred_want = pg_alloc0(cx, ncols.max(1))?.cast();
            let leaves = crate::guard::opt_slice(oref.leaves, oref.nleaves.max(0) as usize);
            for &l in leaves {
                *(*s).out_want.add(l as usize) = true;
                *(*s).want.add(l as usize) = true;
            }
            let preds = crate::guard::opt_slice(oref.preds, oref.npreds.max(0) as usize);
            let cols_ptr = (*(*store).schema).cols.cast();
            for pr in preds {
                let nl = sift_f2_pred_nleaves(cols_ptr, pr).max(0) as usize;
                let base = pr.col as usize;
                ptr::write_bytes((*s).pred_want.add(base), 1, nl);
                ptr::write_bytes((*s).want.add(base), 1, nl);
            }
        }
        store_filter_compile(s)?;

        (*s).check_cols = pg_alloc(cx, size_of::<c_int>() * ncols.max(1))?.cast();
        if table {
            let cdefs = crate::guard::opt_slice((*(*store).schema).cols, ncols);
            for (leaf, cd) in cdefs.iter().enumerate() {
                let is_nan = !oref.nan_leaves.is_null() && *oref.nan_leaves.add(leaf);
                if *(*s).want.add(leaf) && !is_nan && cd.parent < 0 && cd.kind != SIFT_COLK_GROUP {
                    let idx = (*s).ncheck as usize;
                    (*s).check_cols.add(idx).write(leaf as c_int);
                    (*s).ncheck += 1;
                }
            }
        }
        let np = oref.npreds.max(1) as usize;
        (*s).offer_decided = pg_alloc0(cx, np)?.cast();
        (*s).offer_zones = pg_alloc0(cx, size_of::<*const c_void>() * np)?.cast();
        (*s).offer_exceptions = pg_alloc0(cx, np)?.cast();

        cx_guard.switch_to();
        let init_valid = super::op_dispatch_scan::init_scan(s.cast())?;
        cx_guard.restore();
        let possible = init_valid && (*s).plan.state != SIFT_KEY_PLAN_EMPTY;
        (*s).possible = possible;
        if !possible {
            cx_guard.disarm();
            return Ok(s);
        }
        if table {
            super::op_dispatch_scan::begin_visibility(
                oref.rel,
                oref.snap,
                (&raw mut (*s).tvis).cast(),
            )?;
            let cd_delta =
                super::op_dispatch_scan::begin_delta(oref.rel, (&raw mut (*s).tvis).cast(), cx)?;
            let mut bloom = 0u64;
            for leaf in 0..ncols {
                if *(*s).want.add(leaf) {
                    bloom |= cd_att_bit(*(*store).leaf_attno.add(leaf));
                }
            }

            (*s).delta = cd_delta;
            sift_col_delta_scan_set_attnums(cd_delta.cast(), bloom);

            if !oref.pinwin.is_null() {
                super::op_dispatch_scan::pin_predicates(
                    oref.pinwin,
                    (*store).schema.cast(),
                    oref.preds.cast_mut().cast(),
                    oref.npreds,
                )?;
            }
        } else {
            let (sd_dead, sd_count) = super::op_dispatch_scan::stage_dead(oref.rel, oref.snap)?;
            let si_index = super::op_dispatch_scan::staged_index(sd_dead, sd_count)?;
            (*s).staged_px = si_index.cast_const();
        }
        cx_guard.disarm();
        Ok(s)
    }
}

fn morsel_part(
    s: *mut CSiftStoreScan,
    refp: &CSiftParPartRef,
) -> Result<*mut CSiftStorePart, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let m = &mut *(*s).morsel;
        if !m.part.is_null()
            && !(*m.part).r.is_null()
            && m.d.part_gen == refp.desc.part_gen
            && m.e.part_id == refp.part_id
        {
            return Ok(m.part);
        }
        if !m.part.is_null() {
            part_release_pin(m.part);
        }
        if !m.have_px || m.e.part_id != refp.part_id {
            let mut tv = MaybeUninit::<CSiftPartTailView>::zeroed();
            let mut pe = MaybeUninit::<CSiftPartitionEntry>::zeroed();
            let (cd_buf, cd_off) = if refp.cd_view_off != 0 {
                if !m.view.is_null() {
                    (m.view.cast_mut().cast(), refp.cd_view_off)
                } else if !m.cdview_read.is_null() {
                    if !m.cdview_buf.is_null() {
                        pg_free(m.cdview_buf);
                        m.cdview_buf = ptr::null_mut();
                    }
                    let rd_view = super::op_dispatch_scan::read_delta(
                        m.cdview_read,
                        m.cdview_arg,
                        (*s).cx,
                        u64::from(refp.cd_view_off),
                    )?;
                    m.cdview_buf = rd_view;
                    (m.cdview_buf, 0)
                } else {
                    (ptr::null_mut(), 0)
                }
            } else {
                (ptr::null_mut(), 0)
            };
            super::op_dispatch_scan::parallel_entry(
                core::ptr::from_ref(refp).cast_mut().cast(),
                tv.as_mut_ptr().cast(),
                cd_buf,
                pe.as_mut_ptr().cast(),
                u64::from(cd_off),
            )?;
            super::op_dispatch_scan::release_pending(m.px, (*s).staged_px.cast_mut())?;
            m.e = pe.assume_init();
            let tv_val = tv.assume_init();

            sift_col_delta_scan_set_tail(
                (*s).delta.cast(),
                (&raw const m.e).cast(),
                (&raw const tv_val).cast(),
                refp.manifest_ver,
            );

            m.px = pending_index(&*s, refp.part_id, refp.pd_head)?;
            m.have_px = true;
        }
        m.d = *(&raw const refp.desc).cast();
        if m.part.is_null() {
            m.part = part_new(s, &raw const m.e, &raw const m.d, m.px)?;
        }

        (*m.part).px = m.px;
        (*m.part).has_col_delta = (m.e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;

        part_read_begin(m.part)?;
        let (rel, store, has_gsink) = ((*(*s).o).rel, (*s).store, !(*(*s).o).gran_sink.is_null());
        let pin = pg_pin_open_and_attach(m.part, rel, store, &raw const m.d, m.e.part_id as u32)?;
        if has_gsink {
            pg_pin_ensure_read_page(pin)?;
        }
        store_scan_init_phys(m.part)?;
        if !store_filter_part_init(m.part)? {
            (*(*m.part).r).nspans = 0;
            (*(*m.part).r).part_pruned = true;
        }
        Ok(m.part)
    }
}

fn morsel_end(s: &mut CSiftStoreScan) {
    // SAFETY: `s` and `s.morsel` are valid.
    let m = unsafe { &mut *s.morsel };
    if !m.part.is_null() {
        part_close(m.part);
    }
    let _ = super::op_dispatch_scan::release_pending(m.px, s.staged_px.cast_mut());
    // SAFETY: zero-clearing `CMorselPart`.
    unsafe { ptr::write_bytes(m as *mut CMorselPart, 0, 1) };
}

fn drain_run_and_pxs(s: *mut CSiftStoreScan) {
    // Drain all open parts in `s.live` (only non-morsel scans call `run_reset`).
    // SAFETY: `s` is valid.
    unsafe {
        dlist_foreach_parts(s, part_close);
        if !(*s).pxs.is_null() {
            let _ = super::op_dispatch_scan::release_indexes((*s).pxs, (*s).staged_px.cast_mut());
            let _ = crate::f2::storage::compact::runner::pg_try::pg_try(move || {
                super::op_dispatch_scan::list_free((*s).pxs)
            });
            (*s).pxs = ptr::null_mut();
        }
        if !(*s).run.is_null() {
            let _ = crate::f2::storage::compact::runner::pg_try::pg_try(move || {
                super::op_dispatch_scan::list_free((*s).run)
            });
            (*s).run = ptr::null_mut();
        }
    }
}

// ---- Public C-ABI exports ----

/// # Safety
/// `s`, `d`, `dirty` must be valid.
pub unsafe fn sift_store_part_wanted(
    s: *const CSiftStoreScan,
    has_cd: bool,
    d: *const CSiftPartDesc,
    dirty: *const bool,
) -> bool {
    run_store(ptr::null_mut(), false, || {
        // SAFETY: `s`, `d`, `dirty[0..2]` are valid.
        let dt = unsafe { [*dirty, *dirty.add(1)] };
        store_part_wanted_impl(unsafe { &*s }, has_cd, unsafe { &*d }, &dt)
    })
}

/// # Safety
/// `store`, `map` (optional), `cx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_part_phys(
    store: *const CSiftF2Store,
    map: *const CSiftF2ColMap,
    cx: *mut sift_abi::HostMemCtx,
) -> *const i16 {
    run_store(ptr::null_mut(), ptr::null(), || {
        store_part_phys_impl(store, map, cx)
    })
}

/// # Safety
/// `p` must be a valid `SiftStorePart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_granule_answered(p: *mut CSiftStorePart, g: u32) -> bool {
    run_store(ptr::null_mut(), false, || store_granule_answered_impl(p, g))
}

/// # Safety
/// `rel`, `store`, `pin`, `preds` must be valid.
pub unsafe fn sift_f2_store_zones_exclude(
    rel: *mut sift_abi::HostRel,
    store: *const CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    preds: *const CColPred,
    npreds: c_int,
    g: u32,
    psets: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        run_store(rel, false, || {
            let map = (*pin).col_map.cast::<CSiftF2ColMap>();
            let (exc, nexc) = pg_pin_exc(rel, pin)?;
            let pslice = crate::guard::opt_slice(preds, npreds.max(0) as usize);
            let nrows = (*pin_gdir(pin, g)).nrows;
            for (k, pr) in pslice.iter().enumerate() {
                let col = pr.col;
                let leaf = sift_cmap_direct_col(map, col);
                if leaf < 0 {
                    continue;
                }
                let zbase = pg_pin_zones(rel, pin, leaf)?;
                if zbase.is_null() {
                    continue;
                }
                let cdef = (*(*store).schema).cols.add(col as usize);
                let exc_blk = pg_exc_blocks_pred(rel, pin, cdef.cast(), pr, exc, nexc, g, leaf)?;
                let pset = if psets.is_null() {
                    ptr::null_mut()
                } else {
                    // `SiftPredSet` stride is handled via `sift_f2_zone_verdict` only when psets non-null;
                    // use C sizeof(SiftPredSet) = 48 (verified in `scan_ffi`).
                    psets.byte_add(k * SIFT_PRED_SET_BYTES).cast()
                };
                let z = zbase.add(g as usize);
                let zv = sift_f2_zone_verdict(
                    cdef.cast(),
                    (pr as *const CColPred).cast(),
                    z,
                    u32::from(nrows),
                    exc_blk,
                    pset,
                );
                if zv == ZoneVerdict::ZNone {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }
}

/// # Safety
/// `p` and `b` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_part_next(
    p: *mut CSiftStorePart,
    b: *mut CScanBatchView,
) -> bool {
    run_store(ptr::null_mut(), false, || store_part_next_impl(p, b))
}

/// # Safety
/// `s` must be a valid `SiftStoreScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scan_next_run(
    s: *mut CSiftStoreScan,
    ordered: bool,
) -> *mut sift_abi::PgList {
    run_store(ptr::null_mut(), ptr::null_mut(), || {
        // SAFETY: `s` is valid.
        let old = pg_mcxt_switch(unsafe { (*s).cx });
        let res = (|| -> Result<*mut sift_abi::PgList, SiftError> {
            drain_run_and_pxs(s);
            while unsafe { (*s).run.is_null() && (*s).possible } {
                let view = scan_view(s)?;
                let nparts = unsafe { (*view).npartitions };
                if unsafe { (*s).next >= nparts } {
                    break;
                }
                let first = unsafe {
                    let cur = (*s).next;
                    (*s).next += 1;
                    cur
                };
                run_add_partition(s, first)?;
                while ordered && unsafe { (*s).next < (*(*s).view).npartitions } {
                    let nxt = unsafe { (*s).next };
                    let same = unsafe {
                        let pts = (*(*s).view).partitions;
                        (*pts.add(first as usize)).key_lo == (*pts.add(nxt as usize)).key_lo
                    };
                    if !same {
                        break;
                    }
                    unsafe { (*s).next += 1 };
                    run_add_partition(s, nxt)?;
                }
                pg_check_interrupts()?;
            }
            Ok(unsafe { (*s).run })
        })();
        pg_mcxt_switch(old);
        res
    })
}

/// # Safety
/// `o` must be a valid `SiftStoreScanOpts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scan_open(
    o: *const CSiftStoreScanOpts,
) -> *mut CSiftStoreScan {
    run_store(ptr::null_mut(), ptr::null_mut(), || store_scan_open_impl(o))
}

/// # Safety
/// `s` must be a valid `SiftStoreScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scan_close(s: *mut CSiftStoreScan) {
    run_store(ptr::null_mut(), (), || {
        // SAFETY: `s` is valid.
        if !unsafe { (*s).morsel.is_null() } {
            morsel_end(unsafe { &mut *(s) });
        }
        drain_run_and_pxs(s);
        let cx = unsafe { (*s).cx };
        super::op_dispatch::delete_context(cx)
    });
}

/// # Safety
/// `o`, `sink`, `sink_arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scan_sink(
    o: *const CSiftStoreScanOpts,
    sink: *mut c_void,
    sink_arg: *mut c_void,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        run_store(ptr::null_mut(), (), || {
            let (oref, is_table) = (&*o, (*(*(*o).store).host).host_kind == SIFT_F2_HOST_TABLE);
            if !is_table {
                return super::op_dispatch_scan::run_scan(o.cast_mut().cast(), sink, sink_arg);
            }
            let s = store_scan_open_impl(o)?;
            let mut errctx = [0u8; SIFT_ERRCTX_BYTES];
            pg_errctx_push(&mut errctx, oref.rel)?;
            let res = (|| -> Result<(), SiftError> {
                (*s).sink = sink;
                (*s).sink_arg = sink_arg;

                loop {
                    let run = sift_f2_store_scan_next_run(s, false);
                    if run.is_null() {
                        break;
                    }
                    if !oref.bound.is_null() {
                        // Open pins for every part in run, then sort `run` by `part_rank_cmp`.
                        let parts_buf = pg_list_ptrs::<CSiftStorePart>(run)?;
                        for &p in &parts_buf {
                            part_open_pin(p)?;
                        }
                        super::op_dispatch_scan::sort(run)?;
                    }
                    let parts_buf = pg_list_ptrs::<CSiftStorePart>(run)?;
                    let mut b = MaybeUninit::<CScanBatchView>::zeroed();
                    for p in parts_buf {
                        while store_part_next_impl(p, b.as_mut_ptr())? {
                            pg_invoke_sink(sink, sink_arg, b.as_ptr())?;
                        }
                    }
                }
                if !oref.pinwin.is_null() {
                    super::op_dispatch_scan::finish_sink(oref.pinwin_done, sink_arg)?;
                }
                Ok(())
            })();
            sift_f2_store_scan_close(s);
            pg_errctx_pop(&mut errctx);
            res
        });
    }
}

/// # Safety
/// `s` must be a valid `SiftStoreScan`.
pub unsafe fn sift_f2_store_morsel_set_cdview(
    s: *mut CSiftStoreScan,
    read_fn: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: `s` is valid.
    unsafe {
        if !(*s).morsel.is_null() {
            (*(*s).morsel).cdview_read = read_fn;
            (*(*s).morsel).cdview_arg = arg;
        }
    }
}

/// # Safety
/// `s` must be a valid `SiftStoreScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_morsel_stream(
    s: *mut CSiftStoreScan,
    lookup: *mut c_void,
    arg: *mut c_void,
) {
    run_store(ptr::null_mut(), (), || {
        unsafe { super::op_dispatch::sift_f2st_phase_visit(3) };
        let old = pg_mcxt_switch(unsafe { (*s).cx });
        let res = (|| -> Result<(), SiftError> {
            let lk_index = super::op_dispatch_scan::lookup_index(lookup, arg)?;
            let m = pg_alloc0(ptr::null_mut(), size_of::<CMorselPart>())?.cast::<CMorselPart>();
            unsafe {
                (*s).staged_px = lk_index.cast_const();
                (*s).morsel = m;
            }
            Ok(())
        })();
        pg_mcxt_switch(old);
        res
    });
}

/// # Safety
/// `s` and `view` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scan_morsel_begin(s: *mut CSiftStoreScan, view: *const u64) {
    run_store(ptr::null_mut(), (), || {
        // SAFETY: `view` starts with staged delete count followed by TIDs.
        let (cnt, tids) = unsafe { (*view as c_int, view.add(1)) };
        let si_index = super::op_dispatch_scan::staged_index(tids.cast_mut().cast(), cnt)?;
        let m = pg_alloc0(unsafe { (*s).cx }, size_of::<CMorselPart>())?.cast::<CMorselPart>();
        unsafe {
            (*m).view = view;
            (*s).staged_px = si_index.cast_const();
            (*s).morsel = m;
        }
        Ok(())
    });
}

/// # Safety
/// `s`, `refp`, `sink`, `arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scan_morsel(
    s: *mut CSiftStoreScan,
    refp: *const CSiftParPartRef,
    first: u32,
    n: u32,
    sink: *mut c_void,
    arg: *mut c_void,
) {
    run_store(ptr::null_mut(), (), || {
        let old = pg_mcxt_switch(unsafe { (*s).cx });
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: `refp` is valid.
            let rref = unsafe { &*refp };
            let p = morsel_part(s, rref)?;
            if unsafe { (*(*p).r).part_pruned } {
                return Ok(());
            }
            let g0 = rref.g_base + first;
            let g1 = g0 + n;
            super::op_dispatch_scan::prefetch_morsel(p.cast(), g0, g1)?;
            let mut b = MaybeUninit::<CScanBatchView>::zeroed();
            for g in g0..g1 {
                pg_check_interrupts()?;
                if !unsafe { (*p).remote_pf.is_null() } {
                    super::op_dispatch_scan::prefetch_advance(p.cast(), g)?;
                }
                if granule_load(p, g)? && granule_batch(p, b.as_mut_ptr())? {
                    pg_invoke_sink(sink, arg, b.as_ptr())?;
                }
                part_release_granule(p);
            }
            Ok(())
        })();
        pg_mcxt_switch(old);
        res
    });
}
