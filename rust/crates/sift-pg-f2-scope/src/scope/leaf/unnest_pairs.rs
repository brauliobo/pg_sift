use crate::f2::scope::unnest::run::abi::{CSiftAggCol, CSiftAggScanSrc, CSiftAggState};
use crate::host::{pg_list_len, pg_list_nth_int};
use crate::shared::{CSiftAggExt, CSiftAggSpec, CSiftBatchSel, CSiftVec};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use leaf::primitives as primitive;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
#[inline]
pub(crate) unsafe fn t_pg_date_in_range(base: *const u8, lo: i64, hi: i64) -> bool {
    unsafe {
        let a = leaf::primitives::AggDateInRange::new(base.cast_mut().cast(), lo, hi).query();
        a.flag0
    }
}
pub(crate) unsafe fn t_pg_node_pred(a0: *const c_void, b0: *const c_void, kind: c_int) -> bool {
    let node = a0.cast_mut();
    unsafe {
        match kind {
            0 => {
                primitive::NodesEqual::new(node, b0.cast_mut())
                    .query()
                    .result
            }
            1 => primitive::QuietNode::new(node.cast()).query().result,
            2 => primitive::RaisingNode::new(node.cast()).query().result,
            3 => primitive::HasExecParam::new(node.cast()).query().result,
            4 => primitive::StandaloneNode::new(node.cast()).query().result,
            5 => primitive::CellExprAllowed::new(node.cast()).query().result,
            6 => primitive::ContainsSubplans::new(node.cast()).query().result,
            7 => primitive::ContainsVolatile::new(node.cast()).query().result,
            8 => {
                primitive::DeterministicCollation::new(a0 as usize as u32)
                    .query()
                    .result
            }
            _ => primitive::ContainsVariable::new(node.cast()).query().result,
        }
    }
}
#[inline]
pub(crate) unsafe fn t_pg_same_scan_exprs(a0: *mut c_void, b0: *mut c_void) -> bool {
    unsafe {
        let x = leaf::custom_scan::LeafCExprMut::new(a0.cast()).query();
        let y = leaf::custom_scan::LeafCExprMut::new(b0.cast()).query();
        if !x.flag0 || !y.flag0 {
            return false;
        }
        t_pg_node_pred(x.arg0.cast(), y.arg0.cast(), 0)
    }
}
sift_pg_base::pg_plain_fns! {
    t_same_lexpr(a: *mut c_void, b: *mut c_void) -> bool => t_pg_node_pred(a, ptr::null(), 1) && (t_pg_node_pred(a, b, 0) || (t_pg_node_pred(a, ptr::null(), 4) && t_pg_node_pred(b, ptr::null(), 4) && t_pg_same_scan_exprs(a, b)));
}
unsafe fn t_same_lookup(ast: *const CSiftAggState, a_id: c_int, b_id: c_int) -> bool {
    let la = unsafe { leaf::custom_scan::ListNth::new(1, a_id, ast.cast_mut().cast()).query() };
    let ra = unsafe { leaf::custom_scan::ListNth::new(1, b_id, ast.cast_mut().cast()).query() };
    if !la.flag0
        || !ra.flag0
        || la.oid0 != ra.oid0
        || !la.flag1
        || !ra.flag1
        || la.oid1 == 0
        || la.oid1 != ra.oid1
    {
        return false;
    }
    if !unsafe { t_same_lexpr(la.arg0, ra.arg0) && t_same_lexpr(la.arg1.cast(), ra.arg1.cast()) } {
        return false;
    }
    if la.oid2 != 0 || ra.oid2 != 0 {
        if la.oid2 != ra.oid2 || la.oid3 != ra.oid3 {
            return false;
        }
        if !unsafe {
            t_same_lexpr(la.arg2.cast(), ra.arg2.cast())
                && t_same_lexpr(la.arg3.cast(), ra.arg3.cast())
                && t_same_lexpr(la.arg4.cast(), ra.arg4.cast())
        } {
            return false;
        }
        if !la.arg5.is_null() || !ra.arg5.is_null() {
            return unsafe { t_pg_node_pred(la.arg5.cast(), ra.arg5.cast(), 0) };
        }
    }
    true
}
pub(crate) unsafe fn t_pg_same_expr(
    ast: *const CSiftAggState,
    a0: *mut c_void,
    b0: *mut c_void,
) -> bool {
    unsafe {
        let x = leaf::custom_scan::LeafCExprMut {
            index0: 1,
            arg0: a0.cast(),
            ..Default::default()
        }
        .query();
        let y = leaf::custom_scan::LeafCExprMut {
            index0: 1,
            arg0: b0.cast(),
            ..Default::default()
        }
        .query();
        if x.flag1 || y.flag1 || !t_pg_node_pred(x.arg0.cast(), y.arg0.cast(), 0) {
            return false;
        }
        let nx = pg_list_len(x.arg1.cast());
        let ny = pg_list_len(y.arg1.cast());
        if nx != ny {
            return false;
        }
        for i in 0..nx {
            let pa = pg_list_nth_int(x.arg1.cast(), i);
            let pb = pg_list_nth_int(y.arg1.cast(), i);
            if !t_same_lookup(ast, pa, pb) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn t_pg_same_resid(
    ast: *const CSiftAggState,
    bx: *const CSiftAggExt,
    l: *mut sift_abi::PgList,
    r: *mut sift_abi::PgList,
    sc_cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, *const CSiftAggCol) -> bool,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let ax = (*(*ast).spec).ext;
        let m = leaf::custom_scan::LeafCExprMut {
            index0: 2,
            arg0: l.cast(),
            arg1: ax.cast(),
            arg2: bx.cast_mut().cast(),
            arg3: core::ptr::with_exposed_provenance_mut(sc_cb as usize),
            arg4: arg,
            ..Default::default()
        }
        .query();
        if !m.flag0 {
            return false;
        }
        let cr = leaf::custom_scan::LeafCExprMut {
            index0: 3,
            arg0: r.cast(),
            arg1: ptr::null_mut(),
            arg2: bx.cast_mut().cast(),
            ..Default::default()
        }
        .query();
        if !(t_pg_node_pred(m.arg0.cast(), ptr::null(), 6)
            || t_pg_node_pred(cr.arg0.cast(), ptr::null(), 6))
        {
            return t_pg_node_pred(m.arg0.cast(), cr.arg0.cast(), 0);
        }
        t_pg_node_pred(m.arg0.cast(), ptr::null(), 5)
            && t_pg_node_pred(cr.arg0.cast(), ptr::null(), 5)
            && t_pg_same_expr(ast, m.arg0.cast(), cr.arg0.cast())
    }
}
#[inline]
pub(crate) unsafe fn t_pg_arm_unwrap(
    node: *mut sift_abi::PgNode,
    ast_out: &mut *mut CSiftAggState,
    sub_tl_out: &mut *mut c_void,
    node_tl_out: &mut *mut c_void,
    is_unnest_out: &mut bool,
) -> bool {
    unsafe {
        *sub_tl_out = ptr::null_mut();
        let a = leaf::custom_scan::Strcmp::new(node.cast()).query();
        if !a.flag0 {
            return false;
        }
        *ast_out = a.arg0.cast();
        *sub_tl_out = a.arg1.cast();
        *node_tl_out = a.arg2.cast();
        *is_unnest_out = a.flag1;
        true
    }
}
#[inline]
pub(crate) unsafe fn t_pg_tle_expr(tl: *const c_void, att: c_int) -> *const c_void {
    {
        let a = unsafe {
            leaf::primitives::GetTleByResno {
                index0: att,
                flag0: true,
                arg0: tl.cast_mut().cast(),
            }
            .query()
        };
        a.arg0.cast()
    }
}
pub(crate) unsafe fn t_pg_unique_id(
    sr: &CSiftAggScanSrc,
    attno: c_int,
    typid: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let att = if !sr.index.is_null() {
            let mut ik = leaf::primitives::RdIndex::new(attno, sr.index.cast());
            unsafe { ik.call(err) };
            ik.index1
        } else {
            attno
        };
        if att <= 0 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let (st, rm) =
            unsafe { leaf::primitives::RelationGetDescr::new(sr.heap.cast()).with_status(err) };
        sift_pg_base::try_status!(st);
        let (st, tc) = unsafe { leaf::primitives::LookupTypeCache::new(5, typid).with_status(err) };
        sift_pg_base::try_status!(st);
        let (st, uq) = unsafe {
            leaf::custom_scan::AggUniqueColumn::new(rm.oid0, tc.oid0, att).with_status(err)
        };
        if st == SiftStatus::Ok {
            *ok_out = uq.flag0;
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn t_pg_node_natts(
    ps: *mut sift_abi::handles::PlanState,
    td_out: *mut *mut c_void,
) -> c_int {
    unsafe {
        let a = leaf::custom_scan::ExecGetResultType::new(ps.cast()).query();
        sift_pg_base::guard::write_opt(td_out, a.arg0.cast());
        a.index1
    }
}
pub(crate) unsafe fn t_pg_ast_meta(
    ast: *const CSiftAggState,
    qcx_out: *mut *mut c_void,
    started_out: *mut bool,
    in_keys_max_out: *mut c_int,
) -> *mut sift_abi::HostSnap {
    let a = unsafe { leaf::custom_scan::Css::new(ast.cast_mut().cast()).query() };
    unsafe {
        sift_pg_base::guard::write_opt(qcx_out, a.arg1.cast());
        sift_pg_base::guard::write_opt(started_out, a.flag0);
        if !in_keys_max_out.is_null() && (*ast).nsources > 0 {
            *in_keys_max_out = a.index0;
        }
    }
    a.arg0.cast()
}
#[inline]
pub(crate) unsafe fn t_pg_detoast_str(
    d: usize,
    ptr_out: &mut *const c_char,
    len_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::primitives::PgDetoastDatumPacked::new(3, d as u64);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *ptr_out = a.arg0.cast();
                *len_out = a.oid0;
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn t_pg_fold_direct_inputs(
    inputs: *mut c_void,
    nout: c_int,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a = leaf::custom_scan::TwoFoldDirectInputs::new(nout, inputs.cast());
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out = a.arg0.cast();
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn t_pg_fold_new(
    spec: *const CSiftAggSpec,
    inputs: *mut c_void,
    fcx: *mut c_void,
    pcx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a = leaf::custom_scan::TwoFoldNew::new(
                spec.cast_mut().cast(),
                inputs.cast(),
                fcx.cast(),
                pcx.cast(),
                desc,
            );
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out = a.arg0;
            }
            st
        })
    }
}
pub(crate) unsafe fn t_pg_slot_ops(
    ad: *mut c_void,
    s: *mut c_void,
    op: c_int,
    mk_out: &mut *mut c_void,
    vals_out: *mut *mut usize,
    nulls_out: *mut *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        if op == 3 {
            let mut mk = leaf::custom_scan::MakeSingleTupleTableSlot::new(ad.cast());
            crate::try_status!(unsafe { mk.call(err) });
            let mut an = leaf::custom_scan::ExecStoreAllNullTuple::new(mk.arg0.cast());
            let st = unsafe { an.call(err) };
            if st == SiftStatus::Ok {
                *mk_out = an.arg0.cast();
            }
            return st;
        }
        unsafe {
            match op {
                0 => {
                    leaf::custom_scan::ExecClearTuple::new(s.cast()).query();
                }
                1 => {
                    leaf::custom_scan::ExecStoreVirtualTuple::new(s.cast()).query();
                }
                2 if !s.is_null() => {
                    leaf::custom_scan::ExecDropSingleTupleTableSlot::new(s.cast()).query();
                }
                _ => {}
            }
        }
        if !vals_out.is_null() || !nulls_out.is_null() {
            let sl = unsafe { leaf::custom_scan::TtsValues::new(21, s.cast()).query() };
            unsafe {
                if !vals_out.is_null() {
                    *vals_out = sl.arg0.cast();
                }
                if !nulls_out.is_null() {
                    *nulls_out = sl.arg1.cast();
                }
            }
        }
        SiftStatus::Ok
    })
}
#[inline]
pub(crate) unsafe fn t_pg_spine_rescan(spine: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a = leaf::custom_scan::ExecReScan::new(spine.cast());
            a.call(err)
        })
    }
}
#[inline]
pub(crate) unsafe fn t_pg_genkeys_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggGenkeysNew::new(cx.cast(), spec.cast_mut().cast());
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out = a.arg0.cast();
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn t_pg_genkeys_intern(
    codes: *mut c_void,
    k: c_int,
    d: usize,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggGenkeysIntern::new(k, d as u64, codes.cast());
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out = a.number0;
            }
            st
        })
    }
}
pub(crate) unsafe fn t_pg_genkeys_slice_apply(
    codes: *mut c_void,
    rem: u64,
    bs: *const CSiftBatchSel,
    keys: *const *mut CSiftVec,
    keys_out: &mut *const *mut CSiftVec,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        #[repr(C, align(64))]
        struct GenKeysBdBuf([u64; 600]);
        let mut it_buf = [0u64; 32];
        let mut bd_buf = GenKeysBdBuf([0u64; 600]);
        let mut a = leaf::custom_scan::BatchIterInit::new(
            rem,
            codes,
            bs.cast_mut().cast(),
            keys.cast_mut().cast(),
            it_buf.as_mut_ptr().cast(),
            bd_buf.0.as_mut_ptr().cast(),
        );
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            *ok_out = a.flag0;
            if a.flag0 {
                *keys_out = a.arg0.cast();
            }
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn t_pg_star_open_route(
    ast: *mut CSiftAggState,
    prefer_lazy: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a = leaf::custom_scan::AggStarOpen::new(ast.cast(), prefer_lazy);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *ok_out = a.flag0;
            }
            st
        })
    }
}
pub(crate) unsafe fn t_pg_explain(arms: i32, batches: u64, es: *mut sift_abi::PgExplainState) {
    unsafe {
        if arms > 0 {
            let _a = leaf::custom_scan::ExplainPropertyInteger::new(
                i64::from(arms),
                es.cast(),
                (c"Streamed Arms".as_ptr().cast_mut()).cast(),
            )
            .query();
        }
        if batches > 0 {
            let _a = leaf::custom_scan::ExplainPropertyUinteger::new(
                batches,
                es.cast(),
                (c"Parallel Stream Batches".as_ptr().cast_mut()).cast(),
            )
            .query();
        }
    }
}
