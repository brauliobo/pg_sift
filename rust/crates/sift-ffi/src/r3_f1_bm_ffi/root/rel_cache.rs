//! Format 1 per-relation leaf statistics & zone cache (`src/col/f1/rel_cache.c` cutover).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use std::collections::HashMap;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::pg_req_a::SiftF1APgReq;
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3, call3_infallible, dir_read_snap, dir_version, f1_limit_get, mcxt_create, mcxt_delete,
    rel_exists, rel_meta_info, snap_version,
};
use crate::r3_f1_bm_ffi::root::a3_rel_am::{
    rc_create_entry_cx_rs, rc_fold_finish_leaf_rs, rc_fold_init_leaf_rs, rc_fold_pre_add_rs,
    relops_pagg_hash_rs,
};
use crate::r3_f1_bm_ffi::root::am::{am_leaf_plan, sift_col_format_minor};
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;
use crate::r3_f1_bm_ffi::seg::pagg_super_ffi::{
    sift_rs_cseg_super_rollups, sift_rs_cseg_super_sets_count,
};
use crate::r3_f1_bm_ffi::seg::prune::{sift_rs_cseg_pre_census, sift_rs_cseg_zone_sample};
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_leaf_stats;

use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::r3_f1_bm_ffi::maint::merge_exec::SIFT_SEG_ROOTS;
use crate::r3_f1_bm_ffi::seg::SIFT_COL_ZONE_SAMPLE;
const PRE_CENSUS_UNITS: c_int = 16;

const F1_STAT_LEAF_BUILT: u32 = 21;
const F1_STAT_LEAF_CHECKED: u32 = 23;
const SIFT_STAT_LEAF_DIR_READ: u32 = 24;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_pre_folds: [core::sync::atomic::AtomicI64; 2] = [
    core::sync::atomic::AtomicI64::new(0),
    core::sync::atomic::AtomicI64::new(0),
];

#[inline]
fn dir_stamp_step(stamp: u64, seg_gen: u64, format: u8, has_roots: bool) -> u64 {
    let mut x = (seg_gen ^ (u64::from(format) << 48) ^ (u64::from(has_roots) << 56))
        .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 33;
    stamp.wrapping_mul(31).wrapping_add(x)
}

pub(super) struct ClassStats {
    pub st: *mut SiftColLeafStatsC,
    pub zones: *mut c_void,
    pub pre: *mut c_void,
}

pub(super) struct LeafEntry {
    pub _index: u32,
    pub stamp: u64,
    pub base: u64,
    pub dirver: u32,
    pub checked: u64,
    pub ncols: c_int,
    pub cls: [ClassStats; 2],
    pub cx: *mut HostMemCtx,
    pub tick: u64,
}

pub(super) struct MetaMemoEntry {
    pub meta: *mut c_void,
    pub leaves: *const SiftColLeafStatsC,
    pub scope_leaves: *const SiftColLeafStatsC,
}

pub(super) struct RelCacheState {
    pub registered: bool,
    pub relations_changed: bool,
    pub entries: HashMap<u32, LeafEntry>,
    pub meta_plan: u64,
    pub meta_memo: HashMap<u32, MetaMemoEntry>,
}

impl RelCacheState {
    fn new() -> Self {
        Self {
            registered: false,
            relations_changed: false,
            entries: HashMap::new(),
            meta_plan: 0,
            meta_memo: HashMap::new(),
        }
    }
}

thread_local! {
    static REL_CACHE: RefCell<RelCacheState> = RefCell::new(RelCacheState::new());
}

pub(super) fn with_cache_state<R>(f: impl FnOnce(&mut RelCacheState) -> R) -> R {
    REL_CACHE.with(|cell| f(&mut cell.borrow_mut()))
}

unsafe extern "C" {
    pub(super) fn sift_col_plan_memo(out_plan: *mut u64) -> *mut HostMemCtx;
}

pub(super) unsafe fn rc_index_info(
    index: *mut c_void,
) -> Result<(u32, u32, c_int, u32), SiftError> {
    let meta = unsafe { rel_meta_info(index)? };
    let mut r_df = SiftF1APgReq::sub(3).p(0, index);
    unsafe { call3(5, &mut r_df)? };
    let ph = unsafe { relops_pagg_hash_rs(index)? };
    Ok((meta.oid, meta.relnum, r_df.i32s[2], ph))
}

pub(super) fn leaf_victim_key(st: &RelCacheState) -> Option<u32> {
    let plan = am_leaf_plan.load(Ordering::Relaxed);
    let mut best: Option<(u32, u64)> = None;
    for (&k, e) in &st.entries {
        if plan != 0 && e.checked == plan {
            continue;
        }
        if best.is_none_or(|(_, t)| e.tick < t) {
            best = Some((k, e.tick));
        }
    }
    best.map(|(k, _)| k)
}

