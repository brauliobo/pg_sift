use crate::hooks::GroupHashes;
use crate::pg::NodeOpt;
use crate::plan::group::driver::fold::fold_row_inner;
use crate::plan::group::driver::lifecycle::{
    group_finish_run, group_free_run, group_may_overflow_run, group_new_run, group_next_run,
};
use crate::plan::group::driver::{group_merge_acc_run, group_scan_sink_run, group_update_set_run};
use crate::plan::node::{rs_out, rs_void};
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_pg_base::pg::borrow::PgRef;

use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup, SiftAggDistPutFn};
use sift_pg_agg_abi::vector::{CSiftAggSlot64, CSiftBatchSel, CSiftRadixShape, CSiftVec};
pub unsafe extern "C" fn sift_ca_shape_merge(
    sh: *const CSiftRadixShape,
    _dst: *mut CSiftAggSlot64,
    dst_ext: *mut u8,
    _src: *const CSiftAggSlot64,
    src_ext: *const u8,
) {
    unsafe {
        rs_void(|| {
            let g = (&*sh).ctx as *mut CSiftAggGroup;
            let group = &*g;
            let spec = &*group.spec;
            for (j, call) in spec.calls.iter().enumerate() {
                group_merge_acc_run(g, call, dst_ext.cast::<Acc>().add(j), src_ext.cast::<Acc>().add(j))?;
            }
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_update(
    g: *mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    argvec: *const *const CSiftVec,
) {
    rs_void(|| unsafe { group_update_set_run(g, -1, bs, keyvec, argvec) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_new(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
) -> *mut CSiftAggGroup {
    let desc: *mut sift_abi::PgNode = desc.cast();
    rs_out(|| unsafe { group_new_run(spec, cx, PgRef::from_raw(desc), 0, true) })
}
pub unsafe extern "C" fn sift_agg_group_new_within(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    budget: u64,
) -> *mut CSiftAggGroup {
    let desc: *mut sift_abi::PgNode = desc.cast();
    rs_out(|| unsafe { group_new_run(spec, cx, PgRef::from_raw(desc), budget, false) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_finish(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_finish_run(g) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_next(g: *mut CSiftAggGroup, values: *mut usize, isnull: *mut bool) -> bool {
    rs_out(|| unsafe { group_next_run(g, values, isnull) })
}
pub unsafe extern "C" fn group_tables_next(g: *mut CSiftAggGroup, values: *mut usize, isnull: *mut bool) -> bool {
    rs_out(|| unsafe { crate::plan::group::driver::lifecycle::tables_next_inner(g, values.cast::<u64>(), isnull) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_free(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_free_run(g) });
}
pub unsafe fn fold_row(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut Acc,
    v: *const CSiftVec,
    v2: *const CSiftVec,
    r: u16,
) {
    rs_void(|| unsafe { fold_row_inner(g, a, acc, v, v2, r) });
}
pub unsafe fn group_grouped_slots(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    keyvec: *const *const CSiftVec,
) -> *const u64 {
    rs_out(|| unsafe {
        let spec = &*(*g).spec;
        let keys: &[*mut CSiftVec] = crate::guard::opt_slice(keyvec.cast(), spec.keys.len());
        Ok(match crate::plan::group::driver::batch::grouped_slots_inner(&mut *g, &mut *set, n, keys)? {
            GroupHashes::Inline => (*g).hash.as_ptr(),
            GroupHashes::Wide => (*g).wb.hash,
        })
    })
}
pub unsafe fn group_merge_acc(g: *mut CSiftAggGroup, a: *const CSiftAggCall, d: *mut Acc, s: *const Acc) {
    rs_void(|| unsafe { group_merge_acc_run(g, a, d, s) });
}
pub unsafe fn group_presize_set(g: *mut CSiftAggGroup, set: *mut CAggSet) {
    rs_void(|| unsafe { crate::plan::group::driver::batch::presize_set_inner(g, set) });
}
pub unsafe fn sift_agg_group_scan_sink(g: *mut CSiftAggGroup, put: SiftAggDistPutFn, arg: NodeOpt<'_>) {
    rs_void(|| unsafe { group_scan_sink_run(g, put, arg) });
}
pub unsafe fn sift_agg_group_may_overflow(g: *const CSiftAggGroup) -> bool {
    rs_out(|| unsafe { group_may_overflow_run(g) })
}
