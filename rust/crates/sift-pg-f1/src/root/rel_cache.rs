use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::abi::pg_req::{RootCallbacks, RootLimit, RootOptions};
use crate::bm25::SiftSegEntry;
use crate::maint::merge::exec::SIFT_SEG_ROOTS;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::root::pg_callbacks::{dir_version, f1_limit_get, mcxt_create, rel_exists, rel_meta_info};
use crate::root::relation_access::{
    rc_create_entry_cx_rs, rc_fold_finish_leaf_rs, rc_fold_init_leaf_rs, rc_fold_pre_add_rs, relops_pagg_hash_rs,
};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::pagg_super::{groups_with_rollup, groups_with_sets};
use crate::seg::prune::{pre_census, zone_sample};
use crate::seg::zone_prune::leaf_stats;
use crate::seg::{SIFT_COL_ZONE_SAMPLE, SiftColLeafStatsC};
use crate::table::col::api::SiftColSchema;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
use sift_pg_table::col_am::rel::am_leaf_plan;
use std::collections::HashMap;
const PRE_CENSUS_UNITS: c_int = 16;
const F1_STAT_LEAF_BUILT: u32 = 21;
const F1_STAT_LEAF_CHECKED: u32 = 23;
const SIFT_STAT_LEAF_DIR_READ: u32 = 24;
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_pre_folds: [core::sync::atomic::AtomicI64; 2] =
    [core::sync::atomic::AtomicI64::new(0), core::sync::atomic::AtomicI64::new(0)];
