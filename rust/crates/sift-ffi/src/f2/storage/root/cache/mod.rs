//! Format 2 per-backend plan snapshot cache (replaces `src/host_pg/f2_cache_pg.c`).

mod load;
mod prims;
pub mod views;

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use std::collections::HashMap;

use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::manifest_ops::sift_rs_mf_leaf_search;
use crate::f2d_storage_ffi::abi::{CRelFileLocator, pg_free};
use crate::f2d_storage_ffi::abi_structs::{CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk, sift_f2s3_tail_mcxt_alloc_in_try,
    sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current,
};
use crate::f2e_f2agg_ffi::f2_root_ffi::{
    F2RsCardKeepMetaC, F2RsPartFpEntryC, F2RsPartKeyC, F2RsPlanPartStatInC, F2RsPlanPartStatsOutC,
    sift_f2rs_admit_directory_bytes, sift_f2rs_aggregate_plan_part_stats,
    sift_f2rs_build_part_id_table, sift_f2rs_fingerprint_plan_parts,
    sift_f2rs_match_next_scope_maps, sift_f2rs_match_reused_partlists, sift_f2rs_part_id_table_len,
    sift_f2rs_plan_snap_memo_get, sift_f2rs_plan_snap_memo_put, sift_f2rs_should_keep_card_view,
};
use crate::guard::{opt_slice, run_ffi};
use crate::plan_cache_ffi::{
    CPlanCtxAction, CPlanViewState, SIFT_PLAN_ACT_ADOPT_IN, SIFT_PLAN_ACT_DELETE_CX,
    sift_rs_plan_cache_drain_actions, sift_rs_plan_cache_is_pinned, sift_rs_plan_cache_is_retired,
    sift_rs_plan_cache_mark_live, sift_rs_plan_cache_mark_private,
    sift_rs_plan_cache_on_context_deleted, sift_rs_plan_cache_pin, sift_rs_plan_cache_register,
    sift_rs_plan_cache_replace_card, sift_rs_plan_cache_retire, sift_rs_plan_cache_share_card,
    sift_rs_plan_cache_unlink_for_refresh, sift_rs_plan_cache_unpin,
};
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_core_ffi::cachebudget_evict::{
    sift_cache_cx_bytes, sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact,
};
use crate::r3_f2_pc_ffi::{pg_alloc_cur, pg_rs_call_out};

