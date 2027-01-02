//! Rust port of `ap_d_s1_plan` / `sift_ap_star_plan` (`op 305`) from `postgres/plan/path/hybrid.c`.

use super::ApHybPlanScratch;
use crate::plan::expr::lower::string_lowering::CSiftAggVexprFull;
use crate::plan::expr::lower::{sift_agg_vexpr_filter, sift_agg_vexpr_quals};
use crate::plan::host::inlines::sift_agg_spec_reads_score;
use crate::plan::host::operations::requests::ApStarPlan;
use crate::plan::host::pg::try_pg;
use crate::plan::pb::exports::card::sift_agg_compile_aggregate;
use crate::plan::qual::predicate_map::sift_agg_numeric_typmod_scale;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput;
use sift_pg_agg_exec::shared::plan::s1::S1Io;
use sift_pg_agg_exec::unnest::leaf::sift_agg_elem_vatt_col;
use sift_pg_agg_exec::win::partsort::{CSiftAggBatch, CSiftAggSource};
use sift_pg_base::abi::agg_types::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::mcxt_switch;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_core::sys::root::col::abi::{SiftColDef, def_arrlen_head};
use sift_pg_sys::pg::{self as sys, NodeTag};

const SIFT_COLT_NUMERIC: u8 = 7;
const SIFT_AGG_BQ_RELID: sys::Index = 1;
const SIFT_AGG_VATT_BASE: i16 = 20_000;
pub(super) const SIFT_AGG_ELEM_VATT: i16 = 25_000;

#[repr(C)]
struct ApS1MutCtx {
    entry: u32,
    arg: u64,
    mode: i64,
}

#[repr(C)]
struct ApS1QualSource {
    src: CSiftAggSource,
    inner: *mut CSiftAggSource,
    rs: *mut c_void,
}

#[repr(C)]
struct ScoreRefs {
    relid: sys::Index,
    found: *mut sys::List,
}

unsafe extern "C-unwind" {
    fn sift_ap_s1_call(entry: u32, io: *mut S1Io);
    fn sift_col_numeric_key_fits(scale: c_int, value: sys::Datum) -> bool;
}

unsafe extern "C-unwind" fn ap_s1_tree_mut(n: *mut sys::Node, ctx: *mut c_void) -> *mut sys::Node {
    if n.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let c = &*ctx.cast::<ApS1MutCtx>();
        let mut io = S1Io { subject: n as usize as u64, input: c.arg, mode: c.mode, ..Default::default() };
        sift_ap_s1_call(c.entry, &mut io);
        io.out[0] as usize as *mut sys::Node
    }
}

unsafe fn ap_s1_cb3(entry: u32, a0: u64, a1: u64, a2: u64, i0: i64) -> u64 {
    unsafe {
        let mut io = S1Io { subject: a0, input: a1, context: a2, mode: i0, ..Default::default() };
        sift_ap_s1_call(entry, &mut io);
        io.out[0]
    }
}