#[inline]
fn dir_stamp_step(stamp: u64, seg_gen: u64, format: u8, has_roots: bool) -> u64 {
    let mut x =
        (seg_gen ^ (u64::from(format) << 48) ^ (u64::from(has_roots) << 56)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 33;
    stamp.wrapping_mul(31).wrapping_add(x)
}
pub(super) struct ClassStats {
    pub st: Option<NonNull<SiftColLeafStatsC>>,
    pub zones: Option<NonNull<crate::core::store_card::SiftColZonesC>>,
    pub pre: Option<NonNull<crate::root::relation_access::SiftColPreStatsC>>,
}
pub(super) struct LeafEntry {
    pub _index: u32,
    pub stamp: u64,
    pub base: u64,
    pub dirver: u32,
    pub checked: u64,
    pub ncols: c_int,
    pub cls: [ClassStats; 2],
    pub cx: NonNull<HostMemCtx>,
    pub tick: u64,
}
#[derive(Clone, Copy)]
pub(super) struct MetaMemoEntry {
    pub meta: Option<NonNull<c_void>>,
    pub leaves: Option<NonNull<SiftColLeafStatsC>>,
    pub scope_leaves: Option<NonNull<SiftColLeafStatsC>>,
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
sift_pg_base::pg_backend_local! {
    static REL_CACHE: RefCell<RelCacheState> = RefCell::new(RelCacheState::new());
}
pub(super) fn with_cache_state<R>(f: impl FnOnce(&mut RelCacheState) -> R) -> R {
    REL_CACHE.with(|cell| f(&mut cell.borrow_mut()))
}
pub(super) fn rc_index_info(index: &HostRel) -> Result<(u32, u32, c_int, u32), SiftError> {
    unsafe {
        let meta = rel_meta_info(index)?;
        let r_df = pg_leaf!(RootOptions; i32s_0: 3, p0: index.as_ptr()).try_run()?;
        let ph = relops_pagg_hash_rs(index)?;
        Ok((meta.oid, meta.relnum, r_df.i32s_2, ph))
    }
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
        crate::root::pg_callbacks::cache_delete_context(crate::root::pg_callbacks::OwnedCacheCtx(e.cx));
        return true;
    }
    false
}
pub(super) fn rc_leaf_evict_all_impl() {
    unsafe {
        crate::common::global_result(|| {
            let mut r = pg_leaf!(RootLimit; i32s_0: 1);
            r.try_call()
        });
    }
    while rc_leaf_evict_one_impl() {}
}
pub(super) fn leaf_reap(current: u32) {
    let candidates: Vec<u32> = with_cache_state(|st| {
        if !st.relations_changed {
            return Vec::new();
        }
        st.relations_changed = false;
        st.entries.keys().copied().filter(|&k| k != current).collect()
    });
    if candidates.is_empty() {
        return;
    }
    let mut missing = Vec::new();
    for k in candidates {
        if !rel_exists(k) {
            missing.push(k);
        }
    }
    if missing.is_empty() {
        return;
    }
    let plan = am_leaf_plan.load(Ordering::Relaxed);
    let to_delete: Vec<NonNull<HostMemCtx>> = with_cache_state(|st| {
        let mut cxs = Vec::new();
        for k in missing {
            let keep = st.entries.get(&k).is_some_and(|e| plan != 0 && e.checked == plan);
            if keep {
                st.relations_changed = true;
            } else if let Some(e) = st.entries.remove(&k) {
                cxs.push(e.cx);
            }
        }
        cxs
    });
    for cx in to_delete {
        crate::root::pg_callbacks::cache_delete_context(crate::root::pg_callbacks::OwnedCacheCtx(cx));
    }
}
pub(super) struct RcFoldCtx {
    pub cx: NonNull<HostMemCtx>,
    pub stale: bool,
    pub ncols: c_int,
    pub schema: NonNull<SiftColSchema>,
    pub spec: Option<NonNull<SiftCPaggSpecC>>,
    pub census_limit: c_int,
}
pub(super) fn rc_fold_begin_ctx(index: &HostRel, init_limit: c_int) -> Result<RcFoldCtx, SiftError> {
    unsafe {
        let cx = mcxt_create(None, c"sift_col leaf statistics", true)?.into_raw();
        let mut r_rel = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr(), p1: cx, b0: true);
        if let Err(e) = r_rel.try_call() {
            let del = crate::pg::mcxt::host_mcxt_delete(cx);
            return match del {
                Ok(()) | Err(_) => Err(e),
            };
        }
        let lim = if init_limit > 0 { f1_limit_get(c"pre_census_units", i64::from(init_limit)) as c_int } else { 0 };
        Ok(RcFoldCtx {
            cx: NonNull::new(cx).ok_or_else(|| SiftError::invariant("missing fold context"))?,
            stale: r_rel.b4,
            ncols: r_rel.i32s_5,
            schema: NonNull::new(r_rel.p3.cast()).ok_or_else(|| SiftError::invariant("missing fold schema"))?,
            spec: NonNull::new(r_rel.p4.cast()),
            census_limit: lim,
        })
    }
}
pub(super) enum FoldTarget<'a> {
    Leaf(&'a mut [SiftColLeafStatsC], &'a mut crate::core::store_card::SiftColZonesC),
    Pre(&'a mut crate::root::relation_access::SiftColPreStatsC),
}

