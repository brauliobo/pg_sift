//! Rust-migrated `agg/read.c` (`f2agg_*`) cutover, eliminating `f2as_scan_hooks_ext.c`
//! and the `agg/read.c` hooks in `f2as_arms_hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::live_rows_mask;

use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftCell as CdCell;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
    CSiftRowBuf,
};
use crate::f2d_storage_ffi::granule_abi::CZone;
use crate::f2d_storage_ffi::prune_ffi::{
    CF2TimeWin, sift_f2_entry_meets_time, sift_f2_part_meets_time,
};
use crate::f2d_storage_ffi::pull_prune_ffi::{
    sift_f2_time_window_clean_flags, sift_rs_f2_time_window_clean,
};
use crate::f2d_storage_ffi::view_api::{
    sift_f2_decode_keyp, sift_f2_decode_payloads, sift_f2_decode_view,
};
use crate::f2e_f2agg_ffi::colstat::sift_agg_vis_part_settled;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::sink_ext_image::CSiftStrCell;
use crate::r3_f2_fm_ffi::col_delta_idx::sift_rs_cdi_walk_group;
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_patches_all,
};
use crate::r3_f2as_ffi::pg_leaf::{
    CF2AggGran, CF2AggGranState, CSiftTidIndexEntry, SIFT_COL_TID_IDX, cd_att_bit,
    cd_patch_iter_empty, cd_patch_next, cdi_gran_remaps, dvd_part_takes, key_row_present,
    pdel_may_hit, rd_off, sift_f2agg_mcxt_create, sift_f2as_pg_cd_view_tail,
    sift_f2as_pg_cdi_changes, sift_f2as_pg_cdi_patch_granule, sift_f2as_pg_cdi_remap_tids,
    sift_f2as_pg_cdi_snapshot_map, sift_f2as_pg_col_rel, sift_f2as_pg_dv_mask64,
    sift_f2as_pg_f2_rel, sift_f2as_pg_f2agg_pin_attach, sift_f2as_pg_gran_read,
    sift_f2as_pg_l0_slab_read, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open,
    sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_open,
    sift_f2as_pg_rel_close_pair, sift_f2as_pg_rel_open_pair, sift_f2as_pg_rowbuf_view,
    sift_f2as_pg_stage_plan_init, sift_f2as_pg_vet_begin, sift_f2as_pg_vet_end,
    sift_f2as_pg_vet_fetch, sift_f2as_pg_vet_mask, sift_f2as_pg_xid_cache_init,
    sift_r3_pg_mcxt_switch, wr_off,
};
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out, sift_host_pg_mcxt_delete};

const F2AGG_CTX_SIZE: usize = 1336;
const OFF_CTX_CX: usize = 0;
const OFF_CTX_INDEX: usize = 8;
const OFF_CTX_HEAP: usize = 16;
const OFF_CTX_F: usize = 24;
const OFF_CTX_SCHEMA: usize = 32;
const OFF_CTX_REL: usize = 40;
const OFF_CTX_PLAN: usize = 48;
const OFF_CTX_SNAP: usize = 56;
const OFF_CTX_STAGED_PX: usize = 64;
const OFF_CTX_VET: usize = 72;
const OFF_CTX_STATS: usize = 152;
const OFF_CTX_VM_UNTRUSTED: usize = 784;
const OFF_CTX_DIRTY_ROWS: usize = 792;
const OFF_CTX_XC: usize = 800;

const F2AGG_PART_SIZE: usize = 128;
const OFF_PART_CX: usize = 0;
const OFF_PART_E: usize = 8;
const OFF_PART_D: usize = 16;
const OFF_PART_PIN: usize = 24;
const OFF_PART_PART: usize = 88;
const OFF_PART_DIR: usize = 96;
const OFF_PART_PX: usize = 104;
const OFF_PART_CD: usize = 112;
const OFF_PART_NGRANULES: usize = 120;

use sift_abi::format::SIFT_ZONE_NONE;
const SIFT_CDCOL_GROUP_REPLACE: u8 = 1 << 5;

struct GrpLeavesCtx {
    parent: *const i16,
    ncols: c_int,
    seen: *mut bool,
}

