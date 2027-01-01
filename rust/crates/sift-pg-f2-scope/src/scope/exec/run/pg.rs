use crate::f2::scope::common::Datum;
pub(crate) use crate::f2::scope::leaf::custom_scan::{
    f2s_pg_datum_op, f2s_pg_phase_visit, f2s_pg_state_tail, f2s_pg_tz_op, fallback_reason, scan_column_type,
    start_memory_tracking, store_result_row,
};
pub(crate) use crate::f2::scope::leaf::entity_probe::{
    base_type, btree_cursor_close, btree_cursor_eval, btree_cursor_matches, btree_cursor_open, btree_cursor_probe,
    constant_fields, drop_tuple_slot, eval_outer, free_expression_context, make_expression_context, make_tuple_slot,
    reset_expression_context, slot_step,
};
use crate::scope::exec::run::abi::CScopeStateTail;
pub use crate::scope::exec::run::cube::*;
pub use crate::scope::exec::run::pg_ops::*;
use crate::scope::leaf::call_host_init;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, PgCustomScanState, PgExprContext, PgList, SiftStatus};
use sift_host::SiftError;
pub use sift_pg_base::pg::mcxt::pg_mcxt_reset;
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

#[inline]
pub unsafe fn state_tail(st: &mut PgCustomScanState) -> &mut CScopeStateTail {
    unsafe { &mut *f2s_pg_state_tail(st) }
}

pub(crate) fn child_context<'p>(parent: McxtRef<'p>, name: &'static CStr) -> Result<PgMemCtx<'p>, SiftError> {
    unsafe { pg_mcxt_create(parent.as_ptr().as_ref(), name) }
}

#[inline]
pub unsafe fn pg_mcxt_create<'a>(
    parent: Option<&'a HostMemCtx>,
    name: &'static core::ffi::CStr,
) -> Result<sift_pg_base::pg::PgMemCtx<'a>, SiftError> {
    let parent = parent.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let raw = call_host_init(ptr::null_mut(), |out, err| {
        let cx = unsafe { sift_f2agg_mcxt_create(parent, name.as_ptr(), err) };
        if cx.is_null() {
            SiftStatus::ErrHostPropagate
        } else {
            *out = cx;
            SiftStatus::Ok
        }
    })?;
    unsafe { sift_pg_base::pg::PgMemCtx::from_owned(raw) }.ok_or_else(|| SiftError::invariant("missing scope context"))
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

#[inline]
pub unsafe fn pg_alloc_aligned(bytes: usize, align: usize, zero: bool) -> Result<*mut u8, SiftError> {
    call_host_init(ptr::null_mut(), |out, err| {
        let p = unsafe { crate::c::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes.max(1), align, zero, err) };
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

pub use crate::host::pg_list_len as list_len;
pub use crate::host::pg_list_nth as list_nth;
use crate::host::pg_list_nth_int;
use leaf::primitives as primitive;

pub unsafe fn list_const(l: &PgList, idx: i32) -> (Datum, bool) {
    let node = unsafe { node_view(list_nth(ptr::from_ref(l).cast_mut().cast(), idx).cast(), false) };
    (node.value as Datum, node.is_null)
}

pub unsafe fn list_str<'a>(l: &'a PgList, idx: i32) -> &'a [u8] {
    let text = unsafe {
        primitive::StrVal::new(list_nth(ptr::from_ref(l).cast_mut().cast(), idx).cast()).query().arg0.cast::<c_char>()
    };
    unsafe { sift_pg_base::cstr::cstr_bytes(text) }
}

pub unsafe fn list_int_pair(l: &PgList, idx: i32) -> (i32, i32) {
    unsafe {
        let pair = list_nth(ptr::from_ref(l).cast_mut().cast(), idx);
        if node_view(pair.cast(), false).kind != 8 {
            return (pg_list_nth_int(pair.cast(), 0), pg_list_nth_int(pair.cast(), 1));
        }
        let integer = |i| primitive::IntVal::new(list_nth(pair.cast(), i).cast());
        let first = integer(0).query().index0;
        let (status, second) = integer(1).with_status(ptr::null_mut());
        (first, if status.is_ok() { second.index0 } else { 0 })
    }
}

pub unsafe fn const_lists_equal(l: &PgList, i: i32, j: i32) -> bool {
    let lp = ptr::from_ref(l).cast_mut().cast();
    unsafe { leaf::custom_scan::ConstantListsEqual::new(list_nth(lp, i).cast(), list_nth(lp, j).cast()).query().equal }
}

