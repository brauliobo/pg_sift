use crate::f2::scope::common::Datum;
pub(crate) use crate::f2::scope::leaf::custom_scan::{
    f2s_pg_datum_op, f2s_pg_phase_visit, f2s_pg_state_tail, f2s_pg_tz_op, fallback_reason, start_memory_tracking,
    store_result_row,
};
pub(crate) use crate::f2::scope::leaf::entity_probe::{
    base_type, btree_cursor_close, btree_cursor_eval, btree_cursor_matches, btree_cursor_open, btree_cursor_probe,
    constant_fields, drop_tuple_slot, eval_outer, free_expression_context, make_expression_context, make_tuple_slot,
    reset_expression_context,
};
use crate::scope::exec::run::abi::CScopeStateTail;
pub use crate::scope::exec::run::cube::*;
pub use crate::scope::exec::run::pg_ops::*;
use crate::scope::leaf::call_host_init;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, PgCustomScanState, PgExprContext, PgList, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::executor::{Executor, ScanNode, Slot, SlotColumn};
pub use sift_pg_base::pg::mcxt::{pg_alloc_cur as pg_alloc, pg_mcxt_reset};
use sift_pg_base::pg::{McxtRef, PgMemCtx};

use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
use sift_pg_sys::pg::{ExprState, FmgrInfo, PlanState};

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

pub use crate::pg::externs::{sift_f2agg_mcxt_create, sift_f2e_pg_collation_deterministic, sift_f2e_pg_varlena_bytes};

pub fn state_tail(st: &mut PgCustomScanState) -> &mut CScopeStateTail {
    f2s_pg_state_tail(st)
}

crate::scope::leaf::pg_safe_fns! {
pub(crate) fn child_context<'p>(parent: McxtRef<'p>, name: &'static CStr) -> Result<PgMemCtx<'p>, SiftError> {
    pg_mcxt_create({ parent.as_ptr().as_ref() }, name)
}

pub fn pg_mcxt_create<'a>(
    parent: Option<&'a HostMemCtx>,
    name: &'static core::ffi::CStr,
) -> Result<sift_pg_base::pg::PgMemCtx<'a>, SiftError> {
    let parent = parent.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    {
        let raw = call_host_init(ptr::null_mut(), |out, err| {
            let cx = sift_f2agg_mcxt_create(parent, name.as_ptr(), err);
            if cx.is_null() {
                SiftStatus::ErrHostPropagate
            } else {
                *out = cx;
                SiftStatus::Ok
            }
        })?;
        sift_pg_base::pg::PgMemCtx::from_owned(raw).ok_or_else(|| SiftError::invariant("missing scope context"))
    }
}
}

/// Frees a host-allocated pointer via `pfree` when dropped.
pub(crate) struct PfreeGuard<T>(pub(crate) *mut T);
impl<T> Drop for PfreeGuard<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { crate::c::sift_host_free(self.0) };
        }
    }
}

pub use crate::host::pg_list_len as list_len;
pub use crate::host::pg_list_nth as list_nth;
use crate::host::pg_list_nth_int;
use leaf::primitives as primitive;

crate::scope::leaf::pg_safe_fns! {
pub fn list_const(l: &PgList, idx: i32) -> (Datum, bool) {
    let node = { node_view(list_nth(Some(l), idx).as_ptr().cast::<sift_abi::PgNode>().as_ref(), false) };
    (node.value as Datum, node.is_null)
}

pub fn list_str<'a>(l: &'a PgList, idx: i32) -> &'a [u8] {
            let text = primitive::StrVal::new(list_nth(Some(l), idx).as_ptr().cast()).query().arg0.cast::<c_char>();
        sift_pg_base::cstr::cstr_bytes(text)

}

pub fn list_int_pair(l: &PgList, idx: i32) -> (i32, i32) {
            let pair = list_nth(Some(l), idx).as_ptr();
        if node_view(pair.cast::<sift_abi::PgNode>().as_ref(), false).kind != 8 {
            return (
                pg_list_nth_int(pair.cast::<PgList>().as_ref(), 0),
                pg_list_nth_int(pair.cast::<PgList>().as_ref(), 1),
            );
        }
        let integer = |i| primitive::IntVal::new(list_nth(pair.cast::<sift_abi::PgList>().as_ref(), i).as_ptr().cast());
        let first = integer(0).query().index0;
        let mut second = integer(1);
        let status = second.invoke(None);
        (first, if status.is_ok() { second.index0 } else { 0 })

}

