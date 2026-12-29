//! Safe-Rust query and plan rewrite engines (`#![forbid(unsafe_code)]`) backing
//! `src/agg/plan/{cols,qual,left_partials,pk_strip,rewrite,part,lateral_union,union_partial}.c`.
//!
//! All PostgreSQL AST inspection, catalog lookups, and node allocations run on
//! the C side inside `SIFT_HOST_TRY` callbacks so no `siglongjmp` ever crosses
//! a Rust frame.

pub mod cols;
pub mod lateral_union;
pub mod left_partials;
pub mod part;
pub mod pk_strip;
pub mod qual;
pub mod rewrite;
pub mod rewrite_derive;
pub mod union_partial;

pub const NT_VAR: u64 = 3;
pub const NT_CONST: u64 = 4;
pub(crate) const NT_RELABEL: u64 = 5;
pub(crate) const NT_FROM: u64 = 6;
pub(crate) const NT_JOIN: u64 = 7;
pub(crate) const NT_REF: u64 = 8;
pub const NT_OP: u64 = 10;
pub(crate) const NT_NULLTEST: u64 = 11;
pub(crate) const NT_FUNC: u64 = 12;
pub(crate) const NT_DISTINCT: u64 = 13;
pub const NT_NOT: u64 = 14;
pub(crate) const NT_LIST: u64 = 16;

pub(crate) const RTE_K_VALUES: u8 = 1;
pub(crate) const RTE_K_SUBQUERY: u8 = 2;
pub(crate) const RTE_K_CTE: u8 = 3;
pub(crate) const RTE_K_FUNCTION: u8 = 4;
pub(crate) const RTE_K_RELATION: u8 = 5;

/// RTE flag bits in `OP_RTE` (`out[0]`).
pub(crate) const RTE_F_LATERAL: u16 = 1 << 4;
pub(crate) const RTE_F_HAS_SEC: u16 = 1 << 5;
pub(crate) const RTE_F_SELF_REF: u16 = 1 << 6;
pub(crate) const RTE_F_SEC_BARRIER: u16 = 1 << 8;

/// Query flag bits packed by `sift_cte_pack_qflags`.
pub(crate) const QF_SELECT: u64 = 1 << 0;
pub(crate) const QF_HAS_SETOPS: u64 = 1 << 1;
pub(crate) const QF_HAS_LIMIT: u64 = 1 << 2;
pub(crate) const QF_HAS_OFFSET: u64 = 1 << 3;
pub(crate) const QF_HAS_HAVING: u64 = 1 << 4;
pub(crate) const QF_HAS_AGGS: u64 = 1 << 7;
pub(crate) const QF_HAS_GROUP: u64 = 1 << 8;
pub(crate) const QF_HAS_GSETS: u64 = 1 << 9;
pub(crate) const QF_HAS_WINDOW: u64 = 1 << 10;
pub(crate) const QF_HAS_DISTINCT: u64 = 1 << 11;
pub(crate) const QF_HAS_SUBLINKS: u64 = 1 << 12;
pub(crate) const QF_HAS_ROWMARKS: u64 = 1 << 13;
pub(crate) const QF_HAS_SRFS: u64 = 1 << 14;
pub(crate) const QF_HAS_CTES: u64 = 1 << 15;
pub(crate) const QF_HAS_SORT: u64 = 1 << 16;
pub(crate) const QF_HAS_MOD_CTE: u64 = 1 << 17;
pub(crate) const QF_ONE_FROM_REF: u64 = 1 << 21;
pub(crate) const QF_ONE_FROM_JOIN: u64 = 1 << 22;

pub use crate::analytical_plan::PG_CATALOG_NAMESPACE;
pub use sift_abi::pg::{DATEOID, TIMESTAMPOID};

