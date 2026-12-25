//! Format 2.0 store scan driver (`sift_f2_store_scan_*`, `sift_f2_store_part_next`,
//! parallel morsel execution, and `sift_f2_store_zones_exclude`).
//! Replaces `f2_store_pg_scan.c`.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_host::SiftError;

use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::part_vis_ffi::{
    sift_vis_granule_inserts_settled, sift_vis_part_inserts_settled, sift_vis_snap_xmin,
};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::flip5_agg_exec::f2_bridge_stream::sift_f2_tid_range_excludes;
use crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_mask64;
use crate::r3_f2_gp_ffi::scan_ffi::sift_f2_bound_excludes;
use crate::r3_f2_gp_ffi::scan_ffi::types::{CSiftF2Batch, CSiftF2GranOffer};

use super::pg_ops::{
    pg_col_delta_granule, pg_exc_blocks_pred, pg_invoke_sink, pg_pin_dv_granule,
    pg_pin_ensure_read_page, pg_pin_exc, pg_pin_open_and_attach, pg_pin_release, pg_pin_tidx,
    pg_pin_zones, pg_pin_zones_for_phys, pg_prefetch_op, pg_snap_is_mvcc,
};
use super::scan_filter::{store_filter_part_init, store_granule_prune_impl};
use super::scan_rows::{granule_batch, part_order_granules};
use super::scan_views::{store_part_dicts_answer, store_scan_init_phys};
use super::types::{
    CDlistNode, CRowVis, CSiftColDeltaGranMap, CSiftF2ColMap, CSiftF2GranuleBuf, CSiftPartRead,
    CSiftStorePart, CSiftStoreScan, CStorePgOp, SIFT_GDESC_ALL_FROZEN, SIFT_GVIS_PER_ROW,
    SIFT_GVIS_SETTLED, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED,
    SIFT_TID_INDEX_ENTRY_BYTES, StoreMcxtGuard, cd_att_bit, pg_alloc, pg_alloc0,
    pg_check_interrupts, pg_free, pin_gdir, run_store, scan_mask_empty, store_op,
};

use super::op_dispatch::{cmap_direct_col as sift_cmap_direct_col, pdel_has as sift_pdel_idx_has};

#[inline]
unsafe fn sift_pdel_idx_may_hit_granule(idx: *const c_void, tidx: *const c_void) -> bool {
    // SAFETY: forwards to pure-Rust `pdel_may_hit`.
    unsafe { super::op_dispatch::pdel_may_hit(idx, tidx.cast()) }
}

unsafe extern "C" fn table_row_vis(p: *mut CSiftStorePart, r: u16) -> bool {
    // SAFETY: `p`, `p.s`, `p.r` are valid.
    unsafe {
        let s = &mut *(*p).s;
        let pr = &*(*p).r;
        let mut op = CStorePgOp {
            n0: 0,
            p0: (&raw mut s.tvis).cast(),
            p1: pr.gb.cast(),
            p2: (*p).px.cast_mut(),
            u0: u64::from(r),
            ..Default::default()
        };
        if store_op(30, &mut op).is_err() || !op.b0 {
            return false;
        }
        !sift_pdel_idx_has(s.staged_px, *pr.tids.add(usize::from(r)))
    }
}

unsafe extern "C" fn index_granule_vis(p: *mut CSiftStorePart) {
    // SAFETY: `p`, `p.s`, `p.r` are valid.
    unsafe {
        let s = &*(*p).s;
        let o = &*s.o;
        let pr = &mut *(*p).r;
        let gb = &*pr.gb;
        let mut dvo = CStorePgOp {
            n0: 11,
            p0: o.rel,
            p1: gb.pin.cast(),
            u0: u64::from(gb.granule_id),
            ..Default::default()
        };
        let _ = store_op(30, &mut dvo);
        pr.any_dead =
            !dvo.p2.is_null() && sift_dv_mask64(dvo.p2.cast(), o.snap, pr.dead.as_mut_ptr()) > 0;
        if !(*p).px.is_null() {
            let mut txo = CStorePgOp {
                n0: 12,
                p0: o.rel,
                p1: gb.pin.cast(),
                ..Default::default()
            };
            let _ = store_op(30, &mut txo);
            let tidx_entry = txo
                .p2
                .cast::<u8>()
                .add(gb.granule_id as usize * SIFT_TID_INDEX_ENTRY_BYTES);
            pr.pend_hit = sift_pdel_idx_may_hit_granule((*p).px, tidx_entry.cast());
        } else {
            pr.pend_hit = false;
        }
    }
}