pub fn const_lists_equal(l: &PgList, i: i32, j: i32) -> Result<bool, SiftError> {
    use sift_pg_base::pg::{borrow::PgListRef, exprs};
    // SAFETY: the caller passes a list of lists of constants.
    let values = |n| { PgListRef::<sift_pg_sys::pg::Node>::from_raw(list_nth(Some(l), n).as_ptr().cast()) };
    exprs::same_values(values(i), values(j))
}

pub fn tlist_varattno(tlist: &PgList, idx: i32) -> i32 {
            let expr = *list_nth(Some(tlist), idx).as_ptr().cast::<*mut c_void>().add(1);
        node_view(expr.cast::<sift_abi::PgNode>().as_ref(), false).attno

}
}

#[derive(Debug)]
pub struct CssMeta<'a> {
    pub nps: i32,
    pub nexprs: i32,
    pub ps_list: Option<&'a PgList>,
    pub expr_list: Option<&'a PgList>,
    pub tlist: Option<&'a PgList>,
    pub ec: Option<&'a PgExprContext>,
    pub snap: Option<&'a sift_abi::HostSnap>,
    ps: *mut PlanState,
}

crate::scope::leaf::pg_safe_impl! {
impl CssMeta<'_> {
    pub fn context(&self) -> Result<&PgExprContext, SiftError> {
        self.ec.ok_or_else(|| SiftError::invariant("missing scope expression context"))
    }

    pub fn child(&mut self, idx: i32) -> Option<&mut PlanState> {
        if !(0..self.nps).contains(&idx) {
            return None;
        }
        let list = self.ps_list?;
        { list_nth(Some(list), idx).as_ptr().cast::<PlanState>().as_mut() }
    }

    pub fn eval(&mut self, idx: i32) -> Result<(Datum, bool, u32), SiftError> {
        let list = self
            .expr_list
            .filter(|_| (0..self.nexprs).contains(&idx))
            .ok_or_else(|| SiftError::invariant("missing scope expression"))?;
        let (ps, expr) = {
            let expr = list_nth(Some(list), idx)
                .as_ptr()
                .cast::<sift_abi::PgNode>()
                .as_ref()
                .ok_or_else(|| SiftError::invariant("missing scope expression node"))?;
            (self.ps.as_mut(), expr)
        };
        init_and_eval_expr(ps, expr, self.ec)
    }
}
}

pub fn css_meta(css: &mut PgCustomScanState) -> CssMeta<'_> {
    scan_parts(css).1
}

crate::scope::leaf::pg_safe_fns! {
pub fn scan_parts(css: &mut PgCustomScanState) -> (&mut CScopeStateTail, CssMeta<'_>) {
    let state = &mut *css.as_ptr().cast::<super::abi::CScopeState>();
    let plan = &*state.css.ss.ps.plan.cast::<sift_pg_sys::pg::CustomScan>();
    let ps_list = state.css.custom_ps.cast::<PgList>().as_ref();
    let expr_list = plan.custom_exprs.cast::<PgList>().as_ref();
    let tlist = plan.custom_scan_tlist.cast::<PgList>().as_ref();
    let nps = sift_pg_base::pg::ast::list_len(state.css.custom_ps.cast()) as i32;
    let nexprs = sift_pg_base::pg::ast::list_len(plan.custom_exprs.cast()) as i32;
    let ps = (&raw mut state.css.ss.ps).cast();
    let inputs = CssMeta {
        nps,
        nexprs,
        ps_list,
        expr_list,
        tlist,
        ec: css.expressions().ok(),
        snap: css.executor().ok().and_then(Executor::snapshot),
        ps,
    };
    (&mut state.tail, inputs)
}

fn child_run(child: &mut PlanState, rescan: bool) -> Result<Option<&mut HostSlot>, SiftError> {
    let child_p = ptr::from_mut(child).cast::<c_void>();
    {
        let estate = *child_p.cast::<*mut c_void>().add(2);
        let query = call_host_init(leaf::preaggregate::EsQueryCxt::new(estate.cast()), |r, err| r.call(err))?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(query.arg0.cast());
        let res = if rescan {
            call_host_init(leaf::custom_scan::ExecReScan::new(child_p.cast()), |r, err| r.call(err)).map(|_| None)
        } else {
            call_host_init(leaf::custom_scan::ExecProcNode::new(child_p.cast()), |r, err| r.call(err))
                .map(|next| if next.flag0 { None } else { next.arg0.cast::<HostSlot>().as_mut() })
        };
        drop(_mcxt);
        res
    }
}
}

