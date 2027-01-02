use super::{host_call, host_run, mut_raw, opt_raw, ref_raw, slice_raw};
use crate::f2::scope::unnest::run::abi::{CSiftAggCol, CSiftAggScanSrc, CSiftAggState};
use crate::shared::{CSiftAggExt, CSiftAggSpec, CSiftBatchSel, CSiftVec};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use leaf::primitives as primitive;
use sift_abi::{HostMemCtx, HostSlot, PgExprContext, PgList, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::leaf;
pub(crate) fn t_pg_date_in_range(base: &u8, lo: i64, hi: i64) -> bool {
    unsafe { leaf::primitives::AggDateInRange::new(ref_raw(base), lo, hi).query() }.flag0
}
pub(crate) fn t_pg_coll_deterministic(collid: u32) -> bool {
    unsafe { primitive::DeterministicCollation::new(collid).query().result }
}
pub(crate) fn t_pg_node_pred(a0: Option<&c_void>, b0: Option<&c_void>, kind: c_int) -> bool {
    let node = a0.map_or(ptr::null_mut(), |p| ref_raw(p));
    let b_p = b0.map_or(ptr::null_mut(), |p| ref_raw(p));
    unsafe {
        match kind {
            0 => primitive::NodesEqual::new(node, b_p).query().result,
            1 => primitive::QuietNode::new(node.cast()).query().result,
            2 => primitive::RaisingNode::new(node.cast()).query().result,
            3 => primitive::HasExecParam::new(node.cast()).query().result,
            4 => primitive::StandaloneNode::new(node.cast()).query().result,
            5 => primitive::CellExprAllowed::new(node.cast()).query().result,
            6 => primitive::ContainsSubplans::new(node.cast()).query().result,
            7 => primitive::ContainsVolatile::new(node.cast()).query().result,
            8 => primitive::DeterministicCollation::new(node as usize as u32).query().result,
            _ => primitive::ContainsVariable::new(node.cast()).query().result,
        }
    }
}
pub(crate) fn t_pg_same_scan_exprs(a0: Option<&c_void>, b0: Option<&c_void>) -> bool {
    unsafe {
        let x = leaf::custom_scan::LeafCExprMut::new(opt_raw(a0)).query();
        let y = leaf::custom_scan::LeafCExprMut::new(opt_raw(b0)).query();
        x.flag0 && y.flag0 && t_pg_node_pred(x.arg0.cast::<c_void>().as_ref(), y.arg0.cast::<c_void>().as_ref(), 0)
    }
}
fn t_same_lexpr(a: Option<&c_void>, b: Option<&c_void>) -> bool {
    t_pg_node_pred(a, None, 1)
        && (t_pg_node_pred(a, b, 0)
            || (t_pg_node_pred(a, None, 4) && t_pg_node_pred(b, None, 4) && t_pg_same_scan_exprs(a, b)))
}
fn t_same_lookup(ast: &CSiftAggState, a_id: c_int, b_id: c_int) -> bool {
    unsafe {
        let ast_p: *mut c_void = ref_raw(ast);
        let la = leaf::custom_scan::ListNth::new(1, a_id, ast_p.cast()).query();
        let ra = leaf::custom_scan::ListNth::new(1, b_id, ast_p.cast()).query();
        if !la.flag0 || !ra.flag0 || la.oid0 != ra.oid0 || !la.flag1 || !ra.flag1 || la.oid1 == 0 || la.oid1 != ra.oid1
        {
            return false;
        }
        if !(t_same_lexpr(la.arg0.as_ref(), ra.arg0.as_ref())
            && t_same_lexpr(la.arg1.cast::<c_void>().as_ref(), ra.arg1.cast::<c_void>().as_ref()))
        {
            return false;
        }
        if la.oid2 != 0 || ra.oid2 != 0 {
            if la.oid2 != ra.oid2 || la.oid3 != ra.oid3 {
                return false;
            }
            if !(t_same_lexpr(la.arg2.cast::<c_void>().as_ref(), ra.arg2.cast::<c_void>().as_ref())
                && t_same_lexpr(la.arg3.cast::<c_void>().as_ref(), ra.arg3.cast::<c_void>().as_ref())
                && t_same_lexpr(la.arg4.cast::<c_void>().as_ref(), ra.arg4.cast::<c_void>().as_ref()))
            {
                return false;
            }
            if !la.arg5.is_null() || !ra.arg5.is_null() {
                return t_pg_node_pred(la.arg5.cast::<c_void>().as_ref(), ra.arg5.cast::<c_void>().as_ref(), 0);
            }
        }
        true
    }
}
pub(crate) fn t_pg_same_expr(ast: &CSiftAggState, a0: Option<&c_void>, b0: Option<&c_void>) -> bool {
    unsafe {
        let x = leaf::custom_scan::LeafCExprMut { index0: 1, arg0: opt_raw(a0), ..Default::default() }.query();
        let y = leaf::custom_scan::LeafCExprMut { index0: 1, arg0: opt_raw(b0), ..Default::default() }.query();
        if x.flag1 || y.flag1 || !t_pg_node_pred(x.arg0.cast::<c_void>().as_ref(), y.arg0.cast::<c_void>().as_ref(), 0)
        {
            return false;
        }
        let ix = sift_pg_base::pg::ast::list_iter_int(x.arg1.cast());
        let iy = sift_pg_base::pg::ast::list_iter_int(y.arg1.cast());
        if ix.len() != iy.len() {
            return false;
        }
        for (pa, pb) in ix.zip(iy) {
            if !t_same_lookup(ast, pa, pb) {
                return false;
            }
        }
        true
    }
}
pub(crate) fn t_pg_same_resid<T>(
    ast: &CSiftAggState,
    bx: &CSiftAggExt,
    l: Option<&PgList>,
    r: Option<&PgList>,
    sc_cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, *const CSiftAggCol) -> bool,
    arg: &mut T,
) -> bool {
    let l_p: *mut c_void = opt_raw(l);
    let r_p: *mut c_void = opt_raw(r);
    let bx_p: *mut c_void = ref_raw(bx);
    unsafe {
        let ax = (*ast.spec).ext;
        let m = leaf::custom_scan::LeafCExprMut {
            index0: 2,
            arg0: l_p.cast(),
            arg1: ax.cast(),
            arg2: bx_p.cast(),
            arg3: core::ptr::with_exposed_provenance_mut(sc_cb as usize),
            arg4: mut_raw(arg),
            ..Default::default()
        }
        .query();
        if !m.flag0 {
            return false;
        }
        let cr = leaf::custom_scan::LeafCExprMut {
            index0: 3,
            arg0: r_p.cast(),
            arg1: ptr::null_mut(),
            arg2: bx_p.cast(),
            ..Default::default()
        }
        .query();
        let m_ref = m.arg0.cast::<c_void>().as_ref();
        let cr_ref = cr.arg0.cast::<c_void>().as_ref();
        if !(t_pg_node_pred(m_ref, None, 6) || t_pg_node_pred(cr_ref, None, 6)) {
            return t_pg_node_pred(m_ref, cr_ref, 0);
        }
        t_pg_node_pred(m_ref, None, 5) && t_pg_node_pred(cr_ref, None, 5) && t_pg_same_expr(ast, m_ref, cr_ref)
    }
}
pub(crate) fn t_pg_arm_unwrap(
    node: &sift_abi::PgNode,
    ast_out: &mut *mut CSiftAggState,
    sub_tl_out: &mut *mut c_void,
    node_tl_out: &mut *mut c_void,
    is_unnest_out: &mut bool,
) -> bool {
    *sub_tl_out = ptr::null_mut();
    let a = unsafe { leaf::custom_scan::Strcmp::new(node.as_ptr().cast()).query() };
    if !a.flag0 {
        return false;
    }
    *ast_out = a.arg0.cast();
    *sub_tl_out = a.arg1.cast();
    *node_tl_out = a.arg2.cast();
    *is_unnest_out = a.flag1;
    true
}
pub(crate) fn t_pg_tle_expr(tl: *const c_void, att: c_int) -> *const c_void {
    unsafe { leaf::primitives::GetTleByResno { index0: att, flag0: true, arg0: tl as *mut _ }.query() }.arg0.cast()
}
pub(crate) fn t_pg_unique_id(
    sr: &CSiftAggScanSrc,
    attno: c_int,
    typid: u32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let att = if !sr.index.is_null() {
            leaf::primitives::RdIndex::new(attno, sr.index.cast()).query().index1
        } else {
            attno
        };
        if att <= 0 {
            *ok_out = false;
            return Ok(());
        }
        let rm = host_call!(leaf::primitives::RelationGetDescr::new(sr.heap.cast()))?;
        let tc = host_call!(leaf::primitives::LookupTypeCache::new(5, typid))?;
        let uq = host_call!(leaf::custom_scan::AggUniqueColumn::new(rm.oid0, tc.oid0, att))?;
        *ok_out = uq.flag0;
    }
    Ok(())
}
pub(crate) fn t_pg_node_natts(ps: &sift_pg_sys::pg::PlanState, td_out: Option<&mut *mut c_void>) -> c_int {
    let a = unsafe { leaf::custom_scan::ExecGetResultType::new(ref_raw(ps)).query() };
    if let Some(td) = td_out {
        *td = a.arg0.cast();
    }
    a.index1
}
pub(crate) fn t_pg_ast_meta(
    ast: &CSiftAggState,
    qcx_out: Option<&mut *mut c_void>,
    started_out: Option<&mut bool>,
    in_keys_max_out: Option<&mut c_int>,
) -> *mut sift_abi::HostSnap {
    let a = unsafe { leaf::custom_scan::Css::new(ref_raw(ast)).query() };
    if let Some(qcx) = qcx_out {
        *qcx = a.arg1.cast();
    }
    if let Some(started) = started_out {
        *started = a.flag0;
    }
    if let Some(max_out) = in_keys_max_out
        && ast.nsources > 0
    {
        *max_out = a.index0;
    }
    a.arg0.cast()
}
pub(crate) fn t_pg_detoast_str(d: usize, ptr_out: &mut *const c_char, len_out: &mut u32) -> Result<(), SiftError> {
    let a = unsafe { host_call!(leaf::primitives::PgDetoastDatumPacked::new(3, d as u64)) }?;
    *ptr_out = a.arg0.cast();
    *len_out = a.oid0;
    Ok(())
}
pub(crate) fn t_pg_fold_direct_inputs(inputs: Option<&PgList>, nout: c_int) -> Result<*mut PgList, SiftError> {
    Ok(unsafe { host_call!(leaf::custom_scan::TwoFoldDirectInputs::new(nout, opt_raw(inputs))) }?.arg0)
}
pub(crate) fn t_pg_fold_new(
    spec: &CSiftAggSpec,
    inputs: Option<&PgList>,
    fcx: &PgExprContext,
    pcx: Option<&HostMemCtx>,
    desc: Option<&PgTupleDesc>,
) -> Result<*mut c_void, SiftError> {
    Ok(unsafe {
        host_call!(leaf::custom_scan::TwoFoldNew::new(
            ref_raw(spec),
            opt_raw(inputs),
            fcx.as_ptr().cast(),
            opt_raw(pcx),
            opt_raw(desc),
        ))
    }?
    .arg0)
}
pub(crate) fn new_probe(desc: &PgTupleDesc) -> Result<*mut HostSlot, SiftError> {
    unsafe {
        let slot = host_call!(leaf::custom_scan::MakeSingleTupleTableSlot::new(desc.as_ptr()))?;
        Ok(host_call!(leaf::custom_scan::ExecStoreAllNullTuple::new(slot.arg0.cast()))?.arg0)
    }
}
pub(crate) fn t_pg_spine_rescan(spine: &mut c_void) -> Result<(), SiftError> {
    unsafe { host_run!(leaf::custom_scan::ExecReScan::new(mut_raw(spine))) }
}
pub(crate) fn t_pg_genkeys_new(
    cx: &HostMemCtx,
    spec: &CSiftAggSpec,
) -> Result<*mut sift_abi::handles::SiftAggGenKeys, SiftError> {
    Ok(unsafe { host_call!(leaf::custom_scan::AggGenkeysNew::new(cx.as_ptr(), ref_raw(spec))) }?.arg0.cast())
}
pub(crate) fn t_pg_genkeys_intern(
    codes: &mut sift_abi::handles::SiftAggGenKeys,
    k: c_int,
    d: usize,
) -> Result<i64, SiftError> {
    Ok(unsafe { host_call!(leaf::custom_scan::AggGenkeysIntern::new(k, d as u64, codes.as_ptr())) }?.number0)
}
pub(crate) fn t_pg_genkeys_slice_apply(
    codes: &mut c_void,
    rem: u64,
    bs: &CSiftBatchSel,
    keys: &[*mut CSiftVec],
    keys_out: &mut *const *mut CSiftVec,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    #[repr(C, align(64))]
    struct GenKeysBdBuf([u64; 600]);
    let mut it_buf = [0u64; 32];
    let mut bd_buf = GenKeysBdBuf([0u64; 600]);
    let a = unsafe {
        host_call!(leaf::custom_scan::BatchIterInit::new(
            rem,
            mut_raw(codes),
            ref_raw(bs),
            slice_raw(keys),
            it_buf.as_mut_ptr().cast(),
            bd_buf.0.as_mut_ptr().cast(),
        ))
    }?;
    *ok_out = a.flag0;
    if a.flag0 {
        *keys_out = a.arg0.cast();
    }
    Ok(())
}
pub(crate) fn t_pg_star_open_route(ast: &mut CSiftAggState, prefer_lazy: bool) -> Result<bool, SiftError> {
    Ok(unsafe { host_call!(leaf::custom_scan::AggStarOpen::new(mut_raw(ast), prefer_lazy)) }?.flag0)
}