pub(super) fn fold_segments(
    index: &HostRel,
    entries: &[SiftSegEntry],
    mut target: FoldTarget<'_>,
) -> Result<c_int, SiftError> {
    let RcFoldCtx { cx, stale, ncols, schema, spec, census_limit } = rc_fold_begin_ctx(index, PRE_CENSUS_UNITS)?;
    // SAFETY: `cx`, `schema`, and `spec` are live for the duration of this fold and deleted after.
    unsafe {
        let res: Result<c_int, SiftError> = (|| {
            if let FoldTarget::Leaf(stats, zones) = &mut target {
                if stats.len() != ncols.max(0) as usize {
                    return Err(SiftError::invalid("leaf statistics column count mismatch"));
                }
                rc_fold_init_leaf_rs(stats, zones);
            }
            let mut nfold: c_int = 0;
            if !stale {
                for e in entries {
                    if e.kind != SIFT_SEG_IMMUTABLE {
                        continue;
                    }
                    let seg = cseg_open_impl(index, e, cx.as_ref())?;
                    let step_res: Result<(), SiftError> = (|| {
                        let handle = seg;
                        match &mut target {
                            FoldTarget::Pre(pre_out) => {
                                let minor = sift_col_format_minor.load(Ordering::Relaxed);
                                let spec =
                                    spec.ok_or_else(|| SiftError::invariant("missing fold aggregates"))?.as_ref();
                                let census = pre_census(handle, spec, minor, census_limit.max(0) as u32)?;
                                let is_scope = (e.flags & SIFT_SEG_SCOPE) != 0;
                                let (mut rg, mut gu, mut sg, mut su) = (0u32, 0u32, 0u32, 0u32);
                                if is_scope {
                                    ((rg, gu), (sg, su)) = (groups_with_rollup(handle)?, groups_with_sets(handle)?);
                                }
                                let nsb = handle.nsb;
                                rc_fold_pre_add_rs(spec, &census, nsb, is_scope, rg, gu, sg, su, *pre_out);
                            }
                            FoldTarget::Leaf(stats, zones) => {
                                for (c, dst) in stats.iter_mut().enumerate() {
                                    leaf_stats(handle, c as c_int, dst)?;
                                }
                                zone_sample(handle, zones)?;
                            }
                        }
                        Ok(())
                    })();
                    let close_r = cseg_close_impl(seg);
                    step_res?;
                    close_r?;
                    nfold += 1;
                }
                if matches!(target, FoldTarget::Leaf(..)) {
                    crate::store::host::sift_stat_add(F1_STAT_LEAF_BUILT, 1);
                }
            }
            #[cfg(feature = "testing")]
            if matches!(target, FoldTarget::Pre(_)) {
                sift_col_pre_folds[0].fetch_add(1, Ordering::Relaxed);
            }
            if let FoldTarget::Leaf(stats, zones) = target {
                rc_fold_finish_leaf_rs(schema.as_ref(), entries, stats, zones)?;
            }
            Ok(nfold)
        })();
        let del = crate::pg::mcxt::host_mcxt_delete(cx.as_ptr());
        let nfold = res?;
        del?;
        Ok(nfold)
    }
}
pub(super) type LeafPtrs = (*const SiftColLeafStatsC, *const c_void, *const SiftColLeafStatsC, *const c_void);
#[inline]
fn entry_ptrs(e: &LeafEntry) -> LeafPtrs {
    let [(l, z), (sl, sz)] = e.cls.each_ref().map(|c| {
        (c.st.map_or(ptr::null(), |p| p.as_ptr().cast_const()), c.zones.map_or(ptr::null(), |p| p.as_ptr().cast()))
    });
    (l, z, sl, sz)
}
pub(crate) fn leaf_cache_entry(
    index: &HostRel,
    snap: Option<&sift_pg_base::abi::engine::CSiftDirSnapshot>,
) -> Result<LeafPtrs, SiftError> {
    unsafe {
        let (key, relnum, ncols, pagg_hash) = rc_index_info(index)?;
        leaf_reap(key);
        let plan = am_leaf_plan.load(Ordering::Relaxed);
        let snap_ver = snap.map(|s| s.version);
        if plan != 0
            && let Some(ptrs) = with_cache_state(|st| {
                st.entries
                    .get(&key)
                    .filter(|e| e.checked == plan && e.ncols == ncols && snap_ver.is_none_or(|sv| e.dirver == sv))
                    .map(entry_ptrs)
            })
        {
            return Ok(ptrs);
        }
        crate::store::host::sift_stat_add(F1_STAT_LEAF_CHECKED, 1);
        let base = u64::from(relnum).wrapping_mul(31).wrapping_add(u64::from(pagg_hash));
        let cached_dirver = with_cache_state(|st| {
            st.entries.get(&key).filter(|e| e.base == base && e.ncols == ncols).map(|e| e.dirver)
        });
        if let Some(e_dirver) = cached_dirver {
            let dirver = if let Some(sv) = snap_ver { sv } else { dir_version(index)? };
            if e_dirver == dirver {
                let tick = crate::host::sift_cache_tick();
                if let Some(ptrs) = with_cache_state(|st| {
                    st.entries.get_mut(&key).filter(|e| e.base == base && e.ncols == ncols && e.dirver == dirver).map(
                        |e| {
                            e.checked = plan;
                            e.tick = tick;
                            entry_ptrs(e)
                        },
                    )
                }) {
                    return Ok(ptrs);
                }
            }
        }
        crate::store::host::sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1);
        let entities;
        let scopes;
        let entity_header = if let Some(sp) = snap {
            scopes = crate::seg::core_exports::column_directory(index, true, true)?;
            sp
        } else {
            (entities, scopes) = crate::seg::core_exports::column_families(index)?;
            entities.header()
        };
        let dirver = entity_header.version;
        let segs0 = crate::store::ops::column_entries(entity_header);
        let segs1 = scopes.columns();
        let mut stamp = base;
        for slice in [segs0, segs1] {
            for seg in slice {
                stamp = dir_stamp_step(stamp, seg.seg_gen, seg.format, (seg.flags & SIFT_SEG_ROOTS) != 0);
            }
        }
        if !with_cache_state(|st| st.registered) {
            let _r_rg = { pg_leaf!(RootCallbacks; i32s_0: 0).try_run()? };
            with_cache_state(|st| st.registered = true);
        }
        let stamp_hit =
            with_cache_state(|st| st.entries.get(&key).is_some_and(|e| e.stamp == stamp && e.ncols == ncols));
        if stamp_hit {
            let tick = crate::host::sift_cache_tick();
            if let Some(ptrs) = with_cache_state(|st| {
                st.entries.get_mut(&key).filter(|e| e.stamp == stamp && e.ncols == ncols).map(|e| {
                    e.checked = plan;
                    e.dirver = dirver;
                    e.tick = tick;
                    entry_ptrs(e)
                })
            }) {
                return Ok(ptrs);
            }
        }
        if let Some(old) = with_cache_state(|st| st.entries.remove(&key)) {
            crate::root::pg_callbacks::cache_delete_context(crate::root::pg_callbacks::OwnedCacheCtx(old.cx));
        }
        let has_scope = !segs1.is_empty();
        let (pending, mut cls) = rc_create_entry_cx_rs(index, ncols, has_scope)?;
        for (class, segs) in cls.iter_mut().zip([segs0, segs1]) {
            if let (Some(st), Some(mut zones)) = (class.st, class.zones) {
                fold_segments(
                    index,
                    segs,
                    FoldTarget::Leaf(crate::guard::opt_slice_mut(st.as_ptr(), ncols.max(0) as usize), zones.as_mut()),
                )?;
            }
        }
        let est_bytes = 2usize
            * (ncols.max(0) as usize)
            * (size_of::<SiftColLeafStatsC>() + SIFT_COL_ZONE_SAMPLE as usize * 2 * size_of::<i64>());
        crate::host::sift_rs_r3_cache_room(est_bytes)?;
        let cx = NonNull::from(pending.context());
        pending.adopt()?;
        let tick = crate::host::sift_cache_tick();
        let entry = LeafEntry { _index: key, stamp, base, dirver, checked: plan, ncols, cls, cx, tick };
        let ptrs = entry_ptrs(&entry);
        if let Some(replaced) = with_cache_state(|st| st.entries.insert(key, entry)) {
            crate::root::pg_callbacks::cache_delete_context(crate::root::pg_callbacks::OwnedCacheCtx(replaced.cx));
        }
        Ok(ptrs)
    }
}
