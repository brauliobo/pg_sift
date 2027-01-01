use super::fold_idx::{FoldWindow, sift_rs_fold_idx_gran_digest, sift_rs_fold_idx_gran_state_from_gm};
use crate::cd::api::sift_col_delta_sorted_gens;
use crate::cd::api_io::CSiftColDeltaDiskReader;
use crate::cd::compact::{CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource};
use crate::cd::dir_cov_pg::{CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftExtent};
use crate::cd::fold_engine::sift_rs_fold_open_scan;
use crate::cd::fold_idx::{
    SiftRsFoldIdx, sift_col_delta_fold_idx_has_part, sift_rs_fold_apply_row_tids, sift_rs_fold_idx_gran_patches,
};
use crate::host::sift_r3_mcxt_current;
use crate::types::CSiftColDeltaGranMap;

use crate::cd::orch::CarryChain;
use crate::cd::trail::{sift_rs_trail_open, sift_rs_trail_read_page};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::host::{patch_next, sift_col_delta_patches_all};
use crate::rows::FoldRows;
use crate::types::CSiftColDeltaPatchIter;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;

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
    pub rs: sift_table_f2::col_delta::trail::TrailState,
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
            reader: CSiftColDeltaPageReader { read: dummy_read, read_dir: dummy_read, ctx: ptr::null_mut() },
            rs: Default::default(),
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
    pub hz: CSiftColDeltaHorizon,
    pub gens: Vec<u64>,
    pub parts: *mut c_void,
    pub nparts: c_int,
    pub cx: *mut sift_abi::HostMemCtx,
    pub trail: Trail,
    pub nrecords: u32,
    pub delta_cut: u64,
    pub idx: Option<SiftRsFoldIdx>,
    pub folded_leaf: Vec<bool>,
    pub has_folds: bool,
    pub scales: Option<(u64, Vec<i16>)>,
    pub pre_entry: *mut c_void,
    pub pre: Trail,
    pub pre_live: Vec<u64>,
    pub out: Option<CarryChain>,

    pub stripped: u64,
}
use crate::leaf::cd_disk::{sift_col_delta_safe_cddir_entries, sift_col_delta_safe_cddir_open};
use crate::leaf::cd_exec::sift_col_delta_disk_reader;
pub use crate::leaf::cd_fold::cd_corrupt_why as sift_pg_cd_corrupt_why;

pub use crate::leaf::cd_fold::cd_fo_apply_gran as sift_pg_cd_fo_apply_gran;
pub use crate::leaf::cd_fold::cd_fo_commit_edit as sift_pg_cd_fo_commit_edit;
pub use crate::leaf::cd_fold::cd_fo_env_open as sift_pg_cd_fo_env_open;
pub use crate::leaf::cd_fold::cd_fo_finish_disk as sift_pg_cd_fo_finish_disk;
pub use crate::leaf::cd_fold::cd_fo_hz_reinit as sift_pg_cd_fo_hz_reinit;

