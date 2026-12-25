//! Direct Rust replacement for `src/host_pg/table_f2_vac_pg.c`.

#[path = "vac_io.rs"]
mod io;
#[path = "vac_io_run.rs"]
mod io_run;
pub(crate) use io::*;
pub(crate) use io_run::*;

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_GRANULE_ROWS, SIFT_PART_FLAG_UNFROZEN};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftPartitionEntry};
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::{sift_fsm_reclaim, sift_fsm_reclaim_exclusive};
use crate::f2_fsm_manifest_ffi::manifest_batch_ffi::{
    sift_manifest_batch_expect, sift_manifest_batch_retire,
};
use crate::f2_fsm_manifest_ffi::mf_io::{CSiftSourceCursor, CSiftSourcePage};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{
    read_parts_vec, sift_source_begin, sift_source_close, sift_source_next,
};
use crate::f2_fsm_manifest_ffi::mf_rt_owners::sift_manifest_batch_put;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{collect_range_inner, find_key_ver_inner};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_fsm_manifest_ffi::pg_io::{
    sift_f2_pg_blk_read_try, sift_f2_pg_buf_unlock_release, sift_f2_pg_col_meta_read_try,
    sift_f2_pg_page_expect_try,
};
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::batch_api::{
    sift_compact_batch_begin, sift_compact_batch_end, sift_compact_batch_publish,
};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::CSiftCompactBatch;
use crate::f2d_storage_ffi::compact_core_ffi::plan_api::sift_compact_plan_rewrites_cut;
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    sift_col_meta_note_ok, sift_f2_compact_policy, sift_f2_scope_refresh, sift_f2_step_budget,
    sift_f2s_bridge_prune, sift_maint_step_active, sift_maint_step_spent,
    sift_pacer_note_lock_yield, sift_standby_safe_horizon,
};
use crate::f2d_storage_ffi::compact_core_ffi::vac_par_api::{CSiftMaintWindow, sift_maint_window};
use crate::f2d_storage_ffi::compact_core_ffi::vac_run_api::{
    sift_f2_pace_reset, sift_f2_vac_can_rewrite, sift_f2_vac_compact_group,
    sift_f2_vac_output_budget, sift_f2_vac_stage_chunk, sift_f2s_bridge_needed,
    sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end, sift_maint_step_begin,
    sift_maint_step_can_write_est, sift_maint_step_end, sift_part_lock_acquire,
    sift_vacuum_rewrite_budget, sift_vacuum_say_deferred,
};
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_chk_mcxt_create_try;
use crate::f2d_storage_ffi::f2_tail_ffi::sift_f2_tail_relocate_ex;
use crate::f2d_storage_ffi::pg_prims::{
    sift_f2_pg_check_interrupts_try, sift_f2_pg_horizon_vac_begin_try,
    sift_f2_pg_vac_delay_point_try, sift_r3_del_manifest_find_entry_try, sift_r3_l0_pace_pay_try,
};
use crate::f2d_storage_ffi::prune_ffi::sift_f2_store_cut;
use crate::f2d_storage_ffi::trampolines_api::sift_part_try_seal;
use crate::f2d_storage_ffi::vac_req_seal_ffi::CSiftCompactGroup;
use crate::f2d_storage_ffi::vac_req_seal_ffi::sift_f2_vac_settle_or_seal_parts;
use crate::ffi_guard;
use crate::flip4_table_f2::lock_api::sift_tbl_rowlock_vacuum_mxid;
use crate::flip4_table_f2::vac_helpers::{
    CSiftVacOrphanBatch, sift_tbl_vacuum_orphan_batch_free, sift_tbl_vacuum_orphan_batch_init,
    sift_tbl_vacuum_tid_limit,
};
use crate::flip4_table_f2::vm_clear_orphan::CSiftVmOrphanSeen;
use crate::guard::host_try;
use crate::r3_col_ffi::compress::sift_colz_thread_fini;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end;
use crate::r3_core_ffi::memtrack::{sift_mem_budget_bytes, sift_mem_trim_os};
use crate::r3_core_ffi::part_lock::sift_part_lock_release;
use crate::r3_core_ffi::worker::sift_worker_paced;
use crate::r3_core_ffi::xid_cache::{
    CXidHorizonCache, sift_xid_horizon_init, sift_xid_horizon_status,
};
use crate::r3_f1_ct_ffi::core_space_ops::sift_maint_standby_streams;
use crate::r3_f2_fm_ffi::fsm_entry_ffi::{sift_fsm_stats_fast, sift_fsm_tail_shrink};
use crate::r3_f2_gp_ffi::del_ops_ffi::sift_del_bulk;
use crate::r3_f2_gp_ffi::delvec_ffi::api::{sift_dv_consolidate, sift_dv_settle_part};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta_exports::sift_r3_dv_refresh_desc;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_settle_due;
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_read_next_fxid;
use crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_r3_pin_granule_tids;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::{sift_f2_pin_cache_off, sift_r3_pin_open};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::l0_api::{
    sift_l0_dir_pages, sift_l0_slab_flush, sift_l0_slab_is_dir,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab::sift_l0_slab_rows;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_flush;
use crate::r3_f2_pc_ffi::tier_step_run::sift_f2_tier_maintain;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};
use crate::r3_tbl2_ffi::cd_fold::{
    CSiftColDeltaGc, sift_rs_col_delta_fold_gens, sift_rs_col_delta_gc, sift_rs_col_delta_min_xid,
};
use crate::r3_tbl2_ffi::lock_tier1::sift_tbl_rowlock_clear_lockers;
use crate::r3_tbl2_ffi::pg_leaf::am::{CSiftVacRuns, sift_vac_runs_add, sift_vac_runs_finish};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, c_op, d_op, d2_op, hold_pin_try, sift_f2_pg_rel_info, sift_f2_pg_xid_flags,
};
use crate::r3_tbl2_ffi::tbl_f2_api_slot_vac::{
    sift_tbl_f2_vacuum_run_c, sift_vac_cutoff_fx, sift_vac_needs_compaction, sift_vac_part_mem,
    sift_vac_settle_run_c, sift_vac_stage_run_c,
};
use crate::r3_tbl2_ffi::tbl_f2_engines::{
    sift_rs_f2_vac_batch_free, sift_rs_f2_vac_batch_new, sift_rs_f2_vac_batch_push,
    sift_rs_f2_vac_batch_stats, sift_rs_f2_vac_plan_chunks,
};
use crate::r3_tbl2_ffi::tbl_vacuum::{
    CVacIo, CVacPartMeta, CVacSettlePart, sift_rs_f2_vac_select_dead,
    sift_rs_f2_vac_should_flush_l0,
};
use crate::r3_tbl2_ffi::tbl_vm::{
    sift_tbl_vm_orphan_prep, sift_tbl_vm_orphan_prep_complete, sift_tbl_vm_orphan_prep_free,
    sift_tbl_vm_vacuum_opts,
};
use crate::r3_tbl2_ffi::{INVALID_BLOCK_NUMBER, SIFT_PARTENTRY_HAS_COL_DELTA};
use crate::tbc_rest_ffi::shm_lease::sift_lease_gen_cursor;
use crate::tbc_rest_ffi::tbl_vm_lease::sift_tbl_vm_fractions;

