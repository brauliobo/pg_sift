//! Safe Rust hybrid scan & hybrid aggregate planner engine (`src/agg/hybrid/plan.c`):
//! candidate index selection, match/OR-match discovery, qual classification,
//! estimate synthesis, and scan/aggregate path routing.

use core::cmp::Reverse;

use sift_host::SiftError;

/// Opaque PG pointer handle (`0` = null).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct HybPtr(pub u64);

/// PG type OIDs relevant to hybrid column holding & point decoding.
pub(crate) const HYB_OID_BOOL: u32 = 16;
pub(crate) const HYB_OID_INT8: u32 = 20;
pub(crate) const HYB_OID_INT2: u32 = 21;
pub const HYB_OID_INT4: u32 = 23;
pub const HYB_OID_TEXT: u32 = 25;
pub(crate) const HYB_OID_FLOAT4: u32 = 700;
pub(crate) const HYB_OID_FLOAT8: u32 = 701;
pub const HYB_OID_INT4ARRAY: u32 = 1007;
pub const HYB_OID_TEXTARRAY: u32 = 1009;
pub const HYB_OID_INT8ARRAY: u32 = 1016;
pub(crate) const HYB_OID_VARCHAR: u32 = 1043;
pub(crate) const HYB_OID_DATE: u32 = 1082;
pub(crate) const HYB_OID_TIMESTAMP: u32 = 1114;
pub(crate) const HYB_OID_TIMESTAMPTZ: u32 = 1184;
pub const HYB_OID_NUMERIC: u32 = 1700;
pub(crate) const HYB_OID_UUID: u32 = 2950;

pub const HYB_SELF_CTID_ATTNO: i16 = -1;

pub const HYB_DIR_NONE: i32 = 0;
pub const HYB_DIR_COL_TO_BM25: i32 = 1;
pub const HYB_DIR_BM25_TO_COL: i32 = 2;
pub const HYB_DIR_ADAPTIVE: i32 = 3;
pub const HYB_DIR_OR: i32 = 4;

pub(crate) const HYB_HOST_COL: i32 = 0;
pub const HYB_HOST_TABLE: i32 = 1;

pub(crate) const HYB_SHQ_STD: i32 = 0;
pub(crate) const HYB_SHQ_KEYSET: i32 = 11;

pub(crate) const HYB_WIN: f64 = 0.9;
pub(crate) const HYB_HEAP_ROW: f64 = 0.135;
pub(crate) const HYB_TABLE_ROW: f64 = 0.2;
pub(crate) const HYB_TABLE_VET_OPS: f64 = 8.0;
pub(crate) const HYB_ARRAY_GUESS: f64 = 10.0;
pub const HYB_FMT_2_1: i32 = 1;

/// Candidate `sift_col` index summary for `col_index`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HybIndexCand {
    pub pushed: i32,
    pub held: i32,
    pub ncols: i32,
    pub covers: bool,
    pub lead: bool,
}

/// Scalar inputs collected from PG for building a `SiftHybridEst` and `estimate_consts`.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybEstInput {
    pub is_table: bool,
    pub disjunct: bool,
    pub ranked: bool,
    pub has_quals: bool,
    pub covered: bool,
    pub has_key_set: bool,
    pub params: bool,
    pub has_residual_non_exists: bool,
    pub has_residual_exists: bool,
    pub reads_score: bool,
    pub is_partition: bool,
    pub is_singleton_rel: bool,
    pub has_query_est: bool,
    pub text_has_pred: bool,
    pub nqueries: i32,
    pub format_version: i32,
    pub key_set_cap: i32,
    pub blk_pages: i32,
    pub limit_k: i64,
    pub work_mem_kb: i64,
    pub effective_cache_pages: i64,
    pub granule_rows: f64,
    pub rel_tuples: f64,
    pub rel_pages: f64,
    pub rel_allvisfrac: f64,
    pub quals_sel: f64,
    pub sel_bm25_raw: f64,
    pub est_docs: f64,
    pub est_postings: f64,
    pub bm25_dict_cost: f64,
    pub store_prune: f64,
    pub granule_hit: f64,
    pub key_init_rows: f64,
    pub probe_rows: f64,
    pub cpu_operator_cost: f64,
    pub random_page_cost: f64,
}

