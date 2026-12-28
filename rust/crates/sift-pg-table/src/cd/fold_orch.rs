use crate::cd::api::sift_col_delta_sorted_gens;
use crate::cd::api_io::CSiftColDeltaDiskReader;
use crate::cd::compact::{
    CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource, CSiftColDeltaRemap,
};
use crate::cd::delta_events::{
    SiftColDeltaFoldIdxGranArgs, SiftColDeltaFoldIdxGranStateArgs, sift_col_delta_fold_idx_gran,
    sift_col_delta_fold_idx_gran_slice, sift_col_delta_fold_idx_gran_state,
    sift_col_delta_fold_idx_new, sift_col_delta_fold_idx_part_digest,
    sift_col_delta_fold_idx_reset,
};
use crate::cd::dir_cov_pg::{CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftExtent};
use crate::cd::fold_engine::{SiftRsFoldOpenScanArgs, sift_rs_fold_open_scan};
use crate::cd::fold_idx::{
    SiftRsFoldIdx, sift_col_delta_fold_idx_has_part, sift_rs_fold_apply_row_tids,
    sift_rs_fold_idx_gran_patches,
};
use crate::cd::fold_store::{
    sift_rs_fold_store_leaf_apply, sift_rs_fold_store_leaf_keys, sift_rs_fold_store_lookup,
};
use crate::cd::orch::{
    sift_col_delta_chain_out_disk, sift_col_delta_chain_out_feed, sift_col_delta_chain_out_free,
    sift_col_delta_disk_abort, sift_col_delta_disk_finish,
};
use crate::cd::trail::{
    SiftRsTrailInfoArgs, SiftRsTrailOpenArgs, SiftRsTrailReadPageArgs, sift_rs_trail_free,
    sift_rs_trail_info, sift_rs_trail_open, sift_rs_trail_read_page,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{SIFT_CDLA_INDEXED_DIR, rs_void};
use crate::host::{patch_next, sift_col_delta_patches_all};
use crate::types::CSiftColDeltaPatchIter;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch as FmPatch;
use sift_pg_base::c::sift_host_free;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_core::sys::common::CFullTransactionId;
const SIFT_FOLD_PAGE_ITEMS: usize = 255;
#[repr(C)]
#[derive(Debug)]
pub struct Trail {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub disk: CSiftColDeltaDiskReader,
    pub reader: CSiftColDeltaPageReader,
    pub rs: *mut c_void,
    pub npages: c_int,
    pub last_page: *const c_char,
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
#[derive(Debug)]
pub struct FoldState {
    pub rel: *mut HostRel,
    pub store: *mut crate::types::CSiftF2Store,
    pub hc: *mut c_void,
    pub hz: CSiftColDeltaHorizon,
    pub gens: Vec<u64>,
    pub parts: *mut c_void,
    pub nparts: c_int,
    pub cx: *mut sift_abi::HostMemCtx,
    pub trail: Trail,
    pub nrecords: u32,
    pub delta_cut: u64,
    pub idx: *mut SiftRsFoldIdx,
    pub folded_leaf: Vec<bool>,
    pub has_folds: bool,
    pub remap_gen: u64,
    pub remap: *const c_void,
    pub pre_entry: *mut c_void,
    pub pre: Trail,
    pub pre_live: *mut u64,
    pub pre_nlive: c_int,
    pub out: *mut c_void,
    pub new_anchor: CSiftColDeltaAnchor,
    pub stripped: u64,
}
use crate::leaf::cd_disk::{sift_col_delta_safe_cddir_entries, sift_col_delta_safe_cddir_open};
use crate::leaf::cd_exec::sift_col_delta_disk_reader;
pub use crate::leaf::cd_fold::cd_corrupt_why as sift_pg_cd_corrupt_why;
pub use crate::leaf::cd_fold::cd_entry_part_id as sift_pg_cd_entry_part_id;
pub use crate::leaf::cd_fold::cd_fill_density_in as sift_pg_cd_fill_density_in;
pub use crate::leaf::cd_fold::cd_fo_apply_gran as sift_pg_cd_fo_apply_gran;
pub use crate::leaf::cd_fold::cd_fo_commit_edit as sift_pg_cd_fo_commit_edit;
pub use crate::leaf::cd_fold::cd_fo_env_open as sift_pg_cd_fo_env_open;
pub use crate::leaf::cd_fold::cd_fo_finish_disk as sift_pg_cd_fo_finish_disk;
pub use crate::leaf::cd_fold::cd_fo_hz_reinit as sift_pg_cd_fo_hz_reinit;
pub use crate::leaf::cd_fold::cd_fo_open_hook_try as sift_pg_cd_fo_open_hook_try;
pub use crate::leaf::cd_fold::cd_fo_place_leaf as sift_pg_cd_fo_place_leaf;
pub use crate::leaf::cd_fold::cd_fo_prepare_check as sift_pg_cd_fo_prepare_check;
pub use crate::leaf::cd_fold::cd_fold_due as sift_pg_cd_fold_due;
pub use crate::leaf::cd_fold::cd_gc_commit_empty as sift_pg_cd_gc_commit_empty;
pub use crate::leaf::cd_fold::cd_gc_replace_segment as sift_pg_cd_gc_replace_segment;
pub use crate::leaf::cd_fold::cd_hc_new_on_stack as sift_pg_cd_hc_new_on_stack;
pub use crate::leaf::cd_fold::cd_holdoff as sift_pg_cd_holdoff;
pub use crate::leaf::cd_fold::cd_manifest_read_cd as sift_pg_cd_manifest_read_cd;
pub use crate::leaf::cd_fold::cd_manifest_read_parts as sift_pg_cd_manifest_read_parts;
pub use crate::leaf::cd_fold::cd_own as sift_pg_cd_own;
pub use crate::leaf::cd_fold::cd_part_lock as sift_pg_cd_part_lock;
pub use crate::leaf::cd_fold::cd_part_unlock as sift_pg_cd_part_unlock;
pub use crate::leaf::cd_fold::cd_phase_visit as sift_pg_cd_phase_visit;
pub use crate::leaf::cd_fold::cd_read_next_fxid as sift_pg_cd_read_next_fxid;
pub use crate::leaf::cd_fold::cd_rel_is_index as sift_pg_cd_rel_is_index;
#[cfg(feature = "testing")]
pub use crate::leaf::cd_fold::cd_test_classify_bytes as sift_pg_cd_test_classify_bytes;
pub use crate::leaf::cd_fold::{
    cd_trail_read_blk_try as sift_pg_cd_trail_read_blk_try,
    cd_xlog_pages_written as sift_pg_cd_xlog_pages_written,
};
pub unsafe fn trail_read_blk_cb(
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let t = &*ctx.cast::<Trail>();
        sift_pg_cd_trail_read_blk_try(&t.reader, blk, dst, why_out, &mut *err)
    }
}
pub unsafe fn trail_free(t: &mut Trail) {
    if !t.rs.is_null() {
        unsafe { sift_rs_trail_free(t.rs.cast()) };
    }
    t.rs = ptr::null_mut();
    t.npages = 0;
    t.last_page = ptr::null();
}
struct TrailFinishArgs<'a0, 'a1> {
    t: &'a0 mut Trail,
    rel: *mut HostRel,
    pid: u64,
    a: CSiftColDeltaAnchor,
    pre: Option<&'a1 Trail>,
    why: *const c_char,
    ent: *mut CSiftColDeltaDirEntry,
    dir_blks: *mut u32,
    ndir: c_int,
}
unsafe fn trail_finish(
    TrailFinishArgs {
        t,
        rel,
        pid,
        a,
        pre,
        why,
        ent,
        dir_blks,
        ndir,
    }: TrailFinishArgs<'_, '_>,
) -> bool {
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
        pg_result(rel, || {
            sift_rs_trail_open(SiftRsTrailOpenArgs {
                part_id: pid,
                anchor: &a,
                entries: ent,
                dir_blks,
                ndir,
                pre: pre_rs.cast(),
                read_fn: trail_read_blk_cb,
                read_ctx: core::ptr::from_mut(t).cast(),
                out_handle: &mut t.rs,
                why_out: &mut rs_why,
            })
        });
        sift_pg_base::guard::free_opt(ent);
        sift_pg_base::guard::free_opt(dir_blks);
        if !rs_why.is_null() {
            sift_pg_cd_corrupt_why(rel, rs_why, pid);
        }
        sift_rs_trail_info(SiftRsTrailInfoArgs {
            ptr: t.rs.cast(),
            npages_out: &mut t.npages,
            ndir_out: ptr::null_mut(),
            from_out: ptr::null_mut(),
            nrecords_out: ptr::null_mut(),
            head_gen_out: ptr::null_mut(),
            min_xid_out: ptr::null_mut(),
            prefix_held_out: ptr::null_mut(),
        });
    }
    true
}
pub unsafe fn trail_open_anchor(
    t: &mut Trail,
    rel: *mut HostRel,
    pid: u64,
    a: CSiftColDeltaAnchor,
    pre: Option<&Trail>,
) -> bool {
    *t = Trail::default();
    if a.delta_head_blkno == u32::MAX || a.npages == 0 {
        return false;
    }
    let (mut e, mut db, mut nd, mut w) = (ptr::null_mut(), ptr::null_mut(), 0, ptr::null());
    unsafe {
        if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            w = sift_col_delta_safe_cddir_entries(rel, pid, 0, &a, &mut e, &mut db, &mut nd);
        }
        trail_finish(TrailFinishArgs {
            t,
            rel,
            pid,
            a,
            pre,
            why: w,
            ent: e,
            dir_blks: db,
            ndir: nd,
        })
    }
}
pub unsafe fn trail_open(
    t: &mut Trail,
    rel: *mut HostRel,
    entry: *const c_void,
    pre: Option<&Trail>,
) -> bool {
    *t = Trail::default();
    let mut a = crate::cd::xlog::CSiftColDeltaAnchor::default();
    let (mut en, mut db, mut nd, mut has) = (ptr::null_mut(), ptr::null_mut(), 0, false);
    unsafe {
        let w = sift_col_delta_safe_cddir_open(
            rel,
            entry.cast(),
            &mut a,
            &mut en,
            &mut db,
            &mut nd,
            &mut has,
        );
        has && a.delta_head_blkno != u32::MAX
            && a.npages > 0
            && trail_finish(TrailFinishArgs {
                t,
                rel,
                pid: sift_pg_cd_entry_part_id(entry.cast()),
                a,
                pre,
                why: w,
                ent: en,
                dir_blks: db,
                ndir: nd,
            })
    }
}
pub unsafe extern "C" fn trail_page_at_cb(
    ctx: *mut c_void,
    i: c_int,
    fs: *mut u32,
    nr: *mut u32,
) -> *const c_char {
    unsafe {
        let t = &mut *ctx.cast::<Trail>();
        let (mut pg, mut why) = (ptr::null(), ptr::null());
        rs_void(t.rel, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_trail_read_page(SiftRsTrailReadPageArgs {
                    ptr: t.rs.cast(),
                    idx: i,
                    read_fn: trail_read_blk_cb,
                    read_ctx: ctx,
                    page_out: &mut pg,
                    nrec_out: nr,
                    first_seq_out: fs,
                    why_out: &mut why,
                })
            })
        });
        if !why.is_null() {
            sift_pg_cd_corrupt_why(t.rel, why, t.part_id);
        }
        t.last_page = pg;
        pg
    }
}
pub unsafe extern "C" fn trail_page_cb(ctx: *mut c_void, i: c_int, nr: *mut u32) -> *const c_char {
    unsafe { trail_page_at_cb(ctx, i, ptr::null_mut(), nr) }
}
unsafe fn fo_open_hook_cb(
    ctx: *mut c_void,
    is_pace: bool,
    pt: *const FmPatch,
    attnum: i16,
    leaf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = &mut *ctx.cast::<FoldState>();
        crate::guard::run_ffi(err, || {
            sift_pg_cd_fo_open_hook_try(
                f.store,
                f.folded_leaf.as_mut_ptr(),
                f.folded_leaf.len() as c_int,
                is_pace,
                pt.cast(),
                attnum,
                leaf_out,
            )
        })
    }
}
/* ---- `SiftCompactFold` vtable callbacks exported directly from Rust ---- */
pub unsafe extern "C" fn sift_tbl_cd_fo_open(
    rel: *mut HostRel,
    e: *const c_void,
    parts: *const c_void,
    np: c_int,
    gens: *const u64,
    ng: c_int,
    hz: CFullTransactionId,
) -> *mut c_void {
    let (mut store, mut ncols, mut cx, mut hc) =
        (ptr::null_mut(), 0, ptr::null_mut(), ptr::null_mut());
    let mut c_hz = CSiftColDeltaHorizon {
        ctx: ptr::null_mut(),
        status: dummy_hz,
    };
    let (mut parts_copy, mut pre_entry) = (ptr::null_mut(), ptr::null_mut());
    unsafe {
        sift_pg_cd_fo_env_open(crate::leaf::cd_fold::CdFoEnvOpenArgs {
            rel,
            parts,
            np,
            hz_u64: hz.value,
            out_store: &mut store,
            out_ncols: &mut ncols,
            out_cx: &mut cx,
            out_hc: &mut hc,
            out_hz: &mut c_hz,
            out_parts: &mut parts_copy,
            out_pe: &mut pre_entry,
        });
        let mut gvec = crate::guard::opt_slice(gens, ng.max(0) as usize).to_vec();
        gvec.sort_unstable();
        let mut f = Box::new(FoldState {
            rel,
            store: store.cast(),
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
            new_anchor: crate::cd::xlog::CSiftColDeltaAnchor::default(),
            stripped: 0,
        });
        if trail_open(&mut f.trail, rel, e, None) {
            let live = sift_col_delta_sorted_gens(parts, np);
            let mut why = ptr::null();
            f.idx =
                sift_col_delta_fold_idx_new(f.gens.as_ptr(), f.gens.len() as c_int, f.trail.npages);
            let f_ptr: *mut FoldState = &mut *f;
            pg_result(rel, || {
                sift_rs_fold_open_scan(SiftRsFoldOpenScanArgs {
                    trail: f.trail.rs,
                    gens: f.gens.as_ptr(),
                    ngens: f.gens.len() as c_int,
                    live,
                    nlive: np,
                    hz: &f.hz,
                    idx: f.idx,
                    folded_leaf: f.folded_leaf.as_mut_ptr(),
                    ncols,
                    read_fn: trail_read_blk_cb,
                    read_ctx: (&raw mut (*f_ptr).trail).cast(),
                    hook_fn: fo_open_hook_cb,
                    hook_ctx: f_ptr.cast(),
                    has_folds_out: &mut f.has_folds,
                    delta_cut_out: &mut f.delta_cut,
                    nrecords_out: &mut f.nrecords,
                    why_out: &mut why,
                })
            });
            sift_host_free(live);
            if !why.is_null() {
                sift_pg_cd_corrupt_why(rel, why, sift_pg_cd_entry_part_id(e.cast()));
            }
        }
        let raw = Box::into_raw(f).cast();
        sift_pg_cd_own(raw, fold_state_drop);
        raw
    }
}
unsafe extern "C" fn fold_state_drop(ptr: *mut c_void) {
    unsafe {
        if !ptr.is_null() {
            let mut f = Box::from_raw(ptr.cast::<FoldState>());
            trail_free(&mut f.trail);
            trail_free(&mut f.pre);
        }
    }
}
pub unsafe extern "C" fn dummy_hz(
    _: *mut crate::types::CXidHorizonCache,
    _: u32,
    _: *mut u64,
) -> c_int {
    0
}
pub unsafe extern "C" fn sift_tbl_cd_fo_leaves(fold: *mut FoldState) -> *const bool {
    unsafe { (*fold).folded_leaf.as_ptr() }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_wm(fold: *mut FoldState) -> u64 {
    unsafe { (*fold).delta_cut }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_folds_part(fold: *mut FoldState, pg: u64) -> bool {
    unsafe {
        let f = &*fold;
        if !f.has_folds || f.idx.is_null() {
            return false;
        }
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        sift_col_delta_fold_idx_has_part(f.idx, pos)
    }
}
fn fo_active_trail(f: &mut FoldState) -> *mut Trail {
    if f.trail.npages > 0 {
        &raw mut f.trail
    } else {
        &raw mut f.pre
    }
}
#[inline]
fn fo_pos_and_trail(f: &mut FoldState, pg: u64) -> (*mut Trail, c_int, c_int) {
    unsafe {
        let t = fo_active_trail(f);
        let np = (*t).npages;
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        (t, np, pos)
    }
}
fn fo_gran_map(f: &mut FoldState, pg: u64, gid: u32, tids_only: bool) -> *const c_void {
    unsafe {
        let (t, np, pos) = fo_pos_and_trail(f, pg);
        if np > 0 {
            sift_col_delta_fold_idx_gran(SiftColDeltaFoldIdxGranArgs {
                x: f.idx,
                gen_id: pos,
                granule_id: gid,
                page_fn: (trail_page_at_cb as *const ()).cast_mut().cast(),
                page_ctx: t.cast(),
                npages: np,
                nrecords: f.nrecords,
                tid_remap_only: tids_only,
            })
        } else {
            ptr::null()
        }
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_folds_gran(
    fold: *mut FoldState,
    pg: u64,
    gid: u32,
) -> bool {
    unsafe {
        let f = &mut *fold;
        let gm = fo_gran_map(f, pg, gid, false);
        let mut it = core::mem::MaybeUninit::<CSiftColDeltaPatchIter>::zeroed().assume_init();
        sift_col_delta_patches_all(&mut it, gm.cast());
        !patch_next(&mut it).is_null()
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_gran_state(
    fold: *mut FoldState,
    pg: u64,
    gid: u32,
    dc: *mut u64,
    hl: *mut u64,
    hh: *mut u64,
    co: *mut *mut c_void,
    nc: *mut u32,
) -> bool {
    unsafe {
        sift_pg_cd_phase_visit(5);
        let f = &mut *fold;
        let t = fo_active_trail(f);
        let np = (*t).npages;
        if !sift_tbl_cd_fo_folds_part(fold, pg) || np == 0 {
            *dc = 0;
            *hl = 0;
            *hh = 0;
            sift_pg_base::guard::write_opt(co, ptr::null_mut());
            sift_pg_base::guard::write_opt(nc, 0);
            return false;
        }
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        sift_col_delta_fold_idx_gran_state(SiftColDeltaFoldIdxGranStateArgs {
            x: f.idx,
            gen_id: pos,
            granule_id: gid,
            page_fn: (trail_page_at_cb as *const ()).cast_mut().cast(),
            page_ctx: t.cast(),
            npages: np,
            nrecords: f.nrecords,
            delta_cut: dc,
            hash_lo: hl,
            hash_hi: hh,
            cols_out: co,
            ncols_out: nc,
        })
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_part_dig(fold: *mut FoldState, pg: u64) -> u64 {
    unsafe {
        sift_pg_cd_phase_visit(6);
        let f = &mut *fold;
        let (t, np, pos) = fo_pos_and_trail(f, pg);
        if !sift_tbl_cd_fo_folds_part(fold, pg) || np == 0 {
            return 0;
        }
        sift_col_delta_fold_idx_part_digest(
            f.idx,
            pos,
            (trail_page_at_cb as *const ()).cast_mut().cast(),
            t.cast(),
            np,
            f.nrecords,
        )
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_apply(
    fold: *mut FoldState,
    pg: u64,
    gid: u32,
    r0: u32,
    rows: *mut c_void,
    rel_ext: *mut *mut CSiftExtent,
    nrel: *mut c_int,
) {
    unsafe {
        if !sift_tbl_cd_fo_folds_part(fold, pg) {
            return;
        }
        let f = &mut *fold;
        let nrows = (*rows.cast::<crate::types::CRowBuf>()).n.max(0) as u32;
        if nrows == 0 {
            return;
        }
        let apply_gm = |f: &mut FoldState, gm: *const c_void| {
            if gm.is_null() {
                return;
            }
            let mut it = core::mem::MaybeUninit::<CSiftColDeltaPatchIter>::zeroed().assume_init();
            sift_col_delta_patches_all(&mut it, gm.cast());
            sift_pg_cd_fo_apply_gran(crate::leaf::cd_fold::CdFoApplyGranArgs {
                rel: f.rel,
                store_p: f.store,
                cx: f.cx,
                parts_p: f.parts.cast(),
                nparts: f.nparts,
                part_id: f.trail.part_id,
                pg,
                r0,
                it: &mut it,
                rows_p: rows.cast(),
                rel_ext,
                nrel,
                remap_gen: &mut f.remap_gen,
                remap: &mut f.remap,
            });
        };
        let (t, np, pos) = fo_pos_and_trail(f, pg);
        let gpatches = sift_rs_fold_idx_gran_patches(f.idx, pos, gid);
        if np > 0 && gpatches > sift_table_f2::col_delta::FOLD_WIN_MAX_PATCHES {
            // Bound fold-window scratch memory on dense granules by applying patches in
            // row-ordinal slices of <= FOLD_WIN_MAX_PATCHES and resetting wcx afterward.
            let est_rows = r0.saturating_add(nrows).max(8192);
            let step = ((u64::from(est_rows)
                * u64::from(sift_table_f2::col_delta::FOLD_WIN_MAX_PATCHES))
                / u64::from(gpatches))
            .clamp(128, 2048) as u32;
            let end = r0.saturating_add(nrows);
            let mut lo = r0;
            while lo < end {
                let hi = lo.saturating_add(step).min(end);
                let gm = sift_col_delta_fold_idx_gran_slice(
                    SiftColDeltaFoldIdxGranArgs {
                        x: f.idx,
                        gen_id: pos,
                        granule_id: gid,
                        page_fn: (trail_page_at_cb as *const ()).cast_mut().cast(),
                        page_ctx: t.cast(),
                        npages: np,
                        nrecords: f.nrecords,
                        tid_remap_only: false,
                    },
                    lo,
                    hi,
                );
                apply_gm(f, gm);
                lo = hi;
            }
            sift_col_delta_fold_idx_reset(f.idx);
            return;
        }
        let gm = fo_gran_map(f, pg, gid, false);
        apply_gm(f, gm);
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_row_tids(
    fold: *mut FoldState,
    pg: u64,
    gid: u32,
    tids: *mut u64,
    n: u32,
) {
    unsafe {
        if !sift_tbl_cd_fo_folds_part(fold, pg) {
            return;
        }
        let f = &mut *fold;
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
    unsafe {
        sift_pg_cd_phase_visit(7);
        let mut found = false;
        pg_global::result(|| sift_rs_fold_store_lookup(c.cast(), tid, pg, g, r, &mut found));
        found
    }
}
pub unsafe fn fo_carry_plan(
    f: &mut FoldState,
    pid: u64,
    out: *const c_void,
    nout: c_int,
    plan: &CSiftColDeltaCompactPlan,
    src: &CSiftColDeltaPageSource,
    next: CFullTransactionId,
) -> bool {
    unsafe {
        sift_pg_cd_phase_visit(8);
        if !plan.want.is_null() {
            let mut id = 0u32;
            loop {
                let mut want = [0u64; SIFT_FOLD_PAGE_ITEMS];
                let (mut nwant, mut next_id) = (0, 0u32);
                sift_pg_cd_phase_visit(9);
                pg_result(f.rel, || {
                    sift_rs_fold_store_leaf_keys(
                        plan.want.cast(),
                        id,
                        want.as_mut_ptr(),
                        SIFT_FOLD_PAGE_ITEMS as c_int,
                        &mut nwant,
                        &mut next_id,
                    )
                });
                let (mut pl, mut npl, mut twice) = (ptr::null_mut(), 0, false);
                sift_pg_cd_fo_place_leaf(crate::leaf::cd_fold::CdFoPlaceLeafArgs {
                    rel: f.rel,
                    pid,
                    out_p: out.cast(),
                    nout,
                    want: want.as_ptr(),
                    nwant,
                    out_pl: &mut pl,
                    out_npl: &mut npl,
                    out_twice: &mut twice,
                });
                let mut leaf_dup = false;
                pg_result(f.rel, || {
                    sift_rs_fold_store_leaf_apply(
                        plan.want.cast(),
                        id,
                        opt_slice(pl.cast(), npl.max(0) as usize),
                        &mut leaf_dup,
                    )
                });
                sift_pg_base::guard::free_opt(pl);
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
pub unsafe extern "C" fn sift_tbl_cd_fo_finish(fold: *mut FoldState, pub_ok: bool, ho: u32) {
    unsafe {
        let f = &mut *fold;
        if !f.out.is_null() {
            let d = sift_col_delta_chain_out_disk(f.out);
            if pub_ok {
                sift_col_delta_disk_finish(d);
            } else {
                sift_pg_cd_fo_finish_disk(d.cast(), false, ho);
                sift_col_delta_disk_abort(d);
            }
            sift_col_delta_chain_out_free(f.out);
            f.out = ptr::null_mut();
        }
        trail_free(&mut f.pre);
    }
}