unsafe extern "C" fn index_row_vis(p: *mut CSiftStorePart, r: u16) -> bool {
    // SAFETY: `p`, `p.r` are valid.
    unsafe {
        let pr = &*(*p).r;
        let ru = usize::from(r);
        let dead = pr.any_dead && ((pr.dead[ru >> 6] >> (ru & 63)) & 1) != 0;
        let pend = pr.pend_hit && sift_pdel_idx_has((*p).px, *pr.tids.add(ru));
        !dead && !pend
    }
}

pub(crate) static TABLE_VIS: CRowVis = CRowVis {
    granule: None,
    row: Some(table_row_vis),
};
pub(crate) static INDEX_VIS: CRowVis = CRowVis {
    granule: Some(index_granule_vis),
    row: Some(index_row_vis),
};

#[inline]
pub(crate) fn is_table_scan(s: &CSiftStoreScan) -> bool {
    ptr::eq(s.vis, &raw const TABLE_VIS)
}

pub(crate) fn dlist_init(h: *mut CDlistNode) {
    // SAFETY: `h` is valid writable `CDlistNode`.
    unsafe {
        (*h).prev = h;
        (*h).next = h;
    }
}

pub(crate) fn dlist_push_head(h: *mut CDlistNode, n: *mut CDlistNode) {
    // SAFETY: `h` and `n` are valid list nodes.
    unsafe {
        let next = (*h).next;
        (*n).next = next;
        (*n).prev = h;
        (*next).prev = n;
        (*h).next = n;
    }
}

pub(crate) fn dlist_delete(n: *mut CDlistNode) {
    // SAFETY: `n` is linked in a circular `dlist`.
    unsafe {
        (*(*n).prev).next = (*n).next;
        (*(*n).next).prev = (*n).prev;
    }
}

pub(crate) fn pending_index(
    s: &CSiftStoreScan,
    part_id: u64,
    pd_head: u32,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `s.o` is valid.
    let o = unsafe { &*s.o };
    let mut op = CStorePgOp {
        n0: 2,
        p0: o.rel,
        p1: o.snap,
        p2: s.staged_px.cast_mut(),
        u0: part_id,
        u1: u64::from(pd_head),
        b0: is_table_scan(s),
        ..Default::default()
    };
    store_op(30, &mut op)?;
    Ok(op.p3)
}

pub(crate) fn snap_is_mvcc(snap: *mut c_void) -> Result<bool, SiftError> {
    pg_snap_is_mvcc(snap)
}

pub(crate) fn tid_excludes(s: &CSiftStoreScan, has_cd: bool, tid_min: u64, tid_max: u64) -> bool {
    // SAFETY: `s.o` is valid.
    let o = unsafe { &*s.o };
    o.tid_range && sift_f2_tid_range_excludes(o.tid_lo, o.tid_hi, has_cd, tid_min, tid_max)
}

/// Internal Rust entry for `sift_f2_store_part_phys`.
pub(crate) fn store_part_phys_impl(
    store: *const CSiftF2Store,
    map: *const CSiftF2ColMap,
    cx: *mut c_void,
) -> Result<*const i16, SiftError> {
    if map.is_null() {
        return Ok(ptr::null());
    }
    // SAFETY: `store` is valid.
    let ncols = unsafe { (*store).ncols.max(0) as usize };
    let phys = pg_alloc(cx, size_of::<i16>() * ncols.max(1))?.cast::<i16>();
    for leaf in 0..ncols {
        // SAFETY: `sift_cmap_direct_col` is pure; `phys` holds `ncols` entries.
        let c = unsafe { sift_cmap_direct_col(map, leaf as c_int) } as i16;
        unsafe { phys.add(leaf).write(c) };
    }
    Ok(phys.cast_const())
}