unsafe extern "C" fn grp_leaves_cb(
    leaf_idx: u16,
    _kind: u32,
    _is_elem: bool,
    _elem_idx: u32,
    _elem_count: u32,
    _cell: *const CdCell,
    arg: *mut c_void,
) {
    let ctx = unsafe { &*(arg.cast::<GrpLeavesCtx>()) };
    let lf = c_int::from(leaf_idx);
    if lf >= 0 && lf < ctx.ncols {
        unsafe { *ctx.seen.add(lf as usize) = true };
        if !ctx.parent.is_null() {
            let pc = c_int::from(unsafe { *ctx.parent.add(lf as usize) });
            if pc >= 0 && pc < ctx.ncols {
                unsafe { *ctx.seen.add(pc as usize) = true };
            }
        }
    }
}

unsafe fn collect_gran_group_leaves(
    gm: *const CSiftColDeltaGranMap,
    parent: *const i16,
    ncols: c_int,
    out: &mut Vec<c_int>,
    err: *mut SiftErrBuf,
) {
    let nc = ncols.max(0) as usize;
    let mut seen = vec![false; nc];
    let mut it = cd_patch_iter_empty();
    unsafe { sift_col_delta_patches_all(&mut it, gm) };
    loop {
        let pt = unsafe { cd_patch_next(&mut it) };
        if pt.is_null() {
            break;
        }
        if (unsafe { (*pt).flags } & SIFT_CDCOL_GROUP_REPLACE) == 0 {
            continue;
        }
        let mut ctx = GrpLeavesCtx {
            parent,
            ncols,
            seen: seen.as_mut_ptr(),
        };
        let _ = unsafe {
            sift_rs_cdi_walk_group(pt, grp_leaves_cb, ptr::from_mut(&mut ctx).cast(), err)
        };
        if err_failed(err) {
            return;
        }
    }
    for (lf, &s) in seen.iter().enumerate() {
        if s {
            out.push(lf as c_int);
        }
    }
}

unsafe extern "C" {
    fn sift_f2e_pg_pdel_idx_has(px: *const c_void, tid: u64) -> bool;
}

/// Pure-Rust live-row bitmap builder (`read.c:live_rows`).
pub(crate) unsafe fn read_live_rows_impl(
    live: *mut u64,
    n: c_int,
    dead: *const u64,
    px: *const c_void,
    tid: *const u64,
    pend_hit: bool,
) {
    let nu = n.max(0) as usize;
    let words = nu.div_ceil(64);
    let out = unsafe { slice::from_raw_parts_mut(live, words) };
    let dead_s = if dead.is_null() {
        None
    } else {
        Some(unsafe { slice::from_raw_parts(dead, words) })
    };
    live_rows_mask(nu, dead_s, out);
    if pend_hit && !px.is_null() && !tid.is_null() {
        for r in 0..nu {
            if unsafe { sift_f2e_pg_pdel_idx_has(px, *tid.add(r)) } {
                out[r >> 6] &= !(1u64 << (r & 63));
            }
        }
    }
}

unsafe fn gran_tids(c: *mut c_void, st: &mut CF2AggGranState, err: *mut SiftErrBuf) {
    let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
    let tc = SIFT_COL_TID_IDX;
    unsafe { sift_f2as_pg_lazy_gran_load(index, &mut st.lg, &tc, 1, err) };
    if err_failed(err) {
        return;
    }
    let bytes = st.gran.n.max(1) as usize * size_of::<u64>();
    let tids = unsafe { host_alloc_in(ptr::null_mut(), bytes, 8, false) }.cast::<u64>();
    st.gran.tid = tids;
    unsafe {
        sift_f2as_pg_gran_read(
            st.v.as_ptr().cast(),
            0,
            0,
            tids.cast(),
            ptr::null_mut(),
            0,
            err,
        );
    }
    if !err_failed(err) && !st.gm.is_null() {
        unsafe { sift_f2as_pg_cdi_remap_tids(st.gm, tids, st.gran.n, err) };
    }
}