pub fn child_next(child: &mut PlanState) -> Result<Option<&mut HostSlot>, SiftError> {
    child_run(child, false)
}

pub fn child_rescan(child: &mut PlanState) -> Result<(), SiftError> {
    { child_run(child, true) }.map(drop)
}

crate::scope::leaf::pg_safe_fns! {
pub(super) fn output_attrs(
    plan: &mut PlanState,
    skip: i32,
    lengths: &mut [i16],
    byval: &mut [bool],
) -> Result<i32, SiftError> {
            let desc = call_host_init(leaf::custom_scan::ExecGetResultType::new(ptr::from_mut(plan).cast()), |r, err| {
            r.call(err)
        })?;
        let natts = desc.index1;
        if !desc.arg0.is_null() && natts >= skip + lengths.len() as i32 {
            for (i, (len, byval)) in lengths.iter_mut().zip(byval).enumerate() {
                let attr = call_host_init(
                    leaf::primitives::TupleDescAttr::new(9, skip + i as i32 + 1, desc.arg0.cast()),
                    |r, err| r.call(err),
                )?;
                *len = attr.index1 as i16;
                *byval = attr.flag0;
            }
        }
        Ok(natts)

}
}

/// A copy of the value of column `index`, counted from 0, in the current memory.
pub fn copy_column(slot: &HostSlot, index: usize) -> Result<Option<Datum>, SiftError> {
    let Some(value) = slot.value(index)? else { return Ok(None) };
    let column = slot_column(slot, index)?;
    // SAFETY: the value is of the type of its column.
    { datum_copy(value, column.by_value, column.size) }.map(|copy| Some(copy.0))
}

/// Column `index` of the row in `slot`, counted from 0.
pub fn slot_column(slot: &HostSlot, index: usize) -> Result<SlotColumn, SiftError> {
    slot.column(index).ok_or_else(|| SiftError::invariant("a slot has no column at this position"))
}

crate::scope::leaf::pg_safe_fns! {
fn eval_in_plan(
    es: &mut ExprState,
    ec: Option<&PgExprContext>,
    ps: Option<&mut PlanState>,
) -> Result<(Datum, bool), SiftError> {
    let value = call_host_init(
        leaf::custom_scan::ExecEvalExprSwitchContext {
            arg0: ptr::from_mut(es).cast(),
            arg1: ec.map_or(ptr::null_mut(), |e| e.as_ptr().cast()),
            arg2: ps.map_or(ptr::null_mut(), |p| ptr::from_mut(p).cast()),
            ..Default::default()
        },
        |r, err| { r.call(err) },
    )?;
    Ok((value.value0 as Datum, value.flag0))
}
}

pub fn eval_expr(es: &mut ExprState, ec: &PgExprContext) -> Result<(Datum, bool), SiftError> {
    eval_in_plan(es, Some(ec), None)
}

pub fn init_expr(ps: Option<&mut PlanState>, expr: &sift_abi::PgNode) -> Result<(*mut c_void, u32), SiftError> {
    let expr = ptr::from_ref(expr).cast_mut();
    let ps = ps.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let typ = call_host_init(leaf::primitives::ExprType::new(3, expr.cast()), |r, err| r.call(err))?;
        let state = call_host_init(leaf::custom_scan::ExecInitExpr::new(expr.cast(), ps.cast()), |r, err| r.call(err))?;
        Ok((state.arg0.cast(), typ.oid0))
    }
}

crate::scope::leaf::pg_safe_fns! {
pub fn init_and_eval_expr(
    mut ps: Option<&mut PlanState>,
    expr: &sift_abi::PgNode,
    ec: Option<&PgExprContext>,
) -> Result<(Datum, bool, u32), SiftError> {
    let (es, oid) = init_expr(ps.as_deref_mut(), expr)?;
    let state =
        { es.cast::<ExprState>().as_mut() }.ok_or_else(|| SiftError::invariant("missing expression state"))?;
    let (value, null) = eval_in_plan(state, ec, ps)?;
    Ok((value, null, oid))
}
}