/// Computed estimate fields & executor constants (`SIFT_NHYBE = 8`).
#[derive(Copy, Clone, Debug, Default)]
pub struct HybEstCalc {
    pub host: i32,
    pub rows: f64,
    pub granules: f64,
    pub col_granules: f64,
    pub heap_fetch: f64,
    pub row_fetch: f64,
    pub sel_col: f64,
    pub sel_bm25: f64,
    pub postings: f64,
    pub limit: f64,
    pub hit_budget: f64,
    pub sel_acl: f64,
    pub bm25_dict_cost: f64,
    pub allvisfrac: f64,
    pub heap_blocks: f64,
    pub probe_rows: f64,
    pub key_scale: f64,
    pub ranked: bool,
    pub has_col_quals: bool,
    pub covered: bool,
    pub has_residual: bool,
    pub reads_score: bool,
    pub probeable: bool,
    pub wide_scan: bool,
    pub est_consts: [f64; 8],
}

/// Inputs to scan path decision.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybScanChoiceIn {
    pub is_table: bool,
    pub disjunct: bool,
    pub params: bool,
    pub ranked: bool,
    pub covered: bool,
    pub residual: bool,
    pub par_safe: bool,
    pub both_apply: bool,
    pub dir: i32,
    pub nqueries: i32,
    pub text_oid: u32,
    pub store_oid: u32,
    pub limit_k: i64,
    pub rows: f64,
    pub sel_bm25: f64,
    pub sel_col: f64,
    pub cost_col_to_bm25: f64,
    pub cost_bm25_to_col: f64,
    pub cost_or: f64,
    pub cheapest_total: f64,
}

/// Computed scan path decision + packed `SiftHybridPriv` integer list (`ints[10]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct HybScanChoiceOut {
    pub emit: bool,
    pub add_partial: bool,
    pub dir: i32,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub path_rows: f64,
    pub ints: [i32; 10],
}

/// Inputs to aggregate path decision.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybAggChoiceIn {
    pub is_table: bool,
    pub disjunct: bool,
    pub params: bool,
    pub residual: bool,
    pub both_apply: bool,
    pub search_key_first: bool,
    pub dir: i32,
    pub max_par_workers: i32,
    pub nqueries: i32,
    pub nkeys: i32,
    pub nsets: i32,
    pub text_oid: u32,
    pub store_oid: u32,
    pub est_groups: f64,
    pub cpu_tuple_cost: f64,
    pub cost_col_to_bm25: f64,
    pub cost_bm25_to_col: f64,
    pub cost_or_agg: f64,
    pub cheapest_out: f64,
}

/// Computed aggregate path decision + packed `SiftHybridPriv` integer list (`ints[10]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct HybAggChoiceOut {
    pub refuse_search: bool,
    pub emit_serial: bool,
    pub emit_par: bool,
    pub par_dir: i32,
    pub total_cost: f64,
    pub par_base_cost: f64,
    pub groups: f64,
    pub ints: [i32; 10],
}

/// Information about one `RestrictInfo` in `rel->baserestrictinfo`.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybRiInfo {
    pub ri: HybPtr,
    pub clause: HybPtr,
    pub pseudoconstant: bool,
    pub volatile: bool,
    pub is_or: bool,
    pub or_len: usize,
    pub is_keyset: bool,
    pub keyset_arg: HybPtr,
    pub has_score: bool,
    pub is_exists: bool,
}

/// Result of testing one clause against an index or table store.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybPushRes {
    pub ok: bool,
    pub kind: i32,
    pub col: i32,
    pub fold: bool,
    pub norm: HybPtr,
    pub has_param: bool,
}

/// Candidate index metadata from `rel->indexlist`.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybIndexMeta {
    pub ix: HybPtr,
    pub indexoid: u32,
    pub ncols: i32,
    pub is_text: bool,
    pub is_col_cand: bool,
}

/// Result of `compile_aggregate` for hybrid agg paths.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybAggCompiled {
    pub ok: bool,
    pub reads_score: bool,
    pub score_outside: bool,
    pub or_cols_ok: bool,
    pub nkeys: i32,
    pub nsets: i32,
}

