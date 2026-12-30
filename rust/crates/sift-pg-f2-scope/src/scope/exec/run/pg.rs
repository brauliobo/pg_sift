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
use crate::scope::leaf::call_host_init;
use crate::shared::SiftScopeShapeC;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
    let mut ptrs = [ptr::null(); 15];
    let mut shape = SiftScopeShapeC::default();
    let mut ints = [0i32; 4];
    unsafe { f2s_pg_scope_view(sc, ptrs.as_mut_ptr(), &mut shape, ints.as_mut_ptr()) };
    ScopeView {
        meta: ptrs[0].cast(),
        entity: ptrs[1].cast(),
        parts: ptrs[2].cast_mut().cast(),
        rel: ptrs[3].cast_mut().cast(),
        summary: ptrs[4].cast_mut().cast(),
        heap: ptrs[5].cast_mut().cast(),
        snap: ptrs[6].cast_mut().cast(),
        changed: ptrs[7].cast(),
        patched_leaves: ptrs[8].cast(),
        added: ptrs[9].cast(),
        gone: ptrs[10].cast(),
        bin_cut: ptrs[11].cast(),
        added_rows: ptrs[12].cast(),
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
) -> Result<*mut HostMemCtx, SiftError> {
    call_host_init(ptr::null_mut(), |out, err| {
        let cx = unsafe { sift_f2agg_mcxt_create(parent, name, err) };
        if cx.is_null() {
            SiftStatus::ErrHostPropagate
        } else {
            *out = cx;
            SiftStatus::Ok
        }
    })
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
) -> Result<*mut u8, SiftError> {
    call_host_init(ptr::null_mut(), |out, err| {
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
            SiftStatus::ErrHostPropagate
        } else {
            *out = p.cast();
            SiftStatus::Ok
        }
    })
}

#[inline]
pub unsafe fn pg_alloc(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    unsafe { pg_alloc_aligned(bytes, 8, zero) }
}

#[inline]
pub unsafe fn pg_realloc(old: *mut u8, bytes: usize) -> Result<*mut u8, SiftError> {
    if old.is_null() {
        return unsafe { pg_alloc(bytes, false) };
    }
    call_host_init(ptr::null_mut(), |out, err| {
        let p = unsafe { crate::c::sift_host_realloc(old, ptr::null_mut(), bytes.max(1), err) };
        if p.is_null() {
            SiftStatus::ErrHostPropagate
        } else {
            *out = p.cast();
            SiftStatus::Ok
        }
    })
}

pub use crate::host::pg_list_len as list_len;
pub use crate::host::pg_list_nth as list_nth;
use crate::host::pg_list_nth_int;
use leaf::primitives as primitive;

pub unsafe fn list_const(l: *const c_void, idx: i32) -> (Datum, bool) {
    let node = unsafe { node_view(list_nth(l.cast(), idx).cast(), false) };
    (node.value as Datum, node.is_null)
}

pub unsafe fn list_str(l: *const c_void, idx: i32) -> (*const c_char, u32) {
    let text = unsafe {
        primitive::StrVal::new(list_nth(l.cast(), idx).cast())
            .query()
            .arg0
            .cast::<c_char>()
    };
    (
        text,
        unsafe { sift_pg_base::cstr::cstr_bytes(text) }.len() as u32,
    )
}

pub unsafe fn list_int_pair(l: *const c_void, idx: i32) -> (i32, i32) {
    unsafe {
        let pair = list_nth(l.cast(), idx);
        if node_view(pair.cast(), false).kind != 8 {
            return (
                pg_list_nth_int(pair.cast(), 0),
                pg_list_nth_int(pair.cast(), 1),
            );
        }
        let integer = |i| primitive::IntVal::new(list_nth(pair.cast(), i).cast());
        let first = integer(0).query().index0;
        let (status, second) = integer(1).with_status(ptr::null_mut());
        (first, if status.is_ok() { second.index0 } else { 0 })
    }
}

