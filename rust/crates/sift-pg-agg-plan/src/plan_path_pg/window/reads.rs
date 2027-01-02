use crate::plan::abi::rewrite::{CAggPlan, CSiftAggRel};
use crate::plan::bridge::pg::planner_reads::{InputStates, SiftColSchemaRef, SiftScopeShow};
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::host::pg::try_pg;
use crate::plan::scope::scan::exec::ScopeShow;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostRel, PgNode};
use sift_f2_agg::abi_consts::{SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_WEEK, SIFT_DATEBIN_YEAR};
use sift_f2_preagg::spec::{SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::fuse_scope::CSiftAggFuseArm;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort;
use sift_pg_base::abi::agg_types::CSiftAggPart;
use sift_pg_base::abi::shared_types::CSiftColSchema;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_core::sys::root::col::abi::{SiftColDef, def_arrlen_head};
use sift_pg_sys::pg::{self as sys, NodeTag};

#[derive(Clone, Copy, Debug)]
pub(crate) struct AggPlanSeed<'a> {
    pub unnest: bool,
    pub elem_fn: u32,
    pub elem_group_leaf: i32,
    pub elem_attno: i32,
    pub relid: u32,
    pub index_cols: usize,
    pub index_keys: *const c_int,
    pub natts: i32,
    pub leaves_first: *const c_int,
    pub leaves_schema: Option<PgRef<'a, SiftColSchemaRef>>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ScopeShowInfo {
    pub summary_oid: u32,
    pub rel: *mut PgNode,
    pub ord: c_int,
    pub key_rel: bool,
    pub key: *const PgNode,
    pub nkeys: i64,
    pub once: bool,
    pub show_grp: bool,
    pub fallback: *const c_char,
}

#[inline]
fn calendar_stride_ok(stride: i64) -> bool {
    matches!(
        stride,
        SIFT_DATEBIN_DAY | SIFT_DATEBIN_WEEK | SIFT_DATEBIN_MONTH | SIFT_DATEBIN_QUARTER | SIFT_DATEBIN_YEAR
    )
}

#[inline]
fn spec_part(spec: &CSiftAggSpec, k: usize) -> CSiftAggPart {
    if let Some(&part) = spec.parts.get(k) { part } else { CSiftAggPart { relid: spec.relid, is_table: spec.is_table } }
}

fn copy_jsonb_in_cx<'a>(
    payload: &[u8],
    cx: PgRef<'a, sys::MemoryContextData>,
) -> Result<PgRef<'a, sys::Jsonb>, SiftError> {
    try_pg(|| {
        // SAFETY: allocates `payload.len()` bytes in `cx` and copies `payload` into that buffer.
        unsafe {
            let mem = sys::MemoryContextAlloc(cx.as_ptr(), payload.len()).cast::<u8>();
            opt_slice_mut(mem, payload.len()).copy_from_slice(payload);
            PgRef::from_raw(mem.cast())
        }
    })?
    .ok_or_else(|| SiftError::invariant("failed to allocate jsonb buffer"))
}

pub(crate) fn jsonb_array_meta(
    payload: &[u8],
    cx: PgRef<'_, sys::MemoryContextData>,
) -> Result<(i64, bool), SiftError> {
    let jb = copy_jsonb_in_cx(payload, cx)?;
    // SAFETY: `jb` points to a freshly copied PostgreSQL `Jsonb` header.
    let hdr = unsafe { (*jb.as_ptr()).root.header };
    let count = (hdr & (sys::JB_CMASK as u32)) as i64;
    let is_array = (hdr & (sys::JB_FARRAY as u32)) != 0 && (hdr & (sys::JB_FSCALAR as u32)) == 0;
    Ok((count, is_array))
}

pub(crate) fn jsonb_array_length_raise(payload: &[u8], cx: PgRef<'_, sys::MemoryContextData>) -> Result<(), SiftError> {
    let jb = copy_jsonb_in_cx(payload, cx)?;
    try_pg(|| {
        // SAFETY: invokes PostgreSQL `jsonb_array_length` on the copied `Jsonb` inside `try_pg`.
        unsafe {
            let _ = sys::DirectFunctionCall1Coll(Some(sys::jsonb_array_length), 0, jb.as_ptr().expose_provenance());
        }
    })
}