const SIFT_VAC_L0_FLUSH_ROWS: u64 = 2048;
const VAC_PROGRESS_STEPS: i32 = 1024;
const SIFT_BUDGET_MAINT_MEM: c_int = 2;
const SIFT_PART_COMPACT: c_int = 20988;
const PG_EXCLUSIVE_LOCK: c_int = 7;
const SIFT_PT_L0_SLAB: u16 = 37;
const SIFT_PT_PEND_DEL: u16 = 38;
const SIFT_PT_DELVEC: u16 = 36;
const SIFT_GDESC_ALL_FROZEN: u16 = 1 << 0;
const SIFT_GDESC_SINGLE_XACT: u16 = 16;
const SIFT_H_ABORTED: i32 = 4;
const SIFT_PAGE_HDR_SIZE: usize = 24;
const SIFT_DV_MAGIC: u32 = 0x4456_3230;
const SIFT_DV_FLAG_ALL_SETTLED: u16 = 2;
const SIFT_PART_ID_ANY: u32 = u32::MAX;
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;
const BUFFER_LOCK_SHARE: c_int = 1;
const FIRST_NORMAL_FXID: u64 = 3;
const PROGRESS_VACUUM_PHASE_VACUUM_HEAP: u32 = 3;
const PROGRESS_VACUUM_PHASE_FINAL_CLEANUP: u32 = 6;
const PROGRESS_VACUUM_PHASE_TRUNCATE: u32 = 5;
const SIFT_JOB_VACUUM: c_int = 4;