/// Common PostgreSQL function and operator OIDs.
pub(crate) const INT4_EQ_OP: u32 = 96;
pub const FN_COUNT_STAR: u32 = 2803;
pub const FN_COUNT_ANY: u32 = 2147;
pub(crate) const FN_SUM_INT2: u32 = 2109;
pub(crate) const FN_SUM_INT4: u32 = 2108;
pub(crate) const FN_SUM_INT8: u32 = 2107;
pub(crate) const FN_SUM_NUMERIC: u32 = 2114;
pub(crate) const FN_MIN_INT8: u32 = 2131;
pub(crate) const FN_MAX_FLOAT8: u32 = 2120;
pub const FN_AVG_FLOAT4: u32 = 2104;
pub const FN_AVG_FLOAT8: u32 = 2105;
pub const FN_INT8_NUMERIC: u32 = 1779;
pub(crate) const FN_NUMERIC_DIV: u32 = 1727;
pub(crate) const FN_JSONB_ARRAY_LENGTH: u32 = 3207;
pub(crate) const FN_FLOAT8_PL: u32 = 218;
pub(crate) const FN_FLOAT8_MI: u32 = 219;
pub(crate) const FN_FLOAT8_MUL: u32 = 216;
pub(crate) const FN_FLOAT8_INT2: u32 = 235;
pub(crate) const FN_FLOAT8_INT4: u32 = 316;
pub(crate) const FN_FLOAT8_INT8: u32 = 482;
pub const FN_INT4_INT2: u32 = 313;
pub const FN_INT8_INT2: u32 = 754;
pub const FN_INT8_INT4: u32 = 481;
pub const FN_INT2_NUMERIC: u32 = 1783;
pub const FN_INT4_NUMERIC: u32 = 1744;
pub const FN_FLOAT8_FLOAT4: u32 = 311;
pub(crate) const FN_DATE_TIMESTAMPTZ: u32 = 1178;
pub(crate) const FN_DATE_TIMESTAMP: u32 = 2029;
pub(crate) const FN_DATE_TRUNC_TSTZ: u32 = 1217;
pub(crate) const FN_DATE_TRUNC_TS: u32 = 2020;
pub(crate) const FN_TIMESTAMPTZ_DATE: u32 = 1174;
pub(crate) const FN_TIMESTAMP_DATE: u32 = 2024;

/// Shared bridge callback opcodes (`sift_plan_bridge_cb` in `rewrite.c`).
pub const BR_NODE_META: u32 = 500;
pub(crate) const BR_WALK_COLLECT: u32 = 501;
pub const BR_CATALOG: u32 = 502;
pub(crate) const BR_MAKE_EXPR: u32 = 503;
pub const BR_READ_NODE: u32 = 504;

/// Unified entry IDs for `sift_rs_plan_rewrite_run`.
pub(crate) const ENT_UNION_PARTIALS: u32 = 1;
pub(crate) const ENT_LATERAL_UNION: u32 = 2;
pub(crate) const ENT_LATERAL_ARM_CASE: u32 = 3;
pub(crate) const ENT_SHORT_MUTATOR: u32 = 4;
pub(crate) const ENT_LEFT_PARTIALS: u32 = 5;
pub(crate) const ENT_PK_STRIP: u32 = 6;
pub(crate) const ENT_COLLAPSE_OFFSETS: u32 = 7;
pub(crate) const ENT_COUNT_ROWS: u32 = 8;
pub(crate) const ENT_DISTINCT_KEY_ROW: u32 = 9;
pub(crate) const ENT_COUNT_PRESENT_VARS: u32 = 10;
pub(crate) const ENT_AFFINE_OF: u32 = 11;
pub(crate) const ENT_DATE_TRUNC_BIN: u32 = 12;
pub(crate) const ENT_DERIVE_OF: u32 = 13;
pub(crate) const ENT_PART_ROOT_ATTNO: u32 = 16;
pub(crate) const ENT_PART_LEAF_ATTNO: u32 = 17;
pub(crate) const ENT_PART_INDEX_AS_PARENT: u32 = 18;
pub(crate) const ENT_PART_TABLE_ATTNOS: u32 = 19;
pub(crate) const ENT_PART_LIVE_LEAVES: u32 = 20;
pub(crate) const ENT_PART_COMPILE_ALL: u32 = 21;
pub(crate) const ENT_PART_REL_OK: u32 = 22;
pub(crate) const ENT_PART_FACT_PATHS: u32 = 23;
pub(crate) const ENT_PART_GROUPS_END: u32 = 24;
pub(crate) const ENT_COLS_COLUMN: u32 = 25;
pub(crate) const ENT_COLS_DATUM: u32 = 26;
pub(crate) const ENT_COLS_DOC: u32 = 27;
pub(crate) const ENT_COLS_READ_COL: u32 = 28;
pub(crate) const ENT_COLS_EXPR_COL: u32 = 29;
pub(crate) const ENT_COLS_MEMBER: u32 = 30;
pub(crate) const ENT_COLS_READ_OF: u32 = 31;
pub(crate) const ENT_COLS_GEN_RAISES: u32 = 32;
pub(crate) const ENT_COLS_PIPED_KEEPS: u32 = 33;
pub(crate) const ENT_COLS_DERIVED: u32 = 34;
pub(crate) const ENT_COLS_PG_DERIVED: u32 = 35;
pub(crate) const ENT_COLS_REFUSED: u32 = 36;
pub(crate) const ENT_COLS_JSON_VARS: u32 = 37;
pub(crate) const ENT_QUAL_INDEX: u32 = 38;
pub(crate) const ENT_QUAL_CONJUNCTS: u32 = 39;
pub(crate) const ENT_QUAL_GUARDED: u32 = 40;
pub(crate) const ENT_QUAL_COMPILE: u32 = 41;