pub(crate) fn part_read_begin(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    // SAFETY: `p` and `p.s` are valid.
    let (scx, ncols, ncheck) = unsafe {
        let s = &*(*p).s;
        (
            s.cx,
            (*s.store).ncols.max(0) as usize,
            s.ncheck.max(1) as usize,
        )
    };
    let mut g = StoreMcxtGuard::new_allocset(scx, c"sift f2 store scan part")?;
    let pcx = g.cx;
    let r = pg_alloc0(pcx, size_of::<CSiftPartRead>())?.cast::<CSiftPartRead>();
    let mut gg = StoreMcxtGuard::new_allocset(pcx, c"sift f2 store scan granule")?;
    let views = pg_alloc0(pcx, size_of::<CColView>() * ncols.max(1))?.cast::<CColView>();
    let active = pg_alloc(pcx, size_of::<c_int>() * ncheck)?.cast::<c_int>();
    let gcx = gg.disarm();
    let pcx_final = g.disarm();
    // SAFETY: `p` and `r` are valid writable pointers.
    unsafe {
        (*r).gcx = gcx;
        (*r).views = views;
        (*r).active = active;
        (*p).cx = pcx_final;
        (*p).r = r;
    }
    Ok(())
}

pub(crate) fn part_open_pin(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    part_read_begin(p)?;
    // SAFETY: `p`, `p.s`, `p.e`, `p.d` are valid.
    let (rel, store, d, part_id, table_mode, has_gsink, has_bound, pcx) = unsafe {
        let s = &*(*p).s;
        let o = &*s.o;
        (
            o.rel,
            s.store,
            (*p).d,
            (*(*p).e).part_id as u32,
            is_table_scan(s),
            !o.gran_sink.is_null(),
            !o.bound.is_null(),
            (*p).cx,
        )
    };
    let pin = pg_pin_open_and_attach(p, rel, store, d, part_id)?;
    store_scan_init_phys(p)?;
    if table_mode && store_part_dicts_answer(p)? {
        // SAFETY: `p` is valid.
        unsafe { (*p).started = true };
        return Ok(());
    }
    // SAFETY: `pin` and `pin.part` are valid.
    if has_gsink {
        pg_pin_ensure_read_page(pin)?;
    }
    // SAFETY: `p.s` and `p.r` are valid.
    let mut sp_op = unsafe {
        let s = &mut *(*p).s;
        let pr = &mut *(*p).r;
        CStorePgOp {
            n0: 13,
            p0: rel,
            p1: (*pin).part.cast(),
            p2: (&raw const s.f).cast_mut().cast(),
            p3: s.ks.as_mut_ptr().cast(),
            p4: (&raw const s.plan).cast_mut().cast(),
            p5: (&raw mut pr.spans).cast(),
            u0: pcx as usize as u64,
            ..Default::default()
        }
    };
    store_op(31, &mut sp_op)?;
    // SAFETY: `p.r` is valid.
    unsafe {
        let pr = &mut *(*p).r;
        pr.nspans = sp_op.n1;
        pr.g = if pr.nspans > 0 {
            (*pr.spans.items)[0]
        } else {
            0
        };
    }
    if !store_filter_part_init(p)? {
        // SAFETY: `p.r` is valid.
        unsafe { (*(*p).r).nspans = 0 };
    }
    if has_bound {
        part_order_granules(p)?;
    }
    // SAFETY: `p` is valid.
    unsafe { (*p).started = true };
    Ok(())
}