unsafe extern "C" {
    fn sift_f2s_lineage_has_consumers(rel: *mut c_void) -> bool;
    fn sift_fsm_scanned_here(rel: *mut c_void) -> bool;
    fn sift_f2_pin_unhold(pin: *mut c_void);
    fn sift_part_read_vers(
        rel: *mut c_void,
        part: *const c_void,
        gdir: *const c_void,
        g: u32,
    ) -> *const sift_abi::ffi::CSiftRowVer;
    fn sift_spool_pool(pool: *mut c_void) -> *mut c_void;
    fn sift_spool_close(s: *mut c_void);
    fn sift_spool_rewind(s: *mut c_void);
    fn sift_spool_len(s: *mut c_void) -> u64;
    fn sift_spool_read(s: *mut c_void, dst: *mut c_void, len: usize);
    fn sift_spool_write(s: *mut c_void, src: *const c_void, len: usize);
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CVacPartInput {
    part_gen: u64,
    nbytes: u64,
    part_mem: u64,
    min_xid: u64,
    key_lo: [u8; SIFT_BOUND_BYTES],
    key_hi: [u8; SIFT_BOUND_BYTES],
}

#[repr(C)]
struct CSiftSpoolPool {
    budget: usize,
    used: usize,
}

#[repr(C)]
struct CSiftVacItem {
    part: CSiftPartDesc,
    xid: u64,
    gen_id: u64,
}

struct VacCtx {
    cx: *mut c_void,
    rel: *mut c_void,
    indexes: *mut *mut c_void,
    nindexes: c_int,
    stats: *mut *mut c_void,
    strategy: *mut c_void,
    rs_batch: *mut c_void,
    parts_done: c_int,
    parts_total: c_int,
    nblocks: u32,
}

struct VacStageCtx {
    rel: *mut c_void,
    st: *mut CSiftF2Store,
    cand: CSiftPartitionEntry,
    oldest: u64,
    raw_o: u64,
    target: u64,
    pool: CSiftSpoolPool,
    runs: CSiftVacRuns,
    entry: CSiftPartitionEntry,
    ver: u64,
    ds: f64,
    old_cx: *mut c_void,
    keep: *mut c_void,
    ord: *mut c_void,
    grp: *mut c_void,
    cur: CSiftSourceCursor,
    pg: CSiftSourcePage,
    pk: u32,
    b: Option<Box<CSiftCompactBatch>>,
    ord_at: u64,
    ord_len: u64,
    cur_it: CSiftVacItem,
}

struct VacSettleCtx {
    rel: *mut c_void,
    st: *mut CSiftF2Store,
    cand: CSiftPartitionEntry,
    old: u64,
    raw: u64,
    tgt: u64,
    ag: bool,
    kd: bool,
    entry: CSiftPartitionEntry,
    pts: Vec<CSiftPartDesc>,
    meta: Vec<CVacSettlePart>,
    shc: CXidHorizonCache,
}

struct VacRunCtx {
    rel: *mut c_void,
    params: *const c_void,
    bs: *mut c_void,
    em: bool,
    ag: bool,
    kd: bool,
    tr: bool,
    ski: bool,
    fs: bool,
    vhold: bool,
    bown: bool,
    store: *mut CSiftF2Store,
    cutoffs_buf: [u8; 64],
    oldest_mxact: u32,
    old_fx: u64,
    raw_o: u64,
    frz_fx: u64,
    tgt_fx: u64,
    vc: VacCtx,
    entries: Vec<CSiftPartitionEntry>,
    elevel: c_int,
    trace_buf: [u8; 128],
    t0: i64,
    mbef: u64,
    gbef: u64,
    rb: u64,
    seen: CSiftVmOrphanSeen,
    pcx: *mut c_void,
    win_buf: Option<Box<CSiftMaintWindow>>,
}

#[inline]
pub(super) fn tbl_vacuum_tid_cost(nindexes: c_int) -> u64 {
    2 * (sift_abi::pg::BLCKSZ as u64) * (nindexes as u64)
}

pub(crate) unsafe fn vac_compact_dead_due(nd: u64, nr: u64, ds: f64) -> bool {
    nd > 0 && (nd as f64) / (nr as f64) >= ds
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn vac_part_info(
    d_p: *const c_void,
    lv: *mut u8,
    fl: *mut u32,
    ef: *mut u32,
    nr: *mut u64,
    nd: *mut u64,
    nb: *mut u64,
    mx: *mut u64,
) {
    let d = unsafe { &*d_p.cast::<CSiftPartDesc>() };
    unsafe {
        *lv = d.level;
        *fl = u32::from(d.flags);
        *ef = u32::from(d.ext_flags);
        *nr = d.nrows;
        *nd = d.ndead;
        *nb = d.nbytes;
        *mx = d.min_xid;
    }
}

pub(crate) unsafe fn vac_cutoff_allowable(nx: u64, x: u32) -> u64 {
    let mut io = CSiftF2PgIo {
        u0: nx,
        a: x,
        ..Default::default()
    };
    let _ = d2_op(9, &mut io);
    io.u0
}

#[inline]
fn fx_older(l: u64, x: u64) -> u64 {
    if x >= FIRST_NORMAL_FXID && x < l {
        x
    } else {
        l
    }
}

fn vc_max_b() -> u64 {
    unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64 }
}

fn vc_max_t(ni: c_int) -> u32 {
    let by_mem = ((vc_max_b() / 2).min(MAX_ALLOC_SIZE as u64) / 8).max(1024);
    let by_lim = unsafe { sift_tbl_vacuum_tid_limit(sift_f2_step_budget(), ni) };
    by_mem.min(by_lim) as u32
}

fn vc_flush(vc: &mut VacCtx, prep: *const c_void) -> Result<bool, SiftError> {
    let cap = unsafe { sift_f2_step_budget() };
    let lim = unsafe { sift_tbl_vacuum_tid_limit(cap, vc.nindexes) };
    let (mut ntids, mut tot, mut batches) = (0u32, 0u64, 0i32);
    unsafe { sift_rs_f2_vac_batch_stats(vc.rs_batch, &mut ntids, &mut tot, &mut batches) };
    let est = u64::from(ntids) * tbl_vacuum_tid_cost(vc.nindexes);
    if !unsafe { sift_maint_step_can_write_est(cap, est, false) } {
        return Ok(false);
    }
    let old = unsafe { sift_r3_mcxt_switch(vc.cx) };
    let mut orphans = CSiftVacOrphanBatch {
        limit: 0,
        rs: ptr::null_mut(),
        deferred: false,
    };
    if !prep.is_null() {
        unsafe {
            sift_tbl_vacuum_orphan_batch_init(
                &mut orphans,
                if lim == u64::MAX {
                    lim
                } else {
                    lim.saturating_sub(u64::from(ntids))
                },
            );
        }
    }
    let res = d2_op(
        10,
        &mut CSiftF2PgIo {
            p0: vc.rel,
            p1: vc.indexes.cast(),
            p2: vc.stats.cast(),
            p3: ptr::from_mut(&mut orphans).cast(),
            p4: vc.rs_batch,
            cp0: prep,
            cp1: vc.strategy,
            a: vc.nindexes as u32,
            u0: vc_max_b() / 2,
            ..Default::default()
        },
    );
    if !prep.is_null() {
        unsafe { sift_tbl_vacuum_orphan_batch_free(&mut orphans) };
    }
    unsafe {
        sift_rs_f2_vac_batch_stats(vc.rs_batch, &mut ntids, &mut tot, &mut batches);
        sift_r3_mcxt_switch(old);
    }
    res?;
    d2_op(
        18,
        &mut CSiftF2PgIo {
            a: 4,
            b: batches as u32,
            u0: tot,
            u1: 0,
            u2: vc_max_b(),
            ..Default::default()
        },
    )?;
    host_try(|eb| unsafe { sift_r3_l0_pace_pay_try(eb) })?;
    Ok(!orphans.deferred)
}

fn vc_chain_old(
    rel: *mut c_void,
    pid: u64,
    mut blk: u32,
    tp: u16,
    mut lo: u64,
) -> Result<u64, SiftError> {
    let mut steps = 0u32;
    while blk != INVALID_BLOCK_NUMBER && steps < 10_000_000 {
        steps += 1;
        let mut buf = 0i32;
        let mut page = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page, eb)
        })?;
        let exp = host_try(|eb| unsafe {
            sift_f2_pg_page_expect_try(rel, page, blk, tp, 0, pid as u32, eb)
        });
        if let Err(e) = exp {
            unsafe { sift_f2_pg_buf_unlock_release(buf) };
            return Err(e);
        }
        let data = unsafe { page.add(SIFT_PAGE_HDR_SIZE) };
        let (min_x, next_b) = if tp == SIFT_PT_L0_SLAB {
            (unsafe { *data.add(16).cast::<u64>() }, unsafe {
                *data.add(12).cast::<u32>()
            })
        } else {
            (unsafe { *data.add(16).cast::<u64>() }, unsafe {
                *data.add(12).cast::<u32>()
            })
        };
        unsafe { sift_f2_pg_buf_unlock_release(buf) };
        lo = fx_older(lo, min_x);
        blk = next_b;
    }
    Ok(lo)
}