pub unsafe fn const_lists_equal(l: *const c_void, i: i32, j: i32) -> bool {
    unsafe {
        leaf::custom_scan::ConstantListsEqual::new(
            list_nth(l.cast(), i).cast(),
            list_nth(l.cast(), j).cast(),
        )
        .query()
        .equal
    }
}

pub unsafe fn tlist_varattno(tlist: *const sift_abi::PgList, idx: i32) -> i32 {
    let expr = unsafe { *list_nth(tlist.cast(), idx).cast::<*mut c_void>().add(1) };
    unsafe { node_view(expr.cast(), false).attno }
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
        ps_list: ps_list.cast(),
        expr_list: expr_list.cast(),
        tlist: tlist.cast(),
        ec: ec.cast(),
        snap: snap.cast(),
        ps: ps.cast(),
    }
}

unsafe fn child_run(child: *mut c_void, rescan: bool) -> Result<*mut c_void, SiftError> {
    unsafe {
        let estate = *child.cast::<*mut c_void>().add(2);
        let query = call_host_init(
            leaf::preaggregate::EsQueryCxt::new(estate.cast()),
            |r, err| r.call(err),
        )?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(query.arg0.cast());
        let res = if rescan {
            call_host_init(
                leaf::custom_scan::ExecReScan::new(child.cast()),
                |r, err| r.call(err),
            )
            .map(|_| child)
        } else {
            call_host_init(
                leaf::custom_scan::ExecProcNode::new(child.cast()),
                |r, err| r.call(err),
            )
            .map(|next| {
                if next.flag0 {
                    ptr::null_mut()
                } else {
                    next.arg0.cast()
                }
            })
        };
        drop(_mcxt);
        res
    }
}

pub unsafe fn child_next(child: *mut c_void) -> Result<*mut c_void, SiftError> {
    unsafe { child_run(child, false) }
}

pub unsafe fn child_rescan(child: *mut c_void) -> Result<(), SiftError> {
    unsafe { child_run(child, true) }.map(drop)
}

pub(super) unsafe fn output_attrs(
    plan: *mut sift_abi::handles::Plan,
    skip: i32,
    lengths: &mut [i16],
    byval: &mut [bool],
) -> Result<i32, SiftError> {
    let desc = call_host_init(
        leaf::custom_scan::ExecGetResultType::new(plan.cast()),
        |r, err| unsafe { r.call(err) },
    )?;
    let natts = desc.index1;
    if !desc.arg0.is_null() && natts >= skip + lengths.len() as i32 {
        for (i, (len, byval)) in lengths.iter_mut().zip(byval).enumerate() {
            let attr = call_host_init(
                leaf::primitives::TupleDescAttr::new(9, skip + i as i32 + 1, desc.arg0.cast()),
                |r, err| unsafe { r.call(err) },
            )?;
            *len = attr.index1 as i16;
            *byval = attr.flag0;
        }
    }
    Ok(natts)
}

