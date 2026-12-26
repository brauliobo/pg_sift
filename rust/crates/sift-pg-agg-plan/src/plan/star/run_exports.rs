//! Direct `#[unsafe(no_mangle)] extern "C"` exports for `star_run`
//! (`src/agg/star/run.h`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;
use sift_planner::star_run_plan::{StarPassDim, star_next_dim_pass, star_scan_end_masks};

use crate::plan::abi::star::SAGG_J_LEFT_EQUI;
use crate::plan::s1::host::{S1Io, s1_exec, s1_exec_6, s1_exec_q, s1_pg_call};
use crate::plan::star::leaves::{dim_leaves_close, dim_leaves_open};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::plan_star::CSiftStarDim;

use crate::plan::join::pg_leaf::{CSiftAggFoundFact, CSiftAggFoundStats};
use crate::plan::star::run::exec::{star_build_dim, star_open_impl, star_record_and_pair};
use crate::plan::star::run::{
    CSiftAggStarRun, CSiftStarIntersectIn, star_budget_for, star_dim_budget_impl, star_dim_lim,
    star_dim_split, star_filters_fact_impl, star_free_dim, star_guards_ok_impl,
    star_joins_none_impl, star_shape_preserves_dim, star_skip_dim, star_streams_nulls,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_budget(ndims: c_int) -> u64 {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe { s1_pg_call(0u64, || star_budget_for(ndims)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_begin(
    x: *const CSiftAggExt,
    ch: *const *mut c_void,
    css: *mut c_void,
    first: *mut c_void,
    cx: *mut c_void,
) -> *mut CSiftAggStarRun {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(ptr::null_mut(), || {
            let r_u64 = s1_exec_q(
                1,
                cx as usize as u64,
                size_of::<CSiftAggStarRun>() as u64,
                0,
                0,
                1,
            )?[0];
            let r = &mut *(r_u64 as usize as *mut CSiftAggStarRun);
            r.x = x;
            r.css = css;
            r.deferred = -1;
            r.first = first;
            r.qcx = cx;
            r.cx = s1_exec_q(
                1,
                cx as usize as u64,
                c"sift agg star dimensions".as_ptr() as usize as u64,
                0,
                0,
                4,
            )?[0] as usize as *mut c_void;
            r.rowcx = s1_exec_q(
                1,
                cx as usize as u64,
                c"sift agg star row".as_ptr() as usize as u64,
                0,
                0,
                4,
            )?[0] as usize as *mut c_void;
            let _ = s1_exec_6(
                23,
                [
                    (&raw mut r.mt) as usize as u64,
                    r.cx as usize as u64,
                    0,
                    0,
                    0,
                    0,
                ],
                6,
                4,
            )?;
            let ndims = (*x).ndims;
            r.budget = (s1_exec_6(23, [0; 6], 6, 12)?[0] / 2).max(4096 * (ndims.max(1) as u64));
            r.passes = 1;
            for d in 0..(ndims as usize) {
                r.ps[d] = *ch.add(d);
                r.leaves[d] = if (*x).dim[d].prow_ref == 0 && !r.ps[d].is_null() {
                    dim_leaves_open(r.ps[d] as usize as u64, cx as usize as u64)? as usize
                        as *mut c_void
                } else {
                    ptr::null_mut()
                };
                r.pass[d].nparts = 1;
            }
            Ok(r as *mut CSiftAggStarRun)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_fact(
    r: *mut CSiftAggStarRun,
    spec: *const CSiftAggSpec,
    fact: *const CSiftAggFoundFact,
    src: *const c_void,
) {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call((), || {
            let r = &mut *r;
            r.fact_src = src;
            if s1_exec_6(
                23,
                [spec as usize as u64, fact as usize as u64, 0, 0, 0, 0],
                5,
                0,
            )?[0]
                != 0
            {
                r.fact = *fact;
            }
            let (sp, f) = (&*spec, &*fact);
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
                    r.unfiltered_fact_rows = f64::from_bits(
                        s1_exec_6(23, [f.heap as usize as u64, 0, 0, 0, 0, 0], 6, 13)?[0],
                    );
                }
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_immutable(r: *const CSiftAggStarRun) -> bool {
    // SAFETY: valid `r` and `r.x`.
    let x = unsafe { &*(*r).x };
    (0..(x.ndims as usize)).all(|d| !star_shape_preserves_dim(x.dim[d].mode))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_reusable(r: *const CSiftAggStarRun) -> bool {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(false, || {
            let x = &*(*r).x;
            for d in 0..(x.ndims as usize) {
                if star_shape_preserves_dim(x.dim[d].mode)
                    || s1_exec_6(23, [r as usize as u64, d as u64, 0, 0, 0, 0], 2, 2)?[0] != 0
                {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_found_col(
    r: *const CSiftAggStarRun,
    d: c_int,
    col: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(false, || {
            let f = (*r).found[d as usize];
            if f.is_null() {
                return Ok(false);
            }
            let _ = s1_exec_6(
                23,
                [f as usize as u64, col as usize as u64, 0, 0, 0, 0],
                5,
                3,
            )?;
            Ok(true)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_found_stats(
    r: *const CSiftAggStarRun,
) -> *const CSiftAggFoundStats {
    // SAFETY: valid `r`.
    unsafe { &raw const (*r).fstats }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_joins_none(r: *const CSiftAggStarRun) -> bool {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe { s1_pg_call(false, || star_joins_none_impl(&*r)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_open(r: *mut CSiftAggStarRun, pass: u32, scans: u32) -> u32 {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(0u32, || {
            (*r).deferred = -1;
            Ok(star_open_impl(r as usize as u64, pass, scans)? as u32)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_open_deferred(
    r: *mut CSiftAggStarRun,
    scans: u32,
    d: c_int,
) -> u32 {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(0u32, || {
            (*r).deferred = d;
            if d >= 0 {
                (*r).pass[d as usize].nparts = 1;
            }
            Ok(star_open_impl(r as usize as u64, 0, scans)? as u32)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_open_raw(r: *mut CSiftAggStarRun) {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call((), || {
            let ru = r as usize as u64;
            let r = &mut *r;
            let d = r.deferred;
            if d < 0 || !r.pass[d as usize].dirty {
                return Ok(());
            }
            if star_guards_ok_impl(r, d as usize) {
                let p = u32::from(r.pass[d as usize].nparts > 1 || r.pass[d as usize].chunk > 0);
                star_build_dim(ru, d as usize, p)?;
            } else {
                star_skip_dim(ru, d as usize)?;
            }
            r.pass[d as usize].dirty = false;
            star_record_and_pair(ru)?;
            let _ = s1_exec_6(23, [(&raw mut r.mt) as usize as u64, 0, 0, 0, 0, 0], 6, 5)?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_next_raw(r: *mut CSiftAggStarRun) -> bool {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(false, || {
            let ru = r as usize as u64;
            let rr = &mut *r;
            if rr.deferred < 0 || !star_dim_split(rr, rr.deferred as usize) {
                return Ok(false);
            }
            let d = rr.deferred as usize;
            let ok = star_next_dim_pass(&mut rr.pass[d]);
            if ok {
                if star_guards_ok_impl(rr, d) {
                    let p = u32::from(rr.pass[d].nparts > 1 || rr.pass[d].chunk > 0);
                    star_build_dim(ru, d, p)?;
                } else {
                    star_skip_dim(ru, d)?;
                }
                rr.pass[d].dirty = false;
                star_record_and_pair(ru)?;
                let _ = s1_exec_6(23, [(&raw mut rr.mt) as usize as u64, 0, 0, 0, 0, 0], 6, 5)?;
            }
            Ok(ok)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_dim_ps(r: *const CSiftAggStarRun, d: c_int) -> *mut c_void {
    if r.is_null() || d < 0 {
        return ptr::null_mut();
    }
    // SAFETY: valid `r` and `r.x`.
    unsafe {
        if d < (*(*r).x).ndims {
            (*r).ps[d as usize]
        } else {
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_dim_states(r: *const CSiftAggStarRun) -> *const c_void {
    if r.is_null() {
        return ptr::null();
    }
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(ptr::null(), || {
            Ok(
                s1_exec_6(23, [r as usize as u64, 0, 0, 0, 0, 0], 2, 1)?[0] as usize
                    as *const c_void,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_scan_end(r: *mut CSiftAggStarRun, p: *mut c_void) {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call((), || {
            let ru = r as usize as u64;
            let r = &mut *r;
            if r.deferred >= 0 {
                let _ = s1_exec_6(23, [p as usize as u64, 0, 0, 0, 0, 0], 6, 9)?;
                return Ok(());
            }
            r.scans_left -= 1;
            if r.scans_left > 0 {
                return Ok(());
            }
            let ndims = (*r.x).ndims as usize;
            let (last, held) = star_scan_end_masks(&r.pass[..ndims]);
            let _ = s1_exec_6(23, [0, p as usize as u64, u64::from(held), 0, 0, 0], 2, 6)?;
            for d in 0..ndims {
                if (last || star_dim_split(r, d)) && star_streams_nulls(r, d)? {
                    let b = star_dim_budget_impl(ru, d)?;
                    let sh = crate::plan::star::run::star_fill_shape(r.x, d, b)?;
                    let _ = s1_exec_6(
                        23,
                        [
                            r.radix[d] as usize as u64,
                            (&raw const sh) as usize as u64,
                            d as u64,
                            p as usize as u64,
                            0,
                            0,
                        ],
                        4,
                        6,
                    )?;
                }
            }
            let _ = s1_exec_6(23, [p as usize as u64, 0, 0, 0, 0, 0], 6, 9)?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_attach(r: *const CSiftAggStarRun, p: *mut c_void) {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call((), || {
            let r = &*r;
            let ndims = (*r.x).ndims as usize;
            for d in 0..ndims {
                let _ = s1_exec_6(
                    23,
                    [
                        p as usize as u64,
                        d as u64,
                        (&raw const r.dim[d]) as usize as u64,
                        r.found[d] as usize as u64,
                        u64::from(r.pass[d].nparts),
                        u64::from(r.pass[d].part),
                    ],
                    6,
                    10,
                )?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_dim_try(
    r: *const CSiftAggStarRun,
    d: c_int,
) -> *const CSiftStarDim {
    if r.is_null() {
        return ptr::null();
    }
    // SAFETY: valid `r`.
    let r = unsafe { &*r };
    let du = d as usize;
    if r.have[du] && r.found[du].is_null() && !star_dim_lim(r, du) {
        &raw const r.dim[du]
    } else {
        ptr::null()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_dim(
    r: *const CSiftAggStarRun,
    d: c_int,
) -> *const CSiftStarDim {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(ptr::null(), || {
            if r.is_null() {
                return Ok(ptr::null());
            }
            let rr = &*r;
            let du = d as usize;
            if star_dim_lim(rr, du) {
                return Err(SiftError::Limit {
                    msg: "a lookup dimension of an EXISTS exceeded work_mem".into(),
                    detail: String::new(),
                    hint: "Increase work_mem or run the statement with sift.enable_agg = off."
                        .into(),
                });
            }
            Ok(if rr.have[du] && rr.found[du].is_null() {
                &raw const rr.dim[du]
            } else {
                ptr::null()
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_one_pass(r: *const CSiftAggStarRun) -> bool {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(false, || {
            let r = &*r;
            let ndims = (*r.x).ndims as usize;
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

unsafe fn build_intersect_in(
    r: *const CSiftAggStarRun,
    pushes: &mut [bool; SIFT_STAR_MAX_DIMS],
) -> Result<CSiftStarIntersectIn, SiftError> {
    let rr = unsafe { &*r };
    let ndims = unsafe { (*rr.x).ndims } as usize;
    for (d, slot) in pushes.iter_mut().take(ndims).enumerate() {
        *slot = star_filters_fact_impl(r as usize as u64, d)?;
    }
    Ok(CSiftStarIntersectIn {
        x: rr.x,
        dim: rr.dim.as_ptr(),
        have: rr.have.as_ptr(),
        pushes: pushes.as_ptr(),
        found: rr.found.as_ptr() as *const *const c_void,
        budget: rr.budget,
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_attr_pushes(
    r: *const CSiftAggStarRun,
    att: *mut c_int,
    xdim: *mut *const c_void,
    dim: *mut *const CSiftStarDim,
    key: *mut c_int,
    push: *mut c_void,
) -> c_int {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(0, || {
            let mut pushes = [false; SIFT_STAR_MAX_DIMS];
            let isin = build_intersect_in(r, &mut pushes)?;
            let mut io = S1Io {
                a: [
                    (&raw const isin) as usize as u64,
                    1,
                    att as usize as u64,
                    xdim as usize as u64,
                    dim as usize as u64,
                    key as usize as u64,
                ],
                i: [3, 9, push as usize as i64, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            Ok(s1_exec(23, &mut io)? as c_int)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_elem_pushes(
    r: *const CSiftAggStarRun,
    elem: *mut c_int,
    dim: *mut *const CSiftStarDim,
    key: *mut c_int,
    push: *mut c_void,
) -> c_int {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(0, || {
            let mut pushes = [false; SIFT_STAR_MAX_DIMS];
            let isin = build_intersect_in(r, &mut pushes)?;
            Ok(s1_exec_6(
                23,
                [
                    (&raw const isin) as usize as u64,
                    0,
                    elem as usize as u64,
                    dim as usize as u64,
                    key as usize as u64,
                    push as usize as u64,
                ],
                3,
                9,
            )?[0] as c_int)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_close(r: *mut CSiftAggStarRun) {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call((), || {
            let r = &mut *r;
            let ndims = (*r.x).ndims as usize;
            let cxb = s1_exec_q(1, r.cx as usize as u64, 1, 0, 0, 8)?[0];
            let mut had_radix = false;
            for d in 0..ndims {
                dim_leaves_close(r.leaves[d] as usize as u64)?;
                star_free_dim(r, d)?;
                r.dc[d] = ptr::null_mut();
                r.found[d] = ptr::null_mut();
                if !r.radix[d].is_null() {
                    had_radix = true;
                    let _ = s1_exec_6(23, [r.radix[d] as usize as u64, 0, 0, 0, 0, 0], 4, 1)?;
                    r.radix[d] = ptr::null_mut();
                }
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
            let _ = s1_exec_6(
                23,
                [
                    r.exec_budget as usize as u64,
                    (&raw mut r.tracked_dim) as usize as u64,
                    0,
                    0,
                    0,
                    0,
                ],
                6,
                7,
            )?;
            let _ = s1_exec_q(1, r.cx as usize as u64, 0, 0, 0, 2)?;
            let _ = s1_exec_6(
                23,
                [u64::from(had_radix), r.bytes.max(cxb), 0, 0, 0, 0],
                6,
                6,
            )?;
            Ok(())
        });
    }
}
