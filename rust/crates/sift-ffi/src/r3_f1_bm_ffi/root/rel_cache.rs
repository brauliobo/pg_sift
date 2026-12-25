//! Format 1 per-relation leaf/zone/preagg/meta caches (`src/col/f1/rel_cache.c` cutover).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicI64;
use core::sync::atomic::Ordering;
use std::collections::HashMap;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::maint_pick::dir_stamp_step;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::r3_f1_bm_ffi::abi::{SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE};
use crate::r3_f1_bm_ffi::root::am::{am_leaf_plan, sift_col_format_minor};
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;
use crate::r3_f1_bm_ffi::seg::pagg_super_ffi::{
    sift_rs_cseg_super_rollups, sift_rs_cseg_super_sets_count,
};
use crate::r3_f1_bm_ffi::seg::prune::{sift_rs_cseg_pre_census, sift_rs_cseg_zone_sample};
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_leaf_stats;

pub(super) const SIFT_SEG_ROOTS: u16 = 0x0004;
pub(super) const PRE_CENSUS_UNITS: c_int = 16;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_pre_folds: [AtomicI64; 2] = [AtomicI64::new(0), AtomicI64::new(0)];

#[derive(Copy, Clone)]
pub(super) struct ClassStats {
    pub(super) st: *mut SiftColLeafStatsC,
    pub(super) zones: *mut c_void,
    pub(super) pre: *mut c_void,
}

pub(super) struct LeafEntry {
    pub(super) _index: u32,
    pub(super) stamp: u64,
    pub(super) base: u64,
    pub(super) dirver: u32,
    pub(super) checked: u64,
    pub(super) ncols: c_int,
    pub(super) cls: [ClassStats; 2],
    pub(super) cx: *mut HostMemCtx,
    pub(super) tick: u64,
}

pub(super) struct MetaMemoEntry {
    pub(super) meta: *mut c_void,
    pub(super) leaves: *const SiftColLeafStatsC,
    pub(super) scope_leaves: *const SiftColLeafStatsC,
}