unsafe extern "C" fn vc_dir_old_cb(ctx: *mut c_void, _b: u32, pg: *const i8) {
    let p = pg.cast::<u8>();
    let pd_special = unsafe { *p.add(16).cast::<u16>() } as usize;
    let pt = unsafe { *p.add(pd_special + 12) } as u16;
    let data = unsafe { p.add(SIFT_PAGE_HDR_SIZE) };
    let flags = unsafe { *data.add(4).cast::<u16>() };
    let lo = unsafe { &mut *ctx.cast::<u64>() };
    if (pt == SIFT_PT_L0_SLAB && (flags & (1 << 1)) == 0) || pt == SIFT_PT_PEND_DEL {
        let min_x = unsafe { *data.add(16).cast::<u64>() };
        *lo = fx_older(*lo, min_x);
    }
}

fn vc_slab_old(rel: *mut c_void, pid: u64, hd: u32, mut lo: u64) -> Result<u64, SiftError> {
    if hd == INVALID_BLOCK_NUMBER || !unsafe { sift_l0_slab_is_dir(rel, pid, hd) } {
        return vc_chain_old(rel, pid, hd, SIFT_PT_L0_SLAB, lo);
    }
    unsafe { sift_l0_dir_pages(rel, pid, hd, vc_dir_old_cb, ptr::from_mut(&mut lo).cast()) };
    Ok(lo)
}