/// Decoded `Query` primary fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct QueryHead {
    pub flags: u64,
    pub rtable: u64,
    pub jointree: u64,
    pub tlist: u64,
}

/// Decoded `Query` secondary fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct QueryTail {
    pub setops: u64,
    pub ctes: u64,
    pub having: u64,
    pub sort: u64,
}

/// Decoded `RangeTblEntry` header.
#[derive(Copy, Clone, Debug, Default)]
pub struct RteHead {
    pub kind: u8,
    pub flags: u16,
    pub payload: u64,
    pub ctelevelsup: u32,
}

/// Decoded `Var` fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct VarHead {
    pub varno: u32,
    pub attno: i16,
    pub levelsup: u32,
    pub nullingrels: u64,
}

/// Decoded `TargetEntry` fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct TleHead {
    pub expr: u64,
    pub resno: i16,
    pub resjunk: bool,
    pub sortgroupref: u32,
}

/// Decoded `Const` fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct ConstHead {
    pub is_null: bool,
    pub typid: u32,
    pub datum: u64,
    pub is_true: bool,
}

/// Decoded `JoinExpr` fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct JoinHead {
    pub kind: u8,
    pub larg: u64,
    pub rarg: u64,
    pub quals: u64,
}

/// Host trait implemented in `sift-ffi` (and mocked in unit tests) for safe-Rust
/// planner rewrite engines.
pub trait PlanHost {
    type Error;

    fn node_tag(&self, ptr: u64) -> Result<u64, Self::Error>;
    fn not_arg(&self, ptr: u64) -> Result<Option<u64>, Self::Error>;
    fn len_of(&self, list: u64) -> Result<usize, Self::Error>;
    fn nth_ptr(&self, list: u64, idx: usize) -> Result<u64, Self::Error>;
    fn nth_oid(&self, list: u64, idx: usize) -> Result<u32, Self::Error>;
    fn push_ptr(&self, list: u64, elem: u64) -> Result<u64, Self::Error>;
    fn drop_list(&self, list: u64) -> Result<(), Self::Error>;
    fn bms_member(&self, bms: u64, member: i32) -> Result<bool, Self::Error>;
    fn bms_count(&self, bms: u64) -> Result<usize, Self::Error>;
    fn drop_bms(&self, bms: u64) -> Result<(), Self::Error>;
    fn query_head(&self, q: u64) -> Result<QueryHead, Self::Error>;
    fn query_tail(&self, q: u64) -> Result<QueryTail, Self::Error>;
    fn rte_head(&self, rte: u64) -> Result<RteHead, Self::Error>;
    fn ref_rtindex(&self, node: u64) -> Result<u32, Self::Error>;
    fn jointree_from_fields(&self, node: u64) -> Result<(u64, u64), Self::Error>;
    fn join_head(&self, node: u64) -> Result<JoinHead, Self::Error>;
    fn tle_head(&self, node: u64) -> Result<TleHead, Self::Error>;
    fn var_head(&self, node: u64) -> Result<VarHead, Self::Error>;
    fn const_head(&self, node: u64) -> Result<ConstHead, Self::Error>;
    fn op_fields(&self, node: u64) -> Result<[u64; 4], Self::Error>;
    fn nulltest_fields(&self, node: u64) -> Result<(u64, u64), Self::Error>;
    fn func_fields(&self, node: u64) -> Result<[u64; 4], Self::Error>;
    fn nodes_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn is_volatile(&self, node: u64) -> Result<bool, Self::Error>;
    fn may_raise(&self, node: u64) -> Result<bool, Self::Error>;
    fn has_sublink(&self, node: u64) -> Result<bool, Self::Error>;
    fn is_nonstrict(&self, node: u64) -> Result<bool, Self::Error>;
    fn pull_varnos(&self, node: u64) -> Result<u64, Self::Error>;
    fn ands_implicit(&self, node: u64) -> Result<u64, Self::Error>;
    fn join_index(&self, node: u64) -> Result<u32, Self::Error>;
    fn cte_matches(&self, cte: u64, rte: u64) -> Result<bool, Self::Error>;
    fn cte_query(&self, cte: u64) -> Result<u64, Self::Error>;
    fn set_children(&self, node: u64) -> Result<(u64, u64), Self::Error>;
    fn contains_var(&self, node: u64) -> Result<bool, Self::Error>;
    fn next_member(&self, bms: u64, member: i32) -> Result<i32, Self::Error>;
    fn target_entry(&self, list: u64, attno: i16) -> Result<u64, Self::Error>;
    fn br(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error>;

    /// Invokes the module-specific PG bridge callback.
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error>;
}

/// Typed read/query helpers over [`PlanHost`].
pub(crate) trait PlanHostOps: PlanHost {
    fn fetch_rte(&self, rtable: u64, rti: u32) -> Result<Option<(u64, RteHead)>, Self::Error> {
        if rtable == 0 || rti == 0 {
            return Ok(None);
        }
        let n = self.len_of(rtable)?;
        if (rti as usize) > n {
            return Ok(None);
        }
        let ptr = self.nth_ptr(rtable, (rti - 1) as usize)?;
        Ok(Some((ptr, self.rte_head(ptr)?)))
    }

