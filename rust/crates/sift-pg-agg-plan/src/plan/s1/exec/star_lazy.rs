use super::records::{index_relation, lazy_scan};
use super::*;
use crate::pg::{NodeOpt, opt_abi};
use crate::plan::fields::{child, field, typed};
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::pack;
use crate::plan::host::{operations, pg};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as pg_type;
pub fn starlazy_col_to_key_fields(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let lazy = lazy_scan(a0)?;
    Ok((
        lazy.npay as u32 as u64 | (u64::from(lazy.shared_hit) << 32),
        core::ptr::from_mut(&mut lazy.col_to_key) as u64,
        core::ptr::from_mut(&mut lazy.shared_pay_map) as u64,
        core::ptr::from_mut(&mut lazy.memo) as u64,
    ))
}
pub fn starlazy_shared_fields(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let lazy = lazy_scan(a0)?;
    Ok((
        u64::from(lazy.can_range) | (u64::from(lazy.shared_pay_mask) << 32),
        core::ptr::from_mut(&mut lazy.memo_arena_cap) as u64,
        lazy.shared as u64,
        lazy.orig_budget,
    ))
}
pub fn compare_sort_key(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr()], u[1] = [a1, a2, a3, a4, a5], i = [10]);
    Ok(op_e(operations::star_exec, 3, ap)?.kind as u64)
}
pub fn fetch_row_version(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr()], i = [7]);
    Ok(op_e(operations::star_exec, 3, ap)?.action)
}
pub fn btree_strategy_function(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr()], u[1] = [a1, a2, a3], i = [3]);
    Ok(op_e(operations::star_exec, 2, ap)?.action)
}
pub fn set_starlazy_spec_qual_nodes_fields(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    let lazy = lazy_scan(a0)?;
    lazy.spec.qual_nodes = a1.as_ptr().cast();
    lazy.qual = a2.as_ptr().cast();
    lazy.shared = u2p(a3).cast();
    lazy.shared_hit = a4 != 0;
    lazy.shared_pay_mask = a5 as u32;
    Ok(())
}
pub fn set_planstate_state_fields(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: u64,
) -> Result<(), SiftError> {
    let snap = field!(child!(a4, PlanState, state), EState, es_snapshot);
    let lazy = lazy_scan(a0)?;
    lazy.cx = a1.as_ptr().cast();
    lazy.dim_cx = a2.as_ptr().cast();
    lazy.probe_cx = a3.as_ptr().cast();
    lazy.snapshot = snap.cast();
    lazy.orig_budget = a5;
    Ok(())
}
pub fn planstate_plan_fields(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pl = child!(a0, PlanState, plan);
        let pt = node_tags(pl.as_ptr(), false).2;
        let tag: u64 = match pt {
            18 => 1,
            19 => 2,
            17 => 3,
            25 => 4,
            3 => 5,
            30 => 6,
            5 | 6 => 7,
            8 => 8,
            41 => 9,
            7 => 10,
            42 => 11,
            _ => 0,
        };
        let mut fl = u64::from(child!(pl, Plan, qual).is_some());
        if tag == 5 && field!(pl, Join, jointype.0) as u64 == 0 && child!(pl, Join, joinqual).is_none() {
            fl |= 2;
        }
        if let Some(limit) = typed::<pg_type::Limit>(pl)
            && limit.limit_offset().is_none()
            && limit.limit_option().0 == 0
            && let Some(count) = limit.limit_count().and_then(PgRef::cast::<pg_type::Const>)
            && count.consttype() == sift_abi::pg::INT8OID
            && !count.constisnull()
            && count.constvalue() == 1
        {
            fl |= 4;
        }
        if tag == 8 && child!(pl, Result, resconstantqual).is_some() {
            fl |= 8;
        }
        let is_sqs = node_tags(a0.as_ptr(), false).2 == 34;
        out[1..3].copy_from_slice(&[
            child!(a0, PlanState, lefttree).as_ptr() as u64,
            child!(a0, PlanState, righttree).as_ptr() as u64,
        ]);
        out[3] = if is_sqs { child!(a0, SubqueryScanState, subplan).as_ptr() as u64 } else { 0 };
        tag | (fl << 8) | ((if is_sqs { field!(pl, Scan, scanrelid) as u64 } else { 0 }) << 16)
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn outer_keeps_cubes(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr()], i = [3]);
    Ok(op_e(operations::star_build, 6, ap)?.action)
}
pub fn scan_rel_fields(scan: NodeOpt<'_>) -> (u32, u64) {
    let relid = typed::<pg_type::Scan>(child!(scan, PlanState, plan)).map_or(0, |v| v.scanrelid() as u64);
    (relid as u32, field!(scan, ScanState, ss_current_relation) as u64)
}
pub fn star_lazy_planstate_plan_fields_1_3(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let plan = child!(a0, PlanState, plan);
    let qual = child!(plan, Plan, qual).as_ptr() as u64;
    Ok(if let Some(scan) = typed::<pg_type::IndexOnlyScan>(plan) {
        (
            index_relation(a0),
            scan.indexqual().as_ptr() as u64,
            scan.indextlist().as_ptr() as u64,
            scan.indexorderdir().0 as u32 as u64,
        )
    } else if let Some(scan) = typed::<pg_type::IndexScan>(plan) {
        (index_relation(a0), scan.indexqualorig().as_ptr() as u64, qual, scan.indexorderdir().0 as u32 as u64)
    } else if let Some(scan) = typed::<pg_type::BitmapHeapScan>(plan) {
        (0, scan.bitmapqualorig().as_ptr() as u64, qual, index_relation(child!(a0, PlanState, lefttree)))
    } else {
        (0, 0, qual, 0)
    })
}
pub fn type_cache(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::type_cache(a0, 1)?;
    Ok(ap.eq)
}
pub fn var_attno(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pno = field!(a0, NestLoopParam, paramno) as u64;
        let pv = child!(a0, NestLoopParam, paramval).as_ptr();
        out[1] = read::var_attno(pv);
        pno as u32 as u64
    };
    Ok((out[0], out[1]))
}
pub fn star_lazy_planstate_plan_fields_1_6(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let unique = typed::<pg_type::Unique>(child!(a0, PlanState, plan));
    Ok(unique.map_or((0, 0), |plan| (plan.num_cols() as u32 as u64, plan.uniq_col_idx() as u64)))
}
fn sort_of(state: NodeOpt<'_>) -> Option<PgRef<'_, pg_type::Sort>> {
    let plan = child!(state, PlanState, plan);
    typed::<pg_type::IncrementalSort>(plan).map(|incremental| incremental.sort()).or_else(|| typed(plan))
}
pub fn star_lazy_planstate_plan_fields_1_4(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let Some(sort) = sort_of(a0) else { return Ok((0, 0, 0, 0)) };
    Ok((
        sort.num_cols() as u32 as u64,
        sort.sort_col_idx() as u64,
        sort.sort_operators() as u64,
        sort.collations() as u64,
    ))
}
#[derive(Debug)]
pub struct LazyIndexKeys<'a> {
    pub usable: bool,
    pub keys: &'a [i16],
    pub options: &'a [i16],
    pub collations: &'a [u32],
}
pub fn index_shape(index: NodeOpt<'_>) -> Result<LazyIndexKeys<'_>, SiftError> {
    use crate::guard::opt_slice;
    let r = scan_state(index, 2)?;
    let n = r.action as u32 as usize;
    unsafe {
        Ok(LazyIndexKeys {
            usable: r.action >> 32 != 0,
            keys: opt_slice(r.state.cast(), n),
            options: opt_slice(r.input.cast(), n),
            collations: opt_slice(r.context.cast(), n),
        })
    }
}
pub fn set_starlazy_can_range_fields(a0: NodeOpt<'_>, a1: u64, a2: u64) -> Result<(), SiftError> {
    let lazy = lazy_scan(a0)?;
    lazy.can_range = true;
    lazy.range_ge_proc = a1 as u32;
    lazy.range_le_proc = a2 as u32;
    Ok(())
}
pub fn index_expressions<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(scan_state(a0, 2)?.slot.cast()) })
}
pub fn set_starlazy_heap_fields(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let lazy = lazy_scan(a0)?;
    lazy.heap = a1.as_ptr().cast();
    lazy.index = a2.as_ptr().cast();
    lazy.limit_ps = a3.as_ptr().cast();
    lazy.iss_ps = a4.as_ptr().cast();
    lazy.close_index = false;
    Ok(())
}
pub fn int_key(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key(a0, a1) as u64)
}
pub fn star_lazy_rewrite_ios_expr<'pg>(memory: McxtRef<'pg>, a0: u64, a1: u64) -> Result<NodeOpt<'pg>, SiftError> {
    memory.switch(|| {
        let node = super::super::ast::node_u64(a0);
        let ctx = super::super::ast::node_u64(a1);
        crate::plan::pb::join_star::star_lazy_rewrite_ios_mut(node, ctx).map(opt_abi)
    })
}
pub fn starlazy_spec_fields<'pg>(lazy: NodeOpt<'pg>) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let p = lazy_scan(lazy)?;
    let [a, b, c] = [p.cx.cast(), core::ptr::from_mut(&mut p.spec).cast(), core::ptr::from_mut(&mut p.rd).cast()]
        .map(|ptr| unsafe { PgRef::from_raw(ptr) });
    Ok((a, b, c))
}
pub fn starlazy_memo_cap_fields<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 4], SiftError> {
    let p = lazy_scan(lazy)?;
    Ok([
        core::ptr::from_mut(&mut p.memo_arena_used).cast(),
        core::ptr::from_mut(&mut p.memo_cap).cast(),
        core::ptr::from_mut(&mut p.memo_used).cast(),
        core::ptr::from_mut(&mut p.memo_arena).cast(),
    ]
    .map(|ptr| unsafe { PgRef::from_raw(ptr) }))
}
pub fn cell_flags(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    Ok(lazy::cell_flags(a0, a1)?)
}
pub fn write_payload(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: NodeOpt<'_>, a4: u64) -> Result<(), SiftError> {
    lazy::write_payload(a0, a1, a3, a2, a4)?;
    Ok(())
}
pub fn copy_tid(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(), SiftError> {
    lazy::copy_tid(a0, a1)
}
pub fn starlazy_idx_col_fields<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 4], SiftError> {
    let p = lazy_scan(lazy)?;
    Ok(unsafe {
        [
            PgRef::from_raw(core::ptr::from_mut(&mut p.pay_attnum).cast()),
            PgRef::from_raw(core::ptr::from_mut(&mut p.idx_col).cast()),
            PgRef::from_raw(core::ptr::from_mut(&mut p.key_eq_proc).cast()),
            PgRef::from_raw(core::ptr::from_mut(&mut p.const_skey).cast()),
        ]
    })
}
pub fn lazy_probe_state<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 3], SiftError> {
    let p = lazy_scan(lazy)?;
    Ok([p.probe_cx.cast(), p.snapshot.cast(), p.index.cast()].map(|ptr| unsafe { PgRef::from_raw(ptr) }))
}
pub fn lazy_slot_state<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 4], SiftError> {
    let p = lazy_scan(lazy)?;
    Ok([p.econtext.cast(), p.slot.cast(), p.best_slot.cast(), p.qual.cast()].map(|ptr| unsafe { PgRef::from_raw(ptr) }))
}
pub fn rescan(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, i1: i64) -> Result<(), SiftError> {
    lazy::rescan(a0, a1, a2, i1)?;
    Ok(())
}
pub fn next_slot(a0: NodeOpt<'_>, a1: u64, a2: u64) -> Result<u64, SiftError> {
    Ok(lazy::next_slot(a0, a1, a2)?)
}
pub fn save_tid(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    lazy::save_tid(a0)?;
    Ok(())
}
pub fn star_lazy_resolve_ios_var<'pg>(a0: NodeOpt<'pg>, a1: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(opt_abi(crate::plan::pb::backend::jstar_fuse::join_inputs::planned_var(
        crate::plan::pb::typed(a0),
        crate::plan::pb::typed(a1),
    )))
}
pub fn allocate(memory: McxtRef<'_>) -> Result<PgRef<'_, PgNode>, SiftError> {
    lazy::allocate(memory)
}
pub fn set_starlazy_npay(a0: NodeOpt<'_>, a1: u64) -> Result<(), SiftError> {
    lazy_scan(a0)?.npay = a1 as i32;
    Ok(())
}
pub fn close(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    lazy::close(a0)
}
pub fn tle_by_resno<'pg>(a0: NodeOpt<'pg>, a1: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe {
        PgRef::from_raw(pg::ast_tle_by_resno(child!(child!(a0, PlanState, plan), Plan, targetlist).as_ptr(), a1 as i64))
    })
}
use core::mem::MaybeUninit;
use sift_cost::star::dim_cost::STAR_MAX_KEYS;
use sift_pg_sys::pg::ScanKeyData;
pub fn star_lazy_match_const_col(
    ix: NodeOpt<'_>,
    column: i32,
    expr: NodeOpt<'_>,
    rel: u32,
    quals: NodeOpt<'_>,
    key: &mut MaybeUninit<ScanKeyData>,
) -> Result<bool, SiftError> {
    unsafe {
        crate::plan::pb::join_star::star_lazy_match_const_col_rs(
            ix,
            column,
            crate::plan::pb::expr_ref(expr),
            rel,
            crate::plan::pb::node_list(quals),
            PgRef::from_raw(key.as_mut_ptr()),
        )
    }
}
pub fn strategy(a0: u64, a1: NodeOpt<'_>, a2: u64) -> Result<u64, SiftError> {
    Ok(lazy::strategy(a1, a0, a2)?)
}
pub fn star_lazy_planstate_plan_fields_1_5<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(sort_of(a0).and_then(|sort| unsafe { PgRef::from_raw(sort.nulls_first().cast()) }))
}
pub fn sort_support(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<(), SiftError> {
    lazy::sort_support(a0, a1, a2, a3, a4)?;
    Ok(())
}
pub fn implied(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::ast_implied(a0.as_ptr(), a1.as_ptr(), 0)
}
pub fn init_scan_key(
    a0: NodeOpt<'_>,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: NodeOpt<'_>,
    i2: i64,
) -> Result<(), SiftError> {
    lazy::scan_key(a0, a5, a1, a2, a3, a4, i2)?;
    Ok(())
}
pub fn match_index_keys(
    ix: NodeOpt<'_>,
    offset: i32,
    attrs: &[i16],
    types: &[u32],
    collations: &[u32],
    columns: &mut [i16; STAR_MAX_KEYS],
    eq: &mut [u32; STAR_MAX_KEYS],
) -> Result<bool, SiftError> {
    unsafe {
        crate::plan::pb::join_star::export_star_lazy_match_keys(
            ix,
            PgRef::from_raw(attrs.as_ptr().cast()),
            PgRef::from_raw(types.as_ptr().cast()),
            PgRef::from_raw(collations.as_ptr().cast()),
            PgRef::from_raw(columns.as_mut_ptr().cast()),
            PgRef::from_raw(eq.as_mut_ptr().cast()),
            offset,
            attrs.len() as i32,
        )
    }
}
pub fn set_lazy_index(
    lazy: NodeOpt<'_>,
    ix: NodeOpt<'_>,
    columns: &[i16; STAR_MAX_KEYS],
    eq: &[u32; STAR_MAX_KEYS],
    keys: &mut [MaybeUninit<ScanKeyData>],
    dir: i32,
) -> Result<(), SiftError> {
    unsafe {
        crate::plan::pb::backend::jstar_fuse::join_inputs::lazy_index(
            lazy,
            ix,
            PgRef::from_raw(columns.as_ptr().cast()),
            PgRef::from_raw(eq.as_ptr().cast()),
            PgRef::from_raw(keys.as_mut_ptr().cast()),
            keys.len() as i32,
            dir,
        )
    }
}