pub unsafe fn tlist_varattno(tlist: &PgList, idx: i32) -> i32 {
    let expr = unsafe { *list_nth(ptr::from_ref(tlist).cast_mut().cast(), idx).cast::<*mut c_void>().add(1) };
    unsafe { node_view(expr.cast(), false).attno }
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

impl CssMeta<'_> {
    pub fn context(&self) -> Result<&PgExprContext, SiftError> {
        self.ec.ok_or_else(|| SiftError::invariant("missing scope expression context"))
    }

    pub unsafe fn child(&mut self, idx: i32) -> Option<&mut PlanState> {
        if !(0..self.nps).contains(&idx) {
            return None;
        }
        let list = self.ps_list?;
        let child = unsafe { list_nth(list.as_ptr().cast(), idx) };
        unsafe { child.cast::<PlanState>().as_mut() }
    }

    pub unsafe fn eval(&mut self, idx: i32) -> Result<(Datum, bool, u32), SiftError> {
        let list = self
            .expr_list
            .filter(|_| (0..self.nexprs).contains(&idx))
            .ok_or_else(|| SiftError::invariant("missing scope expression"))?;
        let node = unsafe { list_nth(list.as_ptr().cast(), idx) };
        let expr = unsafe { node.cast::<sift_abi::PgNode>().as_ref() }
            .ok_or_else(|| SiftError::invariant("missing scope expression node"))?;
        unsafe { init_and_eval_expr(self.ps.as_mut(), expr, self.ec) }
    }
}

#[inline]
pub unsafe fn css_meta(css: &mut PgCustomScanState) -> CssMeta<'_> {
    unsafe { scan_parts(css) }.1
}

pub unsafe fn scan_parts(css: &mut PgCustomScanState) -> (&mut CScopeStateTail, CssMeta<'_>) {
    let meta = unsafe { leaf::custom_scan::Spec::new(css.as_ptr().cast()).query() };
    let tail = unsafe { &mut *meta.arg0.cast::<CScopeStateTail>() };
    let leaf::custom_scan::Spec { arg1: ps_list, arg2: expr_list, arg3: tlist, arg4: ec, arg5: snap, arg6: ps, .. } =
        meta;
    let inputs = CssMeta {
        nps: meta.index0,
        nexprs: meta.index1,
        ps_list: unsafe { ps_list.cast::<PgList>().as_ref() },
        expr_list: unsafe { expr_list.cast::<PgList>().as_ref() },
        tlist: unsafe { tlist.cast::<PgList>().as_ref() },
        ec: unsafe { ec.cast::<PgExprContext>().as_ref() },
        snap: unsafe { snap.cast::<sift_abi::HostSnap>().as_ref() },
        ps: ps.cast(),
    };
    (tail, inputs)
}

