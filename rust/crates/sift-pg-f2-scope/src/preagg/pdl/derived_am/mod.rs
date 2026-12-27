//! Pure-Rust port of `src/host_pg/f2_derived_pg_am.c`:
//! derived reloptions, AM callbacks (`ambuild`, `ambulkdelete`, `amvacuumcleanup`),
//! base-alter/drop/restore/rename hooks, and demand/deps queueing & flushing.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::f2::preagg::api::abi::{CColMetaPageData, CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::derived::abi::SiftDerivedLinkHeader;
use crate::f2::preagg::derived::demand::{
    SiftDerivedDemand, sift_derived_demand_end_sub, sift_derived_demand_next,
    sift_derived_demand_note, sift_derived_demand_open, sift_derived_demand_reset,
    sift_derived_deps_get, sift_derived_deps_put,
};
use crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_first;
use crate::f2::preagg::derived_maint_api::maint_step::{
    sift_derived_needs_refresh, sift_derived_step,
};
use crate::f2::preagg::derived_maint_api::step::sift_derived_refresh;
use crate::f2::preagg::lookup::orch::{sift_derived_list_prepare_on, sift_derived_list_view_end};
use crate::preagg::pdl::derived_bind::derived_base_close_rs;
use crate::preagg::pdl::derived_bind::derived_base_names_rs;
use crate::preagg::pdl::derived_bind::derived_base_oid_rs;
use crate::preagg::pdl::derived_bind::derived_bind_rs;
use crate::preagg::pdl::derived_bind::derived_bound_rs;
use crate::preagg::pdl::derived_bind::derived_choose_base_rs;
use crate::preagg::pdl::derived_bind::derived_depend_rs;
use crate::preagg::pdl::derived_bind::derived_kind_rs;
use crate::preagg::pdl::derived_bind::sift_am_oid_is_derived;
use crate::preagg::pdl::preagg::preagg_request_lookup_rs;
use crate::preagg::pdl::*;

mod alter;
mod options;
pub use crate::preagg::pdl::derived_am::alter::*;
pub use crate::preagg::pdl::derived_am::options::*;

pub(super) const DERIVED_DEPS_MAX: usize = 16;

pub(super) fn derived_opts(index: *const c_void) -> CPdlDerivedOptions {
    let p = rel_options(index);
    if p.is_null() {
        CPdlDerivedOptions {
            refresh: PDL_DERIVED_ASYNC,
            delay: -1,
            threshold: -1,
            scale: -1.0,
            ..CPdlDerivedOptions::default()
        }
    } else {
        // SAFETY: `rd_options` starts with `SiftDerivedOptions`.
        unsafe { *p.cast::<CPdlDerivedOptions>() }
    }
}

pub(crate) fn derived_policy_rs(index: *const c_void, live: u64, dirty: u64) -> CPdlRefreshPolicy {
    let o = derived_opts(index);
    let thr = if o.threshold < 0 {
        sift_pdl_refresh_threshold()
    } else {
        o.threshold
    };
    let sc = if o.scale < 0.0 {
        f64::from_bits(sift_pdl_refresh_scale())
    } else {
        o.scale
    };
    let dly = if o.delay < 0 {
        sift_pdl_refresh_delay()
    } else {
        o.delay
    };
    CPdlRefreshPolicy {
        dirty,
        trigger: f64::from(thr) + sc * (live as f64),
        delay_ms: dly,
        _pad0: 0,
        flags: 0,
        _pad1: [0; 7],
    }
}

pub(crate) fn derived_base_name_ptr(index: *const c_void) -> *const c_char {
    let p = rel_options(index);
    if p.is_null() {
        return ptr::null();
    }
    let off = derived_opts(index).base;
    let s = opt_str_at(p, off);
    if s.is_null() {
        return ptr::null();
    }
    // SAFETY: `s` is a NUL-terminated string option inside `rd_options`.
    if unsafe { cstr_to_str(s) } != "auto" {
        s
    } else {
        ptr::null()
    }
}

pub(crate) fn derived_async_build_rs(index: *const c_void) -> bool {
    derived_opts(index).populate != 0
}

