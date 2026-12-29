use sift_pg_base::zero::FromZeros;
mod load;
mod prims;
pub mod views;
use crate::f2::manifest::ops::sift_rs_mf_leaf_search;
use crate::f2::storage::abi::base::{CRelFileLocator, pg_free};
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::f2::storage::common::{pg_alloc_cur, pg_rs_call_out};
use crate::f2::storage::meta::plan_cache::{
    CPlanCtxAction, CPlanViewState, SIFT_PLAN_ACT_ADOPT_IN, SIFT_PLAN_ACT_DELETE_CX,
    sift_rs_plan_cache_drain_actions, sift_rs_plan_cache_is_pinned, sift_rs_plan_cache_is_retired,
    sift_rs_plan_cache_mark_live, sift_rs_plan_cache_mark_private,
    sift_rs_plan_cache_on_context_deleted, sift_rs_plan_cache_pin, sift_rs_plan_cache_register,
    sift_rs_plan_cache_replace_card, sift_rs_plan_cache_retire, sift_rs_plan_cache_share_card,
    sift_rs_plan_cache_unlink_for_refresh, sift_rs_plan_cache_unpin,
};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_alloc_in_try, sift_f2s3_tail_mcxt_bytes,
    sift_f2s3_tail_mcxt_current,
};
use crate::f2::storage::source_root::{
    F2RsCardKeepMetaC, F2RsPartFpEntryC, F2RsPartKeyC, F2RsPlanPartStatInC, F2RsPlanPartStatsOutC,
    sift_f2rs_admit_directory_bytes, sift_f2rs_aggregate_plan_part_stats,
    sift_f2rs_fingerprint_plan_parts, sift_f2rs_part_id_table_len, sift_f2rs_plan_snap_memo_get,
    sift_f2rs_plan_snap_memo_put, sift_f2rs_should_keep_card_view,
};
use crate::guard::{opt_slice, run_ffi};
use crate::host::{
    sift_cache_cx_bytes, sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact,
    sift_host_mcxt_register_cb,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use std::collections::HashMap;
const PART_ID_HT_MIN_PARTITIONS: c_int = 16;
const SIFT_PLAN_ACT_BATCH: usize = 16;
pub use crate::abi::sift_types::SiftPlanPartList as CPlanPartList;
use crate::f2::storage::abi::consts::{SIFT_PARTENTRY_L1_COUNT_BIT, SIFT_PARTENTRY_L1_SHIFT};
pub use sift_pg_table::types::{CPlanCardPart, CPlanTailStats, CShmIndexMeta, CSiftPlanSnapshot};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CManifestRoute {
    pub entry: CSiftPartitionEntry,
    pub version: u64,
}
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
    pub(crate) memo_cx: *mut sift_abi::HostMemCtx,
    pub(crate) plan_id: u64,
}
sift_pg_base::from_zeros!(F2CacheEnv);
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
pub(crate) struct RootCacheState {
    pub(crate) cache_cx: *mut sift_abi::HostMemCtx,
    pub(crate) dir_cx: *mut sift_abi::HostMemCtx,
    pub(crate) by_loc: HashMap<LocKey, *mut CSiftPlanSnapshot>,
    pub(crate) lru: Vec<*mut CSiftPlanSnapshot>,
    pub(crate) meta_plan_id: u64,
    pub(crate) meta_stamp: (u64, u32, u64, u32),
    pub(crate) meta_memo: HashMap<LocKey, PlanMetaEntry>,
}
impl RootCacheState {
    fn new() -> Self {
        Self {
            cache_cx: ptr::null_mut(),
            dir_cx: ptr::null_mut(),
            by_loc: HashMap::new(),
            lru: Vec::new(),
            meta_plan_id: 0,
            meta_stamp: (0, 0, 0, 0),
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
        let key = LocKey::of(unsafe { (*s).locator });
        if self.by_loc.get(&key).copied() == Some(s) {
            self.by_loc.remove(&key);
        }
    }
}
sift_pg_base::pg_backend_local! {
    pub(crate) static CACHE: RefCell<RootCacheState> = RefCell::new(RootCacheState::new());
}
use self::prims::{
    sift_f2s3_cache_counted_note, sift_f2s3_cache_env, sift_f2s3_cache_init_cx_try,
    sift_f2s3_cache_meta_shm_try, sift_f2s3_cache_preagg_free, sift_f2s3_cache_preagg_get,
    sift_f2s3_cache_preagg_put_try, sift_f2s3_cache_preagg_set_cov, sift_f2s3_cache_read_dir_try,
    sift_f2s3_cache_scope_map_key, sift_f2s3_cache_scope_map_read,
    sift_f2s3_cache_scope_map_sizeof, sift_f2s3_cache_scope_map_write,
};
#[inline]
pub(crate) unsafe fn ensure_lifecycle(s: *mut CSiftPlanSnapshot) -> u64 {
    unsafe {
        let sr = &mut *s;
        if sr.lifecycle_id == 0 {
            let cx = if !sr.cx.is_null() { sr.cx } else { s.cast() };
            sr.lifecycle_id = sift_rs_plan_cache_register(cx.cast());
        }
        sr.lifecycle_id
    }
}
#[inline]
fn sync_lifecycle(sr: &mut CSiftPlanSnapshot, st: &CPlanViewState) {
    sr.pins = st.pins as i32;
    sr.retired = st.retired;
    sr.card_cx = st.card_cx;
    sr.card_old = st.first_retired_card.cast();
}
fn run_plan_actions(acts: &[CPlanCtxAction]) {
    for a in acts {
        if a.kind == SIFT_PLAN_ACT_ADOPT_IN {
            unsafe { leaf::f2r_cache_adopt_in(a.child.cast(), a.parent) };
        } else if a.kind == SIFT_PLAN_ACT_DELETE_CX {
            unsafe { leaf::f2r_cache_delete_context(a.child.cast()) };
        }
    }
}
fn apply_plan_actions(acts: &[CPlanCtxAction], mut more: bool) {
    run_plan_actions(acts);
    let mut extra = [CPlanCtxAction {
        kind: 0,
        child: ptr::null_mut(),
        parent: ptr::null_mut(),
    }; SIFT_PLAN_ACT_BATCH];
    while more {
        let m = unsafe {
            sift_rs_plan_cache_drain_actions(extra.as_mut_ptr(), SIFT_PLAN_ACT_BATCH, &mut more)
        };
        run_plan_actions(&extra[..m]);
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
    unsafe {
        let mut acts = empty_actions();
        let mut st = CPlanViewState::default();
        let mut deleted = false;
        let mut flag = false;
        let mut more = false;
        let n = if retire {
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
        };
        if deleted {
            (*s).lifecycle_id = 0;
        } else {
            sync_lifecycle(&mut *s, &st);
        }
        apply_plan_actions(&acts[..n], more);
        flag
    }
}
unsafe fn unpin_step(s: *mut CSiftPlanSnapshot) -> bool {
    unsafe {
        let id = ensure_lifecycle(s);
        lifecycle_step(s, id, false)
    }
}
unsafe extern "C" fn snap_card_release_cb(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let s = arg.cast::<CSiftPlanSnapshot>();
        let id = (*s).lifecycle_id;
        if id == 0 {
            return;
        }
        (*s).lifecycle_id = 0;
        let mut acts = empty_actions();
        let mut more = false;
        let n = sift_rs_plan_cache_on_context_deleted(
            id,
            acts.as_mut_ptr(),
            SIFT_PLAN_ACT_BATCH,
            &mut more,
        );
        apply_plan_actions(&acts[..n], more);
    }
}
unsafe extern "C" fn unpin_cb(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let s = arg.cast::<CSiftPlanSnapshot>();
        if unpin_step(s) {
            (*s).used = sift_cache_tick();
        }
    }
}
pub(crate) unsafe fn retire_snap(s: *mut CSiftPlanSnapshot) -> bool {
    unsafe {
        let id = ensure_lifecycle(s);
        if sift_rs_plan_cache_is_retired(id) {
            return sift_rs_plan_cache_is_pinned(id);
        }
        CACHE.with(|c| c.borrow_mut().unlink(s));
        lifecycle_step(s, id, true)
    }
}
pub(crate) fn find_victim(force: bool, stress: bool) -> *mut CSiftPlanSnapshot {
    CACHE.with(|cell| {
        let st = cell.borrow();
        let len = st.lru.len();
        for (idx, &s) in st.lru.iter().enumerate() {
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
    unsafe { sift_plan_cache_evict_all() };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_cache_bytes_rs(_ctx: *mut c_void) -> usize {
    let cx = CACHE.with(|c| c.borrow().cache_cx);
    unsafe { sift_cache_cx_bytes(cx) }
}
pub(crate) fn ensure_cache_init() -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    let (mut cx, dir_cx) = CACHE.with(|c| {
        let st = c.borrow();
        (st.cache_cx, st.dir_cx)
    });
    if cx.is_null() {
        let mut eb = SiftErrBuf::default();
        let st = unsafe { sift_f2s3_cache_init_cx_try(&mut cx, &mut eb) };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        CACHE.with(|c| c.borrow_mut().cache_cx = cx);
    }
    if dir_cx.is_null() {
        let old = unsafe { sift_f2s3_chk_mcxt_switch(cx) };
        let mut dcx = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = unsafe {
            sift_f2s3_chk_mcxt_create_try(c"sift cache plan snapshots".as_ptr(), &mut dcx, &mut eb)
        };
        unsafe { sift_f2s3_chk_mcxt_switch(old) };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        CACHE.with(|c| c.borrow_mut().dir_cx = dcx);
    }
    Ok(cx)
}
pub(crate) unsafe fn pin_snap(
    s: *mut CSiftPlanSnapshot,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    unsafe {
        let id = ensure_lifecycle(s);
        let mut st = CPlanViewState::default();
        if sift_rs_plan_cache_pin(id, &mut st) {
            sync_lifecycle(&mut *s, &st);
        }
        (*s).used = sift_cache_tick();
        CACHE.with(|c| c.borrow_mut().touch(s));
        let mut eb = SiftErrBuf::default();
        let rst = sift_host_mcxt_register_cb(mcxt, unpin_cb, s.cast(), &mut eb);
        sift_pg_base::pg::error::check_status(rst, &eb)?;
        Ok(s)
    }
}
pub(crate) unsafe fn alloc_in(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    unsafe { sift_f2s3_tail_mcxt_alloc_in_try(cx, bytes.max(1), zero, &mut out) }?;
    Ok(out)
}
use self::load::build_snap;
pub unsafe fn sift_plan_card_replace(
    s: *mut CSiftPlanSnapshot,
    card_cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        let id = ensure_lifecycle(s);
        let mut acts = empty_actions();
        let mut st = CPlanViewState::default();
        let mut more = false;
        let n = sift_rs_plan_cache_replace_card(
            id,
            card_cx,
            &mut st,
            acts.as_mut_ptr(),
            SIFT_PLAN_ACT_BATCH,
            &mut more,
        );
        sync_lifecycle(&mut *s, &st);
        apply_plan_actions(&acts[..n], more);
    }
}
pub unsafe extern "C" fn sift_plan_cache_evict_all() {
    unsafe {
        loop {
            let s = find_victim(true, false);
            if s.is_null() {
                break;
            }
            retire_snap(s);
        }
        let drop_dir = CACHE.with(|c| {
            let mut st = c.borrow_mut();
            if st.by_loc.is_empty() && !st.dir_cx.is_null() {
                st.by_loc.shrink_to_fit();
                st.lru.shrink_to_fit();
                let cx = st.dir_cx;
                st.dir_cx = ptr::null_mut();
                Some(cx)
            } else {
                None
            }
        });
        if let Some(cx) = drop_dir {
            leaf::f2r_cache_delete_context(cx.cast());
        }
    }
}
pub(crate) fn invalidate_meta_memo(locator: CRelFileLocator) {
    let key = LocKey::of(locator);
    CACHE.with(|c| {
        c.borrow_mut().meta_memo.remove(&key);
    });
}
pub unsafe extern "C" fn sift_plan_cache_forget(locator: *const CRelFileLocator) {
    unsafe {
        if locator.is_null() {
            return;
        }
        let key = LocKey::of(*locator);
        let hit = CACHE.with(|c| c.borrow().by_loc.get(&key).copied());
        if let Some(s) = hit {
            retire_snap(s);
        }
    }
}
pub unsafe extern "C" fn sift_f2_manifest_meta(rel: *mut HostRel) -> CShmIndexMeta {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, CShmIndexMeta::default(), |out| {
            sift_f2s3_cache_meta_shm_try(rel, out)
        })
    }
}
pub unsafe fn sift_f2_manifest_meta_plan(rel: *mut HostRel) -> CShmIndexMeta {
    unsafe {
        pg_rs_call_out(rel, CShmIndexMeta::default(), |out, eb| {
            run_ffi(eb, || {
                let mut env: F2CacheEnv = FromZeros::new_zeroed();
                sift_f2s3_cache_env(rel, &mut env);
                if env.memo_cx.is_null() {
                    sift_f2s3_cache_meta_shm_try(rel, out)?;
                    return Ok(());
                }
                let key = LocKey::of(env.locator);
                let meta_epoch = crate::f2::storage::meta::plan::sift_meta_plan_epoch();
                let stamp = crate::f2::storage::root::stor::sift_f2d_meta_cache_stamp();
                let hit = CACHE.with(|c| {
                    let mut st = c.borrow_mut();
                    if st.meta_plan_id != meta_epoch || st.meta_stamp != stamp {
                        st.meta_memo.clear();
                        st.meta_plan_id = meta_epoch;
                        st.meta_stamp = stamp;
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
                sift_f2s3_cache_meta_shm_try(rel, out)?;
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
pub unsafe fn sift_plan_cache_directory(rel: *mut HostRel) -> CSiftManifestRead {
    unsafe {
        pg_rs_call_out(rel, FromZeros::new_zeroed(), |out, eb| {
            run_ffi(eb, || {
                let mut env: F2CacheEnv = FromZeros::new_zeroed();
                sift_f2s3_cache_env(rel, &mut env);
                let mut meta = CShmIndexMeta::default();
                sift_f2s3_cache_meta_shm_try(rel, &mut meta)?;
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
                sift_f2s3_cache_read_dir_try(
                    rel,
                    &mut meta,
                    out,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
                Ok(())
            })
        })
    }
}
pub unsafe fn sift_plan_cache_l0_count(rel: *mut HostRel, npartitions: &mut u32) -> u64 {
    unsafe {
        let mut meta = sift_f2_manifest_meta(rel);
        if meta.l0_count_plus_one == 0 {
            let mr = sift_plan_cache_directory(rel);
            let n = usize::try_from(mr.n).unwrap_or(0);
            let mut cnt = 1u64;
            for e in { opt_slice(mr.entries, n) } {
                cnt += u64::from(e.l0_count);
            }
            if !mr.entries.is_null() {
                pg_free(mr.entries);
            }
            meta.l0_count_plus_one = cnt;
            meta.npartitions = n as u32;
        }
        *npartitions = meta.npartitions;
        meta.l0_count_plus_one - 1
    }
}
pub unsafe extern "C" fn sift_plan_cache_open_cached(rel: *mut HostRel) -> bool {
    unsafe {
        let meta = sift_f2_manifest_meta_plan(rel);
        sift_plan_cache_matches(rel, &meta)
    }
}
pub unsafe extern "C" fn sift_plan_cache_matches(
    rel: *mut HostRel,
    meta: *const CShmIndexMeta,
) -> bool {
    unsafe {
        let mut env: F2CacheEnv = FromZeros::new_zeroed();
        sift_f2s3_cache_env(rel, &mut env);
        let key = LocKey::of(env.locator);
        let m = &*meta;
        CACHE.with(|c| {
            c.borrow().by_loc.get(&key).copied().is_some_and(|s| {
                let sr = &*s;
                sr.manifest_version == m.manifest_version && sr.scope_dir_gen == m.scope_dir_gen
            })
        })
    }
}
pub unsafe extern "C" fn sift_plan_cache_peek_route(
    rel: *mut HostRel,
    key_bytes: *const u8,
    route: *mut CManifestRoute,
) -> bool {
    unsafe {
        let mut env: F2CacheEnv = FromZeros::new_zeroed();
        sift_f2s3_cache_env(rel, &mut env);
        let key = LocKey::of(env.locator);
        let Some(s) = CACHE.with(|c| c.borrow().by_loc.get(&key).copied()) else {
            return false;
        };
        let sr = &*s;
        if sr.npartitions <= 0 || (key_bytes.is_null() && sr.npartitions > 1) {
            return false;
        }
        let idx = if key_bytes.is_null() {
            0
        } else {
            sift_rs_mf_leaf_search(sr.partitions.cast(), sr.npartitions, key_bytes)
        };
        {
            (*route).entry = *sr.partitions.add(idx as usize);
            (*route).version = sr.manifest_version;
        }
        true
    }
}
pub unsafe fn sift_plan_cache_nparts(
    rel: *mut HostRel,
    version: u64,
    out: &mut CPlanPartStats,
) -> bool {
    unsafe {
        let mut env: F2CacheEnv = FromZeros::new_zeroed();
        sift_f2s3_cache_env(rel, &mut env);
        let key = LocKey::of(env.locator);
        let Some(s) = CACHE.with(|c| c.borrow().by_loc.get(&key).copied()) else {
            return false;
        };
        let sr = &*s;
        if sr.manifest_version != version {
            return false;
        }
        let n = usize::try_from(sr.npartitions).unwrap_or(0);
        let ents = opt_slice(sr.partitions, n);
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
        sift_f2rs_aggregate_plan_part_stats(&inp, &mut res);
        *out = CPlanPartStats {
            nparts: res.nparts,
            uncompacted: res.uncompacted,
            tails: res.tails,
        };
        true
    }
}
pub unsafe extern "C" fn sift_plan_cache_get_meta(
    rel: *mut HostRel,
    meta: *const CShmIndexMeta,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            run_ffi(eb, || {
                let _ = ensure_cache_init()?;
                let mut env: F2CacheEnv = FromZeros::new_zeroed();
                sift_f2s3_cache_env(rel, &mut env);
                let key = LocKey::of(env.locator);
                let m = &*meta;
                let mut s = CACHE.with(|c| c.borrow().by_loc.get(&key).copied());
                let matched = s.is_some_and(|p| {
                    (*p).manifest_version == m.manifest_version
                        && (*p).scope_dir_gen == m.scope_dir_gen
                });
                if sift_f2s3_cache_counted_note(matched) {
                    leaf::f2r_count_hits();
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
pub unsafe extern "C" fn sift_plan_cache_get(
    rel: *mut HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        let meta = sift_f2_manifest_meta(rel);
        sift_plan_cache_get_meta(rel, &meta, mcxt)
    }
}
pub unsafe extern "C" fn sift_plan_cache_get_plan(rel: *mut HostRel) -> *const CSiftPlanSnapshot {
    unsafe {
        let mut env: F2CacheEnv = FromZeros::new_zeroed();
        sift_f2s3_cache_env(rel, &mut env);
        if env.memo_cx.is_null() {
            let cur = sift_f2s3_tail_mcxt_current();
            return sift_plan_cache_get(rel, cur);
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
        if !hit.is_null() && { !(*hit).retired } {
            return hit;
        }
        let meta = sift_f2_manifest_meta_plan(rel);
        let snap = sift_plan_cache_get_meta(rel, &meta, env.memo_cx);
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
}
pub unsafe fn sift_plan_snapshot_account(s: *mut CSiftPlanSnapshot) {
    unsafe {
        let id = ensure_lifecycle(s);
        let cx = (*s).cx;
        let sz = sift_f2s3_tail_mcxt_bytes(cx.cast(), true);
        {
            (*s).size = sz;
            leaf::f2r_cache_resync_context(cx);
        }
        if !sift_rs_plan_cache_is_retired(id) {
            let ok = leaf::f2r_cache_commit();
            if !ok && { retire_snap(s) } {
                leaf::f2r_cache_retire_context(cx);
            }
        }
    }
}