/// A matching pair of functions from PostgreSQL's type cache, valid for this query.
#[derive(Debug)]
pub(crate) struct GroupOps {
    eq: ptr::NonNull<FmgrInfo>,
    hash: ptr::NonNull<FmgrInfo>,
}

crate::scope::leaf::pg_safe_impl! {
impl GroupOps {
    pub(crate) fn hash(&self, coll: u32, value: Datum) -> Result<u32, SiftError> {
        { hash1_coll(&mut *self.hash.as_ptr(), coll, value) }
    }

    pub(crate) fn equal(&self, coll: u32, a: Datum, b: Datum) -> Result<bool, SiftError> {
        { eq2_coll(&mut *self.eq.as_ptr(), coll, a, b) }
    }

    pub(crate) fn install(self, group: &mut super::abi::CSiftScopeDimGroupExec) {
        group.eq = self.eq.as_ptr();
        group.hash = self.hash.as_ptr();
    }
}
}

crate::scope::leaf::pg_safe_fns! {
pub(crate) fn type_ops(typid: u32) -> Result<(Option<GroupOps>, i16, bool), SiftError> {
    let (ops, ty) = {
        (
            call_host_init(leaf::primitives::LookupTypeCache::new(5, typid), |r, err| r.call(err))?,
            call_host_init(leaf::primitives::GetTyplenbyval::new(typid), |r, err| r.call(err))?,
        )
    };
    let pair = match (ops.flag0, ptr::NonNull::new(ops.arg0.cast()), ptr::NonNull::new(ops.arg1.cast())) {
        (true, Some(eq), Some(hash)) => Some(GroupOps { eq, hash }),
        _ => None,
    };
    Ok((pair, ty.index0 as i16, ty.flag0))
}

pub fn hash1_coll(fmgr: &mut FmgrInfo, coll: u32, val: Datum) -> Result<u32, SiftError> {
    call_host_init(primitive::DatumGetUint32::new(coll, ptr::from_mut(fmgr).cast(), val as u64), |r, err| {
        r.call(err)
    })
    .map(|hash| hash.oid0)
}

pub fn eq2_coll(fmgr: &mut FmgrInfo, coll: u32, a: Datum, b: Datum) -> Result<bool, SiftError> {
    call_host_init(primitive::EqualDatums::new(ptr::from_mut(fmgr).cast(), coll, a as u64, b as u64), |r, err| {
        r.call(err)
    })
    .map(|equal| equal.equal)
}

pub fn cmp2_c_coll(fmgr: &mut FmgrInfo, a: Datum, b: Datum) -> Result<i32, SiftError> {
    call_host_init(primitive::DatumGetInt32::new(0, ptr::from_mut(fmgr).cast(), a as u64, b as u64), |r, err| {
        r.call(err)
    })
    .map(|cmp| cmp.index0)
}

pub fn datum_copy(d: Datum, byval: bool, len: i16) -> Result<(Datum, usize), SiftError> {
    let copy =
        call_host_init(primitive::DatumGetSize::new(d as u64, byval, i32::from(len)), |r, err| { r.call(err) })?;
    Ok((copy.value0 as Datum, copy.value1 as usize))
}

pub fn cstring_to_text(s: &[u8]) -> Result<Datum, SiftError> {
    let len = i32::try_from(s.len()).map_err(|_| SiftError::invalid("scope text too long"))?;
    call_host_init(primitive::CstringToText::new(len, s.as_ptr().cast_mut().cast()), |text, err| {
        text.call(err)
    })
    .map(|text| text.value0 as Datum)
}

pub fn tz_is_utc() -> bool {
    { primitive::Catalog231::new(1).query().flag0 }
}

pub fn list_first_int(l: &PgList, idx: i32) -> i32 {
            let pair = list_nth(Some(l), idx).as_ptr();
        if node_view(pair.cast::<sift_abi::PgNode>().as_ref(), false).kind != 8 {
            return pg_list_nth_int(pair.cast::<PgList>().as_ref(), 0);
        }
        primitive::IntVal::new(list_nth(pair.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr().cast()).query().index0

}
}
