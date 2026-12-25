//! Format 2.0 store scan orchestration, morsel execution, and public C-ABI entrypoints.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_host::SiftError;

use crate::f2_part_l0_ffi::zone_verdict::{SiftZone, ZoneVerdict, sift_f2_zone_verdict};
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::prune_ffi::{sift_f2_entry_overlaps, sift_f2_part_overlaps};
use crate::f2e_f2agg_ffi::store_prune::{
    CSiftStoreTimeWindow, sift_store_gen_skipped, sift_store_time_may_hold,
};
use crate::r3_f2_gp_ffi::scan_ffi::types::CSiftF2Batch;
use crate::r3_tbl2_ffi::cd_scan::{
    sift_col_delta_scan_set_attnums, sift_col_delta_scan_set_tail, sift_col_delta_scan_set_view,
};

use super::pg_ops::{
    pg_errctx_pop, pg_errctx_push, pg_exc_blocks_pred, pg_invoke_sink, pg_list_ptrs,
    pg_pin_ensure_read_page, pg_pin_exc, pg_pin_open_and_attach, pg_pin_zones, pg_prefetch_op,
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
    CSiftStoreScan, CSiftStoreScanOpts, CStorePgOp, SIFT_COLK_GROUP, SIFT_ERRCTX_BYTES,
    SIFT_F2_HOST_TABLE, SIFT_KEY_PLAN_EMPTY, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PRED_SET_BYTES, StoreMcxtGuard, cd_att_bit, pg_alloc,
    pg_alloc0, pg_check_interrupts, pg_free, pg_mcxt_switch, pin_gdir, run_store, store_op,
};

use super::op_dispatch::{
    cmap_direct_col as sift_cmap_direct_col, pred_nleaves as sift_f2_pred_nleaves,
};

unsafe extern "C" fn scan_part_match_cb(e: *const CSiftPartitionEntry, arg: *mut c_void) -> bool {
    let s = arg.cast::<CSiftStoreScan>();
    // SAFETY: `e` and `s` are valid.
    unsafe { sift_f2_entry_overlaps(e.cast(), (*s).ks.as_ptr().cast()) }
}

fn scan_view(s: *mut CSiftStoreScan) -> Result<*const CPlanSnapshot, SiftError> {
    // SAFETY: `s` and `s.o` are valid.
    let (o, cur_view) = unsafe { (&*(*s).o, (*s).view) };
    let mut view = cur_view;
    if view.is_null() {
        view = if !o.plan.is_null() {
            o.plan
        } else {
            let mut vm = CStorePgOp {
                n0: 14,
                p0: o.rel,
                p1: unsafe { (*s).store.cast() },
                p2: (scan_part_match_cb as *const ()).cast_mut().cast(),
                p3: s.cast(),
                p4: unsafe { (*s).cx },
                ..Default::default()
            };
            store_op(31, &mut vm)?;
            vm.p5.cast()
        };
    }
    let mut hy = CStorePgOp {
        n0: 3,
        p0: o.rel,
        p1: view.cast_mut().cast(),
        p2: unsafe { (*s).cx },
        ..Default::default()
    };
    store_op(13, &mut hy)?;
    view = hy.p1.cast();
    // SAFETY: `s` is valid.
    unsafe {
        (*s).view = view;
        sift_col_delta_scan_set_view((*s).delta.cast(), view.cast());
    }
    Ok(view)
}

fn run_add_partition(s: *mut CSiftStoreScan, idx: c_int) -> Result<(), SiftError> {
    // SAFETY: `s` and `s.view` are valid and `idx < npartitions`.
    let (e, tv, plist) = unsafe {
        let v = &*(*s).view;
        (
            v.partitions.cast::<CSiftPartitionEntry>().add(idx as usize),
            v.tails.cast::<CSiftPartTailView>().add(idx as usize),
            &*v.partlists.add(idx as usize),
        )
    };
    let mut dirty = [false; 2];
    store_partition_dirty_impl(unsafe { &*tv }, &mut dirty);
    if !store_partition_in_window_impl(unsafe { &*s }, unsafe { &*tv }, unsafe { &*e }, &dirty) {
        return Ok(());
    }
    let px = pending_index(unsafe { &*s }, unsafe { (*e).part_id }, unsafe {
        (*tv).pd_head
    })?;
    let mut apx = CStorePgOp {
        n0: 19,
        p0: unsafe { (*s).pxs },
        p1: px,
        ..Default::default()
    };
    store_op(31, &mut apx)?;
    unsafe { (*s).pxs = apx.p0 };
    let parts = unsafe {
        crate::guard::opt_slice(
            plist.parts.cast::<CSiftPartDesc>(),
            plist.nparts.max(0) as usize,
        )
    };
    let has_cd = unsafe { (*tv).has_col_delta };
    for d in parts {
        if store_part_wanted_impl(unsafe { &*s }, has_cd, d, &dirty)? {
            let p = part_new(s, e, d, px)?;
            let mut ar = CStorePgOp {
                n0: 19,
                p0: unsafe { (*s).run },
                p1: p.cast(),
                ..Default::default()
            };
            store_op(31, &mut ar)?;
            unsafe { (*s).run = ar.p0 };
        }
    }
    Ok(())
}