pub(super) fn rc_leaf_inval_impl() {
    with_cache_state(|st| st.relations_changed = true);
}

pub(super) fn rc_leaf_oldest_impl() -> u64 {
    with_cache_state(|st| match leaf_victim_key(st) {
        Some(k) => st.entries.get(&k).map_or(u64::MAX, |e| e.tick),
        None => u64::MAX,
    })
}

pub(super) fn rc_leaf_evict_one_impl() -> bool {
    let victim = with_cache_state(|st| leaf_victim_key(st).and_then(|k| st.entries.remove(&k)));
    if let Some(e) = victim {
        if !e.cx.is_null() {
            unsafe { crate::r3_aex_ffi::sift_cache_delete_context(e.cx.cast()) };
        }
        return true;
    }
    false
}

pub(super) fn rc_leaf_evict_all_impl() {
    let mut r = SiftF1APgReq::sub(1);
    unsafe { call3_infallible(12, &mut r) };
    while rc_leaf_evict_one_impl() {}
}

pub(super) fn leaf_reap(current: u32) {
    let candidates: Vec<u32> = with_cache_state(|st| {
        if !st.relations_changed {
            return Vec::new();
        }
        st.relations_changed = false;
        st.entries
            .keys()
            .copied()
            .filter(|&k| k != current)
            .collect()
    });
    if candidates.is_empty() {
        return;
    }
    let mut missing = Vec::new();
    for k in candidates {
        if !unsafe { rel_exists(k) } {
            missing.push(k);
        }
    }
    if missing.is_empty() {
        return;
    }
    let plan = am_leaf_plan.load(Ordering::Relaxed);
    let to_delete: Vec<*mut HostMemCtx> = with_cache_state(|st| {
        let mut cxs = Vec::new();
        for k in missing {
            let keep = st
                .entries
                .get(&k)
                .is_some_and(|e| plan != 0 && e.checked == plan);
            if keep {
                st.relations_changed = true;
            } else if let Some(e) = st.entries.remove(&k)
                && !e.cx.is_null()
            {
                cxs.push(e.cx);
            }
        }
        cxs
    });
    for cx in to_delete {
        unsafe { crate::r3_aex_ffi::sift_cache_delete_context(cx.cast()) };
    }
}

pub(super) struct RcFoldCtx {
    pub cx: *mut HostMemCtx,
    pub stale: bool,
    pub ncols: c_int,
    pub schema: *const SiftColSchema,
    pub spec: *const SiftCPaggSpecC,
    pub census_limit: c_int,
}

pub(super) unsafe fn rc_fold_begin_ctx(
    index: *mut c_void,
    init_limit: c_int,
) -> Result<RcFoldCtx, SiftError> {
    let cx = unsafe { mcxt_create(ptr::null_mut(), c"sift_col leaf statistics", true)? };
    let mut r_rel = SiftF1APgReq::sub(2).p(0, index).p(1, cx.cast()).b(0, true);
    if let Err(e) = unsafe { call3(5, &mut r_rel) } {
        unsafe { mcxt_delete(cx) };
        return Err(e);
    }
    let lim = if init_limit > 0 {
        unsafe { f1_limit_get(c"pre_census_units".as_ptr(), i64::from(init_limit)) as c_int }
    } else {
        0
    };
    Ok(RcFoldCtx {
        cx,
        stale: r_rel.b[4],
        ncols: r_rel.i32s[5],
        schema: r_rel.p[3].cast(),
        spec: r_rel.p[4].cast(),
        census_limit: lim,
    })
}

