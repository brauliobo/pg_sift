use crate::cd::api::{sift_col_delta_compact_stream, sift_col_delta_sorted_gens};
use crate::host::sift_manifest_read_parts;

use crate::cd::bridge::sift_rs_all_gens_present_sorted;
use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaCompactPlan, CSiftColDeltaHorizon, CSiftColDeltaPageSource,
    sift_col_delta_carry_begin, sift_rs_col_delta_carry_end, sift_rs_col_delta_carry_feed,
};

use crate::cd::dir_cov_pg::{CSiftExtent, sift_cddir_page_span};
use crate::cd::fold::CSiftColDeltaGc;
use crate::cd::fold_engine::sift_rs_cdfo_fold_gens_collect;
#[cfg(feature = "testing")]
use crate::cd::fold_orch::sift_pg_cd_test_classify_bytes;
use crate::cd::fold_orch::{
    FoldState, Trail, cd_horizon, dummy_hz, fo_carry_plan, sift_pg_cd_corrupt_why, sift_pg_cd_fo_commit_edit,
    sift_pg_cd_fo_hz_reinit, sift_pg_cd_fo_prepare_check, sift_pg_cd_fold_due, sift_pg_cd_gc_commit_empty,
    sift_pg_cd_gc_replace_segment, sift_pg_cd_holdoff, sift_pg_cd_manifest_read_cd, sift_pg_cd_read_next_fxid,
    sift_pg_cd_rel_is_index, sift_pg_cd_xlog_pages_written, sift_tbl_cd_fo_finish, trail_free, trail_open,
    trail_open_anchor, trail_page_cb,
};
use crate::cd::orch::CarryChain;
use crate::cd::trail::{sift_rs_trail_extents, sift_rs_trail_read_page};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::init_page_recs;
use crate::host::{sift_col_delta_recs_next, sift_f2d_read_next_fxid};
use crate::leaf::lock::xid_fxid_at;
use crate::types::CSiftPartitionEntry;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::xid::fxid_older;
use sift_f2_l0::wire::xid_is_valid;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_pg_base::c::sift_host_free;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_core::sys::common::CFullTransactionId;
use sift_table_f2::col_delta::fold_engine::{GcPassHost, run_gc_pass};
/* ---- GC, min_xid, fold_gens_collect, test_delta_maintenance ---- */
struct GcHostCtx<'a> {
    rel: *mut HostRel,
    pid: u64,
    ofx: u64,
    klo: &'a [u8; 40],
    e: CSiftPartitionEntry,
    t: Trail,
    npages: c_int,
    plan: CSiftColDeltaCompactPlan,
    parts: *mut c_void,
    live: Vec<u64>,
    np: c_int,
    hz: CSiftColDeltaHorizon,
    shrink_prefix: CSiftColDeltaAnchor,
}
impl GcPassHost for GcHostCtx<'_> {
    fn try_lock_compact(&mut self) -> Result<bool, sift_host::SiftError> {
        unsafe { Ok(PartLock::Compact.of(&*self.rel, self.pid).try_acquire(LockMode::EXCLUSIVE)?) }
    }
    fn lock_change(&mut self) -> Result<(), sift_host::SiftError> {
        unsafe { Ok(PartLock::Change.of(&*self.rel, self.pid).acquire(LockMode::EXCLUSIVE)?) }
    }
    fn unlock_both(&mut self) {
        unsafe {
            PartLock::Change.of(&*self.rel, self.pid).release(LockMode::EXCLUSIVE);
            PartLock::Compact.of(&*self.rel, self.pid).release(LockMode::EXCLUSIVE);
        }
    }
    fn open_trail(&mut self) -> Result<bool, sift_host::SiftError> {
        unsafe {
            self.e = crate::cd::io::sift_rs_col_delta_fresh_entry(&*self.rel, self.pid, self.klo)?;
            Ok(trail_open(&mut self.t, &*self.rel, ptr::from_ref(&self.e).cast(), None))
        }
    }
    fn close_trail(&mut self) {
        unsafe {
            let g = self;
            trail_free(&mut g.t);
            g.live.clear();
            if !g.parts.is_null() {
                sift_host_free(g.parts);
                g.parts = ptr::null_mut();
            }
        }
    }
    fn build_plan(&mut self) -> Result<(u32, u64, u32), sift_host::SiftError> {
        unsafe {
            let g = self;
            g.npages = g.t.npages;
            let src = CSiftColDeltaPageSource {
                ctx: ptr::from_mut(&mut g.t).cast(),
                npages: g.npages,
                page: trail_page_cb,
                skip: 0,
            };
            g.parts =
                sift_manifest_read_parts(sift_pg_base::pg::held(g.rel), ptr::from_ref(&g.e).cast(), &mut g.np).cast();
            g.live = sift_col_delta_sorted_gens(
                opt_slice(g.parts.cast::<sift_pg_base::abi::CSiftPartDesc>(), g.np.max(0) as usize)
                    .iter()
                    .map(|p| p.part_gen),
            );
            g.hz = cd_horizon(CFullTransactionId { value: g.ofx })?;
            let freeze = sift_pg_cd_rel_is_index(&*g.rel);
            crate::cd::compact::sift_rs_col_delta_compact_stream(
                &src,
                &[],
                &g.live,
                &g.hz,
                u32::MAX,
                freeze,
                &mut g.plan,
            )?;
            Ok((g.plan.ncarry as u32, g.plan.stripped, g.plan.ndropped as u32))
        }
    }
    fn free_plan(&mut self) {
        self.plan = Default::default();
    }
    fn commit_drop_chain(&mut self) -> Result<(), sift_host::SiftError> {
        unsafe {
            let rl = sift_rs_trail_extents(&self.t.rs, 0, usize::MAX);
            sift_pg_cd_gc_commit_empty(&*self.rel, self.pid, &self.e, &rl, &self.t.rs.dir_blks);
            Ok(())
        }
    }
    fn replace_full(&mut self) -> Result<(), sift_host::SiftError> {
        unsafe {
            let none = CSiftColDeltaAnchor { delta_head_blkno: u32::MAX, ..Default::default() };
            sift_pg_cd_gc_replace_segment(&*self.rel, &self.e, &mut self.t, self.npages, &self.plan, &none);
            Ok(())
        }
    }
    fn prepare_shrink_segment(&mut self) -> Result<Option<(i32, i32)>, sift_host::SiftError> {
        unsafe {
            let g = self;
            let mut pages = 0;
            g.shrink_prefix = CSiftColDeltaAnchor { delta_head_blkno: u32::MAX, ..Default::default() };
            let ndir = g.t.rs.dir_blks.len();
            if ndir > 1 {
                let mut lo = 0;
                let mut hi = 0;
                let mut dir_pg: [c_char; 8192] = [0; 8192];
                let blk0 = g.t.rs.dir_blks[0];
                let mut why = (g.t.reader.read_dir)(g.t.reader.ctx, blk0, dir_pg.as_mut_ptr());
                if why.is_null() {
                    why = sift_cddir_page_span(dir_pg.as_ptr(), g.t.npages, true, &mut lo, &mut hi);
                }
                if !why.is_null() {
                    sift_pg_cd_corrupt_why(&*g.rel, core::ffi::CStr::from_ptr(why), g.pid);
                }
                g.t.rs.from = lo.max(0) as usize;
                g.shrink_prefix = sift_pg_cd_manifest_read_cd(&*g.rel, &g.e);
                g.shrink_prefix.delta_head_blkno = g.t.rs.dir_blks[1];
                g.shrink_prefix.npages = lo as u16;
                g.npages = hi - lo;
                g.plan = Default::default();
                crate::cd::compact::sift_rs_col_delta_compact_stream(
                    &CSiftColDeltaPageSource {
                        ctx: ptr::from_mut(&mut g.t).cast(),
                        npages: g.npages,
                        page: trail_page_cb,
                        skip: 0,
                    },
                    &[],
                    &g.live,
                    &g.hz,
                    u32::MAX,
                    false,
                    &mut g.plan,
                )?;
                if g.plan.ndropped == 0 {
                    return Ok(None);
                }
            }
            let mut carry = sift_col_delta_carry_begin();
            let mut count = |_: &mut CSiftColDeltaBatch| {
                pages += 1;
                Ok(())
            };
            let next_fxid = sift_pg_cd_read_next_fxid().value;
            let src = CSiftColDeltaPageSource {
                ctx: ptr::from_mut(&mut g.t).cast(),
                npages: g.npages,
                page: trail_page_cb,
                skip: 0,
            };
            sift_rs_col_delta_carry_feed(&mut count, &mut carry, &g.plan.fate, &src, next_fxid, None)?;
            sift_rs_col_delta_carry_end(&mut count, carry)?;
            Ok(Some((g.npages, pages)))
        }
    }
    fn replace_shrunk(&mut self) -> Result<(), sift_host::SiftError> {
        unsafe {
            sift_pg_cd_gc_replace_segment(
                &*self.rel,
                &self.e,
                &mut self.t,
                self.npages,
                &self.plan,
                &self.shrink_prefix,
            );
            Ok(())
        }
    }
    fn xlog_pages_written(&self) -> u64 {
        sift_pg_cd_xlog_pages_written()
    }
}
pub unsafe fn sift_rs_col_delta_gc(
    rel: &HostRel,
    pid: u64,
    klo: &[u8; 40],
    ofx: u64,
) -> Result<CSiftColDeltaGc, sift_host::SiftError> {
    let mut g = GcHostCtx {
        rel: rel.as_ptr(),
        pid,
        ofx,
        klo,
        e: sift_pg_base::zero::FromZeros::new_zeroed(),
        t: crate::cd::fold_orch::Trail::default(),
        npages: 0,
        plan: CSiftColDeltaCompactPlan::default(),
        parts: ptr::null_mut(),
        live: Vec::new(),
        np: 0,

        hz: CSiftColDeltaHorizon { ctx: ptr::null_mut(), status: dummy_hz },
        shrink_prefix: crate::cd::xlog::CSiftColDeltaAnchor::default(),
    };
    let (gone, bytes_written) = run_gc_pass(&mut g)?;
    Ok(CSiftColDeltaGc { gone, bytes_written })
}
/// Oldest writer of the column deltas of a partition, 0 without one, or `None` when a page does not tell.
pub unsafe fn sift_rs_col_delta_oldest(
    rel: &HostRel,
    entry: *const c_void,
) -> Result<Option<u64>, sift_host::SiftError> {
    unsafe {
        let mut t = Trail::default();
        if !trail_open(&mut t, rel, entry, None) {
            return Ok(Some(0));
        }
        let info = &t.rs;
        let oldest = if info.min_xid_hidden { oldest_record_writer(&mut t) } else { Ok(Some(info.min_xid)) };
        trail_free(&mut t);
        oldest
    }
}
unsafe fn oldest_record_writer(t: &mut Trail) -> Result<Option<u64>, sift_host::SiftError> {
    let mut oldest = 0;
    for i in 0..t.npages {
        unsafe {
            let read = sift_rs_trail_read_page(&mut t.rs, i, &t.reader)?;
            if !read.why.is_null() {
                return Ok(None);
            }
            let (_, mut it) = init_page_recs(read.page, true);
            let (mut rec, mut h) = (ptr::null(), SiftColDeltaEntryHdr::default());
            while sift_col_delta_recs_next(&mut it, &mut rec, &mut h) {
                if !xid_is_valid(h.xmin) {
                    return Ok(None);
                }
                oldest = fxid_older(oldest, xid_fxid_at(sift_f2d_read_next_fxid(), h.xmin));
            }
            if it.p < it.end {
                return Ok(None);
            }
        }
    }
    Ok(Some(oldest))
}
pub unsafe fn cdfo_fold_gens_collect_rs(
    rel: &HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
    parts: &[sift_f2_manifest::wire::SiftPartDesc],
    hz_u64: u64,
    fs: bool,
) -> Result<Vec<sift_table_f2::col_delta::fold_engine::FoldDensityItem>, sift_host::SiftError> {
    unsafe {
        let entry = &*ptr::from_ref(entry).cast::<CSiftPartitionEntry>();
        let a = sift_pg_cd_manifest_read_cd(&*rel.as_ptr(), entry);
        let mut t = Trail::default();
        let pid = entry.part_id;
        if (fs || sift_pg_cd_fold_due(&*rel.as_ptr(), a, entry)) && trail_open_anchor(&mut t, rel, pid, a, None) {
            let hz = cd_horizon(CFullTransactionId { value: hz_u64 })?;
            let result = sift_rs_cdfo_fold_gens_collect(&mut t, parts, &hz);
            trail_free(&mut t);
            let (rank, why) = result?;
            if let Some(why) = why {
                sift_pg_cd_corrupt_why(&*rel.as_ptr(), why, pid);
            }
            return Ok(rank);
        }
    }
    Ok(Vec::new())
}
#[cfg(feature = "testing")]
pub unsafe fn sift_tbl_cd_test_classify_entry(
    rel: &HostRel,
    e: *const c_void,
    hz: CFullTransactionId,
) -> Result<i64, sift_host::SiftError> {
    unsafe {
        let mut t = crate::cd::fold_orch::Trail::default();
        if !trail_open(&mut t, rel, e, None) {
            return Ok(0);
        }
        let result = sift_pg_cd_test_classify_bytes(&*rel.as_ptr(), &*e.cast(), hz.value, &mut t);
        trail_free(&mut t);
        result
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_prepare(
    fold: *mut FoldState,
    pid: u64,
    klo: *const u8,
    out: *const c_void,
    nout: c_int,
) {
    unsafe {
        let f = &mut *fold;
        if let Some(idx) = &mut f.idx {
            idx.reset();
        }
        trail_free(&mut f.trail);
        sift_pg_base::pg::frame::pg_result(f.rel, || {
            let entry = crate::cd::io::sift_rs_col_delta_fresh_entry(sift_pg_base::pg::held(f.rel), pid, &*klo.cast())?;
            f.pre_entry.cast::<crate::types::CSiftPartitionEntry>().write(entry);
            Ok(())
        });
        if !trail_open(&mut f.pre, sift_pg_base::pg::held(f.rel), f.pre_entry, None) {
            return;
        }
        let src = CSiftColDeltaPageSource {
            ctx: (&raw mut f.pre).cast(),
            npages: f.pre.npages,
            page: trail_page_cb,
            skip: 0,
        };
        let mut n = 0;
        let parts = sift_manifest_read_parts(sift_pg_base::pg::held(f.rel), f.pre_entry.cast(), &mut n);
        f.pre_live = sift_col_delta_sorted_gens(
            opt_slice(parts.cast::<sift_pg_base::abi::CSiftPartDesc>(), n.max(0) as usize).iter().map(|p| p.part_gen),
        );
        sift_pg_base::guard::free_opt(parts);
        sift_pg_cd_fo_hz_reinit(&mut *f.hz.ctx);
        let mut plan = CSiftColDeltaCompactPlan::default();
        sift_col_delta_compact_stream(&src, &f.gens, &f.pre_live, &f.hz, f.nrecords, false, &mut plan);
        if plan.nfolded == 0 && plan.ndropped == 0 && plan.nwant == 0 {
            drop(plan);
            trail_free(&mut f.pre);
            return;
        }
        f.out = Some(CarryChain::new(&*f.rel, &*f.pre_entry.cast()));
        f.stripped = plan.stripped;
        if !fo_carry_plan(
            f,
            pid,
            opt_slice(out.cast(), nout.max(0) as usize),
            &mut plan,
            &src,
            sift_pg_cd_read_next_fxid(),
        ) {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
        }
        drop(plan);
        sift_pg_cd_fo_prepare_check(f.out.is_some(), f.out.as_ref().map_or(0, |o| o.anchor().npages));
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fo_commit(
    fold: *mut FoldState,
    e: *const c_void,
    parts: *const c_void,
    np: c_int,
    out: *const c_void,
    nout: c_int,
    edit: *mut c_void,
    rel_ext: *mut *mut CSiftExtent,
    nrel: *mut c_int,
    stripped: *mut CFullTransactionId,
) -> bool {
    unsafe {
        let f = &mut *fold;
        let next = sift_pg_cd_read_next_fxid();
        if let Some(idx) = &mut f.idx {
            idx.reset();
        }
        trail_free(&mut f.trail);
        let mut t = crate::cd::fold_orch::Trail::default();
        let pre_ref = if f.out.is_some() { Some(&f.pre) } else { None };
        if !trail_open(&mut t, sift_pg_base::pg::held(f.rel), e, pre_ref) {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
            return true;
        }
        let live = sift_col_delta_sorted_gens(
            opt_slice(parts.cast::<sift_pg_base::abi::CSiftPartDesc>(), np.max(0) as usize).iter().map(|p| p.part_gen),
        );
        let prefix_held = t.rs.prefix_held;
        if f.out.is_some() && (!prefix_held || !sift_rs_all_gens_present_sorted(&f.pre_live, &live)) {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
        }
        sift_pg_cd_fo_hz_reinit(&mut *f.hz.ctx);
        let mut src =
            CSiftColDeltaPageSource { ctx: (&raw mut t).cast(), npages: t.npages, page: trail_page_cb, skip: 0 };
        let mut fl = f.nrecords;
        if f.out.is_some() {
            let t_from = f.pre.npages - 1;
            let skip_n = f.pre.rs.pages.last().map_or(0, |m| m.nrecords);
            t.rs.from = t_from.max(0) as usize;
            src = CSiftColDeltaPageSource {
                ctx: (&raw mut t).cast(),
                npages: t.npages - t_from,
                page: trail_page_cb,
                skip: skip_n,
            };
            fl = 0;
        }
        let mut plan = CSiftColDeltaCompactPlan::default();
        sift_col_delta_compact_stream(&src, &f.gens, &live, &f.hz, fl, false, &mut plan);
        let mut rw = true;
        let mut pl = true;
        if f.out.is_none() && plan.nfolded == 0 && plan.ndropped == 0 && plan.nwant == 0 {
            drop(plan);
            rw = false;
        } else {
            if f.out.is_none() {
                f.out = Some(CarryChain::new(&*f.rel, &*e.cast()));
            }
            f.stripped = f.stripped.max(plan.stripped);
            pl = fo_carry_plan(
                f,
                (*e.cast::<CSiftPartitionEntry>()).part_id,
                opt_slice(out.cast(), nout.max(0) as usize),
                &mut plan,
                &src,
                next,
            );
            t.rs.from = 0;
            drop(plan);
        }

        if !rw || !pl {
            sift_tbl_cd_fo_finish(fold, false, sift_pg_cd_holdoff());
            trail_free(&mut t);
            return pl;
        }
        let Some(output) = f.out.as_mut() else {
            trail_free(&mut t);
            return false;
        };
        output.seal();
        trail_free(&mut f.pre);
        let fr = sift_rs_trail_extents(&t.rs, 0, usize::MAX);
        use sift_pg_base::pg::McxtOps;
        let db = if t.rs.dir_blks.is_empty() {
            ptr::null_mut()
        } else {
            crate::common::tbl_pg_val(f.rel, || {
                Ok((&*sift_pg_base::pg::mcxt_current()).copy_slice(&t.rs.dir_blks)?.into_raw().cast())
            })
        };
        let result = sift_pg_cd_fo_commit_edit(crate::leaf::cd_fold::CdFoCommitEditReq {
            edit_p: edit.cast(),
            na: output.anchor(),
            rel: rel_ext,
            nrel,
            fr: fr.as_ptr(),
            nf: fr.len() as i32,
            db,
            ndir: t.rs.dir_blks.len() as i32,
            stripped,
            f_str: f.stripped,
        });

        drop(live);
        drop(fr);
        trail_free(&mut t);
        drop(t);
        sift_pg_base::pg::error::callback_result(result.map(|()| true))
    }
}