fn store_part_wanted_impl(
    s: &CSiftStoreScan,
    has_cd: bool,
    d: &CSiftPartDesc,
    dirty: &[bool; 2],
) -> Result<bool, SiftError> {
    let mut pv = CStorePgOp {
        n0: 22,
        n1: 0,
        ..Default::default()
    };
    store_op(31, &mut pv)?;
    // SAFETY: `s.o` is valid.
    let o = unsafe { &*s.o };
    if unsafe { sift_store_gen_skipped(o.skip_gens, o.nskip_gens, d.part_gen) }
        || !unsafe {
            sift_f2_part_overlaps((d as *const CSiftPartDesc).cast(), s.ks.as_ptr().cast())
        }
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
        if !unsafe {
            sift_store_time_may_hold(
                &w,
                (d.flags & flag) != 0,
                d.time_min[k],
                d.time_max[k],
                dirty[k],
            )
        } {
            return Ok(false);
        }
    }
    Ok(true)
}

fn store_scan_open_impl(o: *const CSiftStoreScanOpts) -> Result<*mut CSiftStoreScan, SiftError> {
    // SAFETY: `o` and `o.store` are valid.
    let (oref, store, ncols, table) = unsafe {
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
    // SAFETY: `s` is freshly zero-allocated in `cx`.
    unsafe {
        (*s).o = o;
        (*s).store = store;
        (*s).cx = cx;
        dlist_init(&raw mut (*s).live);
        (*s).cb = CMemCtxCallback {
            func: Some(scan_pins_gone_cb),
            arg: s.cast(),
            next: ptr::null_mut(),
        };
        let mut rcb = CStorePgOp {
            n0: 8,
            p0: cx,
            p1: (&raw mut (*s).cb).cast(),
            ..Default::default()
        };
        store_op(7, &mut rcb)?;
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
    // SAFETY: `s` and `store.schema` are valid.
    unsafe {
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
    }
    cx_guard.switch_to()?;
    let mut init = CStorePgOp {
        n0: 15,
        p0: s.cast(),
        ..Default::default()
    };
    store_op(31, &mut init)?;
    cx_guard.restore();
    // SAFETY: `s` is valid.
    let possible = init.b0 && unsafe { (*s).plan.state != SIFT_KEY_PLAN_EMPTY };
    unsafe { (*s).possible = possible };
    if !possible {
        cx_guard.disarm();
        return Ok(s);
    }
    if table {
        let mut tv = CStorePgOp {
            n0: 7,
            p0: oref.rel,
            p1: oref.snap,
            p2: unsafe { (&raw mut (*s).tvis).cast() },
            ..Default::default()
        };
        store_op(30, &mut tv)?;
        let mut cd = CStorePgOp {
            n0: 5,
            p0: oref.rel,
            p1: unsafe { (&raw mut (*s).tvis).cast() },
            p2: cx,
            ..Default::default()
        };
        store_op(31, &mut cd)?;
        let mut bloom = 0u64;
        for leaf in 0..ncols {
            if unsafe { *(*s).want.add(leaf) } {
                bloom |= cd_att_bit(unsafe { *(*store).leaf_attno.add(leaf) });
            }
        }
        unsafe {
            (*s).delta = cd.p3;
            sift_col_delta_scan_set_attnums(cd.p3.cast(), bloom);
        }
        if !oref.pinwin.is_null() {
            let mut pw = CStorePgOp {
                n0: 16,
                p0: oref.pinwin,
                p1: unsafe { (*store).schema.cast() },
                p2: oref.preds.cast_mut().cast(),
                n1: oref.npreds,
                ..Default::default()
            };
            store_op(30, &mut pw)?;
        }
    } else {
        let mut sd = CStorePgOp {
            n0: 6,
            p0: oref.rel,
            p1: oref.snap,
            ..Default::default()
        };
        store_op(30, &mut sd)?;
        let mut si = CStorePgOp {
            n0: 4,
            p0: sd.p2,
            n1: sd.n1,
            ..Default::default()
        };
        store_op(30, &mut si)?;
        unsafe { (*s).staged_px = si.p2.cast_const() };
    }
    cx_guard.disarm();
    Ok(s)
}

fn morsel_part(
    s: *mut CSiftStoreScan,
    refp: &CSiftParPartRef,
) -> Result<*mut CSiftStorePart, SiftError> {
    // SAFETY: `s` and `s.morsel` are valid.
    let m = unsafe { &mut *(*s).morsel };
    if !m.part.is_null()
        && !unsafe { (*m.part).r.is_null() }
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
                let mut rd = CStorePgOp {
                    n0: 28,
                    p0: m.cdview_read,
                    p1: m.cdview_arg,
                    p2: unsafe { (*s).cx },
                    u0: u64::from(refp.cd_view_off),
                    ..Default::default()
                };
                store_op(31, &mut rd)?;
                m.cdview_buf = rd.p3;
                (m.cdview_buf, 0)
            } else {
                (ptr::null_mut(), 0)
            }
        } else {
            (ptr::null_mut(), 0)
        };
        let mut conv = CStorePgOp {
            n0: 17,
            p0: (refp as *const CSiftParPartRef).cast_mut().cast(),
            p1: tv.as_mut_ptr().cast(),
            p2: cd_buf,
            p3: pe.as_mut_ptr().cast(),
            u0: u64::from(cd_off),
            ..Default::default()
        };
        store_op(31, &mut conv)?;
        let mut rel_px = CStorePgOp {
            n0: 3,
            p0: m.px,
            p1: unsafe { (*s).staged_px.cast_mut() },
            ..Default::default()
        };
        store_op(30, &mut rel_px)?;
        // SAFETY: op 31/17 initialized `pe` and `tv`.
        m.e = unsafe { pe.assume_init() };
        let tv_val = unsafe { tv.assume_init() };
        unsafe {
            sift_col_delta_scan_set_tail(
                (*s).delta.cast(),
                (&raw const m.e).cast(),
                (&raw const tv_val).cast(),
                refp.manifest_ver,
            );
        }
        m.px = pending_index(unsafe { &*s }, refp.part_id, refp.pd_head)?;
        m.have_px = true;
    }
    m.d = refp.desc;
    if m.part.is_null() {
        m.part = part_new(s, &raw const m.e, &raw const m.d, m.px)?;
    }
    // SAFETY: `m.part` and `s.o` are valid.
    unsafe {
        (*m.part).px = m.px;
        (*m.part).has_col_delta = (m.e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
    }
    part_read_begin(m.part)?;
    let (rel, store, has_gsink) =
        unsafe { ((*(*s).o).rel, (*s).store, !(*(*s).o).gran_sink.is_null()) };
    let pin = pg_pin_open_and_attach(m.part, rel, store, &raw const m.d, m.e.part_id as u32)?;
    if has_gsink {
        pg_pin_ensure_read_page(pin)?;
    }
    store_scan_init_phys(m.part)?;
    if !store_filter_part_init(m.part)? {
        unsafe {
            (*(*m.part).r).nspans = 0;
            (*(*m.part).r).part_pruned = true;
        }
    }
    Ok(m.part)
}