/// Internal Rust entry for `sift_store_granule_answered`.
pub(crate) fn store_granule_answered_impl(
    p: *mut CSiftStorePart,
    g: u32,
) -> Result<bool, SiftError> {
    // SAFETY: `p`, `p.s`, `p.pin` are valid.
    let (s, o, pin, rel, npreds) = unsafe {
        let s = &*(*p).s;
        (s, &*s.o, (*p).pin, (*s.o).rel, (*s.o).npreds)
    };
    if o.gran_sink.is_null() || !is_table_scan(s) || !o.bridge.is_null() {
        return Ok(false);
    }
    if !s.staged_px.is_null() {
        let tidx_p = pg_pin_tidx(rel, pin)?;
        // SAFETY: `tidx` holds `ngranules` 32-byte entries.
        let te = unsafe { tidx_p.add(g as usize * SIFT_TID_INDEX_ENTRY_BYTES) };
        if unsafe { sift_pdel_idx_may_hit_granule(s.staged_px, te.cast()) } {
            return Ok(false);
        }
    }
    let (exc_p, nexc_v) = pg_pin_exc(rel, pin)?;
    let (exc, nexc) = (exc_p, nexc_v);
    for k in 0..npreds.max(0) as usize {
        // SAFETY: `o.preds`, `p.r.phys`, `s.offer_*`, `s.store.schema.cols` cover `k`.
        let (pr, col, phys_ptr) = unsafe {
            let pr = o.preds.add(k);
            (pr, (*pr).col, (*(*p).r).phys)
        };
        let (leaf, zones) = pg_pin_zones_for_phys(rel, pin, phys_ptr, col)?;
        let zptr = if zones.is_null() {
            ptr::null()
        } else {
            unsafe { zones.add(g as usize) }
        };
        let exc_blk = if leaf < 0 {
            true
        } else {
            pg_exc_blocks_pred(
                rel,
                pin,
                unsafe { (*(*s.store).schema).cols.add(col as usize).cast() },
                pr,
                exc,
                nexc,
                g,
                leaf,
            )?
        };
        // SAFETY: `s.offer_zones` and `s.offer_exceptions` hold `npreds` entries.
        unsafe {
            s.offer_zones.add(k).write(zptr.cast());
            s.offer_exceptions.add(k).write(exc_blk);
        }
    }
    let dv_p = pg_pin_dv_granule(rel, pin, g)?;
    let pend_hit = if !(*unsafe { &*p }).px.is_null() {
        let tidx_p = pg_pin_tidx(rel, pin)?;
        let te = unsafe { tidx_p.add(g as usize * SIFT_TID_INDEX_ENTRY_BYTES) };
        unsafe { sift_pdel_idx_may_hit_granule((*p).px, te.cast()) }
    } else {
        false
    };
    let patch_p = pg_col_delta_granule(s.delta, unsafe { (*p).e }, pin, g)?;
    let settled = !s.tvis.serializable
        && snap_is_mvcc(o.snap)?
        && unsafe {
            sift_vis_granule_inserts_settled(
                (*p).d.cast(),
                pin_gdir(pin, g).cast(),
                sift_vis_snap_xmin(o.snap),
            )
        };
    let offer = CSiftF2GranOffer {
        rel,
        part: unsafe { (*pin).part.cast() },
        desc: unsafe { (*p).d.cast() },
        schema: unsafe { (*s.store).schema.cast() },
        g,
        _pad0: 0,
        gd: unsafe { pin_gdir(pin, g).cast() },
        dead: dv_p,
        snap: o.snap,
        preds: o.preds.cast(),
        psets: s.psets,
        npreds,
        _pad1: 0,
        decided: s.offer_decided.cast_const(),
        zones: s.offer_zones.cast(),
        exceptions: s.offer_exceptions.cast_const(),
        pend_hit,
        _pad2: [0; 7],
        patch: patch_p.cast(),
        patch_attno: unsafe { (*s.store).leaf_attno.cast_const() },
        px: unsafe { (*p).px },
        vis: if settled {
            SIFT_GVIS_SETTLED
        } else {
            SIFT_GVIS_PER_ROW
        },
        _pad3: 0,
        phys: unsafe { (*(*p).r).phys },
        _pad4: 0,
    };
    let mut go = CStorePgOp {
        n0: 24,
        p0: o.gran_sink,
        p1: o.gran_arg,
        p2: (&raw const offer).cast_mut().cast(),
        ..Default::default()
    };
    store_op(31, &mut go)?;
    Ok(go.b0)
}

pub(crate) fn part_give_back_pin(p: *mut CSiftStorePart) {
    let _ = pg_prefetch_op(3, p.cast(), 0, 0);
    // SAFETY: `p` is valid.
    let pin = unsafe { (*p).pin };
    if !pin.is_null() {
        let mut dt = CStorePgOp {
            n0: 14,
            // SAFETY: `p` is valid.
            p0: unsafe { (&raw mut (*p).pin_slot).cast() },
            ..Default::default()
        };
        let _ = store_op(30, &mut dt);
        // SAFETY: `pin` is valid.
        unsafe { (*pin).ext_holds -= 1 };
        pg_pin_release(pin);
    }
}

