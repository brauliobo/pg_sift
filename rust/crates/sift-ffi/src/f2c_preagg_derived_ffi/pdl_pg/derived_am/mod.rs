//! Pure-Rust port of `src/host_pg/f2_derived_pg_am.c`:
//! derived reloptions, AM callbacks (`ambuild`, `ambulkdelete`, `amvacuumcleanup`),
//! base-alter/drop/restore/rename hooks, and demand/deps queueing & flushing.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use super::derived_bind::{
    derived_base_close_rs, derived_base_names_rs, derived_base_oid_rs, derived_bind_rs,
    derived_bound_rs, derived_choose_base_rs, derived_depend_rs, derived_kind_rs,
    sift_am_oid_is_derived,
};
use super::preagg_core::preagg_request_lookup_rs;
use super::*;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedLinkHeader;
use crate::f2c_preagg_derived_ffi::derived_demand_ffi::{
    SiftDerivedDemand, sift_derived_demand_end_sub, sift_derived_demand_next,
    sift_derived_demand_note, sift_derived_demand_open, sift_derived_demand_reset,
    sift_derived_deps_get, sift_derived_deps_put,
};
use crate::f2c_preagg_derived_ffi::derived_ledger_api::epochs::sift_derived_ledger_first;
use crate::f2c_preagg_derived_ffi::derived_maint_api::maint_step::sift_derived_needs_refresh;
use crate::f2c_preagg_derived_ffi::derived_maint_api::maint_step::sift_derived_step;
use crate::f2c_preagg_derived_ffi::derived_maint_api::step::sift_derived_refresh;
use crate::f2c_preagg_derived_ffi::f2c_phase_visit;
use crate::f2c_preagg_derived_ffi::lookup_host_rs::{
    sift_derived_list_prepare_on, sift_derived_list_view_end,
};
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{
    CColMetaPageData, CDerivedBase, CDerivedOps, CPreaggIndexSpec,
};

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;
mod part2;
#[allow(unused_imports)]
pub use self::part2::*;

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
        qa(1, ptr::null(), ptr::null(), 17) as i32
    } else {
        o.threshold
    };
    let sc = if o.scale < 0.0 {
        f64::from_bits(qa(1, ptr::null(), ptr::null(), 18))
    } else {
        o.scale
    };
    let dly = if o.delay < 0 {
        qa(1, ptr::null(), ptr::null(), 19) as i32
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
    let idx = match derived_kind_rs(am) {
        PDL_AM_PROJ => 5,
        PDL_AM_PREAGG => 6,
        PDL_AM_SCOPE => 7,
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
    Ok(qa(1, ptr::null(), ptr::null(), idx) as *const CDerivedOps)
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
    index: *mut c_void,
    base: *const CDerivedBase,
    creating: bool,
) -> Result<bool, SiftError> {
    let a = call_a(
        6,
        &[
            ops.cast_mut().cast(),
            ptr::null_mut(),
            index,
            base.cast_mut().cast(),
        ],
        &[u64::from(creating)],
        &[0, 0],
    )?;
    Ok(a.u[0] != 0)
}

pub(crate) fn call_ops_prepare(
    ops: *const CDerivedOps,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    creating: bool,
) -> Result<*mut c_void, SiftError> {
    let a = call_a(
        6,
        &[ops.cast_mut().cast(), heap, index, base.cast_mut().cast()],
        &[u64::from(creating)],
        &[0, 1],
    )?;
    Ok(a.p[4])
}

pub(crate) fn call_ops_base_error(
    ops: *const CDerivedOps,
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
) -> Result<*const c_char, SiftError> {
    let a = call_a(
        6,
        &[ops.cast_mut().cast(), heap, index, base.cast_mut().cast()],
        &[],
        &[0, 2],
    )?;
    Ok(a.p[4].cast())
}

pub(crate) fn call_ops_covers(
    ops: *const CDerivedOps,
    index: *mut c_void,
    base: *const CDerivedBase,
) -> Result<bool, SiftError> {
    let a = call_a(
        6,
        &[
            ops.cast_mut().cast(),
            ptr::null_mut(),
            index,
            base.cast_mut().cast(),
        ],
        &[],
        &[0, 3],
    )?;
    Ok(a.u[0] != 0)
}

pub(super) fn derived_validate_spec(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    creating: bool,
    async_build: bool,
) -> Result<bool, SiftError> {
    let ops = derived_ops_rs(index)?;
    // SAFETY: `ops` is a static `SiftDerivedOps` table.
    if !(unsafe { (*ops).validate }).is_null() {
        return call_ops_validate(ops, index, base, creating);
    }
    let spec = call_ops_prepare(ops, heap, index, base, creating)?;
    // SAFETY: `ops` is valid; `spec` is `SiftPreaggIndexSpec` when `kind == PREAGG`.
    if !spec.is_null() && async_build && unsafe { (*ops).kind } == PDL_AM_PREAGG {
        let preagg = spec.cast::<CPreaggIndexSpec>();
        if !(unsafe { (*preagg).lookup.decl }).is_null() {
            // SAFETY: runs inside `host_try` via zero-Drop closure.
            let lookup_ptr = unsafe { &raw const (*preagg).lookup };
            let mut view = unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try(ptr::null_mut(), || {
                    sift_derived_list_prepare_on(lookup_ptr.cast(), false)
                })
            };
            if let Ok(ref mut v) = view {
                unsafe { sift_derived_list_view_end(v) };
            } else {
                // Re-run through `leaf_a` isn't needed; re-raise via `host_try` with real errbuf.
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let res = unsafe {
                    crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || {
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
pub(super) struct BuildingSubCtx {
    kind: i32,
    building: bool,
    index: *mut c_void,
}

pub(crate) fn subxact_is_building(arg: *mut c_void) {
    pg_call(|| {
        // SAFETY: `arg` points to stack-pinned `BuildingSubCtx`.
        let ctx = unsafe { &mut *arg.cast::<BuildingSubCtx>() };
        let g = call_a(6, &[ctx.index], &[], &[16, 0])?;
        let guarded = g.u[0] != 0;
        let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
        let ma = call_a(6, &[ctx.index, (&raw mut meta).cast()], &[], &[7])?;
        let mut header = SiftDerivedLinkHeader::default();
        let hp = &raw mut header;
        let idx_p = ctx.index;
        let mp = (&raw const meta).cast::<c_void>();
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                sift_derived_ledger_first(idx_p, mp.cast(), hp, ptr::null_mut());
            })
        };
        if st != SiftStatus::Ok {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        let ug = call_a(6, &[ctx.index], &[u64::from(guarded)], &[16, 1])?;
        ctx.building = header.derived_state == 0 || header.derived_state == PDL_DERIVED_BUILDING;
        Ok(())
    });
}

pub(super) fn derived_is_building(index: *mut c_void) -> Result<bool, SiftError> {
    let mut ctx = BuildingSubCtx {
        kind: 3,
        building: false,
        index,
    };
    let a = call_a(6, &[(&raw mut ctx).cast()], &[], &[11])?;
    let e = a.p[0];
    if !e.is_null() {
        let msg = format!(
            "derived index \"{}\" could not be inspected while queueing refresh",
            rel_name(index)
        );
        let cm = CString::new(msg).unwrap_or_default();
        let wa = call_a(2, &[e, cm.as_ptr().cast_mut().cast()], &[], &[11])?;
        return Ok(false);
    }
    Ok(ctx.building)
}

pub(crate) fn derived_allows_async_refresh_rs(index: *mut c_void) -> Result<bool, SiftError> {
    if derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC {
        return Ok(true);
    }
    Ok(derived_async_build_rs(index) && derived_is_building(index)?)
}

pub(crate) fn derived_request_rs(index: *mut c_void) -> Result<(), SiftError> {
    if !derived_allows_async_refresh_rs(index)? {
        return Ok(());
    }
    let pol = CPdlRefreshPolicy {
        flags: if derived_is_building(index)? {
            derived_building_flag(index)
        } else {
            0
        },
        ..CPdlRefreshPolicy::default()
    };
    let mut a = SiftPdlArgs::default();
    a.i[0] = 12;
    a.i[1] = 1;
    a.p[0] = index;
    a.p[1] = (&raw const pol).cast_mut().cast();
    leaf_a(6, &mut a)
}

pub(crate) fn derived_request_delayed_rs(index: *mut c_void) -> Result<(), SiftError> {
    if derived_async_build_rs(index) && derived_is_building(index)? {
        return derived_request_rs(index);
    }
    if derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC {
        let mut pol = derived_policy_rs(index, 0, 0);
        pol.trigger = f64::MAX;
        let a = call_a(
            6,
            &[index, (&raw const pol).cast_mut().cast()],
            &[],
            &[12, 0],
        )?;
    }
    Ok(())
}

pub(super) fn populate_index(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    sync: bool,
    info: *const c_void,
) -> Result<(), SiftError> {
    if sync {
        let conc = qa(2, info, ptr::null(), 5) != 0;
        let a = call_a(
            6,
            &[
                if conc { index } else { heap },
                index,
                c"scan".as_ptr().cast_mut().cast(),
            ],
            &[],
            &[1, 0],
        )?;
    }
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let st = unsafe {
        crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
            let _ = sift_derived_refresh(heap, index, base.cast(), sync, info, ptr::null_mut());
            crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_meta_pool_drain(index);
            crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_mark_clean_init(index);
            let _ = crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_tail_shrink(index, false);
        })
    };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    if sync {
        let a = call_a(6, &[], &[], &[1, 1])?;
    }
    Ok(())
}

#[repr(C)]
pub(super) struct VacCheckCtx {
    kind: i32,
    needed: bool,
    heap: *mut c_void,
    index: *mut c_void,
}

pub(crate) fn subxact_vac_check(arg: *mut c_void) {
    pg_call(|| {
        // SAFETY: `arg` points to stack-pinned `VacCheckCtx`.
        let ctx = unsafe { &mut *arg.cast::<VacCheckCtx>() };
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let res = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || {
                sift_derived_needs_refresh(ctx.heap, ctx.index)
            })
        };
        match res {
            Ok(v) => {
                ctx.needed = v;
                Ok(())
            }
            Err(st) => Err(crate::guard::err_from_buf(st, &eb)),
        }
    });
}