/// Costing evaluation result from `sift_cost::hybrid_cost`.
#[derive(Copy, Clone, Debug, Default)]
pub struct HybCostEval {
    pub dir: i32,
    pub cost_col_to_bm25: f64,
    pub cost_bm25_to_col: f64,
    pub cost_or: f64,
    pub both_apply: bool,
}

/// Safe host trait for driving the entire hybrid scan & aggregate planner in Rust.
pub trait HybPlanHost {
    fn shape_ok(&mut self, for_agg: bool) -> Result<(bool, i32, bool, bool), SiftError>;
    fn rel_indexes(&mut self) -> Result<Vec<HybIndexMeta>, SiftError>;
    fn rel_restrictions(&mut self) -> Result<Vec<HybRiInfo>, SiftError>;
    fn match_clause(
        &mut self,
        clause: HybPtr,
        text_ix: HybPtr,
    ) -> Result<Option<(HybPtr, bool, bool, bool)>, SiftError>;
    fn or_args(&mut self, clause: HybPtr) -> Result<Vec<HybPtr>, SiftError>;
    fn and_conjuncts(&mut self, expr: HybPtr) -> Result<(Vec<HybPtr>, bool), SiftError>;
    fn open_table_store(&mut self) -> Result<(bool, u32), SiftError>;
    fn open_col_index(&mut self, ix: HybPtr) -> Result<HybPtr, SiftError>;
    fn close_col_index(&mut self, colrel: HybPtr) -> Result<(), SiftError>;
    fn count_held_vars(
        &mut self,
        ix: HybPtr,
        colrel: HybPtr,
        matches: &[HybPtr],
        for_agg: bool,
    ) -> Result<(i32, i32), SiftError>;
    fn push_qual(
        &mut self,
        is_table: bool,
        ix: HybPtr,
        colrel: HybPtr,
        expr: HybPtr,
    ) -> Result<HybPushRes, SiftError>;
    fn key_set_cap(&mut self, sa: HybPtr) -> Result<i32, SiftError>;
    fn has_score_exprs(&mut self) -> Result<bool, SiftError>;
    fn scan_order_and_limit(
        &mut self,
        has_quals: bool,
        residual: bool,
    ) -> Result<(bool, bool, i64, bool), SiftError>;
    #[allow(clippy::too_many_arguments)]
    fn build_est_input(
        &mut self,
        is_table: bool,
        disjunct: bool,
        agg_mode: bool,
        ranked: bool,
        limit_k: i64,
        params: bool,
        reads_score: bool,
        text_ix: HybPtr,
        col_ix: HybPtr,
        colrel: HybPtr,
        keyset: HybPtr,
        key_set: HybPtr,
        matches: &[HybPtr],
        match_exprs: &[HybPtr],
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
        residuals: &[HybPtr],
    ) -> Result<HybEstInput, SiftError>;
    fn eval_costs(
        &mut self,
        calc: &HybEstCalc,
        agg_mode: bool,
        disjunct: bool,
    ) -> Result<HybCostEval, SiftError>;
    fn can_parallel_scan(
        &mut self,
        disjunct: bool,
        ranked: bool,
        limit_k: i64,
        keyset: HybPtr,
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
    ) -> Result<(bool, f64), SiftError>;
    #[allow(clippy::too_many_arguments)]
    fn emit_scan_path(
        &mut self,
        ch: &HybScanChoiceOut,
        est_consts: &[f64; 8],
        text_ix: HybPtr,
        ranked: bool,
        par_safe: bool,
        qinfo: &[i32],
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
    ) -> Result<(), SiftError>;
    fn compile_agg(
        &mut self,
        is_table: bool,
        col_ix: HybPtr,
        colrel: HybPtr,
        disjunct: bool,
    ) -> Result<HybAggCompiled, SiftError>;
    fn agg_cost_inputs(
        &mut self,
        rows_bm25: f64,
        rows_both: f64,
        check_sk: bool,
        nkeys: i32,
    ) -> Result<(bool, f64, f64, f64, i32), SiftError>;
    fn refuse_search(&mut self) -> Result<(), SiftError>;
    #[allow(clippy::too_many_arguments)]
    fn emit_agg_path(
        &mut self,
        ch: &HybAggChoiceOut,
        calc: &HybEstCalc,
        qinfo: &[i32],
        queries: &[HybPtr],
        quals: &[HybPtr],
        residuals: &[HybPtr],
        res_is_exists: &[bool],
    ) -> Result<(), SiftError>;
}

