//! Single-pass C-ABI builder for `QueryIr` and `StoreCatalogSnapshot`.

use core::ffi::c_char;
use core::slice;
use std::sync::Arc;

use sift_plan_ir::{
    AdaptiveBranch, BoolOpKind, BuiltinFunc, CmpOp, CoercionKind, ConstVal, CteIr, CteMaterialize,
    ExistingPathSummary, ExprId, ExprIr, ExprKind, ExprProps, IndexId, KnownAggKind, ParamKind,
    PathCost, PgCostParams, PgNodeId, PgRuntimeCaps, QualIr, QueryFlags, QueryIr, RelIdSet, RelIr,
    RteKind, SiftSourceRef, SortGroupIr, StoreAtt, StoreCaps, StoreCatalogSnapshot,
    StoreIndexSnapshot, StoreSchema, StoreStats, TargetEntryIr,
};

use crate::plan::abi::ir::{
    SiftRsCatalog, SiftRsPathCost, SiftRsPgCaps, SiftRsPgCostParams, SiftRsQueryIr,
    c_bytes_to_string, decode_hook_stage, drop_boxed,
};

/// Creates a new `QueryIr` handle for one planner hook invocation.
///
/// # Safety
/// `caps` and `cost_params` may be null (defaults apply) or valid pointers.
pub unsafe fn sift_rs_query_ir_new(
    hook_stage: u8,
    upper_kind: u8,
    query_level: u16,
    flags: u32,
    caps: *const SiftRsPgCaps,
    cost_params: *const SiftRsPgCostParams,
) -> *mut SiftRsQueryIr {
    let mut ir = QueryIr::new(decode_hook_stage(hook_stage, upper_kind));
    ir.query_level = query_level;
    ir.flags = QueryFlags::from_bits(flags);
    // SAFETY: caller passes null or a valid `SiftRsPgCaps` pointer.
    if let Some(c) = unsafe { caps.as_ref() } {
        ir.pg_caps = PgRuntimeCaps::from(*c);
    }
    // SAFETY: caller passes null or a valid `SiftRsPgCostParams` pointer.
    if let Some(p) = unsafe { cost_params.as_ref() } {
        ir.cost_params = PgCostParams::from(*p);
    }
    Box::into_raw(Box::new(SiftRsQueryIr { inner: ir }))
}

/// Drops a `QueryIr` handle.
///
/// # Safety
/// `ir` must be null or returned by `sift_rs_query_ir_new`.
pub unsafe fn sift_rs_query_ir_drop(ir: *mut SiftRsQueryIr) {
    // SAFETY: caller transfers ownership back from `sift_rs_query_ir_new`.
    unsafe { drop_boxed(ir) };
}

