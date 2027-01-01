use crate::guard::opt_slice;
use crate::hooks::{group_filter_invalidate, sift_agg_group_takes_cells};
use crate::plan::abi::scope::CSiftScopeWeights;
use crate::plan::group::node::sift_agg_group_update;
use crate::plan::host::client::fd_get;
use crate::plan::host::fields::FD_SIFTAGGGROUP_SPEC;
use crate::plan::host::invoke;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{guc_snapshot, scope_pg_call};
use crate::plan::scope::scan::{scan_fold_scaled, scan_weigh_rows, weight_lookup_nonbyval};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_abi::acc::Acc;
use sift_abi::handles::{SiftAggGroup, SiftVec};
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_abi::vector::CSiftBatchSel;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::borrow::PgRef;
use sift_scope_plan::scan::{
    build_extra_sel, decrement_weights, fmix64, fold_agg_plan, scan_spec_scalable, scan_weight_mode,
    sorted_member_contains,
};
use sift_vec::VEC_LEN;
unsafe extern "C" {
    safe fn sift_ap_acc_combine(
        call: &CSiftAggCall,
        into: &mut Acc,
        from: &Acc,
        err: &mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
}
type SiftAggBatchFn = unsafe extern "C" fn(*mut c_void, *const CSiftBatchSel, *const *mut c_void, *const *mut c_void);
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
            let n = sp.calls.len();
            let aggs = &sp.calls[..n];
            let kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
            let is_f64: Vec<bool> = aggs.iter().map(|a| a.arg.typid == 700 || a.arg.typid == 701).collect();
            let exact = exact_float_guc()?;
            Ok(scan_spec_scalable(&kinds, &is_f64, exact))
        })
    }
}
pub unsafe fn sift_agg_scope_scale_acc(a: *const CSiftAggCall, acc: *mut Acc, mult: u32) -> bool {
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
            let combine = |into: &mut Acc, from: &Acc| call_host(|err| sift_ap_acc_combine(call, into, from, err));
            let mut res = Acc::default();
            let (mut step, mut m) = (*ac, mult);
            while m != 0 {
                if (m & 1) != 0 {
                    combine(&mut res, &step)?;
                }
                if m > 1 {
                    let dbl = step;
                    combine(&mut step, &dbl)?;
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
            let mut active: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
            let _ = scan_weigh_rows(w, member.cast(), bs, weight.as_mut_ptr(), &mut active)?;
            let n_raw = active.n_raw;
            while active.n_active != 0 {
                let _ = nodes::check_stack()?;
                active.all_active = active.n_active == n_raw;
                invoke::void_ptr_ptr_ptr_ptr(
                    emit_fn as *mut PgNode,
                    arg.cast(),
                    (&raw const active).cast_mut().cast(),
                    keys.cast_mut().cast(),
                    args.cast_mut().cast(),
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
            let mut active: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
            let add_rows = |rows: &CSiftBatchSel| {
                invoke::void_ptr_ptr_ptr_ptr(
                    sift_agg_group_update as *mut PgNode,
                    group.cast(),
                    core::ptr::from_ref(rows).cast_mut().cast(),
                    keys.cast_mut().cast(),
                    args.cast_mut().cast(),
                )
            };
            let max_w = scan_weigh_rows(w, member.cast(), bs, weight.as_mut_ptr(), &mut active)?;
            let n_raw = active.n_raw;
            if active.n_active != 0 {
                active.all_active = active.n_active == n_raw;
                add_rows(&active)?;
                if max_w > 1 {
                    let spec_ptr =
                        crate::pg::node_ptr(fd_get(group.cast(), FD_SIFTAGGGROUP_SPEC)).cast::<CSiftAggSpec>();
                    let takes_cells = invoke::bool_ptr(sift_agg_group_takes_cells as *mut PgNode, group.cast())? != 0;
                    if let Some(sp) = spec_ptr.as_ref() {
                        let aggs = &*sp.calls;
                        let kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
                        let is_f64: Vec<bool> = aggs.iter().map(|a| a.arg.typid == 700 || a.arg.typid == 701).collect();
                        let exact = exact_float_guc()?;
                        let (need_extra, can_scale) = fold_agg_plan(&kinds, &is_f64, exact, takes_cells);
                        if need_extra {
                            if can_scale {
                                let mut extra_bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
                                extra_bs.n_raw = n_raw;
                                let (na, last_row) = build_extra_sel(n_raw, &active.mask, &weight, &mut extra_bs.mask);
                                extra_bs.n_active = na;
                                extra_bs.all_active = na == n_raw;
                                scan_fold_scaled(
                                    PgRef::from_raw(group.cast()),
                                    &extra_bs,
                                    last_row,
                                    weight.as_ptr(),
                                    keys.cast(),
                                    args.cast(),
                                )?;
                            } else {
                                decrement_weights(n_raw, &mut weight, &mut active.mask, &mut active.n_active);
                                while active.n_active != 0 {
                                    let _ = nodes::check_stack()?;
                                    active.all_active = active.n_active == n_raw;
                                    add_rows(&active)?;
                                    decrement_weights(n_raw, &mut weight, &mut active.mask, &mut active.n_active);
                                }
                            }
                        }
                    }
                }
            }
            group_filter_invalidate(group.cast::<CSiftAggGroup>().as_mut());
            Ok(())
        });
    }
}