pub(super) struct RelCacheState {
    pub(super) registered: bool,
    pub(super) relations_changed: bool,
    pub(super) entries: HashMap<u32, LeafEntry>,
    pub(super) meta_plan: u64,
    pub(super) meta_memo: HashMap<u32, MetaMemoEntry>,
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
    pub(super) fn sift_r3_rc_register_cache(eb: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_r3_rc_rel_exists(oid: u32) -> bool;
    pub(super) fn sift_r3_rc_phase_evict_all();
    pub(super) fn sift_r3_rc_stat_add(which: c_int);
    pub(super) fn sift_r3_rc_index_info(
        index: *mut c_void,
        out_oid: *mut u32,
        out_relnum: *mut u32,
        out_ncols: *mut c_int,
        out_pagg_hash: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_snap_version(snap: *const c_void) -> u32;
    pub(super) fn sift_r3_rc_dir_version(
        index: *mut c_void,
        out_ver: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_dir_read_pair(
        index: *mut c_void,
        snap: *const c_void,
        out_own: *mut *mut c_void,
        out_sdir: *mut *mut c_void,
        out_dir_ver: *mut u32,
        out_segs0: *mut *const SiftSegEntry,
        out_n0: *mut c_int,
        out_segs1: *mut *const SiftSegEntry,
        out_n1: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_dir_read_one(
        index: *mut c_void,
        scope: bool,
        out_snap: *mut *mut c_void,
        out_segs: *mut *const SiftSegEntry,
        out_n: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_create_entry_cx(
        index: *mut c_void,
        ncols: c_int,
        has_scope: bool,
        out_cx: *mut *mut HostMemCtx,
        out_st0: *mut *mut SiftColLeafStatsC,
        out_z0: *mut *mut c_void,
        out_st1: *mut *mut SiftColLeafStatsC,
        out_z1: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_adopt_entry(
        cx: *mut HostMemCtx,
        ncols: c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_fold_begin(
        index: *mut c_void,
        out_cx: *mut *mut HostMemCtx,
        out_stale: *mut bool,
        out_ncols: *mut c_int,
        out_schema: *mut *const SiftColSchema,
        out_spec: *mut *const SiftCPaggSpecC,
        out_census_limit: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_fold_init_leaf(
        st: *mut SiftColLeafStatsC,
        zs: *mut c_void,
        ncols: c_int,
    );
    pub(super) fn sift_r3_rc_fold_finish_leaf(
        schema: *const SiftColSchema,
        segs: *const SiftSegEntry,
        nsegs: c_int,
        st: *mut SiftColLeafStatsC,
        zs: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_rc_fold_pre_add(
        spec: *const SiftCPaggSpecC,
        census: *const SiftCPaggCensusC,
        nsb: u32,
        is_scope: bool,
        rgroups: u32,
        gunits: u32,
        sgroups: u32,
        sunits: u32,
        pre_out: *mut c_void,
    );
    pub(super) fn sift_r3_rc_pre_size() -> usize;
    pub(super) fn sift_r3_rc_index_meta_read(
        index: *mut c_void,
        out_meta: *mut *mut c_void,
        out_snap: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_col_plan_memo(out_plan: *mut u64) -> *mut HostMemCtx;
    pub(super) fn sift_r3_rc_leaf_fold_check(
        index: *mut c_void,
        inc_out: *mut c_int,
        full_out: *mut c_int,
        same_out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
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

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rc_leaf_inval() {
    with_cache_state(|st| st.relations_changed = true);
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rc_leaf_oldest() -> u64 {
    with_cache_state(|st| match leaf_victim_key(st) {
        Some(k) => st.entries.get(&k).map_or(u64::MAX, |e| e.tick),
        None => u64::MAX,
    })
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rc_leaf_evict_one() -> bool {
    let victim = with_cache_state(|st| leaf_victim_key(st).and_then(|k| st.entries.remove(&k)));
    if let Some(e) = victim {
        if !e.cx.is_null() {
            // SAFETY: deletes entry's PG memory context outside any RefCell borrow.
            unsafe { crate::r3_aex_ffi::sift_cache_delete_context((e.cx).cast()) };
        }
        return true;
    }
    false
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rc_leaf_evict_all() {
    // SAFETY: records phase visit.
    unsafe { sift_r3_rc_phase_evict_all() };
    // SAFETY: evicts all unpinned entries.
    while unsafe { sift_rs_rc_leaf_evict_one() } {}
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
        // SAFETY: syscache lookup outside RefCell borrow.
        if !unsafe { sift_r3_rc_rel_exists(k) } {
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
        // SAFETY: deletes entry's PG memory context outside RefCell borrow.
        unsafe { crate::r3_aex_ffi::sift_cache_delete_context((cx).cast()) };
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
    let mut ctx = RcFoldCtx {
        cx: ptr::null_mut(),
        stale: false,
        ncols: 0,
        schema: ptr::null(),
        spec: ptr::null(),
        census_limit: init_limit,
    };
    crate::guard::host_try(|eb| {
        // SAFETY: creates fold context and loads private SiftColRel.
        unsafe {
            sift_r3_rc_fold_begin(
                index,
                &mut ctx.cx,
                &mut ctx.stale,
                &mut ctx.ncols,
                &mut ctx.schema,
                &mut ctx.spec,
                &mut ctx.census_limit,
                eb,
            )
        }
    })?;
    Ok(ctx)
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
    // SAFETY: creates fold context and loads private SiftColRel.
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
            // SAFETY: resets leaf stats and zone sample.
            unsafe { sift_r3_rc_fold_init_leaf(st_out, zs_out, ncols) };
        }
        // SAFETY: caller guarantees `segs_ptr` holds `nsegs as usize` readable elements when non-null.
        let entries = unsafe { crate::guard::opt_slice(segs_ptr, nsegs as usize) };
        let mut nfold: c_int = 0;
        if !stale {
            for e in entries {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                // SAFETY: `index`, `e`, `cx` are valid.
                let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cx)? };
                let step_res: Result<(), SiftError> = (|| {
                    if is_pre {
                        // SAFETY: `SiftCPaggCensusC` is a plain POD struct.
                        let mut census: SiftCPaggCensusC = unsafe { core::mem::zeroed() };
                        let minor = sift_col_format_minor.load(Ordering::Relaxed);
                        crate::guard::host_try(|eb_s| {
                            // SAFETY: `seg`, `spec`, `census` are valid.
                            unsafe {
                                sift_rs_cseg_pre_census(
                                    seg,
                                    spec,
                                    minor,
                                    census_limit.max(0) as u32,
                                    &mut census,
                                    eb_s,
                                )
                            }
                        })?;
                        let is_scope = (e.flags & SIFT_SEG_SCOPE) != 0;
                        let (mut rg, mut gu, mut sg, mut su) = (0u32, 0u32, 0u32, 0u32);
                        if is_scope {
                            crate::guard::host_try(|eb_s| {
                                // SAFETY: `seg` is valid.
                                unsafe { sift_rs_cseg_super_rollups(seg, &mut rg, &mut gu, eb_s) }
                            })?;
                            crate::guard::host_try(|eb_s| {
                                // SAFETY: `seg` is valid.
                                unsafe {
                                    sift_rs_cseg_super_sets_count(seg, &mut sg, &mut su, eb_s)
                                }
                            })?;
                        }
                        // SAFETY: `seg` is valid.
                        let nsb = unsafe { (*seg).nsb };
                        // SAFETY: folds census into `pre_out`.
                        unsafe {
                            sift_r3_rc_fold_pre_add(
                                spec, &census, nsb, is_scope, rg, gu, sg, su, pre_out,
                            );
                        }
                    } else {
                        for c in 0..ncols {
                            // SAFETY: `st_out` has `ncols` elements.
                            let dst = unsafe { st_out.add(c as usize) };
                            crate::guard::host_try(|eb_s| {
                                // SAFETY: `seg` is valid.
                                unsafe { sift_rs_cseg_leaf_stats(seg, c, dst, eb_s) }
                            })?;
                        }
                        crate::guard::host_try(|eb_s| {
                            // SAFETY: `seg` and `zs_out` are valid.
                            unsafe { sift_rs_cseg_zone_sample(seg, zs_out.cast(), eb_s) }
                        })?;
                    }
                    Ok(())
                })();
                // SAFETY: closes opened segment.
                let close_r = unsafe { cseg_close_impl(seg) };
                step_res?;
                close_r?;
                nfold += 1;
            }
            if !is_pre {
                // SAFETY: increments `SIFT_STAT_LEAF_BUILT`.
                unsafe { sift_r3_rc_stat_add(0) };
            }
        }
        #[cfg(feature = "testing")]
        if is_pre {
            sift_col_pre_folds[0].fetch_add(1, Ordering::Relaxed);
        }
        if !is_pre {
            crate::guard::host_try(|eb_f| {
                // SAFETY: sets directory flags and shrinks zone arrays.
                unsafe {
                    sift_r3_rc_fold_finish_leaf(schema, segs_ptr, nsegs, st_out, zs_out, eb_f)
                }
            })?;
        }
        Ok(nfold)
    })();

    if !cx.is_null() {
        // SAFETY: deletes temporary fold memory context.
        unsafe { crate::r3_aex_ffi::sift_r3_mcxt_delete(cx) };
    }
    res
}

type LeafPtrs = (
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

pub(super) fn leaf_cache_entry(
    index: *mut c_void,
    snap: *const c_void,
) -> Result<LeafPtrs, SiftError> {
    let mut key = 0u32;
    let mut relnum = 0u32;
    let mut ncols: c_int = 0;
    let mut pagg_hash = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: `index` is valid.
        unsafe {
            sift_r3_rc_index_info(index, &mut key, &mut relnum, &mut ncols, &mut pagg_hash, eb)
        }
    })?;

    leaf_reap(key);
    let plan = am_leaf_plan.load(Ordering::Relaxed);
    let snap_ver = if !snap.is_null() {
        // SAFETY: `snap` is a valid `SiftDirSnapshot`.
        Some(unsafe { sift_r3_rc_snap_version(snap) })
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

    // SAFETY: increments `SIFT_STAT_LEAF_CHECKED`.
    unsafe { sift_r3_rc_stat_add(1) };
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
            let mut dv = 0u32;
            crate::guard::host_try(|eb_v| {
                // SAFETY: reads directory version.
                unsafe { sift_r3_rc_dir_version(index, &mut dv, eb_v) }
            })?;
            dv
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

    // SAFETY: increments `SIFT_STAT_LEAF_DIR_READ`.
    unsafe { sift_r3_rc_stat_add(2) };
    let mut own: *mut c_void = ptr::null_mut();
    let mut sdir: *mut c_void = ptr::null_mut();
    let mut dirver = 0u32;
    let mut segs0: *const SiftSegEntry = ptr::null();
    let mut n0: c_int = 0;
    let mut segs1: *const SiftSegEntry = ptr::null();
    let mut n1: c_int = 0;
    crate::guard::host_try(|eb_d| {
        // SAFETY: reads entity and scope directory families.
        unsafe {
            sift_r3_rc_dir_read_pair(
                index,
                snap,
                &mut own,
                &mut sdir,
                &mut dirver,
                &mut segs0,
                &mut n0,
                &mut segs1,
                &mut n1,
                eb_d,
            )
        }
    })?;

    let body_res = (|| {
        let mut stamp = base;
        for (ptr_s, cnt) in [(segs0, n0), (segs1, n1)] {
            // SAFETY: `ptr_s` has `cnt` valid entries when non-null and positive.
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
            // SAFETY: registers syscache callback and cache eviction kind outside borrow.
            crate::guard::host_try(|eb_r| unsafe { sift_r3_rc_register_cache(eb_r) })?;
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
            // SAFETY: deletes stale entry context outside borrow.
            unsafe { crate::r3_aex_ffi::sift_cache_delete_context((old.cx).cast()) };
        }

        let has_scope = n1 > 0;
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        let mut st0: *mut SiftColLeafStatsC = ptr::null_mut();
        let mut z0: *mut c_void = ptr::null_mut();
        let mut st1: *mut SiftColLeafStatsC = ptr::null_mut();
        let mut z1: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb_c| {
            // SAFETY: allocates entry context and stats/zones arrays.
            unsafe {
                sift_r3_rc_create_entry_cx(
                    index, ncols, has_scope, &mut cx, &mut st0, &mut z0, &mut st1, &mut z1, eb_c,
                )
            }
        })?;

        let fold_res = (|| {
            fold_segments(index, segs0, n0, false, st0, z0, ptr::null_mut())?;
            if has_scope {
                fold_segments(index, segs1, n1, false, st1, z1, ptr::null_mut())?;
            }
            Ok(())
        })();
        if let Err(e) = fold_res {
            if !cx.is_null() {
                // SAFETY: cleans up partially built entry context on error.
                unsafe { crate::r3_aex_ffi::sift_cache_delete_context((cx).cast()) };
            }
            return Err(e);
        }

        crate::guard::host_try(|eb_a| {
            // SAFETY: checks cache budget and adopts `cx` under backend cache root.
            unsafe { sift_r3_rc_adopt_entry(cx, ncols, eb_a) }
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
            // SAFETY: deletes replaced context outside borrow.
            unsafe { crate::r3_aex_ffi::sift_cache_delete_context((replaced.cx).cast()) };
        }
        Ok((
            st0 as *const _,
            z0 as *const _,
            st1 as *const _,
            z1 as *const _,
        ))
    })();

    // SAFETY: frees directory snapshots.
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