pub(super) fn fold_segments(
    index: *mut c_void,
    segs_ptr: *const SiftSegEntry,
    nsegs: c_int,
    is_pre: bool,
    st_out: *mut SiftColLeafStatsC,
    zs_out: *mut c_void,
    pre_out: *mut c_void,
) -> Result<c_int, SiftError> {
    let RcFoldCtx {
        cx,
        stale,
        ncols,
        schema,
        spec,
        census_limit,
    } = unsafe { rc_fold_begin_ctx(index, PRE_CENSUS_UNITS)? };

    let res: Result<c_int, SiftError> = (|| {
        if !is_pre {
            unsafe { rc_fold_init_leaf_rs(st_out, zs_out, ncols) };
        }
        let entries = unsafe { crate::guard::opt_slice(segs_ptr, nsegs as usize) };
        let mut nfold: c_int = 0;
        if !stale {
            for e in entries {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cx)? };
                let step_res: Result<(), SiftError> = (|| {
                    if is_pre {
                        let mut census: SiftCPaggCensusC = unsafe { core::mem::zeroed() };
                        let minor = sift_col_format_minor.load(Ordering::Relaxed);
                        crate::guard::host_try(|eb_s| unsafe {
                            sift_rs_cseg_pre_census(
                                seg,
                                spec,
                                minor,
                                census_limit.max(0) as u32,
                                &mut census,
                                eb_s,
                            )
                        })?;
                        let is_scope = (e.flags & SIFT_SEG_SCOPE) != 0;
                        let (mut rg, mut gu, mut sg, mut su) = (0u32, 0u32, 0u32, 0u32);
                        if is_scope {
                            crate::guard::host_try(|eb_s| unsafe {
                                sift_rs_cseg_super_rollups(seg, &mut rg, &mut gu, eb_s)
                            })?;
                            crate::guard::host_try(|eb_s| unsafe {
                                sift_rs_cseg_super_sets_count(seg, &mut sg, &mut su, eb_s)
                            })?;
                        }
                        let nsb = unsafe { (*seg).nsb };
                        unsafe {
                            rc_fold_pre_add_rs(
                                spec, &census, nsb, is_scope, rg, gu, sg, su, pre_out,
                            );
                        }
                    } else {
                        for c in 0..ncols {
                            let dst = unsafe { st_out.add(c as usize) };
                            crate::guard::host_try(|eb_s| unsafe {
                                sift_rs_cseg_leaf_stats(seg, c, dst, eb_s)
                            })?;
                        }
                        crate::guard::host_try(|eb_s| unsafe {
                            sift_rs_cseg_zone_sample(seg, zs_out.cast(), eb_s)
                        })?;
                    }
                    Ok(())
                })();
                let close_r = unsafe { cseg_close_impl(seg) };
                step_res?;
                close_r?;
                nfold += 1;
            }
            if !is_pre {
                unsafe { crate::r3_f1_ct_ffi::f1_host::sift_stat_add(F1_STAT_LEAF_BUILT, 1) };
            }
        }
        #[cfg(feature = "testing")]
        if is_pre {
            sift_col_pre_folds[0].fetch_add(1, Ordering::Relaxed);
        }
        if !is_pre {
            unsafe { rc_fold_finish_leaf_rs(schema, segs_ptr, nsegs, st_out, zs_out)? };
        }
        Ok(nfold)
    })();

    unsafe { mcxt_delete(cx) };
    res
}

pub(super) type LeafPtrs = (
    *const SiftColLeafStatsC,
    *const c_void,
    *const SiftColLeafStatsC,
    *const c_void,
);

#[inline]
fn entry_ptrs(e: &LeafEntry) -> LeafPtrs {
    (
        e.cls[0].st as *const _,
        e.cls[0].zones as *const _,
        e.cls[1].st as *const _,
        e.cls[1].zones as *const _,
    )
}

