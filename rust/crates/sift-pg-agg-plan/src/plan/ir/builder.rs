use crate::plan::abi::ir::{
    SiftRsCatalog, SiftRsPathCost, SiftRsPgCaps, SiftRsPgCostParams, SiftRsQueryIr,
    c_bytes_to_string, decode_hook_stage, drop_boxed,
};
use core::ffi::c_char;
use core::slice;
use sift_plan_ir::{
    AdaptiveBranch, BoolOpKind, BuiltinFunc, CmpOp, CoercionKind, ConstVal, CteIr, CteMaterialize,
    ExistingPathSummary, ExprId, ExprIr, ExprKind, ExprProps, IndexId, KnownAggKind, ParamKind,
    PathCost, PgCostParams, PgNodeId, PgRuntimeCaps, QualIr, QueryFlags, QueryIr, RelIdSet, RelIr,
    RteKind, SiftSourceRef, SortGroupIr, StoreAtt, StoreCaps, StoreCatalogSnapshot,
    StoreIndexSnapshot, StoreSchema, StoreStats, TargetEntryIr,
};
use std::sync::Arc;
pub unsafe fn sift_rs_query_ir_new(
    hook_stage: u8,
    upper_kind: u8,
    query_level: u16,
    flags: u32,
    caps: *const SiftRsPgCaps,
    cost_params: *const SiftRsPgCostParams,
) -> *mut SiftRsQueryIr {
    unsafe {
        let mut ir = QueryIr::new(decode_hook_stage(hook_stage, upper_kind));
        ir.query_level = query_level;
        ir.flags = QueryFlags::from_bits(flags);
        if let Some(c) = caps.as_ref() {
            ir.pg_caps = PgRuntimeCaps::from(*c);
        }
        if let Some(p) = cost_params.as_ref() {
            ir.cost_params = PgCostParams::from(*p);
        }
        Box::into_raw(Box::new(SiftRsQueryIr { inner: ir }))
    }
}
pub unsafe fn sift_rs_query_ir_drop(ir: *mut SiftRsQueryIr) {
    unsafe { drop_boxed(ir) };
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRsRelDesc {
    pub rti: u32,
    pub rte_kind: u8,
    pub is_partitioned: bool,
    pub is_inh_parent: bool,
    pub has_sift_source: bool,
    pub sift_is_table: bool,
    pub has_security_barrier: bool,
    pub has_tablesample: bool,
    pub adaptive_branch: u8,
    pub rel_oid: u32,
    pub sift_source_oid: u32,
    pub sift_index_id: u32,
    pub pg_rows: f64,
    pub pg_tuples: f64,
    pub pg_pages: f64,
    pub allvis_frac: f64,
    pub reltarget_width: i32,
    pub cheapest_cost: SiftRsPathCost,
    pub cheapest_path_node: u32,
    pub lateral_relid_mask: u64,
    pub cte_levelsup: u16,
    pub has_func_expr: bool,
    pub func_expr_id: u32,
}
fn decode_rte_kind(k: u8) -> RteKind {
    match k {
        0 => RteKind::Relation,
        1 => RteKind::Subquery,
        2 => RteKind::Join,
        3 => RteKind::Function,
        4 => RteKind::TableFunc,
        5 => RteKind::Values,
        6 => RteKind::Cte,
        7 => RteKind::NamedTupleStore,
        _ => RteKind::Result,
    }
}
fn decode_relid_mask(mask: u64) -> RelIdSet {
    let mut set = RelIdSet::new();
    let mut m = mask;
    while m != 0 {
        let bit = m.trailing_zeros();
        set.insert(bit);
        m &= m - 1;
    }
    set
}
pub unsafe fn sift_rs_query_ir_add_rel(
    ir: *mut SiftRsQueryIr,
    desc: *const SiftRsRelDesc,
    name_ptr: *const c_char,
    name_len: usize,
    cte_name_ptr: *const c_char,
    cte_name_len: usize,
) -> u32 {
    unsafe {
        let (Some(ir_ref), Some(d)) = (ir.as_mut(), desc.as_ref()) else {
            return u32::MAX;
        };
        let name = c_bytes_to_string(name_ptr, name_len);
        let cte_name = if cte_name_ptr.is_null() || cte_name_len == 0 {
            None
        } else {
            Some(c_bytes_to_string(cte_name_ptr, cte_name_len))
        };
        let mut rel = RelIr::table(d.rti, d.rel_oid, name, d.pg_rows);
        rel.rte_kind = decode_rte_kind(d.rte_kind);
        rel.is_partitioned = d.is_partitioned;
        rel.is_inh_parent = d.is_inh_parent;
        rel.pg_tuples = d.pg_tuples;
        rel.pg_pages = d.pg_pages;
        rel.allvis_frac = d.allvis_frac;
        rel.reltarget_width = d.reltarget_width;
        rel.cheapest_cost = PathCost::from(d.cheapest_cost);
        rel.cheapest_path_node = PgNodeId(d.cheapest_path_node);
        rel.has_security_barrier = d.has_security_barrier;
        rel.has_tablesample = d.has_tablesample;
        rel.lateral_relids = decode_relid_mask(d.lateral_relid_mask);
        rel.cte_name = cte_name;
        rel.cte_levelsup = d.cte_levelsup;
        rel.func_expr = d.has_func_expr.then_some(ExprId(d.func_expr_id));
        rel.adaptive_branch = match d.adaptive_branch {
            1 => AdaptiveBranch::Small,
            2 => AdaptiveBranch::Large,
            _ => AdaptiveBranch::None,
        };
        if d.has_sift_source {
            rel.sift_source = Some(SiftSourceRef {
                is_table: d.sift_is_table,
                source_oid: d.sift_source_oid,
                index_ids: vec![IndexId(d.sift_index_id)],
            });
        }
        ir_ref.inner.push_rel(rel).0
    }
}
#[derive(Debug)]
pub struct SiftRsQueryIrAddVarExprArgs {
    pub ir: *mut SiftRsQueryIr,
    pub pg_node: u32,
    pub typid: u32,
    pub typmod: i32,
    pub collation: u32,
    pub props: u32,
    pub rti: u32,
    pub attno: i16,
    pub levelsup: u16,
}
pub unsafe fn sift_rs_query_ir_add_var_expr(
    SiftRsQueryIrAddVarExprArgs {
        ir,
        pg_node,
        typid,
        typmod,
        collation,
        props,
        rti,
        attno,
        levelsup,
    }: SiftRsQueryIrAddVarExprArgs,
) -> u32 {
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return u32::MAX;
    };
    let mut e = ExprIr::new(
        typid,
        ExprKind::Var {
            rti,
            attno,
            levelsup,
            nulling_rels: RelIdSet::new(),
        },
    )
    .with_node(PgNodeId(pg_node));
    e.typmod = typmod;
    e.collid = collation;
    e.props = ExprProps::from_bits(props);
    ir_ref.inner.push_expr(e).0
}
#[derive(Debug)]
pub struct SiftRsQueryIrAddConstExprArgs {
    pub ir: *mut SiftRsQueryIr,
    pub pg_node: u32,
    pub typid: u32,
    pub kind: u8,
    pub i64_val: i64,
    pub f64_val: f64,
    pub text_ptr: *const c_char,
    pub text_len: usize,
}
pub unsafe fn sift_rs_query_ir_add_const_expr(
    SiftRsQueryIrAddConstExprArgs {
        ir,
        pg_node,
        typid,
        kind,
        i64_val,
        f64_val,
        text_ptr,
        text_len,
    }: SiftRsQueryIrAddConstExprArgs,
) -> u32 {
    unsafe {
        let Some(ir_ref) = ir.as_mut() else {
            return u32::MAX;
        };
        let val = match kind {
            1 => ConstVal::Bool(i64_val != 0),
            2 => ConstVal::Int64(i64_val),
            3 => ConstVal::Float64(f64_val),
            4 => {
                let s = c_bytes_to_string(text_ptr, text_len);
                ConstVal::Text(Arc::from(s))
            }
            _ => ConstVal::Null,
        };
        let e = ExprIr::new(typid, ExprKind::Const(val)).with_node(PgNodeId(pg_node));
        ir_ref.inner.push_expr(e).0
    }
}
#[derive(Debug)]
pub struct SiftRsQueryIrAddNodeExprArgs {
    pub ir: *mut SiftRsQueryIr,
    pub pg_node: u32,
    pub typid: u32,
    pub props: u32,
    pub eval_cost: f64,
    pub node_tag: u8,
    pub code: u8,
    pub aux_oid: u32,
    pub args: *const u32,
    pub nargs: u32,
    pub var_relids_mask: u64,
}
pub unsafe fn sift_rs_query_ir_add_node_expr(
    SiftRsQueryIrAddNodeExprArgs {
        ir,
        pg_node,
        typid,
        props,
        eval_cost,
        node_tag,
        code,
        aux_oid,
        args,
        nargs,
        var_relids_mask,
    }: SiftRsQueryIrAddNodeExprArgs,
) -> u32 {
    unsafe {
        let Some(ir_ref) = ir.as_mut() else {
            return u32::MAX;
        };
        let arg_ids: Vec<ExprId> = if args.is_null() || nargs == 0 {
            Vec::new()
        } else {
            (slice::from_raw_parts(args, nargs as usize))
                .iter()
                .map(|&id| ExprId(id))
                .collect()
        };
        let kind = match node_tag {
            0 => ExprKind::Func {
                funcid: aux_oid,
                builtin: decode_builtin(code),
                args: arg_ids,
            },
            1 => ExprKind::Op {
                opno: aux_oid,
                funcid: 0,
                cmp: decode_cmp(code),
                opfamily_strats: Vec::new(),
                negator_cmp: decode_cmp(code).and_then(CmpOp::negate),
                hashable: true,
                args: arg_ids,
            },
            2 => ExprKind::Cast {
                arg: arg_ids.first().copied().unwrap_or(ExprId(0)),
                funcid: 0,
                target_typid: aux_oid,
                coercion: match code {
                    0 => CoercionKind::Func,
                    1 => CoercionKind::Relabel,
                    2 => CoercionKind::ViaIo,
                    3 => CoercionKind::ArrayCoerce,
                    _ => CoercionKind::JsonCast,
                },
            },
            3 => ExprKind::BoolOp {
                op: match code {
                    0 => BoolOpKind::And,
                    1 => BoolOpKind::Or,
                    _ => BoolOpKind::Not,
                },
                args: arg_ids,
            },
            4 => ExprKind::NullTest {
                is_null: code != 0,
                arg_is_row: false,
                arg: arg_ids.first().copied().unwrap_or(ExprId(0)),
            },
            5 => ExprKind::Param {
                kind: match code {
                    0 => ParamKind::Extern,
                    1 => ParamKind::Exec,
                    2 => ParamKind::Sublink,
                    _ => ParamKind::MultiExpr,
                },
                id: aux_oid as i32,
            },
            6 => ExprKind::AggRef {
                aggfnoid: aux_oid,
                kind: Some(decode_agg_kind(code)),
                args: arg_ids,
                distinct: Vec::new(),
                order: Vec::new(),
                filter: None,
                star: code == 0,
                trantype_fixed: true,
                transfn_cost: 0.0,
            },
            _ => {
                let (mut refs, mut m) = (Vec::new(), var_relids_mask);
                while m != 0 {
                    let bit = m.trailing_zeros();
                    refs.push((bit, 0i16));
                    m &= m - 1;
                }
                ExprKind::Opaque { var_refs: refs }
            }
        };
        let mut e = ExprIr::new(typid, kind).with_node(PgNodeId(pg_node));
        e.props = ExprProps::from_bits(props);
        e.eval_cost_per_tuple = eval_cost;
        ir_ref.inner.push_expr(e).0
    }
}
fn decode_builtin(code: u8) -> BuiltinFunc {
    match code {
        1 => BuiltinFunc::DateTrunc,
        2 => BuiltinFunc::DateBin,
        3 => BuiltinFunc::JsonbExtractText,
        4 => BuiltinFunc::JsonbExtract,
        5 => BuiltinFunc::JsonbTypeof,
        6 => BuiltinFunc::JsonbExists,
        7 => BuiltinFunc::JsonbArrayLength,
        8 => BuiltinFunc::JsonbEach,
        9 => BuiltinFunc::JsonbEachText,
        10 => BuiltinFunc::JsonbToRecordset,
        11 => BuiltinFunc::Unnest,
        12 => BuiltinFunc::GenerateSeries,
        13 => BuiltinFunc::SiftScore,
        14 => BuiltinFunc::SiftMatch,
        15 => BuiltinFunc::JsonBuildObject,
        16 => BuiltinFunc::Lower,
        17 => BuiltinFunc::Upper,
        18 => BuiltinFunc::Coalesce,
        19 => BuiltinFunc::NullIf,
        20 => BuiltinFunc::Abs,
        _ => BuiltinFunc::Unknown,
    }
}
fn decode_cmp(code: u8) -> Option<CmpOp> {
    match code {
        1 => Some(CmpOp::Lt),
        2 => Some(CmpOp::Le),
        3 => Some(CmpOp::Eq),
        4 => Some(CmpOp::Ge),
        5 => Some(CmpOp::Gt),
        6 => Some(CmpOp::Ne),
        7 => Some(CmpOp::Contains),
        8 => Some(CmpOp::ContainedBy),
        9 => Some(CmpOp::Overlap),
        10 => Some(CmpOp::Like),
        11 => Some(CmpOp::ILike),
        12 => Some(CmpOp::Regex),
        13 => Some(CmpOp::Match),
        _ => None,
    }
}
fn decode_agg_kind(code: u8) -> KnownAggKind {
    match code {
        0 => KnownAggKind::CountStar,
        1 => KnownAggKind::CountCol,
        2 => KnownAggKind::CountDistinct,
        3 => KnownAggKind::Sum,
        4 => KnownAggKind::SumDistinct,
        5 => KnownAggKind::Avg,
        6 => KnownAggKind::Min,
        7 => KnownAggKind::Max,
        8 => KnownAggKind::BoolAnd,
        9 => KnownAggKind::BoolOr,
        10 => KnownAggKind::ArrayAgg,
        11 => KnownAggKind::StringAgg,
        12 => KnownAggKind::PercentileCont,
        _ => KnownAggKind::Generic,
    }
}
pub unsafe fn sift_rs_query_ir_add_qual(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    expr_id: u32,
    required_relids_mask: u64,
    is_join_clause: bool,
    is_pushed_down: bool,
    position: u32,
) -> u32 {
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return u32::MAX;
    };
    let q = QualIr {
        pg_node: PgNodeId(pg_node),
        expr: ExprId(expr_id),
        required_relids: decode_relid_mask(required_relids_mask),
        is_join_clause,
        is_pushed_down,
        norm_selec: None,
        outer_selec: None,
        position,
    };
    ir_ref.inner.push_qual(q).0
}
pub unsafe fn sift_rs_query_ir_add_target(
    ir: *mut SiftRsQueryIr,
    resno: i16,
    expr_id: u32,
    resjunk: bool,
    sort_group_ref: u32,
    name_ptr: *const c_char,
    name_len: usize,
) {
    unsafe {
        let Some(ir_ref) = ir.as_mut() else {
            return;
        };
        let name = c_bytes_to_string(name_ptr, name_len);
        ir_ref.inner.targets.push(TargetEntryIr {
            resno,
            name,
            expr: ExprId(expr_id),
            resjunk,
            sort_group_ref,
        });
    }
}
#[derive(Debug)]
pub struct SiftRsQueryIrAddSortGroupArgs {
    pub ir: *mut SiftRsQueryIr,
    pub clause_kind: u8,
    pub tle_ref: u32,
    pub has_expr: bool,
    pub expr_id: u32,
    pub eqop: u32,
    pub sortop: u32,
    pub desc: bool,
    pub nulls_first: bool,
    pub hashable: bool,
}
pub unsafe fn sift_rs_query_ir_add_sort_group(
    SiftRsQueryIrAddSortGroupArgs {
        ir,
        clause_kind,
        tle_ref,
        has_expr,
        expr_id,
        eqop,
        sortop,
        desc,
        nulls_first,
        hashable,
    }: SiftRsQueryIrAddSortGroupArgs,
) {
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return;
    };
    let sg = SortGroupIr {
        tle_sort_group_ref: tle_ref,
        expr: has_expr.then_some(ExprId(expr_id)),
        eqop,
        sortop,
        desc,
        nulls_first,
        hashable,
    };
    match clause_kind {
        0 => ir_ref.inner.group_clause.push(sg),
        1 => ir_ref.inner.sort_clause.push(sg),
        _ => ir_ref.inner.distinct_clause.push(sg),
    }
}
#[derive(Debug)]
pub struct SiftRsQueryIrAddCteArgs {
    pub ir: *mut SiftRsQueryIr,
    pub name_ptr: *const c_char,
    pub name_len: usize,
    pub recursive: bool,
    pub materialize: u8,
    pub ref_count: u32,
    pub is_dimension_like: bool,
    pub is_scope_pairs: bool,
    pub has_sift_scan: bool,
    pub has_raising_expr: bool,
    pub has_lateral_ref: bool,
    pub est_rows: f64,
}
pub unsafe fn sift_rs_query_ir_add_cte(
    SiftRsQueryIrAddCteArgs {
        ir,
        name_ptr,
        name_len,
        recursive,
        materialize,
        ref_count,
        is_dimension_like,
        is_scope_pairs,
        has_sift_scan,
        has_raising_expr,
        has_lateral_ref,
        est_rows,
    }: SiftRsQueryIrAddCteArgs,
) {
    unsafe {
        let Some(ir_ref) = ir.as_mut() else {
            return;
        };
        let name = c_bytes_to_string(name_ptr, name_len);
        let mat = match materialize {
            1 => CteMaterialize::Always,
            2 => CteMaterialize::Never,
            _ => CteMaterialize::Default,
        };
        ir_ref.inner.ctes.push(CteIr {
            name,
            recursive,
            materialize: mat,
            ref_count,
            is_dimension_like,
            is_scope_pairs,
            has_sift_scan,
            has_raising_expr,
            has_lateral_ref,
            est_rows,
            body: None,
        });
    }
}
pub unsafe fn sift_rs_query_ir_add_existing_path(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    is_sift_path: bool,
    is_ordered: bool,
    is_native_index_lookup: bool,
    cost: SiftRsPathCost,
    rows: f64,
) {
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return;
    };
    ir_ref.inner.existing_paths.push(ExistingPathSummary {
        pg_node: PgNodeId(pg_node),
        is_sift_path,
        is_ordered,
        is_native_index_lookup,
        cost: PathCost::from(cost),
        rows,
    });
}
pub fn sift_rs_catalog_new() -> *mut SiftRsCatalog {
    Box::into_raw(Box::new(SiftRsCatalog {
        inner: StoreCatalogSnapshot::default(),
    }))
}
pub unsafe fn sift_rs_catalog_drop(cat: *mut SiftRsCatalog) {
    unsafe { drop_boxed(cat) };
}
#[derive(Debug)]
pub struct SiftRsCatalogAddStoreArgs {
    pub cat: *mut SiftRsCatalog,
    pub index_oid: u32,
    pub rel_oid: u32,
    pub is_table: bool,
    pub jsonb_raise_after_quals: bool,
    pub supports_scope_summary: bool,
    pub supports_scope_router: bool,
    pub live_rows: f64,
    pub total_granules: u64,
    pub attnos: *const i16,
    pub typids: *const u32,
    pub natts: u32,
}
pub unsafe fn sift_rs_catalog_add_store(
    SiftRsCatalogAddStoreArgs {
        cat,
        index_oid,
        rel_oid,
        is_table,
        jsonb_raise_after_quals,
        supports_scope_summary,
        supports_scope_router,
        live_rows,
        total_granules,
        attnos,
        typids,
        natts,
    }: SiftRsCatalogAddStoreArgs,
) -> u32 {
    unsafe {
        let Some(cat_ref) = cat.as_mut() else {
            return u32::MAX;
        };
        let mut caps = StoreCaps::f2_default();
        caps.jsonb_raise_after_quals = jsonb_raise_after_quals;
        caps.supports_scope_summary = supports_scope_summary;
        caps.supports_scope_router = supports_scope_router;
        let mut atts = Vec::with_capacity(natts as usize);
        if !attnos.is_null() && !typids.is_null() && natts > 0 {
            let (att_slice, typ_slice) = (
                slice::from_raw_parts(attnos, natts as usize),
                slice::from_raw_parts(typids, natts as usize),
            );
            for (&attno, &typid) in att_slice.iter().zip(typ_slice.iter()) {
                atts.push(StoreAtt {
                    attno,
                    typid,
                    ..StoreAtt::default()
                });
            }
        }
        let snap = StoreIndexSnapshot {
            index_oid,
            rel_oid,
            is_table,
            predicate_implied: true,
            caps,
            schema: StoreSchema {
                is_table,
                lead_att: atts.first().map_or(0, |a| a.attno),
                atts,
                ..StoreSchema::default()
            },
            stats: StoreStats {
                live_rows,
                total_granules,
                ..StoreStats::default()
            },
            ..StoreIndexSnapshot::default()
        };
        cat_ref.inner.push(snap).0
    }
}
