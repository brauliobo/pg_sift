//! Rust orchestration for `col_delta` Trail, `SiftCompactFold` (`fo_*`), GC (`gc_op`),
//! `cdfo_min_xid`, `cdfo_fold_gens_collect`, and `sift_test_delta_maintenance`
//! (replaces ~550 C LOC of `maint_pg.c` and `fold_test.h`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaPatch as FmPatch;
use crate::flip4_table_f2::cd_fold_engine_ffi::{CPartDensityIn, sift_rs_fold_open_scan};
use crate::flip4_table_f2::cd_fold_idx::{
    SiftRsFoldIdx, sift_col_delta_fold_idx_has_part, sift_rs_fold_apply_row_tids,
};
use crate::flip4_table_f2::cd_fold_store::{
    sift_rs_fold_store_leaf_apply, sift_rs_fold_store_leaf_keys, sift_rs_fold_store_lookup,
};
use crate::flip4_table_f2::cd_trail_ffi::{
    sift_rs_trail_free, sift_rs_trail_info, sift_rs_trail_open, sift_rs_trail_read_page,
};
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_f2_fm_ffi::col_delta_idx::patch_next;
use crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaPatchIter;
use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_patches_all;
use crate::r3_tbl2_ffi::cd_api::sift_col_delta_sorted_gens;
use crate::r3_tbl2_ffi::cd_api_ext::{
    sift_col_delta_fold_idx_gran, sift_col_delta_fold_idx_gran_state, sift_col_delta_fold_idx_new,
    sift_col_delta_fold_idx_part_digest,
};
use crate::r3_tbl2_ffi::cd_api_io::CSiftColDeltaDiskReader;
use crate::r3_tbl2_ffi::cd_compact::{
    CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource, CSiftColDeltaRemap,
};
use crate::r3_tbl2_ffi::cd_dir_cov::{CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftExtent};
use crate::r3_tbl2_ffi::cd_orch::{
    sift_col_delta_chain_out_disk, sift_col_delta_chain_out_feed, sift_col_delta_chain_out_free,
    sift_col_delta_disk_abort, sift_col_delta_disk_finish,
};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::rs_void;

const SIFT_CDLA_INDEXED_DIR: u16 = 1 << 4;
const SIFT_FOLD_PAGE_ITEMS: usize = 255;

#[repr(C)]
pub(crate) struct Trail {
    pub(crate) rel: *mut c_void,
    pub(crate) part_id: u64,
    pub(crate) disk: CSiftColDeltaDiskReader,
    pub(crate) reader: CSiftColDeltaPageReader,
    pub(crate) rs: *mut c_void,
    pub(crate) npages: c_int,
    pub(crate) last_page: *const c_char,
}

impl Default for Trail {
    fn default() -> Self {
        Self {
            rel: ptr::null_mut(),
            part_id: 0,
            disk: CSiftColDeltaDiskReader {
                rel: ptr::null_mut(),
                part_id: 0,
                snap_manifest_ver: 0,
                head_mask: ptr::null_mut(),
            },
            reader: CSiftColDeltaPageReader {
                read: dummy_read,
                read_dir: dummy_read,
                ctx: ptr::null_mut(),
            },
            rs: ptr::null_mut(),
            npages: 0,
            last_page: ptr::null(),
        }
    }
}

unsafe extern "C" fn dummy_read(_: *mut c_void, _: u32, _: *mut c_char) -> *const c_char {
    ptr::null()
}

pub(crate) struct FoldState {
    pub(crate) rel: *mut c_void,
    pub(crate) store: *mut c_void,
    pub(crate) hc: *mut c_void,
    pub(crate) hz: CSiftColDeltaHorizon,
    pub(crate) gens: Vec<u64>,
    pub(crate) parts: *mut c_void,
    pub(crate) nparts: c_int,
    pub(crate) cx: *mut c_void,
    pub(crate) trail: Trail,
    pub(crate) nrecords: u32,
    pub(crate) delta_cut: u64,
    pub(crate) idx: *mut SiftRsFoldIdx,
    pub(crate) folded_leaf: Vec<bool>,
    pub(crate) has_folds: bool,
    pub(crate) remap_gen: u64,
    pub(crate) remap: *const c_void,
    pub(crate) pre_entry: *mut c_void,
    pub(crate) pre: Trail,
    pub(crate) pre_live: *mut u64,
    pub(crate) pre_nlive: c_int,
    pub(crate) out: *mut c_void,
    pub(crate) new_anchor: CSiftColDeltaAnchor,
    pub(crate) stripped: u64,
}