#[repr(C)]
pub(super) struct VacStepCtx {
    kind: i32,
    indexoid: u32,
}

pub(crate) fn subxact_vac_step(arg: *mut c_void) {
    pg_call(|| {
        let oid = unsafe { (*arg.cast::<VacStepCtx>()).indexoid };
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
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
pub(super) struct MetaRowsCtx {
    kind: i32,
    index: *mut c_void,
    total_rows: u64,
}

pub(crate) fn subxact_meta_rows(arg: *mut c_void) {
    pg_call(|| {
        let ctx = unsafe { &mut *arg.cast::<MetaRowsCtx>() };
        let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
        let ma = call_a(6, &[ctx.index, (&raw mut meta).cast()], &[], &[7])?;
        ctx.total_rows = meta.total_rows;
        Ok(())
    });
}

pub(super) fn run_subxact_warn(
    ctx: *mut c_void,
    index: *const c_void,
    what: &str,
) -> Result<bool, SiftError> {
    let a = call_a(6, &[ctx], &[], &[11])?;
    if !a.p[0].is_null() {
        let msg = format!("derived index \"{}\" {what}", rel_name(index));
        let cm = CString::new(msg).unwrap_or_default();
        let wa = call_a(2, &[a.p[0], cm.as_ptr().cast_mut().cast()], &[], &[11])?;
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
    let cm = call_a(6, &[], &[], &[14, 0])?;
    let gen_v = cm.u[0];
    if is_idx && (rel_indflags(base) & 3) != 3 {
        return Ok(false);
    }
    let mut deps = [0u32; DERIVED_DEPS_MAX];
    let mut ndeps = unsafe { sift_derived_deps_get(baseoid, gen_v, deps.as_mut_ptr()) };
    if ndeps >= 0 {
        #[cfg(feature = "testing")]
        {
            qc(0, ptr::null(), ptr::null(), 1);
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
        qc(0, ptr::null(), ptr::null(), 2);
    }
    let heap = if is_idx {
        rel_open_op(0, rel_indrelid(base), PDL_ACCESS_SHARE_LOCK, true)?
    } else {
        base
    };
    let il = call_a(4, &[heap], &[], &[0])?;
    let indexes = il.u[0] as *mut c_void;
    let nidx = list_len(indexes);
    let mut overflow = false;
    ndeps = 0;
    let mut res: Result<(), SiftError> = Ok(());
    for i in 0..nidx {
        let oid = list_nth_oid(indexes, i);
        let mut am_a = SiftPdlArgs::default();
        am_a.i[0] = 2;
        am_a.u[0] = u64::from(oid);
        if let Err(e) = leaf_a(4, &mut am_a) {
            res = Err(e);
            break;
        }
        if unsafe { sift_am_oid_is_derived(am_a.u[0] as u32) } {
            match derived_base_oid_rs(heap, oid) {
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
    let _ = list_free_pg(indexes);
    if is_idx {
        let _ = rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK);
    }
    res?;
    let cv = call_a(6, &[], &[gen_v], &[14, 1])?;
    if !overflow && cv.u[0] != 0 {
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
    let index = rel_open_op(9, oid, PDL_ACCESS_SHARE_LOCK, false)?;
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
                    let ma = call_a(6, &[base, (&raw mut meta).cast()], &[], &[7])?;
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
                let db = qa(1, ptr::null(), ptr::null(), 8) as u32;
                unsafe {
                    crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_note_trigger(
                        db, oid, trig,
                    );
                }
                let qa_a = call_a(
                    6,
                    &[index, (&raw const pol).cast_mut().cast()],
                    &[u64::from(rel_oid(base))],
                    &[12, 0],
                )?;
            } else if derived_async_build_rs(index) && derived_is_building(index)? {
                let db = qa(1, ptr::null(), ptr::null(), 8) as u32;
                unsafe {
                    crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_note_trigger(
                        db, oid, trig,
                    );
                }
                derived_request_rs(index)?;
            }
        }
        Ok(())
    })();
    let _ = rel_close_op(5, index, PDL_ACCESS_SHARE_LOCK);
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
    unsafe {
        let _ = sift_derived_step(indexoid);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_demand_reset() {
    // SAFETY: pure Rust thread-local clear.
    unsafe { sift_derived_demand_reset() };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_demand_end_sub(is_abort: bool, my_sub: u32, parent_sub: u32) {
    // SAFETY: pure Rust subxact demand update.
    unsafe { sift_derived_demand_end_sub(is_abort, my_sub, parent_sub) };
}
