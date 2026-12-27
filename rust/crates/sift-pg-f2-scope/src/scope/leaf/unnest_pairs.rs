use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2::scope::unnest::run::abi::{CSiftAggCol, CSiftAggScanSrc, CSiftAggState};
use crate::host::call_c;
use crate::host::pg_list_len;
use crate::host::pg_list_nth_int;
use crate::shared::A_EXPR_PRED;
use crate::shared::CSiftAggExt;
use crate::shared::CSiftAggSpec;
use crate::shared::CSiftBatchSel;
use crate::shared::CSiftVec;
use crate::shared::F2AggLeafArgs;

pub(crate) unsafe fn t_pg_date_in_range(base: *const c_void, lo: i64, hi: i64) -> bool {
    let a = unsafe { leaf::primitives_pg::AggDateInRange::new(base.cast_mut(), lo, hi).query() };
    a.flag0
}

pub(crate) unsafe fn t_pg_node_pred(a0: *const c_void, b0: *const c_void, kind: c_int) -> bool {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3, a0 as usize as u32])
            .ss_arr([kind])
            .ptrs((a0.cast_mut(), b0.cast_mut()))
            .qa(A_EXPR_PRED)
    };
    a.b[0]
}

pub(crate) unsafe fn t_pg_same_scan_exprs(a0: *mut c_void, b0: *mut c_void) -> bool {
    let x = unsafe { leaf::custom_scan_pg::LeafCExprMut::new(a0).query() };
    let y = unsafe { leaf::custom_scan_pg::LeafCExprMut::new(b0).query() };
    if !x.flag0 || !y.flag0 {
        return false;
    }
    unsafe { t_pg_node_pred(x.arg0, y.arg0, 0) }
}

unsafe fn t_same_lexpr(a: *mut c_void, b: *mut c_void) -> bool {
    unsafe {
        t_pg_node_pred(a, ptr::null(), 1)
            && (t_pg_node_pred(a, b, 0)
                || (t_pg_node_pred(a, ptr::null(), 4)
                    && t_pg_node_pred(b, ptr::null(), 4)
                    && t_pg_same_scan_exprs(a, b)))
    }
}

unsafe fn t_same_lookup(ast: *const CSiftAggState, a_id: c_int, b_id: c_int) -> bool {
    let la = unsafe { leaf::custom_scan_pg::ListNth::new(1, a_id, ast.cast_mut().cast()).query() };
    let ra = unsafe { leaf::custom_scan_pg::ListNth::new(1, b_id, ast.cast_mut().cast()).query() };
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
    if !unsafe { t_same_lexpr(la.arg0, ra.arg0) && t_same_lexpr(la.arg1, ra.arg1) } {
        return false;
    }
    if la.oid2 != 0 || ra.oid2 != 0 {
        // IndexScan or IndexOnlyScan
        if la.oid2 != ra.oid2 || la.oid3 != ra.oid3 {
            return false;
        }
        if !unsafe {
            t_same_lexpr(la.arg2, ra.arg2)
                && t_same_lexpr(la.arg3, ra.arg3)
                && t_same_lexpr(la.arg4, ra.arg4)
        } {
            return false;
        }
        if !la.arg5.is_null() || !ra.arg5.is_null() {
            return unsafe { t_pg_node_pred(la.arg5, ra.arg5, 0) };
        }
    }
    true
}

pub(crate) unsafe fn t_pg_same_expr(
    ast: *const CSiftAggState,
    a0: *mut c_void,
    b0: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let x = leaf::custom_scan_pg::LeafCExprMut {
            index0: 1,
            arg0: a0,
            ..Default::default()
        }
        .query();
        let y = leaf::custom_scan_pg::LeafCExprMut {
            index0: 1,
            arg0: b0,
            ..Default::default()
        }
        .query();
        if x.flag1 || y.flag1 || !t_pg_node_pred(x.arg0, y.arg0, 0) {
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
    r: *mut c_void,
    sc_cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, *const CSiftAggCol) -> bool,
    arg: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ax = (*(*ast).spec).ext;
        let m = leaf::custom_scan_pg::LeafCExprMut {
            index0: 2,
            arg0: l.cast(),
            arg1: ax.cast(),
            arg2: bx.cast_mut().cast(),
            arg3: sc_cb as usize as *mut c_void,
            arg4: arg,
            ..Default::default()
        }
        .query();
        if !m.flag0 {
            return false;
        }
        let cr = leaf::custom_scan_pg::LeafCExprMut {
            index0: 3,
            arg0: r,
            arg1: ptr::null_mut(),
            arg2: bx.cast_mut().cast(),
            ..Default::default()
        }
        .query();
        if !(t_pg_node_pred(m.arg0, ptr::null(), 6) || t_pg_node_pred(cr.arg0, ptr::null(), 6)) {
            return t_pg_node_pred(m.arg0, cr.arg0, 0);
        }

        t_pg_node_pred(m.arg0, ptr::null(), 5)
            && t_pg_node_pred(cr.arg0, ptr::null(), 5)
            && t_pg_same_expr(ast, m.arg0, cr.arg0)
    }
}