pub(crate) fn part_release_pin(p: *mut CSiftStorePart) {
    // SAFETY: `p` is valid.
    if unsafe { (*p).r.is_null() } {
        return;
    }
    part_give_back_pin(p);
    let cx = unsafe { (*p).cx };
    let mut del = CStorePgOp {
        n0: 5,
        p0: cx,
        ..Default::default()
    };
    let _ = store_op(7, &mut del);
    // SAFETY: `p` is valid.
    unsafe {
        (*p).cx = ptr::null_mut();
        (*p).r = ptr::null_mut();
    }
}

pub(crate) fn part_release_granule(p: *mut CSiftStorePart) {
    // SAFETY: `p` is valid.
    let r = unsafe { (*p).r };
    if r.is_null() {
        return;
    }
    // SAFETY: `r` is valid.
    let gb = unsafe { (*r).gb };
    if !gb.is_null() {
        unsafe { (*gb).ext_holds -= 1 };
        let mut ur = CStorePgOp {
            n0: 1,
            p0: gb.cast(),
            ..Default::default()
        };
        let _ = store_op(31, &mut ur);
    }
    // SAFETY: `r` and `(*p).s` are valid.
    unsafe {
        (*r).gb = ptr::null_mut();
        let ncols = (*(*(*p).s).store).ncols.max(0) as usize;
        ptr::write_bytes((*r).views, 0, ncols);
        let mut rst = CStorePgOp {
            n0: 6,
            p0: (*r).gcx,
            ..Default::default()
        };
        let _ = store_op(7, &mut rst);
    }
}

fn part_next_granule_id(p: *mut CSiftStorePart) -> Result<Option<u32>, SiftError> {
    // SAFETY: `p` and `p.r` are valid.
    let r = unsafe { &mut *(*p).r };
    if !r.order.is_null() {
        if r.next == r.norder {
            return Ok(None);
        }
        // SAFETY: `r.next < r.norder`.
        let g = unsafe { *r.order.add(r.next as usize) };
        r.next += 1;
        return Ok(Some(g));
    }
    while r.span < r.nspans {
        // SAFETY: `r.spans.items` holds `r.nspans` entries.
        let hi = unsafe { (*r.spans.items.add(r.span as usize))[1] };
        if r.has_cands {
            let mut cn = CStorePgOp {
                n0: 13,
                p0: (&raw mut r.cands).cast(),
                u0: u64::from(r.g),
                ..Default::default()
            };
            store_op(32, &mut cn)?;
            let cand_g = cn.u1 as u32;
            if cand_g < hi {
                r.g = cand_g + 1;
                return Ok(Some(cand_g));
            }
            r.g = hi;
        } else if r.g < hi {
            let g = r.g;
            r.g += 1;
            return Ok(Some(g));
        }
        r.span += 1;
        if r.span < r.nspans {
            r.g = unsafe { (*r.spans.items.add(r.span as usize))[0] };
        }
    }
    Ok(None)
}

fn granule_wanted(p: *const CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    // SAFETY: `p`, `p.s`, `p.pin` are valid.
    let (s, o, pin, has_cd) = unsafe {
        let s = &*(*p).s;
        (s, &*s.o, (*p).pin, (*p).has_col_delta)
    };
    let gd = unsafe { &*pin_gdir(pin, g) };
    let wanted = if o.bridge.is_null() {
        true
    } else {
        let tidx_p = pg_pin_tidx(o.rel, pin)?;
        // SAFETY: `SiftTidIndexEntry` = `{ u64 tid_min, u64 tid_max, u64 blk_bloom }` (24 bytes).
        let (tmin, tmax, bloom) = unsafe {
            let te = tidx_p.cast::<u64>().add(g as usize * 3);
            (*te, *te.add(1), *te.add(2))
        };
        let mut br = CStorePgOp {
            n0: 9,
            p0: o.bridge.cast_mut().cast(),
            u0: tmin,
            u1: tmax,
            u2: bloom,
            ..Default::default()
        };
        store_op(30, &mut br)?;
        br.b0
    };
    if !o.bridge_seen.is_null() {
        // SAFETY: `bridge_seen` is writable.
        unsafe { *o.bridge_seen += 1 };
    }
    if !wanted && !o.bridge_skipped.is_null() {
        // SAFETY: `bridge_skipped` is writable.
        unsafe { *o.bridge_skipped += 1 };
    }
    if !o.router.is_null() {
        let mut ro = CStorePgOp {
            n0: 10,
            p0: o.router.cast_mut(),
            u0: unsafe { (*pin).desc.part_gen },
            u1: u64::from(g),
            ..Default::default()
        };
        store_op(30, &mut ro)?;
        if !ro.b0 {
            return Ok(false);
        }
    }
    Ok(wanted && !tid_excludes(s, has_cd, gd.tid_min, gd.tid_max))
}

