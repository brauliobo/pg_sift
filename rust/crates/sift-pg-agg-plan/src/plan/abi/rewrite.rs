#![cfg(feature = "host-pg")]
pub use crate::abi::consts::AGG_REFUSE_COST;
pub use crate::abi::consts::DT_NOBEGIN;
pub use crate::abi::consts::F_DATE_TIMESTAMP;
pub use crate::abi::consts::TIDOID;
pub use crate::abi::consts::{
    AGG_REFUSE_NONE, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM, SVD_PG_EXPR,
};
pub use crate::abi::consts::{PVC_INCLUDE_AGGREGATES, PVC_INCLUDE_WINDOWFUNCS, PVC_RECURSE_PLACEHOLDERS};
pub use crate::abi::consts::{
    SIFT_AGG_BQ_RELID, SIFT_AGG_JHELD_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JPRES_VATT, SIFT_AGG_JVIRT_SPAN,
    SIFT_AGG_JVIRT_VATT, SIFT_AGG_SCALE_DATUM, SIFT_AGG_SCORE_ATTNO,
};
use crate::pg::{NodeOpt, opt_abi};
use crate::plan::abi::star::SIFT_STAR_MAX_PAY;
pub use crate::plan::consts::F_COUNT_ANY;
pub use crate::plan::consts::PG_CATALOG_NAMESPACE;
pub use crate::plan::consts::SIFT_AGG_ARM_SINGLE;
pub use crate::plan::consts::SIFT_OPEN_OPS;
pub use crate::plan::consts::{
    AGG_CMP_NE, AGG_REFUSE_KEY, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_OTHER, AGG_REFUSE_WHERE, SAGG_E_EACH,
    SAGG_E_EACH_TEXT, SAGG_J_FULL_EQUI, SAGG_J_RIGHT_EQUI, SAGG_OUT_KEY, SVD_NUM_EXPR,
};
pub use crate::plan::consts::{
    DATEVAL_NOBEGIN_LONG as DATEVAL_NOBEGIN, F_INT8_NUMERIC, F_NUMERIC_INT4_OID as F_NUMERIC_INT4,
};
pub use crate::plan::consts::{F_DATE_PL_INTERVAL, F_ELEM_CONTAINED_BY_RANGE};
pub use crate::plan::consts::{F_EQSEL_OID as F_EQSEL, F_FLOAT8_FLOAT4_OID as F_FLOAT8_FLOAT4};
pub use crate::plan::consts::{F_UNNEST_ANYARRAY, INDEX_VAR, SELF_ITEM_PTR_ATTNO};
pub use crate::plan::consts::{
    QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES_INT as QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES_INT as QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE_INT as QTW_IGNORE_RANGE_TABLE,
    QTW_IGNORE_RT_SUBQUERIES_INT as QTW_IGNORE_RT_SUBQUERIES,
};
pub use crate::plan::consts::{
    RELKIND_PARTITIONED_TABLE_BYTE as RELKIND_PARTITIONED_TABLE, RELKIND_RELATION_BYTE as RELKIND_RELATION,
    RELOPT_BASEREL_ID as RELOPT_BASEREL, RELOPT_JOINREL_ID as RELOPT_JOINREL,
    RELOPT_OTHER_MEMBER_REL_ID as RELOPT_OTHER_MEMBER_REL,
};
pub use crate::plan::consts::{
    SIFT_AGG_ELEM_PRESENT_ATTNO as SIFT_AGG_ELEM_PRESENT, SIFT_AGG_PARAM_ROWS_ID as SIFT_AGG_PARAM_ROWS,
};
use crate::plan::host::invoke::live;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::agg::{
    SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SUM_DISTINCT,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};