fn morsel_end(s: *mut CSiftStoreScan) {
    // SAFETY: `s` and `s.morsel` are valid.
    let m = unsafe { &mut *(*s).morsel };
    if !m.part.is_null() {
        part_close(m.part);
    }
    let mut rp = CStorePgOp {
        n0: 3,
        p0: m.px,
        p1: unsafe { (*s).staged_px.cast_mut() },
        ..Default::default()
    };
    let _ = store_op(30, &mut rp);
    // SAFETY: zero-clearing `CMorselPart`.
    unsafe { ptr::write_bytes(m as *mut CMorselPart, 0, 1) };
}

fn drain_run_and_pxs(s: *mut CSiftStoreScan) {
    // Drain all open parts in `s.live` (only non-morsel scans call `run_reset`).
    // SAFETY: `s` is valid.
    unsafe {
        dlist_foreach_parts(s, part_close);
        if !(*s).pxs.is_null() {
            // Release each `SiftPendDelIndex` in `s.pxs` via PG List elements (C op 31/29).
            let mut rl = CStorePgOp {
                n0: 29,
                p0: (*s).pxs,
                p1: (*s).staged_px.cast_mut(),
                ..Default::default()
            };
            let _ = store_op(31, &mut rl);
            let _ = store_op(
                31,
                &mut CStorePgOp {
                    n0: 20,
                    p0: (*s).pxs,
                    ..Default::default()
                },
            );
            (*s).pxs = ptr::null_mut();
        }
        if !(*s).run.is_null() {
            let _ = store_op(
                31,
                &mut CStorePgOp {
                    n0: 20,
                    p0: (*s).run,
                    ..Default::default()
                },
            );
            (*s).run = ptr::null_mut();
        }
    }
}