unsafe extern "C" fn part_replay_cb(
    arg: *mut c_void,
    host: *const c_void,
    pin: *mut CSiftF2PartPin,
    g: u32,
) {
    let s = arg.cast::<CSiftStoreScan>();
    let _ = run_store(ptr::null_mut(), (), || {
        // SAFETY: `pin` is valid.
        let desc = unsafe { (&raw const (*pin).desc).cast::<CSiftPartDesc>() };
        let p = part_new(s, host.cast(), desc, ptr::null())?;
        part_read_begin(p)?;
        let (rel, store, part_id) = unsafe { ((*(*s).o).rel, (*s).store, (*pin).part_id) };
        let _ = pg_pin_open_and_attach(p, rel, store, desc, part_id)?;
        store_scan_init_phys(p)?;
        let _ = store_filter_part_init(p)?;
        unsafe {
            let pr = &mut *(*p).r;
            pr.nspans = 1;
            pr.spans.items = pr.spans.local.as_mut_ptr();
            (*pr.spans.items)[0] = g;
            (*pr.spans.items)[1] = g + 1;
            pr.g = g;
            (*p).started = true;
            (*s).replaying = true;
        }
        let mut b = MaybeUninit::<CSiftF2Batch>::zeroed();
        while store_part_next_impl(p, b.as_mut_ptr())? {
            pg_invoke_sink(unsafe { (*s).sink }, unsafe { (*s).sink_arg }, b.as_ptr())?;
        }
        unsafe { (*s).replaying = false };
        part_close(p);
        Ok(())
    });
}

fn part_handed_over(p: *mut CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    // SAFETY: `p`, `p.s`, `p.pin` are valid.
    let (s, o, pin, rel, px, has_cd) = unsafe {
        let s = &*(*p).s;
        (s, &*s.o, (*p).pin, (*s.o).rel, (*p).px, (*p).has_col_delta)
    };
    if o.pinwin.is_null() || s.replaying {
        return Ok(false);
    }
    let mut eligible =
        o.bridge.is_null() && !s.tvis.serializable && !has_cd && snap_is_mvcc(s.tvis.snap)?;
    if eligible && (!px.is_null() || !s.staged_px.is_null()) {
        let tidx_p = pg_pin_tidx(rel, pin)?;
        let te = unsafe { tidx_p.add(g as usize * SIFT_TID_INDEX_ENTRY_BYTES) };
        if (!px.is_null() && unsafe { sift_pdel_idx_may_hit_granule(px, te.cast()) })
            || (!s.staged_px.is_null()
                && unsafe { sift_pdel_idx_may_hit_granule(s.staged_px, te.cast()) })
        {
            eligible = false;
        }
    }
    if eligible {
        // SAFETY: `pin` and `pin.gdir` are valid.
        let frozen = unsafe { (u32::from((*pin_gdir(pin, g)).flags) & SIFT_GDESC_ALL_FROZEN) != 0 };
        let settled = s.tvis.snap_xmin != 0
            && unsafe {
                sift_vis_part_inserts_settled((&raw const (*pin).desc).cast(), s.tvis.snap_xmin)
            };
        eligible = frozen || settled;
    }
    let mut pw = CStorePgOp {
        n0: 15,
        p0: o.pinwin,
        p1: rel,
        p2: unsafe { (*s.store).schema.cast() },
        p3: unsafe { (*p).e.cast_mut().cast() },
        p4: pin.cast(),
        p5: (part_replay_cb as *const ()).cast_mut().cast(),
        u0: u64::from(g),
        u1: unsafe { (*p).s as usize as u64 },
        b1: eligible,
        ..Default::default()
    };
    store_op(30, &mut pw)?;
    Ok(pw.b0)
}