pub unsafe fn slot_col(
    slot: *mut sift_abi::HostSlot,
    attno: i32,
) -> Result<(Datum, bool, u32, i16, bool), SiftError> {
    let value = call_host_init(
        leaf::custom_scan::SlotGetattr::new(attno, slot.cast()),
        |r, err| unsafe { r.call(err) },
    )?;
    let attr = call_host_init(
        leaf::primitives::TupleDescAttr::new(9, attno, value.arg1),
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((
        value.value0 as Datum,
        value.flag0,
        attr.oid0,
        attr.index1 as i16,
        attr.flag0,
    ))
}

unsafe fn eval_in_plan(
    es: *mut sift_abi::PgExplainState,
    ec: *mut c_void,
    ps: *mut sift_abi::handles::PlanState,
) -> Result<(Datum, bool), SiftError> {
    let value = call_host_init(
        leaf::custom_scan::ExecEvalExprSwitchContext {
            arg0: es.cast(),
            arg1: ec.cast(),
            arg2: ps.cast(),
            ..Default::default()
        },
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((value.value0 as Datum, value.flag0))
}

pub unsafe fn eval_expr(
    es: *mut sift_abi::PgExplainState,
    ec: *mut c_void,
) -> Result<(Datum, bool), SiftError> {
    unsafe { eval_in_plan(es, ec, ptr::null_mut()) }
}

pub unsafe fn init_expr(
    ps: *mut sift_abi::handles::PlanState,
    expr: *mut sift_abi::PgNode,
) -> Result<(*mut c_void, u32), SiftError> {
    let typ = call_host_init(
        leaf::primitives::ExprType::new(3, expr.cast()),
        |r, err| unsafe { r.call(err) },
    )?;
    let state = call_host_init(
        leaf::custom_scan::ExecInitExpr::new(expr.cast(), ps.cast()),
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((state.arg0.cast(), typ.oid0))
}

pub unsafe fn init_and_eval_expr(
    ps: *mut sift_abi::handles::PlanState,
    expr: *mut sift_abi::PgNode,
    ec: *mut c_void,
) -> Result<(Datum, bool, u32), SiftError> {
    let (es, oid) = unsafe { init_expr(ps, expr) }?;
    let (value, null) = unsafe { eval_in_plan(es.cast(), ec, ps) }?;
    Ok((value, null, oid))
}

pub unsafe fn type_ops(
    typid: u32,
) -> Result<(*mut c_void, *mut c_void, i16, bool, bool), SiftError> {
    let ops = call_host_init(
        leaf::primitives::LookupTypeCache::new(5, typid),
        |r, err| unsafe { r.call(err) },
    )?;
    let ty = call_host_init(
        leaf::primitives::GetTyplenbyval::new(typid),
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((
        ops.arg0.cast(),
        ops.arg1.cast(),
        ty.index0 as i16,
        ty.flag0,
        ops.flag0,
    ))
}

pub unsafe fn hash1_coll(fmgr: *mut c_void, coll: u32, val: Datum) -> Result<u32, SiftError> {
    call_host_init(
        primitive::DatumGetUint32::new(coll, fmgr.cast(), val as u64),
        |r, err| unsafe { r.call(err) },
    )
    .map(|hash| hash.oid0)
}

pub unsafe fn eq2_coll(
    fmgr: *mut c_void,
    coll: u32,
    a: Datum,
    b: Datum,
) -> Result<bool, SiftError> {
    call_host_init(
        primitive::EqualDatums::new(fmgr.cast(), coll, a as u64, b as u64),
        |r, err| unsafe { r.call(err) },
    )
    .map(|equal| equal.equal)
}

pub unsafe fn cmp2_c_coll(fmgr: *mut c_void, a: Datum, b: Datum) -> Result<i32, SiftError> {
    call_host_init(
        primitive::DatumGetInt32::new(0, fmgr.cast(), a as u64, b as u64),
        |r, err| unsafe { r.call(err) },
    )
    .map(|cmp| cmp.index0)
}

pub unsafe fn datum_copy(d: Datum, byval: bool, len: i16) -> Result<(Datum, usize), SiftError> {
    let copy = call_host_init(
        primitive::DatumGetSize::new(d as u64, byval, i32::from(len)),
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((copy.value0 as Datum, copy.value1 as usize))
}

#[inline]
pub unsafe fn cstring_to_text(s: *const c_char, len: i32) -> Result<Datum, SiftError> {
    call_host_init(0usize, |out, err| unsafe {
        f2s_pg_datum_op(7, 0.0, 0, 0, len, 0, 0, s, out, err)
    })
}

#[inline]
pub unsafe fn tz_is_utc() -> bool {
    let mut oi = 0i32;
    let mut eb = SiftErrBuf::uninit_header();
    unsafe {
        let _ = f2s_pg_tz_op(
            -1,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut oi,
            eb.as_mut_ptr(),
        );
    }
    oi != 0
}

pub unsafe fn list_first_int(l: *const c_void, idx: i32) -> i32 {
    unsafe {
        let pair = list_nth(l.cast(), idx);
        if node_view(pair.cast(), false).kind != 8 {
            return pg_list_nth_int(pair.cast(), 0);
        }
        primitive::IntVal::new(list_nth(pair.cast(), 0).cast())
            .query()
            .index0
    }
}