const PART_ID_HT_MIN_PARTITIONS: c_int = 16;
const SIFT_PLAN_ACT_BATCH: usize = 16;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_L1_COUNT_BIT;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_L1_SHIFT;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CShmIndexMeta {
    pub locator: CRelFileLocator,
    pub state_flags: u32,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub partdir_root_blk: u32,
    pub scope_dir_blk: u32,
    pub partdir_level: u16,
    pub nscopes: u16,
    pub npartitions: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub oldest_active_xid: u32,
    pub meta_flags: u32,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub vm_all_visible_vblocks: u32,
    pub vm_all_frozen_vblocks: u32,
    pub l0_count_plus_one: u64,
    pub vm_total_vblocks: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub nparts: c_int,
    pub parts: *mut CSiftPartDesc,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPlanCardPart {
    pub part_gen: u64,
    pub header_blk: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPlanTailStats {
    pub addr_frac: f64,
    pub has_l0: bool,
}

/// Exact C-ABI mirror of `SiftPlanSnapshot` (`src/col/f2/cache.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPlanSnapshot {
    pub locator: CRelFileLocator,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub tail_appends: u64,
    pub tail_stats: CPlanTailStats,
    pub tail_stats_cached: bool,
    pub npartitions: c_int,
    pub partitions: *mut CSiftPartitionEntry,
    pub partlists: *mut CPlanPartList,
    pub tails: *mut c_void,
    pub part_id_ht: *mut u32,
    pub part_id_mask: u32,
    pub nscopes: c_int,
    pub scopes: *mut CSiftManifestScopeRef,
    pub scope_maps: *mut c_void,
    pub nscope_maps: c_int,
    pub preagg: *mut c_void,
    pub card_view: *mut c_void,
    pub card_cx: *mut c_void,
    pub lifecycle_id: u64,
    pub card_cb: [usize; 3],
    pub card_old: *mut c_void,
    pub card_built: bool,
    pub card_schema_hash: u32,
    pub card_version: u64,
    pub card_live_rows: u64,
    pub card_nparts: u32,
    pub card_nsampled: c_int,
    pub card_sampled: [CPlanCardPart; 16],
    pub checked_plan: u64,
    pub slabs_in_memory: bool,
    pub cx: *mut c_void,
    pub size: usize,
    pub pins: c_int,
    pub retired: bool,
    pub used: u64,
    pub node: [usize; 2],
    pub queue: [usize; 2],
    pub fingerprinted: bool,
    pub parts_fp: u64,
    pub visibility_fp: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CManifestRoute {
    pub entry: CSiftPartitionEntry,
    pub version: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPlanPartStats {
    pub nparts: u64,
    pub uncompacted: u64,
    pub tails: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct F2CacheEnv {
    pub(crate) locator: CRelFileLocator,
    pub(crate) is_unique: bool,
    pub(crate) stress: bool,
    pub(crate) inval: u64,
    pub(crate) cid: u32,
    pub(crate) memo_cx: *mut c_void,
    pub(crate) plan_id: u64,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
pub(crate) struct LocKey(u32, u32, u32);

impl LocKey {
    fn of(l: CRelFileLocator) -> Self {
        Self(l.spc_oid, l.db_oid, l.rel_number)
    }
}

pub(crate) struct PlanMetaEntry {
    inval: u64,
    cid: u32,
    meta: CShmIndexMeta,
}

pub(crate) struct CacheState {
    pub(crate) cache_cx: *mut c_void,
    pub(crate) by_loc: HashMap<LocKey, *mut CSiftPlanSnapshot>,
    /// Live snapshots in LRU order (oldest first).
    pub(crate) lru: Vec<*mut CSiftPlanSnapshot>,
    pub(crate) meta_plan_id: u64,
    pub(crate) meta_memo: HashMap<LocKey, PlanMetaEntry>,
}

impl CacheState {
    fn new() -> Self {
        Self {
            cache_cx: ptr::null_mut(),
            by_loc: HashMap::new(),
            lru: Vec::new(),
            meta_plan_id: 0,
            meta_memo: HashMap::new(),
        }
    }

    fn touch(&mut self, s: *mut CSiftPlanSnapshot) {
        if let Some(pos) = self.lru.iter().position(|&p| p == s) {
            self.lru.remove(pos);
        }
        self.lru.push(s);
    }

    pub(crate) fn unlink(&mut self, s: *mut CSiftPlanSnapshot) {
        if let Some(pos) = self.lru.iter().position(|&p| p == s) {
            self.lru.remove(pos);
        }
        // SAFETY: `s` is live.
        let key = LocKey::of(unsafe { (*s).locator });
        if self.by_loc.get(&key).copied() == Some(s) {
            self.by_loc.remove(&key);
        }
    }
}

thread_local! {
    pub(crate) static CACHE: RefCell<CacheState> = RefCell::new(CacheState::new());
}

use self::prims::{
    sift_f2s3_cache_counted_note, sift_f2s3_cache_cx_ops, sift_f2s3_cache_env,
    sift_f2s3_cache_init_cx_try, sift_f2s3_cache_meta_shm_try, sift_f2s3_cache_preagg_free,
    sift_f2s3_cache_preagg_get, sift_f2s3_cache_preagg_put_try, sift_f2s3_cache_preagg_set_cov,
    sift_f2s3_cache_read_dir_try, sift_f2s3_cache_scope_map_key, sift_f2s3_cache_scope_map_read,
    sift_f2s3_cache_scope_map_sizeof, sift_f2s3_cache_scope_map_write, sift_f2s3_cache_stat_bump,
    sift_f2s3_cache_step_visit, sift_f2s3_cache_struct_end,
};

#[inline]
pub(crate) unsafe fn ensure_lifecycle(s: *mut CSiftPlanSnapshot) -> u64 {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    if sr.lifecycle_id == 0 {
        let cx = if !sr.cx.is_null() { sr.cx } else { s.cast() };
        sr.lifecycle_id = unsafe { sift_rs_plan_cache_register(cx) };
    }
    sr.lifecycle_id
}

#[inline]
unsafe fn sync_lifecycle(s: *mut CSiftPlanSnapshot, st: &CPlanViewState) {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    sr.pins = st.pins as c_int;
    sr.retired = st.retired;
    sr.card_cx = st.card_cx;
    sr.card_old = st.first_retired_card;
}

unsafe fn run_plan_actions(acts: &[CPlanCtxAction]) {
    for a in acts {
        if a.kind == SIFT_PLAN_ACT_ADOPT_IN {
            // SAFETY: adopts child context into parent.
            unsafe { sift_f2s3_cache_cx_ops(0, a.child, a.parent, ptr::null_mut()) };
        } else if a.kind == SIFT_PLAN_ACT_DELETE_CX {
            // SAFETY: deletes context.
            unsafe { sift_f2s3_cache_cx_ops(1, a.child, ptr::null_mut(), ptr::null_mut()) };
        }
    }
}

unsafe fn apply_plan_actions(acts: &[CPlanCtxAction], mut more: bool) {
    // SAFETY: applies initial batch then drains remaining.
    unsafe { run_plan_actions(acts) };
    let mut extra = [CPlanCtxAction {
        kind: 0,
        child: ptr::null_mut(),
        parent: ptr::null_mut(),
    }; SIFT_PLAN_ACT_BATCH];
    while more {
        let m = unsafe {
            sift_rs_plan_cache_drain_actions(extra.as_mut_ptr(), SIFT_PLAN_ACT_BATCH, &mut more)
        };
        unsafe { run_plan_actions(&extra[..m]) };
    }
}

#[inline]
fn empty_actions() -> [CPlanCtxAction; SIFT_PLAN_ACT_BATCH] {
    [CPlanCtxAction {
        kind: 0,
        child: ptr::null_mut(),
        parent: ptr::null_mut(),
    }; SIFT_PLAN_ACT_BATCH]
}

unsafe fn lifecycle_step(s: *mut CSiftPlanSnapshot, id: u64, retire: bool) -> bool {
    let mut acts = empty_actions();
    let mut st: CPlanViewState = unsafe { zeroed() };
    let mut deleted = false;
    let mut flag = false;
    let mut more = false;
    let n = unsafe {
        if retire {
            sift_rs_plan_cache_retire(
                id,
                &mut deleted,
                &mut flag,
                &mut st,
                acts.as_mut_ptr(),
                SIFT_PLAN_ACT_BATCH,
                &mut more,
            )
        } else {
            sift_rs_plan_cache_unpin(
                id,
                &mut deleted,
                &mut flag,
                &mut st,
                acts.as_mut_ptr(),
                SIFT_PLAN_ACT_BATCH,
                &mut more,
            )
        }
    };
    if deleted {
        unsafe { (*s).lifecycle_id = 0 };
    } else {
        unsafe { sync_lifecycle(s, &st) };
    }
    unsafe { apply_plan_actions(&acts[..n], more) };
    flag
}

unsafe fn unpin_step(s: *mut CSiftPlanSnapshot) -> bool {
    let id = unsafe { ensure_lifecycle(s) };
    unsafe { lifecycle_step(s, id, false) }
}

unsafe extern "C" fn snap_card_release_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let s = arg.cast::<CSiftPlanSnapshot>();
    let id = unsafe { (*s).lifecycle_id };
    if id == 0 {
        return;
    }
    unsafe { (*s).lifecycle_id = 0 };
    let mut acts = empty_actions();
    let mut more = false;
    let n = unsafe {
        sift_rs_plan_cache_on_context_deleted(id, acts.as_mut_ptr(), SIFT_PLAN_ACT_BATCH, &mut more)
    };
    unsafe { apply_plan_actions(&acts[..n], more) };
}

unsafe extern "C" fn unpin_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let s = arg.cast::<CSiftPlanSnapshot>();
    if unsafe { unpin_step(s) } {
        unsafe { (*s).used = sift_cache_tick() };
    }
}

pub(crate) unsafe fn retire_snap(s: *mut CSiftPlanSnapshot) -> bool {
    let id = unsafe { ensure_lifecycle(s) };
    if sift_rs_plan_cache_is_retired(id) {
        return sift_rs_plan_cache_is_pinned(id);
    }
    CACHE.with(|c| c.borrow_mut().unlink(s));
    unsafe { lifecycle_step(s, id, true) }
}

pub(crate) fn find_victim(force: bool, stress: bool) -> *mut CSiftPlanSnapshot {
    CACHE.with(|cell| {
        let st = cell.borrow();
        let len = st.lru.len();
        for (idx, &s) in st.lru.iter().enumerate() {
            // SAFETY: live snapshot in `st.lru`.
            let sr = unsafe { &*s };
            if sr.pins > 0 {
                continue;
            }
            let is_newest = idx + 1 == len;
            if !force
                && !stress
                && is_newest
                && sift_cache_used_in_xact(sr.used)
                && sr.size <= sift_cache_limit_bytes() / 4
            {
                return ptr::null_mut();
            }
            return s;
        }
        ptr::null_mut()
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_cache_oldest_rs(_ctx: *mut c_void) -> u64 {
    let s = find_victim(false, false);
    if s.is_null() {
        u64::MAX
    } else {
        // SAFETY: `s` is live.
        unsafe { (*s).used }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_cache_evict_one_rs(_ctx: *mut c_void) -> bool {
    let s = find_victim(false, false);
    if s.is_null() {
        return false;
    }
    unsafe { retire_snap(s) };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_cache_evict_all_rs(_ctx: *mut c_void) {
    // SAFETY: evicts all unpinned snapshots.
    unsafe { sift_plan_cache_evict_all() };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_cache_bytes_rs(_ctx: *mut c_void) -> usize {
    let cx = CACHE.with(|c| c.borrow().cache_cx);
    // SAFETY: `sift_cache_cx_bytes` handles null safely.
    unsafe { sift_cache_cx_bytes(cx) }
}

pub(crate) unsafe fn ensure_cache_init() -> Result<*mut c_void, SiftError> {
    let existing = CACHE.with(|c| c.borrow().cache_cx);
    if !existing.is_null() {
        return Ok(existing);
    }
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_cache_init_cx_try(&mut cx, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    CACHE.with(|c| c.borrow_mut().cache_cx = cx);
    Ok(cx)
}

pub(crate) unsafe fn pin_snap(
    s: *mut CSiftPlanSnapshot,
    mcxt: *mut c_void,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    let id = unsafe { ensure_lifecycle(s) };
    let mut st: CPlanViewState = unsafe { zeroed() };
    if unsafe { sift_rs_plan_cache_pin(id, &mut st) } {
        unsafe { sync_lifecycle(s, &st) };
    }
    unsafe { (*s).used = sift_cache_tick() };
    CACHE.with(|c| c.borrow_mut().touch(s));
    let mut eb = SiftErrBuf::zeroed();
    let rst = unsafe {
        sift_host_mcxt_register_cb(mcxt.cast::<HostMemCtx>(), unpin_cb, s.cast(), &mut eb)
    };
    if rst != SiftStatus::Ok {
        return Err(err_from_buf(rst, &eb));
    }
    Ok(s)
}

pub(crate) unsafe fn alloc_in(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_tail_mcxt_alloc_in_try(cx, bytes.max(1), zero, &mut out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(out)
}

use self::load::build_snap;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_card_replace(s: *mut CSiftPlanSnapshot, card_cx: *mut c_void) {
    let id = unsafe { ensure_lifecycle(s) };
    let mut acts = empty_actions();
    let mut st: CPlanViewState = unsafe { zeroed() };
    let mut more = false;
    let n = unsafe {
        sift_rs_plan_cache_replace_card(
            id,
            card_cx,
            &mut st,
            acts.as_mut_ptr(),
            SIFT_PLAN_ACT_BATCH,
            &mut more,
        )
    };
    unsafe {
        sync_lifecycle(s, &st);
        apply_plan_actions(&acts[..n], more);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_evict_all() {
    loop {
        let s = find_victim(true, false);
        if s.is_null() {
            break;
        }
        unsafe { retire_snap(s) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_forget(locator: *const CRelFileLocator) {
    if locator.is_null() {
        return;
    }
    let key = LocKey::of(unsafe { *locator });
    let hit = CACHE.with(|c| c.borrow().by_loc.get(&key).copied());
    if let Some(s) = hit {
        unsafe { retire_snap(s) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_manifest_meta(rel: *mut c_void) -> CShmIndexMeta {
    unsafe {
        pg_rs_call_out(rel, CShmIndexMeta::default(), |out, eb| {
            sift_f2s3_cache_meta_shm_try(rel, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_manifest_meta_plan(rel: *mut c_void) -> CShmIndexMeta {
    unsafe {
        pg_rs_call_out(rel, CShmIndexMeta::default(), |out, eb| {
            run_ffi(eb, || {
                let mut env: F2CacheEnv = zeroed();
                sift_f2s3_cache_env(rel, &mut env);
                if env.memo_cx.is_null() {
                    let mut ceb = SiftErrBuf::zeroed();
                    let st = sift_f2s3_cache_meta_shm_try(rel, out, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    return Ok(());
                }
                let key = LocKey::of(env.locator);
                let hit = CACHE.with(|c| {
                    let mut st = c.borrow_mut();
                    if st.meta_plan_id != env.plan_id {
                        st.meta_memo.clear();
                        st.meta_plan_id = env.plan_id;
                    }
                    st.meta_memo
                        .get(&key)
                        .filter(|e| e.inval == env.inval && e.cid == env.cid)
                        .map(|e| e.meta)
                });
                if let Some(m) = hit {
                    *out = m;
                    return Ok(());
                }
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_cache_meta_shm_try(rel, out, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let m = *out;
                CACHE.with(|c| {
                    c.borrow_mut().meta_memo.insert(
                        key,
                        PlanMetaEntry {
                            inval: env.inval,
                            cid: env.cid,
                            meta: m,
                        },
                    );
                });
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_directory(rel: *mut c_void) -> CSiftManifestRead {
    unsafe {
        pg_rs_call_out(rel, zeroed(), |out, eb| {
            run_ffi(eb, || {
                let mut env: F2CacheEnv = zeroed();
                sift_f2s3_cache_env(rel, &mut env);
                let mut meta = CShmIndexMeta::default();
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_cache_meta_shm_try(rel, &mut meta, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let key = LocKey::of(env.locator);
                if let Some(s) = CACHE.with(|c| c.borrow().by_loc.get(&key).copied())
                    && (*s).manifest_version == meta.manifest_version
                {
                    let n = usize::try_from((*s).npartitions).unwrap_or(0);
                    let bytes = n * size_of::<CSiftPartitionEntry>();
                    let copy = pg_alloc_cur(bytes.max(1), false)?.cast::<CSiftPartitionEntry>();
                    if n > 0 {
                        ptr::copy_nonoverlapping((*s).partitions, copy, n);
                    }
                    *out = CSiftManifestRead {
                        entries: copy,
                        n: (*s).npartitions,
                        _pad0: 0,
                        version: (*s).manifest_version,
                        pages: 0,
                        path_hi: 0,
                    };
                    return Ok(());
                }
                let st = sift_f2s3_cache_read_dir_try(
                    rel,
                    &mut meta,
                    out,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    false,
                    ptr::null_mut(),
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_l0_count(rel: *mut c_void, npartitions: *mut u32) -> u64 {
    let mut meta = unsafe { sift_f2_manifest_meta(rel) };
    if meta.l0_count_plus_one == 0 {
        let mr = unsafe { sift_plan_cache_directory(rel) };
        let n = usize::try_from(mr.n).unwrap_or(0);
        let mut cnt = 1u64;
        for e in unsafe { opt_slice(mr.entries, n) } {
            cnt += u64::from(e.l0_count);
        }
        if !mr.entries.is_null() {
            unsafe { pg_free(mr.entries.cast()) };
        }
        meta.l0_count_plus_one = cnt;
        meta.npartitions = n as u32;
    }
    unsafe { *npartitions = meta.npartitions };
    meta.l0_count_plus_one - 1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_open_cached(rel: *mut c_void) -> bool {
    let meta = unsafe { sift_f2_manifest_meta_plan(rel) };
    unsafe { sift_plan_cache_matches(rel, &meta) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_matches(
    rel: *mut c_void,
    meta: *const CShmIndexMeta,
) -> bool {
    let mut env: F2CacheEnv = unsafe { zeroed() };
    unsafe { sift_f2s3_cache_env(rel, &mut env) };
    let key = LocKey::of(env.locator);
    let m = unsafe { &*meta };
    CACHE.with(|c| {
        c.borrow().by_loc.get(&key).copied().is_some_and(|s| {
            let sr = unsafe { &*s };
            sr.manifest_version == m.manifest_version && sr.scope_dir_gen == m.scope_dir_gen
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_peek_route(
    rel: *mut c_void,
    key_bytes: *const u8,
    route: *mut CManifestRoute,
) -> bool {
    let mut env: F2CacheEnv = unsafe { zeroed() };
    unsafe { sift_f2s3_cache_env(rel, &mut env) };
    let key = LocKey::of(env.locator);
    let Some(s) = CACHE.with(|c| c.borrow().by_loc.get(&key).copied()) else {
        return false;
    };
    let sr = unsafe { &*s };
    if sr.npartitions <= 0 || (key_bytes.is_null() && sr.npartitions > 1) {
        return false;
    }
    let idx = if key_bytes.is_null() {
        0
    } else {
        unsafe { sift_rs_mf_leaf_search(sr.partitions.cast(), sr.npartitions, key_bytes) }
    };
    unsafe {
        (*route).entry = *sr.partitions.add(idx as usize);
        (*route).version = sr.manifest_version;
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_nparts(
    rel: *mut c_void,
    version: u64,
    out: *mut CPlanPartStats,
) -> bool {
    let mut env: F2CacheEnv = unsafe { zeroed() };
    unsafe { sift_f2s3_cache_env(rel, &mut env) };
    let key = LocKey::of(env.locator);
    let Some(s) = CACHE.with(|c| c.borrow().by_loc.get(&key).copied()) else {
        return false;
    };
    let sr = unsafe { &*s };
    if sr.manifest_version != version {
        return false;
    }
    let n = usize::try_from(sr.npartitions).unwrap_or(0);
    let ents = unsafe { opt_slice(sr.partitions, n) };
    let inp: Vec<F2RsPlanPartStatInC> = ents
        .iter()
        .map(|e| {
            let l1 = if (e.flags & SIFT_PARTENTRY_L1_COUNT_BIT) != 0 {
                u64::from(e.flags >> SIFT_PARTENTRY_L1_SHIFT)
            } else {
                0
            };
            let has_tail = if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                partentry_disk_tail_blk(e) != INVALID_BLOCK_NUMBER
            } else {
                e.l0_slab_blk != INVALID_BLOCK_NUMBER
            };
            F2RsPlanPartStatInC {
                nparts: e.nparts,
                uncomp_raw: u64::from(e.l0_count) + l1,
                has_tail,
            }
        })
        .collect();
    let mut res = F2RsPlanPartStatsOutC {
        nparts: 0,
        uncompacted: 0,
        tails: 0,
    };
    unsafe {
        sift_f2rs_aggregate_plan_part_stats(inp.as_ptr(), sr.npartitions, &mut res);
        *out = CPlanPartStats {
            nparts: res.nparts,
            uncompacted: res.uncompacted,
            tails: res.tails,
        };
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_get_meta(
    rel: *mut c_void,
    meta: *const CShmIndexMeta,
    mcxt: *mut c_void,
) -> *const CSiftPlanSnapshot {
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            run_ffi(eb, || {
                let _ = ensure_cache_init()?;
                let mut env: F2CacheEnv = zeroed();
                sift_f2s3_cache_env(rel, &mut env);
                let key = LocKey::of(env.locator);
                let m = &*meta;
                let mut s = CACHE.with(|c| c.borrow().by_loc.get(&key).copied());
                let matched = s.is_some_and(|p| {
                    (*p).manifest_version == m.manifest_version
                        && (*p).scope_dir_gen == m.scope_dir_gen
                });
                if sift_f2s3_cache_counted_note(matched) {
                    sift_f2s3_cache_stat_bump(0, 1);
                    *out = pin_snap(s.unwrap_or(ptr::null_mut()), mcxt)?;
                    return Ok(());
                }
                let mut prev = ptr::null();
                if let Some(sp) = s
                    && sift_rs_plan_cache_is_pinned(ensure_lifecycle(sp))
                {
                    prev = sp;
                    let _ = retire_snap(sp);
                    s = None;
                }
                *out = build_snap(s.unwrap_or(ptr::null_mut()), prev, rel, m, mcxt, &env)?;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_get(
    rel: *mut c_void,
    mcxt: *mut c_void,
) -> *const CSiftPlanSnapshot {
    let meta = unsafe { sift_f2_manifest_meta(rel) };
    unsafe { sift_plan_cache_get_meta(rel, &meta, mcxt) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_cache_get_plan(rel: *mut c_void) -> *const CSiftPlanSnapshot {
    let mut env: F2CacheEnv = unsafe { zeroed() };
    unsafe { sift_f2s3_cache_env(rel, &mut env) };
    if env.memo_cx.is_null() {
        let cur = unsafe { sift_f2s3_tail_mcxt_current() };
        return unsafe { sift_plan_cache_get(rel, cur) };
    }
    let hit = sift_f2rs_plan_snap_memo_get(
        env.plan_id,
        env.locator.spc_oid,
        env.locator.db_oid,
        env.locator.rel_number,
        env.inval,
        env.cid,
    )
    .cast::<CSiftPlanSnapshot>();
    if !hit.is_null() && unsafe { !(*hit).retired } {
        return hit;
    }
    let snap = unsafe { sift_plan_cache_get(rel, env.memo_cx) };
    sift_f2rs_plan_snap_memo_put(
        env.plan_id,
        env.locator.spc_oid,
        env.locator.db_oid,
        env.locator.rel_number,
        env.inval,
        env.cid,
        snap.cast(),
    );
    snap
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_snapshot_account(s: *mut CSiftPlanSnapshot) {
    let id = unsafe { ensure_lifecycle(s) };
    let cx = unsafe { (*s).cx };
    let sz = unsafe { sift_f2s3_tail_mcxt_bytes(cx, true) };
    unsafe {
        (*s).size = sz;
        sift_f2s3_cache_cx_ops(2, cx, ptr::null_mut(), ptr::null_mut());
    }
    let mut ok = false;
    if !sift_rs_plan_cache_is_retired(id) {
        unsafe { sift_f2s3_cache_cx_ops(4, ptr::null_mut(), ptr::null_mut(), &mut ok) };
        if !ok && unsafe { retire_snap(s) } {
            unsafe { sift_f2s3_cache_cx_ops(3, cx, ptr::null_mut(), ptr::null_mut()) };
        }
    }
}