pub(crate) fn leaf_cache_entry(
    index: *mut c_void,
    snap: *const c_void,
) -> Result<LeafPtrs, SiftError> {
    let (key, relnum, ncols, pagg_hash) = unsafe { rc_index_info(index)? };
    leaf_reap(key);
    let plan = am_leaf_plan.load(Ordering::Relaxed);
    let snap_ver = if !snap.is_null() {
        Some(unsafe { snap_version(snap) })
    } else {
        None
    };

    if plan != 0
        && let Some(ptrs) = with_cache_state(|st| {
            st.entries
                .get(&key)
                .filter(|e| {
                    e.checked == plan
                        && e.ncols == ncols
                        && snap_ver.is_none_or(|sv| e.dirver == sv)
                })
                .map(entry_ptrs)
        })
    {
        return Ok(ptrs);
    }

    unsafe { crate::r3_f1_ct_ffi::f1_host::sift_stat_add(F1_STAT_LEAF_CHECKED, 1) };
    let base = u64::from(relnum)
        .wrapping_mul(31)
        .wrapping_add(u64::from(pagg_hash));

    let cached_dirver = with_cache_state(|st| {
        st.entries
            .get(&key)
            .filter(|e| e.base == base && e.ncols == ncols)
            .map(|e| e.dirver)
    });
    if let Some(e_dirver) = cached_dirver {
        let dirver = if let Some(sv) = snap_ver {
            sv
        } else {
            unsafe { dir_version(index)? }
        };
        if e_dirver == dirver {
            let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
            if let Some(ptrs) = with_cache_state(|st| {
                st.entries
                    .get_mut(&key)
                    .filter(|e| e.base == base && e.ncols == ncols && e.dirver == dirver)
                    .map(|e| {
                        e.checked = plan;
                        e.tick = tick;
                        entry_ptrs(e)
                    })
            }) {
                return Ok(ptrs);
            }
        }
    }

    unsafe { crate::r3_f1_ct_ffi::f1_host::sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1) };
    let (own, sdir, dirver, segs0, n0, segs1, n1) = if snap.is_null() {
        let mut r_f = SiftF1APgReq::sub(2).p(0, index);
        unsafe { call3(6, &mut r_f)? };
        (
            r_f.p[1],
            r_f.p[3],
            r_f.u32s[0],
            r_f.p[2].cast::<SiftSegEntry>() as *const SiftSegEntry,
            r_f.i32s[2],
            r_f.p[4].cast::<SiftSegEntry>() as *const SiftSegEntry,
            r_f.i32s[4],
        )
    } else {
        let mut r_sp = SiftF1APgReq::sub(5).p(0, snap.cast_mut());
        unsafe { call3(6, &mut r_sp)? };
        let (sd, s1, c1, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 3, true, false)? };
        (
            ptr::null_mut(),
            sd,
            r_sp.u32s[0],
            r_sp.p[2].cast::<SiftSegEntry>() as *const SiftSegEntry,
            r_sp.i32s[2],
            s1,
            c1,
        )
    };

    let body_res = (|| {
        let mut stamp = base;
        for (ptr_s, cnt) in [(segs0, n0), (segs1, n1)] {
            let slice = unsafe { crate::guard::opt_slice(ptr_s, cnt.max(0) as usize) };
            for seg in slice {
                stamp = dir_stamp_step(
                    stamp,
                    seg.seg_gen,
                    seg.format,
                    (seg.flags & SIFT_SEG_ROOTS) != 0,
                );
            }
        }

        if !with_cache_state(|st| st.registered) {
            let mut r_rg = SiftF1APgReq::sub(0);
            unsafe { call3(9, &mut r_rg)? };
            with_cache_state(|st| st.registered = true);
        }

        let stamp_hit = with_cache_state(|st| {
            st.entries
                .get(&key)
                .is_some_and(|e| e.stamp == stamp && e.ncols == ncols)
        });
        if stamp_hit {
            let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
            if let Some(ptrs) = with_cache_state(|st| {
                st.entries
                    .get_mut(&key)
                    .filter(|e| e.stamp == stamp && e.ncols == ncols)
                    .map(|e| {
                        e.checked = plan;
                        e.dirver = dirver;
                        e.tick = tick;
                        entry_ptrs(e)
                    })
            }) {
                return Ok(ptrs);
            }
        }
        if let Some(old) = with_cache_state(|st| st.entries.remove(&key))
            && !old.cx.is_null()
        {
            unsafe { crate::r3_aex_ffi::sift_cache_delete_context(old.cx.cast()) };
        }

        let has_scope = n1 > 0;
        let (cx, st0, z0, st1, z1) = unsafe { rc_create_entry_cx_rs(index, ncols, has_scope)? };

        let fold_res = (|| {
            fold_segments(index, segs0, n0, false, st0, z0, ptr::null_mut())?;
            if has_scope {
                fold_segments(index, segs1, n1, false, st1, z1, ptr::null_mut())?;
            }
            Ok(())
        })();
        if let Err(e) = fold_res {
            if !cx.is_null() {
                unsafe { crate::r3_aex_ffi::sift_cache_delete_context(cx.cast()) };
            }
            return Err(e);
        }

        let est_bytes = 2usize
            * (ncols.max(0) as usize)
            * (size_of::<SiftColLeafStatsC>()
                + SIFT_COL_ZONE_SAMPLE as usize * 2 * size_of::<i64>());
        let mut _ok = false;
        crate::guard::host_try(|eb_r| unsafe {
            crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_room(est_bytes, &mut _ok, eb_r)
        })?;
        crate::guard::host_try(|eb_a| unsafe {
            crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_adopt_in(
                cx.cast(),
                ptr::null_mut(),
                eb_a,
            )
        })?;
        let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
        let entry = LeafEntry {
            _index: key,
            stamp,
            base,
            dirver,
            checked: plan,
            ncols,
            cls: [
                ClassStats {
                    st: st0,
                    zones: z0,
                    pre: ptr::null_mut(),
                },
                ClassStats {
                    st: st1,
                    zones: z1,
                    pre: ptr::null_mut(),
                },
            ],
            cx,
            tick,
        };
        if let Some(replaced) = with_cache_state(|st| st.entries.insert(key, entry))
            && !replaced.cx.is_null()
        {
            unsafe { crate::r3_aex_ffi::sift_cache_delete_context(replaced.cx.cast()) };
        }
        Ok((
            st0 as *const _,
            z0 as *const _,
            st1 as *const _,
            z1 as *const _,
        ))
    })();

    unsafe {
        if !own.is_null() {
            crate::r3_aex_ffi::sift_dir_free(own);
        }
        if !sdir.is_null() {
            crate::r3_aex_ffi::sift_dir_free(sdir);
        }
    }
    body_res
}
