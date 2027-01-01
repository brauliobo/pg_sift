use crate::guard::opt_slice;
#[cfg(feature = "testing")]
use crate::guard::opt_slice_mut;
use crate::hooks::{group_filter_invalidate, sift_agg_group_takes_cells, sift_agg_group_update_cells};
use crate::plan::abi::scope::CSiftScopeWeights;
use crate::plan::group::driver::group_update_set_run;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{guc_snapshot, scope_pg_call};
use crate::plan::scope::scan::{MemberWeights, WeightTable, scaled_cells};
use core::ffi::c_void;
use sift_abi::acc::Acc;
use sift_abi::handles::{SiftAggGroup, SiftVec};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::abi::win_topn::ScanEmit;
use sift_pg_agg_exec::views::{SelView, VecView};
use sift_pg_base::guard::call_host;
use sift_pg_base::zero::FromZeros;
use sift_scope_plan::scan::{
    ScanWeightMode, build_extra_sel, decrement_weights, fold_agg_plan, scan_weight_mode, sorted_member_contains,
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
#[inline]
pub fn exact_float_guc() -> Result<bool, SiftError> {
    Ok((guc_snapshot()?.0 & 16) != 0)
}
fn mode(call: &CSiftAggCall, exact: bool) -> ScanWeightMode {
    scan_weight_mode(call.kind, matches!(call.arg.typid, 700 | 701), exact)
}
pub fn sift_agg_scope_spec_scalable(spec: &CSiftAggSpec, exact: bool) -> bool {
    spec.calls.iter().all(|call| mode(call, exact) != ScanWeightMode::Loop)
}
pub unsafe fn sift_agg_scope_scale_acc(call: &CSiftAggCall, ac: &mut Acc, mult: u32) -> bool {
    unsafe {
        scope_pg_call(false, || {
            if mult <= 1 {
                return Ok(true);
            }
            match mode(call, exact_float_guc()?) {
                ScanWeightMode::Idempotent => return Ok(true),
                ScanWeightMode::Loop => return Ok(false),
                ScanWeightMode::Scalable => {}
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
pub unsafe fn sift_agg_scope_weight_i64(wt: &CSiftScopeWeights, key: i64) -> u32 {
    unsafe {
        scope_pg_call(0, || {
            if !wt.sorted.is_null() {
                let sl = opt_slice(wt.sorted, wt.nsorted as usize);
                return Ok(u32::from(sorted_member_contains(sl, key)));
            }
            let val: u64 = match wt.col.typid {
                21 => (key as i16) as i64 as u64,        // INT2OID
                23 | 1082 => (key as i32) as i64 as u64, // INT4OID | DATEOID
                _ => key as u64,
            };
            WeightTable::borrow(wt).lookup(val)
        })
    }
}
struct WeightedRows {
    weight: [u32; VEC_LEN],
    active: CSiftBatchSel,
    max: u32,
}
impl WeightedRows {
    fn new(w: MemberWeights<'_>, bs: SelView<'_>) -> Result<Self, SiftError> {
        let mut weight = [0; VEC_LEN];
        let mut active = CSiftBatchSel::new_zeroed();
        let max = w.scan_weigh_rows(bs, &mut weight, &mut active)?;
        active.all_active = active.n_active == active.n_raw;
        Ok(Self { weight, active, max })
    }
    fn advance(&mut self) {
        let bs = &mut self.active;
        decrement_weights(bs.n_raw, &mut self.weight, &mut bs.mask, &mut bs.n_active);
        bs.all_active = bs.n_active == bs.n_raw;
    }
    fn replay(&mut self, mut emit: impl FnMut(&CSiftBatchSel) -> Result<(), SiftError>) -> Result<(), SiftError> {
        while self.active.n_active != 0 {
            nodes::check_stack()?;
            emit(&self.active)?;
            self.advance();
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_scope_emit(
    w: *const CSiftScopeWeights,
    member: *const SiftVec,
    bs: *const CSiftBatchSel,
    keys: *const *mut SiftVec,
    args: *const *mut SiftVec,
    emit: Option<ScanEmit>,
    arg: *mut c_void,
) {
    unsafe {
        scope_pg_call((), || {
            let Some(emit_fn) = emit else {
                return Ok(());
            };
            let bs = SelView::new(&*bs);
            let member = VecView::with_len(&*member.cast(), bs.n_raw());
            let mut rows = WeightedRows::new(MemberWeights::bind(&*w, member), bs)?;
            rows.replay(|active| sift_pg_base::pg::pg_try_call(|| emit_fn(arg, active, keys.cast(), args.cast())))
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
            let group = group.cast::<CSiftAggGroup>();
            let bs = SelView::new(&*bs);
            let member = VecView::with_len(&*member.cast(), bs.n_raw());
            let mut rows = WeightedRows::new(MemberWeights::bind(&*w, member), bs)?;
            let add_rows = |batch: &CSiftBatchSel| {
                let spec = &*(*group).spec;
                group_update_set_run(
                    &mut *group,
                    -1,
                    batch,
                    crate::guard::opt_slice(keys.cast(), spec.keys.len()),
                    crate::guard::opt_slice(args.cast(), spec.vectors()),
                )
            };
            if rows.active.n_active != 0 {
                add_rows(&rows.active)?;
            }
            if rows.max > 1 {
                let spec = &*(*group).spec;
                let exact = exact_float_guc()?;
                let modes = spec.calls.iter().map(|call| mode(call, exact));
                match fold_agg_plan(modes, sift_agg_group_takes_cells(group)) {
                    ScanWeightMode::Idempotent => {}
                    ScanWeightMode::Loop => {
                        rows.advance();
                        rows.replay(add_rows)?;
                    }
                    ScanWeightMode::Scalable => {
                        let mut extra = CSiftBatchSel::new_zeroed();
                        extra.n_raw = rows.active.n_raw;
                        let (n, last) = build_extra_sel(extra.n_raw, &rows.active.mask, &rows.weight, &mut extra.mask);
                        extra.n_active = n;
                        extra.all_active = n == extra.n_raw;
                        let argument = |j| (*args.add(j)).cast::<CSiftVec>().as_ref();
                        let cells = scaled_cells(spec, &extra, last, &rows.weight, argument, exact)?;
                        sift_pg_base::pg::pg_try_call(|| {
                            sift_agg_group_update_cells(group, &extra, keys.cast(), args.cast(), cells.as_ptr())
                        })?;
                    }
                }
            }
            group_filter_invalidate(group.as_mut());
            Ok(())
        });
    }
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_scope_fold(
    w: *const CSiftScopeWeights,
    member: *const SiftVec,
    spec: *const CSiftAggSpec,
    bs: *const CSiftBatchSel,
    args: *const *mut SiftVec,
    frozen: bool,
    out: *mut Acc,
) -> bool {
    unsafe {
        use crate::plan::group::driver::lifecycle::{group_finish_run, group_free_run, group_new_run};
        use sift_pg_base::pg::{McxtOps, McxtRef};
        let cx = sift_pg_base::pg::externs::CurrentMemoryContext;
        let g = match group_new_run(&*spec, McxtRef::from_raw(cx), None, 0, true) {
            Ok(g) => &mut *g.as_ptr(),
            Err(_) => return false,
        };
        g.frozen = frozen;
        g.filter_cached = true;
        sift_agg_scope_fold(w, member, core::ptr::from_mut(g).cast(), bs, core::ptr::null(), args);
        let cleared = !g.filter_cached;
        let finished = group_finish_run(g).is_ok();
        if finished {
            let naggs = (&(*spec).calls).len();
            let plain = (*g.set_ptr(0)).plain;
            opt_slice_mut(out, naggs).copy_from_slice(opt_slice(plain, naggs));
        }
        group_free_run(g).is_ok() && finished && cleared
    }
}