use crate::r3_tbl2_ffi::pg_leaf::cd_disk::{
    sift_col_delta_safe_cddir_entries, sift_col_delta_safe_cddir_open,
};
use crate::r3_tbl2_ffi::pg_leaf::cd_exec::sift_col_delta_disk_reader;
pub(crate) use crate::r3_tbl2_ffi::pg_leaf::cd_fold::{
    cd_corrupt_why as sift_pg_cd_corrupt_why, cd_entry_part_id as sift_pg_cd_entry_part_id,
    cd_fill_density_in as sift_pg_cd_fill_density_in, cd_fo_apply_gran as sift_pg_cd_fo_apply_gran,
    cd_fo_commit_edit as sift_pg_cd_fo_commit_edit, cd_fo_env_open as sift_pg_cd_fo_env_open,
    cd_fo_finish_disk as sift_pg_cd_fo_finish_disk, cd_fo_hz_reinit as sift_pg_cd_fo_hz_reinit,
    cd_fo_open_hook_try as sift_pg_cd_fo_open_hook_try,
    cd_fo_place_leaf as sift_pg_cd_fo_place_leaf,
    cd_fo_prepare_check as sift_pg_cd_fo_prepare_check, cd_fold_due as sift_pg_cd_fold_due,
    cd_gc_commit_empty as sift_pg_cd_gc_commit_empty,
    cd_gc_replace_segment as sift_pg_cd_gc_replace_segment,
    cd_hc_new_on_stack as sift_pg_cd_hc_new_on_stack, cd_holdoff as sift_pg_cd_holdoff,
    cd_manifest_read_cd as sift_pg_cd_manifest_read_cd,
    cd_manifest_read_parts as sift_pg_cd_manifest_read_parts, cd_own as sift_pg_cd_own,
    cd_part_lock as sift_pg_cd_part_lock, cd_part_unlock as sift_pg_cd_part_unlock,
    cd_phase_visit as sift_pg_cd_phase_visit, cd_read_next_fxid as sift_pg_cd_read_next_fxid,
    cd_rel_is_index as sift_pg_cd_rel_is_index,
    cd_test_classify_bytes as sift_pg_cd_test_classify_bytes,
    cd_trail_read_blk_try as sift_pg_cd_trail_read_blk_try,
    cd_xlog_pages_written as sift_pg_cd_xlog_pages_written,
};

