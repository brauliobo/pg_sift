use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::group::driver::lifecycle::{group_finish_run, group_free_run, group_new_run, group_next_run};
use crate::plan::group::driver::{group_merge_acc_run, group_update_set_run};
use crate::plan::node::{rs_out, rs_void};
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};

use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_abi::vector::{CSiftAggSlot64, CSiftBatchSel, CSiftRadixShape, CSiftVec};
pub extern "C" fn sift_ca_shape_merge(
    sh: Option<PgRef<'_, CSiftRadixShape>>,
    _dst: Option<PgRef<'_, CSiftAggSlot64>>,
    dst_ext: Option<PgRef<'_, u8>>,
    _src: Option<PgRef<'_, CSiftAggSlot64>>,
    src_ext: Option<PgRef<'_, u8>>,
) {
    let Some(sh) = sh else { return };
    let (sh, dst_ext, src_ext) = (sh.as_ptr().cast_const(), dst_ext.as_ptr(), src_ext.as_ptr().cast_const());
    unsafe {
        rs_void(|| {
            let g = (&*sh).ctx as *mut CSiftAggGroup;
            let group = &*g;
            let spec = &*group.spec;
            let dst = opt_slice_mut::<Acc>(dst_ext.cast(), spec.calls.len());
            let src = opt_slice::<Acc>(src_ext.cast(), spec.calls.len());
            for (j, call) in spec.calls.iter().enumerate() {
                group_merge_acc_run(&mut *g, call, &mut dst[j], &src[j])?;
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
    rs_void(|| unsafe {
        {
            let spec = &*(*g).spec;
            group_update_set_run(
                &mut *g,
                -1,
                &*bs,
                opt_slice(keyvec.cast(), spec.keys.len()),
                opt_slice(argvec.cast(), spec.vectors()),
            )
        }
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_new(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
) -> *mut CSiftAggGroup {
    rs_out(|| unsafe {
        Ok(group_new_run(&*spec, McxtRef::from_raw(cx), PgRef::from_raw(desc.cast()), 0, true)?.as_ptr())
    })
}
pub unsafe extern "C" fn sift_agg_group_new_within(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    budget: u64,
) -> *mut CSiftAggGroup {
    rs_out(|| unsafe {
        Ok(group_new_run(&*spec, McxtRef::from_raw(cx), PgRef::from_raw(desc.cast()), budget, false)?.as_ptr())
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_finish(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_finish_run(&mut *g) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_next(g: *mut CSiftAggGroup, values: *mut usize, isnull: *mut bool) -> bool {
    rs_out(|| unsafe {
        let spec = &*(*g).spec;
        let n = spec.keys.len() + spec.calls.len();
        group_next_run(&mut *g, opt_slice_mut(values.cast(), n), opt_slice_mut(isnull, n))
    })
}
pub extern "C" fn group_tables_next(
    g: Option<PgRef<'_, CSiftAggGroup>>,
    values: Option<PgRef<'_, usize>>,
    isnull: Option<PgRef<'_, bool>>,
) -> bool {
    let Some(g) = g else { return false };
    rs_out(|| unsafe {
        let spec = &*(*g.as_ptr()).spec;
        let n = spec.keys.len() + spec.calls.len();
        crate::plan::group::driver::lifecycle::tables_next_inner(
            &mut *g.as_ptr(),
            opt_slice_mut(values.as_ptr().cast(), n),
            opt_slice_mut(isnull.as_ptr(), n),
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_free(g: *mut CSiftAggGroup) {
    rs_void(|| unsafe { group_free_run(g.as_mut().ok_or_else(|| SiftError::invariant("missing aggregate group"))?) });
}