pub use crate::leaf::cd_fold::cd_fo_place_leaf as sift_pg_cd_fo_place_leaf;
pub use crate::leaf::cd_fold::cd_fo_prepare_check as sift_pg_cd_fo_prepare_check;
pub use crate::leaf::cd_fold::cd_fold_due as sift_pg_cd_fold_due;
pub use crate::leaf::cd_fold::cd_gc_commit_empty as sift_pg_cd_gc_commit_empty;
pub use crate::leaf::cd_fold::cd_gc_replace_segment as sift_pg_cd_gc_replace_segment;
pub use crate::leaf::cd_fold::cd_holdoff as sift_pg_cd_holdoff;
pub use crate::leaf::cd_fold::cd_horizon;
pub use crate::leaf::cd_fold::cd_manifest_read_cd as sift_pg_cd_manifest_read_cd;
pub use crate::leaf::cd_fold::cd_phase_visit as sift_pg_cd_phase_visit;
pub use crate::leaf::cd_fold::cd_read_next_fxid as sift_pg_cd_read_next_fxid;
pub use crate::leaf::cd_fold::cd_rel_is_index as sift_pg_cd_rel_is_index;
#[cfg(feature = "testing")]
pub use crate::leaf::cd_fold::cd_test_classify_bytes as sift_pg_cd_test_classify_bytes;
pub use crate::leaf::cd_fold::cd_xlog_pages_written as sift_pg_cd_xlog_pages_written;
pub fn trail_free(t: &mut Trail) {
    t.rs.pages.clear();
    t.rs.dir_blks.clear();
    t.npages = 0;
    t.last_page = ptr::null();
}
impl Trail {
    unsafe fn finish(
        &mut self,
        rel: *mut HostRel,
        pid: u64,
        a: CSiftColDeltaAnchor,
        pre: Option<&Trail>,
        why: *const c_char,
        dir: (*mut CSiftColDeltaDirEntry, *mut u32, c_int),
    ) -> bool {
        let t = self;
        let (ent, dir_blks, ndir) = dir;
        unsafe {
            t.rel = rel;
            t.part_id = pid;
            t.disk =
                CSiftColDeltaDiskReader { rel, part_id: pid as u32, snap_manifest_ver: 0, head_mask: ptr::null_mut() };
            t.reader = sift_col_delta_disk_reader(&mut t.disk);
            if !why.is_null() {
                sift_pg_cd_corrupt_why(&*rel, core::ffi::CStr::from_ptr(why), pid);
            }
            let mut rs_why = ptr::null();
            let pre_rs = pre.map(|p| &p.rs);
            let blks_slice = sift_pg_base::guard::opt_slice(dir_blks, ndir.max(0) as usize);
            pg_result(rel, || {
                let (handle, why) = sift_rs_trail_open(
                    pid,
                    &a,
                    (!ent.is_null()).then(|| sift_pg_base::guard::opt_slice(ent, a.npages as usize)),
                    blks_slice,
                    pre_rs,
                    &t.reader,
                )?;
                t.rs = handle;
                rs_why = why.map_or(ptr::null(), |w| w.as_ptr());
                Ok(())
            });
            sift_pg_base::guard::free_opt(ent);
            sift_pg_base::guard::free_opt(dir_blks);
            if !rs_why.is_null() {
                sift_pg_cd_corrupt_why(&*rel, core::ffi::CStr::from_ptr(rs_why), pid);
            }
            t.npages = t.rs.pages.len() as c_int;
        }
        true
    }
}
pub unsafe fn trail_open_anchor(
    t: &mut Trail,
    rel: &HostRel,
    pid: u64,
    a: CSiftColDeltaAnchor,
    pre: Option<&Trail>,
) -> bool {
    *t = Trail::default();
    if a.delta_head_blkno == u32::MAX || a.npages == 0 {
        return false;
    }
    unsafe {
        let dir =
            crate::common::tbl_pg_val(rel.as_ptr(), || sift_col_delta_safe_cddir_entries(&*rel.as_ptr(), pid, &a));
        t.finish(rel.as_ptr(), pid, a, pre, dir.why, (dir.entries, dir.dir_blks, dir.ndir))
    }
}
pub unsafe fn trail_open(t: &mut Trail, rel: &HostRel, entry: *const c_void, pre: Option<&Trail>) -> bool {
    *t = Trail::default();
    unsafe {
        let e = &*entry.cast::<crate::types::CSiftPartitionEntry>();
        let Some((a, dir)) =
            crate::common::tbl_pg_val(rel.as_ptr(), || sift_col_delta_safe_cddir_open(&*rel.as_ptr(), e))
        else {
            return false;
        };
        a.delta_head_blkno != u32::MAX
            && a.npages > 0
            && t.finish(rel.as_ptr(), e.part_id, a, pre, dir.why, (dir.entries, dir.dir_blks, dir.ndir))
    }
}
pub unsafe extern "C" fn trail_page_at_cb(ctx: *mut c_void, i: c_int, fs: *mut u32, nr: *mut u32) -> *const c_char {
    unsafe {
        let t_ptr = ctx.cast::<Trail>();
        let t = &mut *t_ptr;
        let (rel, part_id) = (t.rel, t.part_id);
        let pr = crate::common::tbl_pg_val(rel, || sift_rs_trail_read_page(&mut t.rs, i, &t.reader));
        sift_pg_base::guard::write_opt(nr, pr.nrec);
        sift_pg_base::guard::write_opt(fs, pr.first_seq);
        if !pr.why.is_null() {
            sift_pg_cd_corrupt_why(&*rel, core::ffi::CStr::from_ptr(pr.why), part_id);
        }
        (*t_ptr).last_page = pr.page;
        pr.page
    }
}
pub unsafe extern "C" fn trail_page_cb(ctx: *mut c_void, i: c_int, nr: *mut u32) -> *const c_char {
    unsafe { trail_page_at_cb(ctx, i, ptr::null_mut(), nr) }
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
    unsafe {
        let env = sift_pg_base::pg::entry::run(rel, || {
            Ok(sift_pg_cd_fo_env_open(&*rel, crate::guard::opt_slice(parts.cast(), np.max(0) as usize), hz)?)
        });
        let f_ptr = (|| {
            let mut gvec = crate::guard::opt_slice(gens, ng.max(0) as usize).to_vec();
            gvec.sort_unstable();
            Box::into_raw(Box::new(FoldState {
                rel,
                store: env.store,
                hz: env.hz,
                gens: gvec,
                parts: env.parts.cast(),
                nparts: np,
                cx: env.cx,
                trail: Trail::default(),
                nrecords: 0,
                delta_cut: 0,
                idx: None,
                folded_leaf: vec![false; env.ncols.max(1) as usize],
                has_folds: false,
                scales: None,
                pre_entry: env.pre_entry.cast(),
                pre: Trail::default(),
                pre_live: Vec::new(),
                out: None,
                stripped: 0,
            }))
        })();
        // Register the MemoryContext drop callback before any diverging PG call
        // so `FoldState` (and its owned `Vec`s / `Trail`s) cannot leak on `ereport`.
        pg_result(rel, || {
            sift_pg_base::pg::mcxt::register_owned_wrap(sift_r3_mcxt_current(), f_ptr.cast(), fold_state_drop)
                .map(|_| ())
        });
        if trail_open(&mut (*f_ptr).trail, &*rel, e, None) {
            let live = sift_col_delta_sorted_gens(
                crate::guard::opt_slice(parts.cast::<sift_pg_base::abi::CSiftPartDesc>(), np.max(0) as usize)
                    .iter()
                    .map(|p| p.part_gen),
            );
            let mut why = None;
            let f = &mut *f_ptr;
            f.idx = Some(SiftRsFoldIdx::new(&f.gens, f.trail.npages.max(0) as usize));
            pg_result(rel, || {
                let (has, cut, nrecords, reason) = sift_rs_fold_open_scan(
                    &mut f.trail,
                    &f.gens,
                    &live,
                    &f.hz,
                    f.idx.as_mut(),
                    &mut f.folded_leaf[..env.ncols.max(0) as usize],
                    &*f.store,
                )?;
                f.has_folds = has;
                f.delta_cut = cut;
                f.nrecords = nrecords;
                why = reason;
                Ok(())
            });

            if let Some(why) = why {
                sift_pg_cd_corrupt_why(&*rel, why, (*e.cast::<crate::types::CSiftPartitionEntry>()).part_id);
            }
        }
        f_ptr.cast()
    }
}
unsafe extern "C" fn fold_state_drop(ptr: *mut c_void) {
    unsafe {
        if let Some(mut f) = sift_pg_base::guard::take_raw_box(ptr.cast::<FoldState>()) {
            trail_free(&mut f.trail);
            trail_free(&mut f.pre);
        }
    }
}
pub unsafe extern "C" fn dummy_hz(_: *mut crate::types::CXidHorizonCache, _: u32, _: *mut u64) -> c_int {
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
        if !f.has_folds || f.idx.is_none() {
            return false;
        }
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        sift_col_delta_fold_idx_has_part(f.idx.as_ref(), pos)
    }
}
fn active_trail<'a>(trail: &'a mut Trail, pre: &'a mut Trail) -> &'a mut Trail {
    if trail.npages > 0 { trail } else { pre }
}
unsafe fn fo_gran_map(f: &mut FoldState, pg: u64, gid: u32, tids_only: bool) -> Option<&CSiftColDeltaGranMap> {
    let gen_idx = f.gens.partition_point(|&x| x < pg) as c_int;
    let t = active_trail(&mut f.trail, &mut f.pre);
    if t.npages <= 0 {
        return None;
    }
    unsafe {
        f.idx.as_mut()?.granule(
            &*f.cx,
            t,
            FoldWindow { gen_idx, granule_id: gid, nrecords: f.nrecords, tid_remap_only: tids_only },
            None,
        )
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_folds_gran(fold: *mut FoldState, pg: u64, gid: u32) -> bool {
    unsafe {
        if !sift_tbl_cd_fo_folds_part(fold, pg) {
            return false;
        }
        let f = &mut *fold;
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        let np = active_trail(&mut f.trail, &mut f.pre).npages;
        if np > 0 && sift_rs_fold_idx_gran_patches(f.idx.as_ref(), pos, gid) > 0 {
            return true;
        }
        let Some(gm) = fo_gran_map(f, pg, gid, false) else {
            return false;
        };
        let mut it = <CSiftColDeltaPatchIter as sift_pg_base::zero::FromZeros>::new_zeroed();
        sift_col_delta_patches_all(&mut it, gm);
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
        let digest = if sift_tbl_cd_fo_folds_part(fold, pg) {
            let gm = fo_gran_map(&mut *fold, pg, gid, false);
            sift_pg_cd_phase_visit(4);
            gm.and_then(|gm| sift_rs_fold_idx_gran_state_from_gm(gm))
        } else {
            None
        };
        let found = digest.is_some();
        let d = digest.unwrap_or_default();
        dc.write(d.cut);
        hl.write(d.lo);
        hh.write(d.hi);
        if !co.is_null() && !nc.is_null() {
            nc.write(d.cols.len() as u32);
            co.write(if d.cols.is_empty() {
                ptr::null_mut()
            } else {
                sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), move |out| {
                    *out = sift_pg_base::pg::mem::alloc_slice_current(&d.cols)?.cast();
                    Ok(())
                })
            });
        } else {
            sift_pg_base::guard::write_opt(co, ptr::null_mut());
            sift_pg_base::guard::write_opt(nc, 0);
        }
        found
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_part_dig(fold: *mut FoldState, pg: u64) -> u64 {
    unsafe {
        sift_pg_cd_phase_visit(6);
        if !sift_tbl_cd_fo_folds_part(fold, pg) {
            return 0;
        }
        let f = &mut *fold;
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        if active_trail(&mut f.trail, &mut f.pre).npages <= 0 {
            return 0;
        }
        sift_pg_cd_phase_visit(3);
        let n = f.idx.as_ref().map_or(0, |idx| idx.ngranules(pos));
        (0..n).fold(0u64, |sum, g| sum.wrapping_add(sift_rs_fold_idx_gran_digest(g, fo_gran_map(f, pg, g, false))))
    }
}
pub unsafe fn sift_tbl_cd_fo_apply(
    fold: *mut FoldState,
    pg: u64,
    gid: u32,
    r0: u32,
    rows: &mut dyn FoldRows,
    rel_ext: *mut *mut CSiftExtent,
    nrel: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let nrows = rows.count() as u32;
        if nrows == 0 || !sift_tbl_cd_fo_folds_part(fold, pg) {
            return Ok(());
        }
        let f = &mut *fold;
        let pos = f.gens.partition_point(|&x| x < pg) as c_int;
        let part_id = f.trail.part_id;
        let trail = active_trail(&mut f.trail, &mut f.pre);
        let np = trail.npages;
        let gpatches = sift_rs_fold_idx_gran_patches(f.idx.as_ref(), pos, gid);
        let Some(idx) = f.idx.as_mut() else {
            return Ok(());
        };
        let mut apply_gm = |rows_range| {
            if np <= 0 {
                return Ok(());
            }
            let Some(gm) = idx.granule(
                &*f.cx,
                trail,
                FoldWindow { gen_idx: pos, granule_id: gid, nrecords: f.nrecords, tid_remap_only: false },
                rows_range,
            ) else {
                return Ok(());
            };
            let mut it = <CSiftColDeltaPatchIter as sift_pg_base::zero::FromZeros>::new_zeroed();
            sift_col_delta_patches_all(&mut it, gm);
            sift_pg_cd_fo_apply_gran(crate::leaf::cd_fold::CdFoApplyGranReq {
                rel: f.rel,
                store: &*f.store,
                cx: f.cx,
                parts: crate::guard::opt_slice(f.parts.cast(), f.nparts.max(0) as usize),
                part_id,
                pg,
                r0,
                it: &mut it,
                rows,
                rel_ext,
                nrel,
                scales: &mut f.scales,
            })
        };
        if np > 0 && gpatches > sift_table_f2::col_delta::FOLD_WIN_MAX_PATCHES {
            // Bound fold-window scratch memory on dense granules by applying patches in
            // row-ordinal slices of <= FOLD_WIN_MAX_PATCHES and resetting wcx afterward.
            let est_rows = r0.saturating_add(nrows).max(8192);
            let step = ((u64::from(est_rows) * u64::from(sift_table_f2::col_delta::FOLD_WIN_MAX_PATCHES))
                / u64::from(gpatches))
            .clamp(128, 2048) as u32;
            let end = r0.saturating_add(nrows);
            for lo in (r0..end).step_by(step as usize) {
                let hi = lo.saturating_add(step).min(end);
                apply_gm(Some(lo..hi))?;
            }
            idx.reset();
            return Ok(());
        }
        apply_gm(None)
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_row_tids(fold: *mut FoldState, pg: u64, gid: u32, tids: *mut u64, n: u32) {
    unsafe {
        if !sift_tbl_cd_fo_folds_part(fold, pg) {
            return;
        }
        let f = &mut *fold;
        if let Some(gm) = fo_gran_map(f, pg, gid, true) {
            sift_rs_fold_apply_row_tids(gm, crate::guard::opt_slice_mut(tids, n as usize));
        }
    }
}
pub unsafe fn fo_carry_plan(
    f: &mut FoldState,
    pid: u64,
    out_parts: &[sift_pg_base::abi::sift_types::CSiftPartDesc],
    plan: &mut CSiftColDeltaCompactPlan,
    src: &CSiftColDeltaPageSource,
    next: CFullTransactionId,
) -> bool {
    unsafe {
        sift_pg_cd_phase_visit(8);
        if let Some(store) = plan.want.as_mut() {
            let placed = crate::common::tbl_pg_val(f.rel, || {
                let mut id = 0;
                loop {
                    sift_pg_cd_phase_visit(9);
                    let (want, next_id) = store.leaf_keys(id)?;
                    let mut pl_buf = [crate::cd::bridge::CPlaced::default(); SIFT_FOLD_PAGE_ITEMS];
                    let (npl, twice) = sift_pg_cd_fo_place_leaf(&*f.rel, pid, out_parts, &want, &mut pl_buf)?;
                    if twice || store.leaf_apply_placed(id, &mut pl_buf[..npl])? {
                        return Ok(false);
                    }
                    id = next_id;
                    if id == 0 {
                        return Ok(true);
                    }
                }
            });
            if !placed {
                return false;
            }
        }
        let Some(output) = f.out.as_mut() else {
            return false;
        };
        output.feed(&plan.fate, src, next, plan.want.as_mut());
        true
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_finish(fold: *mut FoldState, pub_ok: bool, ho: u32) {
    unsafe {
        let f = &mut *fold;
        if let Some(mut output) = f.out.take() {
            if !pub_ok {
                sift_pg_cd_fo_finish_disk(output.disk(), ho);
            }
            output.finish(pub_ok);
        }
        trail_free(&mut f.pre);
    }
}
