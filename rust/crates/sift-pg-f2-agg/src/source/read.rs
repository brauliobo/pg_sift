//! Rust-migrated `agg/read.c` (`f2agg_*`) cutover, eliminating `f2as_scan_hooks_ext.c`
//! and the `agg/read.c` hooks in `f2as_arms_hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::live_rows_mask;

use crate::common::{err_failed, err_status, finish_out, host_alloc_in, sift_host_pg_mcxt_delete};
use crate::leaf::pg::CF2AggGran;
use crate::leaf::pg::CF2AggGranState;
use crate::leaf::pg::CSiftTidIndexEntry;
use crate::leaf::pg::SIFT_COL_TID_IDX;
use crate::leaf::pg::cd_patch_iter_empty;
use crate::leaf::pg::cd_patch_next;
use crate::leaf::pg::cdi_gran_remaps;
use crate::leaf::pg::dvd_part_takes;
use crate::leaf::pg::pdel_may_hit;
use crate::leaf::pg::rd_off;
use crate::leaf::pg::sift_f2agg_mcxt_create;
use crate::leaf::pg::sift_f2as_pg_cd_view_tail;
use crate::leaf::pg::sift_f2as_pg_cdi_changes;
use crate::leaf::pg::sift_f2as_pg_cdi_patch_granule;
use crate::leaf::pg::sift_f2as_pg_cdi_remap_tids;
use crate::leaf::pg::sift_f2as_pg_cdi_snapshot_map;
use crate::leaf::pg::sift_f2as_pg_col_rel;
use crate::leaf::pg::sift_f2as_pg_dv_mask64;
use crate::leaf::pg::sift_f2as_pg_f2_rel;
use crate::leaf::pg::sift_f2as_pg_f2agg_pin_attach;
use crate::leaf::pg::sift_f2as_pg_gran_read;
use crate::leaf::pg::sift_f2as_pg_lazy_gran_load;
use crate::leaf::pg::sift_f2as_pg_lazy_gran_open;
use crate::leaf::pg::sift_f2as_pg_pending_head;
use crate::leaf::pg::sift_f2as_pg_pin_aux;
use crate::leaf::pg::sift_f2as_pg_pin_open;
use crate::leaf::pg::sift_f2as_pg_rel_close_pair;
use crate::leaf::pg::sift_f2as_pg_rel_open_pair;
use crate::leaf::pg::sift_f2as_pg_stage_plan_init;
use crate::leaf::pg::sift_f2as_pg_vet_begin;
use crate::leaf::pg::sift_f2as_pg_vet_end;
use crate::leaf::pg::sift_f2as_pg_xid_cache_init;
use crate::leaf::pg::sift_r3_pg_mcxt_switch;
use crate::leaf::pg::wr_off;
use crate::sink::image::CSiftStrCell;
use crate::source::pred::CColView;
use sift_pg_f2_storage::manifest::col_delta_idx::sift_rs_cdi_walk_group;
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_patches_all,
};
use sift_pg_f2_storage::manifest::col_delta_types::CSiftCell;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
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

const F2AGG_CTX_SIZE: usize = 1336;
const OFF_CTX_CX: usize = 0;
use crate::common::sift_f2e_pg_pdel_idx_has;
use crate::consts::{
    OFF_CTX_F, OFF_CTX_INDEX, OFF_CTX_SCHEMA, OFF_CTX_SNAP, OFF_CTX_VET, OFF_PART_CD, OFF_PART_CX,
    OFF_PART_D, OFF_PART_NGRANULES, OFF_PART_PIN, SIFT_CDCOL_GROUP_REPLACE,
};
const OFF_CTX_HEAP: usize = 16;
const OFF_CTX_REL: usize = 40;
const OFF_CTX_PLAN: usize = 48;
const OFF_CTX_STAGED_PX: usize = 64;
const OFF_CTX_STATS: usize = 152;
const OFF_CTX_VM_UNTRUSTED: usize = 784;
const OFF_CTX_DIRTY_ROWS: usize = 792;
const OFF_CTX_XC: usize = 800;

const F2AGG_PART_SIZE: usize = 128;
const OFF_PART_E: usize = 8;
const OFF_PART_PART: usize = 88;
const OFF_PART_DIR: usize = 96;
const OFF_PART_PX: usize = 104;

pub(crate) struct GrpLeavesCtx {
    pub(crate) parent: *const i16,
    pub(crate) ncols: c_int,
    pub(crate) seen: *mut bool,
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
            crate::guard::run_ffi(err, || {
                sift_rs_cdi_walk_group(pt, grp_leaves_cb, ptr::from_mut(&mut ctx).cast())
            })
        };
        return_on_error!(err);
    }
    for (lf, &s) in seen.iter().enumerate() {
        if s {
            out.push(lf as c_int);
        }
    }
}