pub(crate) unsafe fn read_view_of(
    d: &SiftColDef,
    v: *const c_void,
    col: c_int,
    err: *mut SiftErrBuf,
) -> CColView {
    let mut cv: CColView = unsafe { core::mem::zeroed() };
    let n = unsafe { sift_f2as_pg_gran_read(v, col, 7, ptr::null_mut(), ptr::null_mut(), 0, err) };
    if err_failed(err) {
        return cv;
    }
    let nu = n.max(0) as usize;
    let nl = unsafe { host_alloc_in(ptr::null_mut(), nu.max(1), 1, false) }.cast::<bool>();
    let tg = unsafe { host_alloc_in(ptr::null_mut(), nu.max(1), 1, false) }.cast::<u8>();
    cv.kind = if d.store == SIFT_COLS_INT {
        SIFT_CELL_INT
    } else if d.store == SIFT_COLS_STR || d.store == SIFT_COLS_VAR {
        SIFT_CELL_STR
    } else {
        SIFT_CELL_F8
    };
    if cv.kind == SIFT_CELL_INT {
        let iv = unsafe { host_alloc_in(ptr::null_mut(), nu.max(1) * size_of::<i64>(), 8, false) }
            .cast::<i64>();
        unsafe { sift_f2as_pg_gran_read(v, col, 3, iv.cast(), nl.cast(), 0, err) };
        cv.i = iv;
    } else if cv.kind == SIFT_CELL_F8 {
        let fv = unsafe { host_alloc_in(ptr::null_mut(), nu.max(1) * size_of::<f64>(), 8, false) }
            .cast::<f64>();
        unsafe { sift_f2as_pg_gran_read(v, col, 4, fv.cast(), nl.cast(), 0, err) };
        cv.f = fv;
    } else {
        let sc = unsafe {
            host_alloc_in(
                ptr::null_mut(),
                nu.max(1) * size_of::<CSiftStrCell>(),
                8,
                false,
            )
        }
        .cast::<CSiftStrCell>();
        let sp = unsafe {
            host_alloc_in(
                ptr::null_mut(),
                nu.max(1) * size_of::<*const c_char>(),
                8,
                false,
            )
        }
        .cast::<*const c_char>();
        let sl = unsafe { host_alloc_in(ptr::null_mut(), nu.max(1) * size_of::<u32>(), 4, false) }
            .cast::<u32>();
        unsafe { sift_f2as_pg_gran_read(v, col, 5, sc.cast(), ptr::null_mut(), 0, err) };
        if !err_failed(err) {
            for r in 0..nu {
                let cell = unsafe { *sc.add(r) };
                unsafe {
                    *sp.add(r) = cell.p;
                    *sl.add(r) = cell.len;
                    *nl.add(r) = cell.isnull;
                }
            }
        }
        cv.s = sp;
        cv.slen = sl;
    }
    if err_failed(err) {
        return cv;
    }
    unsafe { sift_f2as_pg_gran_read(v, col, 2, tg.cast(), ptr::null_mut(), 0, err) };
    if err_failed(err) {
        return cv;
    }
    cv.isnull = nl;
    cv.tag = tg;
    let has_path = !d.path.is_null() && unsafe { *d.path != 0 };
    if d.col_type == SIFT_COLT_NUMERIC || has_path {
        unsafe { sift_f2_decode_payloads(v, col, &mut cv) };
    }
    cv
}

unsafe fn time_window_impl(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
    err: *mut SiftErrBuf,
) {
    let plan = unsafe { rd_off::<*const c_void>(c, OFF_CTX_PLAN) };
    let tv = unsafe { sift_f2as_pg_cd_view_tail(plan, e) };
    if tv.is_null() {
        let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
        let _ = unsafe { sift_rs_f2_time_window_clean(index, e.cast(), w, out, err) };
    } else {
        let flags = if unsafe { (*tv).has_col_delta } {
            unsafe { (*tv).col_delta[0] as u16 }
        } else {
            0
        };
        unsafe { *out = sift_f2_time_window_clean_flags(flags, w) };
    }
}