pub(crate) unsafe fn t_pg_arm_unwrap(
    node: *mut c_void,
    ast_out: &mut *mut CSiftAggState,
    sub_tl_out: &mut *mut c_void,
    node_tl_out: &mut *mut c_void,
    is_unnest_out: &mut bool,
) -> bool {
    *sub_tl_out = ptr::null_mut();
    let a = unsafe { leaf::custom_scan_pg::Strcmp::new(node).query() };
    if !a.flag0 {
        return false;
    }
    *ast_out = a.arg0.cast();
    *sub_tl_out = a.arg1;
    *node_tl_out = a.arg2;
    *is_unnest_out = a.flag1;
    true
}

pub(crate) unsafe fn t_pg_tle_expr(tl: *const c_void, att: c_int) -> *const c_void {
    let a = unsafe {
        leaf::primitives_pg::GetTleByResno {
            index0: att,
            flag0: true,
            arg0: tl.cast_mut(),
        }
        .query()
    };
    a.arg0
}

pub(crate) unsafe fn t_pg_unique_id(
    src: *const CSiftAggScanSrc,
    attno: c_int,
    typid: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sr = unsafe { &*src };
    let att = if !sr.index.is_null() {
        let mut ik = leaf::primitives_pg::RdIndex::new(attno, sr.index.cast());
        unsafe { ik.call(err) };
        ik.index1
    } else {
        attno
    };
    if att <= 0 {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let (st, rm) =
        unsafe { leaf::primitives_pg::RelationGetDescr::new(sr.heap.cast()).with_status(err) };
    sift_pg_base::try_status!(st);
    let (st, tc) = unsafe { leaf::primitives_pg::LookupTypeCache::new(5, typid).with_status(err) };
    sift_pg_base::try_status!(st);
    let (st, uq) = unsafe {
        leaf::custom_scan_pg::AggUniqueColumn::new(rm.oid0, tc.oid0, att).with_status(err)
    };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = uq.flag0 };
    }
    st
}

pub(crate) unsafe fn t_pg_node_natts(ps: *mut c_void, td_out: *mut *mut c_void) -> c_int {
    let a = unsafe { leaf::custom_scan_pg::ExecGetResultType::new(ps).query() };
    // SAFETY: caller guarantees `td_out` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(td_out, a.arg0) };
    a.index1
}

pub(crate) unsafe fn t_pg_ast_meta(
    ast: *const CSiftAggState,
    qcx_out: *mut *mut c_void,
    started_out: *mut bool,
    in_keys_max_out: *mut c_int,
) -> *mut sift_abi::HostSnap {
    let a = unsafe { leaf::custom_scan_pg::Css::new(ast.cast_mut().cast()).query() };
    unsafe {
        sift_pg_base::guard::write_opt(qcx_out, a.arg1);
        sift_pg_base::guard::write_opt(started_out, a.flag0);
        if !in_keys_max_out.is_null() && (*ast).nsources > 0 {
            *in_keys_max_out = a.index0;
        }
    }
    a.arg0.cast()
}

pub(crate) unsafe fn t_pg_detoast_str(
    d: usize,
    ptr_out: *mut *const c_char,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::primitives_pg::PgDetoastDatumPacked::new(3, d as u64);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ptr_out = a.arg0.cast();
            *len_out = a.oid0;
        }
    }
    st
}