use sift_abi::{HostIndexOptInfo, HostRelOptInfo, PgList, PgNode};
pub use sift_agg_vexpr::ast::F_COUNT_STAR;
use sift_pg_agg_abi::agg::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXElem, SIFT_AGG_RESID_COLS, SIFT_AGG_XSTREAMS, SIFT_STAR_MAX_DIMS,
};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
pub use sift_pg_agg_exec::abi::par::{SAGG_OUT_DIM_HEAP, SAGG_OUT_HEAP, SAGG_OUT_TOTAL};
pub use sift_pg_agg_exec::abi::par::{SIFT_AGG_ROWS_ALL, SIFT_ROWS_MORSELS};
pub use sift_pg_base::abi::consts::AGG_REFUSE_AGGREGATE;
use sift_pg_base::pg::borrow::{PgArray, PgListRef, PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
pub use sift_plan_ir::rewrite_abi_consts::*;
pub const SIFT_AGG_ARM_SEARCH: &[u8] = b"search\0";
pub use sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema;
pub use sift_pg_agg_exec::unnest::leaf::CSiftAggLeaves;
/// C-ABI mirror of `AggPlan` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggPlan {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub rel: *mut HostRelOptInfo,
    pub pg_input: *mut HostRelOptInfo,
    pub out: *mut HostRelOptInfo,
    pub numeric_fallback: *mut sift_pg_sys::pg::Path,
    pub relid: u32,
    pub index: *mut HostIndexOptInfo,
    pub colrel: *const c_void,
    pub leaves: CSiftAggLeaves,
    pub ops: *const c_void,
    pub is_table: bool,
    pub sch: CSiftStoreSchema,
    pub tab_att: *const i16,
    pub part_leaves: *mut PgList,
    pub spec: CSiftAggSpec,
    pub key_bit: *mut c_int,
    pub scan_tlist: *mut PgList,
    pub scan_lookup: *mut sift_pg_sys::pg::HTAB,
    pub generated: *mut PgList,
    pub generated_loaded: bool,
    pub freg: *mut crate::plan::ir::shape_refuse::SiftRsFilterReg,
    pub in_filter: bool,
    pub in_filter_case: bool,
    pub pg_derive: bool,
    pub why: u32,
    pub why_at: *mut PgNode,
    pub batch_ok: bool,
    pub xseed: *mut CSiftAggExt,
    pub pair_src: [*mut c_void; SIFT_AGG_RESID_COLS],
    pub dim_rels: *mut PgList,
    pub dim_pexpr: [[*mut c_void; SIFT_STAR_MAX_PAY]; SIFT_STAR_MAX_DIMS],
    pub gen_vars: *mut PgList,
    pub elem_rel: *mut HostRelOptInfo,
    pub elem_ord_attno: c_int,
    pub series_rel: *mut HostRelOptInfo,
    pub pair_doc: i16,
    pub numeric_paths: bool,
    pub check_path_avg: bool,
    pub members: bool,
    pub score_ok: bool,
    pub text: *mut HostIndexOptInfo,
    pub text_quals: *mut PgList,
    pub text_queries: *mut PgList,
    pub sub_qual: *const sift_pg_sys::pg::RestrictInfo,
    pub key_quals: *mut PgList,
    pub batch_quals: *mut PgList,
    pub tests: *mut PgList,
    pub test_dims: *const PgList,
    pub elem_map: *const c_int,
    pub elem_stream: c_int,
    pub heap_rows: bool,
    pub unmatched_null: bool,
    pub derive_raises: bool,
    pub kexpr_raises: bool,
    pub jexpr_order: c_int,
    pub jexpr_last_order: c_int,
    pub jexpr_unordered: bool,
    pub ext_on_keeps_fact: bool,
    pub ext_no_fanout: bool,
    pub rows_from_store: bool,
    pub cuts: *mut PgList,
    pub lift_rows: f64,
    pub route_why: *const c_char,
    pub no_rewrite: bool,
    pub par_only: bool,
    pub dead_dim_idx: c_int,
    pub dead_dim_startup: f64,
    pub dead_dim_total: f64,
    pub scan: *const c_void,
}
sift_pg_base::from_zeros!(CAggPlan);
impl CAggPlan {
    #[cfg(feature = "host-pg")]
    pub(crate) fn as_node(&self) -> NodeOpt<'_> {
        unsafe { crate::pg::borrow_node(core::ptr::from_ref(self).cast_mut()) }
    }

    #[cfg(feature = "host-pg")]
    pub(crate) fn as_node_mut(&mut self) -> NodeOpt<'_> {
        unsafe { crate::pg::borrow_node(core::ptr::from_mut(self)) }
    }

    pub fn zero() -> Self {
        FromZeros::new_zeroed()
    }
}
/// C-ABI mirror of `SiftAggRel` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggRel {
    pub relid: u32,
    pub reloid: u32,
    pub index: *const HostIndexOptInfo,
    pub colrel: *const c_void,
    pub table: *const CSiftStoreSchema,
    pub ops: *const c_void,
    pub notnull: *const sift_abi::PgBitmapset,
    pub numeric_paths: bool,
    pub int_casts: bool,
}
pub use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
pub use sift_pg_agg_exec::abi::agg::CSiftAggFunc;
/// C-ABI mirror of `SiftAggCostIn` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCostIn {
    pub open: f64,
    pub qual_row: f64,
    pub tuples: f64,
    pub rows: f64,
    pub pages: f64,
    pub f_prune: f64,
    pub row_frac: f64,
    pub groups: f64,
    pub f_join: f64,
    pub ncols_read: c_int,
    pub natts: c_int,
}
/// C-ABI mirror of `SiftAggCompileSnap` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCompileSnap {
    pub nderive: c_int,
    pub derive_raises: bool,
    pub nfcols: c_int,
    pub nfilters: c_int,
    pub nfreg: c_int,
    pub npgexpr: c_int,
    pub njmembers: c_int,
    pub njexpr: c_int,
    pub jexpr_row: bool,
    pub nrcol: c_int,
    pub elem: CSiftAggXElem,
    pub elem_nnames: c_int,
    pub nstreams: c_int,
    pub streams: [CSiftAggXElem; SIFT_AGG_XSTREAMS - 1],
    pub stream_nnames: [c_int; SIFT_AGG_XSTREAMS - 1],
    pub npay: [c_int; SIFT_STAR_MAX_DIMS],
    pub jexpr_last_order: c_int,
    pub jexpr_unordered: bool,
    pub heap_rows: bool,
}
sift_pg_base::from_zeros!(CSiftAggCompileSnap);
pub type ResolveColumn =
    unsafe extern "C" fn(*mut c_void, *const sift_pg_sys::pg::Expr, bool, *mut CSiftAggCol) -> bool;