unsafe fn granule_begin_impl(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    st: &mut CF2AggGranState,
    err: *mut SiftErrBuf,
) {
    let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
    let snap = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_SNAP) };
    let schema = unsafe { &*rd_off::<*const CSiftColSchema>(c, OFF_CTX_SCHEMA) };
    let d = unsafe { &*rd_off::<*const CSiftPartDesc>(p, OFF_PART_D) };
    let pin = unsafe { rd_off::<*mut CSiftF2PartPin>(p, OFF_PART_PIN) };
    let part = unsafe { rd_off::<*const CSiftPart>(p, OFF_PART_PART) };
    let px = unsafe { rd_off::<*const c_void>(p, OFF_PART_PX) };
    let cd = unsafe { rd_off::<*mut CSiftColDeltaPartMap>(p, OFF_PART_CD) };
    let dg = if d.dv_blk != u32::MAX {
        let r = unsafe { sift_f2as_pg_pin_aux(index, pin, 1, g, err) };
        if err_failed(err) {
            return;
        }
        r
    } else {
        ptr::null()
    };
    let gm = unsafe { sift_f2as_pg_cdi_changes(cd, g) };
    let pend_hit = if !px.is_null() {
        if unsafe { cdi_gran_remaps(gm) } {
            true
        } else {
            let tix =
                unsafe { sift_f2as_pg_pin_aux(index, pin, 2, 0, err) }.cast::<CSiftTidIndexEntry>();
            if err_failed(err) {
                return;
            }
            !tix.is_null() && unsafe { pdel_may_hit(px, tix.add(g as usize)) }
        }
    } else {
        false
    };
    st.p = p;
    st.g = g;
    st.gm = gm;
    unsafe {
        sift_f2as_pg_lazy_gran_open(
            index,
            part,
            g,
            ptr::null(),
            &mut st.lg,
            st.v.as_mut_ptr().cast(),
            err,
        );
    }
    if err_failed(err) {
        return;
    }
    let nrows = c_int::from(st.lg.gd.nrows);
    st.gran.n = nrows;
    st.gran.views = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (schema.ncols.max(1) as usize) * size_of::<CColView>(),
            8,
            true,
        )
    }
    .cast::<CColView>();
    st.gran.tid = ptr::null_mut();
    if pend_hit || !gm.is_null() {
        unsafe { gran_tids(c, st, err) };
        if err_failed(err) {
            return;
        }
    }
    let mut dead = [0u64; SIFT_DV_MASK_WORDS];
    let any_dead =
        !dg.is_null() && unsafe { sift_f2as_pg_dv_mask64(dg, snap, dead.as_mut_ptr(), err) } > 0;
    if err_failed(err) {
        return;
    }
    if any_dead {
        let cur = unsafe { rd_off::<u64>(c, OFF_CTX_DIRTY_ROWS) };
        unsafe { wr_off(c, OFF_CTX_DIRTY_ROWS, cur + (nrows.max(0) as u64)) };
    }
    let words = (nrows.max(0) as usize).div_ceil(64).max(1);
    st.gran.live =
        unsafe { host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false) }.cast::<u64>();
    unsafe {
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
    if !st.gran.tid.is_null() {
        return;
    }
    if !rows.is_null() && nrows > 0 && st.gm.is_null() {
        let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
        let tc = SIFT_COL_TID_IDX;
        unsafe { sift_f2as_pg_lazy_gran_load(index, &mut st.lg, &tc, 1, err) };
        if err_failed(err) {
            return;
        }
        let n = st.gran.n.max(1) as usize;
        let tids =
            unsafe { host_alloc_in(ptr::null_mut(), n * size_of::<u64>(), 8, true) }.cast::<u64>();
        st.gran.tid = tids;
        let head = c_int::from(unsafe { *rows.add((nrows - 1) as usize) }) + 1;
        unsafe {
            sift_f2as_pg_gran_read(
                st.v.as_ptr().cast(),
                0,
                1,
                tids.cast(),
                ptr::null_mut(),
                head,
                err,
            );
        }
    } else {
        unsafe { gran_tids(c, st, err) };
    }
}

