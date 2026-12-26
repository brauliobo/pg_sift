//! Direct C-ABI entrypoints replacing `src/col/f2/vacuum/{request,plan}.c` (394 C LOC).

use crate::maint_pg_ffi::pace_crash::sift_maint_standby_blocks_tail;
use crate::maint_pg_ffi::pacer::sift_maint_worker_budget_bytes;
use crate::maint_pg_ffi::runtime::sift_maint_enqueue_here;
use crate::maint_pg_ffi::runtime::sift_maint_here_available;
use crate::maint_pg_ffi::runtime::sift_maint_last_run;
use crate::maint_pg_ffi::runtime::sift_maint_note_tail_deferred;
pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_cache_create_context;
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::compact::{sift_compact_group_l0, sift_compact_pressure_target};
use crate::f2d_storage_ffi::abi::{
    CRelFileLocator, pg_alloc, pg_free, sift_f2d_mcxt_reset, sift_f2d_rel_locator,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::{
    sift_compact_ranges_begin, sift_compact_ranges_end,
};
use crate::f2d_storage_ffi::vac_req_seal_ffi::{
    sift_rs_vac_drop_hopeless_light, sift_rs_vac_filter_settled_l0, sift_rs_vac_req_drain,
    sift_rs_vac_req_push,
};
use crate::r3_core_ffi::dispatch::{sift_xact_callback, sift_xact_touch};
use crate::r3_core_ffi::worker::sift_worker_paced;
use crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_refresh_desc;
use crate::r3_f2_pc_ffi::tier_vac_ffi::sift_rs_vac_defer_l2_tiered;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use super::pg_try::{CSiftCompactChain, CSiftCompactGroup, pg_try_void, run_pg_call};
use super::plan_api::sift_compact_plan_chained_cut;
use super::vac_maint_api::{sift_f2_compact_policy, sift_f2_l0_crowded};
use super::vac_run_api::{sift_f2_fold_due_raw, sift_f2_vac_output_budget};

const SIFT_MK_BUILD: c_int = 14;
use crate::f2::storage::abi::consts::SIFT_MK_L0_SETTLE;
use crate::f2::storage::abi::consts::SIFT_MK_TAIL_SHRINK;
const SIFT_MK_DERIVED_REFRESH: c_int = 10;
const SIFT_MAINT_TIER_DEFAULT: c_int = -1;
use crate::f2::storage::abi::consts::SIFT_COMPACT_FOREGROUND;
use crate::f2::storage::abi::consts::SIFT_COMPACT_LIGHT;
const SIFT_COMPACT_FOLD_DELTA: u8 = 1 << 0;
const SIFT_COMPACT_REWRITE_DEAD: u8 = 1 << 1;
const SIFT_COMPACT_SETTLE_L0: u8 = 1 << 2;
use crate::f2::storage::abi::consts::SIFT_CDLA_DIRTY_TIME0;
use crate::f2::storage::abi::consts::SIFT_CDLA_DIRTY_TIME1;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
const SIFT_STAT_MAINT_ASKS: c_int = 12;
const SIFT_ENQ_QUEUED: c_int = 0;
const SIFT_ENQ_UPGRADED: c_int = 2;
const SIFT_ENQ_EVICTED: c_int = 3;

/// C-ABI mirror of `SiftRefreshPolicy` (`src/core/maint/refresh.h`, 32 bytes).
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

/// C-ABI mirror of `SiftMaintReq` (`src/core/maint/maint.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMaintReq {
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

const _: () = assert!(size_of::<CSiftRefreshPolicy>() == 32);
const _: () = assert!(size_of::<CSiftMaintReq>() == 104);

#[derive(Default)]
struct PressureCache {
    loc: CRelFileLocator,
    version: u64,
    target: u64,
}

thread_local! {
    static ASKED_CX: Cell<*mut HostMemCtx> = const { Cell::new(ptr::null_mut()) };
    static ASK_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static PRESSURE_CACHE: RefCell<PressureCache> = RefCell::new(PressureCache::default());
}

#[inline]
unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_parts(rel, e, np_out)
    }
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2v_index_delta_fold, sift_f2v_is_autovac, sift_f2v_l0_max_limit, sift_f2v_my_db_rel,
    sift_f2v_naptime_ms, sift_f2v_now_us, sift_f2v_rel_is_index, sift_f2v_req_check,
    sift_f2v_stat_add, sift_f2v_top_xid,
};

use super::vac_pg_leaves::{sift_f2v_meta_version, sift_f2v_read_col_delta_anchor};

use super::rust_deps::sift_plan_cache_directory;

