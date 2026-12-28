use crate::f2::scope::common::Datum;
pub(crate) use crate::f2::scope::leaf::custom_scan::{
    f2s_pg_datum_op, f2s_pg_merge_op, f2s_pg_merge_sort_io, f2s_pg_phase_visit, f2s_pg_scope_view,
    f2s_pg_state_tail, f2s_pg_tz_op, fallback_reason, scan_column_type, start_memory_tracking,
    store_result_row,
};
pub(crate) use crate::f2::scope::leaf::entity_probe::{
    EntityOp, base_type, bind_index_quals, btree_cursor_close, btree_cursor_eval,
    btree_cursor_matches, btree_cursor_open, btree_cursor_probe, clause_text_equality,
    constant_fields, dimension_predicates_match, drop_tuple_slot, element_leaf_supported,
    excluded_column_supported, f2s_pg_entity_op, fold_distinct_batch, fold_group_batch,
    free_expression_context, index_store_pointer, load_scope_config, make_expression_context,
    make_tuple_slot, pair_layout_supported, reset_expression_context, scope_member_set,
    scope_readiness, slot_step, spine_key_value, spine_next_group, star_dimension_pointer,
    storage_read_step,
};
pub(crate) use crate::f2::scope::leaf::plan::{
    close_relation, decode_scope_key, encode_scope_key, f2s_pg_derived_init,
    f2s_pg_live_key_members, open_relation, plan_keymap, relation_identity, relation_store_shape,
    release_relation, repeatable_read_state,
};
use crate::scope::exec::run::abi::{CScopeStateTail, ScopeView};
pub use crate::scope::exec::run::cube::*;
pub use crate::scope::exec::run::pg_ops::*;
pub(crate) use crate::scope::leaf::custom_scan::{
    F2sPgDatumOpArgs, F2sPgMergeOpArgs, F2sPgMergeSortIoArgs, F2sPgTzOpArgs,
};
use crate::shared::SiftScopeShapeC;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pub const PV_MAP_DIM: u32 = 0;
pub const PV_MERGE_SORT: u32 = 1;
pub const PV_TWO_LEVEL: u32 = 2;
pub const PV_TWO_PERIOD: u32 = 3;
pub const PV_TWO_SPAN: u32 = 4;
pub const PV_TWO_DIM: u32 = 5;
pub const PV_TWO_FLAT: u32 = 6;
pub const PV_TWO_STAGE: u32 = 7;
pub const PV_TWO_EMIT: u32 = 8;
pub const PV_TWO_TARGET: u32 = 9;
pub use crate::pg::externs::{
    sift_f2agg_mcxt_create, sift_f2e_pg_collation_deterministic, sift_f2e_pg_varlena_bytes,
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
#[inline]
pub unsafe fn state_tail<'a>(st: *mut PgCustomScanState) -> &'a mut CScopeStateTail {
    unsafe { &mut *f2s_pg_state_tail(st) }
}
pub unsafe fn scope_view(sc: *const sift_abi::HostScope) -> ScopeView {
    let mut ptrs = [ptr::null::<c_void>(); 15];
    let mut shape = SiftScopeShapeC::default();
    let mut ints = [0i32; 4];
    unsafe { f2s_pg_scope_view(sc, ptrs.as_mut_ptr(), &mut shape, ints.as_mut_ptr()) };
    ScopeView {
        meta: ptrs[0].cast(),
        entity: ptrs[1].cast(),
        parts: ptrs[2].cast_mut().cast(),
        rel: ptrs[3].cast_mut().cast(),
        summary: ptrs[4].cast_mut(),
        heap: ptrs[5].cast_mut().cast(),
        snap: ptrs[6].cast_mut().cast(),
        changed: ptrs[7].cast(),
        patched_leaves: ptrs[8].cast(),
        added: ptrs[9],
        gone: ptrs[10],
        bin_cut: ptrs[11].cast(),
        added_rows: ptrs[12],
        added_member: ptrs[13].cast(),
        added_run_first: ptrs[14].cast(),
        parts_shape: shape,
        nchanged: ints[0] as u32,
        dset_filter_meas: ints[1],
        member_leaf: ints[2],
        flags: ints[3] as u32,
    }
}
#[inline]
pub unsafe fn pg_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    let cx = unsafe { sift_f2agg_mcxt_create(parent, name, err) };
    if cx.is_null() {
        Err(SiftStatus::ErrHostPropagate)
    } else {
        Ok(cx)
    }
}
#[inline]
pub unsafe fn pg_mcxt_reset(cx: *mut HostMemCtx) {
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe { sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr()) };
}
#[inline]
pub unsafe fn pg_mcxt_delete(cx: *mut HostMemCtx) {
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
}
#[inline]
pub unsafe fn pg_pfree<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { crate::c::sift_host_free(p) };
    }
}
#[inline]
pub unsafe fn pg_alloc_aligned(
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    let p = unsafe {
        crate::c::sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            bytes.max(1),
            align,
            zero,
            err,
        )
    };
    if p.is_null() {
        Err(SiftStatus::ErrHostPropagate)
    } else {
        Ok(p.cast())
    }
}
#[inline]
pub unsafe fn pg_alloc(
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    unsafe { pg_alloc_aligned(bytes, 8, zero, err) }
}
#[inline]
pub unsafe fn pg_realloc(
    old: *mut c_void,
    bytes: usize,
    err: &mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    if old.is_null() {
        return unsafe { pg_alloc(bytes, false, err) };
    }
    let p = unsafe { crate::c::sift_host_realloc(old, ptr::null_mut(), bytes.max(1), err) };
    if p.is_null() {
        Err(SiftStatus::ErrHostPropagate)
    } else {
        Ok(p.cast())
    }
}
pub use crate::host::{pg_list_len as list_len, pg_list_nth as list_nth};
use crate::host::{pg_list_nth_int, pg_mcxt_switch};
use crate::shared::{A_DATUM_OP, A_FUNC_TZ_OP, A_STR_NODE, F2AggLeafArgs as Args};
pub unsafe fn list_const(l: *const c_void, idx: i32) -> (Datum, bool) {
    let node = unsafe { node_view(list_nth(l.cast(), idx), false) };
    (node.value as Datum, node.is_null)
}
pub unsafe fn list_str(l: *const c_void, idx: i32) -> (*const c_char, u32) {
    unsafe {
        let text = Args::default()
            .ptrs((list_nth(l.cast(), idx),))
            .qa(A_STR_NODE)
            .p[0]
            .cast::<c_char>();
        (
            text,
            core::ffi::CStr::from_ptr(text).to_bytes().len() as u32,
        )
    }
}
pub unsafe fn list_first_int(l: *const c_void, idx: i32) -> i32 {
    unsafe {
        let pair = list_nth(l.cast(), idx);
        if node_view(pair, false).kind != 8 {
            return pg_list_nth_int(pair.cast(), 0);
        }
        Args::ws(1, 0)
            .ptrs((list_nth(pair.cast(), 0),))
            .qa(A_STR_NODE)
            .s[0]
    }
}
pub unsafe fn list_int_pair(l: *const c_void, idx: i32) -> (i32, i32) {
    unsafe {
        let pair = list_nth(l.cast(), idx);
        if node_view(pair, false).kind != 8 {
            return (
                pg_list_nth_int(pair.cast(), 0),
                pg_list_nth_int(pair.cast(), 1),
            );
        }
        let integer = |i| Args::ws(1, 0).ptrs((list_nth(pair.cast(), i),));
        let first = integer(0).qa(A_STR_NODE).s[0];
        let (status, second) = integer(1).run_a(A_STR_NODE, ptr::null_mut());
        (first, if status.is_ok() { second.s[0] } else { 0 })
    }
}
pub unsafe fn const_lists_equal(l: *const c_void, i: i32, j: i32) -> bool {
    unsafe { crate::host::qc(201, 3, 12, &[list_nth(l.cast(), i), list_nth(l.cast(), j)]).b[0] }
}
pub unsafe fn tlist_varattno(tlist: *const c_void, idx: i32) -> i32 {
    unsafe {
        let expr = *list_nth(tlist.cast(), idx).cast::<*mut c_void>().add(1);
        node_view(expr, false).attno
    }
}
#[derive(Debug)]
pub struct CssMeta {
    pub nps: i32,
    pub nexprs: i32,
    pub ps_list: *const c_void,
    pub expr_list: *const c_void,
    pub tlist: *const c_void,
    pub ec: *mut c_void,
    pub snap: *mut sift_abi::HostSnap,
    pub ps: *mut c_void,
}
#[inline]
pub unsafe fn css_meta(css: *mut PgCustomScanState) -> CssMeta {
    let meta = unsafe { leaf::custom_scan::Spec::new(css.cast()).query() };
    let leaf::custom_scan::Spec {
        arg1: ps_list,
        arg2: expr_list,
        arg3: tlist,
        arg4: ec,
        arg5: snap,
        arg6: ps,
        ..
    } = meta;
    CssMeta {
        nps: meta.index0,
        nexprs: meta.index1,
        ps_list,
        expr_list,
        tlist,
        ec,
        snap: snap.cast(),
        ps,
    }
}
unsafe fn child_run(
    child: *mut c_void,
    rescan: bool,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let estate = *child.cast::<*mut c_void>().add(2);
        let (status, query) = leaf::preaggregate::EsQueryCxt::new(estate).with_status(err);
        crate::check_status(status)?;
        let old = pg_mcxt_switch(query.arg0.cast());
        let (status, slot) = Args::ws(2, if rescan { 2 } else { 1 })
            .ptrs((child,))
            .run_c(201, err);
        pg_mcxt_switch(old);
        crate::check_status(status)?;
        Ok(if slot.b[0] {
            ptr::null_mut()
        } else {
            slot.p[0]
        })
    }
}
pub unsafe fn child_next(
    child: *mut c_void,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { child_run(child, false, err) }
}
pub unsafe fn child_rescan(child: *mut c_void, err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe { child_run(child, true, err) }.map(drop)
}
pub(super) unsafe fn output_attrs(
    plan: *mut c_void,
    skip: i32,
    lengths: &mut [i16],
    byval: &mut [bool],
    err: &mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let (status, desc) =
        unsafe { leaf::custom_scan::ExecGetResultType::new(plan).with_status(err) };
    crate::check_status(status)?;
    let natts = desc.index1;
    if !desc.arg0.is_null() && natts >= skip + lengths.len() as i32 {
        for (i, (len, byval)) in lengths.iter_mut().zip(byval).enumerate() {
            let (status, attr) = unsafe {
                leaf::primitives::TupleDescAttr::new(9, skip + i as i32 + 1, desc.arg0)
                    .with_status(err)
            };
            crate::check_status(status)?;
            *len = attr.index1 as i16;
            *byval = attr.flag0;
        }
    }
    Ok(natts)
}
pub unsafe fn slot_col(
    slot: *mut sift_abi::HostSlot,
    attno: i32,
    err: &mut SiftErrBuf,
) -> Result<(Datum, bool, u32, i16, bool), SiftStatus> {
    let (status, value) =
        unsafe { leaf::custom_scan::SlotGetattr::new(attno, slot.cast()).with_status(err) };
    crate::check_status(status)?;
    let (status, attr) =
        unsafe { leaf::primitives::TupleDescAttr::new(9, attno, value.arg1).with_status(err) };
    crate::check_status(status)?;
    Ok((
        value.value0 as Datum,
        value.flag0,
        attr.oid0,
        attr.index1 as i16,
        attr.flag0,
    ))
}
unsafe fn eval_in_plan(
    es: *mut c_void,
    ec: *mut c_void,
    ps: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    let (status, value) = unsafe {
        leaf::custom_scan::ExecEvalExprSwitchContext {
            arg0: es,
            arg1: ec,
            arg2: ps,
            ..Default::default()
        }
        .with_status(err)
    };
    crate::check_status(status)?;
    Ok((value.value0 as Datum, value.flag0))
}
pub unsafe fn eval_expr(
    es: *mut c_void,
    ec: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    unsafe { eval_in_plan(es, ec, ptr::null_mut(), err) }
}
pub unsafe fn init_expr(
    ps: *mut c_void,
    expr: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, u32), SiftStatus> {
    let (status, typ) = unsafe { leaf::primitives::ExprType::new(3, expr).with_status(err) };
    crate::check_status(status)?;
    let (status, state) =
        unsafe { leaf::custom_scan::ExecInitExpr::new(expr, ps).with_status(err) };
    crate::check_status(status)?;
    Ok((state.arg0, typ.oid0))
}
pub unsafe fn init_and_eval_expr(
    ps: *mut c_void,
    expr: *mut c_void,
    ec: *mut c_void,
    err: &mut SiftErrBuf,
) -> Result<(Datum, bool, u32), SiftStatus> {
    unsafe {
        let (es, oid) = init_expr(ps, expr, err)?;
        let (value, null) = eval_in_plan(es, ec, ps, err)?;
        Ok((value, null, oid))
    }
}
pub unsafe fn type_ops(
    typid: u32,
    err: &mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void, i16, bool, bool), SiftStatus> {
    let (status, ops) =
        unsafe { leaf::primitives::LookupTypeCache::new(5, typid).with_status(err) };
    crate::check_status(status)?;
    let (status, ty) = unsafe { leaf::primitives::GetTyplenbyval::new(typid).with_status(err) };
    crate::check_status(status)?;
    Ok((ops.arg0, ops.arg1, ty.index0 as i16, ty.flag0, ops.flag0))
}
pub unsafe fn hash1_coll(
    fmgr: *mut c_void,
    coll: u32,
    val: Datum,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let args = Args::default()
        .ws_arr([0, coll])
        .ptrs((fmgr,))
        .us_arr([val as u64]);
    let (status, hash) = unsafe { args.run_a(A_FUNC_TZ_OP, err) };
    crate::check_status(status)?;
    Ok(hash.w[0])
}
pub unsafe fn eq2_coll(
    fmgr: *mut c_void,
    coll: u32,
    a: Datum,
    b: Datum,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let args = Args::default()
        .ws_arr([1, coll])
        .ptrs((fmgr,))
        .us_arr([a as u64, b as u64]);
    let (status, equal) = unsafe { args.run_a(A_FUNC_TZ_OP, err) };
    crate::check_status(status)?;
    Ok(equal.b[0])
}
pub unsafe fn cmp2_c_coll(
    fmgr: *mut c_void,
    a: Datum,
    b: Datum,
    err: &mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let args = Args::ws(2, 0).ptrs((fmgr,)).us_arr([a as u64, b as u64]);
    let (status, cmp) = unsafe { args.run_a(A_FUNC_TZ_OP, err) };
    crate::check_status(status)?;
    Ok(cmp.s[0])
}
pub unsafe fn datum_copy(
    d: Datum,
    byval: bool,
    len: i16,
    err: *mut SiftErrBuf,
) -> Result<(Datum, usize), SiftStatus> {
    let args = Args::ws(0, i32::from(len))
        .us_arr([d as u64])
        .bs_arr([byval]);
    let (status, copy) = unsafe { args.run_a(A_DATUM_OP, err) };
    crate::check_status(status)?;
    Ok((copy.u[0] as Datum, copy.u[1] as usize))
}
#[inline]
pub unsafe fn cstring_to_text(
    s: *const c_char,
    len: i32,
    err: *mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    let mut out = 0usize;
    let st = unsafe {
        f2s_pg_datum_op(crate::scope::leaf::custom_scan::F2sPgDatumOpArgs {
            op: 7,
            fval: 0.0,
            lo: 0,
            hi: 0,
            i0: len,
            i1: 0,
            k0: 0,
            s,
            out: &mut out,
            err,
        })
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}
#[inline]
pub unsafe fn tz_is_utc() -> bool {
    let mut oi = 0i32;
    let mut eb = SiftErrBuf::uninit_header();
    unsafe {
        let _ = f2s_pg_tz_op(crate::scope::leaf::custom_scan::F2sPgTzOpArgs {
            op: -1,
            a_in: 0,
            b_in: 0,
            c_in: 0,
            o0: ptr::null_mut(),
            o1: ptr::null_mut(),
            o2: ptr::null_mut(),
            oi: &mut oi,
            err: eb.as_mut_ptr(),
        });
    }
    oi != 0
}