unsafe extern "C" fn ap_s1_sq_next(s: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool {
    unsafe {
        let q = &*s.cast::<ApS1QualSource>();
        ap_s1_cb3(117, q.inner as usize as u64, q.rs as usize as u64, out as usize as u64, 0) != 0
    }
}

unsafe extern "C" fn ap_s1_sq_skip(s: *mut CSiftAggSource, pk: *const i64, pn: *const bool) {
    unsafe {
        let inner = (*s.cast::<ApS1QualSource>()).inner;
        if let Some(skip) = (*inner).skip {
            skip(inner, pk, pn);
        }
    }
}

unsafe extern "C" fn ap_s1_sq_fetch(
    s: *mut CSiftAggSource,
    tag: u64,
    a: *const i16,
    n: c_int,
    v: *mut u64,
    nu: *mut bool,
) -> bool {
    unsafe {
        let inner = (*s.cast::<ApS1QualSource>()).inner;
        match (*inner).fetch {
            Some(fetch) => fetch(inner, tag, a, n, v, nu),
            None => false,
        }
    }
}

unsafe extern "C" fn ap_s1_sq_close(s: *mut CSiftAggSource) {
    unsafe {
        let inner = (*s.cast::<ApS1QualSource>()).inner;
        if let Some(close) = (*inner).close {
            close(inner);
        }
    }
}

#[inline]
unsafe fn hyb_num_stored(ix: sys::Relation, d: &SiftColDef) -> bool {
    unsafe {
        let is_wide = d.lanes > 1;
        if d.col_type != SIFT_COLT_NUMERIC || is_wide {
            return false;
        }
        let ops = crate::hooks::sift_store_ops_require((*ix).rd_id, false).cast::<CSiftStoreOps>();
        !ops.is_null() && !(*ops).hybrid.is_null() && (*(*ops).hybrid).numeric_keys
    }
}

#[inline]
fn vatt_is_json(att: i16) -> bool {
    (SIFT_AGG_VATT_BASE..SIFT_AGG_ELEM_VATT).contains(&att)
}

#[inline(never)]
unsafe fn ap_s1_compile_quals(a: &mut ApStarPlan) {
    unsafe {
        let (p0, p1, p2, p3) = (a.plan, a.input, a.expression, a.target);
        let m = a.kind as c_int;
        let cx = if p0.is_null() { sys::CurrentMemoryContext } else { p0.cast() };
        let old = if m < 2 { mcxt_switch(cx.cast()) } else { ptr::null_mut() };
        let mut sc = *p2.cast::<CSiftAggInput>();
        let mut vx: CSiftAggVexprFull = core::mem::zeroed();
        let ok = if m == 2 {
            sift_agg_vexpr_quals(
                cx.cast(),
                p1.cast(),
                a.value as u32,
                p3.cast(),
                ptr::from_mut(&mut sc).cast(),
                ptr::from_mut(&mut vx).cast(),
            )
        } else {
            crate::hooks::sift_store_ops_any()
                && sift_agg_vexpr_quals(
                    cx.cast(),
                    p1.cast(),
                    SIFT_AGG_BQ_RELID,
                    ptr::null_mut(),
                    ptr::from_mut(&mut sc).cast(),
                    ptr::from_mut(&mut vx).cast(),
                )
                && sc.nmasks == 0
                && vx.zone.is_null()
        };
        if m < 2 {
            mcxt_switch(old);
        }
        if m == 0 || m == 2 {
            a.action = u64::from(ok && (m == 2 || p3.is_null() || vx.ninsets == 0));
        } else if ok {
            *p2.cast::<CSiftAggInput>() = sc;
            let dst = sys::MemoryContextAlloc(cx, size_of::<CSiftAggVexprFull>()).cast::<CSiftAggVexprFull>();
            dst.write(vx);
            a.plan = dst.cast();
        } else {
            a.plan = ptr::null_mut();
        }
    }
}

unsafe fn star_plan_inner(a: &mut ApStarPlan) {
    unsafe {
        let sub = a.action;
        let (p0, p1, p2, p3) = (a.plan, a.input, a.expression, a.target);
        if sub == 0 {
            let mut mc = ApS1MutCtx { entry: a.value as u32, arg: a.flags, mode: a.kind };
            a.plan = sys::expression_tree_mutator_impl(p0.cast(), Some(ap_s1_tree_mut), ptr::from_mut(&mut mc).cast())
                .cast();
        } else if sub == 1 {
            let pr = p0.cast::<sys::Param>();
            let es = p1.cast::<sys::EState>();
            if es.is_null() || (*es).es_param_exec_vals.is_null() {
                a.action = if a.kind != 0 { 2 } else { 0 };
                return;
            }
            let pval = (*es).es_param_exec_vals.add((*pr).paramid as usize);
            if !(*pval).execPlan.is_null() {
                let ecxt = if (*es).es_per_tuple_exprcontext.is_null() {
                    sys::CreateExprContext(es)
                } else {
                    (*es).es_per_tuple_exprcontext
                };
                sys::ExecSetParamPlan((*pval).execPlan, ecxt);
            }
            *a = ApStarPlan {
                action: 1,
                value: (*pval).value as u64,
                flags: u64::from((*pval).isnull),
                ..Default::default()
            };
        } else if sub == 2 {
            let tup = sys::SearchSysCache1(
                sys::SysCacheIdentifier(sift_pg_sys::pg_layout().aggfnoid as u32),
                sys::ObjectIdGetDatum(a.value as u32),
            );
            if tup.is_null() {
                let msg = std::ffi::CString::new(format!("cache lookup failed for aggregate {}", a.value as u32))
                    .unwrap_or_default();
                super::pg_ereport_err(sift_pg_sys::pg::ERRCODE_INTERNAL_ERROR as c_int, &msg, None, None);
            }
            let ag = sys::GETSTRUCT::<sift_pg_sys::FormData_pg_aggregate>(tup);
            *a = ApStarPlan {
                action: u64::from(sift_pg_sys::pg_pg_agg_transfn(ag)),
                value: u64::from(sift_pg_sys::pg_pg_agg_finalfn(ag)),
                flags: u64::from(sift_pg_sys::pg_pg_agg_combinefn(ag)),
                serialize_fn: u64::from(sift_pg_sys::pg_pg_agg_serialfn(ag)),
                deserialize_fn: u64::from(sift_pg_sys::pg_pg_agg_deserialfn(ag)),
                transition_type: u64::from(sift_pg_sys::pg_pg_agg_transtype(ag)),
                ..Default::default()
            };
            sys::ReleaseSysCache(tup);
        } else if sub == 3 {
            ap_s1_compile_quals(a);
        } else if sub == 4 {
            let ix = p0.cast::<sys::RelationData>();
            if ix.is_null() {
                a.action = 0;
            } else {
                *a = ApStarPlan {
                    plan: (*(*ix).rd_index).indkey.values.as_ptr().cast_mut().cast(),
                    action: 1,
                    value: u64::from((*(*ix).rd_index).indnkeyatts as u16),
                    flags: u64::from((*(*ix).rd_indam).amsearcharray),
                    ..Default::default()
                };
            }
        } else if sub == 6 {
            let inner = p1.cast::<CSiftAggSource>();
            let q = sys::MemoryContextAllocZero(p0.cast(), size_of::<ApS1QualSource>()).cast::<ApS1QualSource>();
            *q = ApS1QualSource {
                src: CSiftAggSource {
                    next: Some(ap_s1_sq_next),
                    skip: if (*inner).skip.is_some() { Some(ap_s1_sq_skip) } else { None },
                    fetch: Some(ap_s1_sq_fetch),
                    close: Some(ap_s1_sq_close),
                    _pad: [0; 2],
                },
                inner,
                rs: p2.cast(),
            };
            a.plan = ptr::addr_of_mut!((*q).src).cast();
        } else if sub == 10 {
            if a.kind == 10 {
                let b = CSiftAggBatch { n: a.value as u16, col: p2.cast(), mask: p3.cast(), ..core::mem::zeroed() };
                a.action =
                    u64::from(sift_agg_vexpr_filter(p0.cast(), p1.cast(), ptr::from_ref(&b).cast(), a.relation.cast()));
            } else {
                let mut col = if vatt_is_json(a.attribute as i16) {
                    super::spec_vatt_col(p0.cast(), a.attribute as c_int, a.value as u32, 0)
                } else {
                    sift_agg_elem_vatt_col(a.attribute as c_int, a.value as u32)
                };
                if a.value as u32 == NUMERICOID {
                    col.scale = sift_agg_numeric_typmod_scale(a.flags as i32);
                }
                *p1.cast::<CSiftAggCol>() = col;
            }
        } else if sub == 11 {
            let k = a.kind;
            let sc = p3.cast::<ApHybPlanScratch>();
            if k == 0 {
                let mut sr = ScoreRefs { relid: a.value as u32, found: ptr::null_mut() };
                sift_pg_bm25::planner_maintenance::exports_plan::score_walker(
                    p0.cast::<sift_abi::PgNode>().as_ref(),
                    &mut *ptr::from_mut(&mut sr).cast(),
                );
                a.action = u64::from(!sr.found.is_null());
            } else if k == 3 {
                let cr = p1.cast::<sys::RelationData>();
                let col_rel = &*sift_pg_col::am::index_api::sift_col_rel(cr.cast()).cast::<CSiftColRel>();
                let first_idx = *col_rel.first.add((a.flags as usize) + 1) as usize;
                let d: &SiftColDef = &(*col_rel.schema).cols()[first_idx];
                let array_image = (d.flags & sift_abi::col::SIFT_COLD_NOIMAGE as u16) == 0;
                a.action = if a.attribute == 0 {
                    1u64 | (u64::from(a.value as u32 == NUMERICOID && hyb_num_stored(cr, d)) << 2)
                        | (u64::from(array_image) << 3)
                        | (u64::from(def_arrlen_head(d)) << 4)
                } else {
                    let is_param = !p2.is_null() && (*p2.cast::<sys::Node>()).type_ == NodeTag::T_Param;
                    let is_const_fit = !p2.is_null()
                        && (*p2.cast::<sys::Node>()).type_ == NodeTag::T_Const
                        && sift_col_numeric_key_fits(i32::from(d.scale), (*p2.cast::<sys::Const>()).constvalue);
                    u64::from(hyb_num_stored(cr, d) && (is_param || is_const_fit))
                };
            } else if k == 6 {
                let ls = a.relation.cast::<sys::List>();
                let l0 = (*(*ls).elements.add(0)).ptr_value;
                let l1 = (*(*ls).elements.add(1)).ptr_value;
                let l2 = (*(*ls).elements.add(2)).ptr_value;
                let mut spec_out = MaybeUninit::<CSiftAggSpec>::uninit();
                let mut stl_out = MaybeUninit::<*mut sys::List>::uninit();
                let mut ge_out = MaybeUninit::<*mut sys::List>::uninit();
                let ok = sift_agg_compile_aggregate(
                    PgRef::from_raw(p0.cast()),
                    PgRef::from_raw(p1.cast()),
                    PgRef::from_raw(p2.cast()),
                    PgRef::from_raw(l0.cast()),
                    PgRef::from_raw(l1.cast()),
                    if a.attribute != 0 { Some(&*ptr::addr_of!((*sc).tsch).cast()) } else { None },
                    PgRef::from_raw(l2.cast()),
                    &mut spec_out,
                    &mut stl_out,
                    &mut ge_out,
                );
                if ok {
                    (*sc).spec = spec_out.assume_init();
                    (*sc).scan_tlist = stl_out.assume_init().cast();
                    (*sc).group_exprs = ge_out.assume_init().cast();
                }
                let reads = ok && sift_agg_spec_reads_score(PgRef::from_raw(ptr::addr_of!((*sc).spec).cast()));
                *a = ApStarPlan {
                    plan: if ok { ptr::addr_of_mut!((*sc).spec).cast() } else { ptr::null_mut() },
                    input: if ok { (*sc).scan_tlist.cast() } else { ptr::null_mut() },
                    expression: if ok { (*sc).group_exprs.cast() } else { ptr::null_mut() },
                    action: u64::from(ok) | (u64::from(reads) << 1),
                    ..Default::default()
                };
            } else {
                *a = ApStarPlan {
                    plan: ptr::addr_of_mut!((*sc).tsch).cast(),
                    input: ptr::addr_of_mut!((*sc).spec).cast(),
                    expression: ptr::addr_of_mut!((*sc).pk).cast(),
                    target: ptr::addr_of_mut!((*sc).scan_tlist).cast(),
                    relation: ptr::addr_of_mut!((*sc).group_exprs).cast(),
                    ..Default::default()
                };
            }
        }
    }
}

pub(crate) fn star_plan(a: &mut ApStarPlan) -> Result<(), SiftError> {
    let sub = a.action;
    let fast = sub == 4
        || (sub == 1
            && unsafe {
                let es = a.input.cast::<sys::EState>();
                es.is_null()
                    || (*es).es_param_exec_vals.is_null()
                    || (*(*es).es_param_exec_vals.add((*a.plan.cast::<sys::Param>()).paramid as usize))
                        .execPlan
                        .is_null()
            })
        || (sub == 10 && !matches!(a.kind, 8 | 9 | 10 | 12))
        || (sub == 11 && !matches!(a.kind, 0 | 3 | 6));
    if fast {
        unsafe { star_plan_inner(a) };
        return Ok(());
    }
    try_pg(|| unsafe { star_plan_inner(a) })
}
