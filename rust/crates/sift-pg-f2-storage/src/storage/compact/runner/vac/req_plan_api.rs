use crate::f2::storage::abi::base::{CRelFileLocator, pg_free, sift_f2d_mcxt_reset};
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry};
use crate::f2::storage::compact::core::{CompactGroupRef, sift_compact_l0_pressure};
use crate::f2::storage::compact::vac_req_seal::{
    sift_rs_vac_drop_hopeless_light, sift_rs_vac_filter_settled_l0, sift_rs_vac_req_drain, sift_rs_vac_req_push,
};
use crate::f2::storage::l0::delvec::api::sift_dv_refresh_desc;
use crate::storage::build::compact_hooks::CompactRanges;
use crate::storage::compact::plan::sift_rs_compact_plan_groups;
use crate::storage::compact::runner::pg_try::{CSiftCompactChain, CSiftCompactGroup, pg_try_void, run_pg_call};
use crate::storage::compact::runner::vac::maint_api::{sift_f2_compact_policy, sift_f2_l0_crowded};
use crate::storage::compact::runner::vac::run_types::{sift_f2_fold_due_raw, sift_f2_vac_output_budget};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_compact::vacuum::vac_defer_l2_tiered;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in, context_ptr};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{GetCurrentTimestamp, GetTopTransactionIdIfAny};
const BUILD_REQUEST_KIND: c_int = 14;
use crate::abi::consts::SIFT_MAINT_TIER_DEFAULT;
use crate::f2::consts::DERIVED_REFRESH_KIND;
use crate::f2::storage::abi::consts::{
    SIFT_COMPACT_FOREGROUND, SIFT_COMPACT_LIGHT, SIFT_MK_L0_SETTLE, SIFT_MK_TAIL_SHRINK,
};
const SIFT_COMPACT_FOLD_DELTA: u8 = 1 << 0;
const SIFT_COMPACT_REWRITE_DEAD: u8 = 1 << 1;
const SIFT_COMPACT_SETTLE_L0: u8 = 1 << 2;
use crate::f2::storage::abi::consts::{SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_PARTENTRY_HAS_COL_DELTA};
const MAINT_REQUEST_STAT: c_int = 12;
const REQUEST_QUEUED: c_int = 0;
const REQUEST_UPGRADED: c_int = 2;
const REQUEST_EVICTED: c_int = 3;
use crate::host::CMaintReq;
pub use sift_maint::sched::request::CRefreshPolicy as CSiftRefreshPolicy;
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
    sift_f2c_l0_max, sift_f2v_index_delta_fold, sift_f2v_is_autovac, sift_f2v_naptime_ms, sift_f2v_rel_is_index,
    sift_f2v_req_check, sift_f2v_stat_add,
};
use crate::f2::storage::compact::runner::vac::maint_api::sift_manifest_read_parts;
use crate::storage::compact::runner::rust_deps::sift_plan_cache_directory;
use crate::storage::compact::runner::vac::pg_leaves::{sift_f2v_meta_version, sift_f2v_read_col_delta_anchor};
pub(crate) unsafe fn vac_maint_enq_one_try(req: &mut CMaintReq, is_prepare: bool) -> Result<(), SiftError> {
    unsafe {
        pg_try_void(move || {
            let (kind, db) = (req.kind as i32, req.db);
            if kind == SIFT_MK_TAIL_SHRINK && (crate::host::bindings().maint.sift_maint_standby_blocks_tail)() {
                (crate::host::bindings().maint.sift_maint_note_tail_deferred)(db);
            } else {
                if is_prepare {
                    req.prepared_xid = GetTopTransactionIdIfAny();
                }
                let res = (crate::host::bindings().maint.sift_maint_enqueue_here)(req) as i32;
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
        run_pg_call(None, || {
            let _g = ResetAskedGuard;
            sift_rs_vac_req_drain(mode)?;
            Ok(())
        });
    }
}
unsafe fn maint_request_opts(rel: &HostRel, req: CMaintReq) -> bool {
    unsafe {
        let chk = sift_f2v_req_check(rel.as_ptr(), req.kind as i32);
        if chk == 0 {
            return true;
        }
        if chk < 0 || !(crate::host::bindings().maint.sift_maint_here_available)() {
            return false;
        }
        if req.kind as i32 == SIFT_MK_TAIL_SHRINK && (crate::host::bindings().maint.sift_maint_standby_blocks_tail)() {
            (crate::host::bindings().maint.sift_maint_note_tail_deferred)(req.db);
            return true;
        }
        (crate::host::bindings().crt.sift_xact_touch)();
        if !ASK_REGISTERED.with(Cell::get) {
            (crate::host::bindings().crt.sift_xact_callback)(Some(ask_queue_cb), ptr::null_mut());
            ASK_REGISTERED.with(|c| c.set(true));
        }
        let mut cx = ASKED_CX.with(Cell::get);
        if cx.is_null() {
            cx = (crate::host::bindings().crt.sift_cache_create_context)(c"sift cache maintenance requests".as_ptr());
            ASKED_CX.with(|c| c.set(cx));
        }
        let inserted = sift_rs_vac_req_push(req);
        if inserted {
            let dst = callback_result(alloc_typed_in::<u8>(context_ptr(cx.as_ref()), size_of::<CMaintReq>(), false));
            sift_pg_base::guard::copy_opt((&raw const req).cast::<u8>(), dst, size_of::<CMaintReq>());
        }
        true
    }
}
unsafe fn init_maint_req(
    rel: &HostRel,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: Option<&[u8; 40]>,
) -> CMaintReq {
    unsafe {
        let mut req = CMaintReq::default();
        req.db = sift_pg_base::pg::externs::MyDatabaseId;
        req.rel = rel.oid();
        req.kind = kind as u32;
        req.tier = tier;
        req.part_id = part_id;
        if let Some(key) = key_lo {
            req.part_key.raw = *key;
        }
        req
    }
}

pub unsafe fn sift_f2_vac_request_parts(
    rel: &HostRel,
    kind: c_int,
    tier: c_int,
    urgency: u32,
    part_id: u64,
    key_lo: Option<&[u8; 40]>,
    wake_backoff: bool,
    horizon: u64,
) -> bool {
    unsafe {
        let mut req = init_maint_req(rel, kind, tier, part_id, key_lo.filter(|_| part_id != 0));
        req.urgency = urgency;
        req.wake_backoff = wake_backoff;
        req.horizon = horizon;
        maint_request_opts(rel, req)
    }
}
unsafe fn queue_refresh_inner(index: &HostRel, base: u32, mut policy: CSiftRefreshPolicy, urgency: u32, wake: bool) {
    unsafe {
        policy.base = base;
        let mut req = CMaintReq::default();
        req.db = sift_pg_base::pg::externs::MyDatabaseId;
        req.rel = index.oid();
        req.kind = DERIVED_REFRESH_KIND as u32;
        req.tier = SIFT_MAINT_TIER_DEFAULT;
        req.urgency = urgency;
        req.wake_backoff = wake;
        req.part_key.set_refresh(policy);
        let _ = maint_request_opts(index, req);
    }
}
pub unsafe extern "C" fn sift_f2_queue_refresh(index: *mut HostRel, base: u32, policy: CSiftRefreshPolicy) {
    unsafe { queue_refresh_inner(&*index, base, policy, 0, false) };
}
pub unsafe extern "C" fn sift_f2_queue_refresh_wake(index: *mut HostRel, base: u32, policy: CSiftRefreshPolicy) {
    unsafe { queue_refresh_inner(&*index, base, policy, 1000, true) };
}
pub unsafe fn sift_f2_maint_request_settle(rel: &HostRel, part_id: u64, key_lo: &[u8; 40]) {
    unsafe {
        let mut req = init_maint_req(rel, SIFT_MK_L0_SETTLE, SIFT_MAINT_TIER_DEFAULT, part_id, Some(key_lo));
        req.not_before = GetCurrentTimestamp() + i64::from(sift_f2v_naptime_ms()) * 1000;
        let _ = maint_request_opts(rel, req);
    }
}
pub unsafe fn sift_f2_maint_request_tier(
    rel: &HostRel,
    kind: c_int,
    tier: c_int,
    part_id: u64,
    key_lo: Option<&[u8; 40]>,
) -> bool {
    unsafe { sift_f2_vac_request_parts(rel, kind, tier, 0, part_id, key_lo, false, 0) }
}
/// Asks the maintenance for work of `kind` on the relation, or on one partition of it by id and lower key.
pub fn maint_request(rel: &HostRel, kind: c_int, part: Option<(u64, &[u8; 40])>) -> Result<bool, SiftError> {
    let (id, key) = part.map_or((0, None), |(id, key)| (id, Some(key)));
    unsafe { pg_try_call(|| sift_f2_maint_request_tier(rel, kind, SIFT_MAINT_TIER_DEFAULT, id, key)) }
}
pub unsafe extern "C" fn sift_f2_maint_request(
    rel: *mut HostRel,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
) -> bool {
    unsafe {
        sift_f2_vac_request_parts(
            &*rel,
            kind,
            SIFT_MAINT_TIER_DEFAULT,
            0,
            part_id,
            key_lo.cast::<[u8; 40]>().as_ref(),
            false,
            0,
        )
    }
}
pub unsafe extern "C" fn sift_f2_maint_wake(rel: *mut HostRel, kind: c_int, part_id: u64, key_lo: *const u8) -> bool {
    unsafe {
        sift_f2_vac_request_parts(
            &*rel,
            kind,
            SIFT_MAINT_TIER_DEFAULT,
            1000,
            part_id,
            key_lo.cast::<[u8; 40]>().as_ref(),
            true,
            0,
        )
    }
}
/* ---- vacuum/plan.c ---- */
pub fn sift_f2_vac_plan_budget(budget: u64) -> u64 {
    ((crate::host::bindings().maint.sift_maint_worker_budget_bytes)(4, 1) as u64)
        .min(budget)
        .min(sift_f2_vac_output_budget())
}
unsafe fn pressure_target(rel: &HostRel, e: &CSiftPartitionEntry, selected: bool) -> bool {
    unsafe {
        if e.l0_count < 2 || !sift_f2_l0_crowded(rel) {
            return false;
        }
        if selected {
            return true;
        }
        let loc = rel.locator();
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
            let target = sift_compact_l0_pressure(opt_slice(mr.entries.cast(), mr.n.max(0) as usize)).target_part_id;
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
unsafe fn part_settled(rel: &HostRel, part: &CSiftPartDesc, horizon: u64) -> bool {
    unsafe {
        let mut d = *part;
        if d.dv_blk == INVALID_BLOCK_NUMBER {
            return true;
        }
        let _ = sift_dv_refresh_desc(rel, &mut *((&raw mut d).cast()));
        d.dv_blk == INVALID_BLOCK_NUMBER
            || if d.dv_max_xid != 0 {
                d.dv_max_xid < horizon
            } else {
                (d.flags & SIFT_PART_FLAG_DV_SETTLED as u16) != 0
            }
    }
}

unsafe fn plan_with_ranges<'a>(
    rel: &HostRel,
    part_id: u64,
    spec: &CSiftPartSpec,
    parts: &[CSiftPartDesc],
    budget: u64,
    cut: &CSiftCompactCut,
    chain: &mut CSiftCompactChain,
) -> &'a mut [CSiftCompactGroup] {
    unsafe {
        chain.rel = rel.as_ptr();
        chain.part_id = part_id;
        pg_result_out(rel.as_ptr(), &mut [][..], |out| {
            let ranges = CompactRanges::open(rel, part_id as u32, spec, parts)?;
            let groups = sift_rs_compact_plan_groups(
                sift_pg_base::pg::context(sift_pg_base::pg::mcxt_current()),
                parts,
                None,
                budget,
                Some(cut),
                Some(chain),
                ranges,
            )?;
            *out = groups.leak();
            Ok(())
        })
    }
}

pub unsafe fn sift_f2_vac_plan_partition<'a>(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    e: &CSiftPartitionEntry,
    parts: &[CSiftPartDesc],
    horizon: u64,
    cut: CSiftCompactCut,
    keep_dead: bool,
    mode: c_int,
    compact: u8,
    budget: u64,
    settle_deltas: &mut bool,
    selected: bool,
) -> &'a mut [CSiftCompactGroup] {
    unsafe {
        let np_u = parts.len().max(1);
        let folds = callback_result(alloc_typed::<u64>(np_u, false));
        let settled = callback_result(alloc_typed::<bool>(np_u, true));
        let fold = sift_f2v_index_delta_fold(mode);
        let mut chain: CSiftCompactChain = FromZeros::new_zeroed();
        chain.policy = sift_f2_compact_policy(rel.as_ptr());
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
        if (crate::host::bindings().crt.sift_worker_paced)() || sift_f2v_is_autovac() {
            let now = GetCurrentTimestamp();
            let built = (crate::host::bindings().maint.sift_maint_last_run)(rel.oid(), BUILD_REQUEST_KIND as u32);
            chain.defer_l2_tiered = vac_defer_l2_tiered(e.total_bytes, e.total_rows, e.total_dead, now, built);
        }
        if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            let (mut npages, mut aflags, mut head) = (0u32, 0u16, 0u32);
            sift_f2v_read_col_delta_anchor(rel, e, &mut npages, &mut aflags, &mut head);
            let sp = spec;
            *settle_deltas = fold != 2
                && sift_f2v_rel_is_index(rel)
                && sp.preagg_decl.is_null()
                && sp.kll.is_null()
                && !sift_f2_fold_due_raw(rel, npages, aflags, e.total_bytes);
            if !*settle_deltas {
                chain.nfold = crate::storage::compact::runner::pg_try::sift_col_delta_fold_gens(
                    rel,
                    e,
                    parts,
                    horizon,
                    fold != 0 || (compact & SIFT_COMPACT_FOLD_DELTA) != 0,
                    sift_pg_base::guard::opt_slice_mut(folds.cast(), parts.len()),
                );
            }
            chain.dirty_time = aflags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1);
        }
        for (i, part) in parts.iter().enumerate() {
            if part.level == 0 {
                *settled.add(i) = part_settled(rel, part, horizon);
            }
        }
        let settled_flags = opt_slice(settled, parts.len());
        let mut groups = if let Some((filtered, crowded)) =
            sift_rs_vac_filter_settled_l0(parts, settled_flags, sift_f2c_l0_max() as u32)
        {
            chain.l0_crowded |= crowded;
            let g1 = plan_with_ranges(rel, e.part_id, spec, &filtered, budget, &cut, &mut chain);
            if g1.is_empty() {
                pg_free(g1.as_mut_ptr());
                chain.l0_crowded = orig_crowded;
                plan_with_ranges(rel, e.part_id, spec, parts, budget, &cut, &mut chain)
            } else {
                g1
            }
        } else {
            plan_with_ranges(rel, e.part_id, spec, parts, budget, &cut, &mut chain)
        };
        if mode == SIFT_COMPACT_LIGHT && (compact & SIFT_COMPACT_REWRITE_DEAD) == 0 && !groups.is_empty() {
            for (i, part) in parts.iter().enumerate() {
                if part.level != 0 {
                    *settled.add(i) = part_settled(rel, part, horizon);
                }
            }
            let keep = sift_rs_vac_drop_hopeless_light(mode, compact, groups, parts, opt_slice(settled, parts.len()));
            groups = &mut groups[..keep];
        }
        pg_free(settled);
        pg_free(folds);
        let _ = SIFT_COMPACT_FOREGROUND;
        groups
    }
}
pub unsafe fn sift_f2_vac_planned_groups(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    e: &CSiftPartitionEntry,
    horizon: u64,
    cut: CSiftCompactCut,
    keep_dead: bool,
    mode: c_int,
    compact: u8,
    settle: Option<&mut bool>,
    l2_groups: Option<&mut c_int>,
) -> c_int {
    unsafe {
        let mut settle_deltas = false;
        let owned = sift_manifest_read_parts(rel, e);
        let parts = owned.as_deref().unwrap_or_default();
        let groups = sift_f2_vac_plan_partition(
            rel,
            spec,
            e,
            parts,
            horizon,
            cut,
            keep_dead,
            mode,
            compact,
            sift_f2_vac_plan_budget(u64::MAX),
            &mut settle_deltas,
            false,
        );
        let mut runs: c_int = 0;
        let descriptors = opt_slice(parts.as_ptr().cast(), parts.len());
        let ngroups = groups.len() as c_int;
        for g in groups.iter() {
            let group = CompactGroupRef { gens: opt_slice(g.gens, g.n.max(0) as usize), join: g.join };
            if mode != SIFT_COMPACT_LIGHT || g.drain_l1 || group.is_l0(descriptors, false, 0.0) {
                runs += 1;
            }
            pg_free(g.gens);
        }
        pg_free(groups.as_mut_ptr());
        if let Some(settle) = settle {
            *settle = settle_deltas;
        }
        if let Some(l2) = l2_groups {
            *l2 = ngroups - runs;
        }
        runs
    }
}
