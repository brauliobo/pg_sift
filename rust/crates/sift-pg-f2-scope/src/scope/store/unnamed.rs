use crate::scope::store::CRelFileLocator;
use core::ffi::{CStr, c_char, c_void};
use core::fmt::Write as _;
use core::ptr;
use sift_pg_base::host_result;
use std::cell::RefCell;
/* ---- unnamed.c ---- */
const UNNAMED_MAX: usize = 8;
#[derive(Copy, Clone, Debug)]
struct UnnamedEntry {
    loc: CRelFileLocator,
    subid: u32,
}
sift_pg_base::pg_backend_local! {
    static UNNAMED: RefCell<Vec<UnnamedEntry>> = const { RefCell::new(Vec::new()) };
    static UNNAMED_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}
use crate::scope::store::dj_rt::{
    sift_f2b_hook_unnamed_invariant,
    sift_pg_unnamed_note_orphans as sift_f2b_hook_unnamed_note_orphans,
    sift_pg_unnamed_register as sift_f2b_hook_unnamed_register,
    sift_pg_unnamed_rel_info as sift_f2b_hook_unnamed_rel_info,
    sift_pg_unnamed_xact_touch as sift_f2b_hook_unnamed_xact_touch,
};
pub extern "C" fn sift_rs_f2b_unnamed_xact_end(is_abort: bool) {
    crate::ffi_catch_or!((), {
        let old = UNNAMED.with(|cell| {
            let Ok(mut list) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            core::mem::take(&mut *list)
        });
        if is_abort {
            for e in old {
                unsafe { sift_f2b_hook_unnamed_note_orphans(&raw const e.loc) };
            }
        }
    });
}
pub extern "C" fn sift_rs_f2b_unnamed_subxact_end(
    is_abort_sub: bool,
    is_commit_sub: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    if !is_abort_sub && !is_commit_sub {
        return;
    }
    crate::ffi_catch_or!((), {
        let orphans = UNNAMED.with(|cell| {
            let Ok(mut list) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            let mut kept: Vec<UnnamedEntry> = Vec::with_capacity(list.len());
            let mut orphans: Vec<CRelFileLocator> = Vec::new();
            let old = core::mem::take(&mut *list);
            for mut u in old {
                if u.subid == my_subid && is_abort_sub {
                    orphans.push(u.loc);
                    continue;
                }
                if u.subid == my_subid {
                    u.subid = parent_subid;
                    if kept
                        .iter()
                        .any(|k| k.loc == u.loc && k.subid == parent_subid)
                    {
                        continue;
                    }
                }
                kept.push(u);
            }
            *list = kept;
            orphans
        });
        for loc in orphans {
            unsafe { sift_f2b_hook_unnamed_note_orphans(&raw const loc) };
        }
    });
}
pub(crate) unsafe fn sift_rs_f2b_unnamed_written(
    rel: *mut sift_abi::HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let need_reg = UNNAMED_REGISTERED.with(|reg| {
            let mut r = reg.borrow_mut();
            if !*r {
                *r = true;
                true
            } else {
                false
            }
        });
        if need_reg {
            sift_f2b_hook_unnamed_register();
        }
        sift_f2b_hook_unnamed_xact_touch();
        let (mut loc, mut subid) = (CRelFileLocator::default(), 0u32);
        sift_f2b_hook_unnamed_rel_info(rel, &mut loc, &mut subid);
        let overflow = UNNAMED.with(|cell| {
            let mut list = cell.borrow_mut();
            if list.iter().any(|e| e.loc == loc && e.subid == subid) {
                return None;
            }
            if list.len() >= UNNAMED_MAX {
                return Some((list.len() + 1) as i32);
            }
            list.push(UnnamedEntry { loc, subid });
            None
        });
        if let Some(count) = overflow {
            return sift_pg_base::host_result!(sift_f2b_hook_unnamed_invariant(count));
        }
        Ok(())
    }
}
pub unsafe fn sift_f2s_unnamed_named(rel: *mut sift_abi::HostRel) {
    let (mut loc, mut subid) = (CRelFileLocator::default(), 0u32);
    unsafe { sift_f2b_hook_unnamed_rel_info(rel, &mut loc, &mut subid) };
    UNNAMED.with(|cell| {
        let mut list = cell.borrow_mut();
        if let Some(pos) = list.iter().position(|e| e.loc == loc && e.subid == subid) {
            list.swap_remove(pos);
        }
    });
}
/* ---- xstats.c ---- */
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftXsCache {
    pub hit: u64,
    pub miss: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeExecStats {
    pub years: u64,
    pub months: u64,
    pub dayblocks: u64,
    pub delta: [u64; 16], // SiftDeltaStats = 128 bytes
    pub fallback: *const c_char,
    pub slice_fallbacks: u64,
    pub slice_why: *const c_char,
    pub range_why: *const c_char,
    pub l1_mask_scans: u64,
    pub l1_mask_granules: u64,
    pub pd_memo: u64,
    pub pd_hash: u64,
    pub pd_granule: u64,
    pub added_rows: u64,
    pub added_parts: u64,
    pub added_slabs: u64,
    pub gone_rows: u64,
    pub gone_grans: u64,
    pub dv_rows_decoded: u64,
    pub dv_delta: CSiftXsCache,
    pub slab: CSiftXsCache,
    pub gone: CSiftXsCache,
    pub hot_sub: CSiftXsCache,
    pub live_cube: CSiftXsCache,
    pub bypass: *const c_char,
}
impl CSiftScopeExecStats {
    pub const fn zero() -> Self {
        Self {
            years: 0,
            months: 0,
            dayblocks: 0,
            delta: [0; 16],
            fallback: ptr::null(),
            slice_fallbacks: 0,
            slice_why: ptr::null(),
            range_why: ptr::null(),
            l1_mask_scans: 0,
            l1_mask_granules: 0,
            pd_memo: 0,
            pd_hash: 0,
            pd_granule: 0,
            added_rows: 0,
            added_parts: 0,
            added_slabs: 0,
            gone_rows: 0,
            gone_grans: 0,
            dv_rows_decoded: 0,
            dv_delta: CSiftXsCache { hit: 0, miss: 0 },
            slab: CSiftXsCache { hit: 0, miss: 0 },
            gone: CSiftXsCache { hit: 0, miss: 0 },
            hot_sub: CSiftXsCache { hit: 0, miss: 0 },
            live_cube: CSiftXsCache { hit: 0, miss: 0 },
            bypass: ptr::null(),
        }
    }
}
#[unsafe(no_mangle)]
pub static sift_scope_xs_on: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_scope_xs: crate::scope::store::CStaticCell<CSiftScopeExecStats> =
    crate::scope::store::CStaticCell::new(CSiftScopeExecStats::zero());
#[inline]
pub(crate) fn xs_on() -> bool {
    sift_scope_xs_on.load(core::sync::atomic::Ordering::Relaxed)
}
use crate::scope::store::dj_rt::{
    sift_pg_delta_stats_merge as sift_f2b_hook_delta_stats_merge,
    sift_pg_xs_explain_info as sift_f2b_hook_xs_explain_info,
    sift_pg_xs_group as sift_f2b_hook_xs_group, sift_pg_xs_prop_text as sift_f2b_hook_xs_prop_text,
    sift_pg_xs_prop_u64 as sift_f2b_hook_xs_prop_u64,
};
pub unsafe extern "C" fn sift_rs_f2b_xs_add(
    into: *mut CSiftScopeExecStats,
    x: *const CSiftScopeExecStats,
) {
    unsafe {
        let (dst, src) = (&mut *into, &*x);
        sift_f2b_hook_delta_stats_merge(
            dst.delta.as_mut_ptr().cast::<u8>(),
            src.delta.as_ptr().cast(),
        );
        dst.years += src.years;
        dst.months += src.months;
        dst.dayblocks += src.dayblocks;
        dst.slice_fallbacks += src.slice_fallbacks;
        if dst.slice_why.is_null() {
            dst.slice_why = src.slice_why;
        }
        dst.l1_mask_scans += src.l1_mask_scans;
        dst.l1_mask_granules += src.l1_mask_granules;
        dst.pd_memo += src.pd_memo;
        dst.pd_hash += src.pd_hash;
        dst.pd_granule += src.pd_granule;
        dst.added_rows += src.added_rows;
        dst.added_parts += src.added_parts;
        dst.added_slabs += src.added_slabs;
        dst.gone_rows += src.gone_rows;
        dst.gone_grans += src.gone_grans;
        dst.dv_rows_decoded += src.dv_rows_decoded;
        for (d, s) in [
            (&mut dst.dv_delta, &src.dv_delta),
            (&mut dst.slab, &src.slab),
            (&mut dst.gone, &src.gone),
            (&mut dst.hot_sub, &src.hot_sub),
            (&mut dst.live_cube, &src.live_cube),
        ] {
            d.hit += s.hit;
            d.miss += s.miss;
        }
        if dst.bypass.is_null() {
            dst.bypass = src.bypass;
        }
    }
}
fn emit_u64(
    es: *mut sift_abi::PgExplainState,
    name: &CStr,
    val: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { host_result!(sift_f2b_hook_xs_prop_u64(es.cast(), name.as_ptr(), val)) }
}
fn emit_text(
    es: *mut sift_abi::PgExplainState,
    name: &CStr,
    val: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe { host_result!(sift_f2b_hook_xs_prop_text(es.cast(), name.as_ptr(), val)) }
}
fn emit_group(
    es: *mut sift_abi::PgExplainState,
    name: &CStr,
    open: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { host_result!(sift_f2b_hook_xs_group(es.cast(), name.as_ptr(), open)) }
}
fn emit_cache_structured(
    es: *mut sift_abi::PgExplainState,
    name: &CStr,
    c: &CSiftXsCache,
) -> Result<(), sift_host::SiftError> {
    emit_group(es, name, true)?;
    emit_u64(es, c"Hits", c.hit)?;
    emit_u64(es, c"Misses", c.miss)?;
    emit_group(es, name, false)
}
pub(crate) unsafe fn sift_rs_f2b_xs_explain(
    xs: &CSiftScopeExecStats,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut details, mut is_text) = (false, true);
        sift_f2b_hook_xs_explain_info(es, &mut details, &mut is_text);
        let delta_updates = xs.delta[4];
        let delta_peak = xs.delta[8];
        let delta_partitions = xs.delta[9];
        let delta_pages = xs.delta[10];
        if !details && is_text && delta_partitions == 0 {
            return Ok(());
        }
        emit_u64(es.cast(), c"Column Delta Partitions Read", delta_partitions)?;
        emit_u64(es.cast(), c"Column Delta Pages Read", delta_pages)?;
        emit_u64(es.cast(), c"Column Delta Rows Corrected", delta_updates)?;
        emit_u64(es.cast(), c"Overlay Peak Bytes", delta_peak)?;
        if !details {
            return Ok(());
        }
        if !is_text {
            emit_group(es.cast(), c"Scope Summary Work", true)?;
            emit_u64(es.cast(), c"Years", xs.years)?;
            emit_u64(es.cast(), c"Months", xs.months)?;
            emit_u64(es.cast(), c"Day Blocks", xs.dayblocks)?;
            emit_u64(es.cast(), c"Slice Fallbacks", xs.slice_fallbacks)?;
            if !xs.slice_why.is_null() {
                emit_text(es.cast(), c"Slice Fallback Reason", xs.slice_why)?;
            }
            emit_u64(es.cast(), c"L1 Mask Scans", xs.l1_mask_scans)?;
            emit_u64(es.cast(), c"L1 Mask Granules", xs.l1_mask_granules)?;
            emit_u64(es.cast(), c"Pending Delete TIDs From Memo", xs.pd_memo)?;
            emit_u64(es.cast(), c"Pending Delete TIDs From Hash", xs.pd_hash)?;
            emit_u64(
                es.cast(),
                c"Pending Delete TIDs From Granules",
                xs.pd_granule,
            )?;
            emit_u64(es.cast(), c"Overlay Added Rows", xs.added_rows)?;
            emit_u64(es.cast(), c"Overlay Added Parts", xs.added_parts)?;
            emit_u64(es.cast(), c"Overlay Added Slabs", xs.added_slabs)?;
            emit_u64(es.cast(), c"Overlay Gone Rows", xs.gone_rows)?;
            emit_u64(es.cast(), c"Overlay Gone Granules", xs.gone_grans)?;
            emit_u64(es.cast(), c"DV Rows Decoded", xs.dv_rows_decoded)?;
            emit_group(es.cast(), c"Scope Summary Work", false)?;
            emit_group(es.cast(), c"Scope Caches", true)?;
            emit_cache_structured(es.cast(), c"DV Delta", &xs.dv_delta)?;
            emit_cache_structured(es.cast(), c"Slab", &xs.slab)?;
            emit_cache_structured(es.cast(), c"Gone", &xs.gone)?;
            emit_cache_structured(es.cast(), c"Hot Sub", &xs.hot_sub)?;
            emit_cache_structured(es.cast(), c"Live Cube", &xs.live_cube)?;
            if !xs.bypass.is_null() {
                emit_text(es.cast(), c"Bypass", xs.bypass)?;
            }
            emit_group(es.cast(), c"Scope Caches", false)?;
            return Ok(());
        }
        let mut work = String::with_capacity(256);
        let _ = write!(
            work,
            "years={}, months={}, dayblocks={}, slice_fallbacks={}",
            xs.years, xs.months, xs.dayblocks, xs.slice_fallbacks
        );
        if !xs.slice_why.is_null() {
            let s = CStr::from_ptr(xs.slice_why).to_string_lossy();
            let _ = write!(work, " ({s})");
        }
        let _ = write!(
            work,
            ", l1_mask_scans={} (granules={}), pend_del_tids: memo={} hash={} granule={}, overlay: added={} rows ({} parts, {} slabs), gone={} rows ({} grans)\0",
            xs.l1_mask_scans,
            xs.l1_mask_granules,
            xs.pd_memo,
            xs.pd_hash,
            xs.pd_granule,
            xs.added_rows,
            xs.added_parts,
            xs.added_slabs,
            xs.gone_rows,
            xs.gone_grans
        );
        emit_text(
            es.cast(),
            c"Scope Summary Work",
            work.as_ptr().cast::<c_char>(),
        )?;
        let mut caches = String::with_capacity(160);
        let _ = write!(
            caches,
            "dv_delta={}/{}, slab={}/{}, gone={}/{}, hot_sub={}/{}, live_cube={}/{}",
            xs.dv_delta.hit,
            xs.dv_delta.miss,
            xs.slab.hit,
            xs.slab.miss,
            xs.gone.hit,
            xs.gone.miss,
            xs.hot_sub.hit,
            xs.hot_sub.miss,
            xs.live_cube.hit,
            xs.live_cube.miss
        );
        if !xs.bypass.is_null() {
            let s = CStr::from_ptr(xs.bypass).to_string_lossy();
            let _ = write!(caches, ", bypass: {s}");
        }
        caches.push('\0');
        emit_text(es.cast(), c"Scope Caches", caches.as_ptr().cast::<c_char>())
    }
}
/* ---- par_build.c ---- */
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParBgPolicyEnv {
    pub standalone: bool,
    pub blocked: bool,
    pub paced: bool,
    pub max_parallel_maint: i32,
    pub max_parallel: i32,
    pub rel_pw: i32,
    pub maint_async_enabled: bool,
    pub diag_configured_max: i32,
    pub diag_effective_max: i32,
}
use crate::scope::store::dj_rt::{
    sift_pg_par_bg_env as sift_f2b_hook_par_bg_env,
    sift_pg_par_maint_ok as sift_f2b_hook_par_maint_ok,
};
pub(crate) unsafe fn sift_f2s_par_bg_workers(
    storage: *const c_void,
    heap: *mut sift_abi::HostRel,
) -> i32 {
    let mut env = CParBgPolicyEnv::default();
    unsafe { sift_f2b_hook_par_bg_env(storage, heap, &mut env) };
    if env.blocked || (!env.standalone && env.paced) {
        return 0;
    }
    let mut workers = env.max_parallel_maint.min(env.max_parallel);
    if env.rel_pw >= 0 {
        workers = workers.min(env.rel_pw);
    }
    if env.paced {
        if !env.maint_async_enabled || env.diag_configured_max <= 0 || env.diag_effective_max <= 0 {
            return 0;
        }
        workers = workers.min(env.diag_effective_max);
    }
    workers.max(0)
}
pub(crate) unsafe fn sift_f2s_par_defer_ok(
    storage: *const c_void,
    heap: *mut sift_abi::HostRel,
    nmap_meas: i32,
) -> bool {
    unsafe {
        let mut env = CParBgPolicyEnv::default();
        sift_f2b_hook_par_bg_env(storage, heap, &mut env);
        if env.standalone {
            return sift_f2s_par_bg_workers(storage, heap) > 0;
        }
        nmap_meas == 0 && sift_f2b_hook_par_maint_ok(storage, heap)
    }
}
