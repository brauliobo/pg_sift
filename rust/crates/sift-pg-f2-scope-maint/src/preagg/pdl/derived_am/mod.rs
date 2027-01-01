use crate::f2::preagg::api::abi::{CColMetaPageData, CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::derived::abi::SiftDerivedLinkHeader;
use crate::f2::preagg::derived::demand::{
    SiftDerivedDemand, sift_derived_demand_end_sub, sift_derived_demand_next, sift_derived_demand_note,
    sift_derived_demand_open, sift_derived_demand_reset, sift_derived_deps_get, sift_derived_deps_put,
};
use crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_first;
use crate::f2::preagg::derived_maint_api::maint_step::{sift_derived_needs_refresh, sift_derived_step};
use crate::f2::preagg::derived_maint_api::step::sift_derived_refresh;
use crate::f2::preagg::lookup::orch::{sift_derived_list_prepare_on, sift_derived_list_view_end};
use crate::preagg::pdl::derived_bind::{
    derived_base_close_rs, derived_base_names_rs, derived_base_oid_rs, derived_bind_rs, derived_bound_rs,
    derived_choose_base_rs, derived_depend_rs, derived_kind_rs, sift_am_oid_is_derived,
};
use crate::preagg::pdl::preagg::preagg_request_lookup_rs;
use crate::preagg::pdl::*;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::subxact;
mod alter;
mod options;
pub use crate::preagg::pdl::derived_am::alter::*;
pub use crate::preagg::pdl::derived_am::options::*;
pub(super) const DERIVED_DEPS_MAX: usize = 16;
pub(super) fn derived_opts(index: &sift_abi::HostRel) -> CPdlDerivedOptions {
    let p = rel_options(index.as_ptr());
    if p.is_null() {
        CPdlDerivedOptions {
            refresh: PDL_DERIVED_ASYNC,
            delay: -1,
            threshold: -1,
            scale: -1.0,
            ..CPdlDerivedOptions::default()
        }
    } else {
        unsafe { *p.cast::<CPdlDerivedOptions>() }
    }
}
pub(crate) fn derived_policy_rs(index: &sift_abi::HostRel, live: u64, dirty: u64) -> CPdlRefreshPolicy {
    let o = derived_opts(index);
    let thr = if o.threshold < 0 { sift_pdl_refresh_threshold() } else { o.threshold };
    let sc = if o.scale < 0.0 { f64::from_bits(sift_pdl_refresh_scale()) } else { o.scale };
    let dly = if o.delay < 0 { sift_pdl_refresh_delay() } else { o.delay };
    CPdlRefreshPolicy {
        dirty,
        trigger: f64::from(thr) + sc * (live as f64),
        delay_ms: dly,
        _pad0: 0,
        flags: 0,
        _pad1: [0; 7],
    }
}
pub(crate) fn derived_base_name(index: &sift_abi::HostRel) -> Option<CString> {
    let options = rel_options(index.as_ptr());
    let name = opt_str_at(options.cast(), derived_opts(index).base);
    unsafe { sift_pg_base::cstr::opt_c_str(name) }.filter(|s| *s != c"auto").map(CStr::to_owned)
}
pub(crate) fn derived_async_build_rs(index: &sift_abi::HostRel) -> bool {
    derived_opts(index).populate != 0
}
pub(crate) fn derived_refresh_mode_rs(index: &sift_abi::HostRel) -> c_int {
    derived_opts(index).refresh
}
pub(crate) fn derived_ops_rs(index: Option<&sift_abi::HostRel>) -> Result<&'static CDerivedOps, SiftError> {
    let am = rel_am(index.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()));
    unsafe extern "C" {
        static sift_proj_derived_ops: CDerivedOps;
        static sift_preagg_derived_ops: CDerivedOps;
        static sift_scope_derived_ops: CDerivedOps;
    }
    let ops = match derived_kind_rs(am) {
        PDL_AM_PROJ => unsafe { &sift_proj_derived_ops },
        PDL_AM_PREAGG => unsafe { &sift_preagg_derived_ops },
        PDL_AM_SCOPE => unsafe { &sift_scope_derived_ops },
        _ => {
            ereport_err(
                PDL_ERR_FEATURE_NOT_SUPPORTED,
                &format!("unsupported derived index access method {am}"),
                None,
                Some("Use an implemented derived index access method."),
            )?;
            return Err(SiftError::invariant("unsupported derived index access method"));
        }
    };
    Ok(ops)
}
pub(crate) fn derived_part_id_rs(index: &sift_abi::HostRel) -> u32 {
    if derived_kind_rs(rel_am(index.as_ptr())) == PDL_AM_SCOPE { 0 } else { PDL_PROJ_PART_ID }
}
pub(super) fn call_ops_validate(
    ops: &CDerivedOps,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
    creating: bool,
) -> Result<bool, SiftError> {
    let a = sift_pdl_pg_validate(
        ptr::from_ref(ops).cast(),
        index.as_ptr().cast(),
        ptr::from_ref(base).cast(),
        u64::from(creating),
    )?;
    Ok(a != 0)
}
pub(crate) fn call_ops_prepare(
    ops: &CDerivedOps,
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
    creating: bool,
) -> Result<Option<ptr::NonNull<c_void>>, SiftError> {
    let a = sift_pdl_pg_prepare(
        ptr::from_ref(ops).cast(),
        heap.as_ptr().cast(),
        index.as_ptr().cast(),
        ptr::from_ref(base).cast(),
        u64::from(creating),
    )?;
    Ok(ptr::NonNull::new(a))
}
pub(crate) fn call_ops_base_error(
    ops: &CDerivedOps,
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
) -> Result<Option<String>, SiftError> {
    if ops.base_error.is_null() {
        return Ok(None);
    }
    let a = sift_pdl_pg_base_error(
        ptr::from_ref(ops).cast(),
        heap.as_ptr().cast(),
        index.as_ptr().cast(),
        ptr::from_ref(base).cast(),
    )?;
    Ok((!a.is_null()).then(|| unsafe { cstr_to_str(a.cast()) }.to_owned()))
}
pub(crate) fn call_ops_covers(
    ops: &CDerivedOps,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
) -> Result<bool, SiftError> {
    let a = sift_pdl_pg_covers(ptr::from_ref(ops).cast(), index.as_ptr().cast(), ptr::from_ref(base).cast())?;
    Ok(a != 0)
}
pub(super) fn derived_validate_spec(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
    creating: bool,
    async_build: bool,
) -> Result<bool, SiftError> {
    let ops = derived_ops_rs(Some(index))?;
    if !ops.validate.is_null() {
        return call_ops_validate(ops, index, base, creating);
    }
    let Some(spec) = call_ops_prepare(ops, heap, index, base, creating)? else { return Ok(false) };
    if async_build && ops.kind == PDL_AM_PREAGG {
        let lookup = unsafe { &spec.cast::<CPreaggIndexSpec>().as_ref().lookup };
        if !lookup.decl.is_null() {
            let mut v = unsafe { sift_pg_base::pg::pg_try_call(|| sift_derived_list_prepare_on(lookup, false)) }?;
            unsafe { sift_derived_list_view_end(&mut v) };
        }
    }
    Ok(true)
}
pub(super) fn derived_building_flag(index: &sift_abi::HostRel) -> u8 {
    if derived_kind_rs(rel_am(index.as_ptr())) == PDL_AM_SCOPE {
        PDL_REFRESH_BUILDING_SCOPE
    } else {
        PDL_REFRESH_BUILDING_FAST
    }
}
pub(super) fn derived_uses_lookup(index: &sift_abi::HostRel) -> bool {
    if derived_kind_rs(rel_am(index.as_ptr())) != PDL_AM_PREAGG {
        return false;
    }
    let opt = rel_options(index.as_ptr()).cast::<CPdlPreaggIndexOptions>();
    !opt.is_null() && unsafe { (*opt).list_lookup != 0 }
}
fn read_is_building(index: &sift_abi::HostRel) -> Result<bool, SiftError> {
    let guarded = sift_pdl_pg_horizon_read_guard(index.as_ptr())?;
    let mut meta = <CColMetaPageData as sift_pg_base::zero::FromZeros>::new_zeroed();
    sift_pdl_pg_col_meta_read(index.as_ptr().cast(), (&raw mut meta).cast())?;
    let mut header = SiftDerivedLinkHeader::default();
    // SAFETY: the caller opened the index, and the page and the header are values of this frame.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_derived_ledger_first(Some(index), (&raw const meta).cast(), &mut header, ptr::null_mut())
        })
    }?;
    sift_pdl_pg_horizon_read_unguard(index.as_ptr(), guarded)?;
    Ok(header.derived_state == 0 || header.derived_state == PDL_DERIVED_BUILDING)
}
pub(super) fn derived_is_building(index: &sift_abi::HostRel) -> Result<bool, SiftError> {
    let building = subxact_or_warn(index, "could not be inspected while queueing refresh", || read_is_building(index))?;
    Ok(building.unwrap_or(false))
}
pub(crate) fn derived_allows_async_refresh_rs(index: &sift_abi::HostRel) -> Result<bool, SiftError> {
    if derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC {
        return Ok(true);
    }
    Ok(derived_async_build_rs(index) && derived_is_building(index)?)
}
pub(crate) fn derived_request_rs(index: &sift_abi::HostRel) -> Result<(), SiftError> {
    if !derived_allows_async_refresh_rs(index)? {
        return Ok(());
    }
    let pol = CPdlRefreshPolicy {
        flags: if derived_is_building(index)? { derived_building_flag(index) } else { 0 },
        ..CPdlRefreshPolicy::default()
    };
    sift_pdl_pg_f2_queue_refresh_wake(index.as_ptr().cast(), (&raw const pol).cast(), 0)
}
pub(crate) fn derived_request_delayed_rs(index: &sift_abi::HostRel) -> Result<(), SiftError> {
    if derived_async_build_rs(index) && derived_is_building(index)? {
        return derived_request_rs(index);
    }
    if derived_refresh_mode_rs(index) == PDL_DERIVED_ASYNC {
        let mut pol = derived_policy_rs(index, 0, 0);
        pol.trigger = f64::MAX;
        sift_pdl_pg_f2_queue_refresh(index.as_ptr().cast(), (&raw const pol).cast(), 0)?;
    }
    Ok(())
}
pub(super) fn populate_index(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: &CDerivedBase,
    sync: bool,
    info: Option<&sift_abi::PgIndexInfo>,
) -> Result<(), SiftError> {
    let (heap, index) = (heap.as_ptr(), index.as_ptr());
    let info = info.map_or(ptr::null(), ptr::from_ref);
    if sync {
        let conc = sift_pdl_concurrent(info.cast()) != 0;
        sift_pdl_pg_progress_build(
            if conc { index.cast() } else { heap.cast() },
            index.cast(),
            c"scan".as_ptr().cast(),
        )?;
    }
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _ = sift_derived_refresh(
                &*heap,
                &*index,
                ptr::from_ref(base).cast(),
                sync,
                info.as_ref(),
                ptr::null_mut(),
            );
            crate::host::sift_fsm_meta_pool_drain(&*index);
            crate::host::sift_fsm_mark_clean_init(&*index);
            let _ = crate::host::sift_fsm_tail_shrink(&*index, false);
        })
    }?;
    if sync {
        sift_pdl_pg_progress_build_end()?;
    }
    Ok(())
}
/// What `body` read or did in a subtransaction, or `None` after a warning that `index` was left as it is.
pub(super) fn subxact_or_warn<T>(
    index: &sift_abi::HostRel,
    what: &str,
    body: impl FnOnce() -> Result<T, SiftError>,
) -> Result<Option<T>, SiftError> {
    match subxact(body)? {
        Ok(value) => Ok(Some(value)),
        Err(error) => {
            warn_failed(&error, &format!("derived index \"{}\" {what}", rel_name(index.as_ptr())))?;
            Ok(None)
        }
    }
}
pub(super) fn visit_derived_deps(
    base: *mut c_void,
    mut cb: Option<&mut dyn FnMut(*mut c_void, u32) -> Result<(), SiftError>>,
) -> Result<bool, SiftError> {
    f2c_phase_visit(155);
    let is_idx = rel_kind(base.cast()) == PDL_RELKIND_INDEX;
    let baseoid = rel_oid(base.cast());
    let cm = sift_pdl_pg_catmemo_begin()?;
    let gen_v = cm;
    if is_idx && (rel_indflags(unsafe { base.cast::<sift_abi::HostRel>().as_ref() }) & 3) != 3 {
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
        sift_pdl_pg_table_open(u64::from(rel_indrelid(base.cast())), PDL_ACCESS_SHARE_LOCK, u64::from(true))?
    } else {
        base.cast()
    };
    let il = sift_pdl_pg_relation_get_index_list(heap)?;
    let indexes = il;
    let mut overflow = false;
    ndeps = 0;
    let mut res: Result<(), SiftError> = Ok(());
    for oid in unsafe { sift_pg_base::pg::ast::list_iter_oid(indexes.cast()) } {
        let am_a = match sift_pdl_pg_relid_relam(u64::from(oid)) {
            Ok(am) => am,
            Err(e) => {
                res = Err(e);
                break;
            }
        };
        if unsafe { sift_am_oid_is_derived(am_a as u32) } {
            match derived_base_oid_rs(unsafe { sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()) }, oid) {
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
    base: *mut u8,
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
        if (rel_indflags(unsafe { index.cast::<sift_abi::HostRel>().as_ref() }) & 3) == 3
            && (compressed || !derived_uses_lookup(unsafe { &*index.cast::<sift_abi::HostRel>() }))
        {
            let trig = if compressed { PDL_DTRIG_BASE_DV } else { PDL_DTRIG_BASE_L0 };
            if wake && derived_refresh_mode_rs(unsafe { &*index.cast::<sift_abi::HostRel>() }) == PDL_DERIVED_ASYNC {
                if compressed && !*have_live {
                    let mut meta = <CColMetaPageData as sift_pg_base::zero::FromZeros>::new_zeroed();
                    sift_pdl_pg_col_meta_read(base.cast(), (&raw mut meta).cast())?;
                    *live = meta.total_rows.saturating_sub(u64::from_ne_bytes(meta._mid3));
                    *have_live = true;
                }
                let mut pol = derived_policy_rs(unsafe { &*index.cast::<sift_abi::HostRel>() }, *live, dirty);
                if !compressed {
                    pol.trigger = f64::MAX;
                }
                if (changes & PDL_BASE_REBUILT) != 0 {
                    pol.flags = derived_building_flag(unsafe { &*index.cast::<sift_abi::HostRel>() });
                }
                let db = sift_pdl_my_database();

                crate::host::sift_maint_rel_obs_note_trigger(db, oid, trig);

                sift_pdl_pg_f2_queue_refresh(index, (&raw const pol).cast(), u64::from(rel_oid(base.cast())))?;
            } else if derived_async_build_rs(unsafe { &*index.cast::<sift_abi::HostRel>() })
                && derived_is_building(unsafe { &*index.cast::<sift_abi::HostRel>() })?
            {
                let db = sift_pdl_my_database();

                crate::host::sift_maint_rel_obs_note_trigger(db, oid, trig);

                derived_request_rs(unsafe { &*index.cast::<sift_abi::HostRel>() })?;
            }
        }
        Ok(())
    })();
    let _ = sift_pdl_pg_relation_close(index, PDL_ACCESS_SHARE_LOCK);
    res
}
/* ---- C-ABI Exports & Trampolines ---- */
pub unsafe extern "C" fn sift_rs_pdl_validate_base(value: *const c_char) {
    pg_call(|| {
        let name = (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) });
        let _ = derived_base_names_rs(name)?;
        Ok(())
    });
}
pub unsafe extern "C" fn sift_rs_pdl_owed_refresh(indexoid: u32) {
    let _ = sift_derived_step(indexoid);
}
pub unsafe extern "C" fn sift_rs_pdl_demand_reset() {
    {
        sift_derived_demand_reset()
    };
}
pub unsafe extern "C" fn sift_rs_pdl_demand_end_sub(is_abort: bool, my_sub: u32, parent_sub: u32) {
    {
        sift_derived_demand_end_sub(is_abort, my_sub, parent_sub)
    };
}