/// Replaces `sift_w14_maint_enq_one_try` directly in Rust.
///
/// # Safety
/// `req_p` points to a mutable `CSiftMaintReq`.
pub(crate) unsafe fn vac_maint_enq_one_try(
    req_p: *mut c_void,
    kind: c_int,
    db: u32,
    is_prepare: bool,
) -> Result<(), SiftError> {
    // SAFETY: enqueues one maintenance request under `pg_try`.
    unsafe {
        pg_try_void(move || {
            let req = req_p.cast::<CSiftMaintReq>();
            if kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail() {
                sift_maint_note_tail_deferred(db);
            } else {
                if is_prepare {
                    (*req).prepared_xid = sift_f2v_top_xid();
                }
                let res = sift_maint_enqueue_here(req.cast()) as c_int;
                if res == SIFT_ENQ_QUEUED || res == SIFT_ENQ_UPGRADED || res == SIFT_ENQ_EVICTED {
                    sift_f2v_stat_add(SIFT_STAT_MAINT_ASKS, 1);
                }
            }
        })
    }
}

unsafe extern "C" fn ask_queue_cb(event: c_int, _arg: *mut c_void) {
    // XACT_EVENT_COMMIT=0, XACT_EVENT_ABORT=2, XACT_EVENT_PREPARE=3 (PG 18 xact.h)
    let mode = match event {
        2 => 0,
        0 => 1,
        3 => 2,
        _ => return,
    };
    struct ResetAskedGuard;
    impl Drop for ResetAskedGuard {
        fn drop(&mut self) {
            let cx = ASKED_CX.with(Cell::get);
            if !cx.is_null() {
                // SAFETY: resets `asked_cx` on exit/error.
                unsafe { sift_f2d_mcxt_reset(cx) };
            }
        }
    }
    // SAFETY: zero live `Drop` locals across `run_pg_call`.
    unsafe {
        run_pg_call(ptr::null_mut(), || {
            let _g = ResetAskedGuard;
            let mut eb = sift_abi::SiftErrBuf::default();
            let st = sift_rs_vac_req_drain(mode, &mut eb);
            if st != sift_abi::SiftStatus::Ok {
                return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
            }
            Ok(())
        });
    }
}

unsafe fn maint_request_opts(rel: *mut c_void, req: CSiftMaintReq) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let chk = sift_f2v_req_check(rel, req.kind);
        if chk == 0 {
            return true;
        }
        if chk < 0 {
            return false;
        }
        if !sift_maint_here_available() {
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
            cx = sift_cache_create_context(c"sift cache maintenance requests".as_ptr()).cast();
            ASKED_CX.with(|c| c.set(cx));
        }
        let inserted = pg_rs_call_out(rel, false, |ins, eb| {
            sift_rs_vac_req_push(
                req.db,
                req.rel,
                req.kind,
                req.part_id,
                (&raw const req).cast(),
                size_of::<CSiftMaintReq>(),
                ins,
                eb,
            )
        });
        if inserted {
            let dst = pg_alloc(cx, size_of::<CSiftMaintReq>(), false);
            ptr::copy_nonoverlapping(
                (&raw const req).cast::<u8>(),
                dst,
                size_of::<CSiftMaintReq>(),
            );
        }
        true
    }
}

