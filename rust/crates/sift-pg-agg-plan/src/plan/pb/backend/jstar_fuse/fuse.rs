use super::*;
use crate::pg::NodeOpt;
use crate::plan::fuse::scope::cohort_arms;
use crate::plan::host::{inlines, inspect, pg};
use crate::plan::scope::pg::store;
use sift_abi::{HostMemCtx, PgNode};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_agg_exec::abi::{spec::CSiftAggScanArm, win_topn::CSiftAggScanSrc};
use sift_pg_agg_exec::shared::plan::fuse_scope::{CSiftAggFuseArm, CSiftAggFuseCohort};
use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggStep;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;

type CxOpt<'a> = Option<PgRef<'a, HostMemCtx>>;

pub(crate) fn arm_keys<'a>(
    arm: &mut CSiftAggFuseArm,
    rel: PgRef<'_, sift_abi::HostRel>,
    spec: &'a CSiftAggSpec,
    tb: bool,
) -> Result<(i32, PgListRef<'a, sys::Node>, u32), SiftError> {
    let sys_rel = unsafe { sift_pg_base::pg::planner::live(rel.as_ptr().cast::<sys::RelationData>())? };
    let rid = inspect::relation_info(sys_rel).oid;
    let ops = store_ops_for_oid(rid as u32, tb)?.cast_mut().cast::<PgNode>();
    let (iq_list, la) = unsafe {
        let iq_list = PgListRef::from_raw(spec.indexqual.cast());
        let la = if spec.parts.count() > 0 {
            0
        } else if (inspect::features(crate::plan::host::invoke::live!(ops.cast::<CSiftStoreOps>())).order & (1 << 10))
            != 0
        {
            store::lead_att(ops.cast::<CSiftStoreOps>().as_ref(), rid.into(), tb)? as i64
        } else {
            0
        };
        (iq_list, la)
    };
    let opf = if la > 0 { rel_opf(rel, tb, la, inspect::relation_attr(sys_rel, la).ty)? } else { 0 };
    arm.spec = ptr::from_ref(spec).cast();
    arm.lead_att = la as i32;
    arm.quals = spec.indexqual.cast();
    arm.jsonqual = spec.jsonqual.cast();
    pg::fuse_union(ptr::from_mut(arm).cast())?;
    arm.key_set.n = 0;
    Ok((la as i32, iq_list, opf as u32))
}
pub(crate) fn zone_text_is_utc(constant: PgRef<'_, sys::Const>) -> Result<bool, SiftError> {
    let ta = pg::text_to_cstring(constant.constvalue() as u64)?;
    unsafe {
        let tz = pg_try_call(|| sift_agg_resolve_tz(PgRef::from_raw(ta.cast())))?;
        Ok(tz.is_some() && pg_try_call(|| u64::from(zone_is_utc(tz.as_ptr().cast())))? != 0)
    }
}
pub(crate) fn calendar_step(zone: CxOpt<'_>, step: NodeOpt<'_>, micros: i64, local: bool) -> Result<(), SiftError> {
    let step = unsafe { &mut *step.as_ptr().cast::<CSiftAggStep>() };
    step.us = micros;
    let z = if micros > 0 && local { pg::session_zone(zone.as_ptr().cast())? } else { ptr::null_mut::<PgNode>() };
    step.zone = z.cast();
    Ok(())
}
pub(crate) fn gate_context<'a>(cohort: NodeOpt<'a>) -> Result<(CxOpt<'a>, bool, usize, usize), SiftError> {
    let cohort = unsafe { &*cohort.as_ptr().cast::<CSiftAggFuseCohort>() };
    let cx = pg::small_context(ptr::null_mut(), c"sift fuse gate check".as_ptr().cast())?;
    let (same_keys, narms, union_n) = (cohort.same_keys, cohort.narms as usize, cohort.union_keys.n as usize);
    // SAFETY: `cx` is a newly created live PostgreSQL memory context.
    Ok((unsafe { PgRef::from_raw(cx.cast()) }, same_keys, narms, union_n))
}
pub(crate) fn cohort_arm<'a>(cohort: NodeOpt<'a>, index: usize) -> (NodeOpt<'a>, PgListRef<'a, sys::Node>, bool) {
    unsafe {
        let arms = cohort_arms(&*cohort.as_ptr().cast());
        let spec = &*(*arms[index].as_ptr()).spec.cast::<CSiftAggSpec>();
        let piped = inlines::sift_agg_ext_piped(PgRef::from_raw(spec.ext.cast()));
        (PgRef::from_raw(ptr::from_ref(spec).cast()), PgListRef::from_raw(spec.indexqual.cast()), piped)
    }
}
pub(crate) fn cohort_info(cohort: NodeOpt<'_>) -> (usize, bool) {
    let cohort = unsafe { &*cohort.as_ptr().cast::<CSiftAggFuseCohort>() };
    (cohort.narms as usize, cohort.same_keys)
}
pub(crate) fn fuse_scan_arm<'a>(
    arm: NodeOpt<'a>,
    spec: NodeOpt<'a>,
    index: usize,
    is_part: bool,
) -> PgListRef<'a, sys::Node> {
    if !is_part {
        return cohort_arm(arm, index).1;
    }
    let arms = spec.as_ptr().cast::<CSiftAggScanArm>();
    unsafe { PgListRef::from_raw((*sift_pg_base::guard::opt_slice(arms, index + 1)[index].spec).indexqual.cast()) }
}
pub(crate) fn arm_quals<'a>(
    c: NodeOpt<'a>,
    sr: NodeOpt<'a>,
    base_q: PgListRef<'a, sys::Node>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let (cohort, la, un) = unsafe {
        let cohort = &*c.as_ptr().cast::<CSiftAggFuseCohort>();
        let arms = cohort_arms(&*c.as_ptr().cast());
        (cohort, i64::from((*arms[0].as_ptr()).lead_att), cohort.union_keys.n as usize)
    };
    if un == 0 || la <= 0 {
        return Ok(base_q);
    }
    let (s_ix_null, sys_rel, host_rel) = unsafe {
        let source = &*sr.as_ptr().cast::<CSiftAggScanSrc>();
        let s_ix = source.index;
        let rl = if s_ix.is_null() { source.heap } else { s_ix }.cast::<PgNode>();
        (s_ix.is_null(), sift_pg_base::pg::planner::live(rl)?, sift_pg_base::pg::planner::live(rl)?)
    };
    let ty = inspect::relation_attr(sys_rel, la).ty;
    let mut el = [0u64; 64];
    for (slot, span) in el.iter_mut().zip(&cohort.union_keys.span[..un]) {
        let (lo, hi) = (span.lo, span.hi);
        if hi - 1 != lo {
            return Ok(base_q);
        }
        *slot = sift_abi::datum::from_int(ty as u32, lo) as u64;
    }
    let opf = rel_opf(host_rel, s_ix_null, la, ty)?;
    let ono = if opf != 0 { pg::family_member(opf, ty, ty, 3)? } else { 0 };
    if ono == 0 {
        return Ok(base_q);
    }
    let ti = pg::type_layout(ty as u32)?;
    let ca = pg::construct_array(
        el.as_mut_ptr().cast(),
        ptr::null_mut(),
        ty,
        ti.byval | (ti.align << 8),
        un as i64,
        ti.len,
    )?;
    let mv = pg::make_var(sift_pg_sys::pg_layout().index_var as u32 as u64, la, ty, -1, 0, 0)?;
    let aty = pg::type_array(ty as u32)?;
    let arr_c = pg::make_const(aty, -1, 0, -1, ca as usize as u64, 0, 0)?;
    let oa = pg::operator_info(ono)?;
    let sa = pg::make_or_copy(18, ptr::null_mut())?;
    set_fields!(
        sa,
        ScalarArrayOpExpr,
        opno = (ono) as _,
        opfuncid = (oa.function) as _,
        useOr = true,
        args = pg::list2(mv, arr_c)?.cast(),
        location = (-1i64) as _
    );
    let cp = pg::copy_list(base_q.as_ptr().cast())?;
    let out = pg::append(cp, sa)?;
    // SAFETY: `pg::append` returns a live PG `List`.
    Ok(unsafe { PgListRef::from_raw(out.cast()) })
}
use crate::plan::fields::set_fields;