pub(crate) fn query_desc_state<'a>(
    qd: PgRef<'a, sys::QueryDesc>,
) -> (Option<&'a sift_abi::PgExecutorState>, Option<PgRef<'a, sys::PlanState>>) {
    // SAFETY: `qd` is a live PostgreSQL `QueryDesc`.
    unsafe {
        let q = &*qd.as_ptr();
        (q.estate.cast::<sift_abi::PgExecutorState>().as_ref(), PgRef::from_raw(q.planstate))
    }
}

pub(crate) fn arm_has_marker(arm: &CSiftAggFuseArm) -> bool {
    let spec = arm.spec.cast::<CSiftAggSpec>();
    // SAFETY: when non-null, `arm.spec` points to a live `CSiftAggSpec`.
    unsafe { !spec.is_null() && !(*spec).marker.is_null() }
}

pub(crate) fn column_has_array_length(schema: PgRef<'_, SiftColSchemaRef>, col: usize) -> bool {
    // SAFETY: `schema` points to a live `CSiftColSchema<SiftColDef>`.
    unsafe {
        let s = &*schema.as_ptr().cast::<CSiftColSchema<SiftColDef>>();
        s.cols().get(col).is_some_and(def_arrlen_head)
    }
}

pub(crate) fn column_is_keymap_type(rel: &HostRel, att: i16) -> bool {
    // SAFETY: `rel` is a live `Relation` and `att` is a 1-based attribute number in its descriptor.
    let typid = unsafe {
        let desc = (*rel.as_ptr().cast::<sys::RelationData>()).rd_att;
        (*sys::TupleDescAttr(desc, (att - 1) as usize)).atttypid
    };
    crate::plan::scope::col_keys::sift_keymap_type(typid)
}

pub(crate) fn join_dsm_bytes() -> u64 {
    let align = sys::MAXIMUM_ALIGNOF as usize;
    let sz = sift_pg_sys::pg_layout().size_siftjoinpardsm;
    ((sz + align - 1) & !(align - 1)) as u64
}

pub(crate) fn fuse_cohort_arms_offset() -> u64 {
    size_of::<CSiftAggFuseCohort>() as u64
}

pub(crate) fn agg_plan_seed_fields(p: &CAggPlan) -> AggPlanSeed<'_> {
    // SAFETY: `p.xseed`, `p.rel`, `p.index`, and `p.leaves.schema` are null or point to live planner structs.
    unsafe {
        let xseed = p.xseed.as_ref();
        let rel = p.rel.cast::<sys::RelOptInfo>().as_ref();
        let ix = p.index.cast::<sys::IndexOptInfo>().as_ref();
        AggPlanSeed {
            unnest: xseed.is_some_and(|x| x.unnest),
            elem_fn: xseed.map_or(0, |x| x.elem.r#fn),
            elem_group_leaf: xseed.map_or(-1, |x| x.elem.group_leaf),
            elem_attno: xseed.map_or(0, |x| x.elem.attno),
            relid: rel.map_or(0, |r| r.relid),
            index_cols: ix.map_or(0, |i| i.ncolumns.min(sys::INDEX_MAX_KEYS as i32).max(0) as usize),
            index_keys: ix.map_or(ptr::null(), |i| i.indexkeys.cast()),
            natts: p.sch.natts,
            leaves_first: p.leaves.first,
            leaves_schema: PgRef::from_raw(p.leaves.schema.cast_mut().cast()),
        }
    }
}