pub(crate) fn derived_refresh_mode_rs(index: *const c_void) -> c_int {
    derived_opts(index).refresh
}

pub(crate) fn derived_ops_rs(index: *const c_void) -> Result<*const CDerivedOps, SiftError> {
    let am = rel_am(index);
    let ops = match derived_kind_rs(am) {
        PDL_AM_PROJ => sift_pdl_proj_vtable(),
        PDL_AM_PREAGG => sift_pdl_preagg_vtable(),
        PDL_AM_SCOPE => sift_pdl_scope_vtable(),
        _ => {
            ereport_err(
                PDL_ERR_FEATURE_NOT_SUPPORTED,
                &format!("unsupported derived index access method {am}"),
                None,
                Some("Use an implemented derived index access method."),
            )?;
            return Ok(ptr::null());
        }
    };
    Ok(ops as *const CDerivedOps)
}

pub(crate) fn derived_part_id_rs(index: *const c_void) -> u32 {
    if derived_kind_rs(rel_am(index)) == PDL_AM_SCOPE {
        0
    } else {
        PDL_PROJ_PART_ID
    }
}

pub(super) fn call_ops_validate(
    ops: *const CDerivedOps,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    creating: bool,
) -> Result<bool, SiftError> {
    let a = sift_pdl_pg_validate(
        ops.cast_mut().cast(),
        index.cast(),
        base.cast_mut().cast(),
        u64::from(creating),
    )?;
    Ok(a != 0)
}

pub(crate) fn call_ops_prepare(
    ops: *const CDerivedOps,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    creating: bool,
) -> Result<*mut c_void, SiftError> {
    let a = sift_pdl_pg_prepare(
        ops.cast_mut().cast(),
        heap.cast(),
        index.cast(),
        base.cast_mut().cast(),
        u64::from(creating),
    )?;
    Ok(a)
}

pub(crate) fn call_ops_base_error(
    ops: *const CDerivedOps,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
) -> Result<*const c_char, SiftError> {
    let a = sift_pdl_pg_base_error(
        ops.cast_mut().cast(),
        heap.cast(),
        index.cast(),
        base.cast_mut().cast(),
    )?;
    Ok(a.cast())
}

pub(crate) fn call_ops_covers(
    ops: *const CDerivedOps,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
) -> Result<bool, SiftError> {
    let a = sift_pdl_pg_covers(ops.cast_mut().cast(), index.cast(), base.cast_mut().cast())?;
    Ok(a != 0)
}

pub(super) fn derived_validate_spec(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: &CDerivedBase,
    creating: bool,
    async_build: bool,
) -> Result<bool, SiftError> {
    let ops = derived_ops_rs(index.cast())?;
    // SAFETY: `ops` is a static `SiftDerivedOps` table.
    if !(unsafe { (*ops).validate }).is_null() {
        return call_ops_validate(ops, index, base, creating);
    }
    let spec = call_ops_prepare(ops, heap, index, base, creating)?;
    // SAFETY: `ops` is valid; `spec` is `SiftPreaggIndexSpec` when `kind == PREAGG`.
    if !spec.is_null() && async_build && unsafe { (*ops).kind } == PDL_AM_PREAGG {
        let preagg = spec.cast::<CPreaggIndexSpec>();
        if !(unsafe { (*preagg).lookup.decl }).is_null() {
            // SAFETY: runs inside `try_thunk` via zero-Drop closure.
            let lookup_ptr = unsafe { &raw const (*preagg).lookup };
            let mut view = unsafe {
                sift_pg_f2_storage::host::try_thunk(ptr::null_mut(), || {
                    sift_derived_list_prepare_on(lookup_ptr.cast(), false)
                })
            };
            if let Ok(ref mut v) = view {
                unsafe { sift_derived_list_view_end(v) };
            } else {
                // Re-run through `leaf_a` isn't needed; re-raise via `try_thunk` with real errbuf.
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let res = unsafe {
                    sift_pg_f2_storage::host::try_thunk(&mut eb, || {
                        sift_derived_list_prepare_on(lookup_ptr.cast(), false)
                    })
                };
                match res {
                    Ok(mut v) => unsafe { sift_derived_list_view_end(&mut v) },
                    Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
                }
            }
        }
    }
    Ok(!spec.is_null())
}