    fn br0(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        self.br(op, a, b, c, &[], &[], &mut [])
    }

    fn ext0(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        self.ext(op, a, b, c, &[], &[], &mut [])
    }

    fn ext1(&self, op: u32, a: u64) -> Result<u64, Self::Error> {
        Ok(self.ext0(op, a, 0, 0)?[0])
    }

    fn ext2(&self, op: u32, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.ext0(op, a, b, 0)?[0])
    }

    fn ext_u64(&self, op: u32, a: u64, b: u64, c: i32) -> Result<u64, Self::Error> {
        Ok(self.ext0(op, a, b, c)?[0])
    }

    fn build_ptr_list(&self, items: &[u64]) -> Result<u64, Self::Error> {
        let mut list = 0u64;
        for &item in items {
            list = self.push_ptr(list, item)?;
        }
        Ok(list)
    }
}

impl<T: PlanHost> PlanHostOps for T {}

fn dispatch_cols_qual<H: PlanHost>(entry: u32, host: &H, args: &[u64]) -> Result<u64, H::Error> {
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let (a0, a1, a2, a3) = (g(0), g(1), g(2), g(3));
    let b1 = a2 != 0;
    let res = match entry {
        ENT_COLS_COLUMN => u64::from(cols::run_column_of(host, a0, a1, b1)?),
        ENT_COLS_DATUM => u64::from(cols::run_datum_column_of(host, a0, a1)?),
        ENT_COLS_DOC => u64::from(cols::run_plan_doc_column(host, a0, a1)?),
        ENT_COLS_READ_COL => u64::from(cols::run_plan_read_column(host, a0, a1, b1)?),
        ENT_COLS_EXPR_COL => u64::from(cols::run_plan_expr_column(host, a0, a1)?),
        ENT_COLS_MEMBER => u64::from(cols::run_member_of(host, a0, a1)?),
        ENT_COLS_READ_OF => u64::from(cols::run_read_of(host, a0, a1, b1)?),
        ENT_COLS_GEN_RAISES => u64::from(cols::run_gen_raises(host, a0)?),
        ENT_COLS_PIPED_KEEPS => u64::from(cols::run_piped_keeps_fact(host, a0)?),
        ENT_COLS_DERIVED => u64::from(cols::run_derived_col(host, a0, a1, b1)?),
        ENT_COLS_PG_DERIVED => u64::from(cols::run_pg_derived_col(host, a0, a1, b1)?),
        ENT_COLS_REFUSED => {
            cols::run_single_refused(host, a0)?;
            0
        }
        ENT_COLS_JSON_VARS => cols::run_json_vars(host, a0, a1, b1, a3 != 0)?,
        ENT_QUAL_INDEX => qual::run_index_qual(host, a0, a1)?,
        ENT_QUAL_CONJUNCTS => qual::run_conjuncts(host, a0)?,
        ENT_QUAL_GUARDED => qual::run_guarded_qual(host, a0, a1, a2)?,
        ENT_QUAL_COMPILE => u64::from(qual::run_compile_quals(host, a0)?),
        _ => 0,
    };
    Ok(res)
}