fn vc_part_old(rel: *mut c_void, e: &CSiftPartitionEntry, mut lo: u64) -> Result<u64, SiftError> {
    let mut tv: CSiftPartTailView = unsafe { zeroed() };
    part_tail_read_inner(
        rel,
        unsafe { &*ptr::from_ref(e).cast::<SiftPartitionEntry>() },
        unsafe { &mut *ptr::from_mut(&mut tv).cast() },
    )?;
    lo = vc_slab_old(rel, e.part_id, tv.l0_head, lo)?;
    lo = vc_chain_old(rel, e.part_id, tv.pd_head, SIFT_PT_PEND_DEL, lo)?;
    if tv.has_col_delta {
        let mut cd_min = 0u64;
        host_try(|eb| unsafe {
            sift_rs_col_delta_min_xid(rel, ptr::from_ref(e).cast(), &mut cd_min, eb)
        })?;
        lo = fx_older(lo, cd_min);
    }
    let mut cur: CSiftSourceCursor = unsafe { zeroed() };
    let mut pg: CSiftSourcePage = unsafe { zeroed() };
    unsafe { sift_source_begin(&mut cur, ptr::from_ref(e).cast()) };
    while unsafe { sift_source_next(rel, ptr::from_ref(e).cast(), &mut cur, &mut pg) } {
        for j in 0..pg.n as usize {
            let d = unsafe { &*ptr::from_ref(&pg.parts[j]).cast::<CSiftPartDesc>() };
            if (u32::from(d.flags) & SIFT_PART_FLAG_UNFROZEN) != 0 {
                lo = fx_older(lo, d.min_xid);
            }
            if d.dv_blk != INVALID_BLOCK_NUMBER {
                let mut buf = 0i32;
                let mut page = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_f2_pg_blk_read_try(
                        rel,
                        d.dv_blk,
                        BUFFER_LOCK_SHARE,
                        &mut buf,
                        &mut page,
                        eb,
                    )
                })?;
                let exp = host_try(|eb| unsafe {
                    sift_f2_pg_page_expect_try(
                        rel,
                        page,
                        d.dv_blk,
                        SIFT_PT_DELVEC,
                        d.dv_gen,
                        SIFT_PART_ID_ANY,
                        eb,
                    )
                });
                if let Err(err) = exp {
                    unsafe { sift_f2_pg_buf_unlock_release(buf) };
                    unsafe { sift_source_close(&mut cur) };
                    return Err(err);
                }
                let data = unsafe { page.add(SIFT_PAGE_HDR_SIZE) };
                let magic = unsafe { *data.cast::<u32>() };
                let flags = unsafe { *data.add(6).cast::<u16>() };
                let xid_min = unsafe { *data.add(16).cast::<u64>() };
                unsafe { sift_f2_pg_buf_unlock_release(buf) };
                if magic == SIFT_DV_MAGIC && (flags & SIFT_DV_FLAG_ALL_SETTLED) == 0 {
                    lo = fx_older(lo, xid_min);
                }
            }
        }
    }
    unsafe { sift_source_close(&mut cur) };
    Ok(lo)
}

fn vc_cmp_grp(
    r: *mut c_void,
    s: *mut CSiftF2Store,
    e: *const CSiftPartitionEntry,
    g: *const u64,
    ng: c_int,
    jn: bool,
    kl: bool,
    kd: bool,
    ox: u64,
) -> u64 {
    let mut res = CSiftCompactResult::default();
    let spec = ptr::from_ref(unsafe { &(*s).spec }).cast();
    let cut = unsafe { sift_f2_store_cut(s.cast()) };
    let cut_c: crate::f2d_storage_ffi::abi_structs::CSiftCompactCut =
        unsafe { core::ptr::read(ptr::from_ref(&cut).cast()) };
    let mode = if jn { 1 } else { 0 };
    let bridge = unsafe { sift_f2s_bridge_needed(r) };
    let _ = unsafe {
        sift_f2_vac_compact_group(
            r,
            spec,
            e.cast(),
            g,
            ng,
            mode,
            kl,
            kd,
            bridge,
            ox,
            cut_c,
            ptr::null_mut(),
            ptr::from_mut(&mut res).cast(),
            ptr::null_mut(),
        )
    };
    res.bytes_out
}