#[inline]
pub(crate) const fn hyb_type_usable(typid: u32) -> bool {
    matches!(
        typid,
        HYB_OID_BOOL
            | HYB_OID_INT2
            | HYB_OID_INT4
            | HYB_OID_INT8
            | HYB_OID_DATE
            | HYB_OID_TIMESTAMP
            | HYB_OID_TIMESTAMPTZ
            | HYB_OID_FLOAT4
            | HYB_OID_FLOAT8
            | HYB_OID_UUID
            | HYB_OID_TEXT
            | HYB_OID_VARCHAR
    )
}

#[inline]
pub(crate) const fn hyb_point_type(typid: u32) -> bool {
    matches!(
        typid,
        HYB_OID_INT2
            | HYB_OID_INT4
            | HYB_OID_INT8
            | HYB_OID_DATE
            | HYB_OID_TIMESTAMP
            | HYB_OID_TIMESTAMPTZ
            | HYB_OID_BOOL
            | HYB_OID_FLOAT4
            | HYB_OID_FLOAT8
            | HYB_OID_TEXT
            | HYB_OID_VARCHAR
            | HYB_OID_NUMERIC
    )
}

#[inline]
pub const fn hyb_col_holds(
    is_table: bool,
    attno: i16,
    typid: u32,
    in_store: bool,
    table_exact: bool,
    numeric_stored: bool,
    array_image: bool,
) -> bool {
    if attno == HYB_SELF_CTID_ATTNO {
        return true;
    }
    if !in_store {
        return false;
    }
    if is_table {
        return table_exact;
    }
    hyb_type_usable(typid)
        || (typid == HYB_OID_NUMERIC && numeric_stored)
        || (array_image
            && matches!(
                typid,
                HYB_OID_TEXTARRAY | HYB_OID_INT4ARRAY | HYB_OID_INT8ARRAY
            ))
}

pub fn hyb_pick_best_col_index(agg: bool, cands: &[HybIndexCand]) -> Option<usize> {
    cands
        .iter()
        .enumerate()
        .max_by_key(|&(_, c)| {
            if agg {
                (
                    c.covers,
                    c.pushed,
                    c.covers,
                    c.held,
                    c.lead,
                    Reverse(c.ncols),
                )
            } else {
                (
                    c.pushed > 0,
                    c.pushed,
                    c.covers,
                    c.held,
                    c.lead,
                    Reverse(c.ncols),
                )
            }
        })
        .map(|(i, _)| i)
}

#[inline]
pub const fn hyb_wide_scan_ok(
    format_version: i32,
    is_partition: bool,
    is_singleton_rel: bool,
    nqueries: i32,
) -> bool {
    format_version >= HYB_FMT_2_1 && (is_partition || !is_singleton_rel || nqueries > 1)
}

#[inline]
pub const fn hyb_key_set_cap(has_limit: bool, limit_val: i64, work_mem_kb: i64) -> i32 {
    if has_limit {
        let v = limit_val.saturating_sub(1);
        if v > i32::MAX as i64 {
            i32::MAX
        } else {
            v as i32
        }
    } else {
        let wm = if work_mem_kb > 0 {
            work_mem_kb as u64
        } else {
            0
        };
        let cap = (wm * 1024) / (4u64 * (64 + 8));
        let clamped = if cap > (i32::MAX - 1) as u64 {
            i32::MAX - 1
        } else {
            cap as i32
        };
        if clamped < 1 { 1 } else { clamped }
    }
}

