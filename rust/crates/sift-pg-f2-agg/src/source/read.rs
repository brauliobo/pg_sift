use crate::common::{
    call_eb, finish_out, host_alloc_in, result_to_status, sift_f2e_pg_pdel_idx_has,
    sift_host_pg_mcxt_delete,
};
use crate::consts::SIFT_CDCOL_GROUP_REPLACE;
use crate::leaf::pg::{
    CF2AggGran, CF2AggGranState, CSiftTidIndexEntry, SIFT_COL_TID_IDX, cd_patch_iter_empty,
    cd_patch_next, cdi_gran_remaps, dvd_part_takes, pdel_may_hit, sift_f2agg_mcxt_create,
    sift_f2as_pg_cd_view_tail, sift_f2as_pg_cdi_changes, sift_f2as_pg_cdi_patch_granule,
    sift_f2as_pg_cdi_remap_tids, sift_f2as_pg_cdi_snapshot_map, sift_f2as_pg_col_rel,
    sift_f2as_pg_dv_mask64, sift_f2as_pg_f2_rel, sift_f2as_pg_f2agg_pin_attach,
    sift_f2as_pg_gran_read, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open,
    sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_open,
    sift_f2as_pg_rel_close_pair, sift_f2as_pg_rel_open_pair, sift_f2as_pg_stage_plan_init,
    sift_f2as_pg_vet_begin, sift_f2as_pg_vet_end, sift_f2as_pg_xid_cache_init,
};
use crate::scan::batch::bridge::{CF2AggCtx, CF2AggPart};
use crate::sink::image::CSiftStrCell;
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::live_rows_mask;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
    parents: &[i16],
    ncols: c_int,
    out: &mut Vec<c_int>,
) -> Result<(), SiftError> {
    unsafe {
        let mut seen = vec![false; ncols.max(0) as usize];
        let mut it = cd_patch_iter_empty();
        sift_col_delta_patches_all(&mut it, gm);
        loop {
            let pt = cd_patch_next(&mut it);
            if pt.is_null() {
                break;
            }
            let ptr = &*pt;
            if (ptr.flags & SIFT_CDCOL_GROUP_REPLACE) == 0 {
                continue;
            }
            let mut ctx = GrpLeavesCtx {
                parents,
                seen: &mut seen,
            };
            sift_rs_cdi_walk_group(ptr, grp_leaves_cb, ptr::from_mut(&mut ctx).cast())?;
        }
        for (lf, &s) in seen.iter().enumerate() {
            if s {
                out.push(lf as i32);
            }
        }
        Ok(())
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
        let out = crate::guard::opt_slice_mut(live, words);
        let dead_s = if dead.is_null() {
            None
        } else {
            Some(sift_pg_base::guard::opt_slice(dead, words))
        };
        live_rows_mask(nu, dead_s, out);
        if pend_hit && !px.is_null() && !tid.is_null() {
            for (r, &t) in opt_slice(tid, nu).iter().enumerate() {
                if sift_f2e_pg_pdel_idx_has(px, t) {
                    out[r >> 6] &= !(1u64 << (r & 63));
                }
            }
        }
    }
}
unsafe fn gran_tids(ctx: &CF2AggCtx, st: &mut CF2AggGranState) -> Result<(), SiftError> {
    unsafe {
        let tc = SIFT_COL_TID_IDX;
        call_eb(|eb| sift_f2as_pg_lazy_gran_load(ctx.index, &mut st.lg, &tc, 1, eb))?;
        let bytes = st.gran.n.max(1) as usize * size_of::<u64>();
        let tids = host_alloc_in(ptr::null_mut(), bytes, 8, false).cast::<u64>();
        st.gran.tid = tids;
        call_eb(|eb| {
            sift_f2as_pg_gran_read(
                st.v.as_ptr().cast(),
                0,
                0,
                tids.cast(),
                ptr::null_mut(),
                0,
                eb,
            );
        })?;
        if !st.gm.is_null() {
            call_eb(|eb| sift_f2as_pg_cdi_remap_tids(st.gm, tids, st.gran.n, eb))?;
        }
        Ok(())
    }
}
unsafe fn read_view_of(
    d: &SiftColDef,
    v: *const c_void,
    col: c_int,
) -> Result<CColView, SiftError> {
    unsafe {
        let mut cv: CColView = FromZeros::new_zeroed();
        let n = call_eb(|eb| {
            sift_f2as_pg_gran_read(v, col, 7, ptr::null_mut(), ptr::null_mut(), 0, eb)
        })?;
        let nu = n.max(0) as usize;
        let alloc_n = |sz: usize, align: usize| {
            host_alloc_in(ptr::null_mut(), nu.max(1) * sz, align, false)
        };
        let nl = alloc_n(1, 1).cast::<bool>();
        let tg = alloc_n(1, 1).cast::<u8>();
        cv.kind = if d.store == SIFT_COLS_INT {
            SIFT_CELL_INT
        } else if d.store == SIFT_COLS_STR || d.store == SIFT_COLS_VAR {
            SIFT_CELL_STR
        } else {
            SIFT_CELL_F8
        };
        if cv.kind == SIFT_CELL_INT {
            let iv = alloc_n(size_of::<i64>(), 8).cast::<i64>();
            call_eb(|eb| sift_f2as_pg_gran_read(v, col, 3, iv.cast(), nl.cast(), 0, eb))?;
            cv.i = iv;
        } else if cv.kind == SIFT_CELL_F8 {
            let fv = alloc_n(size_of::<f64>(), 8).cast::<f64>();
            call_eb(|eb| sift_f2as_pg_gran_read(v, col, 4, fv.cast(), nl.cast(), 0, eb))?;
            cv.f = fv;
        } else {
            let sc = alloc_n(size_of::<CSiftStrCell>(), 8).cast::<CSiftStrCell>();
            let sp = alloc_n(size_of::<*const c_char>(), 8).cast::<*const c_char>();
            let sl = alloc_n(size_of::<u32>(), 4).cast::<u32>();
            call_eb(|eb| sift_f2as_pg_gran_read(v, col, 5, sc.cast(), ptr::null_mut(), 0, eb))?;
            let (sp_sl, sl_sl, nl_sl) = (
                opt_slice_mut(sp, nu),
                opt_slice_mut(sl, nu),
                opt_slice_mut(nl, nu),
            );
            for (r, &cell) in opt_slice(sc, nu).iter().enumerate() {
                sp_sl[r] = cell.p;
                sl_sl[r] = cell.len;
                nl_sl[r] = cell.isnull;
            }
            cv.s = sp;
            cv.slen = sl;
        }
        call_eb(|eb| sift_f2as_pg_gran_read(v, col, 2, tg.cast(), ptr::null_mut(), 0, eb))?;
        cv.isnull = nl;
        cv.tag = tg;
        let has_path = !d.path.is_null() && *d.path != 0;
        if d.col_type == SIFT_COLT_NUMERIC || has_path {
            sift_f2_decode_payloads(v.cast(), col, &mut cv);
        }
        Ok(cv)
    }
}
unsafe fn time_window_impl(
    ctx: &CF2AggCtx,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
) -> Result<(), SiftError> {
    unsafe {
        let tv = sift_f2as_pg_cd_view_tail(ctx.plan.cast(), e);
        if tv.is_null() {
            sift_rs_f2_time_window_clean(ctx.index, e.cast(), w, out)
        } else {
            let tvr = &*tv;
            let flags = if tvr.has_col_delta {
                tvr.col_delta.flags
            } else {
                0
            };
            *out = sift_f2_time_window_clean_flags(flags, w);
            Ok(())
        }
    }
}
unsafe fn granule_begin_impl(
    ctx: &mut CF2AggCtx,
    p: *const c_void,
    g: u32,
    st: &mut CF2AggGranState,
) -> Result<(), SiftError> {
    unsafe {
        let agg_part = &*p.cast::<CF2AggPart>();
        let schema = &*ctx.schema.cast::<CSiftColSchema>();
        let d = &*agg_part.d;
        let part = agg_part.part.cast::<CSiftPart>();
        let dg = if d.dv_blk != u32::MAX {
            call_eb(|eb| sift_f2as_pg_pin_aux(ctx.index, agg_part.pin, 1, g, eb))?
        } else {
            ptr::null()
        };
        let gm = sift_f2as_pg_cdi_changes(agg_part.cd, g);
        let pend_hit = if !agg_part.px.is_null() {
            if cdi_gran_remaps(gm) {
                true
            } else {
                let tix = call_eb(|eb| sift_f2as_pg_pin_aux(ctx.index, agg_part.pin, 2, 0, eb))?
                    .cast::<CSiftTidIndexEntry>();
                !tix.is_null() && pdel_may_hit(agg_part.px, tix.add(g as usize))
            }
        } else {
            false
        };
        st.p = p;
        st.g = g;
        st.gm = gm;
        call_eb(|eb| {
            sift_f2as_pg_lazy_gran_open(
                ctx.index,
                part,
                g,
                ptr::null(),
                &mut st.lg,
                st.v.as_mut_ptr().cast(),
                eb,
            );
        })?;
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
            gran_tids(ctx, st)?;
        }
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let any_dead = !dg.is_null()
            && call_eb(|eb| sift_f2as_pg_dv_mask64(dg, ctx.snap, dead.as_mut_ptr(), eb))? > 0;
        if any_dead {
            ctx.dirty_rows += nrows.max(0) as u64;
        }
        let words = (nrows.max(0) as usize).div_ceil(64).max(1);
        st.gran.live =
            host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false).cast::<u64>();
        read_live_rows_impl(
            st.gran.live,
            nrows,
            if any_dead { dead.as_ptr() } else { ptr::null() },
            agg_part.px,
            st.gran.tid,
            pend_hit,
        );
        Ok(())
    }
}
unsafe fn granule_tids_rows_impl(
    ctx: &CF2AggCtx,
    st: &mut CF2AggGranState,
    rows: *const u16,
    nrows: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if !st.gran.tid.is_null() {
            return Ok(());
        }
        if !rows.is_null() && nrows > 0 && st.gm.is_null() {
            let tc = SIFT_COL_TID_IDX;
            call_eb(|eb| sift_f2as_pg_lazy_gran_load(ctx.index, &mut st.lg, &tc, 1, eb))?;
            let n = st.gran.n.max(1) as usize;
            let tids = host_alloc_in(ptr::null_mut(), n * size_of::<u64>(), 8, true).cast::<u64>();
            st.gran.tid = tids;
            let last = (nrows - 1) as usize;
            let head = c_int::from(opt_slice(rows, last + 1)[last]) + 1;
            call_eb(|eb| {
                sift_f2as_pg_gran_read(
                    st.v.as_ptr().cast(),
                    0,
                    1,
                    tids.cast(),
                    ptr::null_mut(),
                    head,
                    eb,
                );
            })?;
            Ok(())
        } else {
            gran_tids(ctx, st)
        }
    }
}
unsafe fn granule_views_rows_impl(
    ctx: &CF2AggCtx,
    st: &mut CF2AggGranState,
    leaves_in: &[c_int],
    nleaves_in: c_int,
    rows: *const u16,
    nrows: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if nleaves_in <= 0 {
            return Ok(());
        }
        let f = &*ctx.f;
        let schema = &*ctx.schema.cast::<CSiftColSchema>();
        let mut leaves_vec: Vec<c_int> = leaves_in.to_vec();
        if !st.gm.is_null() {
            collect_gran_group_leaves(
                st.gm,
                opt_slice(f.parent, schema.ncols.max(0) as usize),
                schema.ncols,
                &mut leaves_vec,
            )?;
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
            call_eb(|eb| {
                sift_f2as_pg_lazy_gran_load(
                    ctx.index,
                    &mut st.lg,
                    chunks.as_ptr(),
                    chunks.len() as i32,
                    eb,
                );
            })?;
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
                let pcu = pc as usize;
                let pv = &mut opt_slice_mut(st.gran.views, pcu + 1)[pcu];
                if pv.isnull.is_null() && pv.keyp.is_null() {
                    *pv = read_view_of(&opt_slice(cols, pcu + 1)[pcu], st.v.as_ptr().cast(), pc)?;
                }
            }
            let lv = &mut opt_slice_mut(st.gran.views, lfu + 1)[lfu];
            if !lv.isnull.is_null() || !lv.keyp.is_null() {
                continue;
            }
            if !f.key_leaf.is_null() && opt_slice(f.key_leaf, lfu + 1)[lfu] {
                lv.keyp = sift_f2_decode_keyp(st.v.as_ptr().cast(), lf, st.gran.n);
            } else if rows.is_null() {
                *lv = read_view_of(&opt_slice(cols, lfu + 1)[lfu], st.v.as_ptr().cast(), lf)?;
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
            call_eb(|eb| {
                sift_f2as_pg_cdi_patch_granule(
                    st.gm,
                    schema.ncols,
                    f.parent,
                    st.gran.views,
                    st.gran.tid,
                    st.gran.n,
                    ptr::null_mut(),
                    &mut *eb,
                );
            })?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_begin(
    cx: *mut HostMemCtx,
    snap: *mut sift_abi::HostSnap,
    indexoid: u32,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let res = (|| -> Result<*mut c_void, SiftError> {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let c = host_alloc_in(cx, size_of::<CF2AggCtx>(), 8, true);
            let agg_ctx = &mut *c.cast::<CF2AggCtx>();
            let (mut idx, mut heap) = (ptr::null_mut(), ptr::null_mut());
            call_eb(|eb| sift_f2as_pg_rel_open_pair(indexoid, &mut idx, &mut heap, &mut *eb))?;
            let f = call_eb(|eb| sift_f2as_pg_f2_rel(idx, eb))?;
            let rel = call_eb(|eb| sift_f2as_pg_col_rel(idx, true, cx, eb))?;
            let schema = (*rel.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>())
                .schema
                .cast::<CSiftColSchema>();
            let (mut staged_px, mut plan) = (ptr::null(), ptr::null());
            call_eb(|eb| {
                sift_f2as_pg_stage_plan_init(idx, snap, cx, &mut staged_px, &mut plan, eb)
            })?;
            agg_ctx.cx = cx;
            agg_ctx.index = idx;
            agg_ctx.heap = heap;
            agg_ctx.f = f;
            agg_ctx.schema = schema.cast();
            agg_ctx.rel = rel.cast();
            agg_ctx.plan = plan.cast();
            agg_ctx.snap = snap;
            agg_ctx.staged_px = staged_px;
            sift_f2as_pg_xid_cache_init((&raw mut agg_ctx.xc).cast(), snap);
            call_eb(|eb| {
                sift_f2as_pg_vet_begin(
                    (&raw mut agg_ctx.vet).cast(),
                    heap,
                    snap,
                    (&raw mut agg_ctx.stats).cast(),
                    c.cast(),
                    &mut *eb,
                );
            })?;
            Ok(c.cast())
        })();
        match res {
            Ok(p) => *out = p,
            Err(e) => {
                let _ = result_to_status(err, Err(e));
            }
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_end(c: *mut c_void, err: &mut SiftErrBuf) {
    unsafe {
        let ctx = &mut *c.cast::<CF2AggCtx>();
        let (dirty, idx, heap) = (ctx.dirty_rows, ctx.index, ctx.heap);
        let res = call_eb(|eb| sift_f2as_pg_vet_end((&raw mut ctx.vet).cast(), eb))
            .and_then(|()| call_eb(|eb| sift_f2as_pg_rel_close_pair(idx, heap, dirty, eb)));
        let _ = result_to_status(err, res);
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_pending(
    c: *mut c_void,
    part_id: u64,
    pd_head: u32,
    out: &mut *const sift_abi::HostPendingIndex,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let ctx = &*c.cast::<CF2AggCtx>();
        let res =
            sift_f2as_pg_pending_head(ctx.index, part_id, pd_head, ctx.snap, ctx.staged_px, err);
        crate::common::write_out(out, err, res.cast_const())
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_time_window(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let _ = result_to_status(err, time_window_impl(&*c.cast::<CF2AggCtx>(), e, w, out));
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_entry_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: &mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut cl = CF2TimeWin::default();
        match time_window_impl(&*c.cast::<CF2AggCtx>(), e, w, &mut cl) {
            Ok(()) => *out = sift_f2_entry_meets_time(e.cast(), &cl),
            Err(e) => {
                let _ = result_to_status(err, Err(e));
            }
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_part_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    w: *const CF2TimeWin,
    out: &mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut cl = CF2TimeWin::default();
        match time_window_impl(&*c.cast::<CF2AggCtx>(), e, w, &mut cl) {
            Ok(()) => *out = sift_f2_part_meets_time(d.cast(), &cl),
            Err(e) => {
                let _ = result_to_status(err, Err(e));
            }
        }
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
    unsafe {
        let res = (|| -> Result<*mut c_void, SiftError> {
            let ctx = &mut *c.cast::<CF2AggCtx>();
            let cx = call_eb(|eb| {
                sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 agg part".as_ptr(), eb)
            })?;
            if cx.is_null() {
                return Ok(ptr::null_mut());
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let p = host_alloc_in(cx, size_of::<CF2AggPart>(), 8, true);
            let agg_part = &mut *p.cast::<CF2AggPart>();
            let pin = call_eb(|eb| {
                sift_f2as_pg_pin_open(ctx.index, d, (&*e).part_id as u32, false, false, eb)
            })?;
            if pin.is_null() {
                return Ok(ptr::null_mut());
            }
            agg_part.cx = cx;
            agg_part.e = e;
            agg_part.d = d;
            agg_part.px = px;
            call_eb(|eb| sift_f2as_pg_f2agg_pin_attach(pin, p.cast(), cx, &mut *eb))?;
            let pinr = &*pin;
            let (part, dir) = (pinr.part, pinr.gdir);
            let ngranules = (&*part).hdr.ngranules;
            let tv = sift_f2as_pg_cd_view_tail(ctx.plan.cast(), e);
            let mver = (&*ctx.plan).manifest_version;
            let xc = (&raw mut ctx.xc).cast();
            let cd =
                call_eb(|eb| sift_f2as_pg_cdi_snapshot_map(ctx.index, e, tv, mver, part, xc, eb))?;
            drop(_old_mcxt);
            ctx.vm_untrusted = ctx.vm_untrusted || dvd_part_takes(&*d);
            agg_part.part = part.cast();
            agg_part.dir = dir.cast();
            agg_part.cd = cd;
            agg_part.ngranules = ngranules;
            Ok(p.cast())
        })();
        match res {
            Ok(p) => finish_out(out, err, p),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_part_close(p: *mut c_void, err: &mut SiftErrBuf) {
    unsafe {
        if !p.is_null() {
            let cx = (*p.cast::<CF2AggPart>()).cx;
            sift_host_pg_mcxt_delete(cx, err);
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule_begin(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    st: *mut CF2AggGranState,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let _ = result_to_status(
            err,
            granule_begin_impl(&mut *c.cast::<CF2AggCtx>(), p, g, &mut *st),
        );
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule_tids_rows(
    c: *mut c_void,
    st: *mut CF2AggGranState,
    rows: *const u16,
    nrows: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let _ = result_to_status(
            err,
            granule_tids_rows_impl(&*c.cast::<CF2AggCtx>(), &mut *st, rows, nrows),
        );
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule_views_rows(
    c: *mut c_void,
    st: *mut CF2AggGranState,
    leaves: *const c_int,
    nleaves: c_int,
    rows: *const u16,
    nrows: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let _ = result_to_status(
            err,
            granule_views_rows_impl(
                &*c.cast::<CF2AggCtx>(),
                &mut *st,
                opt_slice(leaves, nleaves as usize),
                nleaves,
                rows,
                nrows,
            ),
        );
    }
}
pub(crate) unsafe fn sift_r3_rs_f2agg_granule(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    leaves: *const c_int,
    nleaves: c_int,
    out: *mut CF2AggGran,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let ctx = &mut *c.cast::<CF2AggCtx>();
            let mut st: CF2AggGranState = FromZeros::new_zeroed();
            granule_begin_impl(ctx, p, g, &mut st)?;
            granule_tids_rows_impl(ctx, &mut st, ptr::null(), 0)?;
            granule_views_rows_impl(
                ctx,
                &mut st,
                opt_slice(leaves, nleaves as usize),
                nleaves,
                ptr::null(),
                0,
            )?;
            *out = st.gran;
            Ok(())
        })();
        let _ = result_to_status(err, res);
    }
}