unsafe fn child_run(child: &mut PlanState, rescan: bool) -> Result<Option<&mut HostSlot>, SiftError> {
    let child_p = ptr::from_mut(child).cast::<c_void>();
    unsafe {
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

pub unsafe fn child_next(child: &mut PlanState) -> Result<Option<&mut HostSlot>, SiftError> {
    unsafe { child_run(child, false) }
}

pub unsafe fn child_rescan(child: &mut PlanState) -> Result<(), SiftError> {
    unsafe { child_run(child, true) }.map(drop)
}

pub(super) unsafe fn output_attrs(
    plan: &mut PlanState,
    skip: i32,
    lengths: &mut [i16],
    byval: &mut [bool],
) -> Result<i32, SiftError> {
    let desc =
        call_host_init(leaf::custom_scan::ExecGetResultType::new(ptr::from_mut(plan).cast()), |r, err| unsafe {
            r.call(err)
        })?;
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

pub unsafe fn slot_col(slot: &mut HostSlot, attno: i32) -> Result<(Datum, bool, u32, i16, bool), SiftError> {
    let value =
        call_host_init(leaf::custom_scan::SlotGetattr::new(attno, ptr::from_mut(slot).cast()), |r, err| unsafe {
            r.call(err)
        })?;
    let attr =
        call_host_init(leaf::primitives::TupleDescAttr::new(9, attno, value.arg1), |r, err| unsafe { r.call(err) })?;
    Ok((value.value0 as Datum, value.flag0, attr.oid0, attr.index1 as i16, attr.flag0))
}

unsafe fn eval_in_plan(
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
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((value.value0 as Datum, value.flag0))
}

pub unsafe fn eval_expr(es: &mut ExprState, ec: &PgExprContext) -> Result<(Datum, bool), SiftError> {
    unsafe { eval_in_plan(es, Some(ec), None) }
}

pub unsafe fn init_expr(ps: Option<&mut PlanState>, expr: &sift_abi::PgNode) -> Result<(*mut c_void, u32), SiftError> {
    let expr = ptr::from_ref(expr).cast_mut();
    let ps = ps.map_or(ptr::null_mut(), ptr::from_mut);
    let typ = call_host_init(leaf::primitives::ExprType::new(3, expr.cast()), |r, err| unsafe { r.call(err) })?;
    let state =
        call_host_init(leaf::custom_scan::ExecInitExpr::new(expr.cast(), ps.cast()), |r, err| unsafe { r.call(err) })?;
    Ok((state.arg0.cast(), typ.oid0))
}

pub unsafe fn init_and_eval_expr(
    mut ps: Option<&mut PlanState>,
    expr: &sift_abi::PgNode,
    ec: Option<&PgExprContext>,
) -> Result<(Datum, bool, u32), SiftError> {
    let (es, oid) = unsafe { init_expr(ps.as_deref_mut(), expr) }?;
    let state =
        unsafe { es.cast::<ExprState>().as_mut() }.ok_or_else(|| SiftError::invariant("missing expression state"))?;
    let (value, null) = unsafe { eval_in_plan(state, ec, ps) }?;
    Ok((value, null, oid))
}

/// A matching pair of functions from PostgreSQL's type cache, valid for this query.
#[derive(Debug)]
pub(crate) struct GroupOps {
    eq: ptr::NonNull<FmgrInfo>,
    hash: ptr::NonNull<FmgrInfo>,
}

impl GroupOps {
    pub(crate) unsafe fn hash(&self, coll: u32, value: Datum) -> Result<u32, SiftError> {
        unsafe { hash1_coll(&mut *self.hash.as_ptr(), coll, value) }
    }

    pub(crate) unsafe fn equal(&self, coll: u32, a: Datum, b: Datum) -> Result<bool, SiftError> {
        unsafe { eq2_coll(&mut *self.eq.as_ptr(), coll, a, b) }
    }

    pub(crate) fn install(self, group: &mut super::abi::CSiftScopeDimGroupExec) {
        group.eq = self.eq.as_ptr();
        group.hash = self.hash.as_ptr();
    }
}

pub(crate) unsafe fn type_ops(typid: u32) -> Result<(Option<GroupOps>, i16, bool), SiftError> {
    let ops = call_host_init(leaf::primitives::LookupTypeCache::new(5, typid), |r, err| unsafe { r.call(err) })?;
    let ty = call_host_init(leaf::primitives::GetTyplenbyval::new(typid), |r, err| unsafe { r.call(err) })?;
    let pair = match (ops.flag0, ptr::NonNull::new(ops.arg0.cast()), ptr::NonNull::new(ops.arg1.cast())) {
        (true, Some(eq), Some(hash)) => Some(GroupOps { eq, hash }),
        _ => None,
    };
    Ok((pair, ty.index0 as i16, ty.flag0))
}

pub unsafe fn hash1_coll(fmgr: &mut FmgrInfo, coll: u32, val: Datum) -> Result<u32, SiftError> {
    call_host_init(primitive::DatumGetUint32::new(coll, ptr::from_mut(fmgr).cast(), val as u64), |r, err| unsafe {
        r.call(err)
    })
    .map(|hash| hash.oid0)
}

pub unsafe fn eq2_coll(fmgr: &mut FmgrInfo, coll: u32, a: Datum, b: Datum) -> Result<bool, SiftError> {
    call_host_init(primitive::EqualDatums::new(ptr::from_mut(fmgr).cast(), coll, a as u64, b as u64), |r, err| unsafe {
        r.call(err)
    })
    .map(|equal| equal.equal)
}

pub unsafe fn cmp2_c_coll(fmgr: &mut FmgrInfo, a: Datum, b: Datum) -> Result<i32, SiftError> {
    call_host_init(primitive::DatumGetInt32::new(0, ptr::from_mut(fmgr).cast(), a as u64, b as u64), |r, err| unsafe {
        r.call(err)
    })
    .map(|cmp| cmp.index0)
}

pub unsafe fn datum_copy(d: Datum, byval: bool, len: i16) -> Result<(Datum, usize), SiftError> {
    let copy =
        call_host_init(primitive::DatumGetSize::new(d as u64, byval, i32::from(len)), |r, err| unsafe { r.call(err) })?;
    Ok((copy.value0 as Datum, copy.value1 as usize))
}

#[inline]
pub unsafe fn cstring_to_text(s: &[u8]) -> Result<Datum, SiftError> {
    call_host_init(0usize, |out, err| unsafe {
        f2s_pg_datum_op(7, 0.0, 0, 0, s.len() as i32, 0, 0, s.as_ptr().cast(), out, err)
    })
}

#[inline]
pub unsafe fn tz_is_utc() -> bool {
    let mut oi = 0i32;
    let _ = crate::call_host_ptr(|eb| unsafe {
        f2s_pg_tz_op(-1, 0, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut oi, eb)
    });
    oi != 0
}

pub unsafe fn list_first_int(l: &PgList, idx: i32) -> i32 {
    unsafe {
        let pair = list_nth(ptr::from_ref(l).cast_mut().cast(), idx);
        if node_view(pair.cast(), false).kind != 8 {
            return pg_list_nth_int(pair.cast(), 0);
        }
        primitive::IntVal::new(list_nth(pair.cast(), 0).cast()).query().index0
    }
}