pub fn hyb_build_est(inp: &HybEstInput) -> HybEstCalc {
    let rows = inp.rel_tuples.max(1.0);
    let gran_rows = inp.granule_rows.max(1.0);
    let granules = (rows / gran_rows).ceil().max(1.0);
    let key_scale = if inp.has_key_set && !inp.params && inp.key_init_rows > 0.0 {
        let eff = if inp.key_init_rows > f64::from(inp.key_set_cap) {
            rows
        } else {
            inp.key_init_rows
        };
        eff / HYB_ARRAY_GUESS
    } else {
        1.0
    };
    let sel_col = if !inp.has_quals {
        1.0
    } else {
        (inp.quals_sel * key_scale).min(1.0)
    };
    let pages = inp.rel_pages.max(1.0);
    let cold = 1.0 - ((inp.effective_cache_pages as f64) / pages).min(1.0);
    let sel_bm25 = if inp.has_query_est && (inp.text_has_pred || inp.nqueries > 1) {
        (inp.est_docs / rows).min(1.0)
    } else {
        inp.sel_bm25_raw
    };
    let col_granules = granules
        * if inp.disjunct {
            inp.granule_hit
        } else {
            inp.store_prune
        };
    let heap_fetch = if inp.is_table {
        HYB_TABLE_VET_OPS * inp.cpu_operator_cost
    } else {
        HYB_HEAP_ROW + inp.random_page_cost * cold
    };
    let row_fetch = (if inp.is_table {
        HYB_TABLE_ROW
    } else {
        HYB_HEAP_ROW
    }) + inp.random_page_cost * cold;
    let set_taken = inp.has_key_set && key_scale * HYB_ARRAY_GUESS <= f64::from(inp.key_set_cap);
    let has_residual = inp.has_residual_non_exists || (inp.has_residual_exists && !set_taken);
    let blk_pages = f64::from(inp.blk_pages.max(1));
    let heap_blocks = (pages / blk_pages).ceil();
    let wide_scan = hyb_wide_scan_ok(
        inp.format_version,
        inp.is_partition,
        inp.is_singleton_rel,
        inp.nqueries,
    );
    let est_consts = [
        rows,
        granules,
        col_granules,
        heap_fetch,
        sel_col / key_scale,
        inp.limit_k as f64,
        inp.rel_allvisfrac,
        heap_blocks,
    ];
    HybEstCalc {
        host: if inp.is_table {
            HYB_HOST_TABLE
        } else {
            HYB_HOST_COL
        },
        rows,
        granules,
        col_granules,
        heap_fetch,
        row_fetch,
        sel_col,
        sel_bm25,
        postings: inp.est_postings,
        limit: inp.limit_k as f64,
        hit_budget: (inp.work_mem_kb as f64) * 1024.0,
        sel_acl: 1.0,
        bm25_dict_cost: inp.bm25_dict_cost,
        allvisfrac: inp.rel_allvisfrac,
        heap_blocks,
        probe_rows: inp.probe_rows,
        key_scale,
        ranked: inp.ranked,
        has_col_quals: inp.has_quals,
        covered: inp.covered,
        has_residual,
        reads_score: inp.reads_score,
        probeable: inp.probe_rows > 0.0,
        wide_scan,
        est_consts,
    }
}

fn pack_hyb_ints(
    dir: i32,
    is_table: bool,
    text_oid: u32,
    store_oid: u32,
    limit_k: i64,
    ranked: bool,
    covered: bool,
    residual: bool,
    nqueries: i32,
) -> [i32; 10] {
    [
        dir,
        if is_table {
            HYB_HOST_TABLE
        } else {
            HYB_HOST_COL
        },
        text_oid as i32,
        store_oid as i32,
        limit_k as i32,
        i32::from(ranked),
        0,
        i32::from(covered),
        i32::from(residual),
        nqueries,
    ]
}