unsafe fn granule_views_rows_impl(
    c: *mut c_void,
    st: &mut CF2AggGranState,
    leaves_in: *const c_int,
    nleaves_in: c_int,
    rows: *const u16,
    nrows: c_int,
    err: *mut SiftErrBuf,
) {
    if nleaves_in <= 0 {
        return;
    }
    let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
    let f = unsafe { &*rd_off::<*const CSiftF2Rel>(c, OFF_CTX_F) };
    let schema = unsafe { &*rd_off::<*const CSiftColSchema>(c, OFF_CTX_SCHEMA) };
    let mut leaves_vec: Vec<c_int> =
        unsafe { slice::from_raw_parts(leaves_in, nleaves_in as usize) }.to_vec();
    if !st.gm.is_null() {
        unsafe { collect_gran_group_leaves(st.gm, f.parent, schema.ncols, &mut leaves_vec, err) };
        if err_failed(err) {
            return;
        }
    }
    let mut chunks = Vec::with_capacity(leaves_vec.len() * 2);
    for &lf in &leaves_vec {
        let lfu = lf as usize;
        let pc = if !f.parent.is_null() {
            c_int::from(unsafe { *f.parent.add(lfu) })
        } else {
            -1
        };
        let lv = unsafe { &*st.gran.views.add(lfu) };
        if lv.isnull.is_null() && lv.keyp.is_null() {
            chunks.push(lf + 1);
        }
        if !st.gm.is_null() && pc >= 0 {
            let pv = unsafe { &*st.gran.views.add(pc as usize) };
            if pv.isnull.is_null() && pv.keyp.is_null() {
                chunks.push(pc + 1);
            }
        }
    }
    if !chunks.is_empty() {
        unsafe {
            sift_f2as_pg_lazy_gran_load(
                index,
                &mut st.lg,
                chunks.as_ptr(),
                chunks.len() as c_int,
                err,
            );
        }
        if err_failed(err) {
            return;
        }
    }
    let cols = schema.cols.cast::<SiftColDef>();
    for &lf in &leaves_vec {
        let lfu = lf as usize;
        let pc = if !f.parent.is_null() {
            c_int::from(unsafe { *f.parent.add(lfu) })
        } else {
            -1
        };
        if !st.gm.is_null() && pc >= 0 {
            let pv = unsafe { &mut *st.gran.views.add(pc as usize) };
            if pv.isnull.is_null() && pv.keyp.is_null() {
                *pv =
                    unsafe { read_view_of(&*cols.add(pc as usize), st.v.as_ptr().cast(), pc, err) };
                if err_failed(err) {
                    return;
                }
            }
        }
        let lv = unsafe { &mut *st.gran.views.add(lfu) };
        if !lv.isnull.is_null() || !lv.keyp.is_null() {
            continue;
        }
        if !f.key_leaf.is_null() && unsafe { *f.key_leaf.add(lfu) } {
            lv.keyp = unsafe { sift_f2_decode_keyp(st.v.as_ptr().cast(), lf, st.gran.n) };
        } else if rows.is_null() {
            *lv = unsafe { read_view_of(&*cols.add(lfu), st.v.as_ptr().cast(), lf, err) };
            if err_failed(err) {
                return;
            }
        } else {
            *lv = unsafe {
                sift_f2_decode_view(
                    cols.add(lfu).cast(),
                    st.v.as_ptr().cast(),
                    lf,
                    st.gran.n,
                    false,
                    rows,
                    nrows,
                )
            };
        }
    }
    if !st.gm.is_null() {
        unsafe {
            sift_f2as_pg_cdi_patch_granule(
                st.gm,
                schema.ncols,
                f.parent,
                st.gran.views,
                st.gran.tid,
                st.gran.n,
                ptr::null_mut(),
                err,
            );
        }
    }
}

