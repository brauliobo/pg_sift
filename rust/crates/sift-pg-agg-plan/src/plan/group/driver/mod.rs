#[cfg(feature = "host-pg")]
pub mod batch;
#[cfg(feature = "host-pg")]
pub mod fold;
#[cfg(feature = "host-pg")]
pub mod lifecycle;
use crate::guard::opt_slice_mut;
use crate::hooks::{agg_gen_combine, agg_gen_unbound, sift_rs_group_ext_merge};
use crate::pg::NodeOpt;
use crate::plan::fields::pg_safe_fns;
use crate::plan::group::driver::batch::update_slice_inner;

use crate::plan::group::genkeys::genkeys_slice_res;
use crate::plan::node::datum::CSiftBatchIter;
use crate::plan::node::{ca, direct};
use core::ffi::c_int;
use sift_abi::acc::{Acc, FoldErr};
use sift_abi::float::NanRule;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use sift_agg_vexpr::group::{
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, agg_nan_op_index, classify_acc_op, is_ext_call, is_gen_kind,
    spec_count_only, wide_slice_cap,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup, SiftAggDistPutFn};
use sift_pg_agg_abi::pwt_pg_leaves::c_try;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
pub use sift_pg_agg_exec::consts::SIFT_PACK_MAX_KEYS;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_simd::agg::hash1;
#[inline]
pub fn raise_fold_err(e: FoldErr) -> Result<(), SiftError> {
    match e {
        FoldErr::FloatOverflow => direct::overflow_error(false),
        FoldErr::WideOverflow => direct::overflow_error(true),
    }
}
pub unsafe extern "C" fn sift_agg_spec_count_only(spec: *const CSiftAggSpec) -> bool {
    unsafe {
        let Some(s) = spec.as_ref() else {
            return false;
        };
        let calls = &s.calls[..s.calls.len()];
        let mut stack = [(0u32, 0i32); 64];
        let mut heap;
        let pairs: &[(u32, i32)] = if calls.len() <= stack.len() {
            for (dst, c) in stack.iter_mut().zip(calls) {
                *dst = (c.kind, c.fclause);
            }
            &stack[..calls.len()]
        } else {
            heap = calls.iter().map(|c| (c.kind, c.fclause)).collect::<Vec<_>>();
            &mut heap
        };
        spec_count_only(s.keys.count(), s.sets.count(), s.nbins, s.nfilters, pairs)
    }
}
pub unsafe extern "C" fn sift_agg_group_add_rows(g: *mut CSiftAggGroup, n: u64) {
    unsafe {
        let Some(grp) = g.as_mut() else {
            return;
        };
        let (spec, set0) = (&*grp.spec, &mut *grp.set_ptr(0));
        let naggs = spec.calls.len();
        let plain = opt_slice_mut(set0.plain, naggs);
        for acc in plain {
            acc.n += n as i64;
        }
        if spec.constant_groups && n > 0 {
            set0.plain_row = true;
        }
    }
}
pg_safe_fns! {
    pub fn group_group_hash(st: &CAggSet, bytes: &[u8], nulls: u64) -> u64 => {
        if st.wide {
            return hash1(crate::hooks::sift_aggk_hash_bytes(bytes.as_ptr().cast(), bytes.len() as u32) ^ nulls);
        }
        let word = |i| u64::from_ne_bytes(core::array::from_fn(|j| bytes[i + j]));
        hash1(if st.packed { word(0) ^ hash1(word(8)) } else { word(0) })
    };
    pub fn group_update_set_run(
        g: &mut CSiftAggGroup,
        only: c_int,
        bs: &CSiftBatchSel,
        keyvec: &[Option<&CSiftVec>],
        argvec: &[Option<&CSiftVec>],
    ) -> Result<(), SiftError> => {
        let bsel = bs;
        if bsel.n_active == 0 {
            return Ok(());
        }
        if g.gkeys.is_null() || bsel.n_active == 1 {
            return update_slice_inner(g, only, bs, keyvec, argvec);
        }
        let cap = wide_slice_cap(g.budget, g.dist_budget, PG_MAX_ALLOC_SIZE as u64);
        let mut it =
            CSiftBatchIter { bs, i: 0, word: 0, bits: if bsel.has_sel || bsel.all_active { 0 } else { bsel.mask[0] } };
        let mut slice =
            CSiftBatchSel { mask: [0; 32], sel: [0; 2056], n_raw: 0, n_active: 0, all_active: false, has_sel: false };
        let gk = &*g.gkeys.cast();
        while genkeys_slice_res(gk, bs, keyvec, cap, &mut it, &mut slice)? {
            update_slice_inner(g, only, &slice, keyvec, argvec)?;
        }
        Ok(())
    };
    pub fn group_merge_acc_run(
        g: &mut CSiftAggGroup,
        call: &CSiftAggCall,
        dst_c: &mut Acc,
        src_c: &Acc,
    ) -> Result<(), SiftError> => {
        match call.kind {
            SAGG_COUNT | SAGG_COUNT_STAR => {
                dst_c.n += src_c.n;
                dst_c.aux += src_c.aux;
                return Ok(());
            }
            SAGG_COUNT_DISTINCT => {
                dst_c.v0 = dst_c.v0.wrapping_add(src_c.v0);
                dst_c.aux |= src_c.aux;
                return Ok(());
            }
            _ => {}
        }
        if is_gen_kind(call.kind) {
            let idx = (&*g.spec)
                .calls
                .iter()
                .position(|candidate| core::ptr::eq(candidate, call))
                .ok_or_else(|| SiftError::invariant("aggregate call does not belong to its group"))?
                as i32;
            return agg_gen_combine(&mut *(*g).r#gen.cast(), idx, dst_c, src_c);
        }
        if is_ext_call(call.kind, call.arg.typid) {
            return sift_pg_base::host_result!(sift_rs_group_ext_merge(
                &mut *core::ptr::from_mut(g).cast(),
                &*core::ptr::from_ref(call).cast(),
                dst_c,
                src_c
            ));
        }
        let op = classify_acc_op(call.kind, call.arg.typid, call.arg.derive, exact_float());
        let nan = nan_rule(agg_nan_op_index(call.kind, call.arg.typid));
        dst_c.merge(op, nan, src_c).or_else(raise_fold_err)
    };
    pub fn group_scan_sink_run(g: &mut CSiftAggGroup, put: SiftAggDistPutFn, arg: NodeOpt<'_>) -> Result<(), SiftError> => {
        let grp = &mut *g;
        grp.dist_put = Some(put);
        grp.dist_arg = arg.as_ptr().cast();
        for set in grp.sets_mut() {
            set.cmp_off = true;
        }
        g.dist_budget = 0;
        ca::phase(0)?;
        if !(*g).r#gen.is_null() {
            c_try(|| agg_gen_unbound(&mut *(*g).r#gen.cast()))?;
        }
        Ok(())
    };
}
pub fn exact_float() -> bool {
    sift_pg_agg_abi::core_misc::sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed)
}
pub fn nan_rule(op_idx: usize) -> NanRule {
    let next = &sift_pg_agg_abi::sys::root_nan_fold::sift_nan_next[op_idx & 3];
    NanRule(next.load(core::sync::atomic::Ordering::Relaxed))
}