pub fn hyb_decide_scan_path(inp: &HybScanChoiceIn) -> HybScanChoiceOut {
    let (chosen_dir, cost) = if inp.disjunct {
        (HYB_DIR_OR, inp.cost_or)
    } else if inp.params && inp.both_apply {
        let best_dir = inp.cost_col_to_bm25.min(inp.cost_bm25_to_col);
        (HYB_DIR_ADAPTIVE, best_dir.min(inp.cheapest_total * HYB_WIN))
    } else if inp.dir != HYB_DIR_NONE {
        let d = if !inp.is_table && inp.dir == HYB_DIR_BM25_TO_COL && inp.both_apply {
            HYB_DIR_ADAPTIVE
        } else {
            inp.dir
        };
        let c = if inp.dir == HYB_DIR_COL_TO_BM25 {
            inp.cost_col_to_bm25
        } else {
            inp.cost_bm25_to_col
        };
        (d, c)
    } else {
        return HybScanChoiceOut::default();
    };
    let startup_cost = if chosen_dir == HYB_DIR_COL_TO_BM25 || chosen_dir == HYB_DIR_OR {
        cost
    } else {
        cost * 0.5
    };
    let sel = if chosen_dir == HYB_DIR_OR {
        inp.sel_bm25 + inp.sel_col - inp.sel_bm25 * inp.sel_col
    } else {
        inp.sel_bm25 * inp.sel_col
    };
    let add_partial = inp.par_safe
        && (chosen_dir == HYB_DIR_BM25_TO_COL || (chosen_dir == HYB_DIR_ADAPTIVE && !inp.params))
        && inp.rows * inp.sel_bm25 >= 1024.0;
    HybScanChoiceOut {
        emit: true,
        add_partial,
        dir: chosen_dir,
        startup_cost,
        total_cost: cost,
        path_rows: inp.rows * sel,
        ints: pack_hyb_ints(
            chosen_dir,
            inp.is_table,
            inp.text_oid,
            inp.store_oid,
            inp.limit_k,
            inp.ranked,
            inp.covered,
            inp.residual,
            inp.nqueries,
        ),
    }
}

pub fn hyb_decide_agg_path(inp: &HybAggChoiceIn) -> HybAggChoiceOut {
    if !inp.disjunct && !inp.params && inp.search_key_first {
        return HybAggChoiceOut {
            refuse_search: true,
            ..HybAggChoiceOut::default()
        };
    }
    let (serial_dir, cost) = if inp.disjunct {
        (HYB_DIR_OR, inp.cost_or_agg)
    } else if inp.params && inp.both_apply {
        let best_dir = inp.cost_col_to_bm25.min(inp.cost_bm25_to_col);
        (HYB_DIR_ADAPTIVE, best_dir.min(inp.cheapest_out * HYB_WIN))
    } else if inp.dir != HYB_DIR_NONE
        || (inp.cost_bm25_to_col < f64::MAX && inp.max_par_workers > 0)
    {
        let d = if inp.dir == HYB_DIR_NONE {
            HYB_DIR_NONE
        } else if !inp.is_table && inp.dir == HYB_DIR_BM25_TO_COL && inp.both_apply {
            HYB_DIR_ADAPTIVE
        } else {
            inp.dir
        };
        let c = if inp.dir == HYB_DIR_COL_TO_BM25 {
            inp.cost_col_to_bm25
        } else {
            inp.cost_bm25_to_col
        };
        (d, c)
    } else {
        return HybAggChoiceOut::default();
    };
    let par_dir = if serial_dir == HYB_DIR_NONE {
        HYB_DIR_BM25_TO_COL
    } else {
        serial_dir
    };
    let base_groups = if inp.nkeys == 0 { 1.0 } else { inp.est_groups };
    let groups = (base_groups * f64::from(inp.nsets.max(1)))
        .clamp(1.0, 1e10)
        .round();
    HybAggChoiceOut {
        refuse_search: false,
        emit_serial: serial_dir != HYB_DIR_NONE,
        emit_par: true,
        par_dir,
        total_cost: cost + inp.cpu_tuple_cost * groups,
        par_base_cost: cost,
        groups,
        ints: pack_hyb_ints(
            par_dir,
            inp.is_table,
            inp.text_oid,
            inp.store_oid,
            0,
            false,
            true,
            inp.residual,
            inp.nqueries,
        ),
    }
}

pub fn hyb_or_cols_readable(attnos: &[i16], typids: &[u32]) -> bool {
    attnos
        .iter()
        .zip(typids.iter())
        .all(|(&att, &ty)| att == HYB_SELF_CTID_ATTNO || hyb_point_type(ty))
}

pub use crate::hybrid_driver::{hyb_run_agg_paths, hyb_run_scan_pathlist};