pub(crate) fn two_input_states(ps: PgRef<'_, sys::PlanState>) -> InputStates<'_> {
    // SAFETY: `ps` is a live `PlanState` with a live `plan` pointer.
    unsafe {
        let ps_p = ps.as_ptr();
        let plan = (*ps_p).plan;
        let is_cs = !plan.is_null() && (*plan).type_ == NodeTag::T_CustomScan;
        let cs = if is_cs { plan.cast::<sys::CustomScan>() } else { ptr::null_mut() };
        let inputs = if !cs.is_null() && super::ca_plan::is_two_level_scan(&*cs) {
            let css = ps_p.cast::<sift_abi::PgCustomScanState>().as_ref();
            PgListRef::from_raw(sift_pg_agg_exec::two::exec::sift_agg_two_input_states(css).cast())
        } else {
            PgListRef::NIL
        };
        let aggregate = !cs.is_null() && crate::plan::pb::misc_plan::sift_is_agg_scan(PgRef::from_raw(cs.cast()));
        let cte = if (*ps_p).type_.0 as i32 == sift_pg_sys::pg_layout().t_ctescanstate {
            PgRef::from_raw(sift_pg_sys::pg_cte_scan_state_plan(ps_p.cast()))
        } else {
            None
        };
        InputStates { inputs, aggregate, cte }
    }
}

pub(crate) fn bind_relation_leaves(rel: &CSiftAggRel, leaves: &mut CSiftAggLeaves) -> bool {
    // SAFETY: `rel.ops`, `ops.jsonb`, and `rel.colrel` are null or point to live Sift structures.
    unsafe {
        if !rel.table.is_null() || rel.ops.is_null() {
            return false;
        }
        let ops = &*rel.ops.cast::<CSiftStoreOps>();
        if ops.jsonb.is_null() || !(*ops.jsonb).array_length {
            return false;
        }
        let colrel = &*rel.colrel.cast::<CSiftColRel>();
        leaves.schema = colrel.schema.cast();
        leaves.first = colrel.first;
        leaves.nleaves = colrel.nleaves;
        leaves.json = colrel.json;
        true
    }
}

pub(crate) fn scope_show_fields(s: PgRef<'_, SiftScopeShow>) -> ScopeShowInfo {
    // SAFETY: `s` points to a live `ScopeShow` with a valid `spec` pointer.
    unsafe {
        let sh = &*s.as_ptr().cast::<ScopeShow>();
        let sp = &*sh.spec;
        ScopeShowInfo {
            summary_oid: sp.summary_oid,
            rel: sh.rel,
            ord: sp.ord,
            key_rel: sp.key_rel,
            key: sh.key.cast_const(),
            nkeys: sh.nkeys,
            once: sp.once,
            show_grp: sp.by_key || sp.grouped_const,
            fallback: sh.fallback,
        }
    }
}

pub(crate) fn prunes_partitions_at_start(p: &CAggPlan) -> bool {
    sift_pg_agg_exec::scan::prune::sift_agg_part_prune_at_start(Some(&p.spec))
}

pub(crate) fn bin_fields(spec: &CSiftAggSpec, key_idx: i32) -> Option<(i32, i64, bool)> {
    let n = (spec.nbins.max(0) as usize).min(spec.bin.len());
    spec.bin[..n]
        .iter()
        .find(|b| b.key == key_idx)
        .map(|b| (b.status as i32, b.origin, calendar_stride_ok(b.stride_us)))
}

pub(crate) fn spec_part_source(p: &CAggPlan, leaf: PgRef<'_, sys::RelOptInfo>, k: usize) -> u64 {
    let part = spec_part(&p.spec, k);
    let ix = leaf.indexlist().of::<sys::IndexOptInfo>().find(|i| i.indexoid() == part.relid);
    // SAFETY: `ix` when present is a live `IndexOptInfo` from `leaf.indexlist`.
    let ix_bits = ix.map_or(0u64, |i| unsafe {
        let raw = &*i.as_ptr();
        u64::from(!raw.indexprs.is_null()) << 1
            | u64::from(!raw.indpred.is_null()) << 2
            | ((raw.ncolumns as u64) << 8)
            | ((raw.nkeycolumns as u64) << 16)
    });
    (u64::from(part.relid) << 32) | u64::from(part.is_table) | ix_bits
}

pub(crate) fn spec_part_info(spec: &CSiftAggSpec, k: i32) -> (u32, bool) {
    let part = spec_part(spec, k as usize);
    (part.relid, part.is_table)
}