fn vc_cmp_planned(
    r: *mut c_void,
    s: *mut CSiftF2Store,
    c: &CSiftPartitionEntry,
    bf: *const CSiftPartDesc,
    nb: c_int,
    kd: bool,
    ox: u64,
    rl: &mut u64,
) -> Result<(), SiftError> {
    let mut e: CSiftPartitionEntry = unsafe { zeroed() };
    let mut found = false;
    host_try(|eb| unsafe {
        sift_r3_del_manifest_find_entry_try(
            r,
            c.part_id,
            c.key_lo.as_ptr(),
            (&raw mut e).cast(),
            &mut found,
            eb,
        )
    })?;
    if !found {
        return Ok(());
    }
    let pts = read_parts_vec(
        r,
        unsafe { &*ptr::from_ref(&e).cast::<SiftPartitionEntry>() },
        None,
        None,
        None,
        None,
    )?
    .unwrap_or_default();
    let cut = unsafe { sift_f2_store_cut(s.cast()) };
    let bud = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1) as u64 }
        .min(unsafe { sift_f2_vac_output_budget() });
    let mut ng = 0i32;
    let gr = unsafe {
        sift_compact_plan_rewrites_cut(
            pts.as_ptr().cast(),
            pts.len() as c_int,
            bf.cast(),
            nb,
            bud,
            ptr::from_ref(&cut).cast(),
            &mut ng,
        )
    }
    .cast::<CSiftCompactGroup>();
    for k in 0..ng.max(0) as usize {
        if *rl == 0 {
            break;
        }
        let g = unsafe { &*gr.add(k) };
        if !unsafe { sift_f2_vac_can_rewrite(g.output_bytes, g.n) } {
            break;
        }
        host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
        let w = vc_cmp_grp(r, s, &e, g.gens, g.n, g.join, g.keep_level, kd, ox);
        *rl = rl.saturating_sub(w);
    }
    Ok(())
}

fn vc_reclaim_ex(r: *mut c_void, ke: bool) -> Result<bool, SiftError> {
    if unsafe { sift_maint_standby_streams() || sift_fsm_scanned_here(r) } {
        return Ok(false);
    }
    let mut lio = CSiftF2PgIo {
        p0: r,
        b0: true,
        ..Default::default()
    };
    d2_op(16, &mut lio)?;
    if !lio.b1 {
        if unsafe { sift_worker_paced() } {
            let mut rid = 0u32;
            unsafe {
                sift_f2_pg_rel_info(
                    r,
                    ptr::null_mut(),
                    &mut rid,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                sift_pacer_note_lock_yield(rid);
            }
        }
        return Ok(false);
    }
    let _ = unsafe { sift_fsm_reclaim_exclusive(r, ke) };
    d2_op(
        16,
        &mut CSiftF2PgIo {
            p0: r,
            b0: false,
            ..Default::default()
        },
    )?;
    Ok(true)
}

extern "C" fn vc_did_commit_cb(_ctx: *mut c_void, x: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(x) } & 4) != 0
}
extern "C" fn vc_xmin_aborted_cb(ctx: *mut c_void, x: u32) -> bool {
    unsafe { sift_xid_horizon_status(ctx.cast(), x) == SIFT_H_ABORTED }
}