fn bound_excludes(p: *const CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    // SAFETY: `p`, `p.s`, `p.r`, `p.pin` are valid.
    let (s, o, pr, pin) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*p).r, (*p).pin) };
    if o.bound.is_null() || !unsafe { (*o.bound).active } {
        return Ok(false);
    }
    let leaf = if !pr.phys.is_null() {
        c_int::from(unsafe { *pr.phys.add(o.bound_leaf as usize) })
    } else {
        o.bound_leaf
    };
    if leaf < 0 {
        return Ok(false);
    }
    let zbase = pg_pin_zones(o.rel, pin, leaf)?;
    if zbase.is_null() {
        return Ok(false);
    }
    let (exc_p, nexc_v) = pg_pin_exc(o.rel, pin)?;
    let has_exc = unsafe { sift_f2_exc_has(exc_p.cast(), nexc_v, g, leaf) };
    let z = unsafe { zbase.add(g as usize) };
    if !unsafe { sift_f2_bound_excludes(o.bound.cast(), z, has_exc) } {
        return Ok(false);
    }
    if s.delta.is_null() && unsafe { (*p).has_col_delta } {
        return Ok(false);
    }
    if s.delta.is_null() {
        return Ok(true);
    }
    let patch_p = pg_col_delta_granule(s.delta, unsafe { (*p).e }, pin, g)?;
    if patch_p.is_null() {
        return Ok(true);
    }
    let bloom = unsafe { (*patch_p).attnum_bloom };
    let attno = unsafe { *(*s.store).leaf_attno.add(o.bound_leaf as usize) };
    Ok((bloom & cd_att_bit(attno)) == 0)
}

pub(crate) fn granule_load(p: *mut CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    // SAFETY: `p`, `p.s`, `p.r`, `p.pin` are valid.
    let (s, o, pr, pin) = unsafe { (&*(*p).s, &*(*(*p).s).o, &mut *(*p).r, (*p).pin) };
    let mask = if o.row_mask.is_null() {
        ptr::null::<u64>()
    } else {
        let mut rm = CStorePgOp {
            n0: 26,
            p0: o.row_mask.cast_mut(),
            u0: unsafe { (*(*p).d).part_gen },
            u1: u64::from(g),
            ..Default::default()
        };
        store_op(31, &mut rm)?;
        rm.p2.cast()
    };
    let (offered, answered) =
        pg_prefetch_op(4, (pr as *mut CSiftPartRead).cast(), u64::from(g), 0)?;
    if offered && answered {
        return Ok(false);
    }
    pr.row_mask = mask;
    let nrows = unsafe { (*pin_gdir(pin, g)).nrows as usize };
    if (!mask.is_null()
        && scan_mask_empty(
            unsafe { crate::guard::opt_slice(mask, nrows.div_ceil(64)) },
            nrows,
        ))
        || bound_excludes(p, g)?
    {
        return Ok(false);
    }
    let res = store_granule_prune_impl(p, g, true, pr.decided, pr.exceptions)?;
    if res != 0 {
        return Ok(false);
    }
    if o.npreds > 0 {
        // SAFETY: both buffers hold `o.npreds` bytes.
        unsafe { ptr::copy_nonoverlapping(pr.decided, s.offer_decided, o.npreds as usize) };
    }
    if mask.is_null() && !offered && store_granule_answered_impl(p, g)? {
        return Ok(false);
    }
    if !o.grans.is_null() && !s.replaying {
        // SAFETY: `o.grans` is writable.
        unsafe { (*o.grans).scanned += 1 };
    }
    if mask.is_null() && part_handed_over(p, g)? {
        return Ok(false);
    }
    let mut gbo = CStorePgOp {
        n0: 0,
        p0: o.rel,
        p1: s.store.cast(),
        p2: pin.cast(),
        p3: pr.gcx,
        u0: u64::from(g),
        ..Default::default()
    };
    store_op(31, &mut gbo)?;
    let gb = gbo.p4.cast::<CSiftF2GranuleBuf>();
    pr.gb = gb;
    unsafe { (*gb).ext_holds += 1 };
    if !s.delta.is_null() {
        let mut att = CStorePgOp {
            n0: 7,
            p0: s.delta,
            p1: unsafe { (*p).e.cast_mut().cast() },
            p2: gb.cast(),
            ..Default::default()
        };
        store_op(31, &mut att)?;
    }
    Ok(true)
}