pub(super) fn derived_building_flag(index: *const c_void) -> u8 {
    if derived_kind_rs(rel_am(index)) == PDL_AM_SCOPE {
        PDL_REFRESH_BUILDING_SCOPE
    } else {
        PDL_REFRESH_BUILDING_FAST
    }
}

pub(super) fn derived_uses_lookup(index: *const c_void) -> bool {
    if derived_kind_rs(rel_am(index)) != PDL_AM_PREAGG {
        return false;
    }
    let opt = rel_options(index).cast::<CPdlPreaggIndexOptions>();
    !opt.is_null() && unsafe { (*opt).list_lookup != 0 }
}

#[repr(C)]
pub(crate) struct BuildingSubCtx {
    kind: i32,
    building: bool,
    index: *mut sift_abi::HostRel,
}

pub(crate) fn subxact_is_building(arg: *mut BuildingSubCtx) {
    pg_call(|| {
        // SAFETY: `arg` points to stack-pinned `BuildingSubCtx`.
        let ctx = unsafe { &mut *arg };
        let g = sift_pdl_pg_horizon_read_guard(ctx.index.cast())?;
        let guarded = g != 0;
        let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
        sift_pdl_pg_col_meta_read(ctx.index.cast(), (&raw mut meta).cast())?;
        let mut header = SiftDerivedLinkHeader::default();
        let hp = &raw mut header;
        let idx_p = ctx.index;
        let mp = (&raw const meta).cast::<c_void>();
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                sift_derived_ledger_first(idx_p, mp, hp, ptr::null_mut());
            })
        };
        if st != SiftStatus::Ok {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        sift_pdl_pg_horizon_read_unguard(ctx.index.cast(), u64::from(guarded))?;
        ctx.building = header.derived_state == 0 || header.derived_state == PDL_DERIVED_BUILDING;
        Ok(())
    });
}

pub(super) fn derived_is_building(index: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    let mut ctx = BuildingSubCtx {
        kind: 3,
        building: false,
        index,
    };
    let e = run_subxact(&mut ctx)?;
    if !e.is_null() {
        let msg = format!(
            "derived index \"{}\" could not be inspected while queueing refresh",
            rel_name(index.cast())
        );
        let cm = CString::new(msg).unwrap_or_default();
        sift_pdl_pg_subxact_warn_free(e, cm.as_ptr().cast_mut().cast())?;
        return Ok(false);
    }
    Ok(ctx.building)
}

pub(crate) fn derived_allows_async_refresh_rs(
    index: *mut sift_abi::HostRel,
) -> Result<bool, SiftError> {
    if derived_refresh_mode_rs(index.cast()) == PDL_DERIVED_ASYNC {
        return Ok(true);
    }
    Ok(derived_async_build_rs(index.cast()) && derived_is_building(index)?)
}

pub(crate) fn derived_request_rs(index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    if !derived_allows_async_refresh_rs(index)? {
        return Ok(());
    }
    let pol = CPdlRefreshPolicy {
        flags: if derived_is_building(index)? {
            derived_building_flag(index.cast())
        } else {
            0
        },
        ..CPdlRefreshPolicy::default()
    };

    sift_pdl_pg_f2_queue_refresh_wake(index.cast(), (&raw const pol).cast_mut().cast(), 0)
}

pub(crate) fn derived_request_delayed_rs(index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    if derived_async_build_rs(index.cast()) && derived_is_building(index)? {
        return derived_request_rs(index);
    }
    if derived_refresh_mode_rs(index.cast()) == PDL_DERIVED_ASYNC {
        let mut pol = derived_policy_rs(index.cast(), 0, 0);
        pol.trigger = f64::MAX;
        sift_pdl_pg_f2_queue_refresh(index.cast(), (&raw const pol).cast_mut().cast(), 0)?;
    }
    Ok(())
}