/// C-ABI relation descriptor passed during single-pass extraction.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// Appends a relation to `QueryIr`, returning its dense `RelId`.
///
/// # Safety
/// `ir` and `desc` must be valid pointers; `name_ptr` must be null or valid for `name_len` bytes.
pub unsafe fn sift_rs_query_ir_add_rel(
    ir: *mut SiftRsQueryIr,
    desc: *const SiftRsRelDesc,
    name_ptr: *const c_char,
    name_len: usize,
    cte_name_ptr: *const c_char,
    cte_name_len: usize,
) -> u32 {
    // SAFETY: caller provides valid pointers for `ir` and `desc`.
    let (Some(ir_ref), Some(d)) = (unsafe { ir.as_mut() }, unsafe { desc.as_ref() }) else {
        return u32::MAX;
    };
    // SAFETY: caller upholds `name_ptr`/`name_len` validity.
    let name = unsafe { c_bytes_to_string(name_ptr, name_len) };
    let cte_name = if cte_name_ptr.is_null() || cte_name_len == 0 {
        None
    } else {
        // SAFETY: caller upholds `cte_name_ptr`/`cte_name_len` validity.
        Some(unsafe { c_bytes_to_string(cte_name_ptr, cte_name_len) })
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

/// Appends a `Var` expression node to `QueryIr`, returning its `ExprId`.
///
/// # Safety
/// `ir` must be a valid mutable pointer.
pub unsafe fn sift_rs_query_ir_add_var_expr(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    typid: u32,
    typmod: i32,
    collation: u32,
    props: u32,
    rti: u32,
    attno: i16,
    levelsup: u16,
) -> u32 {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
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

/// Appends a constant expression node (`kind`: 0=Null, 1=Bool, 2=Int64, 3=Float64, 4=Text).
///
/// # Safety
/// `ir` must be valid; if `kind == 4`, `text_ptr` must be valid for `text_len` bytes.
pub unsafe fn sift_rs_query_ir_add_const_expr(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    typid: u32,
    kind: u8,
    i64_val: i64,
    f64_val: f64,
    text_ptr: *const c_char,
    text_len: usize,
) -> u32 {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return u32::MAX;
    };
    let val = match kind {
        1 => ConstVal::Bool(i64_val != 0),
        2 => ConstVal::Int64(i64_val),
        3 => ConstVal::Float64(f64_val),
        4 => {
            // SAFETY: caller guarantees `text_ptr` is valid for `text_len` bytes.
            let s = unsafe { c_bytes_to_string(text_ptr, text_len) };
            ConstVal::Text(Arc::from(s))
        }
        _ => ConstVal::Null,
    };
    let e = ExprIr::new(typid, ExprKind::Const(val)).with_node(PgNodeId(pg_node));
    ir_ref.inner.push_expr(e).0
}

/// Appends a `Func`, `Op`, `Cast`, `BoolOp`, `NullTest`, `Param`, `AggRef`, or `Opaque` expression.
///
/// `node_tag`:
/// - `0` = Func (`code` = BuiltinFunc enum index, `aux_oid` = funcid)
/// - `1` = Op (`code` = CmpOp + 1 or 0 for None, `aux_oid` = opno)
/// - `2` = Cast (`code` = CoercionKind, `aux_oid` = target_typid, `args[0]` = arg)
/// - `3` = BoolOp (`code`: 0=And, 1=Or, 2=Not)
/// - `4` = NullTest (`code`: 0=IsNotNull, 1=IsNull, `args[0]` = arg)
/// - `5` = Param (`code` = ParamKind, `aux_oid` = param_id as u32)
/// - `6` = AggRef (`code` = KnownAggKind, `aux_oid` = aggfnoid)
/// - `7` = Opaque (tracks `var_relids_mask`)
///
/// # Safety
/// `ir` must be valid; if `nargs > 0`, `args` must point to `nargs` `u32` values.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_query_ir_add_node_expr(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    typid: u32,
    props: u32,
    eval_cost: f64,
    node_tag: u8,
    code: u8,
    aux_oid: u32,
    args: *const u32,
    nargs: u32,
    var_relids_mask: u64,
) -> u32 {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return u32::MAX;
    };
    let arg_ids: Vec<ExprId> = if args.is_null() || nargs == 0 {
        Vec::new()
    } else {
        // SAFETY: caller guarantees `args` has `nargs` valid `u32` entries.
        unsafe { slice::from_raw_parts(args, nargs as usize) }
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
            let mut refs = Vec::new();
            let mut m = var_relids_mask;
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

/// Appends a `QualIr` clause to `QueryIr`, returning its `QualId`.
///
/// # Safety
/// `ir` must be a valid mutable pointer.
pub unsafe fn sift_rs_query_ir_add_qual(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    expr_id: u32,
    required_relids_mask: u64,
    is_join_clause: bool,
    is_pushed_down: bool,
    position: u32,
) -> u32 {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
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

/// Appends a `TargetEntryIr` to `QueryIr`.
///
/// # Safety
/// `ir` must be valid; `name_ptr` must be null or valid for `name_len` bytes.
pub unsafe fn sift_rs_query_ir_add_target(
    ir: *mut SiftRsQueryIr,
    resno: i16,
    expr_id: u32,
    resjunk: bool,
    sort_group_ref: u32,
    name_ptr: *const c_char,
    name_len: usize,
) {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return;
    };
    // SAFETY: caller upholds `name_ptr`/`name_len` validity.
    let name = unsafe { c_bytes_to_string(name_ptr, name_len) };
    ir_ref.inner.targets.push(TargetEntryIr {
        resno,
        name,
        expr: ExprId(expr_id),
        resjunk,
        sort_group_ref,
    });
}

/// Appends a `SortGroupIr` entry to `group_clause` (`kind == 0`), `sort_clause` (`kind == 1`),
/// or `distinct_clause` (`kind == 2`).
///
/// # Safety
/// `ir` must be a valid mutable pointer.
pub unsafe fn sift_rs_query_ir_add_sort_group(
    ir: *mut SiftRsQueryIr,
    clause_kind: u8,
    tle_ref: u32,
    has_expr: bool,
    expr_id: u32,
    eqop: u32,
    sortop: u32,
    desc: bool,
    nulls_first: bool,
    hashable: bool,
) {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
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

/// Appends a `CteIr` descriptor to `QueryIr`.
///
/// # Safety
/// `ir` must be valid; `name_ptr` must be null or valid for `name_len` bytes.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_query_ir_add_cte(
    ir: *mut SiftRsQueryIr,
    name_ptr: *const c_char,
    name_len: usize,
    recursive: bool,
    materialize: u8,
    ref_count: u32,
    is_dimension_like: bool,
    is_scope_pairs: bool,
    has_sift_scan: bool,
    has_raising_expr: bool,
    has_lateral_ref: bool,
    est_rows: f64,
) {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
    let Some(ir_ref) = (unsafe { ir.as_mut() }) else {
        return;
    };
    // SAFETY: caller upholds `name_ptr`/`name_len` validity.
    let name = unsafe { c_bytes_to_string(name_ptr, name_len) };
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

/// Records an existing candidate path summary on `QueryIr`.
///
/// # Safety
/// `ir` must be a valid mutable pointer.
pub unsafe fn sift_rs_query_ir_add_existing_path(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    is_sift_path: bool,
    is_ordered: bool,
    is_native_index_lookup: bool,
    cost: SiftRsPathCost,
    rows: f64,
) {
    // SAFETY: caller provides a valid mutable `SiftRsQueryIr` pointer.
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

/// Creates a new `StoreCatalogSnapshot` handle.
pub fn sift_rs_catalog_new() -> *mut SiftRsCatalog {
    Box::into_raw(Box::new(SiftRsCatalog {
        inner: StoreCatalogSnapshot::default(),
    }))
}

/// Drops a `StoreCatalogSnapshot` handle.
///
/// # Safety
/// `cat` must be null or returned by `sift_rs_catalog_new`.
pub unsafe fn sift_rs_catalog_drop(cat: *mut SiftRsCatalog) {
    // SAFETY: caller transfers ownership back from `sift_rs_catalog_new`.
    unsafe { drop_boxed(cat) };
}

/// Appends a Sift store snapshot to `StoreCatalogSnapshot`, returning its dense `IndexId`.
///
/// # Safety
/// `cat` must be valid; `attnos` / `typids` must be null or valid for `natts` elements.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_catalog_add_store(
    cat: *mut SiftRsCatalog,
    index_oid: u32,
    rel_oid: u32,
    is_table: bool,
    jsonb_raise_after_quals: bool,
    supports_scope_summary: bool,
    supports_scope_router: bool,
    live_rows: f64,
    total_granules: u64,
    attnos: *const i16,
    typids: *const u32,
    natts: u32,
) -> u32 {
    // SAFETY: caller provides a valid mutable `SiftRsCatalog` pointer.
    let Some(cat_ref) = (unsafe { cat.as_mut() }) else {
        return u32::MAX;
    };
    let mut caps = StoreCaps::f2_default();
    caps.jsonb_raise_after_quals = jsonb_raise_after_quals;
    caps.supports_scope_summary = supports_scope_summary;
    caps.supports_scope_router = supports_scope_router;

    let mut atts = Vec::with_capacity(natts as usize);
    if !attnos.is_null() && !typids.is_null() && natts > 0 {
        // SAFETY: caller guarantees `attnos` and `typids` have `natts` readable entries.
        // SAFETY: caller guarantees `typids` has `natts` readable entries.
        let (att_slice, typ_slice) = unsafe {
            (
                slice::from_raw_parts(attnos, natts as usize),
                slice::from_raw_parts(typids, natts as usize),
            )
        };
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