pub(crate) unsafe fn t_pg_fold_direct_inputs(
    inputs: *mut c_void,
    nout: c_int,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::TwoFoldDirectInputs::new(nout, inputs);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *out = a.arg0;
    }
    st
}

pub(crate) unsafe fn t_pg_fold_new(
    spec: *const CSiftAggSpec,
    inputs: *mut c_void,
    fcx: *mut c_void,
    pcx: *mut HostMemCtx,
    desc: *mut c_void,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::TwoFoldNew::new(
        spec.cast_mut().cast(),
        inputs,
        fcx,
        pcx.cast(),
        desc,
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *out = a.arg0;
    }
    st
}

pub(crate) unsafe fn t_pg_slot_ops(
    ad: *mut c_void,
    s: *mut c_void,
    op: c_int,
    mk_out: &mut *mut c_void,
    vals_out: *mut *mut usize,
    nulls_out: *mut *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 3 {
        let mut mk = leaf::custom_scan_pg::MakeSingleTupleTableSlot::new(ad);
        crate::try_status!(unsafe { mk.call(err) });
        let mut an = leaf::custom_scan_pg::ExecStoreAllNullTuple::new(mk.arg0);
        let st = unsafe { an.call(err) };
        if st == SiftStatus::Ok {
            *mk_out = an.arg0;
        }
        return st;
    }
    let mut a = F2AggLeafArgs::ws(9, 0);
    match op {
        0 => {
            a.s[0] = 22;
            a.p[0] = s;
            unsafe { call_c(200, &mut a, ptr::null_mut()) };
        }
        1 => {
            a.s[0] = 23;
            a.p[0] = s;
            unsafe { call_c(200, &mut a, ptr::null_mut()) };
        }
        2 if !s.is_null() => {
            a.s[0] = 16;
            a.p[0] = s;
            unsafe { call_c(200, &mut a, ptr::null_mut()) };
        }
        _ => {}
    }
    if !vals_out.is_null() || !nulls_out.is_null() {
        let sl = unsafe { leaf::custom_scan_pg::TtsValues::new(21, s).query() };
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
}

pub(crate) unsafe fn t_pg_spine_rescan(spine: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::ExecReScan::new(spine);
    unsafe { a.call(err) }
}

pub(crate) unsafe fn t_pg_genkeys_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggGenkeysNew::new(cx.cast(), spec.cast_mut().cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *out = a.arg0;
    }
    st
}

pub(crate) unsafe fn t_pg_genkeys_intern(
    codes: *mut c_void,
    k: c_int,
    d: usize,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggGenkeysIntern::new(k, d as u64, codes);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.number0 };
    }
    st
}

pub(crate) unsafe fn t_pg_genkeys_slice_apply(
    codes: *mut c_void,
    rem: u64,
    bs: *const CSiftBatchSel,
    keys: *const *mut CSiftVec,
    keys_out: *mut *const *mut CSiftVec,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it_buf = [0u64; 32];
    let mut bd_buf = [0u64; 600];
    let mut a = leaf::custom_scan_pg::BatchIterInit::new(
        rem,
        codes,
        bs.cast_mut().cast(),
        keys.cast_mut().cast(),
        it_buf.as_mut_ptr().cast(),
        bd_buf.as_mut_ptr().cast(),
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ok_out = a.flag0;
            if a.flag0 {
                *keys_out = a.arg0.cast();
            }
        }
    }
    st
}

pub(crate) unsafe fn t_pg_star_open_route(
    ast: *mut CSiftAggState,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggStarOpen::new(ast.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *ok_out = a.flag0;
    }
    st
}

pub(crate) unsafe fn t_pg_explain(arms: i32, batches: u64, es: *mut sift_abi::PgExplainState) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if arms > 0 {
            let _a = leaf::custom_scan_pg::ExplainPropertyInteger::new(
                i64::from(arms),
                es.cast(),
                (c"Streamed Arms".as_ptr().cast_mut()).cast(),
            )
            .query();
        }
        if batches > 0 {
            let _a = leaf::custom_scan_pg::ExplainPropertyUinteger::new(
                batches,
                es.cast(),
                (c"Parallel Stream Batches".as_ptr().cast_mut()).cast(),
            )
            .query();
        }
    }
}