pub(super) fn populate_index(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    sync: bool,
    info: *const c_void,
) -> Result<(), SiftError> {
    if sync {
        let conc = sift_pdl_concurrent(info) != 0;
        sift_pdl_pg_progress_build(
            if conc { index.cast() } else { heap.cast() },
            index.cast(),
            c"scan".as_ptr().cast_mut().cast(),
        )?;
    }
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let st = unsafe {
        sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
            let _ = sift_derived_refresh(heap, index, base.cast(), sync, info, ptr::null_mut());
            crate::host::sift_fsm_meta_pool_drain(index);
            crate::host::sift_fsm_mark_clean_init(index);
            let _ = crate::host::sift_fsm_tail_shrink(index, false);
        })
    };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    if sync {
        sift_pdl_pg_progress_build_end()?;
    }
    Ok(())
}

#[repr(C)]
pub(crate) struct VacCheckCtx {
    kind: i32,
    needed: bool,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
}

pub(crate) fn subxact_vac_check(arg: *mut VacCheckCtx) {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        pg_call(|| {
            let ctx = &mut *arg;
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let res = sift_pg_f2_storage::host::try_thunk(&mut eb, || {
                sift_derived_needs_refresh(ctx.heap, ctx.index)
            });
            match res {
                Ok(v) => {
                    ctx.needed = v;
                    Ok(())
                }
                Err(st) => Err(crate::guard::err_from_buf(st, &eb)),
            }
        });
    }
}

#[repr(C)]
pub(crate) struct VacStepCtx {
    kind: i32,
    indexoid: u32,
}

pub(crate) fn subxact_vac_step(arg: *mut VacStepCtx) {
    pg_call(|| {
        let oid = unsafe { (*arg).indexoid };
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                let _ = sift_derived_step(oid);
            })
        };
        if st != SiftStatus::Ok {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        Ok(())
    });
}

#[repr(C)]
pub(crate) struct MetaRowsCtx {
    kind: i32,
    index: *mut sift_abi::HostRel,
    total_rows: u64,
}

pub(crate) fn subxact_meta_rows(arg: *mut MetaRowsCtx) {
    pg_call(|| {
        let ctx = unsafe { &mut *arg };
        let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
        sift_pdl_pg_col_meta_read(ctx.index.cast(), (&raw mut meta).cast())?;
        ctx.total_rows = meta.total_rows;
        Ok(())
    });
}

