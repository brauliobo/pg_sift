use sift_pg_base::zero::FromZeros;
mod load;
mod prims;
pub mod views;
use crate::f2::manifest::ops::sift_rs_mf_leaf_search;
use crate::f2::storage::abi::base::{CRelFileLocator, pg_free};
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::f2::storage::common::{pg_alloc_cur, pg_rs_call_out};
use crate::f2::storage::meta::plan_cache::{
    CPlanCtxAction, CPlanViewState, SIFT_PLAN_ACT_ADOPT_IN, SIFT_PLAN_ACT_DELETE_CX, sift_rs_plan_cache_drain_actions,
    sift_rs_plan_cache_is_pinned, sift_rs_plan_cache_is_retired, sift_rs_plan_cache_mark_live,
    sift_rs_plan_cache_mark_private, sift_rs_plan_cache_on_context_deleted, sift_rs_plan_cache_pin,
    sift_rs_plan_cache_register, sift_rs_plan_cache_replace_card, sift_rs_plan_cache_retire,
    sift_rs_plan_cache_share_card, sift_rs_plan_cache_unlink_for_refresh, sift_rs_plan_cache_unpin,
};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_tail_mcxt_alloc_in_try, sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current,
};
use crate::f2::storage::source_root::{
    F2RsCardKeepMetaC, F2RsPartFpEntryC, F2RsPartKeyC, F2RsPlanPartStatInC, F2RsPlanPartStatsOutC,
    sift_f2rs_admit_directory_bytes, sift_f2rs_aggregate_plan_part_stats, sift_f2rs_fingerprint_plan_parts,
    sift_f2rs_part_id_table_len, sift_f2rs_plan_snap_memo_get, sift_f2rs_plan_snap_memo_put,
    sift_f2rs_should_keep_card_view,
};
use crate::guard::{opt_slice, run_ffi};
use crate::host::{
    sift_cache_cx_bytes, sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact, sift_host_mcxt_register_cb,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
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
    fn touch(&mut self, s: &CSiftPlanSnapshot) {
        let p = ptr::from_ref(s).cast_mut();
        if let Some(pos) = self.lru.iter().position(|&q| q == p) {
            self.lru.remove(pos);
        }
        self.lru.push(p);
    }
    pub(crate) fn unlink(&mut self, s: &CSiftPlanSnapshot) {
        let p = ptr::from_ref(s).cast_mut();
        if let Some(pos) = self.lru.iter().position(|&q| q == p) {
            self.lru.remove(pos);
        }
        let key = LocKey::of(s.locator);
        if self.by_loc.get(&key).copied() == Some(p) {
            self.by_loc.remove(&key);
        }
    }
}
sift_pg_base::pg_backend_local! {
    pub(crate) static CACHE: RefCell<RootCacheState> = RefCell::new(RootCacheState::new());
}
pub(crate) use self::prims::{PlanPreaggView, cache_meta_shm};
use self::prims::{
    cache_env, cache_scope_map_key, f2r_cache_note, f2r_scope_map_size, sift_f2s3_cache_init_cx_try,
    sift_f2s3_cache_preagg_free, sift_f2s3_cache_preagg_get, sift_f2s3_cache_preagg_put_try,
    sift_f2s3_cache_preagg_set_cov, sift_f2s3_cache_read_dir_try, sift_f2s3_cache_scope_map_read,
    sift_f2s3_cache_scope_map_write,
};
#[inline]
pub(crate) unsafe fn ensure_lifecycle(sr: &mut CSiftPlanSnapshot) -> u64 {
    unsafe {
        if sr.lifecycle_id == 0 {
            let cx = if !sr.cx.is_null() { sr.cx } else { ptr::from_mut(sr).cast() };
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
    let mut extra = [CPlanCtxAction { kind: 0, child: ptr::null_mut(), parent: ptr::null_mut() }; SIFT_PLAN_ACT_BATCH];
    while more {
        let m = unsafe { sift_rs_plan_cache_drain_actions(extra.as_mut_ptr(), SIFT_PLAN_ACT_BATCH, &mut more) };
        run_plan_actions(&extra[..m]);
    }
}
#[inline]
fn empty_actions() -> [CPlanCtxAction; SIFT_PLAN_ACT_BATCH] {
    [CPlanCtxAction { kind: 0, child: ptr::null_mut(), parent: ptr::null_mut() }; SIFT_PLAN_ACT_BATCH]
}
unsafe fn lifecycle_step(sr: &mut CSiftPlanSnapshot, id: u64, retire: bool) -> bool {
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
            sr.lifecycle_id = 0;
        } else {
            sync_lifecycle(sr, &st);
        }
        apply_plan_actions(&acts[..n], more);
        flag
    }
}
unsafe fn unpin_step(sr: &mut CSiftPlanSnapshot) -> bool {
    unsafe {
        let id = ensure_lifecycle(sr);
        lifecycle_step(sr, id, false)
    }
}
unsafe extern "C" fn snap_card_release_cb(arg: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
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
            let n = sift_rs_plan_cache_on_context_deleted(id, acts.as_mut_ptr(), SIFT_PLAN_ACT_BATCH, &mut more);
            apply_plan_actions(&acts[..n], more);
        }
    })
}
unsafe extern "C" fn unpin_cb(arg: *mut c_void) {
    unsafe {
        let Some(sr) = arg.cast::<CSiftPlanSnapshot>().as_mut() else {
            return;
        };
        if unpin_step(sr) {
            sr.used = sift_cache_tick();
        }
    }
}
pub(crate) unsafe fn retire_snap(sr: &mut CSiftPlanSnapshot) -> bool {
    unsafe {
        let id = ensure_lifecycle(sr);
        if sift_rs_plan_cache_is_retired(id) {
            return sift_rs_plan_cache_is_pinned(id);
        }
        CACHE.with(|c| c.borrow_mut().unlink(sr));
        lifecycle_step(sr, id, true)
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
    if s.is_null() { u64::MAX } else { unsafe { (*s).used } }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_cache_evict_one_rs(_ctx: *mut c_void) -> bool {
    let Some(sr) = (unsafe { find_victim(false, false).as_mut() }) else {
        return false;
    };
    unsafe { retire_snap(sr) };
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
        unsafe { sift_pg_base::host_result!(sift_f2s3_cache_init_cx_try(&mut cx)) }?;
        CACHE.with(|c| c.borrow_mut().cache_cx = cx);
    }
    if dir_cx.is_null() {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
        let mut dcx = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = unsafe { sift_f2s3_chk_mcxt_create_try(c"sift cache plan snapshots".as_ptr(), &mut dcx, &mut eb) };
        drop(_mcxt);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        CACHE.with(|c| c.borrow_mut().dir_cx = dcx);
    }
    Ok(cx)
}
pub(crate) unsafe fn pin_snap(
    sr: &mut CSiftPlanSnapshot,
    mcxt: McxtRef<'_>,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    unsafe {
        let id = ensure_lifecycle(sr);
        let mut st = CPlanViewState::default();
        if sift_rs_plan_cache_pin(id, &mut st) {
            sync_lifecycle(sr, &st);
        }
        sr.used = sift_cache_tick();
        CACHE.with(|c| c.borrow_mut().touch(sr));
        let s_ptr = ptr::from_mut(sr);
        sift_pg_base::host_result!(sift_host_mcxt_register_cb(mcxt.as_ptr(), unpin_cb, s_ptr.cast()))?;
        Ok(s_ptr)
    }
}
pub(crate) unsafe fn alloc_in(cx: McxtRef<'_>, bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    unsafe { sift_f2s3_tail_mcxt_alloc_in_try(cx.as_ptr(), bytes.max(1), zero, &mut out) }?;
    Ok(out)
}
use self::load::build_snap;
pub unsafe fn sift_plan_card_replace(sr: &mut CSiftPlanSnapshot, card_cx: Option<McxtRef<'_>>) {
    unsafe {
        let id = ensure_lifecycle(sr);
        let mut acts = empty_actions();
        let mut st = CPlanViewState::default();
        let mut more = false;
        let cx_ptr = card_cx.map_or(ptr::null_mut(), |c| c.as_ptr());
        let n = sift_rs_plan_cache_replace_card(id, cx_ptr, &mut st, acts.as_mut_ptr(), SIFT_PLAN_ACT_BATCH, &mut more);
        sync_lifecycle(sr, &st);
        apply_plan_actions(&acts[..n], more);
    }
}
pub unsafe fn sift_plan_cache_evict_all() {
    unsafe {
        while let Some(sr) = find_victim(true, false).as_mut() {
            retire_snap(sr);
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
        if let Some(sr) = hit.and_then(|s| s.as_mut()) {
            retire_snap(sr);
        }
    }
}
pub unsafe fn sift_f2_manifest_meta(rel: &HostRel) -> CShmIndexMeta {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), CShmIndexMeta::default(), |out| {
            *out = cache_meta_shm(rel)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_manifest_meta_plan(rel: &HostRel) -> CShmIndexMeta {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), CShmIndexMeta::default(), |out, eb| {
            run_ffi(eb, || {
                let env = cache_env(rel);
                if env.memo_cx.is_null() {
                    *out = cache_meta_shm(rel)?;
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
                    st.meta_memo.get(&key).filter(|e| e.inval == env.inval && e.cid == env.cid).map(|e| e.meta)
                });
                if let Some(m) = hit {
                    *out = m;
                    return Ok(());
                }
                let m = cache_meta_shm(rel)?;
                *out = m;
                CACHE.with(|c| {
                    c.borrow_mut().meta_memo.insert(key, PlanMetaEntry { inval: env.inval, cid: env.cid, meta: m });
                });
                Ok(())
            })
        })
    }
}
pub unsafe fn sift_plan_cache_directory(rel: &HostRel) -> CSiftManifestRead {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), FromZeros::new_zeroed(), |out, eb| {
            run_ffi(eb, || {
                let env = cache_env(rel);
                let mut meta = cache_meta_shm(rel)?;
                let key = LocKey::of(env.locator);
                if let Some(s) = CACHE.with(|c| c.borrow().by_loc.get(&key).copied())
                    && (*s).manifest_version == meta.manifest_version
                {
                    let n = usize::try_from((*s).npartitions).unwrap_or(0);
                    let bytes = n * size_of::<CSiftPartitionEntry>();
                    let copy = pg_alloc_cur(bytes.max(1), false)?.cast::<CSiftPartitionEntry>();
                    if n > 0 {
                        sift_pg_base::guard::copy_opt((*s).partitions, copy, n);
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
                sift_f2s3_cache_read_dir_try(rel, &mut meta, &mut *out, None)?;
                Ok(())
            })
        })
    }
}
pub unsafe fn sift_plan_cache_l0_count(rel: &HostRel, npartitions: &mut u32) -> u64 {
    unsafe {
        let mut meta = sift_f2_manifest_meta(rel);
        if meta.l0_count_plus_one == 0 {
            let mr = sift_plan_cache_directory(rel);
            let n = usize::try_from(mr.n).unwrap_or(0);
            let mut cnt = 1u64;
            for e in opt_slice(mr.entries, n) {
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
pub unsafe fn sift_plan_cache_open_cached(rel: &HostRel) -> bool {
    unsafe {
        let meta = sift_f2_manifest_meta_plan(rel);
        sift_plan_cache_matches(rel, &meta)
    }
}
pub unsafe fn sift_plan_cache_matches(rel: &HostRel, m: &CShmIndexMeta) -> bool {
    unsafe {
        let env = cache_env(rel);
        let key = LocKey::of(env.locator);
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
        let env = cache_env(&*rel);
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
pub unsafe fn sift_plan_cache_nparts(rel: &HostRel, version: u64, out: &mut CPlanPartStats) -> bool {
    unsafe {
        let env = cache_env(rel);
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
                F2RsPlanPartStatInC { nparts: e.nparts, uncomp_raw: u64::from(e.l0_count) + l1, has_tail }
            })
            .collect();
        let mut res = F2RsPlanPartStatsOutC { nparts: 0, uncompacted: 0, tails: 0 };
        sift_f2rs_aggregate_plan_part_stats(&inp, &mut res);
        *out = CPlanPartStats { nparts: res.nparts, uncompacted: res.uncompacted, tails: res.tails };
        true
    }
}
pub unsafe fn sift_plan_cache_get_meta(
    rel: &HostRel,
    m: &CShmIndexMeta,
    mcxt: McxtRef<'_>,
) -> *const CSiftPlanSnapshot {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), ptr::null(), |out, eb| {
            run_ffi(eb, || {
                let _ = ensure_cache_init()?;
                let env = cache_env(rel);
                let key = LocKey::of(env.locator);
                let mut s = CACHE.with(|c| c.borrow().by_loc.get(&key).copied());
                let matched = s.is_some_and(|p| {
                    (*p).manifest_version == m.manifest_version && (*p).scope_dir_gen == m.scope_dir_gen
                });
                if f2r_cache_note(matched) {
                    leaf::f2r_count_hits();
                    if let Some(sr) = s.and_then(|p| p.as_mut()) {
                        *out = pin_snap(sr, mcxt)?;
                    }
                    return Ok(());
                }
                let mut prev: Option<&mut CSiftPlanSnapshot> = None;
                if let Some(sp) = s.and_then(|p| p.as_mut())
                    && sift_rs_plan_cache_is_pinned(ensure_lifecycle(sp))
                {
                    let _ = retire_snap(sp);
                    prev = Some(sp);
                    s = None;
                }
                *out = build_snap(s.and_then(|p| p.as_mut()), prev, rel, m, mcxt, &env)?;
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
        let meta = sift_f2_manifest_meta(&*rel);
        sift_plan_cache_get_meta(&*rel, &meta, McxtRef::from_raw(mcxt))
    }
}
pub unsafe fn sift_plan_cache_get_plan(rel: &HostRel) -> *const CSiftPlanSnapshot {
    unsafe {
        let env = cache_env(rel);
        if env.memo_cx.is_null() {
            let cur = sift_f2s3_tail_mcxt_current();
            return sift_plan_cache_get(rel.as_ptr(), cur);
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
        let snap = sift_plan_cache_get_meta(rel, &meta, McxtRef::from_raw(env.memo_cx));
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
pub unsafe fn sift_plan_snapshot_account(sr: &mut CSiftPlanSnapshot) {
    unsafe {
        let id = ensure_lifecycle(sr);
        let cx = sr.cx;
        let sz = sift_f2s3_tail_mcxt_bytes(cx.cast(), true);
        {
            sr.size = sz;
            leaf::f2r_cache_resync_context(cx);
        }
        if !sift_rs_plan_cache_is_retired(id) {
            let ok = leaf::f2r_cache_commit();
            if !ok && { retire_snap(sr) } {
                leaf::f2r_cache_retire_context(cx);
            }
        }
    }
}