/// # Safety
/// `cx`, `snap`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_begin(
    cx: *mut HostMemCtx,
    snap: *mut c_void,
    indexoid: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> *mut c_void {
        let old = unsafe { sift_r3_pg_mcxt_switch(cx) };
        let res_ptr = (|| -> *mut c_void {
            let c = unsafe { host_alloc_in(cx, F2AGG_CTX_SIZE, 8, true) };
            let (mut idx, mut heap) = (ptr::null_mut(), ptr::null_mut());
            unsafe { sift_f2as_pg_rel_open_pair(indexoid, &mut idx, &mut heap, err) };
            if err_failed(err) {
                return ptr::null_mut();
            }
            let f = unsafe { sift_f2as_pg_f2_rel(idx, err) };
            if err_failed(err) {
                return ptr::null_mut();
            }
            let rel = unsafe { sift_f2as_pg_col_rel(idx, true, cx, err) };
            if err_failed(err) {
                return ptr::null_mut();
            }
            let schema = unsafe { rd_off::<*const CSiftColSchema>(rel, 8) };
            let (mut staged_px, mut plan) = (ptr::null(), ptr::null());
            unsafe { sift_f2as_pg_stage_plan_init(idx, snap, cx, &mut staged_px, &mut plan, err) };
            if err_failed(err) {
                return ptr::null_mut();
            }
            unsafe {
                wr_off(c, OFF_CTX_CX, cx);
                wr_off(c, OFF_CTX_INDEX, idx);
                wr_off(c, OFF_CTX_HEAP, heap);
                wr_off(c, OFF_CTX_F, f);
                wr_off(c, OFF_CTX_SCHEMA, schema);
                wr_off(c, OFF_CTX_REL, rel);
                wr_off(c, OFF_CTX_PLAN, plan);
                wr_off(c, OFF_CTX_SNAP, snap);
                wr_off(c, OFF_CTX_STAGED_PX, staged_px);
                sift_f2as_pg_xid_cache_init(c.cast::<u8>().add(OFF_CTX_XC).cast(), snap);
                sift_f2as_pg_vet_begin(
                    c.cast::<u8>().add(OFF_CTX_VET).cast(),
                    heap,
                    snap,
                    c.cast::<u8>().add(OFF_CTX_STATS).cast(),
                    c,
                    err,
                );
            }
            if err_failed(err) { ptr::null_mut() } else { c }
        })();
        unsafe { sift_r3_pg_mcxt_switch(old) };
        res_ptr
    })();
    unsafe { finish_out(out, err, res) }
}

/// # Safety
/// `c`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_end(c: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let dirty = unsafe { rd_off::<u64>(c, OFF_CTX_DIRTY_ROWS) };
    let idx = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
    let heap = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_HEAP) };
    unsafe {
        sift_f2as_pg_vet_end(c.cast::<u8>().add(OFF_CTX_VET).cast(), err);
        if !err_failed(err) {
            sift_f2as_pg_rel_close_pair(idx, heap, dirty, err);
        }
    }
    err_status(err)
}

/// # Safety
/// `c`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_pending(
    c: *mut c_void,
    part_id: u64,
    pd_head: u32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
    let snap = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_SNAP) };
    let staged_px = unsafe { rd_off::<*const c_void>(c, OFF_CTX_STAGED_PX) };
    let res = unsafe { sift_f2as_pg_pending_head(index, part_id, pd_head, snap, staged_px, err) };
    unsafe { finish_out(out, err, res.cast_const()) }
}

/// # Safety
/// `c`, `e`, `w`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_time_window(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { time_window_impl(c, e, w, out, err) };
    err_status(err)
}

/// # Safety
/// `c`, `e`, `w`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_entry_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cl: CF2TimeWin = unsafe { core::mem::zeroed() };
    unsafe { time_window_impl(c, e, w, &mut cl, err) };
    let ok = !err_failed(err) && unsafe { sift_f2_entry_meets_time(e.cast(), &cl) };
    unsafe { finish_out(out, err, ok) }
}

/// # Safety
/// `c`, `e`, `d`, `w`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_part_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    w: *const CF2TimeWin,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cl: CF2TimeWin = unsafe { core::mem::zeroed() };
    unsafe { time_window_impl(c, e, w, &mut cl, err) };
    let ok = !err_failed(err) && unsafe { sift_f2_part_meets_time(d.cast(), &cl) };
    unsafe { finish_out(out, err, ok) }
}

