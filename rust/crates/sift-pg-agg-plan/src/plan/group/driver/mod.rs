#[cfg(feature = "host-pg")]
pub mod batch;
#[cfg(feature = "host-pg")]
pub mod fold;
#[cfg(feature = "host-pg")]
pub mod lifecycle;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::{agg_gen_combine, agg_gen_unbound, sift_rs_group_ext_merge};
use crate::plan::group::driver::batch::update_slice_inner;
use crate::plan::group::driver::fold::fold_row_inner;
use crate::plan::group::genkeys::genkeys_slice_res;
use crate::plan::node::datum::CSiftBatchIter;
use crate::plan::node::{ca, direct, hbytes_put};
use core::ffi::{c_char, c_int};
use sift_abi::acc::{Acc, FoldErr};
use sift_abi::float::NanRule;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::group::{
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, agg_nan_op_index, classify_acc_op, is_ext_call, is_gen_kind,
    spec_count_only, wide_slice_cap,
};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftHugeBytes;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup, SiftAggDistPutFn};
use sift_pg_agg_abi::pwt_pg_leaves::c_try;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
pub use sift_pg_agg_exec::consts::SIFT_PACK_MAX_KEYS;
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
        let naggs = s.calls.len();
        let calls = &s.calls[..naggs];
        let pairs: Vec<(u32, i32)> = calls.iter().map(|c| (c.kind, c.fclause)).collect();
        spec_count_only(s.keys.count(), s.sets.count(), s.nbins, s.nfilters, &pairs)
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
pub unsafe fn group_group_hash(set: *const CAggSet, key: *const sift_abi::PgNode, klen: u32, nulls: u64) -> u64 {
    unsafe {
        let Some(st) = set.as_ref() else {
            return 0;
        };
        if st.wide {
            return hash1(crate::hooks::sift_aggk_hash_bytes(key.cast(), klen) ^ nulls);
        }
        if st.packed {
            let bytes = opt_slice(key.cast::<u8>(), 16);
            let u0 =
                u64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
            let u1 = u64::from_ne_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
            ]);
            return hash1(u0 ^ hash1(u1));
        }
        let bytes = opt_slice(key.cast::<u8>(), 8);
        let x = i64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
        hash1(x as u64)
    }
}
unsafe fn append_key_str(buf: &mut CSiftHugeBytes, bytes: &[u8]) -> Result<(), SiftError> {
    let len = bytes.len() as u32;
    let buf = core::ptr::from_mut(buf).cast();
    hbytes_put(buf, (&raw const len).cast(), 4)?;
    hbytes_put(buf, bytes.as_ptr().cast(), len)
}
pub unsafe fn group_update_set_run(
    g: *mut CSiftAggGroup,
    only: c_int,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    argvec: *const *const CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        let (grp, bsel) = (&*g, &*bs);
        if bsel.n_active == 0 {
            return Ok(());
        }
        if grp.gkeys.is_null() || bsel.n_active == 1 {
            return update_slice_inner(g, only, bs, keyvec.cast(), argvec.cast());
        }
        let cap = wide_slice_cap(grp.budget, grp.dist_budget, PG_MAX_ALLOC_SIZE as u64);
        let mut it =
            CSiftBatchIter { bs, i: 0, word: 0, bits: if bsel.has_sel || bsel.all_active { 0 } else { bsel.mask[0] } };
        let mut slice =
            CSiftBatchSel { mask: [0; 32], sel: [0; 2056], n_raw: 0, n_active: 0, all_active: false, has_sel: false };
        let gk = grp.gkeys.cast();
        while genkeys_slice_res(gk, bs, keyvec, cap, &mut it, &mut slice)? {
            update_slice_inner(g, only, &slice, keyvec.cast(), argvec.cast())?;
        }
        Ok(())
    }
}
pub unsafe fn group_merge_acc_run(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut Acc,
    s: *const Acc,
) -> Result<(), SiftError> {
    unsafe {
        let (call, dst_c, src_c) = (&*a, &mut *d, &*s);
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
            let idx = a.offset_from((&*(*g).spec).calls.as_ptr()) as i32;
            return c_try(|| agg_gen_combine((*g).r#gen.cast(), idx, d.cast(), s.cast()));
        }
        if is_ext_call(call.kind, call.arg.typid) {
            return sift_pg_base::host_result!(sift_rs_group_ext_merge(g.cast(), a.cast(), d, s));
        }
        let op = classify_acc_op(call.kind, call.arg.typid, call.arg.derive, exact_float());
        let nan = nan_rule(agg_nan_op_index(call.kind, call.arg.typid));
        dst_c.merge(op, nan, src_c).or_else(raise_fold_err)
    }
}
pub unsafe fn group_scan_sink_run(
    g: *mut CSiftAggGroup,
    put: SiftAggDistPutFn,
    arg: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let grp = &mut *g;
        grp.dist_put = Some(put);
        grp.dist_arg = arg.cast();
        for set in grp.sets_mut() {
            set.cmp_off = true;
        }
        grp.dist_budget = 0;
        ca::phase(0)?;
        if !(*g).r#gen.is_null() {
            c_try(|| agg_gen_unbound((*g).r#gen.cast()))?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_group_fold_row(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut Acc,
    v: *const CSiftVec,
    v2: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || fold_row_inner(g, a, acc, v, v2, r);
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_group_append_key_str(
    g: *mut CSiftAggGroup,
    p: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || append_key_str(&mut (*g).kbuf, opt_slice(p.cast(), len as usize));
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_group_update_set(
    g: *mut CSiftAggGroup,
    only: c_int,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || group_update_set_run(g, only, bs, keyvec.cast(), argvec.cast());
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_group_merge_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut Acc,
    s: *const Acc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || group_merge_acc_run(g, a, d, s);
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub fn exact_float() -> bool {
    sift_pg_agg_abi::core_misc::sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed)
}
pub fn nan_rule(op_idx: usize) -> NanRule {
    let next = &sift_pg_agg_abi::sys::root_nan_fold::sift_nan_next[op_idx & 3];
    NanRule(next.load(core::sync::atomic::Ordering::Relaxed))
}