/// Dispatches a `sift_rs_plan_rewrite_run` entry point.
pub fn dispatch_entry<H: PlanHost>(
    entry: u32,
    host: &H,
    args: &[u64],
    out: &mut [u64],
) -> Result<(), H::Error> {
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let mut set0 = |v: u64| {
        if let Some(s) = out.first_mut() {
            *s = v;
        }
    };
    match entry {
        ENT_UNION_PARTIALS => set0(u64::from(union_partial::run_union_partials(host, g(0))?)),
        ENT_LATERAL_UNION => set0(u64::from(lateral_union::run_lateral_union(host, g(0))?)),
        ENT_LATERAL_ARM_CASE => set0(u64::from(lateral_union::run_is_lateral_arm_case(
            host,
            g(0),
            g(1),
        )?)),
        ENT_SHORT_MUTATOR => set0(lateral_union::run_short_mutator(
            host,
            g(0),
            g(1),
            g(2) as i32,
        )?),
        ENT_LEFT_PARTIALS => set0(u64::from(left_partials::run_left_join_partials(
            host,
            g(0),
        )?)),
        ENT_PK_STRIP => set0(u64::from(pk_strip::run_pk_strip(host, g(0))?)),
        ENT_COLLAPSE_OFFSETS => set0(rewrite::run_collapse_offset_sums(host, g(0))?),
        ENT_COUNT_ROWS => set0(u64::from(rewrite::run_count_counts_rows(host, g(0), g(1))?)),
        ENT_DISTINCT_KEY_ROW => set0(u64::from(rewrite::run_distinct_key_of_row(
            host,
            g(0),
            g(1),
        )?)),
        ENT_COUNT_PRESENT_VARS => set0(rewrite::run_count_present_vars(host, g(0), g(1))?),
        ENT_AFFINE_OF => {
            if let Some((var_ptr, delta, typid)) = rewrite::run_affine_of(host, g(0))?
                && out.len() >= 3
            {
                out[0] = var_ptr;
                out[1] = delta as u64;
                out[2] = u64::from(typid);
            }
        }
        ENT_DATE_TRUNC_BIN => {
            if let Some((stride, date_src)) = rewrite_derive::run_date_trunc_bin(host, g(0), g(1))?
                && out.len() >= 3
            {
                out[0] = 1;
                out[1] = stride as u64;
                out[2] = u64::from(date_src);
            }
        }
        ENT_DERIVE_OF => {
            if let Some(restype) = rewrite_derive::run_derive_of(host, g(0), g(1), g(2) != 0)?
                && out.len() >= 2
            {
                out[0] = 1;
                out[1] = u64::from(restype);
            }
        }
        ENT_PART_ROOT_ATTNO => {
            set0(part::run_top_attno_of(host, g(0), g(1), g(2) as u32, g(3) as i16)? as u16 as u64)
        }
        ENT_PART_LEAF_ATTNO => {
            set0(part::run_leaf_attno_of(host, g(0), g(1), g(2) as u32, g(3) as i16)? as u16 as u64)
        }
        ENT_PART_INDEX_AS_PARENT => set0(part::run_index_as_parent(
            host,
            g(0),
            g(1),
            g(2) as u32,
            g(3),
        )?),
        ENT_PART_TABLE_ATTNOS => set0(part::run_table_attnos(host, g(0), g(1), g(2))?),
        ENT_PART_LIVE_LEAVES => set0(part::run_live_leaves(host, g(0), g(1))?),
        ENT_PART_COMPILE_ALL => set0(u64::from(part::run_compile_partitions(
            host,
            g(0),
            g(1),
            g(2),
            g(3),
        )?)),
        ENT_PART_REL_OK => set0(u64::from(part::run_partitioned_rel_ok(host, g(0), g(1))?)),
        ENT_PART_FACT_PATHS => part::run_fact_paths(host, g(0), g(1), g(2))?,
        ENT_PART_GROUPS_END => set0(u64::from(part::run_groups_end_with_partition(
            host,
            g(0),
            g(1),
            g(2),
        )?)),
        ENT_COLS_COLUMN..=ENT_QUAL_COMPILE => set0(dispatch_cols_qual(entry, host, args)?),
        _ => {}
    }
    Ok(())
}