/// # Safety
/// `c`, `e`, `d`, `px`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_part_open(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> *mut c_void {
        let cx =
            unsafe { sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 agg part".as_ptr(), err) };
        if err_failed(err) || cx.is_null() {
            return ptr::null_mut();
        }
        let old = unsafe { sift_r3_pg_mcxt_switch(cx) };
        let p = unsafe { host_alloc_in(cx, F2AGG_PART_SIZE, 8, true) };
        let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
        let plan = unsafe { rd_off::<*const c_void>(c, OFF_CTX_PLAN) };
        let pin =
            unsafe { sift_f2as_pg_pin_open(index, d, (*e).part_id as u32, false, false, err) };
        if err_failed(err) || pin.is_null() {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return ptr::null_mut();
        }
        unsafe {
            wr_off(p, OFF_PART_CX, cx);
            wr_off(p, OFF_PART_E, e);
            wr_off(p, OFF_PART_D, d);
            wr_off(p, OFF_PART_PX, px);
            sift_f2as_pg_f2agg_pin_attach(pin, p, cx, err);
        }
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return ptr::null_mut();
        }
        let part = unsafe { (*pin).part };
        let dir = unsafe { (*pin).gdir };
        let ngranules = unsafe { (*part).hdr.ngranules };
        let tv = unsafe { sift_f2as_pg_cd_view_tail(plan, e) };
        let mver = unsafe { rd_off::<u64>(plan, crate::r3_f2as_ffi::pg_leaf::OFF_PLAN_MVER) };
        let xc = unsafe { c.cast::<u8>().add(OFF_CTX_XC).cast::<c_void>() };
        let cd = unsafe { sift_f2as_pg_cdi_snapshot_map(index, e, tv, mver, part, xc, err) };
        unsafe { sift_r3_pg_mcxt_switch(old) };
        if err_failed(err) {
            return ptr::null_mut();
        }
        let untrusted =
            unsafe { rd_off::<bool>(c, OFF_CTX_VM_UNTRUSTED) } || dvd_part_takes(unsafe { &*d });
        unsafe {
            wr_off(p, OFF_PART_PART, part);
            wr_off(p, OFF_PART_DIR, dir);
            wr_off(p, OFF_PART_CD, cd);
            wr_off(p, OFF_PART_NGRANULES, ngranules);
            wr_off(c, OFF_CTX_VM_UNTRUSTED, untrusted);
        }
        p
    })();
    unsafe { finish_out(out, err, res) }
}

/// # Safety
/// `p`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_part_close(
    p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !p.is_null() {
        let cx = unsafe { rd_off::<*mut HostMemCtx>(p, OFF_PART_CX) };
        unsafe { sift_host_pg_mcxt_delete(cx, err) };
    }
    err_status(err)
}

/// # Safety
/// `c`, `p`, `st`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_granule_begin(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    st: *mut CF2AggGranState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granule_begin_impl(c, p, g, &mut *st, err) };
    err_status(err)
}

/// # Safety
/// `c`, `st`, `rows`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_granule_tids_rows(
    c: *mut c_void,
    st: *mut CF2AggGranState,
    rows: *const u16,
    nrows: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granule_tids_rows_impl(c, &mut *st, rows, nrows, err) };
    err_status(err)
}

/// # Safety
/// `c`, `st`, `leaves`, `rows`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_granule_views_rows(
    c: *mut c_void,
    st: *mut CF2AggGranState,
    leaves: *const c_int,
    nleaves: c_int,
    rows: *const u16,
    nrows: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granule_views_rows_impl(c, &mut *st, leaves, nleaves, rows, nrows, err) };
    err_status(err)
}

/// # Safety
/// `c`, `p`, `leaves`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_granule(
    c: *mut c_void,
    p: *const c_void,
    g: u32,
    leaves: *const c_int,
    nleaves: c_int,
    out: *mut CF2AggGran,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut st: CF2AggGranState = unsafe { core::mem::zeroed() };
    unsafe { granule_begin_impl(c, p, g, &mut st, err) };
    if !err_failed(err) {
        unsafe { granule_tids_rows_impl(c, &mut st, ptr::null(), 0, err) };
    }
    if !err_failed(err) {
        unsafe { granule_views_rows_impl(c, &mut st, leaves, nleaves, ptr::null(), 0, err) };
    }
    if !err_failed(err) {
        unsafe { *out = st.gran };
    }
    err_status(err)
}