fn part_load_granule(p: *mut CSiftStorePart) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    if !unsafe { (*p).started } {
        part_open_pin(p)?;
    }
    let mut loaded = false;
    while !unsafe { (*p).r.is_null() } {
        let Some(g) = part_next_granule_id(p)? else {
            break;
        };
        pg_check_interrupts()?;
        // SAFETY: `p.r` is valid.
        let need_pf = unsafe {
            let pr = &*(*p).r;
            pr.order.is_null() && (pr.pf_span < pr.span || (pr.pf_span == pr.span && g >= pr.pf_g))
        };
        if need_pf {
            let _ = pg_prefetch_op(0, p.cast(), u64::from(g), 0)?;
        }
        if !unsafe { (*p).remote_pf.is_null() } {
            let _ = pg_prefetch_op(2, p.cast(), u64::from(g), 0)?;
        }
        if granule_wanted(p, g)? && granule_load(p, g)? {
            loaded = true;
            break;
        }
    }
    // SAFETY: `p.s.o` is valid.
    let (gf, ga) = unsafe { ((*(*(*p).s).o).gran_flush, (*(*(*p).s).o).gran_arg) };
    if !gf.is_null() {
        let mut fl = CStorePgOp {
            n0: 25,
            p0: gf,
            p1: ga,
            ..Default::default()
        };
        store_op(31, &mut fl)?;
    }
    if !loaded {
        part_release_pin(p);
    }
    Ok(loaded)
}

pub(crate) fn store_part_next_impl(
    p: *mut CSiftStorePart,
    b: *mut CSiftF2Batch,
) -> Result<bool, SiftError> {
    part_release_granule(p);
    while part_load_granule(p)? {
        if granule_batch(p, b)? {
            return Ok(true);
        }
        part_release_granule(p);
    }
    Ok(false)
}

pub(crate) fn part_close(p: *mut CSiftStorePart) {
    // SAFETY: `p` is valid.
    unsafe { dlist_delete(&raw mut (*p).node) };
    part_release_granule(p);
    part_release_pin(p);
    pg_free(p.cast());
}

pub(crate) unsafe fn dlist_foreach_parts(
    s: *mut CSiftStoreScan,
    mut f: impl FnMut(*mut CSiftStorePart),
) {
    unsafe {
        let head = &raw mut (*s).live;
        let mut cur = (*head).next;
        while !ptr::eq(cur, head) {
            let next = (*cur).next;
            let p = cur
                .cast::<u8>()
                .sub(offset_of!(CSiftStorePart, node))
                .cast::<CSiftStorePart>();
            f(p);
            cur = next;
        }
    }
}

pub(crate) unsafe extern "C" fn scan_pins_gone_cb(arg: *mut c_void) {
    unsafe { dlist_foreach_parts(arg.cast::<CSiftStoreScan>(), part_give_back_pin) };
}

pub(crate) fn part_new(
    s: *mut CSiftStoreScan,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const c_void,
) -> Result<*mut CSiftStorePart, SiftError> {
    // SAFETY: `s` is valid.
    let (scx, view, rel) = unsafe { ((*s).cx, (*s).view, (*(*s).o).rel) };
    let p = pg_alloc0(scx, size_of::<CSiftStorePart>())?.cast::<CSiftStorePart>();
    let mut tv_op = CStorePgOp {
        n0: 8,
        p0: view.cast_mut().cast(),
        p1: e.cast_mut().cast(),
        ..Default::default()
    };
    store_op(31, &mut tv_op)?;
    let has_cd = if !tv_op.p2.is_null() {
        // SAFETY: `tv_op.p2` is a valid `CSiftPartTailView`.
        unsafe { (*tv_op.p2.cast::<CSiftPartTailView>()).has_col_delta }
    } else if view.is_null() && unsafe { ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 } {
        unsafe { ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 }
    } else {
        let mut hcd = CStorePgOp {
            n0: 11,
            p0: rel,
            p1: e.cast_mut().cast(),
            ..Default::default()
        };
        store_op(31, &mut hcd)?;
        hcd.b0
    };
    // SAFETY: `p` and `s` are valid.
    unsafe {
        (*p).s = s;
        (*p).e = e;
        (*p).d = d;
        (*p).px = px;
        (*p).has_col_delta = has_cd;
        dlist_push_head(&raw mut (*s).live, &raw mut (*p).node);
    }
    Ok(p)
}