pub(crate) unsafe extern "C" fn trail_read_blk_cb(
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` points to active `Trail`.
    unsafe {
        let t = &*ctx.cast::<Trail>();
        sift_pg_cd_trail_read_blk_try(&t.reader, blk, dst, why_out, err)
    }
}

pub(crate) unsafe fn trail_free(t: &mut Trail) {
    if !t.rs.is_null() {
        // SAFETY: frees boxed Rust trail handle.
        unsafe { sift_rs_trail_free(t.rs) };
    }
    t.rs = ptr::null_mut();
    t.npages = 0;
    t.last_page = ptr::null();
}

unsafe fn trail_finish(
    t: &mut Trail,
    rel: *mut c_void,
    pid: u64,
    a: CSiftColDeltaAnchor,
    pre: Option<&Trail>,
    why: *const c_char,
    ent: *mut CSiftColDeltaDirEntry,
    dir_blks: *mut u32,
    ndir: c_int,
) -> bool {
    // SAFETY: initializes `Trail` reader and opens Rust trail handle.
    unsafe {
        t.rel = rel;
        t.part_id = pid;
        t.disk = CSiftColDeltaDiskReader {
            rel,
            part_id: pid as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        t.reader = sift_col_delta_disk_reader(&mut t.disk);
        if !why.is_null() {
            sift_pg_cd_corrupt_why(rel, why, pid);
        }
        let mut rs_why = ptr::null();
        let pre_rs = pre.map_or(ptr::null(), |p| p.rs.cast_const());
        rs_void(rel, |eb| {
            sift_rs_trail_open(
                pid,
                (&raw const a).cast(),
                ent.cast(),
                dir_blks,
                ndir,
                pre_rs,
                trail_read_blk_cb,
                (t as *mut Trail).cast(),
                &mut t.rs,
                &mut rs_why,
                eb,
            )
        });
        if !ent.is_null() {
            sift_host_free(ent.cast());
        }
        if !dir_blks.is_null() {
            sift_host_free(dir_blks.cast());
        }
        if !rs_why.is_null() {
            sift_pg_cd_corrupt_why(rel, rs_why, pid);
        }
        sift_rs_trail_info(
            t.rs,
            &mut t.npages,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    true
}

pub(crate) unsafe fn trail_open_anchor(
    t: &mut Trail,
    rel: *mut c_void,
    pid: u64,
    a: CSiftColDeltaAnchor,
    pre: Option<&Trail>,
) -> bool {
    *t = Trail::default();
    if a.delta_head_blkno == u32::MAX || a.npages == 0 {
        return false;
    }
    let mut e = ptr::null_mut();
    let mut db = ptr::null_mut();
    let mut nd = 0;
    let mut w = ptr::null();
    // SAFETY: reads directory entries when indexed and finishes opening trail.
    unsafe {
        if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            w = sift_col_delta_safe_cddir_entries(rel, pid, 0, &a, &mut e, &mut db, &mut nd);
        }
        trail_finish(t, rel, pid, a, pre, w, e, db, nd)
    }
}

pub(crate) unsafe fn trail_open(
    t: &mut Trail,
    rel: *mut c_void,
    entry: *const c_void,
    pre: Option<&Trail>,
) -> bool {
    *t = Trail::default();
    let mut a = CSiftColDeltaAnchor::default();
    let mut en = ptr::null_mut();
    let mut db = ptr::null_mut();
    let mut nd = 0;
    let mut has = false;
    // SAFETY: opens safe cddir anchor and builds trail.
    unsafe {
        let w =
            sift_col_delta_safe_cddir_open(rel, entry, &mut a, &mut en, &mut db, &mut nd, &mut has);
        has && a.delta_head_blkno != u32::MAX
            && a.npages > 0
            && trail_finish(
                t,
                rel,
                sift_pg_cd_entry_part_id(entry),
                a,
                pre,
                w,
                en,
                db,
                nd,
            )
    }
}

pub(crate) unsafe extern "C" fn trail_page_at_cb(
    ctx: *mut c_void,
    i: c_int,
    fs: *mut u32,
    nr: *mut u32,
) -> *const c_char {
    // SAFETY: `ctx` points to active `Trail`.
    unsafe {
        let t = &mut *ctx.cast::<Trail>();
        let mut pg = ptr::null();
        let mut why = ptr::null();
        rs_void(t.rel, |eb| {
            sift_rs_trail_read_page(
                t.rs,
                i,
                trail_read_blk_cb,
                ctx,
                &mut pg,
                nr,
                fs,
                &mut why,
                eb,
            )
        });
        if !why.is_null() {
            sift_pg_cd_corrupt_why(t.rel, why, t.part_id);
        }
        t.last_page = pg;
        pg
    }
}

pub(crate) unsafe extern "C" fn trail_page_cb(
    ctx: *mut c_void,
    i: c_int,
    nr: *mut u32,
) -> *const c_char {
    // SAFETY: forwards to `trail_page_at_cb`.
    unsafe { trail_page_at_cb(ctx, i, ptr::null_mut(), nr) }
}

unsafe extern "C" fn fo_open_hook_cb(
    ctx: *mut c_void,
    is_pace: bool,
    pt: *const FmPatch,
    attnum: i16,
    leaf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` points to active `FoldState`.
    unsafe {
        let f = &mut *ctx.cast::<FoldState>();
        sift_pg_cd_fo_open_hook_try(
            f.store,
            f.folded_leaf.as_mut_ptr(),
            f.folded_leaf.len() as c_int,
            is_pace,
            pt.cast(),
            attnum,
            leaf_out,
            err,
        )
    }
}