/// Pure-Rust live-row bitmap builder (`read.c:live_rows`).
pub(crate) unsafe fn read_live_rows_impl(
    live: *mut u64,
    n: c_int,
    dead: *const u64,
    px: *const sift_abi::HostPendingIndex,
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
    unsafe { sift_f2as_pg_lazy_gran_load(index.cast(), &mut st.lg, &tc, 1, err) };
    return_on_error!(err);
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut cv: CColView = core::mem::zeroed();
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
                for (r, &cell) in sift_pg_base::guard::opt_slice(sc, nu).iter().enumerate() {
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
    err: *mut SiftErrBuf,
) {
    let plan = unsafe { rd_off::<*const c_void>(c, OFF_CTX_PLAN) };
    let tv = unsafe { sift_f2as_pg_cd_view_tail(plan, e) };
    if tv.is_null() {
        let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
        let _ = unsafe {
            crate::guard::run_ffi(err, || {
                sift_rs_f2_time_window_clean(index.cast(), e.cast(), w, out)
            })
        };
    } else {
        let flags = if unsafe { (*tv).has_col_delta } {
            unsafe { (*tv).col_delta.magic as u16 }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let index = rd_off::<*mut c_void>(c, OFF_CTX_INDEX);
        let snap = rd_off::<*mut sift_abi::HostSnap>(c, OFF_CTX_SNAP);
        let schema = { &*rd_off::<*const CSiftColSchema>(c, OFF_CTX_SCHEMA) };
        let d = { &*rd_off::<*const CSiftPartDesc>(p, OFF_PART_D) };
        let pin = rd_off::<*mut CSiftF2PartPin>(p, OFF_PART_PIN);
        let part = { rd_off::<*const CSiftPart>(p, OFF_PART_PART) };
        let px = { rd_off::<*const sift_abi::HostPendingIndex>(p, OFF_PART_PX) };
        let cd = rd_off::<*mut CSiftColDeltaPartMap>(p, OFF_PART_CD);
        let dg = if d.dv_blk != u32::MAX {
            let r = sift_f2as_pg_pin_aux(index.cast(), pin, 1, g, err);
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
                let tix =
                    sift_f2as_pg_pin_aux(index.cast(), pin, 2, 0, err).cast::<CSiftTidIndexEntry>();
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
            index.cast(),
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
            let cur = rd_off::<u64>(c, OFF_CTX_DIRTY_ROWS);
            wr_off(c, OFF_CTX_DIRTY_ROWS, cur + (nrows.max(0) as u64));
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
    if !st.gran.tid.is_null() {
        return;
    }
    if !rows.is_null() && nrows > 0 && st.gm.is_null() {
        let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
        let tc = SIFT_COL_TID_IDX;
        unsafe { sift_f2as_pg_lazy_gran_load(index.cast(), &mut st.lg, &tc, 1, err) };
        return_on_error!(err);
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if nleaves_in <= 0 {
            return;
        }
        let index = rd_off::<*mut c_void>(c, OFF_CTX_INDEX);
        let f = { &*rd_off::<*const CSiftF2Rel>(c, OFF_CTX_F) };
        let schema = { &*rd_off::<*const CSiftColSchema>(c, OFF_CTX_SCHEMA) };
        let mut leaves_vec: Vec<c_int> =
            slice::from_raw_parts(leaves_in, nleaves_in as usize).to_vec();
        if !st.gm.is_null() {
            collect_gran_group_leaves(st.gm, f.parent, schema.ncols, &mut leaves_vec, err);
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
                index.cast(),
                &mut st.lg,
                chunks.as_ptr(),
                chunks.len() as c_int,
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
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_begin(
    cx: *mut HostMemCtx,
    snap: *mut sift_abi::HostSnap,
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
            return_on_error!(err, ptr::null_mut());
            let f = unsafe { sift_f2as_pg_f2_rel(idx.cast(), err) };
            return_on_error!(err, ptr::null_mut());
            let rel = unsafe { sift_f2as_pg_col_rel(idx.cast(), true, cx, err) };
            return_on_error!(err, ptr::null_mut());
            let schema = unsafe { rd_off::<*const CSiftColSchema>(rel, 8) };
            let (mut staged_px, mut plan) = (ptr::null(), ptr::null());
            unsafe {
                sift_f2as_pg_stage_plan_init(idx.cast(), snap, cx, &mut staged_px, &mut plan, err)
            };
            return_on_error!(err, ptr::null_mut());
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
                sift_f2as_pg_xid_cache_init(c.byte_add(OFF_CTX_XC), snap);
                sift_f2as_pg_vet_begin(
                    c.byte_add(OFF_CTX_VET),
                    heap,
                    snap,
                    c.byte_add(OFF_CTX_STATS),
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
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_end(
    c: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (dirty, idx, heap) = unsafe {
        (
            rd_off::<u64>(c, OFF_CTX_DIRTY_ROWS),
            rd_off::<*mut c_void>(c, OFF_CTX_INDEX),
            rd_off::<*mut c_void>(c, OFF_CTX_HEAP),
        )
    };
    unsafe {
        sift_f2as_pg_vet_end(c.byte_add(OFF_CTX_VET), err);
        if !err_failed(err) {
            sift_f2as_pg_rel_close_pair(idx.cast(), heap.cast(), dirty, err);
        }
    }
    err_status(err)
}

/// # Safety
/// `c`, `out`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_pending(
    c: *mut c_void,
    part_id: u64,
    pd_head: u32,
    out: *mut *const sift_abi::HostPendingIndex,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (index, snap, staged_px) = (
            rd_off::<*mut c_void>(c, OFF_CTX_INDEX),
            rd_off::<*mut sift_abi::HostSnap>(c, OFF_CTX_SNAP),
            rd_off::<*const c_void>(c, OFF_CTX_STAGED_PX),
        );
        let res = sift_f2as_pg_pending_head(index.cast(), part_id, pd_head, snap, staged_px, err);
        finish_out(out, err, res.cast_const())
    }
}

/// # Safety
/// `c`, `e`, `w`, `out`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_time_window(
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
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_entry_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    w: *const CF2TimeWin,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cl: CF2TimeWin = CF2TimeWin::default();
    unsafe { time_window_impl(c, e, w, &mut cl, err) };
    let ok = !err_failed(err) && unsafe { sift_f2_entry_meets_time(e.cast(), &cl) };
    unsafe { finish_out(out, err, ok) }
}

/// # Safety
/// `c`, `e`, `d`, `w`, `out`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_part_meets_time(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    w: *const CF2TimeWin,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cl: CF2TimeWin = CF2TimeWin::default();
    unsafe { time_window_impl(c, e, w, &mut cl, err) };
    let ok = !err_failed(err) && unsafe { sift_f2_part_meets_time(d.cast(), &cl) };
    unsafe { finish_out(out, err, ok) }
}

/// # Safety
/// `c`, `e`, `d`, `px`, `out`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_part_open(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let res = (|| -> *mut c_void {
            let cx = sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 agg part".as_ptr(), err);
            if err_failed(err) || cx.is_null() {
                return ptr::null_mut();
            }
            let old = sift_r3_pg_mcxt_switch(cx);
            let p = host_alloc_in(cx, F2AGG_PART_SIZE, 8, true);
            let index = rd_off::<*mut c_void>(c, OFF_CTX_INDEX);
            let plan = { rd_off::<*const c_void>(c, OFF_CTX_PLAN) };
            let pin =
                sift_f2as_pg_pin_open(index.cast(), d, (*e).part_id as u32, false, false, err);
            if err_failed(err) || pin.is_null() {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }

            wr_off(p, OFF_PART_CX, cx);
            wr_off(p, OFF_PART_E, e);
            wr_off(p, OFF_PART_D, d);
            wr_off(p, OFF_PART_PX, px);
            sift_f2as_pg_f2agg_pin_attach(pin, p, cx, err);

            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }
            let (part, dir) = ((*pin).part, (*pin).gdir);
            let ngranules = (*part).hdr.ngranules;
            let tv = sift_f2as_pg_cd_view_tail(plan, e);
            let mver = rd_off::<u64>(plan, crate::leaf::pg::OFF_PLAN_MVER);
            let xc = c.byte_add(OFF_CTX_XC);
            let cd = sift_f2as_pg_cdi_snapshot_map(index.cast(), e, tv, mver, part, xc, err);
            sift_r3_pg_mcxt_switch(old);
            return_on_error!(err, ptr::null_mut());
            let untrusted = rd_off::<bool>(c, OFF_CTX_VM_UNTRUSTED) || dvd_part_takes(&*d);

            wr_off(p, OFF_PART_PART, part);
            wr_off(p, OFF_PART_DIR, dir);
            wr_off(p, OFF_PART_CD, cd);
            wr_off(p, OFF_PART_NGRANULES, ngranules);
            wr_off(c, OFF_CTX_VM_UNTRUSTED, untrusted);

            p
        })();
        finish_out(out, err, res)
    }
}

/// # Safety
/// `p`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_part_close(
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
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_granule_begin(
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
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_granule_tids_rows(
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
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_granule_views_rows(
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
pub(crate) unsafe extern "C" fn sift_r3_rs_f2agg_granule(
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