unsafe fn init_maint_req(
    rel: *mut c_void,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> CSiftMaintReq {
    // SAFETY: initializes `CSiftMaintReq` with `(MyDatabaseId, relid)` and optional `key_lo`.
    unsafe {
        let (mut db, mut relid) = (0u32, 0u32);
        sift_f2v_my_db_rel(rel, &mut db, &mut relid);
        let mut req: CSiftMaintReq = zeroed();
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_vac_request_parts`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2_vac_request_parts(
    rel: *mut c_void,
    kind: c_int,
    tier: c_int,
    urgency: u32,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
    horizon: u64,
) -> bool {
    // SAFETY: populates `CSiftMaintReq` and pushes onto per-xact queue.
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
    index: *mut c_void,
    base: u32,
    mut policy: CSiftRefreshPolicy,
    urgency: u32,
    wake: bool,
) {
    // SAFETY: populates `SIFT_MK_DERIVED_REFRESH` request.
    unsafe {
        policy.base = base;
        let (mut db, mut relid) = (0u32, 0u32);
        sift_f2v_my_db_rel(index, &mut db, &mut relid);
        let mut req: CSiftMaintReq = zeroed();
        req.db = db;
        req.rel = relid;
        req.kind = SIFT_MK_DERIVED_REFRESH;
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_queue_refresh(
    index: *mut c_void,
    base: u32,
    policy: CSiftRefreshPolicy,
) {
    // SAFETY: forwards to `queue_refresh_inner`.
    unsafe { queue_refresh_inner(index, base, policy, 0, false) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_queue_refresh_wake(
    index: *mut c_void,
    base: u32,
    policy: CSiftRefreshPolicy,
) {
    // SAFETY: forwards to `queue_refresh_inner`.
    unsafe { queue_refresh_inner(index, base, policy, 1000, true) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_request_settle(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
) {
    // SAFETY: creates delayed `SIFT_MK_L0_SETTLE` request.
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_request_tier(
    rel: *mut c_void,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool {
    // SAFETY: forwards to `sift_f2_vac_request_parts`.
    unsafe { sift_f2_vac_request_parts(rel, kind, tier, 0, part_id, key_lo, false, 0) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_request(
    rel: *mut c_void,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool {
    // SAFETY: forwards to `sift_f2_vac_request_parts`.
    unsafe {
        sift_f2_vac_request_parts(
            rel,
            kind,
            SIFT_MAINT_TIER_DEFAULT,
            0,
            part_id,
            key_lo,
            false,
            0,
        )
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_wake(
    rel: *mut c_void,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool {
    // SAFETY: forwards to `sift_f2_vac_request_parts`.
    unsafe {
        sift_f2_vac_request_parts(
            rel,
            kind,
            SIFT_MAINT_TIER_DEFAULT,
            1000,
            part_id,
            key_lo,
            true,
            0,
        )
    }
}

/* ---- vacuum/plan.c ---- */

pub(crate) unsafe fn sift_f2_vac_plan_budget(budget: u64) -> u64 {
    // SAFETY: computes minimum of worker memory budget, `budget`, and output budget.
    unsafe {
        (sift_maint_worker_budget_bytes(4, 1) as u64)
            .min(budget)
            .min(sift_f2_vac_output_budget())
    }
}

unsafe fn pressure_target(rel: *mut c_void, e: *const CSiftPartitionEntry, selected: bool) -> bool {
    // SAFETY: checks relation-wide L0 pressure target with per-backend version cache.
    unsafe {
        if (*e).l0_count < 2 || !sift_f2_l0_crowded(rel) {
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
            pg_free(mr.entries.cast());
            PRESSURE_CACHE.with(|c| {
                let mut w = c.borrow_mut();
                w.loc = loc;
                w.version = mr.version;
                w.target = target;
            });
        }
        PRESSURE_CACHE.with(|c| c.borrow().target == (*e).part_id)
    }
}

unsafe fn part_settled(rel: *mut c_void, part: *const CSiftPartDesc, horizon: u64) -> bool {
    // SAFETY: checks whether part's DV has settled before `horizon`.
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

#[allow(clippy::too_many_arguments)]
unsafe fn plan_with_ranges(
    rel: *mut c_void,
    part_id: u64,
    spec: *const CSiftPartSpec,
    parts: *const CSiftPartDesc,
    np: c_int,
    budget: u64,
    cut: *const CSiftCompactCut,
    chain: *mut CSiftCompactChain,
    ngroups: *mut c_int,
) -> *mut CSiftCompactGroup {
    // SAFETY: builds compaction range cache, plans chained groups, frees ranges.
    unsafe {
        (*chain).rel = rel;
        (*chain).part_id = part_id;
        (*chain).ranges =
            sift_compact_ranges_begin(rel, part_id as u32, spec.cast(), parts.cast(), np);
        let groups = sift_compact_plan_chained_cut(parts, np, budget, cut, chain, ngroups);
        sift_compact_ranges_end((*chain).ranges);
        groups
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_vac_plan_partition`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_vac_plan_partition(
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    parts: *const CSiftPartDesc,
    np: c_int,
    horizon: u64,
    cut: CSiftCompactCut,
    keep_dead: bool,
    mode: c_int,
    compact: u8,
    budget: u64,
    ngroups: *mut c_int,
    settle_deltas: *mut bool,
    selected: bool,
) -> *mut CSiftCompactGroup {
    // SAFETY: zero live `Drop` locals across `pg_rs_call` and PG C calls.
    unsafe {
        let np_u = np.max(1) as usize;
        let folds = pg_alloc(ptr::null_mut(), np_u * size_of::<u64>(), false).cast::<u64>();
        let settled = pg_alloc(ptr::null_mut(), np_u, true).cast::<bool>();
        let fold = sift_f2v_index_delta_fold(mode);
        let mut chain: CSiftCompactChain = zeroed();
        chain.policy = sift_f2_compact_policy(rel);
        chain.fold_gens = folds;
        chain.l0_crowded = pressure_target(rel, e, selected);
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
            let built = sift_maint_last_run(relid, SIFT_MK_BUILD as u32);
            let defer = pg_rs_call_out(rel, false, |d_out, eb| {
                sift_rs_vac_defer_l2_tiered(
                    (*e).total_bytes,
                    (*e).total_rows,
                    (*e).total_dead,
                    now,
                    built,
                    d_out,
                    eb,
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
                chain.nfold = super::vac_run_api::sift_col_delta_fold_gens(
                    rel,
                    e,
                    parts,
                    np,
                    horizon,
                    fold != 0 || (compact & SIFT_COMPACT_FOLD_DELTA) != 0,
                    folds,
                    0,
                );
            }
            chain.dirty_time = aflags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1);
        }
        for i in 0..np.max(0) as usize {
            if (*parts.add(i)).level == 0 {
                *settled.add(i) = part_settled(rel, parts.add(i), horizon);
            }
        }
        let mut filtered: *mut CSiftPartDesc = ptr::null_mut();
        let mut nfiltered: c_int = 0;
        let mut settled_crowded = false;
        let mut applied = false;
        let l0_max = sift_f2v_l0_max_limit();
        pg_rs_call(rel, |eb| {
            sift_rs_vac_filter_settled_l0(
                parts,
                settled,
                np,
                l0_max,
                &mut filtered,
                &mut nfiltered,
                &mut settled_crowded,
                &mut applied,
                eb,
            )
        });
        let groups = if applied {
            chain.l0_crowded |= settled_crowded;
            let g1 = plan_with_ranges(
                rel,
                (*e).part_id,
                spec,
                filtered,
                nfiltered,
                budget,
                &cut,
                &mut chain,
                ngroups,
            );
            pg_free(filtered.cast());
            if *ngroups == 0 {
                pg_free(g1.cast());
                chain.l0_crowded = orig_crowded;
                plan_with_ranges(
                    rel,
                    (*e).part_id,
                    spec,
                    parts,
                    np,
                    budget,
                    &cut,
                    &mut chain,
                    ngroups,
                )
            } else {
                g1
            }
        } else {
            plan_with_ranges(
                rel,
                (*e).part_id,
                spec,
                parts,
                np,
                budget,
                &cut,
                &mut chain,
                ngroups,
            )
        };
        if mode == SIFT_COMPACT_LIGHT && (compact & SIFT_COMPACT_REWRITE_DEAD) == 0 && *ngroups > 0
        {
            for i in 0..np.max(0) as usize {
                if (*parts.add(i)).level != 0 {
                    *settled.add(i) = part_settled(rel, parts.add(i), horizon);
                }
            }
            pg_rs_call(rel, |eb| {
                sift_rs_vac_drop_hopeless_light(
                    mode,
                    compact,
                    groups.cast(),
                    ngroups,
                    parts,
                    settled,
                    np,
                    eb,
                )
            });
        }
        pg_free(settled.cast());
        pg_free(folds.cast());
        let _ = SIFT_COMPACT_FOREGROUND;
        groups
    }
}

/// # Safety
/// `parts` holds `np` entries; `group` non-null.
pub(crate) unsafe fn sift_f2_vac_mode_runs_group(
    mode: c_int,
    parts: *const CSiftPartDesc,
    np: c_int,
    group: *const CSiftCompactGroup,
) -> bool {
    // SAFETY: checks mode, `drain_l1`, or L0 membership.
    unsafe {
        mode != SIFT_COMPACT_LIGHT
            || (*group).drain_l1
            || sift_compact_group_l0(parts.cast(), np, group.cast(), false, 0.0)
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_vac_planned_groups`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_vac_planned_groups(
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    horizon: u64,
    cut: CSiftCompactCut,
    keep_dead: bool,
    mode: c_int,
    compact: u8,
    settle: *mut bool,
    l2_groups: *mut c_int,
) -> c_int {
    // SAFETY: plans partition groups, counts runnable groups, frees plan.
    unsafe {
        let mut np: c_int = 0;
        let mut ngroups: c_int = 0;
        let mut settle_deltas = false;
        let parts = sift_manifest_read_parts(rel, e, &mut np);
        let groups = sift_f2_vac_plan_partition(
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
            sift_f2_vac_plan_budget(u64::MAX),
            &mut ngroups,
            &mut settle_deltas,
            false,
        );
        let mut runs: c_int = 0;
        for k in 0..ngroups.max(0) as usize {
            let g = groups.add(k);
            if sift_f2_vac_mode_runs_group(mode, parts, np, g) {
                runs += 1;
            }
            pg_free((*g).gens.cast());
        }
        pg_free(groups.cast());
        pg_free(parts.cast());
        if !settle.is_null() {
            *settle = settle_deltas;
        }
        if !l2_groups.is_null() {
            *l2_groups = ngroups - runs;
        }
        runs
    }
}
