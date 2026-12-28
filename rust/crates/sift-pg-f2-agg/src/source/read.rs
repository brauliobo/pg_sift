use crate::common::sift_f2e_pg_pdel_idx_has;
use crate::common::{err_failed, err_status, finish_out, host_alloc_in, sift_host_pg_mcxt_delete};
use crate::consts::SIFT_CDCOL_GROUP_REPLACE;
use crate::leaf::pg::{
    CF2AggGran, CF2AggGranState, CSiftTidIndexEntry, SIFT_COL_TID_IDX,
    SiftF2asPgCdiPatchGranuleArgs, cd_patch_iter_empty, cd_patch_next, cdi_gran_remaps,
    dvd_part_takes, pdel_may_hit, sift_f2agg_mcxt_create, sift_f2as_pg_cd_view_tail,
    sift_f2as_pg_cdi_changes, sift_f2as_pg_cdi_patch_granule, sift_f2as_pg_cdi_remap_tids,
    sift_f2as_pg_cdi_snapshot_map, sift_f2as_pg_col_rel, sift_f2as_pg_dv_mask64,
    sift_f2as_pg_f2_rel, sift_f2as_pg_f2agg_pin_attach, sift_f2as_pg_gran_read,
    sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open, sift_f2as_pg_pending_head,
    sift_f2as_pg_pin_aux, sift_f2as_pg_pin_open, sift_f2as_pg_rel_close_pair,
    sift_f2as_pg_rel_open_pair, sift_f2as_pg_stage_plan_init, sift_f2as_pg_vet_begin,
    sift_f2as_pg_vet_end, sift_f2as_pg_xid_cache_init, sift_r3_pg_mcxt_switch,
};
use crate::scan::batch::bridge::{CF2AggCtx, CF2AggPart};
use crate::sink::image::CSiftStrCell;
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::live_rows_mask;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::manifest::col_delta_idx::sift_rs_cdi_walk_group;
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, sift_col_delta_patches_all,
};
use sift_pg_f2_storage::manifest::col_delta_types::CSiftCell;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_f2_storage::storage::part::prune::{
    CF2TimeWin, sift_f2_entry_meets_time, sift_f2_part_meets_time,
};
use sift_pg_f2_storage::storage::part::pull_prune::{
    sift_f2_time_window_clean_flags, sift_rs_f2_time_window_clean,
};
use sift_pg_f2_storage::storage::root::view::{
    sift_f2_decode_keyp, sift_f2_decode_payloads, sift_f2_decode_view,
};
struct GrpLeavesCtx<'a> {
    parents: &'a [i16],
    seen: &'a mut [bool],
}
unsafe extern "C" fn grp_leaves_cb(
    leaf_idx: u16,
    _kind: u32,
    _is_elem: bool,
    _elem_idx: u32,
    _elem_count: u32,
    _cell: *const CSiftCell,
    arg: *mut c_void,
) {
    let ctx = unsafe { &mut *arg.cast::<GrpLeavesCtx<'_>>() };
    let leaf = usize::from(leaf_idx);
    if let Some(seen) = ctx.seen.get_mut(leaf) {
        *seen = true;
        if let Some(&parent) = ctx.parents.get(leaf)
            && let Some(seen) = ctx.seen.get_mut(parent as usize)
        {
            *seen = true;
        }
    }
}
unsafe fn collect_gran_group_leaves(
    gm: *const CSiftColDeltaGranMap,
    parent: &[i16],
    ncols: c_int,
    out: &mut Vec<c_int>,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let nc = ncols.max(0) as usize;
        let mut seen = vec![false; nc];
        let parents = parent;
        let mut it = cd_patch_iter_empty();
        sift_col_delta_patches_all(&mut it, gm);
        loop {
            let pt = cd_patch_next(&mut it);
            if pt.is_null() {
                break;
            }
            if ((*pt).flags & SIFT_CDCOL_GROUP_REPLACE) == 0 {
                continue;
            }
            let mut ctx = GrpLeavesCtx {
                parents,
                seen: &mut seen,
            };
            let _ = crate::guard::run_ffi(err, || {
                sift_rs_cdi_walk_group(&*pt, grp_leaves_cb, ptr::from_mut(&mut ctx).cast())
            });
            return_on_error!(err);
        }
        for (lf, &s) in seen.iter().enumerate() {
            if s {
                out.push(lf as i32);
            }
        }
    }
}
pub(crate) unsafe fn read_live_rows_impl(
    live: *mut u64,
    n: c_int,
    dead: *const u64,
    px: *const sift_abi::HostPendingIndex,
    tid: *const u64,
    pend_hit: bool,
) {
    unsafe {
        let nu = n.max(0) as usize;
        let words = nu.div_ceil(64);
        let out = slice::from_raw_parts_mut(live, words);
        let dead_s = if dead.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(dead, words))
        };
        live_rows_mask(nu, dead_s, out);
        if pend_hit && !px.is_null() && !tid.is_null() {
            for r in 0..nu {
                if sift_f2e_pg_pdel_idx_has(px, *tid.add(r)) {
                    out[r >> 6] &= !(1u64 << (r & 63));
                }
            }
        }
    }
}
unsafe fn gran_tids(c: *mut c_void, st: &mut CF2AggGranState, err: *mut SiftErrBuf) {
    unsafe {
        let index = (*c.cast::<CF2AggCtx>()).index;
        let tc = SIFT_COL_TID_IDX;
        sift_f2as_pg_lazy_gran_load(index, &mut st.lg, &tc, 1, err);
        return_on_error!(err);
        let bytes = st.gran.n.max(1) as usize * size_of::<u64>();
        let tids = host_alloc_in(ptr::null_mut(), bytes, 8, false).cast::<u64>();
        st.gran.tid = tids;
        sift_f2as_pg_gran_read(
            st.v.as_ptr().cast(),
            0,
            0,
            tids.cast(),
            ptr::null_mut(),
            0,
            err,
        );
        if !err_failed(err) && !st.gm.is_null() {
            sift_f2as_pg_cdi_remap_tids(st.gm, tids, st.gran.n, err);
        }
    }
}
pub(crate) unsafe fn read_view_of(
    d: &SiftColDef,
    v: *const c_void,
    col: c_int,
    err: *mut SiftErrBuf,
) -> CColView {
    unsafe {
        let mut cv: CColView = FromZeros::new_zeroed();
        let n = sift_f2as_pg_gran_read(v, col, 7, ptr::null_mut(), ptr::null_mut(), 0, err);
        return_on_error!(err, cv);
        let nu = n.max(0) as usize;
        let nl = host_alloc_in(ptr::null_mut(), nu.max(1), 1, false).cast::<bool>();
        let tg = host_alloc_in(ptr::null_mut(), nu.max(1), 1, false).cast::<u8>();
        cv.kind = if d.store == SIFT_COLS_INT {
            SIFT_CELL_INT
        } else if d.store == SIFT_COLS_STR || d.store == SIFT_COLS_VAR {
            SIFT_CELL_STR
        } else {
            SIFT_CELL_F8
        };
        if cv.kind == SIFT_CELL_INT {
            let iv = host_alloc_in(ptr::null_mut(), nu.max(1) * size_of::<i64>(), 8, false)
                .cast::<i64>();
            sift_f2as_pg_gran_read(v, col, 3, iv.cast(), nl.cast(), 0, err);
            cv.i = iv;
        } else if cv.kind == SIFT_CELL_F8 {
            let fv = host_alloc_in(ptr::null_mut(), nu.max(1) * size_of::<f64>(), 8, false)
                .cast::<f64>();
            sift_f2as_pg_gran_read(v, col, 4, fv.cast(), nl.cast(), 0, err);
            cv.f = fv;
        } else {
            let sc = host_alloc_in(
                ptr::null_mut(),
                nu.max(1) * size_of::<CSiftStrCell>(),
                8,
                false,
            )
            .cast::<CSiftStrCell>();
            let sp = host_alloc_in(
                ptr::null_mut(),
                nu.max(1) * size_of::<*const c_char>(),
                8,
                false,
            )
            .cast::<*const c_char>();
            let sl = host_alloc_in(ptr::null_mut(), nu.max(1) * size_of::<u32>(), 4, false)
                .cast::<u32>();
            sift_f2as_pg_gran_read(v, col, 5, sc.cast(), ptr::null_mut(), 0, err);
            if !err_failed(err) {
                for (r, &cell) in opt_slice(sc, nu).iter().enumerate() {
                    *sp.add(r) = cell.p;
                    *sl.add(r) = cell.len;
                    *nl.add(r) = cell.isnull;
                }
            }
            cv.s = sp;
            cv.slen = sl;
        }
        return_on_error!(err, cv);
        sift_f2as_pg_gran_read(v, col, 2, tg.cast(), ptr::null_mut(), 0, err);
        return_on_error!(err, cv);
        cv.isnull = nl;
        cv.tag = tg;
        let has_path = !d.path.is_null() && *d.path != 0;
        if d.col_type == SIFT_COLT_NUMERIC || has_path {
            sift_f2_decode_payloads(v.cast(), col, &mut cv);
        }
        cv
    }
}
unsafe fn time_window_impl(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
    err: &mut SiftErrBuf,
) {
    let ctx = c.cast::<CF2AggCtx>();

    unsafe {
        let plan = { (*ctx).plan.cast::<u8>() };
        let tv = sift_f2as_pg_cd_view_tail(plan.cast(), e);
        if tv.is_null() {
            let index = (*ctx).index;
            let _ = crate::guard::run_ffi(err, || {
                sift_rs_f2_time_window_clean(index, e.cast(), w, out)
            });
        } else {
            let flags = if (*tv).has_col_delta {
                (*tv).col_delta.magic as u16
            } else {
                0
            };
            *out = sift_f2_time_window_clean_flags(flags, w);
        }
    }
}
unsafe fn granule_begin_impl(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    st: &mut CF2AggGranState,
    err: *mut SiftErrBuf,
) {
    let agg_part = p.cast::<CF2AggPart>();
    let ctx = c.cast::<CF2AggCtx>();

    unsafe {
        let index = (*ctx).index;
        let snap = (*ctx).snap;
        let schema = { &*(*ctx).schema.cast::<CSiftColSchema>() };
        let d = { &*(*agg_part).d };
        let pin = (*agg_part).pin;
        let part = { (*agg_part).part.cast::<CSiftPart>() };
        let px = { (*agg_part).px };
        let cd = (*agg_part).cd;
        let dg = if d.dv_blk != u32::MAX {
            let r = sift_f2as_pg_pin_aux(index, pin, 1, g, err);
            return_on_error!(err);
            r
        } else {
            ptr::null()
        };
        let gm = sift_f2as_pg_cdi_changes(cd, g);
        let pend_hit = if !px.is_null() {
            if cdi_gran_remaps(gm) {
                true
            } else {
                let tix = sift_f2as_pg_pin_aux(index, pin, 2, 0, err).cast::<CSiftTidIndexEntry>();
                return_on_error!(err);
                !tix.is_null() && pdel_may_hit(px, tix.add(g as usize))
            }
        } else {
            false
        };
        st.p = p;
        st.g = g;
        st.gm = gm;
        sift_f2as_pg_lazy_gran_open(
            index,
            part,
            g,
            ptr::null(),
            &mut st.lg,
            st.v.as_mut_ptr().cast(),
            err,
        );
        return_on_error!(err);
        let nrows = c_int::from(st.lg.gd.nrows);
        st.gran.n = nrows;
        st.gran.views = host_alloc_in(
            ptr::null_mut(),
            (schema.ncols.max(1) as usize) * size_of::<CColView>(),
            8,
            true,
        )
        .cast::<CColView>();
        st.gran.tid = ptr::null_mut();
        if pend_hit || !gm.is_null() {
            gran_tids(c, st, err);
            return_on_error!(err);
        }
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let any_dead =
            !dg.is_null() && sift_f2as_pg_dv_mask64(dg, snap, dead.as_mut_ptr(), err) > 0;
        return_on_error!(err);
        if any_dead {
            let cur = (*ctx).dirty_rows;
            (*ctx).dirty_rows = cur + (nrows.max(0) as u64);
        }
        let words = (nrows.max(0) as usize).div_ceil(64).max(1);
        st.gran.live =
            host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false).cast::<u64>();
        read_live_rows_impl(
            st.gran.live,
            nrows,
            if any_dead { dead.as_ptr() } else { ptr::null() },
            px,
            st.gran.tid,
            pend_hit,
        );
    }
}
unsafe fn granule_tids_rows_impl(
    c: *mut c_void,
    st: &mut CF2AggGranState,
    rows: *const u16,
    nrows: c_int,
    err: *mut SiftErrBuf,
) {
    unsafe {
        if !st.gran.tid.is_null() {
            return;
        }
        if !rows.is_null() && nrows > 0 && st.gm.is_null() {
            let index = (*c.cast::<CF2AggCtx>()).index;
            let tc = SIFT_COL_TID_IDX;
            sift_f2as_pg_lazy_gran_load(index, &mut st.lg, &tc, 1, err);
            return_on_error!(err);
            let n = st.gran.n.max(1) as usize;
            let tids =
                (host_alloc_in(ptr::null_mut(), n * size_of::<u64>(), 8, true)).cast::<u64>();
            st.gran.tid = tids;
            let head = c_int::from(*rows.add((nrows - 1) as usize)) + 1;
            sift_f2as_pg_gran_read(
                st.v.as_ptr().cast(),
                0,
                1,
                tids.cast(),
                ptr::null_mut(),
                head,
                err,
            );
        } else {
            gran_tids(c, st, err);
        }
    }
}
unsafe fn granule_views_rows_impl(
    c: *mut c_void,
    st: &mut CF2AggGranState,
    leaves_in: &[c_int],
    nleaves_in: c_int,
    rows: *const u16,
    nrows: c_int,
    err: *mut SiftErrBuf,
) {
    let ctx = c.cast::<CF2AggCtx>();

    unsafe {
        if nleaves_in <= 0 {
            return;
        }
        let index = (*ctx).index;
        let f = { &*(*ctx).f };
        let schema = { &*(*ctx).schema.cast::<CSiftColSchema>() };
        let mut leaves_vec: Vec<c_int> = leaves_in.to_vec();
        if !st.gm.is_null() {
            collect_gran_group_leaves(
                st.gm,
                opt_slice(f.parent, schema.ncols.max(0) as usize),
                schema.ncols,
                &mut leaves_vec,
                err,
            );
            return_on_error!(err);
        }
        let mut chunks = Vec::with_capacity(leaves_vec.len() * 2);
        for &lf in &leaves_vec {
            let lfu = lf as usize;
            let pc = if !f.parent.is_null() {
                c_int::from(*f.parent.add(lfu))
            } else {
                -1
            };
            let lv = &*st.gran.views.add(lfu);
            if lv.isnull.is_null() && lv.keyp.is_null() {
                chunks.push(lf + 1);
            }
            if !st.gm.is_null() && pc >= 0 {
                let pv = &*st.gran.views.add(pc as usize);
                if pv.isnull.is_null() && pv.keyp.is_null() {
                    chunks.push(pc + 1);
                }
            }
        }
        if !chunks.is_empty() {
            sift_f2as_pg_lazy_gran_load(
                index,
                &mut st.lg,
                chunks.as_ptr(),
                chunks.len() as i32,
                err,
            );
            return_on_error!(err);
        }
        let cols = schema.cols.cast::<SiftColDef>();
        for &lf in &leaves_vec {
            let lfu = lf as usize;
            let pc = if !f.parent.is_null() {
                c_int::from(*f.parent.add(lfu))
            } else {
                -1
            };
            if !st.gm.is_null() && pc >= 0 {
                let pv = &mut *st.gran.views.add(pc as usize);
                if pv.isnull.is_null() && pv.keyp.is_null() {
                    *pv = read_view_of(&*cols.add(pc as usize), st.v.as_ptr().cast(), pc, err);
                    return_on_error!(err);
                }
            }
            let lv = &mut *st.gran.views.add(lfu);
            if !lv.isnull.is_null() || !lv.keyp.is_null() {
                continue;
            }
            if !f.key_leaf.is_null() && *f.key_leaf.add(lfu) {
                lv.keyp = sift_f2_decode_keyp(st.v.as_ptr().cast(), lf, st.gran.n);
            } else if rows.is_null() {
                *lv = read_view_of(&*cols.add(lfu), st.v.as_ptr().cast(), lf, err);
                return_on_error!(err);
            } else {
                *lv = sift_f2_decode_view(
                    cols.add(lfu).cast(),
                    st.v.as_ptr().cast(),
                    lf,
                    st.gran.n,
                    false,
                    rows,
                    nrows,
                );
            }
        }
        if !st.gm.is_null() {
            sift_f2as_pg_cdi_patch_granule(SiftF2asPgCdiPatchGranuleArgs {
                gm: st.gm,
                ncols: schema.ncols,
                parent: f.parent,
                views: st.gran.views,
                tid: st.gran.tid,
                n: st.gran.n,
                cx: ptr::null_mut(),
                err: &mut *err,
            });
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_begin(
    cx: *mut HostMemCtx,
    snap: *mut sift_abi::HostSnap,
    indexoid: u32,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> *mut c_void {
            let old = sift_r3_pg_mcxt_switch(cx);
            let res_ptr = (|| -> *mut c_void {
                let c = host_alloc_in(cx, size_of::<CF2AggCtx>(), 8, true);
                let agg_ctx = c.cast::<CF2AggCtx>();
                let (mut idx, mut heap) = (ptr::null_mut(), ptr::null_mut());
                sift_f2as_pg_rel_open_pair(indexoid, &mut idx, &mut heap, &mut *err);
                return_on_error!(err, ptr::null_mut());
                let f = sift_f2as_pg_f2_rel(idx, err);
                return_on_error!(err, ptr::null_mut());
                let rel = sift_f2as_pg_col_rel(idx, true, cx, err);
                return_on_error!(err, ptr::null_mut());
                let schema = {
                    (*rel.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>())
                        .schema
                        .cast::<CSiftColSchema>()
                };
                let (mut staged_px, mut plan) = (ptr::null(), ptr::null());
                sift_f2as_pg_stage_plan_init(idx, snap, cx, &mut staged_px, &mut plan, err);
                return_on_error!(err, ptr::null_mut());
                (*agg_ctx).cx = cx;
                (*agg_ctx).index = idx;
                (*agg_ctx).heap = heap;
                (*agg_ctx).f = f;
                (*agg_ctx).schema = schema.cast();
                (*agg_ctx).rel = rel.cast();
                (*agg_ctx).plan = plan.cast();
                (*agg_ctx).snap = snap;
                (*agg_ctx).staged_px = staged_px;
                sift_f2as_pg_xid_cache_init((&raw mut (*agg_ctx).xc).cast(), snap);
                sift_f2as_pg_vet_begin(
                    (&raw mut (*agg_ctx).vet).cast(),
                    heap,
                    snap,
                    (&raw mut (*agg_ctx).stats).cast(),
                    c.cast(),
                    &mut *err,
                );
                if err_failed(err) {
                    ptr::null_mut()
                } else {
                    c.cast()
                }
            })();
            sift_r3_pg_mcxt_switch(old);
            res_ptr
        })();
        finish_out(out, err, res)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_end(c: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    let ctx = c.cast::<CF2AggCtx>();
    unsafe {
        let (dirty, idx, heap) = ((*ctx).dirty_rows, (*ctx).index, (*ctx).heap);
        sift_f2as_pg_vet_end((&raw mut (*ctx).vet).cast(), err);
        if !err_failed(err) {
            sift_f2as_pg_rel_close_pair(idx, heap, dirty, err);
        }
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_pending(
    c: *mut c_void,
    part_id: u64,
    pd_head: u32,
    out: &mut *const sift_abi::HostPendingIndex,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let ctx = c.cast::<CF2AggCtx>();

    unsafe {
        let (index, snap, staged_px) = ((*ctx).index, (*ctx).snap, (*ctx).staged_px);
        let res = sift_f2as_pg_pending_head(index, part_id, pd_head, snap, staged_px, err);
        finish_out(out, err, res.cast_const())
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_time_window(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { time_window_impl(c, e, w, out, err) };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_f2agg_entry_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cl: CF2TimeWin = CF2TimeWin::default();
        time_window_impl(c, e, w, &mut cl, err);
        let ok = !err_failed(err) && sift_f2_entry_meets_time(e.cast(), &cl);
        finish_out(out, err, ok)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_part_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    w: *const CF2TimeWin,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cl: CF2TimeWin = CF2TimeWin::default();
        time_window_impl(c, e, w, &mut cl, err);
        let ok = !err_failed(err) && sift_f2_part_meets_time(d.cast(), &cl);
        finish_out(out, err, ok)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_part_open(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = c.cast::<CF2AggCtx>();

    unsafe {
        let res = (|| -> *mut c_void {
            let cx = sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 agg part".as_ptr(), err);
            if err_failed(err) || cx.is_null() {
                return ptr::null_mut();
            }
            let old = sift_r3_pg_mcxt_switch(cx);
            let p = host_alloc_in(cx, size_of::<CF2AggPart>(), 8, true);
            let agg_part = p.cast::<CF2AggPart>();
            let index = (*ctx).index;
            let plan = (*ctx).plan;
            let pin = sift_f2as_pg_pin_open(index, d, (*e).part_id as u32, false, false, err);
            if err_failed(err) || pin.is_null() {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }
            (*agg_part).cx = cx;
            (*agg_part).e = e;
            (*agg_part).d = d;
            (*agg_part).px = px;
            sift_f2as_pg_f2agg_pin_attach(pin, p.cast(), cx, &mut *err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }
            let (part, dir) = ((*pin).part, (*pin).gdir);
            let ngranules = (*part).hdr.ngranules;
            let tv = sift_f2as_pg_cd_view_tail(plan.cast(), e);
            let mver = (*plan).manifest_version;
            let xc = (&raw mut (*ctx).xc).cast();
            let cd = sift_f2as_pg_cdi_snapshot_map(index, e, tv, mver, part, xc, err);
            sift_r3_pg_mcxt_switch(old);
            return_on_error!(err, ptr::null_mut());
            let untrusted = (*ctx).vm_untrusted || dvd_part_takes(&*d);
            (*agg_part).part = part.cast();
            (*agg_part).dir = dir.cast();
            (*agg_part).cd = cd;
            (*agg_part).ngranules = ngranules;
            (*ctx).vm_untrusted = untrusted;
            p.cast()
        })();
        finish_out(out, err, res)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_part_close(
    p: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !p.is_null() {
            let cx = (*p.cast::<CF2AggPart>()).cx;
            sift_host_pg_mcxt_delete(cx, err);
        }
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule_begin(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    st: *mut CF2AggGranState,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granule_begin_impl(c, p, g, &mut *st, err) };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule_tids_rows(
    c: *mut c_void,
    st: *mut CF2AggGranState,
    rows: *const u16,
    nrows: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granule_tids_rows_impl(c, &mut *st, rows, nrows, err) };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule_views_rows(
    c: *mut c_void,
    st: *mut CF2AggGranState,
    leaves: *const c_int,
    nleaves: c_int,
    rows: *const u16,
    nrows: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        granule_views_rows_impl(
            c,
            &mut *st,
            opt_slice(leaves, nleaves as usize),
            nleaves,
            rows,
            nrows,
            err,
        )
    };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    leaves: *const c_int,
    nleaves: c_int,
    out: *mut CF2AggGran,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut st: CF2AggGranState = FromZeros::new_zeroed();
        granule_begin_impl(c, p, g, &mut st, err);
        if !err_failed(err) {
            granule_tids_rows_impl(c, &mut st, ptr::null(), 0, err);
        }
        if !err_failed(err) {
            granule_views_rows_impl(
                c,
                &mut st,
                opt_slice(leaves, nleaves as usize),
                nleaves,
                ptr::null(),
                0,
                err,
            );
        }
        if !err_failed(err) {
            *out = st.gran;
        }
        err_status(err)
    }
}