fn vc_collect_part(vr: &mut VacRunCtx, idx: usize) -> Result<(), SiftError> {
    let oc = unsafe { sift_r3_mcxt_switch(vr.pcx) };
    let res = (|| -> Result<(), SiftError> {
        let bdg = unsafe { sift_f2_step_budget() };
        let cand = vr.entries[idx];
        host_try(|eb| unsafe { sift_f2_pg_vac_delay_point_try(eb) })?;
        let mut tv: CSiftPartTailView = unsafe { zeroed() };
        part_tail_read_inner(
            vr.rel,
            unsafe { &*ptr::from_ref(&cand).cast::<SiftPartitionEntry>() },
            unsafe { &mut *ptr::from_mut(&mut tv).cast() },
        )?;
        let has_l0 = tv.l0_head != INVALID_BLOCK_NUMBER;
        let has_pd = tv.pd_head != INVALID_BLOCK_NUMBER;
        let lt_old = has_l0
            && has_pd
            && vc_slab_old(vr.rel, cand.part_id, tv.l0_head, vr.old_fx)? < vr.old_fx;
        let lt_raw = has_l0
            && !has_pd
            && vc_slab_old(vr.rel, cand.part_id, tv.l0_head, vr.raw_o)? < vr.raw_o;
        let srows = if lt_raw && !vr.ag {
            unsafe { sift_l0_slab_rows(vr.rel, cand.part_id, tv.l0_head) }
        } else {
            0
        };
        if sift_rs_f2_vac_should_flush_l0(
            has_l0,
            vr.ag,
            has_pd,
            lt_old,
            lt_raw,
            srows,
            SIFT_VAC_L0_FLUSH_ROWS,
        ) {
            unsafe {
                sift_l0_slab_flush(
                    vr.rel,
                    cand.part_id,
                    cand.key_lo.as_ptr(),
                    ptr::from_ref(&(*vr.store).spec).cast(),
                )
            };
        }
        if !unsafe { sift_maint_step_spent(bdg) }
            && has_pd
            && (vr.ag
                || vc_chain_old(
                    vr.rel,
                    cand.part_id,
                    tv.pd_head,
                    SIFT_PT_PEND_DEL,
                    vr.old_fx,
                )? < vr.old_fx)
        {
            unsafe {
                sift_del_bulk(
                    vr.rel,
                    cand.part_id,
                    cand.key_lo.as_ptr(),
                    ptr::null(),
                    0,
                    true,
                    ptr::from_ref(&(*vr.store).spec).cast(),
                );
            }
        }
        let _ = unsafe { sift_dv_consolidate(vr.rel, cand.part_id, cand.key_lo.as_ptr()) };
        if !unsafe { sift_maint_step_spent(bdg) } && tv.has_col_delta {
            let mut gc: CSiftColDeltaGc = unsafe { zeroed() };
            host_try(|eb| unsafe {
                sift_rs_col_delta_gc(
                    vr.rel,
                    cand.part_id,
                    cand.key_lo.as_ptr(),
                    vr.old_fx,
                    &mut gc,
                    eb,
                )
            })?;
        }
        let mut e: CSiftPartitionEntry = unsafe { zeroed() };
        let mut found = false;
        host_try(|eb| unsafe {
            sift_r3_del_manifest_find_entry_try(
                vr.rel,
                cand.part_id,
                cand.key_lo.as_ptr(),
                (&raw mut e).cast(),
                &mut found,
                eb,
            )
        })?;
        if found {
            let mut cur: CSiftSourceCursor = unsafe { zeroed() };
            let mut pg: CSiftSourcePage = unsafe { zeroed() };
            unsafe { sift_source_begin(&mut cur, ptr::from_ref(&e).cast()) };
            while !unsafe { sift_maint_step_spent(bdg) }
                && unsafe { sift_source_next(vr.rel, ptr::from_ref(&e).cast(), &mut cur, &mut pg) }
            {
                for j in 0..pg.n as usize {
                    if unsafe { sift_maint_step_spent(bdg) } {
                        break;
                    }
                    let d = unsafe { &*ptr::from_ref(&pg.parts[j]).cast::<CSiftPartDesc>() };
                    if vr.vc.nindexes > 0
                        && (d.ndead > 0 || (u32::from(d.flags) & SIFT_PART_FLAG_UNFROZEN) != 0)
                    {
                        let mut pin_raw = ptr::null_mut();
                        host_try(|eb| unsafe {
                            sift_r3_pin_open(
                                vr.rel,
                                vr.store.cast(),
                                ptr::from_ref(d).cast(),
                                e.part_id as u32,
                                true,
                                &mut pin_raw,
                                eb,
                            )
                        })?;
                        let pin_held = hold_pin_try(pin_raw)?;
                        let pin = unsafe { &*pin_held.cast::<CSiftF2PartPin>() };
                        let ng = unsafe { (*pin.part).hdr.ngranules };
                        let mut ts = vec![0u64; SIFT_GRANULE_ROWS];
                        let mut rs = vec![0u16; SIFT_GRANULE_ROWS];
                        let mut xm = vec![0u32; SIFT_GRANULE_ROWS];
                        let mut dvx = vec![0u32; SIFT_GRANULE_ROWS];
                        let mut hc: CXidHorizonCache = unsafe { zeroed() };
                        let old_x = vr.old_fx as u32;
                        let nx = unsafe { sift_f2d_read_next_fxid() };
                        let hfx = unsafe { vac_cutoff_allowable(nx, old_x) };
                        unsafe {
                            sift_xid_horizon_init(&mut hc, CFullTransactionId { value: hfx })
                        };
                        for g in 0..ng {
                            if unsafe { sift_maint_step_spent(bdg) } {
                                break;
                            }
                            let gd = unsafe { &*pin.gdir.cast::<CGranuleDesc>().add(g as usize) };
                            let mut dvg = ptr::null();
                            host_try(|eb| unsafe {
                                sift_r3_pin_dv_granule(vr.rel, pin_held, g, &mut dvg, eb)
                            })?;
                            let frz = (gd.flags & SIFT_GDESC_ALL_FROZEN) != 0;
                            let sgl = (gd.flags & SIFT_GDESC_SINGLE_XACT) != 0;
                            let sab = !frz
                                && sgl
                                && unsafe {
                                    sift_xid_horizon_status(&mut hc, gd.min_xid as u32)
                                        == SIFT_H_ABORTED
                                };
                            let mut nn = 0u32;
                            if !dvg.is_null() || (!frz && (!sgl || sab)) {
                                let vrw = if frz || sgl {
                                    ptr::null()
                                } else {
                                    unsafe {
                                        sift_part_read_vers(
                                            vr.rel,
                                            pin.part.cast(),
                                            pin.gdir.cast(),
                                            g,
                                        )
                                    }
                                };
                                if !vrw.is_null() {
                                    for r in 0..usize::from(gd.nrows) {
                                        xm[r] = unsafe { (*vrw.add(r)).xmin };
                                    }
                                }
                                let (dv_rows, dv_n) = if !dvg.is_null() {
                                    let dr = unsafe { &*dvg };
                                    for k in 0..dr.ndead.max(0) as usize {
                                        dvx[k] = unsafe { (*dr.xmax.add(k)).xmax };
                                    }
                                    (dr.rows.cast_const(), dr.ndead)
                                } else {
                                    (ptr::null(), 0)
                                };
                                nn = unsafe {
                                    sift_rs_f2_vac_select_dead(
                                        gd.nrows,
                                        frz,
                                        sgl,
                                        sab,
                                        dv_rows,
                                        if dvg.is_null() {
                                            ptr::null()
                                        } else {
                                            dvx.as_ptr()
                                        },
                                        dv_n,
                                        if vrw.is_null() {
                                            ptr::null()
                                        } else {
                                            xm.as_ptr()
                                        },
                                        old_x,
                                        vc_did_commit_cb,
                                        vc_xmin_aborted_cb,
                                        ptr::from_mut(&mut hc).cast(),
                                        rs.as_mut_ptr(),
                                    )
                                };
                                if nn > 0 {
                                    host_try(|eb| unsafe {
                                        sift_r3_pin_granule_tids(
                                            vr.rel,
                                            pin_held,
                                            g,
                                            ts.as_mut_ptr(),
                                            eb,
                                        )
                                    })?;
                                    for k in 0..nn as usize {
                                        ts[k] = ts[usize::from(rs[k])];
                                    }
                                }
                            }
                            if nn > 0 {
                                host_try(|eb| unsafe {
                                    vac_dead_tids_try(
                                        ptr::from_mut(&mut vr.vc).cast(),
                                        ts.as_ptr(),
                                        nn,
                                        eb,
                                    )
                                })?;
                            }
                            let done_st = (vr.vc.parts_done * VAC_PROGRESS_STEPS
                                + ((VAC_PROGRESS_STEPS as u64 * u64::from(g + 1)
                                    / u64::from(ng.max(1)))
                                    as i32))
                                .min(vr.vc.parts_total * VAC_PROGRESS_STEPS);
                            d2_op(
                                18,
                                &mut CSiftF2PgIo {
                                    a: 3,
                                    b: done_st as u32,
                                    c: (vr.vc.parts_total * VAC_PROGRESS_STEPS) as u32,
                                    ..Default::default()
                                },
                            )?;
                            host_try(|eb| unsafe { sift_f2_pg_vac_delay_point_try(eb) })?;
                        }
                        unsafe { sift_f2_pin_unhold(pin_held) };
                    }
                    vr.vc.parts_done += 1;
                    let ds = vr.vc.parts_done.min(vr.vc.parts_total) * VAC_PROGRESS_STEPS;
                    d2_op(
                        18,
                        &mut CSiftF2PgIo {
                            a: 3,
                            b: ds as u32,
                            c: (vr.vc.parts_total * VAC_PROGRESS_STEPS) as u32,
                            ..Default::default()
                        },
                    )?;
                }
            }
            unsafe { sift_source_close(&mut cur) };
        }
        Ok(())
    })();
    unsafe {
        sift_r3_mcxt_switch(oc);
        pg_mcxt_reset(vr.pcx);
    }
    res?;
    host_try(|eb| unsafe { sift_r3_l0_pace_pay_try(eb) })
}
