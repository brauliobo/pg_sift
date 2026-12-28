use crate::f2::storage::abi::base::{
    CRelFileLocator, pg_alloc, pg_free, sift_f2d_mcxt_reset, sift_f2d_rel_locator,
};
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2::storage::compact::core::{sift_compact_group_l0, sift_compact_pressure_target};
use crate::f2::storage::compact::runner::{sift_compact_ranges_begin, sift_compact_ranges_end};
use crate::f2::storage::compact::vac_req_seal::{
    SiftRsVacFilterSettledL0Args, sift_rs_vac_drop_hopeless_light, sift_rs_vac_filter_settled_l0,
    sift_rs_vac_req_drain, sift_rs_vac_req_push,
};
use crate::f2::storage::l0::delvec::api::sift_dv_refresh_desc;
use crate::f2::storage::tier::vac::sift_rs_vac_defer_l2_tiered;
pub(crate) use crate::host::sift_cache_create_context;
use crate::host::sift_worker_paced;
use crate::host::{
    sift_maint_enqueue_here, sift_maint_here_available, sift_maint_last_run,
    sift_maint_note_tail_deferred,
};
use crate::host::{sift_maint_standby_blocks_tail, sift_maint_worker_budget_bytes};
use crate::host::{sift_xact_callback, sift_xact_touch};
use crate::storage::compact::runner::pg_try::{
    CSiftCompactChain, CSiftCompactGroup, pg_try_void, run_pg_call,
};
use crate::storage::compact::runner::plan_api::sift_compact_plan_chained_cut;
use crate::storage::compact::runner::vac::maint_api::{sift_f2_compact_policy, sift_f2_l0_crowded};
use crate::storage::compact::runner::vac::run_api::{
    sift_f2_fold_due_raw, sift_f2_vac_output_budget,
};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
const BUILD_REQUEST_KIND: c_int = 14;
use crate::abi::consts::SIFT_MAINT_TIER_DEFAULT;
use crate::f2::consts::DERIVED_REFRESH_KIND;
use crate::f2::storage::abi::consts::{SIFT_COMPACT_FOREGROUND, SIFT_COMPACT_LIGHT};
use crate::f2::storage::abi::consts::{SIFT_MK_L0_SETTLE, SIFT_MK_TAIL_SHRINK};
const SIFT_COMPACT_FOLD_DELTA: u8 = 1 << 0;
const SIFT_COMPACT_REWRITE_DEAD: u8 = 1 << 1;
const SIFT_COMPACT_SETTLE_L0: u8 = 1 << 2;
use crate::f2::storage::abi::consts::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_PARTENTRY_HAS_COL_DELTA,
};
const MAINT_REQUEST_STAT: c_int = 12;
const REQUEST_QUEUED: c_int = 0;
const REQUEST_UPGRADED: c_int = 2;
const REQUEST_EVICTED: c_int = 3;
/// C-ABI mirror of `SiftRefreshPolicy` (`src/core/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRefreshPolicy {
    pub dirty: u64,
    pub trigger: f64,
    pub delay_ms: c_int,
    pub base: u32,
    pub flags: u8,
    pub _pad: [u8; 7],
}
/// C-ABI mirror of `SiftMaintReq` (`src/core/ffi.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVacuumMaintRequest {
    pub db: u32,
    pub rel: u32,
    pub kind: c_int,
    pub tier: c_int,
    pub urgency: u32,
    pub _pad0: u32,
    pub part_id: u64,
    pub wake_backoff: bool,
    pub _pad1: [u8; 7],
    pub not_before: i64,
    pub prepared_xid: u32,
    pub _pad2: u32,
    pub horizon: u64,
    pub part_key: [u8; 40],
}
sift_pg_base::from_zeros!(CVacuumMaintRequest);
const _: () = assert!(size_of::<CSiftRefreshPolicy>() == 32);
const _: () = assert!(size_of::<CVacuumMaintRequest>() == 104);
#[derive(Default)]
struct PressureCache {
    loc: CRelFileLocator,
    version: u64,
    target: u64,
}
sift_pg_base::pg_backend_local! {
    static ASKED_CX: Cell<*mut HostMemCtx> = const { Cell::new(ptr::null_mut()) };
    static ASK_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static PRESSURE_CACHE: RefCell<PressureCache> = RefCell::new(PressureCache::default());
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_l0_max, sift_f2v_index_delta_fold, sift_f2v_is_autovac, sift_f2v_my_db_rel,
    sift_f2v_naptime_ms, sift_f2v_now_us, sift_f2v_rel_is_index, sift_f2v_req_check,
    sift_f2v_stat_add, sift_f2v_top_xid,
};
use crate::f2::storage::compact::runner::vac::maint_api::sift_manifest_read_parts;
use crate::storage::compact::runner::rust_deps::sift_plan_cache_directory;
use crate::storage::compact::runner::vac::pg_leaves::{
    sift_f2v_meta_version, sift_f2v_read_col_delta_anchor,
};
pub(crate) unsafe fn vac_maint_enq_one_try(
    req_p: *mut c_void,
    kind: c_int,
    db: u32,
    is_prepare: bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_void(move || {
            let req = req_p.cast::<CVacuumMaintRequest>();
            if kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail() {
                sift_maint_note_tail_deferred(db);
            } else {
                if is_prepare {
                    (*req).prepared_xid = sift_f2v_top_xid();
                }
                let res = sift_maint_enqueue_here(req.cast()) as i32;
                if res == REQUEST_QUEUED || res == REQUEST_UPGRADED || res == REQUEST_EVICTED {
                    sift_f2v_stat_add(MAINT_REQUEST_STAT, 1);
                }
            }
        })
    }
}
unsafe extern "C" fn ask_queue_cb(event: c_int, _arg: *mut c_void) {
    let mode = match event {
        XACT_EVENT_ABORT => 0,
        XACT_EVENT_COMMIT => 1,
        XACT_EVENT_PREPARE => 2,
        _ => return,
    };
    struct ResetAskedGuard;
    impl Drop for ResetAskedGuard {
        fn drop(&mut self) {
            let cx = ASKED_CX.with(Cell::get);
            if !cx.is_null() {
                unsafe { sift_f2d_mcxt_reset(cx) };
            }
        }
    }
    unsafe {
        run_pg_call(ptr::null_mut(), || {
            let _g = ResetAskedGuard;
            sift_rs_vac_req_drain(mode)?;
            Ok(())
        });
    }
}
unsafe fn maint_request_opts(rel: *mut HostRel, req: CVacuumMaintRequest) -> bool {
    unsafe {
        let chk = sift_f2v_req_check(rel, req.kind);
        if chk == 0 {
            return true;
        }
        if chk < 0 || !sift_maint_here_available() {
            return false;
        }
        if req.kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail() {
            sift_maint_note_tail_deferred(req.db);
            return true;
        }
        sift_xact_touch();
        if !ASK_REGISTERED.with(Cell::get) {
            sift_xact_callback(Some(ask_queue_cb), ptr::null_mut());
            ASK_REGISTERED.with(|c| c.set(true));
        }
        let mut cx = ASKED_CX.with(Cell::get);
        if cx.is_null() {
            cx = sift_cache_create_context(c"sift cache maintenance requests".as_ptr());
            ASKED_CX.with(|c| c.set(cx));
        }
        let inserted = pg_result_out(rel, false, |ins| {
            sift_rs_vac_req_push(
                req.db,
                req.rel,
                req.kind,
                req.part_id,
                (&raw const req).cast(),
                size_of::<CVacuumMaintRequest>(),
                ins,
            )
        });
        if inserted {
            let dst = pg_alloc(cx, size_of::<CVacuumMaintRequest>(), false);
            ptr::copy_nonoverlapping(
                (&raw const req).cast::<u8>(),
                dst,
                size_of::<CVacuumMaintRequest>(),
            );
        }
        true
    }
}
unsafe fn init_maint_req(
    rel: *mut HostRel,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> CVacuumMaintRequest {
    unsafe {
        let (mut db, mut relid) = (0u32, 0u32);
        sift_f2v_my_db_rel(rel, &mut db, &mut relid);
        let mut req: CVacuumMaintRequest = FromZeros::new_zeroed();
        req.db = db;
        req.rel = relid;
        req.kind = kind;
        req.tier = tier;
        req.part_id = part_id;
        if !key_lo.is_null() {
            ptr::copy_nonoverlapping(key_lo, req.part_key.as_mut_ptr(), 40);
        }
        req
    }
}
pub(crate) struct SiftF2VacRequestPartsArgs {
    pub(crate) wake_backoff: bool,
    pub(crate) horizon: u64,
}
pub(crate) unsafe fn sift_f2_vac_request_parts(
    rel: *mut HostRel,
    kind: c_int,
    tier: c_int,
    urgency: u32,
    part_id: u64,
    key_lo: *const u8,
    SiftF2VacRequestPartsArgs {
        wake_backoff,
        horizon,
    }: SiftF2VacRequestPartsArgs,
) -> bool {
    unsafe {
        let mut req = init_maint_req(
            rel,
            kind,
            tier,
            part_id,
            if part_id != 0 { key_lo } else { ptr::null() },
        );
        req.urgency = urgency;
        req.wake_backoff = wake_backoff;
        req.horizon = horizon;
        maint_request_opts(rel, req)
    }
}
unsafe fn queue_refresh_inner(
    index: *mut HostRel,
    base: u32,
    mut policy: CSiftRefreshPolicy,
    urgency: u32,
    wake: bool,
) {
    unsafe {
        policy.base = base;
        let (mut db, mut relid) = (0u32, 0u32);
        sift_f2v_my_db_rel(index, &mut db, &mut relid);
        let mut req: CVacuumMaintRequest = FromZeros::new_zeroed();
        req.db = db;
        req.rel = relid;
        req.kind = DERIVED_REFRESH_KIND;
        req.tier = SIFT_MAINT_TIER_DEFAULT;
        req.urgency = urgency;
        req.wake_backoff = wake;
        ptr::copy_nonoverlapping(
            (&raw const policy).cast::<u8>(),
            req.part_key.as_mut_ptr(),
            size_of::<CSiftRefreshPolicy>(),
        );
        let _ = maint_request_opts(index, req);
    }
}
pub unsafe extern "C" fn sift_f2_queue_refresh(
    index: *mut HostRel,
    base: u32,
    policy: CSiftRefreshPolicy,
) {
    unsafe { queue_refresh_inner(index, base, policy, 0, false) };
}
pub unsafe extern "C" fn sift_f2_queue_refresh_wake(
    index: *mut HostRel,
    base: u32,
    policy: CSiftRefreshPolicy,
) {
    unsafe { queue_refresh_inner(index, base, policy, 1000, true) };
}
pub unsafe extern "C" fn sift_f2_maint_request_settle(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
) {
    unsafe {
        let mut req = init_maint_req(
            rel,
            SIFT_MK_L0_SETTLE,
            SIFT_MAINT_TIER_DEFAULT,
            part_id,
            key_lo,
        );
        req.not_before = sift_f2v_now_us() + i64::from(sift_f2v_naptime_ms()) * 1000;
        let _ = maint_request_opts(rel, req);
    }
}
pub unsafe fn sift_f2_maint_request_tier(
    rel: *mut HostRel,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool {
    unsafe {
        sift_f2_vac_request_parts(
            rel,
            kind,
            tier,
            0,
            part_id,
            key_lo,
            SiftF2VacRequestPartsArgs {
                wake_backoff: false,
                horizon: 0,
            },
        )
    }
}
pub unsafe extern "C" fn sift_f2_maint_request(
    rel: *mut HostRel,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool {
    unsafe {
        sift_f2_vac_request_parts(
            rel,
            kind,
            SIFT_MAINT_TIER_DEFAULT,
            0,
            part_id,
            key_lo,
            SiftF2VacRequestPartsArgs {
                wake_backoff: false,
                horizon: 0,
            },
        )
    }
}
pub unsafe extern "C" fn sift_f2_maint_wake(
    rel: *mut HostRel,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool {
    unsafe {
        sift_f2_vac_request_parts(
            rel,
            kind,
            SIFT_MAINT_TIER_DEFAULT,
            1000,
            part_id,
            key_lo,
            SiftF2VacRequestPartsArgs {
                wake_backoff: true,
                horizon: 0,
            },
        )
    }
}
/* ---- vacuum/plan.c ---- */
pub(crate) fn sift_f2_vac_plan_budget(budget: u64) -> u64 {
    (sift_maint_worker_budget_bytes(4, 1) as u64)
        .min(budget)
        .min(sift_f2_vac_output_budget())
}
unsafe fn pressure_target(rel: *mut HostRel, e: &CSiftPartitionEntry, selected: bool) -> bool {
    unsafe {
        if e.l0_count < 2 || !sift_f2_l0_crowded(rel) {
            return false;
        }
        if selected {
            return true;
        }
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        let ver = sift_f2v_meta_version(rel);
        let need_refresh = PRESSURE_CACHE.with(|c| {
            let r = c.borrow();
            r.loc.spc_oid != loc.spc_oid
                || r.loc.db_oid != loc.db_oid
                || r.loc.rel_number != loc.rel_number
                || r.version != ver
        });
        if need_refresh {
            let mr = sift_plan_cache_directory(rel);
            let target = sift_compact_pressure_target(mr.entries.cast(), mr.n);
            pg_free(mr.entries);
            PRESSURE_CACHE.with(|c| {
                let mut w = c.borrow_mut();
                w.loc = loc;
                w.version = mr.version;
                w.target = target;
            });
        }
        PRESSURE_CACHE.with(|c| c.borrow().target == e.part_id)
    }
}
unsafe fn part_settled(rel: *mut HostRel, part: &CSiftPartDesc, horizon: u64) -> bool {
    unsafe {
        let mut d = *part;
        if d.dv_blk == INVALID_BLOCK_NUMBER {
            return true;
        }
        let _ = sift_dv_refresh_desc(rel, (&raw mut d).cast());
        d.dv_blk == INVALID_BLOCK_NUMBER
            || if d.dv_max_xid != 0 {
                d.dv_max_xid < horizon
            } else {
                (d.flags & SIFT_PART_FLAG_DV_SETTLED as u16) != 0
            }
    }
}
struct PlanWithRangesArgs<'a0, 'a1> {
    rel: *mut HostRel,
    part_id: u64,
    spec: *const CSiftPartSpec,
    parts: *const CSiftPartDesc,
    np: c_int,
    budget: u64,
    cut: &'a0 CSiftCompactCut,
    chain: &'a1 mut CSiftCompactChain,
    ngroups: *mut c_int,
}
unsafe fn plan_with_ranges(
    PlanWithRangesArgs {
        rel,
        part_id,
        spec,
        parts,
        np,
        budget,
        cut,
        chain,
        ngroups,
    }: PlanWithRangesArgs<'_, '_>,
) -> *mut CSiftCompactGroup {
    unsafe {
        (*chain).rel = rel;
        (*chain).part_id = part_id;
        (*chain).ranges = sift_compact_ranges_begin(rel, part_id as u32, spec, parts.cast(), np);
        let groups = sift_compact_plan_chained_cut(parts, np, budget, cut, chain, ngroups);
        sift_compact_ranges_end((*chain).ranges);
        groups
    }
}
#[derive(Debug)]
pub struct SiftF2VacPlanPartitionArgs<'a0, 'a1> {
    pub rel: *mut HostRel,
    pub spec: *const CSiftPartSpec,
    pub e: *const CSiftPartitionEntry,
    pub parts: *const CSiftPartDesc,
    pub np: c_int,
    pub horizon: u64,
    pub cut: CSiftCompactCut,
    pub keep_dead: bool,
    pub mode: c_int,
    pub compact: u8,
    pub budget: u64,
    pub ngroups: &'a0 mut c_int,
    pub settle_deltas: &'a1 mut bool,
    pub selected: bool,
}
pub unsafe fn sift_f2_vac_plan_partition(
    SiftF2VacPlanPartitionArgs {
        rel,
        spec,
        e,
        parts,
        np,
        horizon,
        cut,
        keep_dead,
        mode,
        compact,
        budget,
        ngroups,
        settle_deltas,
        selected,
    }: SiftF2VacPlanPartitionArgs<'_, '_>,
) -> *mut CSiftCompactGroup {
    unsafe {
        let np_u = np.max(1) as usize;
        let folds = pg_alloc(ptr::null_mut(), np_u * size_of::<u64>(), false).cast::<u64>();
        let settled = pg_alloc(ptr::null_mut(), np_u, true).cast::<bool>();
        let fold = sift_f2v_index_delta_fold(mode);
        let mut chain: CSiftCompactChain = FromZeros::new_zeroed();
        chain.policy = sift_f2_compact_policy(rel);
        chain.fold_gens = folds;
        chain.l0_crowded = pressure_target(rel, &*(e), selected);
        chain.keep_dead = keep_dead;
        chain.rewrite_dead = (compact & SIFT_COMPACT_REWRITE_DEAD) != 0;
        chain.mode = mode;
        if (compact & SIFT_COMPACT_SETTLE_L0) != 0 {
            chain.policy.l0_threshold = 1;
        }
        *settle_deltas = false;
        let orig_crowded = chain.l0_crowded;
        if sift_worker_paced() || sift_f2v_is_autovac() {
            let (mut db, mut relid) = (0u32, 0u32);
            sift_f2v_my_db_rel(rel, &mut db, &mut relid);
            let now = sift_f2v_now_us();
            let built = sift_maint_last_run(relid, BUILD_REQUEST_KIND as u32);
            let defer = pg_result_out(rel, false, |d_out| {
                sift_rs_vac_defer_l2_tiered(
                    (*e).total_bytes,
                    (*e).total_rows,
                    (*e).total_dead,
                    now,
                    built,
                    d_out,
                )
            });
            chain.defer_l2_tiered = defer;
        }
        if ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            let (mut npages, mut aflags, mut head) = (0u32, 0u16, 0u32);
            sift_f2v_read_col_delta_anchor(rel, e, &mut npages, &mut aflags, &mut head);
            let sp = &*spec;
            *settle_deltas = fold != 2
                && sift_f2v_rel_is_index(rel)
                && sp.preagg_decl.is_null()
                && sp.kll.is_null()
                && !sift_f2_fold_due_raw(rel, npages, aflags, (*e).total_bytes);
            if !*settle_deltas {
                chain.nfold =
                    crate::storage::compact::runner::vac::run_api::sift_col_delta_fold_gens(
                        crate::storage::compact::runner::vac::run_api::PgTryFoldGensArgs {
                            rel,
                            e,
                            parts,
                            np,
                            horizon,
                            all: fold != 0 || (compact & SIFT_COMPACT_FOLD_DELTA) != 0,
                            out: folds,
                            limit: 0,
                        },
                    );
            }
            chain.dirty_time = aflags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1);
        }
        for i in 0..np.max(0) as usize {
            if (*parts.add(i)).level == 0 {
                *settled.add(i) = part_settled(rel, &*(parts.add(i)), horizon);
            }
        }
        let mut filtered = ptr::null_mut();
        let mut nfiltered: c_int = 0;
        let mut settled_crowded = false;
        let mut applied = false;
        let l0_max = sift_f2c_l0_max() as u32;
        pg_result(rel, || {
            sift_rs_vac_filter_settled_l0(SiftRsVacFilterSettledL0Args {
                parts,
                settled,
                np,
                l0_max,
                filtered_out: &mut filtered,
                nfiltered_out: &mut nfiltered,
                crowded_out: &mut settled_crowded,
                applied_out: &mut applied,
            })
        });
        let groups = if applied {
            chain.l0_crowded |= settled_crowded;
            let g1 = plan_with_ranges(PlanWithRangesArgs {
                rel,
                part_id: (*e).part_id,
                spec,
                parts: filtered,
                np: nfiltered,
                budget,
                cut: &cut,
                chain: &mut chain,
                ngroups,
            });
            pg_free(filtered);
            if *ngroups == 0 {
                pg_free(g1);
                chain.l0_crowded = orig_crowded;
                plan_with_ranges(PlanWithRangesArgs {
                    rel,
                    part_id: (*e).part_id,
                    spec,
                    parts,
                    np,
                    budget,
                    cut: &cut,
                    chain: &mut chain,
                    ngroups,
                })
            } else {
                g1
            }
        } else {
            plan_with_ranges(PlanWithRangesArgs {
                rel,
                part_id: (*e).part_id,
                spec,
                parts,
                np,
                budget,
                cut: &cut,
                chain: &mut chain,
                ngroups,
            })
        };
        if mode == SIFT_COMPACT_LIGHT && (compact & SIFT_COMPACT_REWRITE_DEAD) == 0 && *ngroups > 0
        {
            for i in 0..np.max(0) as usize {
                if (*parts.add(i)).level != 0 {
                    *settled.add(i) = part_settled(rel, &*(parts.add(i)), horizon);
                }
            }
            pg_result(rel, || {
                sift_rs_vac_drop_hopeless_light(
                    mode,
                    compact,
                    groups,
                    ngroups,
                    opt_slice(parts, np.max(0) as usize),
                    opt_slice(settled, np.max(0) as usize),
                )
            });
        }
        pg_free(settled);
        pg_free(folds);
        let _ = SIFT_COMPACT_FOREGROUND;
        groups
    }
}
pub(crate) unsafe fn sift_f2_vac_mode_runs_group(
    mode: c_int,
    parts: *const CSiftPartDesc,
    np: c_int,
    group: *const CSiftCompactGroup,
) -> bool {
    unsafe {
        mode != SIFT_COMPACT_LIGHT
            || (*group).drain_l1
            || sift_compact_group_l0(parts.cast(), np, group.cast(), false, 0.0)
    }
}
#[derive(Debug)]
pub struct SiftF2VacPlannedGroupsArgs {
    pub rel: *mut HostRel,
    pub spec: *const CSiftPartSpec,
    pub e: *const CSiftPartitionEntry,
    pub horizon: u64,
    pub cut: CSiftCompactCut,
    pub keep_dead: bool,
    pub mode: c_int,
    pub compact: u8,
    pub settle: *mut bool,
    pub l2_groups: *mut c_int,
}
pub unsafe fn sift_f2_vac_planned_groups(
    SiftF2VacPlannedGroupsArgs {
        rel,
        spec,
        e,
        horizon,
        cut,
        keep_dead,
        mode,
        compact,
        settle,
        l2_groups,
    }: SiftF2VacPlannedGroupsArgs,
) -> c_int {
    unsafe {
        let mut np: c_int = 0;
        let mut ngroups: c_int = 0;
        let mut settle_deltas = false;
        let parts = sift_manifest_read_parts(rel, e, &mut np);
        let groups = sift_f2_vac_plan_partition(SiftF2VacPlanPartitionArgs {
            rel,
            spec,
            e,
            parts,
            np,
            horizon,
            cut,
            keep_dead,
            mode,
            compact,
            budget: sift_f2_vac_plan_budget(u64::MAX),
            ngroups: &mut ngroups,
            settle_deltas: &mut settle_deltas,
            selected: false,
        });
        let mut runs: c_int = 0;
        for k in 0..ngroups.max(0) as usize {
            let g = groups.add(k);
            if sift_f2_vac_mode_runs_group(mode, parts, np, g) {
                runs += 1;
            }
            pg_free((*g).gens);
        }
        pg_free(groups);
        pg_free(parts);
        sift_pg_base::guard::write_opt(settle, settle_deltas);
        sift_pg_base::guard::write_opt(l2_groups, ngroups - runs);
        runs
    }
}