// ---- Public C-ABI exports ----

/// # Safety
/// `s`, `d`, `dirty` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_part_wanted(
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
    cx: *mut c_void,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_zones_exclude(
    rel: *mut c_void,
    store: *const CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    preds: *const CColPred,
    npreds: c_int,
    g: u32,
    psets: *mut c_void,
) -> bool {
    run_store(rel, false, || {
        // SAFETY: `pin` and `store` are valid.
        let map = unsafe { (*pin).col_map.cast::<CSiftF2ColMap>() };
        let (exc, nexc) = pg_pin_exc(rel, pin)?;
        let pslice = unsafe { crate::guard::opt_slice(preds, npreds.max(0) as usize) };
        let nrows = unsafe { (*pin_gdir(pin, g)).nrows };
        for (k, pr) in pslice.iter().enumerate() {
            let col = pr.col;
            let leaf = unsafe { sift_cmap_direct_col(map, col) };
            if leaf < 0 {
                continue;
            }
            let zbase = pg_pin_zones(rel, pin, leaf)?;
            if zbase.is_null() {
                continue;
            }
            let cdef = unsafe { (*(*store).schema).cols.add(col as usize) };
            let exc_blk = pg_exc_blocks_pred(rel, pin, cdef.cast(), pr, exc, nexc, g, leaf)?;
            let pset = if psets.is_null() {
                ptr::null_mut()
            } else {
                // `SiftPredSet` stride is handled via `sift_f2_zone_verdict` only when psets non-null;
                // use C sizeof(SiftPredSet) = 48 (verified in `scan_ffi`).
                unsafe { psets.cast::<u8>().add(k * SIFT_PRED_SET_BYTES).cast() }
            };
            let z = unsafe { zbase.add(g as usize) };
            let zv = unsafe {
                sift_f2_zone_verdict(
                    cdef.cast(),
                    (pr as *const CColPred).cast(),
                    z,
                    u32::from(nrows),
                    exc_blk,
                    pset,
                )
            };
            if zv == ZoneVerdict::ZNone {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

/// # Safety
/// `p` and `b` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_part_next(
    p: *mut CSiftStorePart,
    b: *mut CSiftF2Batch,
) -> bool {
    run_store(ptr::null_mut(), false, || store_part_next_impl(p, b))
}

/// # Safety
/// `s` must be a valid `SiftStoreScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scan_next_run(
    s: *mut CSiftStoreScan,
    ordered: bool,
) -> *mut c_void {
    run_store(ptr::null_mut(), ptr::null_mut(), || {
        // SAFETY: `s` is valid.
        let old = pg_mcxt_switch(unsafe { (*s).cx })?;
        let res = (|| -> Result<*mut c_void, SiftError> {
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
                        let pts = (*(*s).view).partitions.cast::<CSiftPartitionEntry>();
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
        let _ = pg_mcxt_switch(old);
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
            morsel_end(s);
        }
        drain_run_and_pxs(s);
        let cx = unsafe { (*s).cx };
        let mut del = CStorePgOp {
            n0: 5,
            p0: cx,
            ..Default::default()
        };
        store_op(7, &mut del)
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
    run_store(ptr::null_mut(), (), || {
        // SAFETY: `o` and `o.store` are valid.
        let (oref, is_table) =
            unsafe { (&*o, (*(*(*o).store).host).host_kind == SIFT_F2_HOST_TABLE) };
        if !is_table {
            let mut op = CStorePgOp {
                n0: 16,
                p0: o.cast_mut().cast(),
                p1: sink,
                p2: sink_arg,
                ..Default::default()
            };
            return store_op(31, &mut op);
        }
        let s = store_scan_open_impl(o)?;
        let mut errctx = [0u8; SIFT_ERRCTX_BYTES];
        pg_errctx_push(&mut errctx, oref.rel)?;
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: `s` is valid.
            unsafe {
                (*s).sink = sink;
                (*s).sink_arg = sink_arg;
            }
            loop {
                let run = unsafe { sift_f2_store_scan_next_run(s, false) };
                if run.is_null() {
                    break;
                }
                if !oref.bound.is_null() {
                    // Open pins for every part in run, then sort `run` by `part_rank_cmp`.
                    let parts_buf = pg_list_ptrs::<CSiftStorePart>(run)?;
                    for &p in &parts_buf {
                        part_open_pin(p)?;
                    }
                    let mut sr = CStorePgOp {
                        n0: 21,
                        p0: run,
                        ..Default::default()
                    };
                    store_op(31, &mut sr)?;
                }
                let parts_buf = pg_list_ptrs::<CSiftStorePart>(run)?;
                let mut b = MaybeUninit::<CSiftF2Batch>::zeroed();
                for p in parts_buf {
                    while store_part_next_impl(p, b.as_mut_ptr())? {
                        pg_invoke_sink(sink, sink_arg, b.as_ptr())?;
                    }
                }
            }
            if !oref.pinwin.is_null() {
                let mut pw = CStorePgOp {
                    n0: 25,
                    p0: oref.pinwin_done,
                    p1: sink_arg,
                    ..Default::default()
                };
                store_op(31, &mut pw)?;
            }
            Ok(())
        })();
        // SAFETY: `s` is valid.
        unsafe { sift_f2_store_scan_close(s) };
        pg_errctx_pop(&mut errctx);
        res
    });
}

/// # Safety
/// `s` must be a valid `SiftStoreScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_morsel_set_cdview(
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
        let mut pv = CStorePgOp {
            n0: 22,
            n1: 1,
            ..Default::default()
        };
        store_op(31, &mut pv)?;
        let old = pg_mcxt_switch(unsafe { (*s).cx })?;
        let res = (|| -> Result<(), SiftError> {
            let mut lk = CStorePgOp {
                n0: 5,
                p0: lookup,
                p1: arg,
                ..Default::default()
            };
            store_op(30, &mut lk)?;
            let m = pg_alloc0(ptr::null_mut(), size_of::<CMorselPart>())?.cast::<CMorselPart>();
            unsafe {
                (*s).staged_px = lk.p2.cast_const();
                (*s).morsel = m;
            }
            Ok(())
        })();
        let _ = pg_mcxt_switch(old);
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
        let mut si = CStorePgOp {
            n0: 4,
            p0: tids.cast_mut().cast(),
            n1: cnt,
            ..Default::default()
        };
        store_op(30, &mut si)?;
        let m = pg_alloc0(unsafe { (*s).cx }, size_of::<CMorselPart>())?.cast::<CMorselPart>();
        unsafe {
            (*m).view = view;
            (*s).staged_px = si.p2.cast_const();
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
        let old = pg_mcxt_switch(unsafe { (*s).cx })?;
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: `refp` is valid.
            let rref = unsafe { &*refp };
            let p = morsel_part(s, rref)?;
            if unsafe { (*(*p).r).part_pruned } {
                return Ok(());
            }
            let g0 = rref.g_base + first;
            let g1 = g0 + n;
            let _ = pg_prefetch_op(1, p.cast(), u64::from(g0), u64::from(g1))?;
            let mut b = MaybeUninit::<CSiftF2Batch>::zeroed();
            for g in g0..g1 {
                pg_check_interrupts()?;
                if !unsafe { (*p).remote_pf.is_null() } {
                    let _ = pg_prefetch_op(2, p.cast(), u64::from(g), 0)?;
                }
                if granule_load(p, g)? && granule_batch(p, b.as_mut_ptr())? {
                    pg_invoke_sink(sink, arg, b.as_ptr())?;
                }
                part_release_granule(p);
            }
            Ok(())
        })();
        let _ = pg_mcxt_switch(old);
        res
    });
}