pub(super) fn run_subxact_warn(
    ctx: *mut c_void,
    index: *const c_void,
    what: &str,
) -> Result<bool, SiftError> {
    let a = sift_pdl_pg_run_in_subxact(
        ctx,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0,
        0,
    )?;
    if !a.is_null() {
        let msg = format!("derived index \"{}\" {what}", rel_name(index));
        let cm = CString::new(msg).unwrap_or_default();
        sift_pdl_pg_subxact_warn_free(a, cm.as_ptr().cast_mut().cast())?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn visit_derived_deps(
    base: *mut c_void,
    mut cb: Option<&mut dyn FnMut(*mut c_void, u32) -> Result<(), SiftError>>,
) -> Result<bool, SiftError> {
    f2c_phase_visit(155);
    let is_idx = rel_kind(base) == PDL_RELKIND_INDEX;
    let baseoid = rel_oid(base);
    let cm = sift_pdl_pg_catmemo_begin()?;
    let gen_v = cm;
    if is_idx && (rel_indflags(base) & 3) != 3 {
        return Ok(false);
    }
    let mut deps = [0u32; DERIVED_DEPS_MAX];
    let mut ndeps = unsafe { sift_derived_deps_get(baseoid, gen_v, deps.as_mut_ptr()) };
    if ndeps >= 0 {
        #[cfg(feature = "testing")]
        {
            sift_pdl_dependency_hit();
        }
        if let Some(ref mut f) = cb {
            for &d in &deps[..(ndeps as usize)] {
                f(base, d)?;
            }
        }
        return Ok(ndeps > 0);
    }
    #[cfg(feature = "testing")]
    {
        sift_pdl_dependency_scan();
    }
    let heap = if is_idx {
        sift_pdl_pg_table_open(
            u64::from(rel_indrelid(base)),
            PDL_ACCESS_SHARE_LOCK,
            u64::from(true),
        )?
    } else {
        base
    };
    let il = sift_pdl_pg_relation_get_index_list(heap)?;
    let indexes = il;
    let nidx = list_len(indexes.cast());
    let mut overflow = false;
    ndeps = 0;
    let mut res: Result<(), SiftError> = Ok(());
    for i in 0..nidx {
        let oid = list_nth_oid(indexes.cast(), i);

        let am_a = match sift_pdl_pg_relid_relam(u64::from(oid)) {
            Ok(am) => am,
            Err(e) => {
                res = Err(e);
                break;
            }
        };
        if unsafe { sift_am_oid_is_derived(am_a as u32) } {
            match derived_base_oid_rs(heap.cast(), oid) {
                Ok(b) if b == baseoid => {
                    if (ndeps as usize) < DERIVED_DEPS_MAX {
                        deps[ndeps as usize] = oid;
                        ndeps += 1;
                    } else {
                        overflow = true;
                    }
                    if let Some(ref mut f) = cb {
                        if let Err(e) = f(base, oid) {
                            res = Err(e);
                            break;
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
    }
    let _ = list_free_pg(indexes.cast());
    if is_idx {
        let _ = sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK);
    }
    res?;
    let cv = sift_pdl_pg_catmemo_valid(gen_v);
    if !overflow && cv != 0 {
        unsafe { sift_derived_deps_put(baseoid, gen_v, deps.as_ptr(), ndeps) };
    }
    Ok(ndeps > 0)
}

pub(super) fn request_derived_index(
    base: *mut c_void,
    oid: u32,
    changes: i32,
    dirty: u64,
    live: &mut u64,
    have_live: &mut bool,
) -> Result<(), SiftError> {
    let compressed = (changes & PDL_BASE_COMPRESSED) != 0;
    let wake = compressed || dirty > 0 || (changes & PDL_BASE_L0_PUBLISHED) != 0;
    let index = sift_pdl_pg_try_index_open_nowait(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?;
    if index.is_null() {
        return Ok(());
    }
    let res = (|| -> Result<(), SiftError> {
        if (rel_indflags(index) & 3) == 3 && (compressed || !derived_uses_lookup(index)) {
            let trig = if compressed {
                PDL_DTRIG_BASE_DV
            } else {
                PDL_DTRIG_BASE_L0
            };
            if wake && derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC {
                if compressed && !*have_live {
                    let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
                    sift_pdl_pg_col_meta_read(base, (&raw mut meta).cast())?;
                    *live = meta
                        .total_rows
                        .saturating_sub(u64::from_ne_bytes(meta._mid3));
                    *have_live = true;
                }
                let mut pol = derived_policy_rs(index, *live, dirty);
                if !compressed {
                    pol.trigger = f64::MAX;
                }
                if (changes & PDL_BASE_REBUILT) != 0 {
                    pol.flags = derived_building_flag(index);
                }
                let db = sift_pdl_my_database();
                {
                    crate::host::sift_maint_rel_obs_note_trigger(db, oid, trig);
                }
                sift_pdl_pg_f2_queue_refresh(
                    index,
                    (&raw const pol).cast_mut().cast(),
                    u64::from(rel_oid(base)),
                )?;
            } else if derived_async_build_rs(index) && derived_is_building(index.cast())? {
                let db = sift_pdl_my_database();
                {
                    crate::host::sift_maint_rel_obs_note_trigger(db, oid, trig);
                }
                derived_request_rs(index.cast())?;
            }
        }
        Ok(())
    })();
    let _ = sift_pdl_pg_relation_close(index, PDL_ACCESS_SHARE_LOCK);
    res
}

/* ---- C-ABI Exports & Trampolines ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_validate_base(value: *const c_char) {
    pg_call(|| {
        let _ = derived_base_names_rs(value)?;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_owed_refresh(indexoid: u32) {
    // SAFETY: `sift_derived_step` manages its own PG boundary.
    {
        let _ = sift_derived_step(indexoid);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_demand_reset() {
    // SAFETY: pure Rust thread-local clear.
    {
        sift_derived_demand_reset()
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_demand_end_sub(is_abort: bool, my_sub: u32, parent_sub: u32) {
    // SAFETY: pure Rust subxact demand update.
    {
        sift_derived_demand_end_sub(is_abort, my_sub, parent_sub)
    };
}
