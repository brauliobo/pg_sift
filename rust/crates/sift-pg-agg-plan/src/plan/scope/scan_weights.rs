//! Scope scan weighting, batch selection/decrement, and accumulator scaling
//! entrypoints, backed by `sift_scope_plan::scan_core` and `scope_scan_rt`.

use core::ffi::c_void;
use core::mem::MaybeUninit;

use sift_scope_plan::scan::build_extra_sel;
use sift_scope_plan::scan::decrement_weights;
use sift_scope_plan::scan::fmix64;
use sift_scope_plan::scan::fold_agg_plan;
use sift_scope_plan::scan::scan_spec_scalable;
use sift_scope_plan::scan::scan_weight_mode;
use sift_scope_plan::scan::sorted_member_contains;

use crate::guard::opt_slice;
use crate::plan::abi::scope::CSiftScopeWeights;
use crate::plan::scope::pg_leaf::{exec, guc_snapshot, p2u, pg, scope_pg_call, u2p};
use crate::plan::scope::scan::{scan_fold_scaled, scan_weigh_rows, weight_lookup_nonbyval};
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::vector::CSiftBatchSel;

use sift_vec::VEC_LEN;

type SiftAggBatchFn =
    unsafe extern "C" fn(*mut c_void, *const CSiftBatchSel, *const *mut c_void, *const *mut c_void);

#[inline]
fn exact_float_guc() -> Result<bool, sift_host::SiftError> {
    Ok((guc_snapshot()?.0 & 16) != 0)
}

