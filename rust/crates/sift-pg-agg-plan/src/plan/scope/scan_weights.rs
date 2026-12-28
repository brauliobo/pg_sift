use crate::guard::opt_slice;
use crate::plan::abi::scope::CSiftScopeWeights;
use crate::plan::scope::pg::exec;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{guc_snapshot, scope_pg_call};
use crate::plan::scope::scan::{scan_fold_scaled, scan_weigh_rows, weight_lookup_nonbyval};
use core::ffi::c_void;
use core::mem::MaybeUninit;
use sift_abi::handles::{SiftAggGroup, SiftVec};
use sift_pg_agg_abi::acc::{CAggAcc, CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::vector::CSiftBatchSel;
use sift_scope_plan::scan::{
    build_extra_sel, decrement_weights, fmix64, fold_agg_plan, scan_spec_scalable,
    scan_weight_mode, sorted_member_contains,
};
use sift_vec::VEC_LEN;
type SiftAggBatchFn =
    unsafe extern "C" fn(*mut c_void, *const CSiftBatchSel, *const *mut c_void, *const *mut c_void);
#[inline]
fn exact_float_guc() -> Result<bool, sift_host::SiftError> {
    Ok((guc_snapshot()?.0 & 16) != 0)
}
pub unsafe fn sift_agg_scope_spec_scalable(spec: *const CSiftAggSpec) -> bool {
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
pub unsafe fn sift_agg_scope_scale_acc(
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    mult: u32,
) -> bool {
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
            let combine = |into: *mut CAggAcc, from: *const CAggAcc| {
                let accumulators = [into as usize as u64, from as usize as u64];
                exec::host_operation(
                    exec::HostOperation::Group,
                    a.cast_mut().cast(),
                    8,
                    accumulators,
                )
            };
            let mut res = CAggAcc::default();
            let (mut step, mut m) = (*ac, mult);
            while m != 0 {
                if (m & 1) != 0 {
                    combine(&raw mut res, &raw const step)?;
                }
                if m > 1 {
                    let dbl = step;
                    combine(&raw mut step, &raw const dbl)?;
                }
                m >>= 1;
            }
            *ac = res;
            Ok(true)
        })
    }
}
pub unsafe fn sift_agg_scope_weight_i64(w: *const CSiftScopeWeights, key: i64) -> u32 {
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
pub unsafe extern "C" fn sift_agg_scope_emit(
    w: *const CSiftScopeWeights,
    member: *const SiftVec,
    bs: *const CSiftBatchSel,
    keys: *const *mut SiftVec,
    args: *const *mut SiftVec,
    emit: Option<SiftAggBatchFn>,
    arg: *mut c_void,
) {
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
                let _ = nodes::check_stack()?;
                active.all_active = active.n_active == n_raw;
                let _ = exec::host_operation(
                    exec::HostOperation::Group,
                    emit_fn as *mut sift_abi::PgNode,
                    13,
                    [
                        (arg) as usize as u64,
                        ((&raw const active).cast_mut().cast::<c_void>()) as usize as u64,
                        (keys.cast_mut().cast::<c_void>()) as usize as u64,
                        (args.cast_mut().cast::<c_void>()) as usize as u64,
                    ],
                )?;
                decrement_weights(n_raw, &mut weight, &mut active.mask, &mut active.n_active);
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_scope_fold(
    w: *const CSiftScopeWeights,
    member: *const SiftVec,
    group: *mut SiftAggGroup,
    bs: *const CSiftBatchSel,
    keys: *const *mut SiftVec,
    args: *const *mut SiftVec,
) {
    unsafe {
        scope_pg_call((), || {
            let mut weight = [0u32; VEC_LEN];
            let mut active: CSiftBatchSel = MaybeUninit::zeroed().assume_init();
            let add_rows = |rows: &CSiftBatchSel| {
                let inputs = [
                    core::ptr::from_ref(rows).cast::<c_void>(),
                    keys.cast(),
                    args.cast(),
                ];
                exec::host_operation(
                    exec::HostOperation::Group,
                    group.cast(),
                    5,
                    inputs.map(|input| input as usize as u64),
                )
            };
            let max_w = scan_weigh_rows(w, member.cast(), bs, weight.as_mut_ptr(), &mut active)?;
            let n_raw = active.n_raw;
            if active.n_active != 0 {
                active.all_active = active.n_active == n_raw;
                add_rows(&active)?;
                if max_w > 1 {
                    let gi = exec::host_operation(exec::HostOperation::Group, group.cast(), 4, [])?;
                    let spec_ptr = (gi[0] as usize as *mut sift_abi::PgNode).cast::<CSiftAggSpec>();
                    let takes_cells = !(gi[1] as usize as *mut sift_abi::PgNode).is_null();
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
                                    group.cast(),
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
                                    let _ = nodes::check_stack()?;
                                    active.all_active = active.n_active == n_raw;
                                    add_rows(&active)?;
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
            let _ = exec::host_operation(exec::HostOperation::Group, group.cast(), 7, [])?;
            Ok(())
        });
    }
}