/// C-ABI mirror of `SiftAggResolver` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggResolver {
    pub column: Option<ResolveColumn>,
    pub ctx: *mut c_void,
    pub arith_ok: bool,
    pub elem_relid: u32,
}
pub use crate::abi::sift_types::CSiftAggKey;
pub use crate::plan::abi::scope::{
    CSiftScopeLayout, CSiftScopeLayoutDim, CSiftScopeLayoutListCube, CSiftScopeLayoutRollup,
};
#[inline]
pub fn agg_class(typid: u32) -> u32 {
    match typid {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}
#[inline]
pub fn agg_col_class(c: &CSiftAggCol) -> u32 {
    if c.scale == SIFT_AGG_SCALE_DATUM || c.typid == JSONBOID { SAGG_C_DATUM } else { agg_class(c.typid) }
}
#[inline]
pub fn agg_vatt_raises(att: i32) -> bool {
    const JF8: i32 = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
    (JF8..SIFT_AGG_JPRES_VATT).contains(&att) || att >= SIFT_AGG_JINT_VATT
}
#[inline]
pub fn agg_spec_rows_fetch(spec: &CSiftAggSpec) -> bool {
    if spec.out.is_null() || spec.nout <= 0 {
        return false;
    }
    for i in 0..spec.nout as usize {
        if unsafe { (*spec.out.add(i)).from } == SAGG_OUT_HEAP {
            return true;
        }
    }
    false
}
#[inline]
pub fn agg_ext_piped(ext: Option<&CSiftAggExt>) -> bool {
    ext.is_some_and(|x| x.ndims > 0 || x.series.lo > 0)
}
#[inline]
pub fn agg_ext_stream(ext: &CSiftAggExt, stream: i32) -> &CSiftAggXElem {
    if stream <= 0 { &ext.elem } else { &ext.streams[(stream - 1) as usize] }
}
#[inline]
pub fn agg_refused_at(p: &mut CAggPlan, why: u32, at: NodeOpt<'_>) -> bool {
    if p.why == AGG_REFUSE_NONE {
        p.why = why;
        p.why_at = at.as_ptr().cast();
    }
    false
}
pub fn agg_kind_distinct(k: u32) -> bool {
    matches!(k, SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
}
pub fn agg_kind_reads_column(k: u32) -> bool {
    !matches!(k, SAGG_COUNT_STAR | SAGG_GROUPING | SAGG_COUNT_ROWS)
}
pub fn agg_kind_valued(k: u32) -> bool {
    matches!(k, SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
}
pub fn agg_arg_cmp_type(typid: u32) -> bool {
    matches!(agg_class(typid), SAGG_C_I32 | SAGG_C_I64 | SAGG_C_F64) && typid != NUMERICOID
}
pub fn agg_star_preserves_dim(mode: u32) -> bool {
    matches!(mode, SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | 10 | 11)
}
pub fn agg_vatt_is_json(att: i32) -> bool {
    att >= SIFT_AGG_JVIRT_VATT
}
pub fn agg_vatt_is_presence(att: i32) -> bool {
    (SIFT_AGG_JPRES_VATT..SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN).contains(&att)
}
pub fn zero_col() -> CSiftAggCol {
    FromZeros::new_zeroed()
}
pub fn zero_spec() -> CSiftAggSpec {
    FromZeros::new_zeroed()
}

use crate::plan::bridge::pg::{copy_object, tlist_add};
use crate::plan::cte::cols_api;
use crate::plan::host::rewrite as nodes;
use crate::plan::join::search::spec::prepare_seed;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_exec::abi::{cost::CSiftAggAggPrice, win_topn::CSiftStoreOps};
use sift_pg_sys::pg as sys;

pub(crate) struct PlanInputs<'a> {
    pub planner: Option<PgRef<'a, sys::PlannerInfo>>,
    pub base: Option<PgRef<'a, sys::RelOptInfo>>,
    pub output: Option<PgRef<'a, sys::RelOptInfo>>,
    pub input: Option<PgRef<'a, sys::RelOptInfo>>,
    pub element: Option<PgRef<'a, sys::RelOptInfo>>,
    pub series: bool,
    pub source_index: Option<PgRef<'a, sys::IndexOptInfo>>,
    pub store: Option<PgRef<'a, CSiftStoreOps>>,
    pub price: Option<PgRef<'a, CSiftAggAggPrice>>,
    pub fallback: Option<PgRef<'a, sys::Path>>,
    pub has_text: bool,
    pub test_dims: PgListRef<'a, sys::Node>,
    pub sub_qual: Option<PgRef<'a, sys::RestrictInfo>>,
    pub key_quals: PgListRef<'a, sys::Node>,
}

impl<'a> PlanInputs<'a> {
    pub(crate) fn base_entry(&self) -> Option<PgRef<'a, sys::RangeTblEntry>> {
        self.planner?.rte(self.base?.relid())
    }
}

impl CAggPlan {
    pub(crate) fn inputs(&self) -> PlanInputs<'_> {
        // SAFETY: the planner owns these optional relations throughout the borrow of the plan.
        unsafe {
            PlanInputs {
                planner: PgRef::from_raw(self.root.cast()),
                base: PgRef::from_raw(self.rel.cast()),
                output: PgRef::from_raw(self.out.cast()),
                input: PgRef::from_raw(self.pg_input.cast()),
                element: PgRef::from_raw(self.elem_rel.cast()),
                series: !self.series_rel.is_null(),
                source_index: PgRef::from_raw(self.index.cast()),
                store: PgRef::from_raw(self.ops.cast()),
                price: PgRef::from_raw(self.scan.cast()),
                fallback: PgRef::from_raw(self.numeric_fallback),
                has_text: !self.text.is_null(),
                test_dims: PgListRef::from_raw(self.test_dims.cast_mut().cast()),
                sub_qual: PgRef::from_raw(self.sub_qual),
                key_quals: PgListRef::from_raw(self.key_quals.cast()),
            }
        }
    }

    pub(crate) fn has_tests(&self) -> bool {
        !self.tests.is_null()
    }

    pub(crate) fn tests_slice(&self) -> Result<&[crate::plan::unnest::exists::TestBuilt], SiftError> {
        if self.tests.is_null() {
            return Ok(&[]);
        }
        // SAFETY: `self.tests` was stored by `store_tests` via `McxtRef::own` and is never mutated afterward.
        let owned = unsafe {
            sift_pg_base::pg::PgOwned::<Vec<crate::plan::unnest::exists::TestBuilt>>::from_opaque(self.tests.cast())
        }?;
        Ok(owned.into_mut().map_or(&[], |v| v.as_slice()))
    }

    pub(crate) fn store_tests(&mut self, tests: Vec<crate::plan::unnest::exists::TestBuilt>) -> Result<(), SiftError> {
        use sift_pg_base::pg::McxtOps;
        if tests.is_empty() {
            self.tests = ptr::null_mut();
            return Ok(());
        }
        // SAFETY: runs on the backend thread with the planner's `CurrentMemoryContext` active.
        let owned = sift_pg_base::pg::mcxt::with_current(|cx| cx.own(tests).map(|o| o.as_opaque()))?;
        self.tests = owned.cast();
        Ok(())
    }

    pub(crate) fn elem_map_slice(&self, len: usize) -> &[c_int] {
        // SAFETY: `elem_map` is null or holds at least `len` slot mappings.
        unsafe { sift_pg_base::guard::opt_slice(self.elem_map, len) }
    }

    pub(crate) fn set_elem_rel(&mut self, rel: NodeOpt<'_>) {
        self.elem_rel = rel.as_ptr().cast();
    }

    pub(crate) fn set_xseed(&mut self, seed: Option<PgRef<'_, CSiftAggExt>>) {
        self.xseed = seed.as_ptr();
    }

    pub(crate) fn bind_relations(
        &mut self,
        root: crate::pg::PlanRootOpt<'_>,
        fact: crate::pg::PlanRelOpt<'_>,
        input: crate::pg::PlanRelOpt<'_>,
        output: crate::pg::PlanRelOpt<'_>,
    ) {
        self.root = root.as_ptr();
        self.rel = fact.as_ptr();
        self.pg_input = input.as_ptr();
        self.out = output.as_ptr();
    }

    pub(crate) fn ext(&self) -> Option<&CSiftAggExt> {
        // SAFETY: `spec.ext` stays live for the lifetime of the plan.
        unsafe { self.spec.ext.as_ref() }
    }

    pub(crate) fn seed(&self) -> Option<&CSiftAggExt> {
        // SAFETY: the seed stays initialized and read-only while compiling its expressions.
        unsafe { self.xseed.as_ref() }
    }

    pub(crate) fn seed_mut(&mut self) -> Result<&mut CSiftAggExt, SiftError> {
        // SAFETY: this plan owns its initialized seed throughout compilation.
        unsafe { self.xseed.as_mut() }.ok_or_else(|| SiftError::invariant("join plan requires a seed"))
    }

    pub(crate) fn scan_targets(&self) -> PgListRef<'_, sys::TargetEntry> {
        // SAFETY: tlist_add builds this list of target entries in the plan context.
        unsafe { PgListRef::from_raw(self.scan_tlist.cast()) }
    }

    pub(crate) fn for_relation(
        root: PgRef<'_, sys::PlannerInfo>,
        base: PgRef<'_, sys::RelOptInfo>,
        output: PgRef<'_, sys::RelOptInfo>,
    ) -> Self {
        Self {
            root: root.as_ptr().cast(),
            rel: base.as_ptr().cast(),
            out: output.as_ptr().cast(),
            batch_ok: true,
            ..Self::zero()
        }
    }

    pub(crate) fn set_output(&mut self, output: PgRef<'_, sys::RelOptInfo>) {
        self.out = output.as_ptr().cast();
    }

    pub(crate) fn choose_numeric_path(&mut self) -> Result<(), SiftError> {
        // SAFETY: the fact planner receives the current plan for this call.
        self.spec.exact_numeric_paths = crate::ile::jsonb::sift_agg_fact_numeric_paths(self)?.as_ptr().cast();
        self.numeric_fallback = if self.spec.exact_numeric_paths.is_null() {
            ptr::null_mut()
        } else {
            crate::plan::rewrites::path_build::postgres_join_path_impl(self)?.as_ptr().cast()
        };
        if self.numeric_fallback.is_null() {
            self.spec.exact_numeric_paths = ptr::null_mut();
        }
        Ok(())
    }

    pub(crate) fn partition_leaves(&self) -> PgListRef<'_, sys::Node> {
        unsafe { PgListRef::from_raw(self.part_leaves.cast()) }
    }
    pub(crate) fn set_leaves(&mut self, leaves: PgListRef<'_, sys::Node>) {
        self.part_leaves = leaves.as_ptr().cast();
    }

    pub(crate) fn table_attributes(&self) -> &[i16] {
        // SAFETY: table binding installs one attribute per schema column, or no map.
        unsafe { sift_pg_base::guard::opt_slice(self.tab_att, self.sch.natts.max(0) as usize) }
    }

    pub(crate) fn column_count(&self) -> i32 {
        if self.colrel.is_null() { self.sch.natts } else { nodes::column_relation(self.colrel.cast())[1] as i32 }
    }

    pub(crate) fn retain_source(&mut self, parent: PgRef<'_, sys::RelOptInfo>) -> Result<(), SiftError> {
        use crate::plan::host::rewrite::set;
        use sift_pg_base::pg::McxtOps;
        // SAFETY: copy the live partition bindings into the current context before releasing their owner.
        sift_pg_base::pg::mcxt::with_current(|cx| unsafe {
            if let Some(ix) = self.inputs().source_index {
                let cp = crate::plan::host::pg::make_or_copy(25, ix.as_ptr().cast())?;
                set::index_expressions(
                    PgRef::from_raw(cp),
                    copy_object(PgRef::from_raw(ix.indpred().as_ptr().cast()))?,
                    copy_object(PgRef::from_raw(ix.indexprs().as_ptr().cast()))?,
                );
                let keys = ix.key_columns();
                let dst = cx.alloc_zeroed_slice::<i32>(keys.len())?;
                for (slot, key) in dst.iter_mut().zip(keys.iter()) {
                    *slot = key;
                }
                set::index_keys(PgRef::from_raw(cp), PgRef::from_raw(dst.as_mut_ptr().cast()));
                self.index = cp.cast();
            }
            if !self.tab_att.is_null() {
                let attrs = sift_pg_base::guard::opt_slice(self.tab_att, (parent.max_attr() as usize).max(1));
                self.tab_att = cx.alloc_slice(attrs)?.as_ptr();
            }
            Ok(())
        })
    }

    pub(crate) fn intersect_store(&mut self, oid: u64, table: u64) -> Result<(), SiftError> {
        use crate::hooks::{store_caps_intersect, store_ops_for_oid};
        let cx = crate::plan::host::snapshot::planner_settings().current_context;
        let ops = store_ops_for_oid(oid as u32, table != 0)?;
        self.ops = unsafe { store_caps_intersect(self.ops, ops.cast(), cx.cast())? };
        Ok(())
    }

    pub(crate) fn clear_refusal(&mut self) {
        self.why = AGG_REFUSE_NONE;
        self.why_at = ptr::null_mut();
    }

    pub(crate) fn reset_spec(&mut self) -> Result<(), SiftError> {
        prepare_seed(self)?;
        let jmem = self.spec.jmembers;
        self.spec = zero_spec();
        self.spec.relid = self.relid;
        self.spec.is_table = self.is_table;
        self.use_seed();
        self.spec.jmembers = jmem;
        Ok(())
    }
    pub(crate) fn reset_registry(&mut self) -> Result<(), SiftError> {
        self.freg = sift_pg_base::pg::mcxt::with_current(|cx| {
            Ok::<_, SiftError>(crate::plan::pb::core::freg_create_rs(cx)? as *mut _)
        })?;
        self.clear_refusal();
        Ok(())
    }
    pub(crate) fn use_seed(&mut self) {
        self.spec.ext = self.xseed;
    }
    pub(crate) fn begin_compile(
        &mut self,
        exprs: PgListRef<'_, sys::Node>,
        having: Option<PgRef<'_, sys::Node>>,
    ) -> Result<(), SiftError> {
        self.reset_spec()?;
        self.reset_registry()?;
        self.scan_tlist = ptr::null_mut();
        self.gen_vars = ptr::null_mut();
        self.text_quals = ptr::null_mut();
        self.text_queries = ptr::null_mut();
        self.scan_lookup = ptr::null_mut();
        self.text = ptr::null_mut();
        self.jexpr_order = 0;
        self.jexpr_last_order = 0;
        self.jexpr_unordered = false;
        self.cuts = sift_pg_base::pg::mcxt::with_current(|cx| {
            Ok::<_, SiftError>(crate::plan::pb::misc::slice_cuts_rs(cx, exprs, having)?.as_ptr().cast())
        })?;
        Ok(())
    }

    pub(crate) fn append_target(&mut self, expr: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
        let mut list = crate::plan::pb::node_list(crate::plan::fields::list_node(self.scan_targets()));
        tlist_add(&mut list, copy_object(opt_abi(Some(expr)))?, None, false)?;
        self.scan_tlist = list.as_ptr().cast();
        Ok(())
    }

    pub(crate) fn dimensions(&self) -> PgListRef<'_, sys::RelOptInfo> {
        // SAFETY: dim_rels is the planner's ordered list of dimension relations.
        unsafe { PgListRef::from_raw(self.dim_rels.cast()) }
    }

    pub(crate) fn cut_list(&self) -> PgListRef<'_, sys::Aggref> {
        unsafe { PgListRef::from_raw(self.cuts.cast()) }
    }

    pub(crate) fn text_filters(&self) -> PgListRef<'_, sys::Node> {
        // SAFETY: the text qualifiers belong to the plan until the next compile.
        unsafe { PgListRef::from_raw(self.text_quals.cast()) }
    }

    pub(crate) fn install_keys(&mut self, bits: sift_pg_base::pg::PgSlice<'_, i32>) -> Result<(), SiftError> {
        if self.inputs().planner.is_some_and(|r| r.processed_group_clause().len() > bits.len()) {
            return Err(SiftError::invariant("missing group key slots"));
        }
        self.key_bit = bits.leak().as_mut_ptr();
        Ok(())
    }
    pub(crate) fn key_index(&self, sref: u32) -> Option<i32> {
        let groups = self.inputs().planner?.processed_group_clause();
        let i = groups.iter().position(|n| {
            n.and_then(|n| n.cast::<sys::SortGroupClause>()).is_some_and(|c| c.tle_sort_group_ref() == sref)
        })?;
        // SAFETY: compile_keys initializes at least the processed group clause prefix.
        unsafe { PgArray::from_raw(self.key_bit, groups.len() as i32) }.get(i).filter(|&k| k >= 0)
    }

    pub(crate) fn relation_input(&self) -> Result<CSiftAggRel, SiftError> {
        let relid = self.inputs().base.map_or(0, |r| r.relid() & 0xffff);
        let notnull = cols_api::plan_rows_notnull_rs(self)?;
        let int_casts = if !self.ops.is_null() {
            let jbits = nodes::features(live!(self.ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()))[2];
            let has_j =
                nodes::store_ops(live!(self.ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()))[2] != 0;
            has_j && ((jbits >> 2) & 1) != 0 && (self.members || (jbits & 1) != 0)
        } else {
            false
        };
        Ok(CSiftAggRel {
            relid,
            reloid: self.relid,
            index: self.index.cast(),
            colrel: self.colrel,
            table: if self.is_table { &raw const self.sch } else { ptr::null() },
            ops: self.ops,
            notnull: notnull.as_ptr().cast(),
            numeric_paths: false,
            int_casts,
        })
    }
}