/// Rust-internal helper `sift_agg_scope_spec_scalable` (called from `f2e_f2agg_ffi`).
///
/// # Safety
/// `spec` must be a valid readable `SiftAggSpec`.
pub unsafe fn sift_agg_scope_spec_scalable(spec: *const CSiftAggSpec) -> bool {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call(false, || {
            let Some(sp) = spec.as_ref() else {
                return Ok(false);
            };
            let n = sp.naggs.max(0) as usize;
            let aggs = opt_slice(sp.agg, n);
            let kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
            let is_f64: Vec<bool> = aggs
                .iter()
                .map(|a| a.arg.typid == 700 || a.arg.typid == 701)
                .collect();
            let exact = exact_float_guc()?;
            Ok(scan_spec_scalable(&kinds, &is_f64, exact))
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_scale_acc` (`src/agg/star/ffi.h`).
///
/// # Safety
/// `a` and `acc` must be valid pointers.
pub unsafe fn sift_agg_scope_scale_acc(
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    mult: u32,
) -> bool {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call(false, || {
            if mult <= 1 {
                return Ok(true);
            }
            let (Some(call), Some(ac)) = (a.as_ref(), acc.as_mut()) else {
                return Ok(false);
            };
            let exact = exact_float_guc()?;
            let is_f64 = call.arg.typid == 700 || call.arg.typid == 701;
            let mode = scan_weight_mode(call.kind, is_f64, exact) as u8;
            if mode == 0 {
                return Ok(true);
            }
            if mode != 1 {
                return Ok(false);
            }
            if call.kind == 0 || call.kind == 1 {
                ac.n = ac.n.wrapping_mul(i64::from(mult));
                return Ok(true);
            }
            if ac.n == 0 && ac.aux == 0 {
                return Ok(true);
            }
            let mut res = CAggAcc::default();
            let mut step = *ac;
            let mut m = mult;
            while m != 0 {
                if (m & 1) != 0 {
                    let _ = exec(4, p2u(a), 8, 0, &[p2u(&mut res), p2u(&step)])?;
                }
                if m > 1 {
                    let dbl = step;
                    let _ = exec(4, p2u(a), 8, 0, &[p2u(&mut step), p2u(&dbl)])?;
                }
                m >>= 1;
            }
            *ac = res;
            Ok(true)
        })
    }
}

/// Rust-internal helper `sift_agg_scope_weight_i64` (called from `f2e_f2agg_ffi`).
///
/// # Safety
/// `w` must be a valid readable `SiftScopeWeights`.
pub unsafe fn sift_agg_scope_weight_i64(w: *const CSiftScopeWeights, key: i64) -> u32 {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call(0, || {
            let Some(wt) = w.as_ref() else {
                return Ok(0);
            };
            if !wt.sorted.is_null() {
                let sl = opt_slice(wt.sorted, wt.nsorted as usize);
                return Ok(u32::from(sorted_member_contains(sl, key)));
            }
            let val: u64 = match wt.col.typid {
                21 => (key as i16) as i64 as u64,        // INT2OID
                23 | 1082 => (key as i32) as i64 as u64, // INT4OID | DATEOID
                _ => key as u64,
            };
            if wt.hash.is_null() {
                let cap = (wt.mask as usize) + 1;
                let entries = opt_slice(wt.entries, cap);
                if !entries.is_empty() {
                    let mut i = (fmix64(val) as u32 & wt.mask) as usize;
                    for _ in 0..entries.len() {
                        let e = entries[i];
                        if e.count == 0 {
                            break;
                        }
                        if e.member == val {
                            return Ok(e.count);
                        }
                        i = ((i as u32).wrapping_add(1) & wt.mask) as usize;
                    }
                }
                Ok(0)
            } else {
                weight_lookup_nonbyval(w, val)
            }
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_emit` (`src/agg/star/ffi.h`).
///
/// # Safety
/// All pointers must be valid PG execution batch pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_emit(
    w: *const CSiftScopeWeights,
    member: *const c_void,
    bs: *const CSiftBatchSel,
    keys: *const *mut c_void,
    args: *const *mut c_void,
    emit: Option<SiftAggBatchFn>,
    arg: *mut c_void,
) {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call((), || {
            let Some(emit_fn) = emit else {
                return Ok(());
            };
            let mut weight = [0u32; VEC_LEN];
            let mut active: CSiftBatchSel = MaybeUninit::zeroed().assume_init();
            let _ = scan_weigh_rows(w, member.cast(), bs, weight.as_mut_ptr(), &mut active)?;
            let n_raw = active.n_raw;
            while active.n_active != 0 {
                let _ = pg(6, 0, 0, 34)?;
                active.all_active = active.n_active == n_raw;
                let _ = exec(
                    4,
                    emit_fn as usize as u64,
                    13,
                    0,
                    &[p2u(arg), p2u(&active), p2u(keys), p2u(args)],
                )?;
                decrement_weights(n_raw, &mut weight, &mut active.mask, &mut active.n_active);
            }
            Ok(())
        });
    }
}

/// Direct C-ABI export of `sift_agg_scope_fold` (`src/agg/star/ffi.h`).
///
/// # Safety
/// All pointers must be valid PG execution batch pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_fold(
    w: *const CSiftScopeWeights,
    member: *const c_void,
    group: *mut c_void,
    bs: *const CSiftBatchSel,
    keys: *const *mut c_void,
    args: *const *mut c_void,
) {
    // SAFETY: `scope_pg_call` propagates any PG error only after Rust locals drop.
    unsafe {
        scope_pg_call((), || {
            let mut weight = [0u32; VEC_LEN];
            let mut active: CSiftBatchSel = MaybeUninit::zeroed().assume_init();
            let max_w = scan_weigh_rows(w, member.cast(), bs, weight.as_mut_ptr(), &mut active)?;
            let n_raw = active.n_raw;
            if active.n_active != 0 {
                active.all_active = active.n_active == n_raw;
                let _ = exec(4, p2u(group), 5, 0, &[p2u(&active), p2u(keys), p2u(args)])?;
                if max_w > 1 {
                    let gi = exec(4, p2u(group), 4, 0, &[])?;
                    let spec_ptr = u2p::<CSiftAggSpec>(gi[0]);
                    let takes_cells = gi[1] != 0;
                    if let Some(sp) = spec_ptr.as_ref() {
                        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
                        let kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
                        let is_f64: Vec<bool> = aggs
                            .iter()
                            .map(|a| a.arg.typid == 700 || a.arg.typid == 701)
                            .collect();
                        let exact = exact_float_guc()?;
                        let (need_extra, can_scale) =
                            fold_agg_plan(&kinds, &is_f64, exact, takes_cells);
                        if need_extra {
                            if can_scale {
                                let mut extra_bs: CSiftBatchSel =
                                    MaybeUninit::zeroed().assume_init();
                                extra_bs.n_raw = n_raw;
                                let (na, last_row) = build_extra_sel(
                                    n_raw,
                                    &active.mask,
                                    &weight,
                                    &mut extra_bs.mask,
                                );
                                extra_bs.n_active = na;
                                extra_bs.all_active = na == n_raw;
                                scan_fold_scaled(
                                    group,
                                    &extra_bs,
                                    last_row,
                                    weight.as_ptr(),
                                    keys.cast(),
                                    args.cast(),
                                )?;
                            } else {
                                decrement_weights(
                                    n_raw,
                                    &mut weight,
                                    &mut active.mask,
                                    &mut active.n_active,
                                );
                                while active.n_active != 0 {
                                    let _ = pg(6, 0, 0, 34)?;
                                    active.all_active = active.n_active == n_raw;
                                    let _ = exec(
                                        4,
                                        p2u(group),
                                        5,
                                        0,
                                        &[p2u(&active), p2u(keys), p2u(args)],
                                    )?;
                                    decrement_weights(
                                        n_raw,
                                        &mut weight,
                                        &mut active.mask,
                                        &mut active.n_active,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            let _ = exec(4, p2u(group), 7, 0, &[])?;
            Ok(())
        });
    }
}
