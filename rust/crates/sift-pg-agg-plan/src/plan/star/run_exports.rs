use crate::plan::abi::star::SAGG_J_LEFT_EQUI;
use crate::plan::bridge::shells_spill::sift_star_radix_stream_nulls;
use crate::plan::join::pg::{CSiftAggFoundFact, CSiftAggFoundStats};
use crate::plan::s1::exec::star_leaves;
use crate::plan::s1::host::s1_pg_call;
use crate::plan::scope::scan_shell::star_shape;
use crate::plan::star::leaves::{dim_leaves_close, dim_leaves_open};
use crate::plan::star::radix::StarRadix;
use crate::plan::star::run::exec::{star_build_dim, star_open_impl, star_record_and_pair};
use crate::plan::star::run::{
    CSiftAggStarRun, CSiftStarIntersectIn, star_dim_budget_impl, star_dim_lim, star_dim_split, star_filters_fact_impl,
    star_free_dim, star_guards_ok_impl, star_joins_none_impl, star_shape_preserves_dim, star_skip_dim,
    star_streams_nulls,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_planner::star_run_plan::{StarPassDim, star_next_dim_pass, star_scan_end_masks};
pub unsafe extern "C" fn sift_agg_star_begin(
    x: *const CSiftAggExt,
    ch: *const *mut c_void,
    css: *mut c_void,
    first: *mut c_void,
    cx: *mut c_void,
) -> *mut CSiftAggStarRun {
    unsafe {
        s1_pg_call(ptr::null_mut(), || {
            let r_u64 = crate::plan::host::pg::context_zero(cx.cast(), size_of::<CSiftAggStarRun>() as u64)?;
            let r = &mut *r_u64.cast::<CSiftAggStarRun>();
            let star_cx =
                crate::plan::host::pg::create_context(cx.cast(), c"sift agg star dimensions".as_ptr().cast())?.cast();
            let rowcx = crate::plan::host::pg::create_context(cx.cast(), c"sift agg star row".as_ptr().cast())?.cast();
            r.init_ptrs(
                &*x,
                PgRef::from_raw(css.cast()),
                PgRef::from_raw(first.cast()),
                PgRef::from_raw(cx.cast()),
                &*star_cx,
                &*rowcx,
            );
            r.deferred = -1;
            crate::hooks::mem_init((&raw mut r.mt).cast(), c"agg_lookup".as_ptr(), r.cx().cast(), false, 1, 1, 2)?;
            let ndims = (*x).ndims;
            r.budget = (star_leaves::hash_limit()? / 2).max(4096 * (ndims.max(1) as u64));
            r.passes = 1;
            for d in 0..(ndims as usize) {
                let ps = *ch.add(d);
                let lv = if (*x).dim[d].prow_ref == 0 && !ps.is_null() {
                    dim_leaves_open(PgRef::from_raw(ps.cast()), PgRef::from_raw(cx.cast()))?
                } else {
                    None
                };
                r.init_dim(d, PgRef::from_raw(ps.cast()), lv);
                r.pass[d].nparts = 1;
            }
            Ok(r as *mut CSiftAggStarRun)
        })
    }
}
pub unsafe extern "C" fn sift_agg_star_fact(
    r: *mut CSiftAggStarRun,
    spec: *const CSiftAggSpec,
    fact: *const CSiftAggFoundFact,
    src: *const c_void,
) {
    unsafe {
        s1_pg_call((), || {
            let r = &mut *r;
            r.set_fact_src(PgRef::from_raw(src.cast()));
            let (sp, f) = (&*spec, &*fact);
            if crate::plan::join::lookup_found::sift_agg_found_serves(sp, f)? {
                r.fact = *f;
            }
            if !f.heap.is_null() && !sp.ext.is_null() {
                let x = &*sp.ext;
                if x.ndims == 1
                    && x.dim[0].mode == SAGG_J_LEFT_EQUI
                    && sp.indexqual.is_null()
                    && sp.vqual.is_null()
                    && sp.jsonqual.is_null()
                    && sp.route.is_null()
                    && sp.text_indexoid == 0
                {
                    r.unfiltered_fact_rows = f64::from((&*f.heap.cast::<sift_abi::HostRel>()).row_estimate());
                }
            }
            Ok(())
        });
    }
}
pub fn sift_agg_star_immutable(r: &CSiftAggStarRun) -> bool {
    let x = r.ext();
    (0..(x.ndims as usize)).all(|d| !star_shape_preserves_dim(x.dim[d].mode))
}
pub fn sift_agg_star_reusable(r: &CSiftAggStarRun) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let x = (&*r).ext();
            for d in 0..(x.ndims as usize) {
                if star_shape_preserves_dim(x.dim[d].mode)
                    || star_leaves::star_run_aggstarrun_ps_fields_2_2(r.as_node(), d as u64)? != 0
                {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
pub extern "C" fn sift_agg_star_found_col(
    r: Option<&CSiftAggStarRun>,
    d: c_int,
    col: Option<&mut sift_pg_base::abi::agg_types::CSiftAggCol>,
) -> bool {
    let (Some(r), Some(col)) = (r, col) else { return false };
    unsafe {
        s1_pg_call(false, || {
            let Some(f) = r.found(d as usize) else { return Ok(false) };
            *col = crate::plan::join::lookup_found::sift_agg_found_col(f);
            Ok(true)
        })
    }
}
pub fn sift_agg_star_found_stats(r: &CSiftAggStarRun) -> &CSiftAggFoundStats {
    &r.fstats
}
pub unsafe extern "C" fn sift_agg_star_joins_none(r: *const CSiftAggStarRun) -> bool {
    unsafe { r.as_ref().is_some_and(|run| s1_pg_call(false, || star_joins_none_impl(run))) }
}
pub(crate) const SIFT_STAR_OPEN_PREFER_LAZY: u32 = 1u32 << 31;
pub(crate) const STAR_DEFERRED_PREFER_LAZY: c_int = -2;
pub unsafe extern "C" fn sift_agg_star_open(r: *mut CSiftAggStarRun, pass: u32, scans: u32) -> u32 {
    unsafe {
        s1_pg_call(0u32, || {
            let prefer_lazy = (pass & SIFT_STAR_OPEN_PREFER_LAZY) != 0;
            let real_pass = pass & !SIFT_STAR_OPEN_PREFER_LAZY;
            (*r).deferred = if prefer_lazy { STAR_DEFERRED_PREFER_LAZY } else { -1 };
            Ok(star_open_impl(&mut *r, real_pass, scans)? as u32)
        })
    }
}
pub fn sift_agg_star_open_deferred(r: &mut CSiftAggStarRun, scans: u32, d: c_int) -> u32 {
    unsafe {
        s1_pg_call(0u32, || {
            (*r).deferred = d;
            if d >= 0 {
                (*r).pass[d as usize].nparts = 1;
            }
            Ok(star_open_impl(&mut *r, 0, scans)? as u32)
        })
    }
}
pub unsafe extern "C" fn sift_agg_star_open_raw(r: *mut CSiftAggStarRun) {
    unsafe {
        s1_pg_call((), || {
            let r = &mut *r;
            let d = r.deferred;
            if d < 0 || !r.pass[d as usize].dirty {
                return Ok(());
            }
            if star_guards_ok_impl(r, d as usize) {
                let p = u32::from(r.pass[d as usize].nparts > 1 || r.pass[d as usize].chunk > 0);
                star_build_dim(r, d as usize, p)?;
            } else {
                star_skip_dim(r, d as usize)?;
            }
            r.pass[d as usize].dirty = false;
            star_record_and_pair(r)?;
            sift_pg_base::pg::pg_try_call(|| crate::hooks::sift_mem_used((&raw mut r.mt).cast()))?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_star_next_raw(r: *mut CSiftAggStarRun) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let rr = &mut *r;
            if rr.deferred < 0 || !star_dim_split(rr, rr.deferred as usize) {
                return Ok(false);
            }
            let d = rr.deferred as usize;
            let ok = star_next_dim_pass(&mut rr.pass[d]);
            if ok {
                if star_guards_ok_impl(rr, d) {
                    let p = u32::from(rr.pass[d].nparts > 1 || rr.pass[d].chunk > 0);
                    star_build_dim(rr, d, p)?;
                } else {
                    star_skip_dim(rr, d)?;
                }
                rr.pass[d].dirty = false;
                star_record_and_pair(rr)?;
                sift_pg_base::pg::pg_try_call(|| crate::hooks::sift_mem_used((&raw mut rr.mt).cast()))?;
            }
            Ok(ok)
        })
    }
}
pub extern "C" fn sift_agg_star_dim_ps(r: Option<&CSiftAggStarRun>, d: c_int) -> *mut c_void {
    let Some(rr) = r else { return ptr::null_mut() };
    if d >= 0 && d < rr.ext().ndims {
        rr.ps(d as usize).map_or(ptr::null_mut(), |p| p.as_ptr().cast())
    } else {
        ptr::null_mut()
    }
}
pub extern "C" fn sift_agg_star_dim_states(r: Option<&CSiftAggStarRun>) -> *const c_void {
    let Some(rr) = r else { return ptr::null() };
    unsafe {
        s1_pg_call(ptr::null(), || {
            Ok(star_leaves::aggstarrun_css_fields(rr.as_node())?.as_ptr().cast_const().cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_star_scan_end(r: *mut CSiftAggStarRun, p: *mut c_void) {
    unsafe {
        s1_pg_call((), || {
            let r = &mut *r;
            if r.deferred >= 0 {
                sift_pg_base::pg::pg_try_call(|| crate::hooks::sift_agg_pipe_finish(p.cast()))?;
                return Ok(());
            }
            r.scans_left -= 1;
            if r.scans_left > 0 {
                return Ok(());
            }
            let ndims = r.ext().ndims as usize;
            let (last, held) = star_scan_end_masks(&r.pass[..ndims]);
            let _ = star_leaves::set_aggpipe_held(PgRef::from_raw(p.cast()), u64::from(held))?;
            for d in 0..ndims {
                if (last || star_dim_split(r, d)) && star_streams_nulls(r, d)? {
                    let b = star_dim_budget_impl(r, d)?;
                    let sh = star_shape(r.ext(), d, b)?;
                    let cx = r.cx();
                    if let Some(nulls) = r.radix[d].get().and_then(StarRadix::nulls) {
                        sift_star_radix_stream_nulls(
                            nulls,
                            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx.cast()),
                            &sh,
                            d as i32,
                            PgRef::from_raw(p.cast()),
                        )?;
                    }
                }
            }
            sift_pg_base::pg::pg_try_call(|| crate::hooks::sift_agg_pipe_finish(p.cast()))?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_star_attach(r: *const CSiftAggStarRun, p: *mut c_void) {
    unsafe {
        let Some(r) = r.as_ref() else { return };
        s1_pg_call((), || {
            let ndims = r.ext().ndims as usize;
            for d in 0..ndims {
                let _ = star_leaves::bind_pipe(
                    PgRef::from_raw(p.cast()),
                    d as u64,
                    PgRef::from_raw((&raw const r.dim[d]) as *mut PgNode),
                    r.found(d).and_then(|f| PgRef::from_raw(ptr::from_ref(f).cast())),
                    u64::from(r.pass[d].nparts),
                    u64::from(r.pass[d].part),
                )?;
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_star_dim_try(r: *const CSiftAggStarRun, d: c_int) -> *const CSiftStarDim {
    if r.is_null() {
        return ptr::null();
    }
    let r = unsafe { &*r };
    let du = d as usize;
    if r.have[du] && r.found(du).is_none() && !star_dim_lim(r, du) { &raw const r.dim[du] } else { ptr::null() }
}
pub(crate) fn star_dim(r: Option<&CSiftAggStarRun>, d: c_int) -> Result<Option<&CSiftStarDim>, SiftError> {
    let Some(rr) = r else { return Ok(None) };
    let du = d as usize;
    if star_dim_lim(rr, du) {
        return Err(SiftError::limit(
            "a lookup dimension of an EXISTS exceeded work_mem",
            "Increase work_mem or run the statement with sift.enable_agg = off.",
        ));
    }
    Ok((rr.have[du] && rr.found(du).is_none()).then_some(&rr.dim[du]))
}
pub unsafe extern "C" fn sift_agg_star_one_pass(r: *const CSiftAggStarRun) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let r = &*r;
            let ndims = r.ext().ndims as usize;
            for d in 0..ndims {
                if r.pass[d].nparts > 1
                    || r.pass[d].chunk_more
                    || (r.pass[d].keyed && !r.pass[d].in_keys)
                    || star_streams_nulls(r, d)?
                {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
fn build_intersect_in(
    rr: &CSiftAggStarRun,
    pushes: &mut [bool; SIFT_STAR_MAX_DIMS],
) -> Result<CSiftStarIntersectIn, SiftError> {
    let ndims = rr.ext().ndims as usize;
    for (d, slot) in pushes.iter_mut().take(ndims).enumerate() {
        *slot = star_filters_fact_impl(rr, d)?;
    }
    Ok(CSiftStarIntersectIn {
        x: rr.ext(),
        dim: rr.dim.as_ptr(),
        have: rr.have.as_ptr(),
        pushes: pushes.as_ptr(),
        found: rr.found.as_ptr().cast(),
        budget: rr.budget,
    })
}
pub unsafe extern "C" fn sift_agg_star_attr_pushes(
    r: *const CSiftAggStarRun,
    att: *mut c_int,
    xdim: *mut *const c_void,
    dim: *mut *const CSiftStarDim,
    key: *mut c_int,
    push: *mut c_void,
) -> c_int {
    unsafe {
        s1_pg_call(0, || {
            let mut pushes = [false; SIFT_STAR_MAX_DIMS];
            let isin = build_intersect_in(&*r, &mut pushes)?;

            Ok(star_leaves::intersect_pushes(
                PgRef::from_raw((&raw const isin) as *mut PgNode),
                PgRef::from_raw(1 as *mut PgNode),
                PgRef::from_raw(att.cast()),
                PgRef::from_raw(xdim.cast()),
                PgRef::from_raw(dim.cast()),
                PgRef::from_raw(key.cast()),
                push as usize as i64,
            )? as c_int)
        })
    }
}
pub unsafe extern "C" fn sift_agg_star_elem_pushes(
    r: *const CSiftAggStarRun,
    elem: *mut c_int,
    dim: *mut *const CSiftStarDim,
    key: *mut c_int,
    push: *mut c_void,
) -> c_int {
    unsafe {
        s1_pg_call(0, || {
            let mut pushes = [false; SIFT_STAR_MAX_DIMS];
            let isin = build_intersect_in(&*r, &mut pushes)?;
            Ok(star_leaves::star_intersect_pushes(
                PgRef::from_raw((&raw const isin) as *mut PgNode),
                PgRef::from_raw(elem.cast()),
                PgRef::from_raw(dim.cast()),
                PgRef::from_raw(key.cast()),
                PgRef::from_raw(push.cast()),
            )? as c_int)
        })
    }
}
pub fn sift_agg_star_close(r: &mut CSiftAggStarRun) {
    unsafe {
        s1_pg_call((), || {
            let ndims = r.ext().ndims as usize;
            let cxb = crate::plan::host::pg::allocated(r.cx().cast(), 1)?;
            let mut had_radix = false;
            for d in 0..ndims {
                if let Some(lv) = r.leaves_mut(d) {
                    dim_leaves_close(lv)?;
                }
                star_free_dim(r, d)?;
                r.clear_dc(d);
                r.clear_found(d);
                had_radix |= r.radix[d].close();
                r.pass[d] = StarPassDim {
                    part: 0,
                    nparts: 1,
                    chunk: 0,
                    chunk_more: false,
                    keyed: false,
                    in_keys: false,
                    dirty: true,
                    any_row: false,
                };
            }
            r.deferred = -1;
            r.pair_empty = false;
            let _ = star_leaves::budget_update(
                PgRef::from_raw(r.exec_budget().cast()),
                PgRef::from_raw((&raw mut r.tracked_dim).cast()),
                0,
            )?;
            let _ = crate::plan::host::pg::reset_context(r.cx().cast())?;
            let _ = star_leaves::mem_trim_os(u64::from(had_radix), r.bytes.max(cxb))?;
            Ok(())
        });
    }
}