/* ---- `SiftCompactFold` vtable callbacks exported directly from Rust ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_open(
    rel: *mut c_void,
    e: *const c_void,
    parts: *const c_void,
    np: c_int,
    gens: *const u64,
    ng: c_int,
    hz: CFullTransactionId,
) -> *mut c_void {
    let mut store = ptr::null_mut();
    let mut ncols = 0;
    let mut cx = ptr::null_mut();
    let mut hc = ptr::null_mut();
    let mut c_hz = CSiftColDeltaHorizon {
        ctx: ptr::null_mut(),
        status: dummy_hz,
    };
    let mut parts_copy = ptr::null_mut();
    let mut pre_entry = ptr::null_mut();
    // SAFETY: allocates PG-context fold metadata and scans trail.
    unsafe {
        sift_pg_cd_fo_env_open(
            rel,
            parts,
            np,
            hz.value,
            &mut store,
            &mut ncols,
            &mut cx,
            &mut hc,
            &mut c_hz,
            &mut parts_copy,
            &mut pre_entry,
        );
        let mut gvec = crate::guard::opt_slice(gens, ng.max(0) as usize).to_vec();
        gvec.sort_unstable();
        let mut f = Box::new(FoldState {
            rel,
            store,
            hc,
            hz: c_hz,
            gens: gvec,
            parts: parts_copy,
            nparts: np,
            cx,
            trail: Trail::default(),
            nrecords: 0,
            delta_cut: 0,
            idx: ptr::null_mut(),
            folded_leaf: vec![false; ncols.max(1) as usize],
            has_folds: false,
            remap_gen: 0,
            remap: ptr::null(),
            pre_entry,
            pre: Trail::default(),
            pre_live: ptr::null_mut(),
            pre_nlive: 0,
            out: ptr::null_mut(),
            new_anchor: CSiftColDeltaAnchor::default(),
            stripped: 0,
        });
        if trail_open(&mut f.trail, rel, e, None) {
            let live = sift_col_delta_sorted_gens(parts, np);
            let mut why = ptr::null();
            f.idx =
                sift_col_delta_fold_idx_new(f.gens.as_ptr(), f.gens.len() as c_int, f.trail.npages);
            let f_ptr: *mut FoldState = &mut *f;
            rs_void(rel, |eb| {
                sift_rs_fold_open_scan(
                    f.trail.rs,
                    f.gens.as_ptr(),
                    f.gens.len() as c_int,
                    live,
                    np,
                    (&raw const f.hz).cast(),
                    f.idx,
                    f.folded_leaf.as_mut_ptr(),
                    ncols,
                    trail_read_blk_cb,
                    (&raw mut (*f_ptr).trail).cast(),
                    fo_open_hook_cb,
                    f_ptr.cast(),
                    &mut f.has_folds,
                    &mut f.delta_cut,
                    &mut f.nrecords,
                    &mut why,
                    eb,
                )
            });
            sift_host_free(live.cast());
            if !why.is_null() {
                sift_pg_cd_corrupt_why(rel, why, sift_pg_cd_entry_part_id(e));
            }
        }
        let raw = Box::into_raw(f).cast::<c_void>();
        sift_pg_cd_own(raw, fold_state_drop);
        raw
    }
}

unsafe extern "C" fn fold_state_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: allocated via `Box::into_raw` in `sift_tbl_cd_fo_open`.
        let mut f = unsafe { Box::from_raw(ptr.cast::<FoldState>()) };
        // SAFETY: cleans up any still-open trail handles on memory context reset.
        unsafe {
            trail_free(&mut f.trail);
            trail_free(&mut f.pre);
        }
    }
}

pub(crate) unsafe extern "C" fn dummy_hz(_: *mut c_void, _: u32, _: *mut u64) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_leaves(fold: *mut c_void) -> *const bool {
    // SAFETY: `fold` is a valid `FoldState *`.
    unsafe { (*fold.cast::<FoldState>()).folded_leaf.as_ptr() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_wm(fold: *mut c_void) -> u64 {
    // SAFETY: `fold` is a valid `FoldState *`.
    unsafe { (*fold.cast::<FoldState>()).delta_cut }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_folds_part(fold: *mut c_void, pg: u64) -> bool {
    // SAFETY: `fold` is a valid `FoldState *`.
    unsafe {
        let f = &*fold.cast::<FoldState>();
        if !f.has_folds || f.idx.is_null() {
            return false;
        }
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        sift_col_delta_fold_idx_has_part(f.idx, pos)
    }
}

unsafe fn fo_active_trail(f: &mut FoldState) -> *mut Trail {
    if f.trail.npages > 0 {
        &raw mut f.trail
    } else {
        &raw mut f.pre
    }
}

#[inline]
unsafe fn fo_pos_and_trail(f: &mut FoldState, pg: u64) -> (*mut Trail, c_int, c_int) {
    // SAFETY: reads active trail and binary-searches `f.gens`.
    unsafe {
        let t = fo_active_trail(f);
        let np = (*t).npages;
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        (t, np, pos)
    }
}

/// # Safety
/// `f` must be a valid `FoldState`.
unsafe fn fo_gran_map(f: &mut FoldState, pg: u64, gid: u32, tids_only: bool) -> *const c_void {
    // SAFETY: reads active trail and queries fold index for `(pg, gid)`.
    unsafe {
        let (t, np, pos) = fo_pos_and_trail(f, pg);
        if np > 0 {
            sift_col_delta_fold_idx_gran(
                f.idx,
                pos,
                gid,
                trail_page_at_cb as *const () as *mut c_void,
                t.cast(),
                np,
                f.nrecords,
                tids_only,
            )
            .cast()
        } else {
            ptr::null()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_folds_gran(fold: *mut c_void, pg: u64, gid: u32) -> bool {
    // SAFETY: checks whether fold index has patches for `(pg, gid)`.
    unsafe {
        let f = &mut *fold.cast::<FoldState>();
        let gm = fo_gran_map(f, pg, gid, false);
        let mut it = core::mem::MaybeUninit::<CSiftColDeltaPatchIter>::zeroed().assume_init();
        sift_col_delta_patches_all(&mut it, gm.cast());
        !patch_next(&mut it).is_null()
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_cd_fo_gran_state(
    fold: *mut c_void,
    pg: u64,
    gid: u32,
    dc: *mut u64,
    hl: *mut u64,
    hh: *mut u64,
    co: *mut *mut c_void,
    nc: *mut u32,
) -> bool {
    // SAFETY: computes granule digest state from fold index.
    unsafe {
        sift_pg_cd_phase_visit(5);
        let f = &mut *fold.cast::<FoldState>();
        let t = fo_active_trail(f);
        let np = (*t).npages;
        if !sift_tbl_cd_fo_folds_part(fold, pg) || np == 0 {
            *dc = 0;
            *hl = 0;
            *hh = 0;
            if !co.is_null() {
                *co = ptr::null_mut();
            }
            if !nc.is_null() {
                *nc = 0;
            }
            return false;
        }
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        sift_col_delta_fold_idx_gran_state(
            f.idx,
            pos,
            gid,
            trail_page_at_cb as *const () as *mut c_void,
            t.cast(),
            np,
            f.nrecords,
            dc,
            hl,
            hh,
            co,
            nc,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_part_dig(fold: *mut c_void, pg: u64) -> u64 {
    // SAFETY: computes part digest from fold index.
    unsafe {
        sift_pg_cd_phase_visit(6);
        let f = &mut *fold.cast::<FoldState>();
        let (t, np, pos) = fo_pos_and_trail(f, pg);
        if !sift_tbl_cd_fo_folds_part(fold, pg) || np == 0 {
            return 0;
        }
        sift_col_delta_fold_idx_part_digest(
            f.idx,
            pos,
            trail_page_at_cb as *const () as *mut c_void,
            t.cast(),
            np,
            f.nrecords,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_apply(
    fold: *mut c_void,
    pg: u64,
    gid: u32,
    r0: u32,
    rows: *mut c_void,
    rel_ext: *mut *mut CSiftExtent,
    nrel: *mut c_int,
) {
    // SAFETY: iterates folded granule patches and applies via PG rowbuf primitive.
    unsafe {
        if !sift_tbl_cd_fo_folds_part(fold, pg) {
            return;
        }
        let f = &mut *fold.cast::<FoldState>();
        let gm = fo_gran_map(f, pg, gid, false);
        let mut it = core::mem::MaybeUninit::<CSiftColDeltaPatchIter>::zeroed().assume_init();
        sift_col_delta_patches_all(&mut it, gm.cast());
        sift_pg_cd_fo_apply_gran(
            f.rel,
            f.store,
            f.cx,
            f.parts,
            f.nparts,
            f.trail.part_id,
            pg,
            r0,
            &mut it,
            rows,
            rel_ext,
            nrel,
            &mut f.remap_gen,
            &mut f.remap,
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_row_tids(
    fold: *mut c_void,
    pg: u64,
    gid: u32,
    tids: *mut u64,
    n: u32,
) {
    // SAFETY: applies folded TID remaps for granule.
    unsafe {
        if !sift_tbl_cd_fo_folds_part(fold, pg) {
            return;
        }
        let f = &mut *fold.cast::<FoldState>();
        let gm = fo_gran_map(f, pg, gid, true);
        sift_rs_fold_apply_row_tids(gm.cast(), tids, n);
    }
}

unsafe extern "C" fn fo_pl_at_cb(
    c: *mut c_void,
    tid: u64,
    pg: *mut u64,
    g: *mut u32,
    r: *mut u16,
) -> bool {
    // SAFETY: queries Rust fold store directly.
    unsafe {
        sift_pg_cd_phase_visit(7);
        let mut found = false;
        rs_void(ptr::null_mut(), |eb| {
            sift_rs_fold_store_lookup(c, tid, pg, g, r, &mut found, eb)
        });
        found
    }
}

pub(crate) unsafe fn fo_carry_plan(
    f: &mut FoldState,
    pid: u64,
    out: *const c_void,
    nout: c_int,
    plan: &CSiftColDeltaCompactPlan,
    src: &CSiftColDeltaPageSource,
    next: CFullTransactionId,
) -> bool {
    // SAFETY: walks fold-store leaves, places wanted TIDs in output parts, and feeds chain_out.
    unsafe {
        sift_pg_cd_phase_visit(8);
        if !plan.want.is_null() {
            let mut id = 0u32;
            loop {
                let mut want = [0u64; SIFT_FOLD_PAGE_ITEMS];
                let mut nwant = 0;
                let mut next_id = 0u32;
                sift_pg_cd_phase_visit(9);
                rs_void(f.rel, |eb| {
                    sift_rs_fold_store_leaf_keys(
                        plan.want,
                        id,
                        want.as_mut_ptr(),
                        SIFT_FOLD_PAGE_ITEMS as c_int,
                        &mut nwant,
                        &mut next_id,
                        eb,
                    )
                });
                let mut pl = ptr::null_mut();
                let mut npl = 0;
                let mut twice = false;
                sift_pg_cd_fo_place_leaf(
                    f.rel,
                    pid,
                    out,
                    nout,
                    want.as_ptr(),
                    nwant,
                    &mut pl,
                    &mut npl,
                    &mut twice,
                );
                let mut leaf_dup = false;
                rs_void(f.rel, |eb| {
                    sift_rs_fold_store_leaf_apply(plan.want, id, pl.cast(), npl, &mut leaf_dup, eb)
                });
                if !pl.is_null() {
                    sift_host_free(pl);
                }
                if twice || leaf_dup {
                    return false;
                }
                id = next_id;
                if id == 0 {
                    break;
                }
            }
        }
        let rm = CSiftColDeltaRemap {
            ctx: plan.want,
            locate: fo_pl_at_cb,
        };
        sift_col_delta_chain_out_feed(f.out, plan, src, next, &rm);
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_cd_fo_finish(fold: *mut c_void, pub_ok: bool, ho: u32) {
    // SAFETY: finishes or aborts `out` chain and frees `pre` trail.
    unsafe {
        let f = &mut *fold.cast::<FoldState>();
        if !f.out.is_null() {
            let d = sift_col_delta_chain_out_disk(f.out);
            if pub_ok {
                sift_col_delta_disk_finish(d);
            } else {
                sift_pg_cd_fo_finish_disk(d, false, ho);
                sift_col_delta_disk_abort(d);
            }
            sift_col_delta_chain_out_free(f.out);
            f.out = ptr::null_mut();
        }
        trail_free(&mut f.pre);
    }
}
